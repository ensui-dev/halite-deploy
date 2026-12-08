//! The JSON API for the Halite app, `/api/v1` (story CICD-A): servers, projects (with
//! their versions and history), jobs and job logs, read with a Halite ID access token.
//!
//! - **Authentication:** `Authorization: Bearer <JWT>`, an access token Halite ID issued
//!   for this dashboard (RFC 9068: `typ` `at+jwt`, audience the dashboard's public URL),
//!   checked offline against Halite ID's published keys. The sign-in must have used a
//!   second factor, as on the web. The account is found (or linked, or created) and its
//!   role set from the token's roles exactly as a web sign-in through Halite ID does, so a
//!   disabled account is refused and the roles are the web pages' roles. Only available
//!   when signing in through Halite ID is configured.
//! - **The web frontend** (the Next.js app on this machine, D57) calls instead with the
//!   person's session cookie and `Halite-Frontend-Secret`, the secret in
//!   `web.frontend_secret_file`. It reads as that person, with their role; a wrong secret
//!   is `invalid_frontend` (401), a missing or half-finished session `invalid_token` (401,
//!   sign in again). Signed actions and adding a phone aren't available this way yet
//!   (`not_available_on_web`, 403): they need a device key.
//! - **Errors** are RFC 9457 problem documents (`application/problem+json`) with a `code`
//!   the app acts on: `invalid_token` (401, also in `WWW-Authenticate`: renew the token),
//!   `second_factor_required`, `no_role`, `account_refused` (403), `not_found` (404),
//!   `rate_limited` (429, with `Retry-After`), `not_available` (404, no Halite ID here).
//! - **Polling:** every answer has an `ETag`; `If-None-Match` with it gets `304` and no
//!   body. Answers are private and must be revalidated.
//! - **Rate limits:** per account, and per address for refused tokens.
//! - **Jobs** have a `state`: `sent`, `running`, `lost` (the host disconnected mid-job; it
//!   may still report), then `succeeded`, `failed`, `rejected` (refused before it ran),
//!   `busy` (the host was already running a job for the project) or `broken`
//!   (unrecoverable, or abandoned: then `abandoned_by` and `abandoned_at` say who and when).
//! - **The caller:** `GET /me` → `{login, role}` (`viewer`, `deployer` or `admin`).
//! - **History:** `GET /jobs` filters by `project`, `state` and `requested_by`; `next` is
//!   the `before` cursor for the next page, sent with the same filters.
//! - **Logs:** `GET /jobs/{id}/log` is the output as one text; `GET /jobs/{id}/log/lines`
//!   gives it line by line with each line's `stream` (`stdout` or `stderr`), `seq`, and
//!   `next_seq` as the `after_seq` cursor (up to 1000 lines a call). `GET /jobs/{id}/log.txt`
//!   is the whole output as a `text/plain` file to save (`Content-Disposition: attachment`),
//!   streamed, one line each with no stream marks.
//! - **A job** (`GET /jobs/{id}`) names its `server` and, in `running_job`, another
//!   unfinished job of its project (it can't start a new one until that ends). A rollback's
//!   `version` is the version it was asked to return to (`""` for old rollbacks that didn't
//!   succeed). A `conflict` because another job of the project hasn't finished carries
//!   that job's `job_id`.
//! - **Servers:** `GET /servers` leaves revoked servers out; `?include_revoked=true` lists
//!   them too, with `revoked: true`.
//! - **Versions:** a project's `versions_read_at` is when the registry was last read for
//!   them (`null` before the first read).
//! - **Projects defined on the host** (epic F1, story S1): a project's `display_name` and
//!   `description` come from its host's config (`null` when not set there), and
//!   `pending_images` lists registry repositories the host's config gives that differ
//!   from the project's own (`null` if none). Versions are read from the project's own
//!   until an admin accepts them: `POST /projects/{name}/images/accept` (signed, admins)
//!   with `{"images": [...]}` exactly as listed, else 409 `images_changed`.
//! - **Changing a project** (epic F1, story S2, D100): `POST /projects/{name}/settings`
//!   (signed, admins) with any of `display_name`, `description`, `images` (a list) and
//!   `timeout` (`45m`): absent is unchanged, `null` clears. The project's host applies it
//!   and the answer has its `definition`; 409 `host_offline` (changes aren't queued), 422
//!   `rejected_by_host`, 504 `host_timeout`. Images set this way are accepted at once.
//! - A project's `rollback_target` is the version a rollback returns to (`null`, with
//!   `rollback_unavailable`, when there's none). Validation problems name the field:
//!   `errors: [{field, message}]`.
//!
//! **Signed actions** (story CICD-B, D40): deploying, rolling back, abandoning and
//! revoking a server (`POST /servers/{name}/revoke`, admins) need a
//! signature by a device key the app registered (`POST /device-keys` within 5 minutes of
//! signing in; `GET /device-keys` lists the caller's own and `GET /device-keys/{key_id}`
//! checks one, 404 for a removed key or someone else's), over the request and a one-time nonce (`POST /nonce`); see
//! [`crate::device_keys`]. They carry `Halite-Device-Key`, `Halite-Nonce`,
//! `Halite-Signature` (base64url DER) and `Idempotency-Key`; a retry with the same
//! idempotency key (and a fresh signature) gets the first answer again. Codes:
//! `device_signature_required`, `unknown_device_key`, `nonce_expired`, `bad_signature`
//! (401), `reauthentication_required` (401, registering with an old sign-in),
//! `insufficient_role` (403), `idempotency_key_required` (400), `idempotency_key_reused`
//! (422), `in_progress` (409, the same request is still being done), `validation` (400), `major_confirmation_required`, `rollback_target_changed`,
//! `promotion_required` (a later chain stage takes versions by promotion only),
//! `bypass_confirmation_required` (an admin deploying there must send `bypass_gates`),
//! `not_a_later_stage`, `not_approved`, `gate_not_passed` (409, promotion), `conflict` (409).
//!
//! **From the web** (the owner, 2026-12-07): the web frontend has no device key, so a
//! signed action from it needs the session to have passed a second-factor check within the
//! last 5 minutes instead (signing in counts), plus the `Idempotency-Key`. Otherwise it's
//! `reauthentication_required` (401), and the page asks "Confirm it's you":
//! `POST /session/confirm` with `{"code"}` (local accounts, 5 tries a minute; a wrong code is
//! a `validation` problem on `code`), or Halite ID again (`/auth/again`) for an account that
//! signs in there (`confirm_with_halite_id`, 409). The audit log says "from the web".
//! Registering a phone's key stays refused on the web (`not_available_on_web`).
//! `POST /session/end` signs the caller's session out (204), as the dashboard's own Sign out
//! does, audited as `signout` "from the web"; the frontend then clears the cookie. Only the web
//! calls it (`web_only`, 403, for an access token); a session already ended is `invalid_token`.
//!
//! **Promotion** (epic E7, story S4c, D68): a project's `promotion` says, for a stage with
//! a next one, whether its live version passes the gates to the next stage; a later
//! stage's `promoted_from` names the stage before. `POST /projects/{next}/approve`
//! `{version}` approves the version live on the stage before for `{next}` (the chain's
//! approver role); `POST /projects/{next}/promote` `{version, confirm_major}` promotes it
//! once the gates pass, checking the stage before's health afresh (deployers and admins).
//! Both are signed actions like deploys.
//!
//! **Changelogs** (epic E8, story S2): `GET /changelogs/{slug}` (or
//! `/projects/{name}/changelog`, the project's chain's) lists its releases, newest upload
//! first, with the latest upload failure if no upload has succeeded since;
//! `GET /changelogs/{slug}/releases/{version}` is one release as uploaded (halite-changelog's
//! JSON, format 1, whose text must be escaped where shown). `POST
//! /changelogs/{slug}/releases/{version}/reopen` lets CI upload a published version again
//! (admins, signed). CI's uploads use an upload token, not a sign-in (see [`crate::changelog_api`]).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::accounts::{self, Origin, Role, SsoAccount};
use crate::api_types::{self as types, ToValue as _};
use crate::audit::{self, Event, Outcome};
use crate::jobs::{self, JobRow};
use crate::projects::{self, ProjectRow};
use crate::signin::Client;
use crate::web::AppState;

/// Requests an account may make per minute (the app polls a few lists every 5 s).
pub const PER_ACCOUNT: u32 = 300;
/// Refused tokens an address may send per minute.
pub const REFUSED_PER_ADDRESS: u32 = 30;
/// The most log text one answer carries.
pub const LOG_CHUNK: usize = 64 * 1024;
/// Jobs per page of `/jobs`.
pub const JOBS_PAGE: i64 = 50;
/// Codes a web session may try per minute in "Confirm it's you".
pub const CONFIRM_ATTEMPTS: u32 = 5;
const WINDOW: Duration = Duration::from_mins(1);

/// Fixed-window request counters for the API.
#[derive(Debug, Default)]
pub struct Limits {
    counts: Mutex<HashMap<String, (Instant, u32)>>,
}

impl Limits {
    /// Counts a request for `key`; `Err(seconds)` until the window ends once over `max`.
    pub(crate) fn take(&self, key: &str, max: u32) -> Result<(), u64> {
        let mut counts = self.counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        if counts.len() > 10_000 {
            counts.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        }
        let entry = counts.entry(key.to_owned()).or_insert((now, 0));
        if now.duration_since(entry.0) >= WINDOW {
            *entry = (now, 0);
        }
        if entry.1 >= max {
            return Err(WINDOW.saturating_sub(now.duration_since(entry.0)).as_secs().max(1));
        }
        entry.1 += 1;
        Ok(())
    }
}

/// The routes of this module, under `/api/v1`.
pub fn routes() -> Router<AppState> {
    let v1 = Router::new()
        .route("/me", get(me))
        .route("/session/confirm", post(confirm_session))
        .route("/session/end", post(end_session))
        .route("/servers", get(servers))
        .route("/servers/{name}/revoke", post(revoke_server))
        .route("/projects", get(project_list))
        .route("/projects/{name}", get(project))
        .route("/jobs", get(job_list))
        .route("/jobs/{id}", get(job))
        .route("/jobs/{id}/log", get(log))
        .route("/jobs/{id}/log/lines", get(log_lines))
        .route("/jobs/{id}/log.txt", get(log_download))
        .route("/device-keys", get(key_list).post(add_key))
        .route("/device-keys/{key_id}", get(key).delete(remove_key))
        .route("/nonce", post(nonce))
        .route("/projects/{name}/deploy", post(deploy))
        .route("/projects/{name}/images/accept", post(accept_images))
        .route("/projects/{name}/settings", post(change_settings))
        .route("/projects/{name}/rollback", post(rollback))
        .route("/projects/{name}/approve", post(approve))
        .route("/projects/{name}/promote", post(promote))
        .route("/jobs/{id}/abandon", post(abandon))
        .route("/changelogs/{slug}", get(changelog))
        .route("/changelogs/{slug}/releases/{version}", get(changelog_release))
        .route("/changelogs/{slug}/releases/{version}/reopen", post(reopen_release))
        .route("/projects/{name}/changelog", get(project_changelog))
        .fallback(|| async { problem(StatusCode::NOT_FOUND, "not_found", "There's nothing here.") });
    Router::new().nest("/api/v1", v1)
}

/// An RFC 9457 problem document with the app's `code`.
pub(crate) fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    let body = json!({
        "type": "about:blank",
        "title": status.canonical_reason().unwrap_or("Error"),
        "status": status.as_u16(),
        "detail": detail,
        "code": code,
    });
    let mut resp = (status, body.to_string()).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/problem+json"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if code == "invalid_token" {
        h.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer error=\"invalid_token\""));
    }
    resp
}

/// A 400 `validation` problem about one field (`errors: [{field, message}]`, shown next to
/// the field; `detail` repeats the message for a summary).
fn field_problem_value(field: &str, message: &str) -> (StatusCode, Value) {
    let status = StatusCode::BAD_REQUEST;
    (
        status,
        json!({
            "type": "about:blank", "title": "Bad Request", "status": status.as_u16(), "detail": message,
            "code": "validation", "errors": [{ "field": field, "message": message }],
        }),
    )
}

pub(crate) fn field_problem(field: &str, message: &str) -> Response {
    let (status, value) = field_problem_value(field, message);
    let mut resp = (status, value.to_string()).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/problem+json"));
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub(crate) fn limited(seconds: u64) -> Response {
    let mut resp =
        problem(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Too many requests; wait a moment.");
    if let Ok(v) = HeaderValue::from_str(&seconds.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, v);
    }
    resp
}

/// JSON with an `ETag` (a digest of the body), or `304` if the client has it already.
fn json_answer(headers: &HeaderMap, value: &Value) -> Response {
    let body = value.to_string();
    let digest = ring::digest::digest(&ring::digest::SHA256, body.as_bytes());
    let etag = format!("\"{}\"", halite_oidc::jose::b64url(&digest.as_ref()[..12]));
    let cached = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    let mut resp = if cached {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    };
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    resp
}

/// A boxed refusal (it travels in `Err`, which clippy wants small).
fn fail<T>(response: Response) -> Result<T, Box<Response>> {
    Err(Box::new(response))
}

/// Who is calling, from the access token.
#[derive(Debug, Clone)]
pub struct Caller {
    /// The account's ID.
    pub user_id: i64,
    /// The account's login.
    pub login: String,
    /// Its role (as stored: the owner and the local admin keep theirs).
    pub role: Role,
    /// The app the token was issued to.
    pub client_id: String,
    /// The token's ID (device signatures cover it, CICD-B).
    pub jti: String,
    /// When the person signed in at Halite ID.
    pub auth_time: Option<u64>,
    /// Called by the web frontend with a session cookie, not with an access token.
    pub via_web: bool,
    /// From the web: the session passed a second-factor check within the last few minutes
    /// ([`accounts::CONFIRM_FOR`]), which stands in for a phone's signature (the owner,
    /// 2026-12-07).
    pub confirmed: bool,
}

/// The header the web frontend's secret travels in.
pub const FRONTEND_SECRET_HEADER: &str = "halite-frontend-secret";

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim()).filter(|t| !t.is_empty())
}

async fn record(state: &AppState, actor: &str, outcome: Outcome, origin: &Origin, detail: &str) {
    let event = Event {
        actor,
        action: "signin.halite-id",
        target: None,
        outcome,
        address: origin.address.as_deref(),
        detail: Some(detail),
    };
    audit::record(&state.db, event).await;
}

/// The caller, or the problem to answer with.
async fn caller(state: &AppState, headers: &HeaderMap, origin: &Origin) -> Result<Caller, Box<Response>> {
    if let Some(given) = headers.get(FRONTEND_SECRET_HEADER) {
        return web_caller(state, headers, origin, given.as_bytes()).await;
    }
    let Some(sso) = state.sso.clone() else {
        return fail(problem(
            StatusCode::NOT_FOUND,
            "not_available",
            "Signing in through Halite ID isn't set up here.",
        ));
    };
    let address = origin.address.clone().unwrap_or_default();
    let refused = |why: &str| {
        if let Err(s) = state.api_limits.take(&format!("refused:{address}"), REFUSED_PER_ADDRESS) {
            return limited(s);
        }
        problem(StatusCode::UNAUTHORIZED, "invalid_token", why)
    };
    let Some(token) = bearer(headers) else { return fail(refused("Send a Halite ID access token.")) };
    let at = match sso.client.verify_access_token(token, &state.public_url).await {
        Ok(at) => at,
        Err(halite_oidc::Error::AccessToken(why)) => {
            tracing::debug!("API token refused: {why}");
            return fail(refused("The access token isn't valid; renew it."));
        }
        Err(e) => {
            tracing::warn!("API token can't be checked: {e}");
            return fail(problem(
                StatusCode::BAD_GATEWAY,
                "halite_id_unreachable",
                "Halite ID can't be reached to check the token.",
            ));
        }
    };
    if let Err(s) = state.api_limits.take(&format!("subject:{}", at.subject), PER_ACCOUNT) {
        return fail(limited(s));
    }
    let actor = at.login.clone().unwrap_or_else(|| format!("halite-id:{}", at.subject));
    if !at.used_second_factor() {
        return fail(problem(
            StatusCode::FORBIDDEN,
            "second_factor_required",
            "Halite Deploy needs a sign-in with a second factor. Sign in to Halite ID again with one.",
        ));
    }
    let Some(role) = crate::sso::best_role(&at.roles) else {
        return fail(problem(
            StatusCode::FORBIDDEN,
            "no_role",
            "Your Halite ID account has no role in Halite Deploy.",
        ));
    };
    let local_admin = sso.local_admin.as_str();
    let (id, login, how) =
        match accounts::link_sso(&state.db, &at.subject, at.login.as_deref(), role, local_admin).await {
            Ok(found) => found,
            Err(accounts::SsoRefusal::Db(e)) => {
                tracing::error!("API: {e}");
                return fail(problem(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again."));
            }
            Err(e) => {
                record(state, &actor, Outcome::Denied, origin, &format!("from the Halite app: {e}")).await;
                return fail(problem(StatusCode::FORBIDDEN, "account_refused", &e.to_string()));
            }
        };
    if how != SsoAccount::Known {
        let what =
            if how == SsoAccount::Created { "account created" } else { "linked to the existing account" };
        record(
            state,
            &login,
            Outcome::Ok,
            origin,
            &format!("from the Halite app ({}): {what}", at.client_id),
        )
        .await;
    }
    let stored: Option<(String,)> = sqlx::query_as("SELECT role FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
    let role = stored.and_then(|(r,)| r.parse().ok()).unwrap_or(role);
    Ok(Caller {
        user_id: id,
        login,
        role,
        client_id: at.client_id,
        jti: at.jti,
        auth_time: at.auth_time,
        via_web: false,
        confirmed: false,
    })
}

/// The caller from the web frontend: its secret, then the person's session cookie. The
/// cookie counts only with the secret, so a browser's cross-site request (which can't
/// know the secret) never reaches the API as someone.
async fn web_caller(
    state: &AppState,
    headers: &HeaderMap,
    origin: &Origin,
    given: &[u8],
) -> Result<Caller, Box<Response>> {
    let address = origin.address.clone().unwrap_or_default();
    let refused = |code: &str, why: &str| {
        if let Err(s) = state.api_limits.take(&format!("refused:{address}"), REFUSED_PER_ADDRESS) {
            return limited(s);
        }
        problem(StatusCode::UNAUTHORIZED, code, why)
    };
    let Some(secret) = state.frontend_secret.as_deref() else {
        return fail(refused("invalid_frontend", "This dashboard doesn't take calls from a web frontend."));
    };
    if !halite_auth::token::equal(secret.as_bytes(), given) {
        tracing::warn!("API: a call with a wrong frontend secret from {address}");
        return fail(refused("invalid_frontend", "The frontend secret is wrong."));
    }
    let session = match crate::signin::current(state, headers).await {
        Some((_, session)) if session.stage == "full" => session,
        _ => return fail(refused("invalid_token", "Sign in again.")),
    };
    if let Err(s) = state.api_limits.take(&format!("user:{}", session.user.id), PER_ACCOUNT) {
        return fail(limited(s));
    }
    let confirmed = session.recently_confirmed();
    Ok(Caller {
        user_id: session.user.id,
        role: session.user.role(),
        login: session.user.login,
        client_id: "web".to_owned(),
        jti: String::new(),
        auth_time: None,
        via_web: true,
        confirmed,
    })
}

/// Signed actions need a device key, which the web frontend doesn't have (yet).
fn not_on_web() -> Response {
    problem(
        StatusCode::FORBIDDEN,
        "not_available_on_web",
        "This action isn't available on the web yet. Use the Halite app.",
    )
}

pub(crate) fn server_error(e: &impl std::fmt::Display) -> Response {
    tracing::error!("API: {e}");
    problem(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.")
}

fn unfinished(state: &str) -> bool {
    matches!(state, "sent" | "running" | "lost")
}

fn job_json(job: &JobRow, project: &str) -> types::Job {
    types::Job {
        id: job.id,
        project: project.to_owned(),
        kind: job.action.clone(),
        version: jobs::target_version(job).unwrap_or_default(),
        state: job.state.clone(),
        by: job.requested_by.clone(),
        started_at: job.started_at.unwrap_or(job.created_at),
        finished_at: job.finished_at,
        duration_ms: job.duration_ms,
        message: job.message.clone(),
        abandoned_by: job.abandoned_by.clone(),
        abandoned_at: job.abandoned_by.as_ref().and(job.finished_at),
    }
}

/// The version a rollback of this project returns to: the one before the live version, as
/// the host reported with the last job that changed it.
async fn rollback_target(state: &AppState, p: &ProjectRow) -> Option<String> {
    jobs::rollback_target(&state.db, p.host_id, &p.host_project).await.ok().flatten()
}

async fn project_json(
    state: &AppState,
    p: &ProjectRow,
) -> Result<(types::ProjectSummary, Vec<JobRow>), sqlx::Error> {
    let history = jobs::history(&state.db, p.host_id, &p.host_project, 20).await?;
    let last = history.iter().find(|j| !unfinished(&j.state)).map(|j| types::LastDeploy {
        job_id: j.id,
        at: j.finished_at.unwrap_or(j.created_at),
        outcome: j.state.clone(),
    });
    let summary = types::ProjectSummary {
        name: p.name.clone(),
        server: p.host_name.clone(),
        display_name: p.display_name.clone(),
        description: p.description.clone(),
        timeout: p.timeout.clone(),
        pending_images: p.pending_images.as_deref().and_then(|j| serde_json::from_str(j).ok()),
        current_version: p.live.clone(),
        last_deploy: last,
    };
    Ok((summary, history))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct ServersQuery {
    /// Also list revoked servers (`revoked` says which); without it they're left out.
    #[serde(default)]
    include_revoked: bool,
}

/// The servers, revoked ones only with `include_revoked=true`.
#[utoipa::path(get, path = "/api/v1/servers", params(ServersQuery), responses((status = 200, body = Vec<types::Server>), (status = 401, description = "Not signed in.", body = types::Problem)))]
async fn servers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Query(q): Query<ServersQuery>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let connected: Vec<i64> =
        state.hub.as_ref().map_or_else(Vec::new, |h| h.connected().iter().map(|c| c.id).collect());
    let all = match crate::hosts::list(&state.db).await {
        Ok(all) => all,
        Err(e) => return server_error(&e),
    };
    let list: Vec<types::Server> = all
        .iter()
        .filter(|a| q.include_revoked || a.revoked_at.is_none())
        .map(|a| types::Server {
            name: a.name.clone(),
            online: connected.contains(&a.id),
            revoked: a.revoked_at.is_some(),
            host_version: a.host_version.clone(),
            // Its name until 0.7, kept for one release (D106).
            agent_version: a.host_version.clone(),
            last_seen: a.last_seen_at,
        })
        .collect();
    json_answer(&headers, &list.to_value())
}

#[utoipa::path(get, path = "/api/v1/projects", responses((status = 200, body = Vec<types::ProjectSummary>), (status = 401, description = "Not signed in.", body = types::Problem)))]
async fn project_list(State(state): State<AppState>, headers: HeaderMap, Client(origin): Client) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let all = match projects::list(&state.db).await {
        Ok(all) => all,
        Err(e) => return server_error(&e),
    };
    let mut list = Vec::with_capacity(all.len());
    for p in &all {
        match project_json(&state, p).await {
            Ok((v, _)) => list.push(v),
            Err(e) => return server_error(&e),
        }
    }
    json_answer(&headers, &list.to_value())
}

#[utoipa::path(get, path = "/api/v1/projects/{name}", params(("name" = String, Path, description = "The project.")), responses((status = 200, body = types::Project), (status = 401, description = "Not signed in.", body = types::Problem), (status = 404, description = "There's no such project.", body = types::Problem)))]
async fn project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let p = match projects::find(&state.db, &name).await {
        Ok(Some(p)) => p,
        Ok(None) => return problem(StatusCode::NOT_FOUND, "not_found", "There's no such project."),
        Err(e) => return server_error(&e),
    };
    let (summary, history) = match project_json(&state, &p).await {
        Ok(ok) => ok,
        Err(e) => return server_error(&e),
    };
    let images: Vec<String> = serde_json::from_str(&p.images).unwrap_or_default();
    let candidates = crate::chains::accepts_candidates(&state.db, &p).await.unwrap_or(false);
    let versions = crate::versions::get(
        &state.db,
        &state.registry,
        state.keys.as_deref(),
        p.id,
        &images,
        false,
        candidates,
    )
    .await;
    let live_major = p
        .live
        .as_deref()
        .and_then(|l| l.parse::<halite_deploy_proto::Version>().ok())
        .map(halite_deploy_proto::Version::major);
    let target = rollback_target(&state, &p).await;
    let promotion = match crate::gates::step_from(&state.db, &p).await {
        Ok(Some(step)) => match crate::gates::report(&state.db, &step).await {
            Ok(r) => Some(promotion_json(&step, &r)),
            Err(e) => return server_error(&e),
        },
        Ok(None) => None,
        Err(e) => return server_error(&e),
    };
    let project = types::Project {
        versions: versions
            .versions
            .iter()
            .map(|v| types::VersionEntry {
                version: v.to_string(),
                candidate: v.is_candidate(),
                published_at: None,
                major_from_current: live_major.is_some_and(|m| m != v.major()),
            })
            .collect(),
        versions_error: versions.error.clone(),
        versions_read_at: versions.fetched_at,
        rollback_unavailable: target.is_none().then(|| "no_previous_version".to_owned()),
        rollback_target: target,
        history: history.iter().map(|j| job_json(j, &p.name)).collect(),
        promoted_from: crate::gates::step_to(&state.db, &p).await.ok().flatten().map(|s| s.from.name),
        promotion,
        summary,
    };
    json_answer(&headers, &project.to_value())
}

/// The gates for promoting a stage's live version to the next stage.
fn promotion_json(step: &crate::gates::Step, r: &crate::gates::Report) -> types::Promotion {
    let now = i64::try_from(crate::ca::unix_now()).unwrap_or(i64::MAX);
    let health = r.health.as_ref();
    types::Promotion {
        to: step.to.name.clone(),
        chain: step.chain.name.clone(),
        approver_role: step.chain.approver.as_str().to_owned(),
        min_hours: step.chain.min_hours,
        auto_promote: step.chain.auto_promote,
        version: r.version.map(|v| v.to_string()),
        already_there: r.already_there,
        succeeded_at: r.succeeded_at,
        ready_at: r.ready_at,
        healthy: r.version.map(|v| crate::gates::healthy_with(health, v)),
        health_checked_at: health.map(|c| c.at),
        approved_by: r.approval.as_ref().map(|a| a.by.clone()),
        approved_at: r.approval.as_ref().map(|a| a.at),
        blockers: r.blockers(now),
    }
}

/// The caller: their login and role in Halite Deploy, for "Your role" and for hiding
/// actions above it.
#[utoipa::path(get, path = "/api/v1/me", responses((status = 200, body = types::Me), (status = 401, description = "Not signed in.", body = types::Problem)))]
async fn me(State(state): State<AppState>, headers: HeaderMap, Client(origin): Client) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    json_answer(
        &headers,
        &types::Me { login: caller.login, role: caller.role.as_str().to_owned() }.to_value(),
    )
}

/// Revokes a server (admins, signed): its certificate is no longer accepted and a
/// connected host is cut off within seconds.
async fn revoke_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Admin).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let missing = || problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such server.");
        let Ok(host) = name.parse::<halite_deploy_proto::ProjectName>() else { return missing() };
        let found = match crate::hosts::find(&state.db, &host).await {
            Ok(a) => a,
            Err(crate::hosts::HostError::NotFound(_)) => return missing(),
            Err(e) => {
                tracing::error!("API: {e}");
                return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
            }
        };
        if found.revoked_at.is_some() {
            return problem_value(StatusCode::CONFLICT, "conflict", "That server is already revoked.");
        }
        if let Err(e) = crate::hosts::revoke(&state.db, &host).await {
            tracing::error!("API: {e}");
            return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
        }
        if let Some(hub) = &state.hub {
            hub.notify();
        }
        let detail = format!("revoked, {}", signed.proof);
        record_action(&state, &caller, &origin, "host.revoke", host.as_str(), Outcome::Ok, &detail).await;
        (StatusCode::OK, json!({ "name": host.as_str(), "revoked": true }))
    })
    .await
}

/// Changes a project's settings through its host (epic F1, story S2): admins, signed.
async fn change_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    use crate::hub::ChangeFailure;
    use crate::project_changes::{self, ChangeError};
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Admin).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let Ok(value) = serde_json::from_slice::<Value>(&body) else {
            return field_problem_value("body", "Send a JSON object.");
        };
        let changes = match project_changes::from_json(&value) {
            Ok(c) => c,
            Err(ChangeError::Invalid(field, message)) => return field_problem_value(field, &message),
            Err(_) => return problem_value(StatusCode::BAD_REQUEST, "validation", "Send a JSON object."),
        };
        let what = project_changes::describe(&changes);
        match project_changes::change(&state, &name, changes, &caller.login).await {
            Ok(definition) => {
                let detail = format!("{what}, {}", signed.proof);
                record_action(&state, &caller, &origin, "project.change", &name, Outcome::Ok, &detail).await;
                (StatusCode::OK, json!({ "name": name, "definition": definition }))
            }
            Err(ChangeError::NotFound) => {
                problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such project.")
            }
            Err(ChangeError::Host(ChangeFailure::Refused(reason))) => {
                problem_value(StatusCode::UNPROCESSABLE_ENTITY, "rejected_by_host", &reason)
            }
            Err(ChangeError::Host(ChangeFailure::Offline)) => problem_value(
                StatusCode::CONFLICT,
                "host_offline",
                "The server's host isn't connected. Changes aren't queued: try again when it's back.",
            ),
            Err(ChangeError::Host(e)) => {
                problem_value(StatusCode::GATEWAY_TIMEOUT, "host_timeout", &e.to_string())
            }
            Err(ChangeError::Invalid(field, message)) => field_problem_value(field, &message),
            Err(ChangeError::Server) => {
                problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.")
            }
        }
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptImages {
    images: Vec<String>,
}

/// Accepts the image repositories a project's host lists (epic F1, story S1).
async fn accept_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Admin).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let Ok(req) = serde_json::from_slice::<AcceptImages>(&body) else {
            return problem_value(StatusCode::BAD_REQUEST, "validation", "Send {\"images\": [...]}.");
        };
        match crate::projects::find(&state.db, &name).await {
            Ok(Some(_)) => {}
            Ok(None) => return problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such project."),
            Err(e) => {
                tracing::error!("API: {e}");
                return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
            }
        }
        match crate::projects::accept_images(&state.db, &name, &req.images).await {
            Ok(true) => {
                let detail = format!("images {}, {}", req.images.join(", "), signed.proof);
                record_action(&state, &caller, &origin, "project.images.accept", &name, Outcome::Ok, &detail)
                    .await;
                (StatusCode::OK, json!({ "name": name, "images": req.images }))
            }
            Ok(false) => problem_value(
                StatusCode::CONFLICT,
                "images_changed",
                "Those aren't the images the host lists now: read the project again.",
            ),
            Err(e) => {
                tracing::error!("API: {e}");
                problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.")
            }
        }
    })
    .await
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct JobsQuery {
    /// Only jobs older than this job ID (the previous page's `next`).
    #[serde(default)]
    before: Option<i64>,
    /// Only this project's jobs.
    #[serde(default)]
    project: Option<String>,
    /// Only jobs in this state, or in any of several separated by commas (`rejected,busy`).
    #[serde(default)]
    state: Option<String>,
    /// Only jobs this person started.
    #[serde(default)]
    requested_by: Option<String>,
}

/// The job states `/jobs?state=` accepts.
const JOB_STATES: [&str; 7] = ["sent", "running", "lost", "succeeded", "failed", "rejected", "busy"];

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

#[utoipa::path(get, path = "/api/v1/jobs", params(JobsQuery), responses((status = 200, body = types::JobPage), (status = 401, description = "Not signed in.", body = types::Problem), (status = 400, description = "`state` isn't a job state.", body = types::Problem)))]
async fn job_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Query(q): Query<JobsQuery>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    // One state, or several separated by commas ("rejected,busy": pattern 6's "Not started").
    let state_filter: Option<Vec<String>> =
        non_empty(q.state).map(|s| s.split(',').map(|st| st.trim().to_owned()).collect());
    if let Some(states) = &state_filter
        && states.iter().any(|st| st != "broken" && !JOB_STATES.contains(&st.as_str()))
    {
        return field_problem("state", "Not a job state.");
    }
    let filter = jobs::Filter {
        project: non_empty(q.project),
        state: state_filter,
        requested_by: non_empty(q.requested_by),
        before: q.before,
    };
    let rows = match jobs::search(&state.db, &filter, JOBS_PAGE).await {
        Ok(rows) => rows,
        Err(e) => return server_error(&e),
    };
    let items: Vec<types::Job> =
        rows.iter().map(|r| job_json(&r.job, r.project_name.as_deref().unwrap_or(&r.job.project))).collect();
    let next = (rows.len() == usize::try_from(JOBS_PAGE).unwrap_or(usize::MAX))
        .then(|| rows.last().map(|r| r.job.id.to_string()))
        .flatten();
    json_answer(&headers, &types::JobPage { items, next }.to_value())
}

/// The job and its dashboard project's name (its host project's name without one).
async fn find_job(state: &AppState, id: &str) -> Result<(JobRow, String), Box<Response>> {
    let missing = || problem(StatusCode::NOT_FOUND, "not_found", "There's no such job.");
    let Ok(id) = id.parse::<i64>() else { return fail(missing()) };
    let job = match jobs::get(&state.db, id).await {
        Ok(Some(j)) => j,
        Ok(None) => return fail(missing()),
        Err(e) => return fail(server_error(&e)),
    };
    let name: Option<(String,)> =
        sqlx::query_as("SELECT name FROM projects WHERE host_id = $1 AND host_project = $2")
            .bind(job.host_id)
            .bind(&job.project)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| Box::new(server_error(&e)))?;
    let project = name.map_or_else(|| job.project.clone(), |(n,)| n);
    Ok((job, project))
}

#[utoipa::path(get, path = "/api/v1/jobs/{id}", params(("id" = i64, Path, description = "The job.")), responses((status = 200, body = types::JobDetail), (status = 401, description = "Not signed in.", body = types::Problem), (status = 404, description = "There's no such job.", body = types::Problem)))]
async fn job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let (job, project) = match find_job(&state, &id).await {
        Ok(found) => found,
        Err(r) => return *r,
    };
    let found = async {
        let live_before = jobs::live_before(&state.db, &job).await?;
        let server = jobs::host_name(&state.db, &job).await?;
        let running_job = jobs::other_unfinished(&state.db, &job).await?;
        Ok::<_, sqlx::Error>((live_before, server, running_job))
    };
    let (live_before, server, running_job) = match found.await {
        Ok(v) => v,
        Err(e) => return server_error(&e),
    };
    let detail = types::JobDetail {
        live_before,
        live_after: job.live.clone(),
        server,
        running_job,
        job: job_json(&job, &project),
    };
    json_answer(&headers, &detail.to_value())
}

/// Output lines per page of `/jobs/{id}/log/lines`.
pub const LOG_LINES_PAGE: i64 = 1000;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct LinesQuery {
    /// Lines after this one (the previous call's `next_seq`); from the start without it.
    #[serde(default = "before_first")]
    #[param(default = -1)]
    after_seq: i64,
}

const fn before_first() -> i64 {
    -1
}

/// A job's output line by line, each with its stream (`stdout` or `stderr`), after line
/// `after_seq`; `next_seq` is the cursor for the next call.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/log/lines", params(("id" = i64, Path, description = "The job."), LinesQuery), responses((status = 200, body = types::LogLines), (status = 401, description = "Not signed in.", body = types::Problem), (status = 404, description = "There's no such job.", body = types::Problem)))]
async fn log_lines(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(id): Path<String>,
    Query(q): Query<LinesQuery>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let (job, _) = match find_job(&state, &id).await {
        Ok(found) => found,
        Err(r) => return *r,
    };
    let rows = match jobs::logs_after(&state.db, job.id, q.after_seq, LOG_LINES_PAGE).await {
        Ok(rows) => rows,
        Err(e) => return server_error(&e),
    };
    let next_seq = rows.last().map_or(q.after_seq, |l| l.seq);
    let full = rows.len() == usize::try_from(LOG_LINES_PAGE).unwrap_or(usize::MAX);
    let done = !unfinished(&job.state) && !full;
    let lines: Vec<types::LogLine> = rows
        .iter()
        .map(|l| types::LogLine { seq: l.seq, stream: l.stream.clone(), text: l.line.clone() })
        .collect();
    json_answer(&headers, &types::LogLines { lines, next_seq, done }.to_value())
}

/// A job's output file name (pattern 7): `deploy-v1.5.0-vclubroom-prod-42.log`,
/// `rollback-v1.4.1-vclubroom-prod-53.log`, or without a version when there's none
/// (`rollback-vclubroom-prod-53.log`). Characters outside `[A-Za-z0-9._-]` become `_`.
fn log_file_name(job: &JobRow, project: &str) -> String {
    let version = jobs::target_version(job);
    let id = job.id.to_string();
    let parts: Vec<&str> = [Some(job.action.as_str()), version.as_deref(), Some(project), Some(id.as_str())]
        .into_iter()
        .flatten()
        .collect();
    let name: String = parts
        .join("-")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    format!("{name}.log")
}

/// A job's whole output as text to save, one line each in the host's order, streamed from
/// the database a page at a time. Lines aren't marked by stream (`/log/lines` gives that).
#[utoipa::path(
    get,
    path = "/api/v1/jobs/{id}/log.txt",
    params(("id" = i64, Path, description = "The job.")),
    responses(
        (
            status = 200,
            description = "The output so far, as a file to save: `Content-Disposition: attachment; filename=\"deploy-v1.5.0-vclubroom-prod-42.log\"` (`rollback-v1.4.1-…` for a rollback, without the version when there's none).",
            content_type = "text/plain; charset=utf-8",
            body = String,
            headers(("Content-Disposition" = String, description = "`attachment` with the file name."))
        ),
        (status = 401, description = "Not signed in.", body = types::Problem),
        (status = 404, description = "There's no such job.", body = types::Problem)
    )
)]
async fn log_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let (job, project) = match find_job(&state, &id).await {
        Ok(found) => found,
        Err(r) => return *r,
    };
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    let pool = state.db.clone();
    let job_id = job.id;
    tokio::spawn(async move {
        let mut after = -1;
        loop {
            let page = match jobs::log_text_page(&pool, job_id, after, LOG_LINES_PAGE).await {
                Ok(Some(page)) => page,
                Ok(None) => break,
                Err(e) => {
                    tracing::error!("API: cannot read the output of job {job_id}: {e}");
                    let _ = tx.send(Err(std::io::Error::other("the output couldn't be read"))).await;
                    break;
                }
            };
            let (text, last, more) = page;
            if tx.send(Ok(Bytes::from(text))).await.is_err() || !more {
                break;
            }
            after = last;
        }
    });
    let disposition = format!("attachment; filename=\"{}\"", log_file_name(&job, &project));
    let mut resp =
        axum::body::Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

#[derive(Debug, Deserialize)]
struct LogQuery {
    #[serde(default)]
    after: u64,
}

/// The piece of `text` from byte `after` (moved forward to a character boundary), at most
/// [`LOG_CHUNK`] bytes (cut back to a character boundary), and the offset after it.
fn log_piece(text: &str, after: u64) -> (&str, usize) {
    let mut start = usize::try_from(after).unwrap_or(usize::MAX).min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut end = start.saturating_add(LOG_CHUNK).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[start..end], end)
}

async fn log(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(id): Path<String>,
    Query(q): Query<LogQuery>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let (job, _) = match find_job(&state, &id).await {
        Ok(found) => found,
        Err(r) => return *r,
    };
    let lines = match jobs::logs(&state.db, job.id).await {
        Ok(lines) => lines,
        Err(e) => return server_error(&e),
    };
    let text = lines.iter().fold(String::new(), |mut t, l| {
        t.push_str(&l.line);
        t.push('\n');
        t
    });
    let (piece, offset) = log_piece(&text, q.after);
    let done = !unfinished(&job.state) && offset == text.len();
    json_answer(&headers, &json!({ "offset": offset, "text": piece, "done": done }))
}

// ---------- device keys and signed actions (CICD-B) ----------

fn json_status(status: StatusCode, value: &Value) -> Response {
    let mut resp = (status, [(header::CONTENT_TYPE, "application/json")], value.to_string()).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn record_action(
    state: &AppState,
    caller: &Caller,
    origin: &Origin,
    action: &str,
    target: &str,
    outcome: Outcome,
    detail: &str,
) {
    let detail = if caller.via_web {
        format!("from the web: {detail}")
    } else {
        format!("from the Halite app ({}): {detail}", caller.client_id)
    };
    let event = Event {
        actor: &caller.login,
        action,
        target: Some(target),
        outcome,
        address: origin.address.as_deref(),
        detail: Some(&detail),
    };
    audit::record(&state.db, event).await;
}

#[derive(Debug, Deserialize)]
struct NewKey {
    #[serde(default)]
    name: String,
    #[serde(default)]
    public_key: String,
}

async fn add_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    body: Bytes,
) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    if caller.via_web {
        return not_on_web();
    }
    let now = crate::ca::unix_now();
    if !caller
        .auth_time
        .is_some_and(|t| t <= now + 60 && now.saturating_sub(t) <= crate::device_keys::FRESH_SIGN_IN)
    {
        return problem(
            StatusCode::UNAUTHORIZED,
            "reauthentication_required",
            "Sign in again to add this phone.",
        );
    }
    let Ok(new) = serde_json::from_slice::<NewKey>(&body) else {
        return problem(StatusCode::BAD_REQUEST, "validation", "Send {name, public_key}.");
    };
    let Some(spki) = halite_oidc::jose::b64url_decode(&new.public_key) else {
        return field_problem("public_key", "public_key must be base64url.");
    };
    match crate::device_keys::add(&state.db, caller.user_id, &new.name, &spki).await {
        Ok(key_id) => {
            record_action(&state, &caller, &origin, "device_key.add", &key_id, Outcome::Ok, new.name.trim())
                .await;
            json_status(StatusCode::CREATED, &json!({ "key_id": key_id, "name": new.name.trim() }))
        }
        Err(crate::device_keys::KeyError::Db(e)) => server_error(&e),
        Err(crate::device_keys::KeyError::Invalid { field, message }) => field_problem(field, message),
        Err(e) => problem(StatusCode::BAD_REQUEST, "validation", &e.to_string()),
    }
}

fn key_json(k: &crate::device_keys::DeviceKey) -> Value {
    json!({ "key_id": k.key_id, "name": k.name, "created_at": k.created_at, "last_used_at": k.last_used_at })
}

/// The caller's own active device keys, newest first.
async fn key_list(State(state): State<AppState>, headers: HeaderMap, Client(origin): Client) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    match crate::device_keys::list(&state.db, caller.user_id).await {
        Ok(keys) => json_answer(&headers, &Value::Array(keys.iter().map(key_json).collect())),
        Err(e) => server_error(&e),
    }
}

/// One of the caller's active device keys: a phone checks its stored key still works
/// before asking for a fingerprint. A removed key and someone else's both answer 404.
async fn key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(key_id): Path<String>,
) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    match crate::device_keys::list(&state.db, caller.user_id).await {
        Ok(keys) => match keys.iter().find(|k| k.key_id == key_id) {
            Some(k) => json_answer(&headers, &key_json(k)),
            None => problem(StatusCode::NOT_FOUND, "not_found", "There's no such key."),
        },
        Err(e) => server_error(&e),
    }
}

async fn remove_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(key_id): Path<String>,
) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    match crate::device_keys::revoke(&state.db, caller.user_id, &key_id).await {
        Ok(true) => {
            record_action(&state, &caller, &origin, "device_key.remove", &key_id, Outcome::Ok, "removed")
                .await;
            let mut resp = StatusCode::NO_CONTENT.into_response();
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp
        }
        Ok(false) => problem(StatusCode::NOT_FOUND, "not_found", "There's no such key."),
        Err(e) => server_error(&e),
    }
}

async fn nonce(State(state): State<AppState>, headers: HeaderMap, Client(origin): Client) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    match crate::device_keys::new_nonce(&state.db, caller.user_id).await {
        Ok((nonce, expires_at)) => {
            json_status(StatusCode::OK, &json!({ "nonce": nonce, "expires_at": expires_at }))
        }
        Err(e) => server_error(&e),
    }
}

/// A checked signed request: its idempotency key and the digest that identifies it.
struct Signed {
    /// How it was confirmed, for the audit log: "signed by device key …" or "confirmed on the web".
    proof: String,
    idempotency_key: String,
    request_hash: String,
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty())
}

/// Checks the device signature, the nonce (used up) and the idempotency key.
async fn signed(
    state: &AppState,
    caller: &Caller,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    body: &[u8],
) -> Result<Signed, Box<Response>> {
    if caller.via_web {
        return web_signed(caller, headers, uri, body);
    }
    let unsigned =
        || fail(problem(StatusCode::UNAUTHORIZED, "device_signature_required", "Confirm on your phone."));
    let (Some(key_id), Some(nonce), Some(signature)) = (
        header_str(headers, "halite-device-key"),
        header_str(headers, "halite-nonce"),
        header_str(headers, "halite-signature"),
    ) else {
        return unsigned();
    };
    let Some(idempotency_key) = header_str(headers, "idempotency-key").filter(|k| k.len() <= 100) else {
        return fail(problem(
            StatusCode::BAD_REQUEST,
            "idempotency_key_required",
            "Send an Idempotency-Key.",
        ));
    };
    let point = match crate::device_keys::point_of(&state.db, caller.user_id, key_id).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            return fail(problem(
                StatusCode::UNAUTHORIZED,
                "unknown_device_key",
                "This phone's key isn't registered.",
            ));
        }
        Err(e) => return fail(server_error(&e)),
    };
    match crate::device_keys::take_nonce(&state.db, caller.user_id, nonce).await {
        Ok(true) => {}
        Ok(false) => {
            return fail(problem(
                StatusCode::UNAUTHORIZED,
                "nonce_expired",
                "That took too long. Try again.",
            ));
        }
        Err(e) => return fail(server_error(&e)),
    }
    let path = uri.path_and_query().map_or_else(|| uri.path().to_owned(), |pq| pq.as_str().to_owned());
    let input = crate::device_keys::signing_input("POST", &path, body, nonce, key_id, &caller.jti);
    let sig_ok = halite_oidc::jose::b64url_decode(signature)
        .is_some_and(|sig| crate::device_keys::verifies(&point, &input, &sig));
    if !sig_ok {
        return fail(problem(
            StatusCode::UNAUTHORIZED,
            "bad_signature",
            "The confirmation didn't check out.",
        ));
    }
    let _ = crate::device_keys::used(&state.db, key_id).await;
    Ok(Signed {
        proof: format!("signed by device key {key_id}"),
        idempotency_key: idempotency_key.to_owned(),
        request_hash: request_hash(&path, body),
    })
}

/// What identifies a request for its idempotency key: its path and body.
fn request_hash(path: &str, body: &[u8]) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("{path}\n").as_bytes().iter().chain(body).copied().collect::<Vec<u8>>().as_slice(),
    );
    halite_oidc::jose::b64url(digest.as_ref())
}

/// A signed action from the web frontend: the session must have passed a second-factor
/// check within the last few minutes (`POST /session/confirm`, or Halite ID again), and the
/// request still needs an idempotency key.
fn web_signed(
    caller: &Caller,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    body: &[u8],
) -> Result<Signed, Box<Response>> {
    if !caller.confirmed {
        return fail(problem(StatusCode::UNAUTHORIZED, "reauthentication_required", "Confirm it's you."));
    }
    let Some(idempotency_key) = header_str(headers, "idempotency-key").filter(|k| k.len() <= 100) else {
        return fail(problem(
            StatusCode::BAD_REQUEST,
            "idempotency_key_required",
            "Send an Idempotency-Key.",
        ));
    };
    let path = uri.path_and_query().map_or_else(|| uri.path().to_owned(), |pq| pq.as_str().to_owned());
    Ok(Signed {
        proof: "confirmed on the web with a recent second factor".to_owned(),
        idempotency_key: idempotency_key.to_owned(),
        request_hash: request_hash(&path, body),
    })
}

/// Runs a signed action once per idempotency key: an earlier answer is sent again.
async fn once<F, Fut>(state: &AppState, caller: &Caller, signed: &Signed, act: F) -> Response
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = (StatusCode, Value)>,
{
    match crate::device_keys::claim(&state.db, caller.user_id, &signed.idempotency_key, &signed.request_hash)
        .await
    {
        Ok(crate::device_keys::Earlier::Answered { status, body }) => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            let mut resp = (status, body).into_response();
            let content = if status.is_success() { "application/json" } else { "application/problem+json" };
            resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content));
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return resp;
        }
        Ok(crate::device_keys::Earlier::Conflict) => {
            return problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                "idempotency_key_reused",
                "That Idempotency-Key was used for another request.",
            );
        }
        Ok(crate::device_keys::Earlier::InProgress) => {
            return problem(
                StatusCode::CONFLICT,
                "in_progress",
                "That request is still being done; check its result in a moment.",
            );
        }
        Ok(crate::device_keys::Earlier::New) => {}
        Err(e) => return server_error(&e),
    }
    let (status, value) = act().await;
    // A server error gives the key back, so a retry runs; any other answer is kept.
    let kept = if status.is_server_error() {
        crate::device_keys::release(&state.db, caller.user_id, &signed.idempotency_key).await
    } else {
        let body = value.to_string();
        crate::device_keys::remember(
            &state.db,
            caller.user_id,
            &signed.idempotency_key,
            status.as_u16(),
            &body,
        )
        .await
    };
    if let Err(e) = kept {
        tracing::error!("API: cannot keep the answer for an idempotency key: {e}");
    }
    if status.is_success() {
        json_status(status, &value)
    } else {
        let mut resp = json_status(status, &value);
        resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/problem+json"));
        resp
    }
}

fn problem_value(status: StatusCode, code: &str, detail: &str) -> (StatusCode, Value) {
    (
        status,
        json!({ "type": "about:blank", "title": status.canonical_reason().unwrap_or("Error"), "status": status.as_u16(), "detail": detail, "code": code }),
    )
}

#[derive(Debug, Deserialize)]
struct ActionBody {
    #[serde(default)]
    version: String,
    #[serde(default)]
    confirm_major: bool,
    /// Admins only: deploy to a later chain stage without promotion (recorded).
    #[serde(default)]
    bypass_gates: bool,
}

/// The signed caller and request for a project action, or the answer to send.
async fn prepare(
    state: &AppState,
    headers: &HeaderMap,
    origin: &Origin,
    uri: &axum::http::Uri,
    body: &[u8],
    least: Role,
) -> Result<(Caller, Signed), Box<Response>> {
    let caller = caller(state, headers, origin).await?;
    if caller.role < least {
        let who = if least == Role::Admin { "admins" } else { "deployers and admins" };
        return fail(problem(
            StatusCode::FORBIDDEN,
            "insufficient_role",
            &format!("Only {who} can do this."),
        ));
    }
    let signed = signed(state, &caller, headers, uri, body).await?;
    Ok((caller, signed))
}

/// Starts a job and answers with it.
async fn start_job(
    state: &AppState,
    caller: &Caller,
    origin: &Origin,
    signed: &Signed,
    p: &ProjectRow,
    action: &jobs::Action,
) -> (StatusCode, Value) {
    let (Some(hub), Ok(project), Ok(by)) = (
        state.hub.as_ref(),
        p.host_project.parse::<halite_deploy_proto::ProjectName>(),
        caller.login.parse::<halite_deploy_proto::Login>(),
    ) else {
        return problem_value(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_available",
            "This control plane has no host connections.",
        );
    };
    let what = match action {
        jobs::Action::Deploy { version, .. } => format!("deploy {version} of {}", p.name),
        jobs::Action::Rollback => format!("rollback of {}", p.name),
        jobs::Action::Export { .. } => format!("data export of {}", p.name),
        jobs::Action::Import { .. } => format!("data import into {}", p.name),
    };
    match jobs::start(&state.db, hub, p.host_id, &project, action, &by).await {
        Ok(id) => {
            hub.job_changed(i64::try_from(id).ok());
            let detail = format!("{what}, {}", signed.proof);
            record_action(state, caller, origin, "job.start.app", &format!("job {id}"), Outcome::Ok, &detail)
                .await;
            match jobs::get(&state.db, i64::try_from(id).unwrap_or_default()).await {
                Ok(Some(job)) => (StatusCode::ACCEPTED, job_json(&job, &p.name).to_value()),
                _ => (StatusCode::ACCEPTED, json!({ "id": id })),
            }
        }
        Err(e @ jobs::StartError::Busy { job, .. }) => {
            let (status, mut value) = problem_value(StatusCode::CONFLICT, "conflict", &e.to_string());
            // C-4: the job in the way, for "See job 61".
            if let Some(id) = job {
                value["job_id"] = json!(id);
            }
            (status, value)
        }
        Err(
            e @ (jobs::StartError::Offline(_)
            | jobs::StartError::NotSent(_)
            | jobs::StartError::UnknownProject { .. }),
        ) => problem_value(StatusCode::CONFLICT, "conflict", &e.to_string()),
        Err(e) => {
            tracing::error!("API: cannot start a job: {e}");
            problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "The job couldn't be recorded.")
        }
    }
}

async fn deploy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Deployer).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let Ok(req) = serde_json::from_slice::<ActionBody>(&body) else {
            return problem_value(StatusCode::BAD_REQUEST, "validation", "Send {version, confirm_major}.");
        };
        let p = match projects::find(&state.db, &name).await {
            Ok(Some(p)) => p,
            Ok(None) => return problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such project."),
            Err(e) => {
                tracing::error!("API: {e}");
                return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
            }
        };
        let Ok(version) = req.version.parse::<halite_deploy_proto::Version>() else {
            return field_problem_value("version", "That isn't a release version (vX.Y.Z).");
        };
        let candidates = crate::chains::accepts_candidates(&state.db, &p).await.unwrap_or(false);
        if version.is_candidate() && !candidates {
            return field_problem_value("version", crate::chains::CANDIDATES_ONLY_ON_QA);
        }
        let images: Vec<String> = serde_json::from_str(&p.images).unwrap_or_default();
        let known = crate::versions::get(
            &state.db,
            &state.registry,
            state.keys.as_deref(),
            p.id,
            &images,
            false,
            candidates,
        )
        .await;
        if !known.versions.contains(&version) {
            return field_problem_value("version", "There's no such version.");
        }
        let live_major = p
            .live
            .as_deref()
            .and_then(|l| l.parse::<halite_deploy_proto::Version>().ok())
            .map(halite_deploy_proto::Version::major);
        if live_major.is_some_and(|m| version.major() != m) && !req.confirm_major {
            return problem_value(
                StatusCode::CONFLICT,
                "major_confirmation_required",
                "Confirm the major-version change.",
            );
        }
        if let Some(step) = crate::gates::step_to(&state.db, &p).await.ok().flatten() {
            if caller.role < Role::Admin {
                return problem_value(
                    StatusCode::CONFLICT,
                    "promotion_required",
                    &format!(
                        "{} is a later stage of chain {}: versions arrive by promotion from {}.",
                        p.name, step.chain.name, step.from.name
                    ),
                );
            }
            if !req.bypass_gates {
                return problem_value(
                    StatusCode::CONFLICT,
                    "bypass_confirmation_required",
                    "This is a later chain stage: send bypass_gates to skip the gates (recorded).",
                );
            }
            let now = crate::ca::unix_now();
            let fresh = caller.confirmed
                || caller.auth_time.is_some_and(|t| {
                    t <= now + 60 && now.saturating_sub(t) <= crate::accounts::CONFIRM_FOR.unsigned_abs()
                });
            if !fresh {
                return problem_value(
                    StatusCode::UNAUTHORIZED,
                    "reauthentication_required",
                    "Skipping the gates needs a fresh sign-in with your second factor: sign in again (prompt=login).",
                );
            }
            let detail =
                format!("{version}, not promoted from {} (chain {})", step.from.name, step.chain.name);
            record_action(&state, &caller, &origin, "chain.bypass", &p.name, Outcome::Ok, &detail).await;
        }
        start_job(
            &state,
            &caller,
            &origin,
            &signed,
            &p,
            &jobs::Action::Deploy { version, major: req.confirm_major },
        )
        .await
    })
    .await
}

async fn rollback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Deployer).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let Ok(req) = serde_json::from_slice::<ActionBody>(&body) else {
            return problem_value(StatusCode::BAD_REQUEST, "validation", "Send {version, confirm_major}.");
        };
        let p = match projects::find(&state.db, &name).await {
            Ok(Some(p)) => p,
            Ok(None) => return problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such project."),
            Err(e) => {
                tracing::error!("API: {e}");
                return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
            }
        };
        // A rollback returns to the version before the live one; the signed request names
        // it, so it's done only if that's still the version it would return to.
        let previous = rollback_target(&state, &p).await;
        if previous.as_deref() != Some(req.version.as_str()) {
            let detail = previous.map_or_else(
                || "There's no earlier version to roll back to.".to_owned(),
                |v| format!("A rollback now returns to {v}, not {}.", req.version),
            );
            return problem_value(StatusCode::CONFLICT, "rollback_target_changed", &detail);
        }
        let back_major =
            req.version.parse::<halite_deploy_proto::Version>().ok().map(halite_deploy_proto::Version::major);
        let live_major = p
            .live
            .as_deref()
            .and_then(|l| l.parse::<halite_deploy_proto::Version>().ok())
            .map(halite_deploy_proto::Version::major);
        if back_major.is_some() && live_major.is_some() && back_major != live_major && !req.confirm_major {
            return problem_value(
                StatusCode::CONFLICT,
                "major_confirmation_required",
                "Confirm the major-version change.",
            );
        }
        start_job(&state, &caller, &origin, &signed, &p, &jobs::Action::Rollback).await
    })
    .await
}

#[derive(Debug, Deserialize)]
struct GateBody {
    #[serde(default)]
    version: String,
    #[serde(default)]
    confirm_major: bool,
}

/// The step to the project `name` and the version a promotion request names.
async fn gate_request(
    state: &AppState,
    name: &str,
    body: &[u8],
) -> Result<(crate::gates::Step, halite_deploy_proto::Version, bool), (StatusCode, Value)> {
    let Ok(req) = serde_json::from_slice::<GateBody>(body) else {
        return Err(problem_value(StatusCode::BAD_REQUEST, "validation", "Send {version, confirm_major}."));
    };
    let to = match projects::find(&state.db, name).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Err(problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such project."));
        }
        Err(e) => {
            tracing::error!("API: {e}");
            return Err(problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again."));
        }
    };
    let step = match crate::gates::step_to(&state.db, &to).await {
        Ok(Some(step)) => step,
        Ok(None) => {
            return Err(problem_value(
                StatusCode::CONFLICT,
                "not_a_later_stage",
                &format!("{name} isn't a later stage of a chain: nothing is promoted to it."),
            ));
        }
        Err(e) => {
            tracing::error!("API: {e}");
            return Err(problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again."));
        }
    };
    let Ok(version) = req.version.parse::<halite_deploy_proto::Version>() else {
        return Err(field_problem_value("version", "That isn't a release version (vX.Y.Z)."));
    };
    Ok((step, version, req.confirm_major))
}

async fn approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Deployer).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let (step, version, _) = match gate_request(&state, &name, &body).await {
            Ok(ok) => ok,
            Err(answer) => return answer,
        };
        if let Some(why) = crate::gates::may_approve(&step.chain, caller.role) {
            return problem_value(StatusCode::FORBIDDEN, "insufficient_role", &why);
        }
        match crate::gates::approve(&state.db, &step, version, &caller.login, caller.role).await {
            Ok(new) => {
                if new {
                    let detail = format!("{version} from {}, {}", step.from.name, signed.proof);
                    record_action(&state, &caller, &origin, "chain.approve", &step.to.name, Outcome::Ok, &detail)
                        .await;
                }
                match crate::gates::approval(&state.db, &step.to, version).await {
                    Ok(Some(a)) => (
                        StatusCode::OK,
                        json!({ "project": step.to.name, "version": version.to_string(), "approved_by": a.by, "approved_at": a.at, "new": new }),
                    ),
                    _ => problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again."),
                }
            }
            Err(crate::gates::GateError::Refused(why)) => {
                let detail = format!("{version}: {why}");
                record_action(&state, &caller, &origin, "chain.approve", &step.to.name, Outcome::Denied, &detail)
                    .await;
                problem_value(StatusCode::CONFLICT, "gate_not_passed", &why)
            }
            Err(crate::gates::GateError::Db(e)) => {
                tracing::error!("API: cannot approve: {e}");
                problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.")
            }
        }
    })
    .await
}

async fn promote(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Deployer).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let (step, version, confirm_major) = match gate_request(&state, &name, &body).await {
            Ok(ok) => ok,
            Err(answer) => return answer,
        };
        let denied = |code: &'static str, why: String| {
            let (state, caller, origin, to) = (&state, &caller, &origin, step.to.name.clone());
            async move {
                let detail = format!("{version}: {why}");
                record_action(state, caller, origin, "chain.promote", &to, Outcome::Denied, &detail).await;
                problem_value(StatusCode::CONFLICT, code, &why)
            }
        };
        let live_major = step
            .to
            .live
            .as_deref()
            .and_then(|l| l.parse::<halite_deploy_proto::Version>().ok())
            .map(halite_deploy_proto::Version::major);
        if live_major.is_some_and(|m| m != version.major()) && !confirm_major {
            return problem_value(
                StatusCode::CONFLICT,
                "major_confirmation_required",
                "Confirm the major-version change.",
            );
        }
        // The approval must be newer than the version's last arrival on the stage before.
        match crate::gates::report(&state.db, &step).await {
            Ok(r) if r.approval.is_some() => {}
            Ok(_) => {
                return denied("not_approved", format!("{version} isn't approved for {} yet.", step.to.name))
                    .await;
            }
            Err(e) => {
                tracing::error!("API: {e}");
                return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
            }
        }
        match crate::gates::check_promotion(&state.db, state.hub.as_deref(), &step, version, true).await {
            Ok(()) => {}
            Err(crate::gates::GateError::Refused(why)) => return denied("gate_not_passed", why).await,
            Err(crate::gates::GateError::Db(e)) => {
                tracing::error!("API: cannot check a promotion: {e}");
                return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
            }
        }
        let answer = start_job(
            &state,
            &caller,
            &origin,
            &signed,
            &step.to,
            &jobs::Action::Deploy { version, major: confirm_major },
        )
        .await;
        if answer.0 == StatusCode::ACCEPTED {
            let job = answer.1["id"].to_string();
            let detail = format!("{version} from {}: job {job}", step.from.name);
            record_action(&state, &caller, &origin, "chain.promote", &step.to.name, Outcome::Ok, &detail)
                .await;
        }
        answer
    })
    .await
}

#[derive(Debug, Deserialize)]
struct ConfirmRequest {
    code: String,
}

/// The web's "Confirm it's you" (pattern 2): a fresh authenticator code marks the session as
/// confirmed for a few minutes ([`accounts::CONFIRM_FOR`]), which signed actions from the web
/// need. Local accounts only; a Halite ID account confirms there (`/auth/again`).
async fn confirm_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    body: Bytes,
) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    if !caller.via_web {
        return problem(StatusCode::FORBIDDEN, "web_only", "Only the web confirms this way.");
    }
    let Some((token, _)) = crate::signin::current(&state, &headers).await else {
        return problem(StatusCode::UNAUTHORIZED, "invalid_token", "Sign in again.");
    };
    match accounts::uses_halite_id(&state.db, caller.user_id).await {
        Ok(true) => {
            return problem(
                StatusCode::CONFLICT,
                "confirm_with_halite_id",
                "Confirm it's you with Halite ID.",
            );
        }
        Ok(false) => {}
        Err(e) => return server_error(&e),
    }
    if let Err(s) = state.api_limits.take(&format!("confirm:{}", caller.user_id), CONFIRM_ATTEMPTS) {
        return limited(s);
    }
    let Ok(req) = serde_json::from_slice::<ConfirmRequest>(&body) else {
        return field_problem("code", "Enter the 6-digit code from your authenticator app.");
    };
    match accounts::confirm_with_code(&state.db, &token, caller.user_id, req.code.trim()).await {
        Ok(()) => {
            record_action(
                &state,
                &caller,
                &origin,
                "session.confirm",
                &caller.login,
                Outcome::Ok,
                "a fresh code",
            )
            .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(accounts::AccountError::SignIn) => {
            record_action(
                &state,
                &caller,
                &origin,
                "session.confirm",
                &caller.login,
                Outcome::Denied,
                "wrong code",
            )
            .await;
            field_problem("code", "That code didn't work. Enter the current one from your authenticator app.")
        }
        Err(e) => server_error(&e),
    }
}

/// The web's Sign out: ends the session whose cookie the frontend forwards, as the dashboard's
/// own `POST /logout` does (that one needs the form's CSRF token; here the frontend secret
/// stands in for it). The frontend clears the cookie and sends the person to sign in.
async fn end_session(State(state): State<AppState>, headers: HeaderMap, Client(origin): Client) -> Response {
    let caller = match caller(&state, &headers, &origin).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    if !caller.via_web {
        return problem(StatusCode::FORBIDDEN, "web_only", "Only the web signs out this way.");
    }
    let Some((token, _)) = crate::signin::current(&state, &headers).await else {
        return problem(StatusCode::UNAUTHORIZED, "invalid_token", "Sign in again.");
    };
    if let Err(e) = accounts::sign_out(&state.db, &token).await {
        return server_error(&e);
    }
    let event = Event {
        actor: &caller.login,
        action: "signout",
        target: None,
        outcome: Outcome::Ok,
        address: origin.address.as_deref(),
        detail: Some("from the web"),
    };
    audit::record(&state.db, event).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn abandon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Admin).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let Ok(job_id) = id.parse::<i64>() else {
            return problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such job.");
        };
        match jobs::abandon(&state.db, job_id, &caller.login).await {
            Ok(true) => {
                if let Some(hub) = &state.hub {
                    hub.job_changed(Some(job_id));
                }
                let detail = format!("abandoned, {}", signed.proof);
                record_action(
                    &state,
                    &caller,
                    &origin,
                    "job.abandon",
                    &format!("job {job_id}"),
                    Outcome::Ok,
                    &detail,
                )
                .await;
                match find_job(&state, &id).await {
                    Ok((job, project)) => (StatusCode::OK, job_json(&job, &project).to_value()),
                    Err(_) => (StatusCode::OK, json!({ "id": job_id })),
                }
            }
            Ok(false) => match jobs::get(&state.db, job_id).await {
                Ok(Some(_)) => problem_value(
                    StatusCode::CONFLICT,
                    "conflict",
                    "Only a job whose host lost contact can be abandoned.",
                ),
                _ => problem_value(StatusCode::NOT_FOUND, "not_found", "There's no such job."),
            },
            Err(e) => {
                tracing::error!("API: {e}");
                problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.")
            }
        }
    })
    .await
}

/// A changelog for the app: what it belongs to, its releases (newest upload first), and
/// the latest upload failure if no upload has succeeded since (E8-S2).
async fn changelog_json(state: &AppState, c: &crate::changelogs::Changelog) -> Result<Value, sqlx::Error> {
    let releases = crate::changelogs::releases(&state.db, c.id).await?;
    let failure = crate::changelogs::last_failure(&state.db, c.id).await?;
    Ok(json!({
        "slug": c.slug,
        "chain": c.chain,
        "projects": c.projects,
        "releases": releases.iter().map(|r| json!({
            "version": r.version,
            "date": r.date,
            "entries": r.entries,
            "breaking": r.breaking,
            "uploaded_by": r.uploaded_by,
            "uploaded_at": r.uploaded_at,
            "reopened_at": r.reopened_at,
        })).collect::<Vec<_>>(),
        "last_failure": failure.map(|f| json!({ "version": f.version, "reason": f.reason, "at": f.at })),
    }))
}

async fn changelog(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(slug): Path<String>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    match crate::changelogs::by_slug(&state.db, &slug).await {
        Ok(Some(c)) => match changelog_json(&state, &c).await {
            Ok(v) => json_answer(&headers, &v),
            Err(e) => server_error(&e),
        },
        Ok(None) => problem(StatusCode::NOT_FOUND, "not_found", "There's no changelog with this name."),
        Err(e) => server_error(&e),
    }
}

/// The changelog a project shows (its chain's, or its own).
async fn project_changelog(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    match crate::changelogs::of_project(&state.db, &name).await {
        Ok(Some(c)) => match changelog_json(&state, &c).await {
            Ok(v) => json_answer(&headers, &v),
            Err(e) => server_error(&e),
        },
        Ok(None) => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "This project has no changelog yet. An admin makes one with its first upload token.",
        ),
        Err(e) => server_error(&e),
    }
}

/// One release as uploaded (`release` is halite-changelog's JSON, format 1).
async fn changelog_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path((slug, version)): Path<(String, String)>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let c = match crate::changelogs::by_slug(&state.db, &slug).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return problem(StatusCode::NOT_FOUND, "not_found", "There's no changelog with this name.");
        }
        Err(e) => return server_error(&e),
    };
    match crate::changelogs::release(&state.db, c.id, &version).await {
        Ok(Some((row, release))) => {
            let release: Value = serde_json::from_str(&release).unwrap_or(Value::Null);
            json_answer(
                &headers,
                &json!({
                    "version": row.version,
                    "uploaded_by": row.uploaded_by,
                    "uploaded_at": row.uploaded_at,
                    "reopened_at": row.reopened_at,
                    "release": release,
                }),
            )
        }
        Ok(None) => problem(StatusCode::NOT_FOUND, "not_found", "This changelog has no such version."),
        Err(e) => server_error(&e),
    }
}

/// Reopens a published version so CI may upload it again (admins, signed).
async fn reopen_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    OriginalUri(uri): OriginalUri,
    Path((slug, version)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let (caller, signed) = match prepare(&state, &headers, &origin, &uri, &body, Role::Admin).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    once(&state, &caller, &signed, || async {
        let c = match crate::changelogs::by_slug(&state.db, &slug).await {
            Ok(Some(c)) => c,
            Ok(None) => {
                return problem_value(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "There's no changelog with this name.",
                );
            }
            Err(e) => {
                tracing::error!("API: {e}");
                return problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.");
            }
        };
        match crate::changelogs::reopen(&state.db, c.id, &version).await {
            Ok(true) => {
                let detail = format!("{version} may be uploaded again, {}", signed.proof);
                let target = format!("changelog {}", c.slug);
                record_action(&state, &caller, &origin, "changelog.reopen", &target, Outcome::Ok, &detail)
                    .await;
                (StatusCode::OK, json!({ "slug": c.slug, "version": version, "reopened": true }))
            }
            Ok(false) => {
                problem_value(StatusCode::NOT_FOUND, "not_found", "This changelog has no such version.")
            }
            Err(e) => {
                tracing::error!("API: {e}");
                problem_value(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.")
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_pieces_follow_character_boundaries() {
        let text = "héllo\nwörld\n";
        assert_eq!(log_piece(text, 0), (text, text.len()));
        assert_eq!(log_piece(text, 2), (&text[3..], text.len()), "inside é: moved past it");
        assert_eq!(log_piece(text, 99), ("", text.len()));
        let long = "é".repeat(LOG_CHUNK);
        let (piece, end) = log_piece(&long, 0);
        assert!(piece.len() <= LOG_CHUNK && long.is_char_boundary(end) && end == piece.len());
    }

    #[test]
    fn the_limit_counts_per_key() {
        let limits = Limits::default();
        for _ in 0..3 {
            assert!(limits.take("a", 3).is_ok());
        }
        assert!(limits.take("a", 3).is_err());
        assert!(limits.take("b", 3).is_ok(), "another key");
    }

    #[test]
    fn bearer_tokens_are_read_case_insensitively() {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("bearer abc"));
        assert_eq!(bearer(&h), Some("abc"));
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(bearer(&h), None);
    }
}

/// The API's read paths, described for `halite-deploy openapi` (plan section 9).
#[derive(utoipa::OpenApi)]
#[openapi(
    info(
        title = "Halite Deploy API",
        version = "1",
        description = "Read with a bearer token, or as the web frontend: the frontend secret plus the person's session cookie."
    ),
    paths(me, servers, project_list, project, job_list, job, log_lines, log_download),
    components(schemas(types::FieldError))
)]
struct ReadApi;

/// The OpenAPI document of the API's read paths, as pretty JSON with a final newline. The web
/// frontend's types are generated from it (`web/lib/api`).
#[must_use]
pub fn openapi_json() -> String {
    use utoipa::OpenApi as _;
    let mut json = ReadApi::openapi().to_pretty_json().unwrap_or_default();
    json.push('\n');
    json
}
