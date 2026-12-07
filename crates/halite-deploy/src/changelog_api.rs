//! The changelog upload API for CI (epic E8, story S2), called by `halite-changelog publish`
//! with a changelog's upload token (`hdcu_…`), never a person's sign-in.
//!
//! - `POST /api/v1/changelogs/{slug}/upload`, or `/api/v1/projects/{name}/changelog/upload`
//!   (the project's chain's changelog): the body is a release (JSON format 1), checked
//!   against the shared limits. `201` for a new version, `200` when it replaced
//!   `Unreleased` or a reopened version, `409 already_published` otherwise.
//! - `POST …/upload-failures` `{version, reason}`: halite-changelog reports a release it
//!   couldn't build or send, shown to admins until an upload succeeds. `204`.
//!
//! A token works only for its own changelog. Refused tokens count against the address's
//! limit, like the app API's. These routes take bodies up to
//! [`crate::changelogs::MAX_UPLOAD`], so they're mounted outside the dashboard's smaller
//! body limit, with their own limit and timeout.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::Deserialize;
use serde_json::json;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;

use crate::accounts::Origin;
use crate::api::{REFUSED_PER_ADDRESS, field_problem, limited, problem, server_error};
use crate::audit::{self, Event, Outcome};
use crate::changelogs::{self, Changelog, ChangelogError, MAX_UPLOAD};
use crate::signin::Client;
use crate::web::{AppState, REQUEST_TIMEOUT};

/// Uploads an upload token may make per minute.
pub const PER_TOKEN: u32 = 30;

/// The upload routes, with their own body limit and timeout (merged after the dashboard's
/// layers, see [`crate::web::router`]).
pub fn routes(state: AppState, https: bool) -> Router {
    let mut app = Router::new()
        .route("/api/v1/changelogs/{slug}/upload", post(upload_slug))
        .route("/api/v1/changelogs/{slug}/upload-failures", post(failure_slug))
        .route("/api/v1/projects/{name}/changelog/upload", post(upload_project))
        .route("/api/v1/projects/{name}/changelog/upload-failures", post(failure_project))
        .layer(RequestBodyLimitLayer::new(MAX_UPLOAD))
        .layer(TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, REQUEST_TIMEOUT))
        .layer(tower_http::catch_panic::CatchPanicLayer::new())
        .with_state(state);
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "no-store"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; frame-ancestors 'none'"),
        (HeaderName::from_static("cross-origin-resource-policy"), "same-origin"),
    ] {
        app = app.layer(SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value)));
    }
    if https {
        app = app.layer(SetResponseHeaderLayer::if_not_present(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        ));
    }
    app.layer(tower_http::trace::TraceLayer::new_for_http())
}

enum Which {
    Slug(String),
    Project(String),
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim()).filter(|t| !t.is_empty())
}

async fn record(
    state: &AppState,
    actor: &str,
    action: &str,
    target: &str,
    outcome: Outcome,
    origin: &Origin,
    detail: &str,
) {
    let event = Event {
        actor,
        action,
        target: Some(target),
        outcome,
        address: origin.address.as_deref(),
        detail: Some(detail),
    };
    audit::record(&state.db, event).await;
}

/// The changelog the request is for and the token's name, once the token is checked.
async fn authorise(
    state: &AppState,
    headers: &HeaderMap,
    origin: &Origin,
    which: &Which,
) -> Result<(Changelog, String), Box<Response>> {
    let address = origin.address.clone().unwrap_or_default();
    let refused = |why: &str| -> Box<Response> {
        if let Err(s) = state.api_limits.take(&format!("refused:{address}"), REFUSED_PER_ADDRESS) {
            return Box::new(limited(s));
        }
        Box::new(problem(StatusCode::UNAUTHORIZED, "invalid_token", why))
    };
    let Some(secret) = bearer(headers) else {
        return Err(refused("Send the changelog's upload token (HALITE_CHANGELOG_TOKEN)."));
    };
    let (token_changelog, name) = match changelogs::upload_token(&state.db, secret).await {
        Ok(Some(found)) => found,
        Ok(None) => return Err(refused("The upload token isn't valid. An admin can make a new one.")),
        Err(e) => return Err(Box::new(server_error(&e))),
    };
    if let Err(s) = state.api_limits.take(&format!("changelog-token:{token_changelog}:{name}"), PER_TOKEN) {
        return Err(Box::new(limited(s)));
    }
    let found = match which {
        Which::Slug(slug) => changelogs::by_slug(&state.db, slug).await,
        Which::Project(name) => changelogs::of_project(&state.db, name).await,
    };
    let changelog = match found {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Err(Box::new(problem(StatusCode::NOT_FOUND, "not_found", "There's no such changelog.")));
        }
        Err(e) => return Err(Box::new(server_error(&e))),
    };
    if changelog.id != token_changelog {
        let actor = format!("changelog-token:{name}");
        let detail = "an upload token for another changelog";
        record(
            state,
            &actor,
            "changelog.upload",
            &format!("changelog {}", changelog.slug),
            Outcome::Denied,
            origin,
            detail,
        )
        .await;
        return Err(Box::new(problem(
            StatusCode::FORBIDDEN,
            "wrong_changelog",
            "This upload token belongs to another changelog.",
        )));
    }
    Ok((changelog, name))
}

async fn upload(state: AppState, headers: HeaderMap, origin: Origin, which: Which, body: Bytes) -> Response {
    let (changelog, token_name) = match authorise(&state, &headers, &origin, &which).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    let actor = format!("changelog-token:{token_name}");
    let target = format!("changelog {}", changelog.slug);
    let release = match changelogs::parse(&body) {
        Ok(r) => r,
        Err(ChangelogError::Invalid(e)) => return field_problem(&e.field, &e.message),
        Err(e) => return problem(StatusCode::BAD_REQUEST, "invalid_release", &e.to_string()),
    };
    match changelogs::store(&state.db, changelog.id, &release, &token_name).await {
        Ok(replaced) => {
            let detail = format!(
                "{} with {} entries{}",
                release.version,
                release.entries.len(),
                if replaced { ", replacing the earlier upload" } else { "" }
            );
            record(&state, &actor, "changelog.upload", &target, Outcome::Ok, &origin, &detail).await;
            let status = if replaced { StatusCode::OK } else { StatusCode::CREATED };
            let body =
                json!({ "changelog": changelog.slug, "version": release.version, "replaced": replaced });
            (
                status,
                [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")],
                body.to_string(),
            )
                .into_response()
        }
        Err(ChangelogError::Published(v)) => {
            record(
                &state,
                &actor,
                "changelog.upload",
                &target,
                Outcome::Denied,
                &origin,
                &format!("{v} is already published"),
            )
            .await;
            problem(
                StatusCode::CONFLICT,
                "already_published",
                &format!("{v} is already published. An admin can reopen it to upload it again."),
            )
        }
        Err(e) => server_error(&e),
    }
}

#[derive(Debug, Deserialize)]
struct FailureBody {
    version: String,
    reason: String,
}

async fn failure(state: AppState, headers: HeaderMap, origin: Origin, which: Which, body: Bytes) -> Response {
    let (changelog, token_name) = match authorise(&state, &headers, &origin, &which).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    let Ok(f) = serde_json::from_slice::<FailureBody>(&body) else {
        return problem(StatusCode::BAD_REQUEST, "validation", "Send {version, reason}.");
    };
    if let Err(e) = changelogs::record_failure(&state.db, changelog.id, &f.version, &f.reason).await {
        return server_error(&e);
    }
    let actor = format!("changelog-token:{token_name}");
    let target = format!("changelog {}", changelog.slug);
    let detail: String = format!("{} wasn't uploaded", f.version).chars().take(200).collect();
    record(&state, &actor, "changelog.upload_failed", &target, Outcome::Ok, &origin, &detail).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn upload_slug(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    upload(state, headers, origin, Which::Slug(slug), body).await
}

async fn upload_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    upload(state, headers, origin, Which::Project(name), body).await
}

async fn failure_slug(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    failure(state, headers, origin, Which::Slug(slug), body).await
}

async fn failure_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    failure(state, headers, origin, Which::Project(name), body).await
}
