//! The "Refresh from <last stage>" card on an earlier chain stage's page, and starting a
//! refresh (epic E7, story S5b): admins, with a recent second factor, on chains that allow
//! copying data. See the refresh module for the steps.

use axum::Form;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::post;
use maud::{Markup, html};
use serde::Deserialize;

use crate::accounts::{Role, Session};
use crate::ca::unix_now;
use crate::project_pages::Confirm;
use crate::projects::{self, ProjectRow};
use crate::refresh::{self, RefreshRow};
use crate::servers::require;
use crate::signin;
use crate::ui::{self, Nav, Tone};
use crate::web::{AppState, html_response};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new().route("/projects/{name}/data-refresh", post(start))
}

fn job_link(label: &str, job: Option<i64>) -> Markup {
    html! { @if let Some(j) = job { (label) " " a href=(format!("/jobs/{j}")) { "job " (j) } } }
}

fn last_markup(r: &RefreshRow) -> Markup {
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    html! {
        p {
            @match r.state.as_str() {
                "running" => { (ui::badge(Tone::Warn, "running")) " Refreshing (" (r.step) "), started by " (r.requested_by) " " (ui::ago(Some(r.created_at), now)) "." }
                "succeeded" => { (ui::badge(Tone::Good, "refreshed")) " Last refreshed by " (r.requested_by) " " (ui::ago(r.finished_at, now)) "." }
                _ => { (ui::badge(Tone::Bad, "failed")) " The last refresh, by " (r.requested_by) ", failed: " (r.message.as_deref().unwrap_or("")) }
            }
        }
        p.muted {
            @if let Some(v) = &r.version { "Version " code { (v) } ". " }
            (job_link("Deploy:", r.deploy_job)) " " (job_link("Export:", r.export_job)) " " (job_link("Import:", r.import_job))
        }
    }
}

/// The card for an earlier stage of a chain that allows copying data; `None` otherwise.
pub async fn card(state: &AppState, session: &Session, p: &ProjectRow) -> Option<Markup> {
    let (chain, source) = refresh::source_of(&state.db, p).await.ok().flatten()?;
    if !chain.copy_data {
        return None;
    }
    let last = refresh::last(&state.db, p.id).await.ok().flatten();
    let confirm = Confirm::of(state, session).await;
    let back = format!("/projects/{}", p.name);
    let body = html! {
        p {
            "Brings " strong { (p.name) } " to the version live on " a href=(format!("/projects/{}", source.name)) { (source.name) }
            ", then replaces its data with a copy of " (source.name) "'s. "
            @if chain.unscrubbed_data {
                (ui::badge(Tone::Bad, "unscrubbed")) " Chain " (chain.name) " allows copies that aren't scrubbed of personal data."
            } @else {
                "The copy is scrubbed of personal data by " (source.name) "'s script."
            }
        }
        p.muted { "The scripts move the data through the project's own storage; Halite Deploy only passes on where the copy is." }
        @if let Some(r) = &last { (last_markup(r)) }
        @if session.user.role() >= Role::Admin && last.as_ref().is_none_or(|r| r.state != "running") {
            @match confirm.field(&back) {
                Ok(field) => {
                    form method="post" action=(format!("/projects/{}/data-refresh", p.name))
                        hx-confirm=(format!("Replace {}'s data with a copy of {}'s?", p.name, source.name)) {
                        input type="hidden" name="_csrf" value=(session.csrf);
                        (field)
                        button.danger type="submit" { "Refresh " (p.name) " from " (source.name) }
                    }
                }
                Err(link) => { p.muted { "To refresh " (p.name) " from " (source.name) ": " (link) } }
            }
        }
    };
    Some(ui::card(&format!("Refresh from {}", source.name), &body))
}

#[derive(Debug, Deserialize)]
struct StartForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    code: String,
}

fn refused(session: &Session, status: StatusCode, back: &str, why: &str) -> Response {
    let body = html! {
        h1 { "Not started" }
        p.error role="alert" { (why) }
        p { a href=(format!("/projects/{back}")) { "Back to " (back) } }
    };
    html_response(status, ui::app_page("Not started", session, Nav::Projects, &body))
}

async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(form): Form<StartForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !signin::csrf_ok(&session, &form.csrf) {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: the form's security token didn't match; reload the page.",
        )
            .into_response();
    }
    if session.user.role() < Role::Admin {
        return refused(
            &session,
            StatusCode::FORBIDDEN,
            &name,
            "Only admins can refresh a stage from production.",
        );
    }
    if !session.recently_confirmed() {
        let secret = signin::cookie_value(&headers, state.https).unwrap_or_default();
        let ok = !form.code.is_empty()
            && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, form.code.trim())
                .await
                .is_ok();
        if !ok {
            return refused(
                &session,
                StatusCode::FORBIDDEN,
                &name,
                "Refreshing from production needs your second factor again: enter a fresh authenticator code, or confirm with Halite ID.",
            );
        }
    }
    let Ok(Some(target)) = projects::find(&state.db, &name).await else {
        return refused(&session, StatusCode::NOT_FOUND, &name, "No such project.");
    };
    match refresh::start(&state, &target, &session.user.login).await {
        Ok(_) => Redirect::to(&format!("/projects/{name}")).into_response(),
        Err(why) => refused(&session, StatusCode::CONFLICT, &name, &why),
    }
}
