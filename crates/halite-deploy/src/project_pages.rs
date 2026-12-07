//! The projects page: each project with its server's status, what's live and the last
//! job; admins add projects (choosing from what agents report) and remove them, and
//! link projects into deployment chains (QA then production, see the chains module).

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
use crate::chains::{self, Chain, MAX_MIN_HOURS, MAX_STAGES};
use crate::projects::{self, ProjectRow};
use crate::servers::require;
use crate::signin::{self, Client};
use crate::ui::{self, Nav, Tone};
use crate::web::{AppState, html_response};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects", get(page).post(add))
        .route("/projects/{name}/remove", post(remove))
        .route("/chains", post(add_chain))
        .route("/chains/{name}/remove", post(remove_chain))
        .route("/chains/{name}/gates", post(set_gates))
        .route("/chains/{name}/auto-promote", post(set_auto_promote))
        .route("/chains/{name}/data", post(set_data))
        .merge(detail_routes())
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
            let mut row = vec![html! { a href=(format!("/projects/{}", p.name)) preload { strong { (p.name) } } }, server, html! { code { (p.live.as_deref().unwrap_or("–")) } }, last];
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

/// How an admin can show a recent second factor, for turning auto-promote on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Confirm {
    /// The session passed a check within the last few minutes.
    Done,
    /// A local account: a fresh authenticator code in the form.
    Code,
    /// A Halite ID account: the round trip through `/auth/again`.
    HaliteId,
}

fn auto_promote_form(c: &Chain, csrf: &str, confirm: Confirm) -> Markup {
    html! {
        @if c.auto_promote {
            form.inline method="post" action=(format!("/chains/{}/auto-promote", c.name)) {
                input type="hidden" name="_csrf" value=(csrf);
                input type="hidden" name="on" value="0";
                button.link type="submit" { "Turn off auto-promote" }
            }
        } @else if confirm == Confirm::HaliteId {
            p.muted { "To turn on auto-promote, " a href="/auth/again?next=/projects" { "confirm it's you with Halite ID" } " first." }
        } @else {
            form.inline method="post" action=(format!("/chains/{}/auto-promote", c.name))
                hx-confirm=(format!("Promote versions through chain {} automatically, without approval? Major versions still need a person.", c.name)) {
                input type="hidden" name="_csrf" value=(csrf);
                input type="hidden" name="on" value="1";
                @if confirm == Confirm::Code {
                    label { "Authenticator code" input name="code" inputmode="numeric" autocomplete="one-time-code" pattern="[0-9]{6}" required; }
                }
                button.link type="submit" { "Turn on auto-promote" }
            }
        }
    }
}

impl Confirm {
    /// How this session can show a recent second factor.
    pub(crate) async fn of(state: &AppState, session: &Session) -> Self {
        if session.recently_confirmed() {
            Self::Done
        } else if crate::accounts::uses_halite_id(&state.db, session.user.id).await.unwrap_or(false) {
            Self::HaliteId
        } else {
            Self::Code
        }
    }

    /// The code field, the link to Halite ID, or nothing, for a form that turns something
    /// on; `back` is where Halite ID returns to. `None` means the form can't be shown yet
    /// (confirm through Halite ID first).
    pub(crate) fn field(self, back: &str) -> Result<Markup, Markup> {
        match self {
            Self::Done => Ok(html! {}),
            Self::Code => Ok(html! {
                label { "Authenticator code" input name="code" inputmode="numeric" autocomplete="one-time-code" pattern="[0-9]{6}" required; }
            }),
            Self::HaliteId => Err(html! {
                a href=(format!("/auth/again?next={back}")) { "Confirm it's you with Halite ID" } " first."
            }),
        }
    }
}

/// The data-copy switches for a chain (E7-S5): copying data, then unscrubbed copies.
fn data_forms(c: &Chain, csrf: &str, confirm: Confirm) -> Markup {
    let form = |copy: bool, unscrubbed: bool, label: &str, turning_on: bool| {
        let body = html! {
            input type="hidden" name="_csrf" value=(csrf);
            input type="hidden" name="copy" value=(u8::from(copy));
            input type="hidden" name="unscrubbed" value=(u8::from(unscrubbed));
        };
        if turning_on {
            match confirm.field("/projects") {
                Ok(field) => html! {
                    form.inline method="post" action=(format!("/chains/{}/data", c.name)) { (body) (field) button.link type="submit" { (label) } }
                },
                Err(link) => html! { p.muted { (label) ": " (link) } },
            }
        } else {
            html! { form.inline method="post" action=(format!("/chains/{}/data", c.name)) { (body) button.link type="submit" { (label) } } }
        }
    };
    html! {
        @if !c.copy_data {
            (form(true, false, "Allow copying production's data to earlier stages", true))
        } @else {
            (form(false, false, "Stop copying data", false))
            @if c.unscrubbed_data {
                (form(true, false, "Scrub copies again", false))
            } @else {
                (form(true, true, "Allow unscrubbed copies (earlier stages are then protected like production)", true))
            }
        }
    }
}

fn chains_card(rows: &[ProjectRow], all: &[Chain], admin_csrf: Option<&str>, confirm: Confirm) -> Markup {
    let free: Vec<&ProjectRow> =
        rows.iter().filter(|p| !all.iter().any(|c| c.stages.contains(&p.name))).collect();
    ui::card(
        "Deployment chains",
        &html! {
            p.muted { "A chain lists projects in order, such as QA then production, so a version is tried on one before the next. New versions the registry webhook reports deploy automatically to the first stage, except new major versions. A version moves on to the next stage by promotion, through the chain's gates: live and healthy on the stage before, the minimum time over, and approved." }
            @if all.is_empty() {
                (ui::empty("No chains yet."))
            } @else {
                (ui::table(
                    if admin_csrf.is_some() { &["Chain", "Stages", "Gates", ""][..] } else { &["Chain", "Stages", "Gates"][..] },
                    &all.iter().map(|c| {
                        let mut row = vec![
                            html! { strong { (c.name) } },
                            html! {
                                @for (i, stage) in c.stages.iter().enumerate() {
                                    @if i > 0 { " → " }
                                    a href=(format!("/projects/{stage}")) { (stage) }
                                }
                            },
                            html! {
                                @if c.auto_promote { (ui::badge(Tone::Warn, "auto-promote")) " " }
                                @if c.unscrubbed_data { (ui::badge(Tone::Bad, "unscrubbed data copies")) " " }
                                @else if c.copy_data { (ui::badge(Tone::Neutral, "copies data")) " " }
                                (chains::describe_gates(c))
                                @if let Some(csrf) = admin_csrf {
                                    (auto_promote_form(c, csrf, confirm))
                                    (data_forms(c, csrf, confirm))
                                    form.inline method="post" action=(format!("/chains/{}/gates", c.name)) {
                                        input type="hidden" name="_csrf" value=(csrf);
                                        label for=(format!("approver-{}", c.name)) { "Approved by" }
                                        select id=(format!("approver-{}", c.name)) name="approver" {
                                            option value="admin" selected[c.approver == Role::Admin] { "admins" }
                                            option value="deployer" selected[c.approver == Role::Deployer] { "deployers and admins" }
                                        }
                                        label for=(format!("hours-{}", c.name)) { "Hours on each stage first" }
                                        input id=(format!("hours-{}", c.name)) name="min_hours" type="number" min="0" max=(MAX_MIN_HOURS) value=(c.min_hours) required;
                                        button type="submit" { "Save gates" }
                                    }
                                }
                            },
                        ];
                        if let Some(csrf) = admin_csrf {
                            row.push(html! {
                                form method="post" action=(format!("/chains/{}/remove", c.name))
                                    hx-confirm=(format!("Remove chain {}? Its projects stay.", c.name)) {
                                    input type="hidden" name="_csrf" value=(csrf);
                                    button.link.danger type="submit" { "Remove" }
                                }
                            });
                        }
                        row
                    }).collect::<Vec<_>>(),
                ))
            }
            @if let Some(csrf) = admin_csrf {
                @if free.len() < 2 {
                    p.muted { "To add a chain, you need two projects that aren't in a chain yet." }
                } @else {
                    form method="post" action="/chains" {
                        input type="hidden" name="_csrf" value=(csrf);
                        label for="chain-name" { "Chain name" }
                        input #chain-name name="name" required pattern="[a-z0-9][a-z0-9-]{0,62}" placeholder="vclubroom";
                        @for i in 1..=MAX_STAGES.min(free.len()) {
                            label for=(format!("stage{i}")) {
                                @match i { 1 => "First stage (e.g. QA)", 2 => "Next stage", _ => "Next stage (optional)" }
                            }
                            select id=(format!("stage{i}")) name=(format!("stage{i}")) required[i <= 2] {
                                @if i > 2 { option value="" { "–" } }
                                @for p in &free { option value=(p.name) { (p.name) } }
                            }
                        }
                        button type="submit" { "Add chain" }
                    }
                }
            }
        },
    )
}

async fn render(state: &AppState, session: &Session, error: Option<&str>) -> Response {
    let confirm = Confirm::of(state, session).await;
    let admin = session.user.role() >= Role::Admin;
    let rows = match projects::list(&state.db).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("cannot list projects: {e}");
            Vec::new()
        }
    };
    let unclaimed = if admin { projects::unclaimed(&state.db).await.unwrap_or_default() } else { Vec::new() };
    let all_chains = chains::list(&state.db).await.unwrap_or_else(|e| {
        tracing::error!("cannot list chains: {e}");
        Vec::new()
    });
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
        (chains_card(&rows, &all_chains, admin.then_some(session.csrf.as_str()), confirm))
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
    if let Ok(Some(chain)) = chains::of_project(&state.db, &name).await {
        let why = format!("{name} is in chain {}: remove the chain first.", chain.name);
        return render(&state, &session, Some(&why)).await;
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

#[derive(Debug, Deserialize)]
struct ChainForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    stage1: String,
    #[serde(default)]
    stage2: String,
    #[serde(default)]
    stage3: String,
    #[serde(default)]
    stage4: String,
    #[serde(default)]
    stage5: String,
}

async fn add_chain(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Form(form): Form<ChainForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    let stages: Vec<String> = [&form.stage1, &form.stage2, &form.stage3, &form.stage4, &form.stage5]
        .into_iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let name = form.name.trim();
    match chains::add(&state.db, name, &stages).await {
        Ok(_) => {
            let order = stages.join(" → ");
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "chain.add",
                    target: Some(name),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: Some(&order),
                },
            )
            .await;
            Redirect::to("/projects").into_response()
        }
        Err(e) => render(&state, &session, Some(&e.to_string())).await,
    }
}

async fn remove_chain(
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
    if chains::remove(&state.db, &name).await.unwrap_or(false) {
        audit::record(
            &state.db,
            Event {
                actor: &session.user.login,
                action: "chain.remove",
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

#[derive(Debug, Deserialize)]
struct GatesForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    approver: String,
    #[serde(default)]
    min_hours: String,
}

async fn set_gates(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<GatesForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    let (Ok(approver), Ok(hours)) = (form.approver.parse::<Role>(), form.min_hours.trim().parse::<u16>())
    else {
        return render(
            &state,
            &session,
            Some(&format!("The minimum time is a whole number of hours, 0 to {MAX_MIN_HOURS}.")),
        )
        .await;
    };
    match chains::set_gates(&state.db, &name, approver, hours).await {
        Ok(true) => {
            let detail = format!("approver {}, minimum {hours} h", approver.as_str());
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "chain.gates",
                    target: Some(&name),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: Some(&detail),
                },
            )
            .await;
            Redirect::to("/projects").into_response()
        }
        Ok(false) => render(&state, &session, Some(&format!("There's no chain named {name}."))).await,
        Err(e) => render(&state, &session, Some(&e.to_string())).await,
    }
}

#[derive(Debug, Deserialize)]
struct AutoPromoteForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    on: String,
    #[serde(default)]
    code: String,
}

/// Turns a chain's auto-promote on (admins, with a recent second factor or a fresh code) or
/// off (admins).
async fn set_auto_promote(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<AutoPromoteForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    let on = form.on == "1";
    if on && !session.recently_confirmed() {
        let secret = signin::cookie_value(&headers, state.https).unwrap_or_default();
        let ok = !form.code.is_empty()
            && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, form.code.trim())
                .await
                .is_ok();
        if !ok {
            let detail = "on: no recent second factor";
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "chain.auto_promote",
                    target: Some(&name),
                    outcome: Outcome::Denied,
                    address: origin.address.as_deref(),
                    detail: Some(detail),
                },
            )
            .await;
            let refused = html_response(
                StatusCode::FORBIDDEN,
                ui::app_page(
                    "Not changed",
                    &session,
                    Nav::Projects,
                    &html! { h1 { "Not changed" } p.error role="alert" { "Turning on auto-promote needs your second factor again: enter a fresh authenticator code, or confirm with Halite ID." } p { a href="/projects" { "Back to projects" } } },
                ),
            );
            return refused;
        }
    }
    match chains::set_auto_promote(&state.db, &name, on).await {
        Ok(true) => {
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "chain.auto_promote",
                    target: Some(&name),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: Some(if on { "on" } else { "off" }),
                },
            )
            .await;
            Redirect::to("/projects").into_response()
        }
        Ok(false) => render(&state, &session, Some(&format!("There's no chain named {name}."))).await,
        Err(e) => {
            tracing::error!("cannot change auto-promote: {e}");
            render(&state, &session, Some("Try again.")).await
        }
    }
}

#[derive(Debug, Deserialize)]
struct DataForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    copy: String,
    #[serde(default)]
    unscrubbed: String,
    #[serde(default)]
    code: String,
}

/// Changes a chain's data-copy settings (admins). Turning copying or unscrubbed copies on
/// needs a recent second factor or a fresh code; turning them off doesn't.
async fn set_data(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<DataForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    let Some(chain) =
        chains::list(&state.db).await.ok().and_then(|all| all.into_iter().find(|c| c.name == name))
    else {
        return render(&state, &session, Some(&format!("There's no chain named {name}."))).await;
    };
    let (copy, unscrubbed) = (form.copy == "1", form.copy == "1" && form.unscrubbed == "1");
    let detail = format!(
        "copy {}, unscrubbed {}",
        if copy { "on" } else { "off" },
        if unscrubbed { "on" } else { "off" }
    );
    let more = (copy && !chain.copy_data) || (unscrubbed && !chain.unscrubbed_data);
    let event = |outcome, detail: &str| {
        let (state, actor, name, address) =
            (state.clone(), session.user.login.clone(), name.clone(), origin.address.clone());
        let detail = detail.to_owned();
        async move {
            audit::record(
                &state.db,
                Event {
                    actor: &actor,
                    action: "chain.copy_data",
                    target: Some(&name),
                    outcome,
                    address: address.as_deref(),
                    detail: Some(&detail),
                },
            )
            .await;
        }
    };
    if more && !session.recently_confirmed() {
        let secret = signin::cookie_value(&headers, state.https).unwrap_or_default();
        let ok = !form.code.is_empty()
            && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, form.code.trim())
                .await
                .is_ok();
        if !ok {
            event(Outcome::Denied, &format!("{detail}: no recent second factor")).await;
            return html_response(
                StatusCode::FORBIDDEN,
                ui::app_page(
                    "Not changed",
                    &session,
                    Nav::Projects,
                    &html! { h1 { "Not changed" } p.error role="alert" { "Allowing data copies needs your second factor again: enter a fresh authenticator code, or confirm with Halite ID." } p { a href="/projects" { "Back to projects" } } },
                ),
            );
        }
    }
    match chains::set_data(&state.db, &name, copy, unscrubbed).await {
        Ok(_) => {
            event(Outcome::Ok, &detail).await;
            Redirect::to("/projects").into_response()
        }
        Err(e) => {
            tracing::error!("cannot change data copies: {e}");
            render(&state, &session, Some("Try again.")).await
        }
    }
}

// ---------- project detail: versions, refresh, webhook ----------

/// The routes of the detail page (merged into [`routes`]).
pub fn detail_routes() -> Router<AppState> {
    Router::new()
        .route("/projects/{name}", get(detail))
        .route("/projects/{name}/refresh", post(refresh))
        .route("/projects/{name}/settings", post(save_settings))
        .route("/projects/{name}/images/accept", get(accept_images_page).post(accept_images))
        .route("/projects/{name}/status", post(check_status))
        .route("/projects/{name}/webhook", post(new_webhook))
        .route("/hooks/registry/{name}", post(webhook))
}

fn images_of(p: &ProjectRow) -> Vec<String> {
    serde_json::from_str(&p.images).unwrap_or_default()
}

fn versions_markup(
    p: &ProjectRow,
    v: &crate::versions::Versions,
    ctx: Option<&crate::deploys::DeployCtx>,
) -> Markup {
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    html! {
        @if let (Some(e), false) = (&v.error, images_of(p).is_empty()) { p.error role="alert" { "Couldn't read the registry: " (e) } }
        @if v.versions.is_empty() {
            (ui::empty(if images_of(p).is_empty() { "Set this project's image repositories to list its versions." } else { "No releases (vX.Y.Z tags present in every image) yet." }))
        } @else {
            @if let Some(why) = ctx.and_then(crate::deploys::DeployCtx::blocked) { p.muted { (why) } }
            @if let Some(note) = ctx.and_then(|c| c.bypass_note(&p.name)) { p.muted { (note) } }
            (ui::table(&["Version", ""], &v.versions.iter().map(|ver| {
                let tag = ver.to_string();
                let live = p.live.as_deref() == Some(tag.as_str());
                vec![
                    html! { @if ver.is_candidate() { "Candidate · " } code { (tag) } },
                    html! {
                        @if live { (ui::badge(Tone::Good, "live")) }
                        @if let Some(c) = ctx { (crate::deploys::deploy_cell(&p.name, *ver, live, c)) }
                    },
                ]
            }).collect::<Vec<_>>()))
        }
        @if v.fetched_at.is_some() && !images_of(p).is_empty() { p.muted { "Read from the registry " (ui::ago(v.fetched_at, now)) "." } }
    }
}

async fn versions_for(state: &AppState, p: &ProjectRow, session: &Session, force: bool) -> Markup {
    let v = crate::versions::get(
        &state.db,
        &state.registry,
        state.keys.as_deref(),
        p.id,
        &images_of(p),
        force,
        chains::accepts_candidates(&state.db, p).await.unwrap_or(false),
    )
    .await;
    let ctx = crate::deploys::DeployCtx::for_session(state, session, p).await;
    versions_markup(p, &v, ctx.as_ref())
}

/// The versions hole's content for in-page navigation; `None` for unknown projects.
pub async fn versions_fragment(state: &AppState, session: &Session, name: &str) -> Option<Markup> {
    let p = projects::find(&state.db, name).await.ok().flatten()?;
    Some(versions_for(state, &p, session, false).await)
}

async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    hx: ui::HxRequest,
    Path(name): Path<String>,
    axum::extract::Query(updated): axum::extract::Query<Updated>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Ok(Some(p)) = projects::find(&state.db, &name).await else {
        return html_response(
            StatusCode::NOT_FOUND,
            ui::app_page("Not found", &session, Nav::Projects, &html! { h1 { "No project named " (name) } }),
        );
    };
    let hole_id = format!("versions-{}", p.name);
    let can_deploy = session.user.role() >= Role::Deployer;
    let admin = session.user.role() >= Role::Admin;
    let ctx = crate::deploys::DeployCtx::for_session(&state, &session, &p).await;
    let chain = chains::of_project(&state.db, &p.name).await.ok().flatten();
    let recent = crate::jobs::search(
        &state.db,
        &crate::jobs::Filter { project: Some(p.name.clone()), ..Default::default() },
        10,
    )
    .await
    .unwrap_or_default();
    let last_status = crate::status::last(&state.db, p.id).await.ok().flatten();
    let promoted_from = crate::gates::step_to(&state.db, &p).await.ok().flatten().map(|s| s.from.name);
    let promotion = promotion_card(&state, &session, &p).await;
    let data_refresh = crate::refresh_pages::card(&state, &session, &p).await;
    let settings_confirm = Confirm::of(&state, &session).await;
    let body = html! {
        p { a href="/projects" { "← Projects" } }
        h1 { (p.display_name.as_deref().unwrap_or(&p.name)) }
        @if let Some(d) = &p.description { @for line in d.lines() { p { (line) } } }
        (ui::card("Project", &html! {
            p { "Runs on " strong { (p.agent_name) } " as " code { (p.agent_project) } "." }
            p { "Live: " code { (p.live.as_deref().unwrap_or("unknown")) } }
            @if let Some((c, (i, before, after))) = chain.as_ref().and_then(|c| c.place(&p.name).map(|place| (c, place))) {
                p {
                    "Stage " (i + 1) " of " (c.stages.len()) " in chain " strong { (c.name) }
                    @if let Some(b) = before { ", after " a href=(format!("/projects/{b}")) { (b) } }
                    @if let Some(a) = after { ", before " a href=(format!("/projects/{a}")) { (a) } }
                    "."
                }
            }
            @if let Some(from) = &promoted_from {
                p { "Versions arrive here by promotion from " a href=(format!("/projects/{from}")) { (from) } ", on its page." }
            }
            @if let Some(c) = ctx.as_ref().filter(|c| c.ready() && p.live.is_some()) {
                form method="post" action=(format!("/projects/{}/rollback", p.name))
                    hx-confirm=(format!("Roll {} back to the version before {}?", p.name, p.live.as_deref().unwrap_or("the live one"))) {
                    input type="hidden" name="_csrf" value=(c.csrf);
                    button.danger type="submit" { "Roll back" }
                }
            }
            @let images = images_of(&p);
            @if !images.is_empty() { p { "Images: " @for (i, img) in images.iter().enumerate() { @if i > 0 { ", " } code { (img) } } } }
            @if let Some(t) = &p.timeout { p { "Deploy time limit: " (t) } }
        }))
        @if admin { (ui::card("Settings", &settings_form(&p, &session.csrf, settings_confirm, updated.settings.is_some()))) }
        @if let Some(card) = &promotion { (card) }
        @if let Some(card) = &data_refresh { (card) }
        (ui::card("Health", &status_markup(last_status.as_ref(), can_deploy.then_some((p.name.as_str(), session.csrf.as_str())))))
        (ui::card("Versions", &html! {
            @if updated.registry.is_some() { p role="status" { "Registry repositories updated." } }
            @if let Some(pending) = pending_of(&p) { (pending_banner(&p, &pending, admin)) }
            (ui::hole(&hole_id, &ui::skeleton(4), hx.boosted))
            @if can_deploy {
                form method="post" action=(format!("/projects/{}/refresh", p.name)) {
                    input type="hidden" name="_csrf" value=(session.csrf);
                    button.link type="submit" { "Read the registry again" }
                }
            }
        }))
        (ui::card("Recent jobs", &html! {
            @if recent.is_empty() { (ui::empty("No jobs yet.")) } @else { (crate::history::job_rows(&recent, false)) }
            p { a href=(format!("/history?project={}", p.name)) { "Full history" } }
        }))
        @if admin { (webhook_card(&state, &p, chain.as_ref(), &session.csrf)) }
    };
    let page = ui::app_page(&p.name, &session, Nav::Projects, &body);
    if hx.boosted {
        html_response(StatusCode::OK, page)
    } else {
        let st = state.clone();
        crate::stream::page(
            &page,
            vec![crate::stream::Hole::new(
                hole_id,
                async move { versions_for(&st, &p, &session, false).await },
            )],
        )
    }
}

/// The registry webhook card (admins).
fn webhook_card(state: &AppState, p: &ProjectRow, chain: Option<&Chain>, csrf: &str) -> Markup {
    ui::card(
        "Registry webhook",
        &html! {
                    p { "Point a registry or forge webhook at this address so new versions appear at once." }
                    @if chain.is_some_and(|c| c.stages.first() == Some(&p.name)) {
                        p { strong { "This project is the first stage of chain " (chain.map_or("", |c| c.name.as_str())) ": " } "a new version the webhook reports is deployed here automatically, unless it's another major version." }
                    } @else {
                        p { "It only refreshes the list; it never deploys." }
                    }
                    pre.command { code { (state.public_url) "/hooks/registry/" (p.name) } }
                    p.muted { "Signed with a secret: GitHub's X-Hub-Signature-256 or Forgejo's X-Forgejo-Signature (HMAC-SHA256)." }
                    form method="post" action=(format!("/projects/{}/webhook", p.name))
                        hx-confirm="Create a new webhook secret? The old one stops working." {
                        input type="hidden" name="_csrf" value=(csrf);
                        button.link type="submit" { "Create a new secret" }
                    }
        },
    )
}

/// The "Promotion to <next stage>" card, for a stage that has a next one.
async fn promotion_card(state: &AppState, session: &Session, p: &ProjectRow) -> Option<Markup> {
    let step = crate::gates::step_from(&state.db, p).await.ok().flatten()?;
    let report = crate::gates::report(&state.db, &step).await.ok()?;
    let target = crate::deploys::DeployCtx::for_session(state, session, &step.to).await;
    Some(crate::promotion::card(&step, &report, session, target.as_ref()))
}

/// The health card: the last status the script reported, and a button to check now.
fn status_markup(last: Option<&crate::status::Checked>, check: Option<(&str, &str)>) -> Markup {
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    html! {
        @match last.map(|c| (&c.result, c.at)) {
            None => { (ui::empty("Not checked yet. A check runs the script's status command on the server.")) }
            Some((Err(e), at)) => {
                p.error role="alert" { "Couldn't check: " (e) }
                p.muted { "Checked " (ui::ago(Some(at), now)) "." }
            }
            Some((Ok(s), at)) => {
                p {
                    @if s.healthy { (ui::badge(Tone::Good, "healthy")) } @else { (ui::badge(Tone::Bad, "unhealthy")) }
                    " Live: " code { (s.live.as_deref().unwrap_or("nothing")) }
                    @if let Some(prev) = &s.previous { ", before it " code { (prev) } }
                }
                @if !s.services.is_empty() {
                    (ui::table(&["Service", "State"], &s.services.iter().map(|(k, v)| vec![html! { (k) }, html! { (v) }]).collect::<Vec<_>>()))
                }
                p.muted { "Checked " (ui::ago(Some(at), now)) "." }
            }
        }
        @if let Some((name, csrf)) = check {
            form method="post" action=(format!("/projects/{name}/status")) {
                input type="hidden" name="_csrf" value=(csrf);
                button.link type="submit" { "Check now" }
            }
        }
    }
}

/// Runs the script's status command on the server (deployers and admins) and shows the
/// project again; waits for the agent's answer, up to 75 s.
async fn check_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !signin::csrf_ok(&session, &form.csrf) || session.user.role() < Role::Deployer {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: deployers and admins can check a project's health, with the form's security token.",
        )
            .into_response();
    }
    if let Ok(Some(p)) = projects::find(&state.db, &name).await
        && let Err(e) = crate::status::check(&state.db, state.hub.as_deref(), &p).await
    {
        tracing::warn!("cannot store the status of {name}: {e}");
    }
    Redirect::to(&format!("/projects/{name}")).into_response()
}

async fn refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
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
    if !signin::csrf_ok(&session, given) || session.user.role() < Role::Deployer {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: deployers and admins can refresh, with the form's security token.",
        )
            .into_response();
    }
    if let Ok(Some(p)) = projects::find(&state.db, &name).await {
        let _ = crate::versions::get(
            &state.db,
            &state.registry,
            state.keys.as_deref(),
            p.id,
            &images_of(&p),
            true,
            false,
        )
        .await;
    }
    Redirect::to(&format!("/projects/{name}")).into_response()
}

#[derive(Debug, Deserialize)]
struct AcceptImagesForm {
    #[serde(rename = "_csrf")]
    csrf: String,
    images: String,
    #[serde(default)]
    code: String,
}

/// What the project page shows once (`?registry=updated`).
#[derive(Debug, Default, Deserialize)]
struct Updated {
    #[serde(default)]
    registry: Option<String>,
    #[serde(default)]
    settings: Option<String>,
}

/// The project's settings that apps may change (epic F1, story S2, D100), sent to its
/// agent. The script, environment and flags change on the server only.
fn settings_form(p: &ProjectRow, csrf: &str, confirm: Confirm, saved: bool) -> Markup {
    let images = pending_of(p).unwrap_or_else(|| images_of(p));
    let back = format!("/projects/{}", p.name);
    let markers = crate::project_changes::markers(p.changed.as_deref());
    html! {
        @if saved { p role="status" { "Settings saved on " (p.agent_name) "." } }
        p { "Sent to " (p.agent_name) "'s agent, which must be connected. The deploy script and its options change on the server." }
        form method="post" action=(format!("/projects/{}/settings", p.name)) {
            input type="hidden" name="_csrf" value=(csrf);
            label { "Display name" input name="display_name" maxlength="80" value=(p.display_name.as_deref().unwrap_or("")); }
            @if let Some(m) = markers.get("display_name") { p.muted { (m) } }
            label { "Description" textarea name="description" maxlength="500" rows="3" { (p.description.as_deref().unwrap_or("")) } }
            @if let Some(m) = markers.get("description") { p.muted { (m) } }
            label { "Deploy time limit (like 45m; empty for the default, 30m)" input name="timeout" value=(p.timeout.as_deref().unwrap_or("")); }
            @if let Some(m) = markers.get("timeout") { p.muted { (m) } }
            label { "Registry repositories, one per line" textarea name="images" rows="3" { (images.join("\n")) } }
            @if let Some(m) = markers.get("images") { p.muted { (m) } }
            @match confirm.field(&back) {
                Ok(field) => {
                    @if !matches!(confirm, Confirm::Done) { p { "Changing the time limit or the registry repositories needs your second factor again." } }
                    (field)
                }
                Err(link) => { p { "Changing the time limit or the registry repositories needs your second factor again: " (link) } }
            }
            button type="submit" { "Save settings" }
        }
    }
}

fn pending_of(p: &ProjectRow) -> Option<Vec<String>> {
    p.pending_images.as_deref().and_then(|j| serde_json::from_str(j).ok())
}

/// The registry repositories, marked "added" or "removed", then the unchanged ones (CD-4).
fn repository_changes(current: &[String], pending: &[String]) -> Markup {
    let unchanged: Vec<&String> = pending.iter().filter(|r| current.contains(r)).collect();
    html! {
        ul {
            @for r in pending.iter().filter(|r| !current.contains(r)) { li { code { (r) } " added" } }
            @for r in current.iter().filter(|r| !pending.contains(r)) { li { code { (r) } " removed" } }
        }
        @if !unchanged.is_empty() {
            p { "Unchanged" }
            ul { @for r in unchanged { li { code { (r) } } } }
        }
    }
}

/// The warning in Versions when the agent names other registry repositories (CD-4, D97);
/// admins can review them. There's no Decline: the agent's config is where the list changes.
fn pending_banner(p: &ProjectRow, pending: &[String], admin: bool) -> Markup {
    html! {
        div role="status" {
            p.warning { (p.agent_name) "'s agent names other registry repositories. Deploy keeps reading the current ones until an admin accepts them." }
            @if admin {
                details {
                    summary { "Review…" }
                    p { strong { "Registry repositories for " (p.name) } }
                    (repository_changes(&images_of(p), pending))
                    p { a href=(format!("/projects/{}/images/accept", p.name)) { "Accept…" } }
                }
            }
        }
    }
}

/// The confirmation for accepting the agent's registry repositories (CD-4, pattern 2), with
/// the inline second factor when it's needed (D98). `confirmed` says this request gave one
/// (a confirmation lasts 5 minutes, D99).
async fn accept_page(
    state: &AppState,
    session: &Session,
    name: &str,
    problem: Option<&str>,
    status: StatusCode,
    confirmed: bool,
) -> Response {
    let Ok(Some(p)) = projects::find(&state.db, name).await else {
        return Redirect::to("/projects").into_response();
    };
    let back = format!("/projects/{name}");
    let body = match pending_of(&p) {
        None => html! {
            h1 { "Nothing to accept" }
            p { (p.agent_name) "'s agent names the same registry repositories as " (name) " now." }
            p { a href=(back) { "Back to " (name) } }
        },
        Some(pending) => {
            let confirm = if confirmed { Confirm::Done } else { Confirm::of(state, session).await };
            html! {
                h1 { "Accept these registry repositories for " (name) "?" }
                @if let Some(problem) = problem { p.error role="alert" { (problem) } }
                p { "Deploy then lists versions from them. Everyone who can see " (name) " will see those versions." }
                (repository_changes(&images_of(&p), &pending))
                @match confirm.field(&format!("/projects/{name}/images/accept")) {
                    Ok(field) => {
                        form method="post" action=(format!("/projects/{name}/images/accept")) {
                            input type="hidden" name="_csrf" value=(session.csrf);
                            input type="hidden" name="images" value=(pending.join("\n"));
                            (field)
                            a href=(back) { "Cancel" } " "
                            button type="submit" { "Accept" }
                        }
                    }
                    Err(link) => { p { "Accepting them needs your second factor again. " (link) } p { a href=(back) { "Cancel" } } }
                }
            }
        }
    };
    html_response(status, ui::app_page("Accept registry repositories", session, Nav::Projects, &body))
}

/// The confirmation page (GET), admins only.
async fn accept_images_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if session.user.role() < Role::Admin {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: only admins can accept a project's registry repositories.",
        )
            .into_response();
    }
    accept_page(&state, &session, &name, None, StatusCode::OK, false).await
}

#[derive(Debug, Deserialize)]
struct SettingsForm {
    #[serde(rename = "_csrf")]
    csrf: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    timeout: String,
    #[serde(default)]
    images: String,
    #[serde(default)]
    code: String,
}

fn settings_problem(session: &Session, name: &str, message: &str, status: StatusCode) -> Response {
    let body = html! {
        h1 { "Settings not saved" }
        p.error role="alert" { (message) }
        p { a href=(format!("/projects/{name}")) { "Back to " (name) } }
    };
    html_response(status, ui::app_page("Settings not saved", session, Nav::Projects, &body))
}

/// Saves the settings form (story S2): admins; only what differs is sent to the agent.
async fn save_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<SettingsForm>,
) -> Response {
    use crate::hub::ChangeFailure;
    use crate::project_changes::{self, ChangeError};
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    if session.user.role() < Role::Admin {
        return (StatusCode::FORBIDDEN, "Forbidden: only admins can change a project's settings.")
            .into_response();
    }
    let Ok(Some(p)) = projects::find(&state.db, &name).await else {
        return settings_problem(&session, &name, "There's no such project.", StatusCode::NOT_FOUND);
    };
    let mut wanted = serde_json::Map::new();
    let text = |s: &str| s.replace("\r\n", "\n").trim().to_owned();
    for (key, new, old) in [
        ("display_name", text(&form.display_name), p.display_name.clone().unwrap_or_default()),
        ("description", text(&form.description), p.description.clone().unwrap_or_default()),
        ("timeout", text(&form.timeout), p.timeout.clone().unwrap_or_default()),
    ] {
        if new != old {
            wanted.insert(key.to_owned(), serde_json::Value::String(new));
        }
    }
    let images: Vec<String> =
        form.images.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
    if images != pending_of(&p).unwrap_or_else(|| images_of(&p)) {
        wanted.insert("images".to_owned(), serde_json::json!(images));
    }
    if wanted.is_empty() {
        return Redirect::to(&format!("/projects/{name}")).into_response();
    }
    let changes = match project_changes::from_json(&serde_json::Value::Object(wanted)) {
        Ok(c) => c,
        Err(e) => return settings_problem(&session, &name, &e.to_string(), StatusCode::BAD_REQUEST),
    };
    if project_changes::changes_what_runs(&changes) && !session.recently_confirmed() {
        let secret = signin::cookie_value(&headers, state.https).unwrap_or_default();
        let code = form.code.trim();
        let confirmed = !code.is_empty()
            && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, code).await.is_ok();
        if !confirmed {
            let message = if code.is_empty() {
                "Changing the time limit or the registry repositories needs your second factor again."
            } else {
                "That code didn't work. Enter the current one from your authenticator."
            };
            return settings_problem(&session, &name, message, StatusCode::FORBIDDEN);
        }
    }
    let what = project_changes::describe(&changes);
    match project_changes::change(&state, &name, changes, &session.user.login).await {
        Ok(_) => {
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "project.change",
                    target: Some(&name),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: Some(&what),
                },
            )
            .await;
            Redirect::to(&format!("/projects/{name}?settings=saved")).into_response()
        }
        Err(ChangeError::Agent(ChangeFailure::Offline)) => settings_problem(
            &session,
            &name,
            &format!(
                "{}'s agent isn't connected. Changes aren't queued: try again when it's back.",
                p.agent_name
            ),
            StatusCode::CONFLICT,
        ),
        Err(ChangeError::Agent(ChangeFailure::Refused(reason))) => settings_problem(
            &session,
            &name,
            &format!("{}'s agent refused it: {reason}", p.agent_name),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        Err(e) => settings_problem(&session, &name, &e.to_string(), StatusCode::GATEWAY_TIMEOUT),
    }
}

/// Accepts the image repositories the project's agent lists (epic F1, story S1): admins only.
async fn accept_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<AcceptImagesForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = check(&session, &form.csrf, &headers) {
        return r;
    }
    if session.user.role() < Role::Admin {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: only admins can accept a project's registry repositories.",
        )
            .into_response();
    }
    if !session.recently_confirmed() {
        let secret = signin::cookie_value(&headers, state.https).unwrap_or_default();
        let code = form.code.trim();
        let confirmed = !code.is_empty()
            && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, code).await.is_ok();
        if !confirmed {
            let (problem, status) = if code.is_empty() {
                ("Accepting registry repositories needs your second factor again.", StatusCode::OK)
            } else {
                (
                    "That code didn't work. Enter the current one from your authenticator.",
                    StatusCode::FORBIDDEN,
                )
            };
            return accept_page(&state, &session, &name, Some(problem), status, false).await;
        }
    }
    let images: Vec<String> = form.images.lines().map(str::to_owned).collect();
    match projects::accept_images(&state.db, &name, &images).await {
        Ok(true) => {
            let detail = format!("images {}", images.join(", "));
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "project.images.accept",
                    target: Some(&name),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: Some(&detail),
                },
            )
            .await;
            Redirect::to(&format!("/projects/{name}?registry=updated")).into_response()
        }
        Ok(false) => {
            let server = projects::find(&state.db, &name)
                .await
                .ok()
                .flatten()
                .map_or_else(String::new, |p| p.agent_name);
            let problem = format!("{server}'s agent changed this list a moment ago. Check the new list.");
            accept_page(&state, &session, &name, Some(&problem), StatusCode::CONFLICT, true).await
        }
        Err(e) => {
            tracing::error!("accepting images: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn new_webhook(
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
    let (Ok(Some(p)), Some(keys)) = (projects::find(&state.db, &name).await, state.keys.as_ref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match crate::versions::new_webhook_secret(&state.db, keys, p.id).await {
        Ok(secret) => {
            audit::record(
                &state.db,
                Event {
                    actor: &session.user.login,
                    action: "project.webhook_secret",
                    target: Some(&p.name),
                    outcome: Outcome::Ok,
                    address: origin.address.as_deref(),
                    detail: None,
                },
            )
            .await;
            let body = html! {
                p { a href=(format!("/projects/{}", p.name)) { "← " (p.name) } }
                h1 { "Webhook secret for " (p.name) }
                (ui::card("Copy it now; it isn't shown again", &html! {
                    pre.command { code { (secret) } }
                    p { "URL: " code { (state.public_url) "/hooks/registry/" (p.name) } }
                    p.muted { "Content type JSON; any event (e.g. package published). The old secret no longer works." }
                }))
            };
            html_response(StatusCode::OK, ui::app_page("Webhook secret", &session, Nav::Projects, &body))
        }
        Err(e) => {
            tracing::error!("cannot store a webhook secret: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// A registry or forge webhook: if signed with the project's secret, re-reads its
/// versions (in the background). For the first stage of a deployment chain, a new
/// version is also deployed (see the `auto_deploy` module); otherwise it never deploys.
async fn webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let (Ok(Some(p)), Some(keys)) = (projects::find(&state.db, &name).await, state.keys.clone()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let signed = crate::versions::webhook_signed(&state.db, &keys, p.id, &headers, &body).await;
    let outcome = if signed { Outcome::Ok } else { Outcome::Denied };
    audit::record(
        &state.db,
        Event {
            actor: "webhook",
            action: "webhook.registry",
            target: Some(&p.name),
            outcome,
            address: origin.address.as_deref(),
            detail: None,
        },
    )
    .await;
    if !signed {
        return (StatusCode::UNAUTHORIZED, "bad or missing signature").into_response();
    }
    match state.webhook_reads.begin(p.id) {
        crate::auto_deploy::Begun::Start => {
            let images = images_of(&p);
            tokio::spawn(crate::auto_deploy::run_reads(state, p, images));
            (StatusCode::ACCEPTED, "refreshing").into_response()
        }
        crate::auto_deploy::Begun::Queued => {
            (StatusCode::ACCEPTED, "refreshing after the current read").into_response()
        }
        crate::auto_deploy::Begun::Coalesced => {
            (StatusCode::ACCEPTED, "a refresh is already waiting").into_response()
        }
    }
}
