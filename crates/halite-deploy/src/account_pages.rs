//! Account pages: your own password, authenticator and sessions (everyone), and user
//! management (admins). Changes to your own account need your current password and a
//! code; each change ends your other sessions and is audited.

use axum::Form;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use halite_auth::totp;
use maud::{Markup, html};
use serde::Deserialize;

use crate::accounts::{self, AccountError, Origin, Role, Session};
use crate::audit::{self, Event, Outcome};
use crate::ca::unix_now;
use crate::servers::require;
use crate::signin::{self, Client};
use crate::ui::{self, Nav, Tone};
use crate::web::{AppState, html_response};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/account", get(account))
        .route("/account/password", post(change_password))
        .route("/account/totp", get(totp_page).post(replace_totp))
        .route("/account/sessions/{id}/end", post(end_session))
        .route("/account/sessions/end-others", post(end_others))
        .route("/account/device-keys/{key_id}/remove", post(remove_device_key))
        .route("/users", get(users).post(add_user))
        .route("/users/{login}/role", post(set_role))
        .route("/users/{login}/reset", post(reset_user))
        .route("/users/{login}/disable", post(disable_user))
        .route("/users/{login}/owner", post(make_owner))
}

async fn record(
    state: &AppState,
    actor: &str,
    action: &str,
    target: Option<&str>,
    outcome: Outcome,
    origin: &Origin,
) {
    audit::record(
        &state.db,
        Event { actor, action, target, outcome, address: origin.address.as_deref(), detail: None },
    )
    .await;
}

fn csrf_refused(session: &Session, csrf: &str, headers: &HeaderMap) -> Option<Response> {
    let given = if csrf.is_empty() {
        headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("")
    } else {
        csrf
    };
    (!signin::csrf_ok(session, given)).then(|| {
        (StatusCode::FORBIDDEN, "Forbidden: the form's security token didn't match; reload the page.")
            .into_response()
    })
}

// ---------- your account ----------

async fn account_body(
    state: &AppState,
    session: &Session,
    cookie: &str,
    message: Option<(Tone, &str)>,
) -> Markup {
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    let sessions = accounts::user_sessions(&state.db, session.user.id, cookie).await.unwrap_or_default();
    let others = sessions.iter().filter(|s| !s.current).count();
    let device_keys = crate::device_keys::list(&state.db, session.user.id).await.unwrap_or_default();
    html! {
        h1 { "Your account" }
        @if let Some((tone, text)) = message {
            p class=(if tone == Tone::Good { "notice" } else { "error" }) role=(if tone == Tone::Good { "status" } else { "alert" }) { (text) }
        }
        p { "Signed in as " strong { (session.user.login) } " (" (session.user.role) ")." }
        @if session.user.ready {
        (ui::card("Change your password", &html! {
            form method="post" action="/account/password" {
                input type="hidden" name="_csrf" value=(session.csrf);
                label for="current" { "Current password" }
                input #current name="current" type="password" autocomplete="current-password" required;
                label for="password" { "New password (at least 12 characters)" }
                input #password name="password" type="password" autocomplete="new-password" minlength="12" maxlength="128" required;
                label for="confirm" { "New password again" }
                input #confirm name="confirm" type="password" autocomplete="new-password" required;
                label for="code" { "Code from your authenticator" }
                input #code name="code" inputmode="numeric" pattern="[0-9]{6}" maxlength="6" autocomplete="one-time-code" required;
                button type="submit" { "Change password" }
            }
            p.muted { "Your other sessions are signed out." }
        }))
        (ui::card("Authenticator", &html! {
            p { "Moving to a new phone or app? Pair the new one; the old one stops working." }
            p { a href="/account/totp" { "Pair a new authenticator" } }
        }))
        } @else {
            (ui::card("Signs in with Halite ID", &html! {
                p { "This account signs in through Halite ID, which also holds its password, authenticator and passkeys." }
                @if let Some(sso) = &state.sso {
                    p { a href=(format!("{}/account", sso.client.config().issuer)) { "Manage them in Halite ID" } }
                }
            }))
        }
        (ui::card("Where you're signed in", &html! {
            (ui::table(&["Signed in", "Last active", "From", "Browser", ""], &sessions.iter().map(|s| vec![
                ui::ago(Some(s.created_at), now),
                ui::ago(Some(s.last_seen_at), now),
                html! { (s.address.as_deref().unwrap_or("–")) },
                html! { span.muted { (s.user_agent.as_deref().map_or("–", |u| u.get(..80).unwrap_or(u))) } },
                if s.current { ui::badge(Tone::Good, "this one") } else { html! {
                    form method="post" action=(format!("/account/sessions/{}/end", s.id)) {
                        input type="hidden" name="_csrf" value=(session.csrf);
                        button.link type="submit" { "Sign out" }
                    }
                } },
            ]).collect::<Vec<_>>()))
            @if others > 0 {
                form method="post" action="/account/sessions/end-others" {
                    input type="hidden" name="_csrf" value=(session.csrf);
                    button.danger type="submit" { "Sign out everywhere else" }
                }
            }
        }))
        // `#phones` is linked from Halite ID after a password or authenticator change.
        div #phones { (ui::card("Phones that can deploy", &html! {
            @if device_keys.is_empty() {
                p.muted { "No phone can deploy for you. The Halite app adds one when you sign in to it." }
            } @else {
                p { "Each of these phones confirms deploys, rollbacks and abandons with its own key and your fingerprint or PIN. Remove a phone you no longer use or have lost." }
                (ui::table(&["Phone", "Added", "Last used", ""], &device_keys.iter().map(|k| vec![
                    html! { (k.name) },
                    ui::ago(Some(k.created_at), now),
                    ui::ago(k.last_used_at, now),
                    html! {
                        form method="post" action=(format!("/account/device-keys/{}/remove", k.key_id)) {
                            input type="hidden" name="_csrf" value=(session.csrf);
                            button.link.danger type="submit" { "Remove" }
                        }
                    },
                ]).collect::<Vec<_>>()))
            }
        })) }
    }
}

async fn remove_device_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(key_id): Path<String>,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = csrf_refused(&session, &form.csrf, &headers) {
        return r;
    }
    match crate::device_keys::revoke(&state.db, session.user.id, &key_id).await {
        Ok(true) => {
            record(&state, &session.user.login, "device_key.remove", Some(&key_id), Outcome::Ok, &origin)
                .await;
            page_with(
                &state,
                &headers,
                &session,
                StatusCode::OK,
                Some((Tone::Good, "The phone was removed; it can't deploy any more.")),
            )
            .await
        }
        Ok(false) => {
            page_with(
                &state,
                &headers,
                &session,
                StatusCode::NOT_FOUND,
                Some((Tone::Bad, "That phone isn't on your account.")),
            )
            .await
        }
        Err(e) => {
            tracing::error!("cannot remove a device key: {e}");
            page_with(
                &state,
                &headers,
                &session,
                StatusCode::INTERNAL_SERVER_ERROR,
                Some((Tone::Bad, "Something went wrong; try again.")),
            )
            .await
        }
    }
}

async fn page_with(
    state: &AppState,
    headers: &HeaderMap,
    session: &Session,
    status: StatusCode,
    message: Option<(Tone, &str)>,
) -> Response {
    let cookie = signin::cookie_value(headers, state.https).unwrap_or_default();
    let body = account_body(state, session, &cookie, message).await;
    html_response(status, ui::app_page("Your account", session, Nav::Account, &body))
}

async fn account(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match require(&state, &headers).await {
        Ok(session) => page_with(&state, &headers, &session, StatusCode::OK, None).await,
        Err(r) => *r,
    }
}

#[derive(Deserialize)]
struct PasswordForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    current: String,
    password: String,
    confirm: String,
    code: String,
}

async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Form(form): Form<PasswordForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = csrf_refused(&session, &form.csrf, &headers) {
        return r;
    }
    if form.password != form.confirm {
        return page_with(
            &state,
            &headers,
            &session,
            StatusCode::BAD_REQUEST,
            Some((Tone::Bad, "The new passwords don't match.")),
        )
        .await;
    }
    let cookie = signin::cookie_value(&headers, state.https).unwrap_or_default();
    let result = {
        let _slot = state.hash_slots.acquire().await;
        accounts::change_password(
            &state.db,
            session.user.id,
            form.current,
            &form.code,
            form.password,
            &cookie,
        )
        .await
    };
    let login = session.user.login.clone();
    match result {
        Ok(()) => {
            record(&state, &login, "account.password", Some(&login), Outcome::Ok, &origin).await;
            page_with(
                &state,
                &headers,
                &session,
                StatusCode::OK,
                Some((Tone::Good, "Password changed; your other sessions are signed out.")),
            )
            .await
        }
        Err(AccountError::Password(problem)) => {
            page_with(&state, &headers, &session, StatusCode::BAD_REQUEST, Some((Tone::Bad, &problem))).await
        }
        Err(_) => {
            record(&state, &login, "account.password", Some(&login), Outcome::Denied, &origin).await;
            page_with(
                &state,
                &headers,
                &session,
                StatusCode::BAD_REQUEST,
                Some((Tone::Bad, "Wrong current password or code.")),
            )
            .await
        }
    }
}

fn totp_form(session: &Session, secret_b32: &str, error: Option<&str>) -> Markup {
    let grouped: Vec<String> =
        secret_b32.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
    let uri = totp::otpauth_uri(
        "Halite Deploy",
        &session.user.login,
        &totp::base32_decode(secret_b32).unwrap_or_default(),
    );
    html! {
        p { a href="/account" { "← Your account" } }
        h1 { "Pair a new authenticator" }
        @if let Some(e) = error { p.error role="alert" { (e) } }
        form method="post" action="/account/totp" {
            input type="hidden" name="_csrf" value=(session.csrf);
            input type="hidden" name="secret" value=(secret_b32);
            fieldset {
                legend { "1. Confirm it's you" }
                label for="current" { "Current password" }
                input #current name="current" type="password" autocomplete="current-password" required;
                label for="code" { "Code from your current authenticator" }
                input #code name="code" inputmode="numeric" pattern="[0-9]{6}" maxlength="6" autocomplete="one-time-code" required;
            }
            fieldset {
                legend { "2. Pair the new one" }
                p { "Scan this with the new authenticator app, or type the key:" }
                (ui::qr(&uri))
                p { code.secret { (grouped.join(" ")) } }
                p { a href=(uri) { "Open in authenticator app" } }
                label for="new_code" { "Code the new authenticator shows" }
                input #new_code name="new_code" inputmode="numeric" pattern="[0-9]{6}" maxlength="6" autocomplete="one-time-code" required;
            }
            button type="submit" { "Switch to the new authenticator" }
        }
    }
}

async fn totp_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let secret = totp::base32_encode(&totp::new_secret());
    html_response(
        StatusCode::OK,
        ui::app_page("New authenticator", &session, Nav::Account, &totp_form(&session, &secret, None)),
    )
}

#[derive(Deserialize)]
struct TotpForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    current: String,
    code: String,
    secret: String,
    new_code: String,
}

async fn replace_totp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Form(form): Form<TotpForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = csrf_refused(&session, &form.csrf, &headers) {
        return r;
    }
    let cookie = signin::cookie_value(&headers, state.https).unwrap_or_default();
    let result = {
        let _slot = state.hash_slots.acquire().await;
        accounts::replace_totp(
            &state.db,
            session.user.id,
            form.current,
            &form.code,
            &form.secret,
            &form.new_code,
            &cookie,
        )
        .await
    };
    let login = session.user.login.clone();
    let again = |msg: &str| {
        html_response(
            StatusCode::BAD_REQUEST,
            ui::app_page(
                "New authenticator",
                &session,
                Nav::Account,
                &totp_form(&session, &form.secret, Some(msg)),
            ),
        )
    };
    match result {
        Ok(()) => {
            record(&state, &login, "account.totp", Some(&login), Outcome::Ok, &origin).await;
            page_with(&state, &headers, &session, StatusCode::OK, Some((Tone::Good, "New authenticator paired; the old one no longer works and your other sessions are signed out."))).await
        }
        Err(AccountError::BadCode) => {
            again("The code from the new authenticator doesn't match; check its clock and try the next code.")
        }
        Err(_) => {
            record(&state, &login, "account.totp", Some(&login), Outcome::Denied, &origin).await;
            again("Wrong current password or code.")
        }
    }
}

#[derive(Deserialize)]
struct CsrfForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
}

async fn end_session(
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
    if let Some(r) = csrf_refused(&session, &form.csrf, &headers) {
        return r;
    }
    let cookie = signin::cookie_value(&headers, state.https).unwrap_or_default();
    if accounts::end_session(&state.db, session.user.id, id, &cookie).await.unwrap_or(false) {
        record(
            &state,
            &session.user.login,
            "account.signout_session",
            Some(&session.user.login),
            Outcome::Ok,
            &origin,
        )
        .await;
    }
    Redirect::to("/account").into_response()
}

async fn end_others(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match require(&state, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = csrf_refused(&session, &form.csrf, &headers) {
        return r;
    }
    let cookie = signin::cookie_value(&headers, state.https).unwrap_or_default();
    if accounts::end_other_sessions(&state.db, session.user.id, &cookie).await.unwrap_or(0) > 0 {
        record(
            &state,
            &session.user.login,
            "account.signout_others",
            Some(&session.user.login),
            Outcome::Ok,
            &origin,
        )
        .await;
    }
    Redirect::to("/account").into_response()
}

// ---------- user management (admins) ----------

/// The session if it's an admin's, else the response to send.
async fn admin(state: &AppState, headers: &HeaderMap, csrf: Option<&str>) -> Result<Session, Box<Response>> {
    let session = require(state, headers).await?;
    if let Some(csrf) = csrf
        && let Some(r) = csrf_refused(&session, csrf, headers)
    {
        return Err(Box::new(r));
    }
    if session.user.role() < Role::Admin {
        let body = html! { h1 { "Not allowed" } p { "Only admins can manage users." } };
        return Err(Box::new(html_response(
            StatusCode::FORBIDDEN,
            ui::app_page("Not allowed", &session, Nav::Users, &body),
        )));
    }
    Ok(session)
}

async fn users_body(state: &AppState, session: &Session, message: Option<(Tone, Markup)>) -> Markup {
    let all = accounts::list(&state.db).await.unwrap_or_default();
    let roles: &[Role] = if session.user.owner {
        &[Role::Viewer, Role::Deployer, Role::Admin]
    } else {
        &[Role::Viewer, Role::Deployer]
    };
    html! {
        h1 { "Users" }
        @if let Some((tone, text)) = message {
            div class=(if tone == Tone::Good { "notice" } else { "error" }) role=(if tone == Tone::Good { "status" } else { "alert" }) { (text) }
        }
        (ui::card("Add a user", &html! {
            form.inline method="post" action="/users" {
                input type="hidden" name="_csrf" value=(session.csrf);
                label for="login" { "Login" }
                input #login name="login" required pattern="[a-z0-9][a-z0-9-]{0,38}" placeholder="mario-f";
                label for="role" { "Role" }
                select #role name="role" { @for r in roles { option value=(r.as_str()) selected[*r == Role::Viewer] { (r.as_str()) } } }
                button type="submit" { "Add and show the setup link" }
            }
            p.muted { "Viewers see everything but change nothing; deployers also deploy and roll back; admins also manage servers, projects and users. Only the owner makes, changes, resets or disables admins." }
        }))
        (ui::table(&["User", "Role", "Status", ""], &all.iter().map(|u| {
            let me = u.id == session.user.id;
            let locked = me || u.owner || (u.role() == Role::Admin && !session.user.owner);
            let status = if u.disabled_at.is_some() { ui::badge(Tone::Bad, "disabled") } else if u.ready { ui::badge(Tone::Good, "active") } else { ui::badge(Tone::Warn, "setup pending") };
            vec![
                html! { strong { (u.login) } @if me { " " span.muted { "(you)" } } },
                if locked || u.disabled_at.is_some() { html! { (u.role) @if u.owner { " · owner" } } } else { html! {
                    form.inline method="post" action=(format!("/users/{}/role", u.login)) {
                        input type="hidden" name="_csrf" value=(session.csrf);
                        select name="role" aria-label=(format!("Role of {}", u.login)) {
                            @for r in roles { option value=(r.as_str()) selected[*r == u.role()] { (r.as_str()) } }
                        }
                        button.link type="submit" { "Change" }
                    }
                } },
                status,
                if me { html! { a href="/account" { "Your account" } } } else if locked { html! {
                    @if u.owner { span.muted { "The owner" } } @else { span.muted { "Only the owner changes admins" } }
                } } else { html! {
                    div.actions {
                        @if session.user.owner && u.role() == Role::Admin && u.disabled_at.is_none() {
                            form method="post" action=(format!("/users/{}/owner", u.login))
                                hx-confirm=(format!("Make {} the owner? You stay an admin, but only {} will then manage admins.", u.login, u.login)) {
                                input type="hidden" name="_csrf" value=(session.csrf);
                                button.link type="submit" { "Make owner" }
                            }
                        }
                        form method="post" action=(format!("/users/{}/reset", u.login))
                            hx-confirm=(format!("Reset {}? Their password and authenticator are cleared, they're signed out, and they get a new setup link.", u.login)) {
                            input type="hidden" name="_csrf" value=(session.csrf);
                            button.link type="submit" { @if u.disabled_at.is_some() { "Re-enable with a setup link" } @else { "Reset" } }
                        }
                        @if u.disabled_at.is_none() {
                            form method="post" action=(format!("/users/{}/disable", u.login))
                                hx-confirm=(format!("Disable {}? They're signed out at once.", u.login)) {
                                input type="hidden" name="_csrf" value=(session.csrf);
                                button.link.danger type="submit" { "Disable" }
                            }
                        }
                    }
                } },
            ]
        }).collect::<Vec<_>>()))
    }
}

async fn users_page(
    state: &AppState,
    session: &Session,
    status: StatusCode,
    message: Option<(Tone, Markup)>,
) -> Response {
    let body = users_body(state, session, message).await;
    html_response(status, ui::app_page("Users", session, Nav::Users, &body))
}

fn setup_message(state: &AppState, login: &str, token: &str, what: &str) -> Markup {
    let minutes = accounts::SETUP_LIFETIME.as_secs() / 60;
    html! {
        p { (what) " Send " strong { (login) } " this setup link; it works once, for " (minutes) " minutes, and isn't shown again:" }
        pre.command { code { (state.public_url) "/setup/" (token) } }
    }
}

async fn users(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match admin(&state, &headers, None).await {
        Ok(session) => users_page(&state, &session, StatusCode::OK, None).await,
        Err(r) => *r,
    }
}

#[derive(Deserialize)]
struct AddForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    login: String,
    #[serde(default)]
    role: String,
}

async fn add_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Form(form): Form<AddForm>,
) -> Response {
    let session = match admin(&state, &headers, Some(&form.csrf)).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let login = form.login.trim();
    let (Ok(_), Ok(role)) = (login.parse::<halite_deploy_proto::Login>(), form.role.parse::<Role>()) else {
        return users_page(
            &state,
            &session,
            StatusCode::BAD_REQUEST,
            Some((
                Tone::Bad,
                html! { "Logins use lowercase letters, digits and dashes (1-39); choose a role." },
            )),
        )
        .await;
    };
    if role == Role::Admin && !session.user.owner {
        let m = html! { "Only the owner can add admins. Add them as a deployer or viewer; the owner can make them an admin." };
        return users_page(&state, &session, StatusCode::FORBIDDEN, Some((Tone::Bad, m))).await;
    }
    match accounts::add(&state.db, login, role).await {
        Ok(token) => {
            record(&state, &session.user.login, "user.add", Some(login), Outcome::Ok, &origin).await;
            let msg = setup_message(&state, login, &token, &format!("Added {login} as {}.", role.as_str()));
            users_page(&state, &session, StatusCode::OK, Some((Tone::Good, msg))).await
        }
        Err(e) => {
            users_page(&state, &session, StatusCode::CONFLICT, Some((Tone::Bad, html! { (e.to_string()) })))
                .await
        }
    }
}

/// Refuses changes that would lock everyone out: acting on yourself, or demoting or
/// disabling the last enabled admin.
async fn guard(
    state: &AppState,
    session: &Session,
    login: &str,
    removes_admin: bool,
    promotes: bool,
) -> Result<accounts::UserRow, Markup> {
    if login == session.user.login {
        return Err(
            html! { "Change your own account on " a href="/account" { "Your account" } "; another admin must change your role or disable you." },
        );
    }
    let target = accounts::find(&state.db, login).await.map_err(|e| html! { (e.to_string()) })?;
    // Admins manage deployers and viewers; only the owner makes, changes, resets or
    // disables admins.
    if (target.role() == Role::Admin || promotes) && !session.user.owner {
        return Err(
            html! { "Only the owner can make someone an admin, or change, reset or disable an admin." },
        );
    }
    if target.owner {
        return Err(html! { (login) " is the owner. Make another admin the owner first." });
    }
    if removes_admin
        && target.role() == Role::Admin
        && target.disabled_at.is_none()
        && accounts::active_admins(&state.db).await.unwrap_or(0) <= 1
    {
        return Err(html! { (login) " is the last admin." });
    }
    Ok(target)
}

#[derive(Deserialize)]
struct RoleForm {
    #[serde(rename = "_csrf", default)]
    csrf: String,
    #[serde(default)]
    role: String,
}

async fn set_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(login): Path<String>,
    Form(form): Form<RoleForm>,
) -> Response {
    let session = match admin(&state, &headers, Some(&form.csrf)).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Ok(role) = form.role.parse::<Role>() else {
        return users_page(
            &state,
            &session,
            StatusCode::BAD_REQUEST,
            Some((Tone::Bad, html! { "Unknown role." })),
        )
        .await;
    };
    if let Err(m) = guard(&state, &session, &login, role != Role::Admin, role == Role::Admin).await {
        return users_page(&state, &session, StatusCode::CONFLICT, Some((Tone::Bad, m))).await;
    }
    if accounts::set_role(&state.db, &login, role).await.is_ok() {
        let detail = format!("role {}", role.as_str());
        audit::record(
            &state.db,
            Event {
                actor: &session.user.login,
                action: "user.role",
                target: Some(&login),
                outcome: Outcome::Ok,
                address: origin.address.as_deref(),
                detail: Some(&detail),
            },
        )
        .await;
    }
    Redirect::to("/users").into_response()
}

async fn reset_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(login): Path<String>,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match admin(&state, &headers, Some(&form.csrf)).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(m) = guard(&state, &session, &login, false, false).await {
        return users_page(&state, &session, StatusCode::CONFLICT, Some((Tone::Bad, m))).await;
    }
    match accounts::reset(&state.db, &login).await {
        Ok(token) => {
            record(&state, &session.user.login, "user.reset", Some(&login), Outcome::Ok, &origin).await;
            let msg = setup_message(
                &state,
                &login,
                &token,
                &format!("Reset {login}: signed out, password and authenticator cleared."),
            );
            users_page(&state, &session, StatusCode::OK, Some((Tone::Good, msg))).await
        }
        Err(e) => {
            users_page(&state, &session, StatusCode::NOT_FOUND, Some((Tone::Bad, html! { (e.to_string()) })))
                .await
        }
    }
}

async fn disable_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(login): Path<String>,
    Form(form): Form<CsrfForm>,
) -> Response {
    let session = match admin(&state, &headers, Some(&form.csrf)).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(m) = guard(&state, &session, &login, true, false).await {
        return users_page(&state, &session, StatusCode::CONFLICT, Some((Tone::Bad, m))).await;
    }
    if accounts::disable(&state.db, &login).await.is_ok() {
        record(&state, &session.user.login, "user.disable", Some(&login), Outcome::Ok, &origin).await;
    }
    Redirect::to("/users").into_response()
}

/// Hands ownership to another enabled admin (the owner only).
async fn make_owner(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Path(login): Path<String>,
    Form(form): Form<RoleForm>,
) -> Response {
    let session = match admin(&state, &headers, Some(&form.csrf)).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !session.user.owner {
        let m = html! { "Only the owner can hand over ownership." };
        return users_page(&state, &session, StatusCode::FORBIDDEN, Some((Tone::Bad, m))).await;
    }
    match accounts::transfer_ownership(&state.db, &login).await {
        Ok(()) => {
            record(&state, &session.user.login, "user.owner", Some(&login), Outcome::Ok, &origin).await;
            // A fresh page: this request's session still says we're the owner.
            Redirect::to("/users").into_response()
        }
        Err(e) => {
            users_page(&state, &session, StatusCode::CONFLICT, Some((Tone::Bad, html! { (e.to_string()) })))
                .await
        }
    }
}
