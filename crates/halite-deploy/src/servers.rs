//! The servers page: agents, their status (live over server-sent events), and for admins
//! adding a server (with its one-time enrolment command), a new enrolment command, and
//! revoking.

use std::convert::Infallible;
use std::time::Duration;

use axum::Form;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use maud::{Markup, html};
use serde::Deserialize;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::BroadcastStream;

use crate::accounts::{Role, Session};
use crate::audit::{self, Event as AuditEvent, Outcome};
use crate::ca::unix_now;
use crate::signin::{self, Client};
use crate::ui::{self, Nav, Tone};
use crate::web::{AppState, html_response};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/servers", get(page).post(add))
        .route("/servers/{name}/token", post(token))
        .route("/servers/{name}/revoke", post(revoke))
        .route("/events", get(events))
}

/// The signed-in (full) session, or a response sending the person to sign in.
///
/// # Errors
/// The redirect to show instead.
pub async fn require(state: &AppState, headers: &HeaderMap) -> Result<Session, Box<Response>> {
    match signin::current(state, headers).await {
        Some((_, s)) if s.stage == "full" => Ok(s),
        Some(_) => Err(Box::new(Redirect::to("/login/code").into_response())),
        None => Err(Box::new(Redirect::to("/login").into_response())),
    }
}

/// A 403 page for actions above the user's role.
fn forbidden(session: &Session, what: &str) -> Response {
    let body =
        html! { h1 { "Not allowed" } p { "Only admins can " (what) "." } p { a href="/servers" { "Back" } } };
    html_response(StatusCode::FORBIDDEN, ui::app_page("Not allowed", session, Nav::Servers, &body))
}

#[derive(Debug, Deserialize)]
struct ActionForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    name: String,
    /// A fresh authenticator code, for revoking (a recent second factor).
    #[serde(default)]
    code: String,
}

/// Checks the role and CSRF token for an admin action.
fn admin_action(
    session: &Session,
    form_csrf: &str,
    headers: &HeaderMap,
    what: &str,
) -> Result<(), Box<Response>> {
    let given = if form_csrf.is_empty() {
        headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("")
    } else {
        form_csrf
    };
    if !signin::csrf_ok(session, given) {
        let refused =
            (StatusCode::FORBIDDEN, "Forbidden: the form's security token didn't match; reload the page.");
        return Err(Box::new(refused.into_response()));
    }
    if session.user.role() < Role::Admin {
        return Err(Box::new(forbidden(session, what)));
    }
    Ok(())
}

/// The servers table; with a session that's an admin, also the actions.
pub async fn table(state: AppState, admin_csrf: Option<String>) -> Markup {
    let connected: Vec<i64> =
        state.hub.as_ref().map_or_else(Vec::new, |h| h.connected().iter().map(|c| c.id).collect());
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    let all = match crate::agents::list(&state.db).await {
        Ok(all) => all,
        Err(e) => {
            tracing::error!("cannot list agents: {e}");
            return html! { p.error { "The server list couldn't be loaded." } };
        }
    };
    if all.is_empty() {
        return ui::empty("No servers yet.");
    }
    let mut headers = vec!["Server", "Status", "Last seen", "Agent", "Projects"];
    if admin_csrf.is_some() {
        headers.push("");
    }
    let rows: Vec<Vec<Markup>> = all
        .iter()
        .map(|a| {
            let status = if a.revoked_at.is_some() {
                ui::badge(Tone::Bad, "revoked")
            } else if connected.contains(&a.id) {
                ui::badge(Tone::Good, "online")
            } else if a.enrolled_at.is_none() {
                ui::badge(Tone::Neutral, "not enrolled")
            } else {
                ui::badge(Tone::Warn, "offline")
            };
            let projects: Vec<String> = serde_json::from_str(&a.projects).unwrap_or_default();
            let mut row = vec![
                html! { (a.name) },
                status,
                ui::ago(a.last_seen_at, now),
                html! { (a.agent_version.as_deref().unwrap_or("–")) },
                html! { (if projects.is_empty() { "–".to_owned() } else { projects.join(", ") }) },
            ];
            if let Some(csrf) = &admin_csrf {
                row.push(if a.revoked_at.is_some() {
                    html! {}
                } else {
                    html! {
                        div.actions {
                            form method="post" action=(format!("/servers/{}/token", a.name)) {
                                input type="hidden" name="_csrf" value=(csrf);
                                button.link type="submit" { "New enrolment command" }
                            }
                            form method="post" action=(format!("/servers/{}/revoke", a.name))
                                hx-confirm=(format!("Revoke {}? It's disconnected at once and can't reconnect until it's enrolled again.", a.name)) {
                                input type="hidden" name="_csrf" value=(csrf);
                                button.link.danger type="submit" { "Revoke" }
                            }
                        }
                    }
                });
            }
            row
        })
        .collect();
    ui::table(&headers, &rows)
}

async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let admin = session.user.role() >= Role::Admin;
    let table = table(state.clone(), admin.then(|| session.csrf.clone())).await;
    let body = html! {
        h1 { "Servers" }
        @if admin {
            (ui::card("Add a server", &html! {
                form.inline method="post" action="/servers" {
                    input type="hidden" name="_csrf" value=(session.csrf);
                    label for="name" { "Name" }
                    input #name name="name" required pattern="[a-z0-9][a-z0-9-]{0,62}" placeholder="vclubroom-prod";
                    button type="submit" { "Add and show its enrolment command" }
                }
            }))
        }
        div hx-ext="sse" sse-connect="/events" {
            div #servers sse-swap="agents" { (table) }
        }
    };
    html_response(StatusCode::OK, ui::app_page("Servers", &session, Nav::Servers, &body))
}

fn enrolment_page(state: &AppState, session: &Session, name: &str, token: &str) -> Response {
    let Some(e) = &state.enrolment else {
        let body = html! { h1 { "Enrol " (name) } p.error { "This control plane can't print enrolment commands (no agent listener configured)." } };
        return html_response(StatusCode::OK, ui::app_page("Enrol", session, Nav::Servers, &body));
    };
    let command =
        format!("halite-agent enrol --server {} --token {token} --ca-sha256 {}", e.address, e.ca_fingerprint);
    let minutes = crate::agents::TOKEN_LIFETIME.as_secs() / 60;
    let body = html! {
        h1 { "Enrol " (name) }
        (ui::card("On the server, as root", &html! {
            pre.command { code { (command) } }
            p { "This command works once, for " (minutes) " minutes, and isn't shown again. It pins this control plane's CA, so it can't be intercepted." }
        }))
        p { a href="/servers" { "Back to servers" } }
    };
    html_response(StatusCode::OK, ui::app_page("Enrol", session, Nav::Servers, &body))
}

async fn add(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Form(form): Form<ActionForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_action(&session, &form.csrf, &headers, "add servers") {
        return *r;
    }
    let Ok(name) = form.name.trim().parse::<halite_deploy_proto::ProjectName>() else {
        let body = html! { h1 { "Servers" } p.error { "Server names use lowercase letters, digits and dashes (1-63)." } p { a href="/servers" { "Back" } } };
        return html_response(
            StatusCode::BAD_REQUEST,
            ui::app_page("Servers", &session, Nav::Servers, &body),
        );
    };
    match crate::agents::add(&state.db, &name).await {
        Ok(token) => {
            record(&state, &session, "agent.add", name.as_str(), &origin).await;
            enrolment_page(&state, &session, name.as_str(), token.expose())
        }
        Err(e) => {
            let body =
                html! { h1 { "Servers" } p.error { (e.to_string()) } p { a href="/servers" { "Back" } } };
            html_response(StatusCode::CONFLICT, ui::app_page("Servers", &session, Nav::Servers, &body))
        }
    }
}

async fn token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<ActionForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_action(&session, &form.csrf, &headers, "issue enrolment commands") {
        return *r;
    }
    let Ok(name) = name.parse::<halite_deploy_proto::ProjectName>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match crate::agents::token(&state.db, &name).await {
        Ok(token) => {
            record(&state, &session, "agent.token", name.as_str(), &origin).await;
            enrolment_page(&state, &session, name.as_str(), token.expose())
        }
        Err(e) => {
            let body =
                html! { h1 { "Servers" } p.error { (e.to_string()) } p { a href="/servers" { "Back" } } };
            html_response(StatusCode::BAD_REQUEST, ui::app_page("Servers", &session, Nav::Servers, &body))
        }
    }
}

async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<ActionForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_action(&session, &form.csrf, &headers, "revoke servers") {
        return *r;
    }
    let Ok(name) = name.parse::<halite_deploy_proto::ProjectName>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Revoking needs a recent second factor (the owner, 2026-12-06), like skipping gates.
    if !session.recently_confirmed() {
        let secret = signin::cookie_value(&headers, state.https).unwrap_or_default();
        let code = form.code.trim();
        let confirmed = !code.is_empty()
            && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, code).await.is_ok();
        if !confirmed {
            return confirm_revoke(&state, &session, name.as_str(), !code.is_empty()).await;
        }
    }
    if crate::agents::revoke(&state.db, &name).await.is_ok() {
        record(&state, &session, "agent.revoke", name.as_str(), &origin).await;
        if let Some(hub) = &state.hub {
            hub.notify();
        }
    }
    Redirect::to("/servers").into_response()
}

/// The page asking an admin for a recent second factor before revoking `name`.
async fn confirm_revoke(state: &AppState, session: &Session, name: &str, wrong_code: bool) -> Response {
    let confirm = crate::project_pages::Confirm::of(state, session).await;
    let body = html! {
        h1 { "Revoke " (name) "?" }
        p { (name) " is disconnected at once and can't reconnect until it's enrolled again. Revoking a server needs your second factor again." }
        @if wrong_code { p.error role="alert" { "That code didn't work. Enter the current one from your authenticator." } }
        @match confirm.field("/servers") {
            Ok(field) => {
                form method="post" action=(format!("/servers/{name}/revoke")) {
                    input type="hidden" name="_csrf" value=(session.csrf);
                    (field)
                    button.danger type="submit" { "Revoke " (name) }
                }
            }
            Err(link) => { p { "To revoke " (name) ": " (link) } }
        }
        p { a href="/servers" { "Back to servers" } }
    };
    let status = if wrong_code { StatusCode::FORBIDDEN } else { StatusCode::OK };
    html_response(status, ui::app_page("Revoke a server", session, Nav::Servers, &body))
}

async fn record(
    state: &AppState,
    session: &Session,
    action: &str,
    target: &str,
    origin: &crate::accounts::Origin,
) {
    let e = AuditEvent {
        actor: &session.user.login,
        action,
        target: Some(target),
        outcome: Outcome::Ok,
        address: origin.address.as_deref(),
        detail: None,
    };
    audit::record(&state.db, e).await;
}

/// Server-sent events: an `agents` event with the re-rendered servers table whenever an
/// agent connects, disconnects or is changed. Ends when the session does.
async fn events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Ok(session) = require(&state, &headers).await else {
        return (StatusCode::UNAUTHORIZED, "Sign in again.").into_response();
    };
    let Some(hub) = state.hub.clone() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "No agent hub.").into_response();
    };
    let admin = session.user.role() >= Role::Admin;
    let csrf = session.csrf.clone();
    let cookie = signin::cookie_value(&headers, state.https).unwrap_or_default();
    let stream = BroadcastStream::new(hub.subscribe()).then(move |_| {
        let (state, csrf, cookie) = (state.clone(), csrf.clone(), cookie.clone());
        async move {
            // Stop sending to a session that ended meanwhile.
            if crate::accounts::session(&state.db, &cookie).await.ok().flatten().is_none() {
                return Ok::<Event, Infallible>(Event::default().event("signed-out").data("1"));
            }
            let markup = table(state, admin.then_some(csrf)).await;
            Ok(Event::default().event("agents").data(markup.into_string()))
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response()
}
