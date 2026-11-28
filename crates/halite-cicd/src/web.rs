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
use maud::{DOCTYPE, Markup, html};
use sqlx::SqlitePool;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::assets::STYLESHEET;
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
        }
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
    let mut app = Router::new()
        .route("/", get(home))
        .route("/healthz", get(healthz))
        .route(&STYLESHEET.path, get(stylesheet))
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

/// The page frame (moves to halite-ui with the component library in E4-S1).
pub(crate) fn page(title: &str, content: &Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · Halite CI/CD" }
                link rel="stylesheet" href=(STYLESHEET.path);
            }
            body { main #content { (content) } }
        }
    }
}

/// An HTML response that browsers mustn't store (pages may show private data).
pub(crate) fn html_response(status: StatusCode, markup: Markup) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Html(markup.into_string())).into_response()
}

async fn home(State(state): State<AppState>, headers: axum::http::HeaderMap) -> Response {
    let Some((_, session)) = crate::signin::current(&state, &headers).await else {
        return axum::response::Redirect::to("/login").into_response();
    };
    if session.stage != "full" {
        return axum::response::Redirect::to("/login/code").into_response();
    }
    let body = html! {
        header.top {
            span { "Signed in as " strong { (session.user.login) } " (" (session.user.role) ")" }
            form method="post" action="/logout" {
                input type="hidden" name="_csrf" value=(session.csrf);
                button.link type="submit" { "Sign out" }
            }
        }
        h1 { "Halite CI/CD" }
        div.card {
            p { "The control plane is running." }
            p.muted { (state.about.to_string()) }
        }
    };
    html_response(StatusCode::OK, page("Home", &body))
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

async fn stylesheet() -> Response {
    (
        [
            (header::CONTENT_TYPE, STYLESHEET.content_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        STYLESHEET.body,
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
