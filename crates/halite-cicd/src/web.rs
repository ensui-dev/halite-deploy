//! The web dashboard: routes, pages, and the security layers every response passes
//! through.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use halite_core::{About, Check, Health, Status};
use maud::{Markup, html};
use sqlx::SqlitePool;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::assets::{self, Asset};
use crate::db;

/// Shared by every request.
#[derive(Debug, Clone)]
pub struct AppState {
    /// The database.
    pub db: SqlitePool,
    /// This binary's name and version.
    pub about: About,
    /// Whether the dashboard is served over HTTPS (HSTS and `__Host-` cookies then).
    pub https: bool,
    /// The dashboard's origin (`scheme://host[:port]`), required on state-changing requests.
    pub public_origin: String,
    /// Header carrying the client's address from a trusted proxy (e.g. `CF-Connecting-IP`).
    pub client_ip_header: Option<HeaderName>,
    /// Sign-in lockouts.
    pub limits: crate::signin::SharedLimits,
    /// Password hashes computed at once (each takes 19 MiB for a moment).
    pub hash_slots: Arc<tokio::sync::Semaphore>,
    /// The agent hub, when the agent listener runs (pages show who's connected).
    pub hub: Option<Arc<crate::hub::Hub>>,
}

impl AppState {
    /// State for a dashboard at `public_url`.
    ///
    /// # Panics
    /// If `client_ip_header` isn't a valid header name (validated with the config).
    #[must_use]
    pub fn new(db: SqlitePool, about: About, public_url: &str, client_ip_header: Option<&str>) -> Self {
        Self {
            db,
            about,
            https: public_url.starts_with("https://"),
            public_origin: origin_of(public_url),
            client_ip_header: client_ip_header
                .map(|h| HeaderName::from_bytes(h.as_bytes()).expect("valid header name")),
            limits: Arc::default(),
            hash_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            hub: None,
        }
    }

    /// The same state, with the agent hub.
    #[must_use]
    pub fn with_hub(mut self, hub: Arc<crate::hub::Hub>) -> Self {
        self.hub = Some(hub);
        self
    }
}

/// `scheme://host[:port]` of a URL (what browsers send as `Origin`).
#[must_use]
pub fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    let host = rest.split('/').next().unwrap_or(rest);
    format!("{scheme}://{host}")
}

/// Largest request body accepted.
pub const MAX_BODY: usize = 64 * 1024;
/// Longest a request may take before the client gets 408.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Content Security Policy: only this origin's scripts, styles and images; no plugins,
/// no framing, no base-URL tricks, forms only to this origin.
pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
                       object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

/// The router with every route and layer.
pub fn router(state: AppState) -> Router {
    let https = state.https;
    let mut app = Router::new();
    for asset in assets::all() {
        app = app.route(&asset.path, get(move || async move { serve_asset(asset) }));
    }
    let mut app = app
        .route("/", get(home))
        .route("/healthz", get(healthz))
        .route("/fragments/{id}", get(fragment))
        .merge(crate::signin::routes())
        .fallback(not_found)
        .layer(axum::middleware::from_fn_with_state(state.clone(), crate::signin::check_origin))
        .with_state(state)
        .layer(RequestBodyLimitLayer::new(MAX_BODY))
        .layer(TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, REQUEST_TIMEOUT))
        .layer(CatchPanicLayer::new());
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CSP),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (HeaderName::from_static("cross-origin-opener-policy"), "same-origin"),
        (HeaderName::from_static("cross-origin-resource-policy"), "same-origin"),
        (
            HeaderName::from_static("permissions-policy"),
            "camera=(), microphone=(), geolocation=(), payment=()",
        ),
    ] {
        app = app.layer(SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value)));
    }
    if https {
        app = app.layer(SetResponseHeaderLayer::if_not_present(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        ));
    }
    app.layer(TraceLayer::new_for_http())
}

/// A page for people who aren't signed in (see [`crate::ui::public_page`]).
pub(crate) fn page(title: &str, content: &Markup) -> Markup {
    crate::ui::public_page(title, content)
}

/// An HTML response that browsers mustn't store (pages may show private data).
pub(crate) fn html_response(status: StatusCode, markup: Markup) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Html(markup.into_string())).into_response()
}

async fn home(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    hx: crate::ui::HxRequest,
) -> Response {
    let Some((_, session)) = crate::signin::current(&state, &headers).await else {
        return axum::response::Redirect::to("/login").into_response();
    };
    if session.stage != "full" {
        return axum::response::Redirect::to("/login/code").into_response();
    }
    let lazy = hx.boosted;
    let body = html! {
        h1 { "Overview" }
        (crate::ui::card("Control plane", &html! {
            p { (crate::ui::badge(crate::ui::Tone::Good, "running")) " " span.muted { (state.about.to_string()) } }
        }))
        (crate::ui::card("Servers", &crate::ui::hole("agents", &crate::ui::skeleton(3), lazy)))
    };
    let page = crate::ui::app_page("Overview", &session, crate::ui::Nav::Overview, &body);
    if lazy {
        html_response(StatusCode::OK, page)
    } else {
        crate::stream::page(&page, vec![crate::stream::Hole::new("agents", agents_summary(state.clone()))])
    }
}

/// The servers: registered agents and whether they're connected now.
async fn agents_summary(state: AppState) -> Markup {
    let connected: Vec<i64> =
        state.hub.as_ref().map_or_else(Vec::new, |h| h.connected().iter().map(|c| c.id).collect());
    let now = i64::try_from(crate::ca::unix_now()).unwrap_or(i64::MAX);
    match crate::agents::list(&state.db).await {
        Ok(all) if all.is_empty() => {
            crate::ui::empty("No servers yet. Add one with `halite-cicd agent add <name>`.")
        }
        Ok(all) => {
            let rows: Vec<Vec<Markup>> = all
                .iter()
                .map(|a| {
                    let status = if a.revoked_at.is_some() {
                        crate::ui::badge(crate::ui::Tone::Bad, "revoked")
                    } else if connected.contains(&a.id) {
                        crate::ui::badge(crate::ui::Tone::Good, "online")
                    } else if a.enrolled_at.is_none() {
                        crate::ui::badge(crate::ui::Tone::Neutral, "not enrolled")
                    } else {
                        crate::ui::badge(crate::ui::Tone::Warn, "offline")
                    };
                    vec![
                        html! { (a.name) },
                        status,
                        crate::ui::ago(a.last_seen_at, now),
                        html! { (a.agent_version.as_deref().unwrap_or("–")) },
                    ]
                })
                .collect();
            crate::ui::table(&["Server", "Status", "Last seen", "Agent"], &rows)
        }
        Err(e) => {
            tracing::error!("cannot list agents: {e}");
            html! { p.error { "The server list couldn't be loaded." } }
        }
    }
}

/// A hole's content on its own, for in-page navigation (signed-in users only).
async fn fragment(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    match crate::signin::current(&state, &headers).await {
        Some((_, s)) if s.stage == "full" => {}
        _ => return (StatusCode::UNAUTHORIZED, "Sign in again.").into_response(),
    }
    let markup = match id.as_str() {
        "agents" => agents_summary(state).await,
        _ => return (StatusCode::NOT_FOUND, "No such fragment.").into_response(),
    };
    (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], Html(markup.into_string())).into_response()
}

/// The shared health report (halite-core); 503 when something is down.
async fn healthz(State(state): State<AppState>) -> Response {
    let database = match db::ping(&state.db).await {
        Ok(()) => Check { name: "database", status: Status::Ok, detail: None },
        Err(e) => Check { name: "database", status: Status::Down, detail: Some(e.to_string()) },
    };
    let health = Health::new(state.about, vec![database]);
    let code = if health.status == Status::Down { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::OK };
    (code, [(header::CACHE_CONTROL, "no-store")], axum::Json(health)).into_response()
}

fn serve_asset(asset: &'static Asset) -> Response {
    (
        [
            (header::CONTENT_TYPE, asset.content_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        asset.body,
    )
        .into_response()
}

async fn not_found() -> Response {
    let body = html! {
        h1 { "Not found" }
        p { "There's nothing at this address. " a href="/" { "Go to the home page" } "." }
    };
    html_response(StatusCode::NOT_FOUND, page("Not found", &body))
}
