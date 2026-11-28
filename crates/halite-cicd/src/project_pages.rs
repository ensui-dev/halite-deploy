//! The projects page: each project with its server's status, what's live and the last
//! job; admins add projects (choosing from what agents report) and remove them.

use axum::Form;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use maud::{Markup, html};
use serde::Deserialize;

use crate::accounts::{Role, Session};
use crate::audit::{self, Event, Outcome};
use crate::ca::unix_now;
use crate::projects::{self, ProjectRow};
use crate::servers::require;
use crate::signin::{self, Client};
use crate::ui::{self, Nav, Tone};
use crate::web::{AppState, html_response};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new().route("/projects", get(page).post(add)).route("/projects/{name}/remove", post(remove))
}

fn state_badge(state: Option<&str>) -> Markup {
    match state {
        None => ui::badge(Tone::Neutral, "no deploys yet"),
        Some("succeeded") => ui::badge(Tone::Good, "succeeded"),
        Some(s @ ("sent" | "running" | "lost" | "rejected" | "busy")) => ui::badge(Tone::Warn, s),
        Some(s) => ui::badge(Tone::Bad, s),
    }
}

fn table(state: &AppState, rows: &[ProjectRow], admin_csrf: Option<&str>) -> Markup {
    if rows.is_empty() {
        return ui::empty("No projects yet.");
    }
    let connected: Vec<i64> =
        state.hub.as_ref().map_or_else(Vec::new, |h| h.connected().iter().map(|c| c.id).collect());
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    let mut headers = vec!["Project", "Server", "Live", "Last deploy", ""];
    if admin_csrf.is_none() {
        headers.pop();
    }
    let body: Vec<Vec<Markup>> = rows
        .iter()
        .map(|p| {
            let server = html! {
                (p.agent_name) " "
                @if connected.contains(&p.agent_id) { (ui::badge(Tone::Good, "online")) } @else { (ui::badge(Tone::Warn, "offline")) }
                @if p.agent_project != p.name { br; span.muted { "as " (p.agent_project) } }
            };
            let last = html! {
                (state_badge(p.last_state.as_deref()))
                @if let Some(by) = &p.last_by { " " span.muted { "by " (by) " " (ui::ago(p.last_at, now)) } }
            };
            let mut row = vec![html! { strong { (p.name) } }, server, html! { code { (p.live.as_deref().unwrap_or("–")) } }, last];
            if let Some(csrf) = admin_csrf {
                row.push(html! {
                    form method="post" action=(format!("/projects/{}/remove", p.name))
                        hx-confirm=(format!("Remove project {}? Its deploy history is kept.", p.name)) {
                        input type="hidden" name="_csrf" value=(csrf);
                        button.link.danger type="submit" { "Remove" }
                    }
                });
            }
            row
        })
        .collect();
    ui::table(&headers, &body)
}

async fn render(state: &AppState, session: &Session, error: Option<&str>) -> Response {
    let admin = session.user.role() >= Role::Admin;
    let rows = match projects::list(&state.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("cannot list projects: {e}");
            Vec::new()
        }
    };
    let unclaimed = if admin { projects::unclaimed(&state.db).await.unwrap_or_default() } else { Vec::new() };
    let body = html! {
        h1 { "Projects" }
        @if let Some(e) = error { p.error role="alert" { (e) } }
        @if admin {
            (ui::card("Add a project", &html! {
                @if unclaimed.is_empty() {
                    p.muted { "Projects come from servers: list them in an agent's configuration, and they appear here once its agent connects." }
                } @else {
                    form method="post" action="/projects" {
                        input type="hidden" name="_csrf" value=(session.csrf);
                        label for="source" { "Server and project" }
                        select #source name="source" required {
                            @for (id, agent, project) in &unclaimed {
                                option value=(format!("{id}:{project}")) { (agent) " / " (project) }
                            }
                        }
                        label for="name" { "Name in the dashboard" }
                        input #name name="name" required pattern="[a-z0-9][a-z0-9-]{0,62}" placeholder="vclubroom-prod";
                        label for="images" { "Image repositories (one per line, optional; used to list versions)" }
                        textarea #images name="images" rows="2" placeholder="ghcr.io/42-unix-club/vclubroom-backend" {}
                        button type="submit" { "Add project" }
                    }
                }
            }))
        }
        (table(state, &rows, admin.then_some(session.csrf.as_str())))
    };
    let status = if error.is_some() { StatusCode::BAD_REQUEST } else { StatusCode::OK };
    html_response(status, ui::app_page("Projects", session, Nav::Projects, &body))
}

async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match require(&state, &headers).await {
        Ok(session) => render(&state, &session, None).await,
        Err(r) => *r,
    }
}

#[derive(Debug, Deserialize)]
struct AddForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    images: String,
}

fn check(session: &Session, csrf: &str, headers: &HeaderMap) -> Option<Response> {
    let given = if csrf.is_empty() {
        headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("")
    } else {
        csrf
    };
    if !signin::csrf_ok(session, given) {
        return Some(
            (StatusCode::FORBIDDEN, "Forbidden: the form's security token didn't match; reload the page.")
                .into_response(),
        );
    }
    if session.user.role() < Role::Admin {
        let body = html! { h1 { "Not allowed" } p { "Only admins can change projects." } };
        return Some(html_response(
            StatusCode::FORBIDDEN,
            ui::app_page("Not allowed", session, Nav::Projects, &body),
        ));
    }
    None
}

async fn add(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Form(form): Form<AddForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    let Some((agent_id, agent_project)) =
        form.source.split_once(':').and_then(|(a, p)| a.parse::<i64>().ok().map(|a| (a, p.to_owned())))
    else {
        return render(&state, &session, Some("Choose a server and project.")).await;
    };
    let images: Vec<String> =
        form.images.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
    let name = form.name.trim();
    match projects::add(&state.db, name, agent_id, &agent_project, &images).await {
        Ok(_) => {
            let detail = format!("agent #{agent_id} project {agent_project}");
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "project.add",
                    target: Some(name),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: Some(&detail),
                },
            )
            .await;
            Redirect::to("/projects").into_response()
        }
        Err(e) => render(&state, &session, Some(&e.to_string())).await,
    }
}

#[derive(Debug, Deserialize)]
struct CsrfForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
}

async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    if projects::remove(&state.db, &name).await.unwrap_or(false) {
        audit::record(
            &state.db,
            Event {
                actor: &session.user.login,
                action: "project.remove",
                target: Some(&name),
                outcome: Outcome::Ok,
                address: origin.address.as_deref(),
                detail: None,
            },
        )
        .await;
    }
    Redirect::to("/projects").into_response()
}
