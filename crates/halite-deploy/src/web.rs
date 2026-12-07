//! The web dashboard: routes, pages, and the security layers every response passes
//! through.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderName, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use halite_core::{About, Check, Health, Status};
use maud::{Markup, html};
use sqlx::PgPool;

use crate::db;

/// Shared by every request.
#[derive(Debug, Clone)]
pub struct AppState {
    /// The database.
    pub db: PgPool,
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
    /// The host hub, when the host listener runs (pages show who's connected).
    pub hub: Option<Arc<crate::hub::Hub>>,
    /// What enrolment commands need: the hosts' address and the CA fingerprint.
    pub enrolment: Option<Enrolment>,
    /// Reads version lists from container registries.
    pub registry: crate::registry::RegistryClient,
    /// Seals and opens stored secrets (registry credentials, webhook secrets).
    pub keys: Option<Arc<crate::secrets::Sealer>>,
    /// The dashboard's public address (for webhook URLs).
    pub public_url: String,
    /// Signing in through Halite ID, when configured.
    pub sso: Option<Arc<crate::sso::Sso>>,
    /// The JSON API's rate limits.
    pub api_limits: Arc<crate::api::Limits>,
    /// Registry reads asked for by signed webhooks, coalesced per project.
    pub webhook_reads: Arc<crate::auto_deploy::Reads>,
    /// The secret the web frontend sends with a session cookie (see [`crate::api`]), when
    /// configured.
    pub frontend_secret: Option<Arc<str>>,
}

/// What the dashboard needs to print enrolment commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrolment {
    /// `host:port` hosts connect to.
    pub address: String,
    /// SHA-256 of the hosts' CA certificate.
    pub ca_fingerprint: String,
}

impl AppState {
    /// State for a dashboard at `public_url`.
    ///
    /// # Panics
    /// If `client_ip_header` isn't a valid header name (validated with the config).
    #[must_use]
    pub fn new(db: PgPool, about: About, public_url: &str, client_ip_header: Option<&str>) -> Self {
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
            enrolment: None,
            registry: crate::registry::RegistryClient::new(),
            keys: None,
            public_url: public_url.trim_end_matches('/').to_owned(),
            sso: None,
            api_limits: Arc::default(),
            webhook_reads: Arc::default(),
            frontend_secret: None,
        }
    }

    /// The same state, answering the web frontend's API calls made with a session cookie.
    #[must_use]
    pub fn with_frontend_secret(mut self, secret: &str) -> Self {
        self.frontend_secret = Some(Arc::from(secret));
        self
    }

    /// The same state, signing in through Halite ID.
    #[must_use]
    pub fn with_sso(mut self, sso: Arc<crate::sso::Sso>) -> Self {
        self.sso = Some(sso);
        self
    }

    /// The same state, able to use stored secrets.
    #[must_use]
    pub fn with_keys(mut self, keys: Arc<crate::secrets::Sealer>) -> Self {
        self.keys = Some(keys);
        self
    }

    /// The same state, able to print enrolment commands.
    #[must_use]
    pub fn with_enrolment(mut self, enrolment: Enrolment) -> Self {
        self.enrolment = Some(enrolment);
        self
    }

    /// The same state, with the host hub.
    #[must_use]
    pub fn with_hub(mut self, hub: Arc<crate::hub::Hub>) -> Self {
        self.hub = Some(hub);
        self
    }
}

pub use halite_ui::web::{CSP, MAX_BODY, REQUEST_TIMEOUT, origin_of};

/// The router with every route and layer.
pub fn router(state: AppState) -> Router {
    let https = state.https;
    let app = halite_ui::web::asset_routes()
        .route("/", get(home))
        .route("/healthz", get(healthz))
        .route("/fragments/{id}", get(fragment))
        .merge(crate::servers::routes())
        .merge(crate::project_pages::routes())
        .merge(crate::deploys::routes())
        .merge(crate::promotion::routes())
        .merge(crate::refresh_pages::routes())
        .merge(crate::history::routes())
        .merge(crate::account_pages::routes())
        .merge(crate::signin::routes())
        .merge(crate::sso::routes())
        .merge(crate::api::routes())
        .fallback(not_found)
        .layer(axum::middleware::from_fn_with_state(state.clone(), crate::signin::check_origin))
        .with_state(state.clone());
    // The changelog upload routes take larger bodies than the dashboard's limit, so they're
    // added after it, with their own limit, timeout and headers (see changelog_api).
    halite_ui::web::harden(app, https).merge(crate::changelog_api::routes(state, https))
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
        (crate::ui::card("Servers", &crate::ui::hole("hosts", &crate::ui::skeleton(3), lazy)))
    };
    let page = crate::ui::app_page("Overview", &session, crate::ui::Nav::Overview, &body);
    if lazy {
        html_response(StatusCode::OK, page)
    } else {
        crate::stream::page(
            &page,
            vec![crate::stream::Hole::new("hosts", crate::servers::table(state.clone(), None))],
        )
    }
}

/// A hole's content on its own, for in-page navigation (signed-in users only).
async fn fragment(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let session = match crate::signin::current(&state, &headers).await {
        Some((_, s)) if s.stage == "full" => s,
        _ => return (StatusCode::UNAUTHORIZED, "Sign in again.").into_response(),
    };
    let markup = match id.as_str() {
        "hosts" => crate::servers::table(state, None).await,
        other => match other.strip_prefix("versions-") {
            Some(project) => match crate::project_pages::versions_fragment(&state, &session, project).await {
                Some(m) => m,
                None => return (StatusCode::NOT_FOUND, "No such project.").into_response(),
            },
            None => return (StatusCode::NOT_FOUND, "No such fragment.").into_response(),
        },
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

async fn not_found() -> Response {
    let body = html! {
        h1 { "Not found" }
        p { "There's nothing at this address. " a href="/" { "Go to the home page" } "." }
    };
    html_response(StatusCode::NOT_FOUND, page("Not found", &body))
}
