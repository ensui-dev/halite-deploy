//! Deploying and rolling back from the dashboard, and the job page with its output
//! streaming live over server-sent events. Lost jobs can be abandoned by admins.

use std::convert::Infallible;
use std::time::Duration;

use axum::Form;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use halite_deploy_proto::{Login, ProjectName, Version};
use maud::{Markup, html};
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tokio_stream::wrappers::ReceiverStream;

use crate::accounts::{Role, Session};
use crate::audit::{self, Event as AuditEvent, Outcome};
use crate::ca::unix_now;
use crate::jobs::{self, Action, JobRow, LogRow, StartError};
use crate::projects::{self, ProjectRow};
use crate::servers::require;
use crate::signin::{self, Client};
use crate::ui::{self, Nav, Tone};
use crate::web::{AppState, html_response};

/// Most lines sent in one event.
const LINES_PER_EVENT: i64 = 500;
/// How often a live job stream re-checks the session while nothing happens.
const SESSION_CHECK: Duration = Duration::from_secs(30);

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects/{name}/deploy", post(deploy))
        .route("/projects/{name}/rollback", post(rollback))
        .route("/jobs/{id}", get(job_page))
        .route("/jobs/{id}/events", get(job_events))
        .route("/jobs/{id}/abandon", post(abandon))
}

/// What the versions list needs to offer deploys.
#[derive(Debug, Clone)]
pub struct DeployCtx {
    /// The session's CSRF token.
    pub csrf: String,
    /// The project's host is connected.
    pub online: bool,
    /// The project's unfinished job, if any.
    pub active: Option<i64>,
    /// The live version's major part, when the live version is a release.
    pub live_major: Option<u16>,
    /// For a later stage of a chain (E7-S4b): where versions come from, and whether this
    /// session may skip the gates.
    pub later_stage: Option<LaterStage>,
}

/// A later chain stage, as seen by one session.
#[derive(Debug, Clone)]
pub struct LaterStage {
    /// The stage versions are promoted from.
    pub from: String,
    /// The session is an admin's (who may skip the gates, recorded).
    pub admin: bool,
    /// The session passed a second-factor check within the last few minutes.
    pub confirmed: bool,
    /// The account signs in through Halite ID (it confirms there, not with a code here).
    pub halite_id: bool,
}

impl DeployCtx {
    /// The context for a deployer (or admin) looking at this project; `None` for viewers.
    pub async fn for_session(state: &AppState, session: &Session, p: &ProjectRow) -> Option<Self> {
        if session.user.role() < Role::Deployer {
            return None;
        }
        let online = state.hub.as_ref().is_some_and(|h| h.connected().iter().any(|c| c.id == p.host_id));
        let active = jobs::active(&state.db, p.host_id, &p.host_project).await.ok().flatten().map(|j| j.id);
        let live_major = p.live.as_deref().and_then(|l| l.parse::<Version>().ok()).map(Version::major);
        let later_stage = match crate::gates::step_to(&state.db, p).await.ok().flatten() {
            Some(step) => Some(LaterStage {
                from: step.from.name,
                admin: session.user.role() >= Role::Admin,
                confirmed: session.recently_confirmed(),
                halite_id: crate::accounts::uses_halite_id(&state.db, session.user.id).await.unwrap_or(false),
            }),
            None => None,
        };
        Some(Self { csrf: session.csrf.clone(), online, active, live_major, later_stage })
    }

    /// Whether new jobs can start now.
    #[must_use]
    pub const fn ready(&self) -> bool {
        self.online && self.active.is_none()
    }

    /// For an admin on a later chain stage who must confirm through Halite ID before
    /// skipping the gates: the way to do it.
    #[must_use]
    pub fn bypass_note(&self, project: &str) -> Option<Markup> {
        self.later_stage.as_ref().filter(|l| l.admin && !l.confirmed && l.halite_id).map(|_| {
            html! {
                "To deploy here without promotion, " a href=(format!("/auth/again?next=/projects/{project}")) { "confirm it's you with Halite ID" } " first (your second factor, again)."
            }
        })
    }

    /// Why jobs can't start now, if they can't.
    #[must_use]
    pub fn blocked(&self) -> Option<Markup> {
        if let Some(id) = self.active {
            Some(html! { "A job is still running: " a href=(format!("/jobs/{id}")) { "job " (id) } "." })
        } else if !self.online {
            Some(html! { "The server is offline; deploys need its host connected." })
        } else {
            None
        }
    }
}

/// The deploy control for one version row.
#[must_use]
pub fn deploy_cell(project: &str, version: Version, live: bool, ctx: &DeployCtx) -> Markup {
    let stage_blocks = ctx.later_stage.as_ref().is_some_and(|l| !l.admin || (!l.confirmed && l.halite_id));
    if live || !ctx.ready() || stage_blocks {
        return html! {};
    }
    let major = ctx.live_major.is_some_and(|m| version.major() != m);
    html! {
        form.inline method="post" action=(format!("/projects/{project}/deploy")) {
            input type="hidden" name="_csrf" value=(ctx.csrf);
            input type="hidden" name="version" value=(version.to_string());
            @if major {
                label.check {
                    input type="checkbox" name="major" value="1" required;
                    " Another major version than the live one: its review is done"
                }
            }
            @if let Some(l) = &ctx.later_stage {
                label.check {
                    input type="checkbox" name="bypass" value="1" required;
                    " Skip the chain's gates (not promoted from " (l.from) "; recorded in the audit log)"
                }
                @if !l.confirmed {
                    label { "Authenticator code" input name="code" inputmode="numeric" autocomplete="one-time-code" pattern="[0-9]{6}" required; }
                }
            }
            button type="submit" { "Deploy" }
        }
    }
}

#[derive(Debug, Deserialize)]
struct DeployForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    major: Option<String>,
    #[serde(default)]
    bypass: Option<String>,
    #[serde(default)]
    code: String,
}

/// A page saying a job wasn't started, and why.
pub(crate) fn refuse(
    session: &Session,
    status: StatusCode,
    project: Option<&str>,
    message: &str,
) -> Response {
    let body = html! {
        h1 { "Not started" }
        p.error role="alert" { (message) }
        @if let Some(p) = project { p { a href=(format!("/projects/{p}")) { "Back to " (p) } } }
    };
    html_response(status, ui::app_page("Not started", session, Nav::Projects, &body))
}

/// The session, if it may start jobs (deployer or admin, CSRF token matching).
async fn deployer(state: &AppState, headers: &HeaderMap, csrf: &str) -> Result<Session, Box<Response>> {
    let session = require(state, headers).await?;
    let given = if csrf.is_empty() {
        headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("")
    } else {
        csrf
    };
    if !signin::csrf_ok(&session, given) {
        let refused =
            (StatusCode::FORBIDDEN, "Forbidden: the form's security token didn't match; reload the page.");
        return Err(Box::new(refused.into_response()));
    }
    if session.user.role() < Role::Deployer {
        return Err(Box::new(refuse(
            &session,
            StatusCode::FORBIDDEN,
            None,
            "Only deployers and admins can deploy or roll back.",
        )));
    }
    Ok(session)
}

async fn start(state: &AppState, session: &Session, p: &ProjectRow, action: &Action) -> Response {
    let (Some(hub), Ok(project), Ok(by)) =
        (state.hub.as_ref(), p.host_project.parse::<ProjectName>(), session.user.login.parse::<Login>())
    else {
        return refuse(
            session,
            StatusCode::SERVICE_UNAVAILABLE,
            Some(&p.name),
            "This control plane has no host connections.",
        );
    };
    match jobs::start(&state.db, hub, p.host_id, &project, action, &by).await {
        Ok(id) => {
            hub.job_changed(i64::try_from(id).ok());
            Redirect::to(&format!("/jobs/{id}")).into_response()
        }
        Err(
            e @ (StartError::Offline(_)
            | StartError::Busy { .. }
            | StartError::NotSent(_)
            | StartError::UnknownProject { .. }),
        ) => refuse(session, StatusCode::CONFLICT, Some(&p.name), &e.to_string()),
        Err(e) => {
            tracing::error!("cannot start a job: {e}");
            refuse(session, StatusCode::INTERNAL_SERVER_ERROR, Some(&p.name), "The job couldn't be recorded.")
        }
    }
}

async fn deploy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<DeployForm>,
) -> Response {
    let session = match deployer(&state, &headers, &form.csrf).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Ok(Some(p)) = projects::find(&state.db, &name).await else {
        return refuse(&session, StatusCode::NOT_FOUND, None, "No such project.");
    };
    let Ok(version) = form.version.parse::<Version>() else {
        return refuse(
            &session,
            StatusCode::BAD_REQUEST,
            Some(&p.name),
            "That isn't a release version (vX.Y.Z).",
        );
    };
    let candidates = crate::chains::accepts_candidates(&state.db, &p).await.unwrap_or(false);
    if version.is_candidate() && !candidates {
        return refuse(
            &session,
            StatusCode::BAD_REQUEST,
            Some(&p.name),
            crate::chains::CANDIDATES_ONLY_ON_QA,
        );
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
        return refuse(
            &session,
            StatusCode::BAD_REQUEST,
            Some(&p.name),
            &format!("{version} isn't in every image of this project (read the registry again?)."),
        );
    }
    let live_major = p.live.as_deref().and_then(|l| l.parse::<Version>().ok()).map(Version::major);
    let major = form.major.as_deref() == Some("1");
    if live_major.is_some_and(|m| version.major() != m) && !major {
        return refuse(
            &session,
            StatusCode::BAD_REQUEST,
            Some(&p.name),
            &format!(
                "{version} is another major version than the live one: tick the box to confirm its review is done."
            ),
        );
    }
    if let Some(refused) = later_stage_check(&state, &headers, &origin, &session, &p, version, &form).await {
        return refused;
    }
    start(&state, &session, &p, &Action::Deploy { version, major }).await
}

/// On a later chain stage, only an admin may deploy directly: with the bypass box ticked
/// and a recent second factor (or a fresh code now), recorded as `chain.bypass`. `None`
/// when the deploy may go ahead.
async fn later_stage_check(
    state: &AppState,
    headers: &HeaderMap,
    origin: &crate::accounts::Origin,
    session: &Session,
    p: &ProjectRow,
    version: Version,
    form: &DeployForm,
) -> Option<Response> {
    if let Some(step) = crate::gates::step_to(&state.db, p).await.ok().flatten() {
        if session.user.role() < Role::Admin {
            return Some(refuse(
                session,
                StatusCode::CONFLICT,
                Some(&p.name),
                &format!(
                    "{} is a later stage of chain {}: versions arrive by promotion from {}.",
                    p.name, step.chain.name, step.from.name
                ),
            ));
        }
        if form.bypass.as_deref() != Some("1") {
            return Some(refuse(
                session,
                StatusCode::BAD_REQUEST,
                Some(&p.name),
                "Tick the box to skip the chain's gates; it's recorded in the audit log.",
            ));
        }
        if !session.recently_confirmed() {
            let secret = crate::signin::cookie_value(headers, state.https).unwrap_or_default();
            let ok = !form.code.is_empty()
                && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, form.code.trim())
                    .await
                    .is_ok();
            if !ok {
                return Some(refuse(
                    session,
                    StatusCode::FORBIDDEN,
                    Some(&p.name),
                    "Skipping the gates needs your second factor again: enter a fresh authenticator code, or confirm with Halite ID from the project's page.",
                ));
            }
        }
        let detail = format!("{version}, not promoted from {} (chain {})", step.from.name, step.chain.name);
        audit::record(
            &state.db,
            AuditEvent {
                actor: &session.user.login,
                action: "chain.bypass",
                target: Some(&p.name),
                outcome: Outcome::Ok,
                address: origin.address.as_deref(),
                detail: Some(&detail),
            },
        )
        .await;
    }
    None
}

#[derive(Debug, Deserialize)]
struct CsrfForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
}

async fn rollback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match deployer(&state, &headers, &form.csrf).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Ok(Some(p)) = projects::find(&state.db, &name).await else {
        return refuse(&session, StatusCode::NOT_FOUND, None, "No such project.");
    };
    start(&state, &session, &p, &Action::Rollback).await
}

// ---------- the job page ----------

/// The dashboard project a job belongs to (by host and the host's project name).
async fn project_of(state: &AppState, job: &JobRow) -> Option<String> {
    sqlx::query_as::<_, (String,)>("SELECT name FROM projects WHERE host_id = $1 AND host_project = $2")
        .bind(job.host_id)
        .bind(&job.project)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .map(|(n,)| n)
}

/// A duration as the voice rules write it (as the web's `duration`): "42 s", "3 min 10 s",
/// "1 h 5 min".
#[must_use]
pub fn took(ms: i64) -> String {
    let s = (ms.max(0) + 500) / 1000;
    let (min, h) = (s / 60, s / 3600);
    match (h, min % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, 0) => format!("{m} min"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, 0, _) => format!("{h} h"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

/// The badge for a job's state.
#[must_use]
pub fn state_badge(job: &JobRow) -> Markup {
    match job.state.as_str() {
        _ if job.abandoned_by.is_some() => ui::badge(Tone::Bad, "Abandoned"),
        // Pattern 6's words, as on the new pages.
        "succeeded" => ui::badge(Tone::Good, "Succeeded"),
        "sent" => ui::badge(Tone::Warn, "Waiting"),
        "running" => ui::badge(Tone::Warn, "Running"),
        "lost" => ui::badge(Tone::Warn, "Lost"),
        "rejected" | "busy" => ui::badge(Tone::Warn, "Not started"),
        "failed" => ui::badge(Tone::Bad, "Failed"),
        "broken" => ui::badge(Tone::Bad, "Broken"),
        s => ui::badge(Tone::Bad, s),
    }
}

fn summary(job: &JobRow, project: Option<&str>, admin_csrf: Option<&str>) -> Markup {
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    let what = match (job.action.as_str(), &job.version) {
        ("deploy", Some(v)) => format!("Deploy {v}"),
        ("export", _) => "Data export".to_owned(),
        ("import", _) => "Data import".to_owned(),
        _ => "Rollback".to_owned(),
    };
    html! {
        p { (state_badge(job)) " " strong { (what) } " of " (project.unwrap_or(&job.project)) ", asked by " (job.requested_by) " " (ui::ago(Some(job.created_at), now)) "." }
        @match job.state.as_str() {
            "sent" => p.muted { "Sent to the host; waiting for its first output." },
            "running" => p.muted { "Running." },
            "lost" => p.muted { "The host disconnected during the job. It reports the result when it reconnects." },
            _ => {}
        }
        @if let Some(m) = &job.message { p { (m) } }
        @if job.finished() && job.abandoned_by.is_none() {
            p.muted {
                @if let Some(live) = &job.live { "Live afterwards: " code { (live) } ". " }
                @if let Some(prev) = &job.previous { "Before: " code { (prev) } ". " }
                @if let Some(ms) = job.duration_ms { "Took " (took(ms)) "." }
            }
        }
        @if let Some(by) = &job.abandoned_by { p.muted { "Abandoned by " (by) "." } }
        @if let (Some(csrf), "lost") = (admin_csrf, job.state.as_str()) {
            form method="post" action=(format!("/jobs/{}/abandon", job.id))
                hx-confirm="Abandon this job? The project is freed for new jobs; the host still refuses to run two at once." {
                input type="hidden" name="_csrf" value=(csrf);
                button.link.danger type="submit" { "Abandon" }
            }
        }
    }
}

fn lines(rows: &[LogRow]) -> Markup {
    html! {
        @for r in rows {
            div class=(if r.stream == "stderr" { "l err" } else { "l" }) { (r.line) }
        }
    }
}

async fn job_page(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Ok(Some(job)) = jobs::get(&state.db, id).await else {
        return html_response(
            StatusCode::NOT_FOUND,
            ui::app_page("Not found", &session, Nav::Projects, &html! { h1 { "No job " (id) } }),
        );
    };
    let project = project_of(&state, &job).await;
    let log = jobs::logs(&state.db, id).await.unwrap_or_default();
    let last = log.last().map_or(0, |r| r.seq);
    let admin_csrf = (session.user.role() >= Role::Admin).then_some(session.csrf.as_str());
    let body = html! {
        @if let Some(p) = &project { p { a href=(format!("/projects/{p}")) { "← " (p) } } }
        h1 { "Job " (id) }
        @if job.finished() {
            div #job { (finished_markup(&job, project.as_deref(), &log, admin_csrf)) }
        } @else {
            div #job hx-ext="sse" sse-connect=(format!("/jobs/{id}/events?after={last}")) sse-swap="done" sse-close="done" hx-swap="outerHTML" {
                // innerHTML, not #job's inherited outerHTML: the event carries the summary only,
                // so outerHTML would remove this element and every later state change.
                div #job-state sse-swap="state" hx-swap="innerHTML" { (summary(&job, project.as_deref(), admin_csrf)) }
                div #job-log.log sse-swap="line" hx-swap="beforeend" role="log" aria-live="polite" { (lines(&log)) }
            }
        }
    };
    html_response(StatusCode::OK, ui::app_page(&format!("Job {id}"), &session, Nav::Projects, &body))
}

fn finished_markup(job: &JobRow, project: Option<&str>, log: &[LogRow], admin_csrf: Option<&str>) -> Markup {
    html! {
        div #job-state { (summary(job, project, admin_csrf)) }
        @if log.is_empty() { (ui::empty("No output.")) } @else { div #job-log.log role="log" { (lines(log)) } }
        @if !log.is_empty() { p { a href=(format!("/jobs/{}/log.txt", job.id)) download { "Download the output" } } }
        @if log.len() >= usize::try_from(jobs::MAX_LOG_LINES).unwrap_or(usize::MAX) { p.muted { "Only the first " (jobs::MAX_LOG_LINES) " lines are kept." } }
    }
}

#[derive(Debug, Deserialize)]
struct After {
    #[serde(default)]
    after: i64,
}

/// Server-sent events for one job: `line` (new output lines as HTML), `state` (the
/// summary, when it changes) and finally `done` (the finished job, replacing the live
/// region, which closes the stream). `signed-out` when the session ends.
async fn job_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(q): Query<After>,
) -> Response {
    let Ok(session) = require(&state, &headers).await else {
        return (StatusCode::UNAUTHORIZED, "Sign in again.").into_response();
    };
    let (Some(hub), Ok(Some(_))) = (state.hub.clone(), jobs::get(&state.db, id).await) else {
        return (StatusCode::NOT_FOUND, "No such job.").into_response();
    };
    let cookie = signin::cookie_value(&headers, state.https).unwrap_or_default();
    let admin_csrf = (session.user.role() >= Role::Admin).then(|| session.csrf.clone());
    let mut wake = hub.job_events();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(8);
    tokio::spawn(async move {
        let mut after = q.after;
        let mut shown_state: Option<String> = None;
        let mut first = true;
        loop {
            if !first {
                match tokio::time::timeout(SESSION_CHECK, wake.recv()).await {
                    Ok(Ok(Some(j))) if j != id => continue,
                    Ok(Ok(_) | Err(RecvError::Lagged(_))) => {}
                    Ok(Err(RecvError::Closed)) => break,
                    Err(_) => {
                        if crate::accounts::session(&state.db, &cookie).await.ok().flatten().is_none() {
                            let _ = tx.send(Ok(Event::default().event("signed-out").data("1"))).await;
                            break;
                        }
                        if tx.is_closed() {
                            break;
                        }
                        continue;
                    }
                }
            }
            first = false;
            let Ok(Some(job)) = jobs::get(&state.db, id).await else { break };
            let new = jobs::logs_after(&state.db, id, after, LINES_PER_EVENT).await.unwrap_or_default();
            if let Some(last) = new.last() {
                after = last.seq;
                if tx.send(Ok(Event::default().event("line").data(lines(&new).into_string()))).await.is_err()
                {
                    break;
                }
                if i64::try_from(new.len()).unwrap_or(0) == LINES_PER_EVENT {
                    hub.job_changed(Some(id)); // more to send: wake ourselves again
                }
            }
            let project = project_of(&state, &job).await;
            if job.finished() {
                let log = jobs::logs(&state.db, id).await.unwrap_or_default();
                let done = html! { div #job { (finished_markup(&job, project.as_deref(), &log, admin_csrf.as_deref())) } };
                let _ = tx.send(Ok(Event::default().event("done").data(done.into_string()))).await;
                break;
            }
            if shown_state.as_deref() != Some(job.state.as_str()) {
                if shown_state.is_some() {
                    let s = summary(&job, project.as_deref(), admin_csrf.as_deref());
                    if tx.send(Ok(Event::default().event("state").data(s.into_string()))).await.is_err() {
                        break;
                    }
                }
                shown_state = Some(job.state.clone());
            }
        }
    });
    Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

async fn abandon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let given = if form.csrf.is_empty() {
        headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("")
    } else {
        form.csrf.as_str()
    };
    if !signin::csrf_ok(&session, given) {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: the form's security token didn't match; reload the page.",
        )
            .into_response();
    }
    if session.user.role() < Role::Admin {
        return refuse(&session, StatusCode::FORBIDDEN, None, "Only admins can abandon jobs.");
    }
    match jobs::abandon(&state.db, id, &session.user.login).await {
        Ok(true) => {
            let target = format!("job {id}");
            audit::record(
                &state.db,
                AuditEvent {
                    actor: &session.user.login,
                    action: "job.abandon",
                    target: Some(&target),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: None,
                },
            )
            .await;
            if let Some(hub) = &state.hub {
                hub.job_changed(Some(id));
            }
            Redirect::to(&format!("/jobs/{id}")).into_response()
        }
        Ok(false) => refuse(&session, StatusCode::CONFLICT, None, "Only lost jobs can be abandoned."),
        Err(e) => {
            tracing::error!("cannot abandon job {id}: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations_read_as_the_voice_rules_write_them() {
        let took = |ms| super::took(ms);
        assert_eq!(
            [took(42_000), took(2_500), took(190_000), took(180_000)],
            ["42 s", "3 s", "3 min 10 s", "3 min"]
        );
        assert_eq!([took(3_900_000), took(3_600_000), took(-5)], ["1 h 5 min", "1 h", "0 s"]);
    }
}
