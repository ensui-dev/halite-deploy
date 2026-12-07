//! Halite Deploy's project editor (CD-9 hosting the shared editor FL-7; epic F1, story S3):
//! admins change the settings apps may change (D100: display name, description, deploy time
//! limit, registry repositories), review the values compared, then save; the change goes to
//! the project's host through Deploy's own listener. Changes to what runs (the time limit
//! and the repositories) need a fresh second factor (D98, D99). The script, environment and
//! flags change on the server only, with `halite-host project`.

use axum::Form;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::post;
use maud::{Markup, html};
use serde::Deserialize;

use crate::accounts::{Role, Session};
use crate::audit::{self, Event, Outcome};
use crate::project_pages::{Confirm, images_of, pending_of};
use crate::projects::{self, ProjectRow};
use crate::servers::require;
use crate::signin::{self, Client};
use crate::ui::{self, Nav};
use crate::web::{AppState, html_response};

/// The routes of the editor.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects/{name}/settings", post(save))
        .route("/projects/{name}/settings/review", post(review))
        .route("/projects/{name}/settings/edit", post(edit))
}

/// The settings, in the order they're shown: key (as in the protocol) and label.
const SETTINGS: [(&str, &str); 4] = [
    ("display_name", "Display name"),
    ("description", "Description"),
    ("timeout", "Timeout"),
    ("images", "Registry repositories"),
];

const WHAT_RUNS_NEEDS_A_SECOND_FACTOR: &str =
    "Changing the timeout or the registry repositories needs your second factor again.";

/// A project's editable settings, as text (empty for none).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Values {
    display_name: String,
    description: String,
    timeout: String,
    images: Vec<String>,
}

/// A timeout as people write it (voice rule 7): `45m` → "45 min", `1h` → "1 h", `90s` → "90 s".
/// Anything else is shown as it is.
#[must_use]
pub fn timeout_words(wire: &str) -> String {
    let Some(at) = wire.find(|c: char| !c.is_ascii_digit()).filter(|&i| i > 0) else {
        return wire.to_owned();
    };
    let (n, unit) = wire.split_at(at);
    match unit {
        "s" => format!("{n} s"),
        "m" => format!("{n} min"),
        "h" => format!("{n} h"),
        _ => wire.to_owned(),
    }
}

/// A timeout as typed ("45 min", "45min", "45 m", "1 h", "90 sec", or the server's own `45m`)
/// in the form `halite-host` takes. Anything else is passed on as typed, for the server to refuse
/// with its reason.
fn timeout_wire(typed: &str) -> String {
    let t = typed.trim().to_ascii_lowercase();
    let Some(at) = t.find(|c: char| !c.is_ascii_digit()).filter(|&i| i > 0) else {
        return typed.trim().to_owned();
    };
    let (n, unit) = t.split_at(at);
    let unit = match unit.trim() {
        "s" | "sec" | "secs" | "second" | "seconds" => "s",
        "m" | "min" | "mins" | "minute" | "minutes" => "m",
        "h" | "hr" | "hrs" | "hour" | "hours" => "h",
        _ => return typed.trim().to_owned(),
    };
    format!("{n}{unit}")
}

fn text(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_owned()
}

fn lines(s: &str) -> Vec<String> {
    s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

impl Values {
    /// The values as they are now; images waiting for acceptance count as the list.
    fn of(p: &ProjectRow) -> Self {
        Self {
            display_name: p.display_name.clone().unwrap_or_default(),
            description: p.description.clone().unwrap_or_default(),
            timeout: p.timeout.clone().unwrap_or_default(),
            images: pending_of(p).unwrap_or_else(|| images_of(p)),
        }
    }

    fn text(&self, key: &str) -> String {
        match key {
            "display_name" => self.display_name.clone(),
            "description" => self.description.clone(),
            "timeout" => self.timeout.clone(),
            _ => self.images.join("\n"),
        }
    }

    /// The keys whose values differ.
    fn changed(&self, other: &Self) -> Vec<&'static str> {
        SETTINGS.iter().map(|(k, _)| *k).filter(|k| self.text(k) != other.text(k)).collect()
    }

    /// The protocol's changes from `self` to `new`, or `None` if nothing differs.
    fn changes_to(&self, new: &Self) -> Result<Option<halite_deploy_proto::ProjectChanges>, String> {
        let mut wanted = serde_json::Map::new();
        for key in self.changed(new) {
            let value = if key == "images" {
                serde_json::json!(new.images)
            } else {
                serde_json::Value::String(new.text(key))
            };
            wanted.insert(key.to_owned(), value);
        }
        if wanted.is_empty() {
            return Ok(None);
        }
        crate::project_changes::from_json(&serde_json::Value::Object(wanted))
            .map(Some)
            .map_err(|e| e.to_string())
    }

    /// The values as hidden fields, named `{prefix}{key}`.
    fn hidden(&self, prefix: &str) -> Markup {
        html! {
            @for (key, _) in SETTINGS {
                input type="hidden" name=(format!("{prefix}{key}")) value=(self.text(key));
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct EditorForm {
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
    /// The values the form was made from, to notice changes made meanwhile; a field left
    /// out isn't checked.
    base_display_name: Option<String>,
    base_description: Option<String>,
    base_timeout: Option<String>,
    base_images: Option<String>,
    #[serde(default)]
    code: String,
}

impl EditorForm {
    fn values(&self) -> Values {
        Values {
            display_name: text(&self.display_name),
            description: text(&self.description),
            timeout: timeout_wire(&text(&self.timeout)),
            images: lines(&self.images),
        }
    }

    /// Whether a value the form was made from differs from the project's now.
    fn changed_meanwhile(&self, now: &Values) -> bool {
        [
            (&self.base_display_name, "display_name"),
            (&self.base_description, "description"),
            (&self.base_timeout, "timeout"),
        ]
        .into_iter()
        .any(|(base, key)| base.as_deref().is_some_and(|b| text(b) != now.text(key)))
            || self.base_images.as_deref().is_some_and(|b| lines(b) != now.images)
    }
}

/// Whether the project's host is connected to this Halite Deploy now.
fn online(state: &AppState, p: &ProjectRow) -> bool {
    state.hub.as_ref().is_some_and(|h| h.connected().iter().any(|c| c.id == p.host_id))
}

fn offline_sentence(p: &ProjectRow) -> String {
    format!("{} is offline. Changes are made on the server, so it needs to be online.", p.host_name)
}

/// The editable fields, filled with `values`, with who changed each from an app. Pattern 13:
/// each label above its field, one column, the hint under the field (and named by it), then
/// the marker. They sit straight in the form, whose grid stacks them.
fn fields(p: &ProjectRow, values: &Values, enabled: bool) -> Markup {
    let markers = crate::project_changes::markers(p.changed.as_deref());
    let marker = |key: &str| html! { @if let Some(m) = markers.get(key) { small.muted { (m) } } };
    html! {
        label for="settings-display-name" { "Display name" }
        input #settings-display-name name="display_name" maxlength="80" value=(values.display_name) disabled[!enabled];
        (marker("display_name"))
        label for="settings-description" { "Description" }
        textarea #settings-description name="description" maxlength="500" rows="3" disabled[!enabled] { (values.description) }
        (marker("description"))
        label for="settings-timeout" { "Timeout" }
        input #settings-timeout name="timeout" value=(timeout_words(&values.timeout)) aria-describedby="settings-timeout-hint" disabled[!enabled];
        small.muted #settings-timeout-hint { "Like 45 min. Leave empty for the default, 30 min." }
        (marker("timeout"))
        label for="settings-images" { "Registry repositories" }
        textarea #settings-images name="images" rows="3" aria-describedby="settings-images-hint" disabled[!enabled] { (values.images.join("\n")) }
        small.muted #settings-images-hint { "One per line." }
        (marker("images"))
    }
}

/// The editor form, sent to the review step.
fn editor(p: &ProjectRow, csrf: &str, values: &Values, base: &Values, enabled: bool) -> Markup {
    html! {
        form method="post" action=(format!("/projects/{}/settings/review", p.name)) {
            input type="hidden" name="_csrf" value=(csrf);
            (base.hidden("base_"))
            (fields(p, values, enabled))
            button type="submit" disabled[!enabled] { "Review changes" }
        }
    }
}

/// The project page's Settings card (admins).
#[must_use]
pub fn card(state: &AppState, p: &ProjectRow, csrf: &str, saved: bool) -> Markup {
    let now = Values::of(p);
    let enabled = online(state, p);
    html! {
        @if saved { p role="status" { "Settings saved on " (p.host_name) "." } }
        @if enabled {
            p { "Changes go to " (p.host_name) ". The deploy script and its options change on the server." }
        } @else {
            p { (offline_sentence(p)) " " a href="/servers" { "Servers" } }
        }
        (editor(p, csrf, &now, &now, enabled))
    }
}

async fn admin_and_project(
    state: &AppState,
    headers: &HeaderMap,
    name: &str,
    csrf: &str,
) -> Result<(Session, ProjectRow), Box<Response>> {
    let session = require(state, headers).await?;
    if let Some(r) = crate::project_pages::check(&session, csrf, headers) {
        return Err(Box::new(r));
    }
    if session.user.role() < Role::Admin {
        return Err(Box::new(
            (StatusCode::FORBIDDEN, "Forbidden: only admins can change a project's settings.")
                .into_response(),
        ));
    }
    match projects::find(&state.db, name).await {
        Ok(Some(p)) => Ok((session, p)),
        _ => Err(Box::new(html_response(
            StatusCode::NOT_FOUND,
            ui::app_page("Not found", &session, Nav::Projects, &html! { h1 { "There's no such project." } }),
        ))),
    }
}

/// The editor on its own page, keeping what was typed (edit again, or a value refused).
fn edit_page(
    session: &Session,
    p: &ProjectRow,
    values: &Values,
    base: &Values,
    problem: Option<&str>,
) -> Markup {
    let body = html! {
        h1 { "Change " (p.name) "'s settings" }
        @if let Some(problem) = problem { p.error role="alert" { (problem) } }
        p { "Changes go to " (p.host_name) ". The deploy script and its options change on the server." }
        (editor(p, &session.csrf, values, base, true))
        p { a href=(format!("/projects/{}", p.name)) { "Back to " (p.name) } }
    };
    ui::app_page("Change settings", session, Nav::Projects, &body)
}

fn shown(key: &str, values: &Values) -> Markup {
    let value = values.text(key);
    html! {
        @if value.is_empty() {
            span.muted { @if key == "timeout" { "the default, 30 min" } @else { "none" } }
        } @else if key == "images" {
            @for (i, image) in values.images.iter().enumerate() { @if i > 0 { br; } code { (image) } }
        } @else if key == "timeout" {
            (timeout_words(&value))
        } @else {
            (value)
        }
    }
}

struct Review<'a> {
    now: &'a Values,
    new: &'a Values,
    changed_meanwhile: bool,
    problem: Option<&'a str>,
}

/// The review step: the settings that change, now and new, then the second factor if what
/// runs changes, and [Save changes].
async fn review_page(state: &AppState, session: &Session, p: &ProjectRow, r: &Review<'_>) -> Markup {
    let changed = r.now.changed(r.new);
    let what_runs = changed.iter().any(|k| matches!(*k, "timeout" | "images"));
    let back = format!("/projects/{}", p.name);
    let confirm = if what_runs { Confirm::of(state, session).await } else { Confirm::Done };
    let body = html! {
        h1 { "Review changes to " (p.name) }
        @if r.changed_meanwhile {
            p.error role="alert" { (p.name) "'s settings changed while you were editing. Check the new values before saving." }
        }
        @if let Some(problem) = r.problem { p.error role="alert" { (problem) } }
        @if changed.is_empty() {
            p { "Nothing to save: these values are already set." }
        } @else {
            h2 { "Settings" }
            table {
                thead { tr { th { "Setting" } th { "Now" } th { "New" } } }
                tbody {
                    @for (key, label) in SETTINGS.iter().filter(|(k, _)| changed.contains(k)) {
                        tr { td { (label) } td { (shown(key, r.now)) } td { (shown(key, r.new)) } }
                    }
                }
            }
            form method="post" action=(format!("/projects/{}/settings", p.name)) {
                input type="hidden" name="_csrf" value=(session.csrf);
                (r.new.hidden(""))
                (r.now.hidden("base_"))
                p { "Changes go to " (p.host_name) "." }
                @match confirm.field(&back) {
                    Ok(field) => {
                        @if !matches!(confirm, Confirm::Done) { p { (WHAT_RUNS_NEEDS_A_SECOND_FACTOR) } }
                        (field)
                        button type="submit" { "Save changes" }
                    }
                    Err(link) => { p { (WHAT_RUNS_NEEDS_A_SECOND_FACTOR) " " (link) " Then review your changes again." } }
                }
            }
        }
        form method="post" action=(format!("/projects/{}/settings/edit", p.name)) {
            input type="hidden" name="_csrf" value=(session.csrf);
            (r.new.hidden(""))
            (r.now.hidden("base_"))
            button.link type="submit" { "Edit again" }
        }
        p { a href=(back) { "Back to " (p.name) } }
    };
    ui::app_page("Review changes", session, Nav::Projects, &body)
}

/// Shows the changes compared (no change is sent yet).
async fn review(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(form): Form<EditorForm>,
) -> Response {
    let (session, p) = match admin_and_project(&state, &headers, &name, &form.csrf).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let (now, new) = (Values::of(&p), form.values());
    let changed_meanwhile = form.changed_meanwhile(&now);
    if let Err(problem) = now.changes_to(&new) {
        let base = Values::of(&p);
        return html_response(StatusCode::BAD_REQUEST, edit_page(&session, &p, &new, &base, Some(&problem)));
    }
    if now.changed(&new).is_empty() && !changed_meanwhile {
        return Redirect::to(&format!("/projects/{name}")).into_response();
    }
    let r = Review { now: &now, new: &new, changed_meanwhile, problem: None };
    html_response(StatusCode::OK, review_page(&state, &session, &p, &r).await)
}

/// The editor again, with the values from the review.
async fn edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(form): Form<EditorForm>,
) -> Response {
    let (session, p) = match admin_and_project(&state, &headers, &name, &form.csrf).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    html_response(StatusCode::OK, edit_page(&session, &p, &form.values(), &Values::of(&p), None))
}

/// Saves the reviewed changes: only what differs is sent to the host.
async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(name): Path<String>,
    Form(form): Form<EditorForm>,
) -> Response {
    use crate::hub::ChangeFailure;
    use crate::project_changes::{self, ChangeError};
    let (session, p) = match admin_and_project(&state, &headers, &name, &form.csrf).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let (now, new) = (Values::of(&p), form.values());
    let again = async |status: StatusCode, changed_meanwhile: bool, problem: Option<&str>| {
        let r = Review { now: &now, new: &new, changed_meanwhile, problem };
        html_response(status, review_page(&state, &session, &p, &r).await)
    };
    if form.changed_meanwhile(&now) {
        return again(StatusCode::CONFLICT, true, None).await;
    }
    let changes = match now.changes_to(&new) {
        Ok(Some(c)) => c,
        Ok(None) => return Redirect::to(&format!("/projects/{name}")).into_response(),
        Err(problem) => {
            return html_response(
                StatusCode::BAD_REQUEST,
                edit_page(&session, &p, &new, &now, Some(&problem)),
            );
        }
    };
    if project_changes::changes_what_runs(&changes) && !session.recently_confirmed() {
        let secret = signin::cookie_value(&headers, state.https).unwrap_or_default();
        let code = form.code.trim();
        let confirmed = !code.is_empty()
            && crate::accounts::confirm_with_code(&state.db, &secret, session.user.id, code).await.is_ok();
        if !confirmed {
            let problem = if code.is_empty() {
                WHAT_RUNS_NEEDS_A_SECOND_FACTOR
            } else {
                "That code didn't work. Enter the current one from your authenticator."
            };
            return again(StatusCode::FORBIDDEN, false, Some(problem)).await;
        }
    }
    let what = project_changes::describe(&changes);
    match project_changes::change(&state, &name, changes, &session.user.login).await {
        Ok(_) => {
            let e = Event {
                actor: &session.user.login,
                action: "project.change",
                target: Some(&name),
                outcome: Outcome::Ok,
                address: origin.address.as_deref(),
                detail: Some(&what),
            };
            audit::record(&state.db, e).await;
            Redirect::to(&format!("/projects/{name}?settings=saved")).into_response()
        }
        Err(ChangeError::Host(ChangeFailure::Offline)) => {
            again(StatusCode::CONFLICT, false, Some(&offline_sentence(&p))).await
        }
        Err(ChangeError::Host(ChangeFailure::Refused(reason))) => {
            let problem = format!("{} didn't accept the change. {reason}", p.host_name);
            again(StatusCode::UNPROCESSABLE_ENTITY, false, Some(&problem)).await
        }
        Err(e) => again(StatusCode::GATEWAY_TIMEOUT, false, Some(&e.to_string())).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(name: &str, timeout: &str, images: &[&str]) -> Values {
        Values {
            display_name: name.to_owned(),
            description: String::new(),
            timeout: timeout.to_owned(),
            images: images.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn only_what_differs_is_changed() {
        let now = values("App", "", &["ghcr.io/a/app"]);
        assert!(now.changes_to(&now).unwrap().is_none());
        let new = values("App", "45m", &["ghcr.io/a/app"]);
        assert_eq!(now.changed(&new), ["timeout"]);
        let changes = now.changes_to(&new).unwrap().unwrap();
        assert!(crate::project_changes::changes_what_runs(&changes));
        assert!(now.changes_to(&values("App", "soon", &[])).is_err());
    }

    #[test]
    fn notices_values_changed_meanwhile() {
        let form = |base_timeout: Option<&str>, base_images: Option<&str>| EditorForm {
            csrf: String::new(),
            display_name: String::new(),
            description: String::new(),
            timeout: String::new(),
            images: String::new(),
            base_display_name: None,
            base_description: None,
            base_timeout: base_timeout.map(str::to_owned),
            base_images: base_images.map(str::to_owned),
            code: String::new(),
        };
        let now = values("App", "45m", &["ghcr.io/a/app"]);
        assert!(!form(None, None).changed_meanwhile(&now), "fields left out aren't checked");
        assert!(!form(Some("45m"), Some("ghcr.io/a/app\r\n")).changed_meanwhile(&now));
        assert!(form(Some("20m"), None).changed_meanwhile(&now));
        assert!(form(None, Some("ghcr.io/b/app")).changed_meanwhile(&now));
    }

    #[test]
    fn timeouts_are_written_in_words_and_typed_either_way() {
        assert_eq!(
            (timeout_words("45m"), timeout_words("1h"), timeout_words("90s")),
            ("45 min".into(), "1 h".into(), "90 s".into())
        );
        assert_eq!(timeout_words("soon"), "soon");
        for typed in ["45 min", "45min", "45 m", "45m", "45 Minutes"] {
            assert_eq!(timeout_wire(typed), "45m", "{typed}");
        }
        assert_eq!((timeout_wire("1 h"), timeout_wire("90 sec")), ("1h".into(), "90s".into()));
        assert_eq!(timeout_wire("half an hour"), "half an hour", "left for the server to refuse");
    }
}
