//! Promotion on the dashboard (epic E7, story S4b): the "Promotion to <next stage>" card
//! on a stage's page shows the gates for its live version, with "Approve" (the chain's
//! approver role) and "Promote vX to <next stage>" (deployers and admins) once they pass.

use axum::Form;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::post;
use halite_deploy_proto::{Login, ProjectName, Version};
use maud::{Markup, html};
use serde::Deserialize;

use crate::accounts::{Origin, Role, Session};
use crate::audit::{self, Event, Outcome};
use crate::ca::unix_now;
use crate::deploys::{DeployCtx, refuse};
use crate::gates::{self, GateError, Report, Step};
use crate::jobs::{self, Action};
use crate::projects;
use crate::servers::require;
use crate::signin::{self, Client};
use crate::ui::{self, Tone};
use crate::web::AppState;

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects/{name}/approve", post(approve))
        .route("/projects/{name}/promote", post(promote))
}

fn tick(ok: bool) -> Markup {
    if ok { ui::badge(Tone::Good, "done") } else { ui::badge(Tone::Warn, "not yet") }
}

/// The promotion card for a stage that has a next one: the gates for its live version and
/// the actions this session may take. `target` is the next stage's deploy context (`None`
/// for viewers).
#[must_use]
pub fn card(step: &Step, r: &Report, session: &Session, target: Option<&DeployCtx>) -> Markup {
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    let to = &step.to.name;
    let title = format!("Promotion to {to}");
    let Some(v) = r.version else {
        return ui::card(&title, &ui::empty("Nothing to promote: no release is live here yet."));
    };
    if r.already_there {
        return ui::card(
            &title,
            &html! { p { code { (v) } " is live here and on " a href=(format!("/projects/{to}")) { (to) } "." } },
        );
    }
    let approver = if step.chain.approver == Role::Admin { "an admin" } else { "a deployer or admin" };
    let others = r.blockers(now);
    let can_approve = gates::may_approve(&step.chain, session.user.role()).is_none();
    let live_major = step.to.live.as_deref().and_then(|l| l.parse::<Version>().ok()).map(Version::major);
    let major = live_major.is_some_and(|m| m != v.major());
    let body = html! {
        p { "Gates for " code { (v) } " before it goes to " a href=(format!("/projects/{to}")) { (to) } " (chain " strong { (step.chain.name) } ")." }
        ul.checks {
            li { (tick(r.succeeded_at.is_some())) " Live here, and the job that put it live succeeded"
                @if let Some(at) = r.succeeded_at { " (" (ui::ago(Some(at), now)) ")" } "." }
            li {
                (tick(gates::healthy_with(r.health.as_ref(), v)))
                " Healthy here: "
                @match &r.health {
                    None => "not checked yet",
                    Some(c) => { "last checked " (ui::ago(Some(c.at), now)) }
                }
                "; checked again when you promote."
            }
            li {
                @match (step.chain.min_hours, r.ready_at) {
                    (0, _) => { (tick(true)) " No minimum time." }
                    (h, Some(at)) if at > now => { (tick(false)) " " (h) " h here first: ready in " (gates::wait(at - now)) "." }
                    (h, Some(_)) => { (tick(true)) " " (h) " h here first: over." }
                    (h, None) => { (tick(false)) " " (h) " h here first, counted from a successful deploy." }
                }
            }
            li {
                @if let Some(a) = &r.approval {
                    (tick(true)) " Approved by " strong { (a.by) } " " (ui::ago(Some(a.at), now)) "."
                } @else if step.chain.auto_promote && !major {
                    (tick(true)) " No approval needed: this chain promotes automatically."
                } @else {
                    (tick(false)) " Approval by " (approver) "."
                }
            }
        }
        @if step.chain.auto_promote {
            p { (ui::badge(Tone::Warn, "auto-promote")) " Chain " strong { (step.chain.name) } " promotes automatically once the other gates pass, within a minute; another major version still needs a person." }
        }
        @for why in others.iter().filter(|w| !w.starts_with("The minimum time")) { p.error role="alert" { (why) } }
        @if r.approval.is_none() && can_approve && session.user.role() >= Role::Deployer {
            form.inline method="post" action=(format!("/projects/{to}/approve")) {
                input type="hidden" name="_csrf" value=(session.csrf);
                input type="hidden" name="version" value=(v.to_string());
                button type="submit" { "Approve " (v) " for " (to) }
            }
        }
        @if let Some(t) = target {
            @if let Some(why) = t.blocked() { p.muted { (to) ": " (why) } }
            @if others.is_empty() && r.approval.is_some() && t.ready() {
                form method="post" action=(format!("/projects/{to}/promote")) {
                    input type="hidden" name="_csrf" value=(t.csrf);
                    input type="hidden" name="version" value=(v.to_string());
                    @if major {
                        label.check {
                            input type="checkbox" name="major" value="1" required;
                            " Another major version than the one live on " (to) ": its review is done"
                        }
                    }
                    button type="submit" { "Promote " (v) " to " (to) }
                }
            }
        }
    };
    ui::card(&title, &body)
}

#[derive(Debug, Deserialize)]
struct GateForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    major: Option<String>,
}

async fn record(
    state: &AppState,
    by: &str,
    action: &str,
    to: &str,
    outcome: Outcome,
    origin: &Origin,
    detail: &str,
) {
    audit::record(
        &state.db,
        Event {
            actor: by,
            action,
            target: Some(to),
            outcome,
            address: origin.address.as_deref(),
            detail: Some(detail),
        },
    )
    .await;
}

/// The signed-in deployer or admin with a matching CSRF token, the step to `name` and the
/// posted version.
async fn prepare(
    state: &AppState,
    headers: &HeaderMap,
    name: &str,
    form: &GateForm,
) -> Result<(Session, Step, Version), Box<Response>> {
    let session = require(state, headers).await?;
    if !signin::csrf_ok(&session, &form.csrf) {
        let refused =
            (StatusCode::FORBIDDEN, "Forbidden: the form's security token didn't match; reload the page.");
        return Err(Box::new(refused.into_response()));
    }
    if session.user.role() < Role::Deployer {
        return Err(Box::new(refuse(
            &session,
            StatusCode::FORBIDDEN,
            None,
            "Only deployers and admins can approve or promote.",
        )));
    }
    let Ok(Some(to)) = projects::find(&state.db, name).await else {
        return Err(Box::new(refuse(&session, StatusCode::NOT_FOUND, None, "No such project.")));
    };
    let step = match gates::step_to(&state.db, &to).await {
        Ok(Some(step)) => step,
        Ok(None) => {
            return Err(Box::new(refuse(
                &session,
                StatusCode::CONFLICT,
                Some(name),
                &format!("{name} isn't a later stage of a chain: nothing is promoted to it."),
            )));
        }
        Err(e) => {
            tracing::error!("cannot read the chain of {name}: {e}");
            return Err(Box::new(refuse(
                &session,
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(name),
                "Try again.",
            )));
        }
    };
    let Ok(version) = form.version.parse::<Version>() else {
        return Err(Box::new(refuse(
            &session,
            StatusCode::BAD_REQUEST,
            Some(&step.from.name),
            "That isn't a release version (vX.Y.Z).",
        )));
    };
    Ok((session, step, version))
}

async fn approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<GateForm>,
) -> Response {
    let (session, step, version) = match prepare(&state, &headers, &name, &form).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    let by = session.user.login.clone();
    match gates::approve(&state.db, &step, version, &by, session.user.role()).await {
        Ok(new) => {
            if new {
                let detail = format!("{version} from {}", step.from.name);
                record(&state, &by, "chain.approve", &step.to.name, Outcome::Ok, &origin, &detail).await;
            }
            Redirect::to(&format!("/projects/{}", step.from.name)).into_response()
        }
        Err(GateError::Refused(why)) => {
            let detail = format!("{version}: {why}");
            record(&state, &by, "chain.approve", &step.to.name, Outcome::Denied, &origin, &detail).await;
            refuse(&session, StatusCode::CONFLICT, Some(&step.from.name), &why)
        }
        Err(GateError::Db(e)) => {
            tracing::error!("cannot approve: {e}");
            refuse(&session, StatusCode::INTERNAL_SERVER_ERROR, Some(&step.from.name), "Try again.")
        }
    }
}

async fn promote(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<GateForm>,
) -> Response {
    let (session, step, version) = match prepare(&state, &headers, &name, &form).await {
        Ok(ok) => ok,
        Err(r) => return *r,
    };
    let by = session.user.login.clone();
    let back = step.from.name.clone();
    let deny = |why: String| {
        let state = state.clone();
        let (by, to, origin, session, back) =
            (by.clone(), step.to.name.clone(), origin.clone(), session.clone(), back.clone());
        async move {
            record(&state, &by, "chain.promote", &to, Outcome::Denied, &origin, &format!("{version}: {why}"))
                .await;
            refuse(&session, StatusCode::CONFLICT, Some(&back), &why)
        }
    };
    let live_major = step.to.live.as_deref().and_then(|l| l.parse::<Version>().ok()).map(Version::major);
    let major = form.major.as_deref() == Some("1");
    if live_major.is_some_and(|m| m != version.major()) && !major {
        return deny(format!(
            "{version} is another major version than the one live on {}: tick the box to confirm its review is done.",
            step.to.name
        ))
        .await;
    }
    match gates::check_promotion(&state.db, state.hub.as_deref(), &step, version, true).await {
        Ok(()) => {}
        Err(GateError::Refused(why)) => return deny(why).await,
        Err(GateError::Db(e)) => {
            tracing::error!("cannot check a promotion: {e}");
            return refuse(&session, StatusCode::INTERNAL_SERVER_ERROR, Some(&back), "Try again.");
        }
    }
    let (Some(hub), Ok(project), Ok(login)) =
        (state.hub.as_ref(), step.to.host_project.parse::<ProjectName>(), by.parse::<Login>())
    else {
        return deny("This control plane has no host connections.".into()).await;
    };
    match jobs::start(&state.db, hub, step.to.host_id, &project, &Action::Deploy { version, major }, &login)
        .await
    {
        Ok(id) => {
            hub.job_changed(i64::try_from(id).ok());
            let detail = format!("{version} from {}: job {id}", step.from.name);
            record(&state, &by, "chain.promote", &step.to.name, Outcome::Ok, &origin, &detail).await;
            Redirect::to(&format!("/jobs/{id}")).into_response()
        }
        Err(
            e @ (jobs::StartError::Offline(_)
            | jobs::StartError::Busy { .. }
            | jobs::StartError::NotSent(_)
            | jobs::StartError::UnknownProject { .. }),
        ) => deny(e.to_string()).await,
        Err(e) => {
            tracing::error!("cannot start a promotion job: {e}");
            refuse(&session, StatusCode::INTERNAL_SERVER_ERROR, Some(&back), "The job couldn't be recorded.")
        }
    }
}
