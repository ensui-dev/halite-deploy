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
//! - **Errors** are RFC 9457 problem documents (`application/problem+json`) with a `code`
//!   the app acts on: `invalid_token` (401, also in `WWW-Authenticate`: renew the token),
//!   `second_factor_required`, `no_role`, `account_refused` (403), `not_found` (404),
//!   `rate_limited` (429, with `Retry-After`), `not_available` (404, no Halite ID here).
//! - **Polling:** every answer has an `ETag`; `If-None-Match` with it gets `304` and no
//!   body. Answers are private and must be revalidated.
//! - **Rate limits:** per account, and per address for refused tokens.
//!
//! Deploying, rolling back and abandoning need a device signature (D40) and come with
//! story CICD-B.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::accounts::{self, Origin, Role, SsoAccount};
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
const WINDOW: Duration = Duration::from_mins(1);

/// Fixed-window request counters for the API.
#[derive(Debug, Default)]
pub struct Limits {
    counts: Mutex<HashMap<String, (Instant, u32)>>,
}

impl Limits {
    /// Counts a request for `key`; `Err(seconds)` until the window ends once over `max`.
    fn take(&self, key: &str, max: u32) -> Result<(), u64> {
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
        .route("/servers", get(servers))
        .route("/projects", get(project_list))
        .route("/projects/{name}", get(project))
        .route("/jobs", get(job_list))
        .route("/jobs/{id}", get(job))
        .route("/jobs/{id}/log", get(log))
        .fallback(|| async { problem(StatusCode::NOT_FOUND, "not_found", "There's nothing here.") });
    Router::new().nest("/api/v1", v1)
}

/// An RFC 9457 problem document with the app's `code`.
fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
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

fn limited(seconds: u64) -> Response {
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
    /// The account's login.
    pub login: String,
    /// Its role (as stored: the owner and the local admin keep theirs).
    pub role: Role,
    /// The app the token was issued to.
    pub client_id: String,
    /// The token's ID (device signatures cover it, CICD-B).
    pub jti: String,
}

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
            "Halite CI/CD needs a sign-in with a second factor. Sign in to Halite ID again with one.",
        ));
    }
    let Some(role) = crate::sso::best_role(&at.roles) else {
        return fail(problem(
            StatusCode::FORBIDDEN,
            "no_role",
            "Your Halite ID account has no role in Halite CI/CD.",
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
    Ok(Caller { login, role, client_id: at.client_id, jti: at.jti })
}

fn server_error(e: &impl std::fmt::Display) -> Response {
    tracing::error!("API: {e}");
    problem(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "Try again.")
}

fn unfinished(state: &str) -> bool {
    matches!(state, "sent" | "running" | "lost")
}

fn job_json(job: &JobRow, project: &str) -> Value {
    json!({
        "id": job.id,
        "project": project,
        "kind": job.action,
        "version": job.version.as_deref().unwrap_or(""),
        "state": job.state,
        "by": job.requested_by,
        "started_at": job.started_at.unwrap_or(job.created_at),
        "finished_at": job.finished_at,
        "message": job.message,
    })
}

async fn project_json(state: &AppState, p: &ProjectRow) -> Result<(Value, Vec<JobRow>), sqlx::Error> {
    let history = jobs::history(&state.db, p.agent_id, &p.agent_project, 20).await?;
    let last = history
        .iter()
        .find(|j| !unfinished(&j.state))
        .map(|j| json!({ "job_id": j.id, "at": j.finished_at.unwrap_or(j.created_at), "outcome": j.state }));
    let value = json!({
        "name": p.name,
        "server": p.agent_name,
        "current_version": p.live,
        "last_deploy": last,
    });
    Ok((value, history))
}

async fn servers(State(state): State<AppState>, headers: HeaderMap, Client(origin): Client) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let connected: Vec<i64> =
        state.hub.as_ref().map_or_else(Vec::new, |h| h.connected().iter().map(|c| c.id).collect());
    let all = match crate::agents::list(&state.db).await {
        Ok(all) => all,
        Err(e) => return server_error(&e),
    };
    let list: Vec<Value> = all
        .iter()
        .filter(|a| a.revoked_at.is_none())
        .map(|a| {
            json!({
                "name": a.name,
                "online": connected.contains(&a.id),
                "agent_version": a.agent_version,
                "last_seen": a.last_seen_at,
            })
        })
        .collect();
    json_answer(&headers, &Value::Array(list))
}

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
    json_answer(&headers, &Value::Array(list))
}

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
    let (mut value, history) = match project_json(&state, &p).await {
        Ok(ok) => ok,
        Err(e) => return server_error(&e),
    };
    let images: Vec<String> = serde_json::from_str(&p.images).unwrap_or_default();
    let versions =
        crate::versions::get(&state.db, &state.registry, state.keys.as_deref(), p.id, &images, false).await;
    let live_major = p
        .live
        .as_deref()
        .and_then(|l| l.parse::<halite_cicd_proto::Version>().ok())
        .map(halite_cicd_proto::Version::major);
    value["versions"] = versions
        .versions
        .iter()
        .map(|v| {
            json!({
                "version": v.to_string(),
                "published_at": Value::Null,
                "major_from_current": live_major.is_some_and(|m| m != v.major()),
            })
        })
        .collect();
    value["versions_error"] = json!(versions.error);
    value["history"] = history.iter().map(|j| job_json(j, &p.name)).collect();
    json_answer(&headers, &value)
}

#[derive(Debug, Deserialize)]
struct JobsQuery {
    #[serde(default)]
    before: Option<i64>,
}

async fn job_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Query(q): Query<JobsQuery>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    let filter = jobs::Filter { before: q.before, ..jobs::Filter::default() };
    let rows = match jobs::search(&state.db, &filter, JOBS_PAGE).await {
        Ok(rows) => rows,
        Err(e) => return server_error(&e),
    };
    let items: Vec<Value> =
        rows.iter().map(|r| job_json(&r.job, r.project_name.as_deref().unwrap_or(&r.job.project))).collect();
    let next = (rows.len() == usize::try_from(JOBS_PAGE).unwrap_or(usize::MAX))
        .then(|| rows.last().map(|r| r.job.id.to_string()))
        .flatten();
    json_answer(&headers, &json!({ "items": items, "next": next }))
}

/// The job and its dashboard project's name (its agent project's name without one).
async fn find_job(state: &AppState, id: &str) -> Result<(JobRow, String), Box<Response>> {
    let missing = || problem(StatusCode::NOT_FOUND, "not_found", "There's no such job.");
    let Ok(id) = id.parse::<i64>() else { return fail(missing()) };
    let job = match jobs::get(&state.db, id).await {
        Ok(Some(j)) => j,
        Ok(None) => return fail(missing()),
        Err(e) => return fail(server_error(&e)),
    };
    let name: Option<(String,)> =
        sqlx::query_as("SELECT name FROM projects WHERE agent_id = $1 AND agent_project = $2")
            .bind(job.agent_id)
            .bind(&job.project)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| Box::new(server_error(&e)))?;
    let project = name.map_or_else(|| job.project.clone(), |(n,)| n);
    Ok((job, project))
}

async fn job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = caller(&state, &headers, &origin).await {
        return *r;
    }
    match find_job(&state, &id).await {
        Ok((job, project)) => json_answer(&headers, &job_json(&job, &project)),
        Err(r) => *r,
    }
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
