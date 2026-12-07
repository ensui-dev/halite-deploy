//! The job history (everyone signed in), the audit log (admins), and a job's output as
//! plain text. Both lists filter with a GET form and page by ID ("Older").

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use maud::{Markup, html};
use serde::Deserialize;

use crate::accounts::{Role, Session};
use crate::audit;
use crate::ca::unix_now;
use crate::jobs::{self, HistoryRow};
use crate::servers::require;
use crate::ui::{self, Nav, Tone};
use crate::web::{AppState, html_response};

/// Rows per page.
pub const PAGE: i64 = 50;

const JOB_STATES: [&str; 8] =
    ["sent", "running", "lost", "succeeded", "failed", "rejected", "busy", "broken"];
const OUTCOMES: [&str; 3] = ["ok", "denied", "failed"];

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/history", get(history))
        .route("/audit", get(audit_page))
        .route("/jobs/{id}/log.txt", get(log_text))
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

/// Empty or whitespace-only query values mean "no filter".
fn some(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty() && s.len() <= 100)
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// `path?k=v&...` with the non-empty pairs.
fn link(path: &str, pairs: &[(&str, Option<&str>)]) -> String {
    let q: Vec<String> = pairs.iter().filter_map(|(k, v)| v.map(|v| format!("{k}={}", encode(v)))).collect();
    if q.is_empty() { path.to_owned() } else { format!("{path}?{}", q.join("&")) }
}

fn select(name: &str, label: &str, options: &[String], chosen: Option<&str>) -> Markup {
    html! {
        label for=(name) { (label) }
        select #(name) name=(name) {
            option value="" { "any" }
            @for o in options { option value=(o) selected[chosen == Some(o.as_str())] { (o) } }
        }
    }
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    project: Option<String>,
    state: Option<String>,
    by: Option<String>,
    before: Option<i64>,
}

/// The rows of a job table (shared with the project page's recent jobs).
#[must_use]
pub fn job_rows(rows: &[HistoryRow], with_project: bool) -> Markup {
    let now = now();
    let mut headers = vec!["Job", "What"];
    if with_project {
        headers.push("Project");
    }
    headers.extend(["State", "By", "When", "Took"]);
    let body: Vec<Vec<Markup>> = rows
        .iter()
        .map(|r| {
            let j = &r.job;
            let what = html! {
                @match (j.action.as_str(), &j.version) {
                    ("deploy", Some(v)) => { "deploy " code { (v) } }
                    ("export", _) => "data export",
                    ("import", _) => "data import",
                    _ => "rollback",
                }
            };
            let mut row = vec![html! { a href=(format!("/jobs/{}", j.id)) preload { (j.id) } }, what];
            if with_project {
                row.push(html! {
                    @if let Some(p) = &r.project_name { a href=(format!("/projects/{p}")) { (p) } }
                    @else { (j.project) " " span.muted { "on " (r.host_name) } }
                });
            }
            row.push(crate::deploys::state_badge(j));
            row.push(html! { (j.requested_by) });
            row.push(ui::ago(Some(j.created_at), now));
            row.push(html! {
                @if let Some(ms) = j.duration_ms { (format!("{:.1} s", f64::from(u32::try_from(ms).unwrap_or(u32::MAX)) / 1000.0)) } @else { "–" }
            });
            row
        })
        .collect();
    ui::table(&headers, &body)
}

async fn history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let state_q = some(q.state);
    let filter = jobs::Filter {
        project: some(q.project),
        state: state_q.clone().map(|s| vec![s]),
        requested_by: some(q.by),
        before: q.before,
    };
    let rows = jobs::search(&state.db, &filter, PAGE).await.unwrap_or_else(|e| {
        tracing::error!("cannot read the job history: {e}");
        Vec::new()
    });
    let projects: Vec<String> =
        crate::projects::list(&state.db).await.unwrap_or_default().into_iter().map(|p| p.name).collect();
    let states: Vec<String> = JOB_STATES.iter().map(|s| (*s).to_owned()).collect();
    let older = (i64::try_from(rows.len()).unwrap_or(0) == PAGE)
        .then(|| rows.last().map(|r| r.job.id))
        .flatten()
        .map(|id| {
            link(
                "/history",
                &[
                    ("project", filter.project.as_deref()),
                    ("state", state_q.as_deref()),
                    ("by", filter.requested_by.as_deref()),
                    ("before", Some(&id.to_string())),
                ],
            )
        });
    let body = html! {
        h1 { "History" }
        form.filters method="get" action="/history" {
            (select("project", "Project", &projects, filter.project.as_deref()))
            (select("state", "State", &states, state_q.as_deref()))
            label for="by" { "By" }
            input #by name="by" value=(filter.requested_by.as_deref().unwrap_or("")) placeholder="login";
            button type="submit" { "Filter" }
            @if filter != jobs::Filter::default() { " " a href="/history" { "Clear" } }
        }
        @if rows.is_empty() { (ui::empty("No jobs match.")) } @else { (job_rows(&rows, true)) }
        @if let Some(href) = older { p { a href=(href) { "Older jobs" } } }
    };
    html_response(StatusCode::OK, ui::app_page("History", &session, Nav::History, &body))
}

#[derive(Debug, Deserialize)]
struct AuditQuery {
    actor: Option<String>,
    action: Option<String>,
    outcome: Option<String>,
    before: Option<i64>,
}

fn not_allowed(session: &Session) -> Response {
    let body = html! { h1 { "Not allowed" } p { "Only admins can read the audit log." } };
    html_response(StatusCode::FORBIDDEN, ui::app_page("Not allowed", session, Nav::Audit, &body))
}

async fn audit_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuditQuery>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if session.user.role() < Role::Admin {
        return not_allowed(&session);
    }
    let filter = audit::Filter {
        actor: some(q.actor),
        action: some(q.action),
        outcome: some(q.outcome),
        before: q.before,
    };
    let rows = audit::search(&state.db, &filter, PAGE).await.unwrap_or_else(|e| {
        tracing::error!("cannot read the audit log: {e}");
        Vec::new()
    });
    let outcomes: Vec<String> = OUTCOMES.iter().map(|s| (*s).to_owned()).collect();
    let now = now();
    let older = (i64::try_from(rows.len()).unwrap_or(0) == PAGE)
        .then(|| rows.last().map(|r| r.id))
        .flatten()
        .map(|id| {
            link(
                "/audit",
                &[
                    ("actor", filter.actor.as_deref()),
                    ("action", filter.action.as_deref()),
                    ("outcome", filter.outcome.as_deref()),
                    ("before", Some(&id.to_string())),
                ],
            )
        });
    let table: Vec<Vec<Markup>> = rows
        .iter()
        .map(|e| {
            vec![
                html! { (e.id) },
                ui::ago(Some(e.at), now),
                html! { a href=(link("/audit", &[("actor", Some(&e.actor))])) { (e.actor) } },
                html! { code { (e.action) } },
                html! { (e.target.as_deref().unwrap_or("–")) },
                match e.outcome.as_str() {
                    "ok" => ui::badge(Tone::Good, "ok"),
                    "denied" => ui::badge(Tone::Warn, "denied"),
                    o => ui::badge(Tone::Bad, o),
                },
                html! { (e.address.as_deref().unwrap_or("–")) },
                html! { span.muted { (e.detail.as_deref().unwrap_or("")) } },
            ]
        })
        .collect();
    let body = html! {
        h1 { "Audit log" }
        p.muted { "Every security-relevant event, append-only: nothing here can be changed or deleted." }
        form.filters method="get" action="/audit" {
            label for="actor" { "Actor" }
            input #actor name="actor" value=(filter.actor.as_deref().unwrap_or("")) placeholder="login, host:name, webhook";
            label for="action" { "Action" }
            input #action name="action" value=(filter.action.as_deref().unwrap_or("")) placeholder="e.g. signin. or job.start";
            (select("outcome", "Outcome", &outcomes, filter.outcome.as_deref()))
            button type="submit" { "Filter" }
            @if filter != audit::Filter::default() { " " a href="/audit" { "Clear" } }
        }
        @if rows.is_empty() { (ui::empty("No events match.")) } @else {
            (ui::table(&["#", "When", "Actor", "Action", "Target", "Outcome", "From", "Detail"], &table))
        }
        @if let Some(href) = older { p { a href=(href) { "Older events" } } }
    };
    html_response(StatusCode::OK, ui::app_page("Audit log", &session, Nav::Audit, &body))
}

/// A job's stored output as plain text (`[err] ` before stderr lines), to download.
async fn log_text(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if require(&state, &headers).await.is_err() {
        return (StatusCode::UNAUTHORIZED, "Sign in again.").into_response();
    }
    let Ok(Some(_)) = jobs::get(&state.db, id).await else {
        return (StatusCode::NOT_FOUND, "No such job.").into_response();
    };
    let lines = jobs::logs(&state.db, id).await.unwrap_or_default();
    let mut text = String::new();
    for l in &lines {
        if l.stream == "stderr" {
            text.push_str("[err] ");
        }
        text.push_str(&l.line);
        text.push('\n');
    }
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_owned()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"job-{id}.log\"")),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        text,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_keep_only_set_filters_encoded() {
        assert_eq!(link("/history", &[("project", None), ("by", None)]), "/history");
        assert_eq!(
            link("/audit", &[("action", Some("signin.")), ("actor", Some("host:prod x"))]),
            "/audit?action=signin.&actor=host%3Aprod%20x"
        );
        assert_eq!(some(Some("  ".into())), None);
        assert_eq!(some(Some(" a ".into())).as_deref(), Some("a"));
    }
}
