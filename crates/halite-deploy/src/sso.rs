//! Signing in through Halite ID (E5-S4): `/auth/start` sends people to Halite ID, and
//! `/auth/callback` turns its answer into a session. The account's role comes from Halite
//! ID's `roles` claim (the highest of admin, deployer, viewer), and the sign-in must have
//! used a second factor (`amr` contains `mfa`). One local admin keeps signing in with its
//! own password and authenticator, for when Halite ID is down.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use halite_oidc::{Client as OidcClient, Config as OidcConfig, Pending};
use serde::Deserialize;

use crate::accounts::{self, Origin, Role, SsoAccount, SsoRefusal};
use crate::audit::{self, Event, Outcome};
use crate::config::HaliteIdConfig;
use crate::signin::Client;
use crate::web::{AppState, html_response};
use maud::{Markup, html};

/// The cookie binding a sign-in to the browser that started it.
const STATE_COOKIE: &str = "halite_sso";

/// Signing in through Halite ID, as configured.
pub struct Sso {
    /// The sign-in client.
    pub client: OidcClient,
    /// The one account that still signs in locally.
    pub local_admin: String,
}

impl std::fmt::Debug for Sso {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sso")
            .field("issuer", &self.client.config().issuer)
            .field("local_admin", &self.local_admin)
            .finish_non_exhaustive()
    }
}

impl Sso {
    /// From the configuration; the redirect URI is `<public_url>/auth/callback`.
    ///
    /// # Errors
    /// What's wrong (unreadable secret file, unusable settings).
    pub fn from_config(cfg: &HaliteIdConfig, public_url: &str) -> Result<Self, String> {
        let client = OidcClient::new(OidcConfig {
            issuer: cfg.issuer.clone(),
            client_id: cfg.client_id.clone(),
            client_secret: cfg.client_secret()?,
            redirect_uri: format!("{}/auth/callback", public_url.trim_end_matches('/')),
            scopes: vec!["profile".to_owned()],
        })
        .map_err(|e| e.to_string())?;
        Ok(Self { client, local_admin: cfg.local_admin.clone() })
    }
}

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new().route("/auth/start", get(start)).route("/auth/callback", get(callback))
}

/// The highest Halite Deploy role among Halite ID's roles for this app.
#[must_use]
pub fn best_role(roles: &[String]) -> Option<Role> {
    let has = |r: &str| roles.iter().any(|x| x == r);
    if has("admin") {
        Some(Role::Admin)
    } else if has("deployer") {
        Some(Role::Deployer)
    } else if has("viewer") {
        Some(Role::Viewer)
    } else {
        None
    }
}

/// A local path to return to: starts with one `/`, nothing that could leave the site.
/// Control characters are refused too: browsers drop tabs and newlines from URLs, so
/// `/\t/evil.example` would become `//evil.example`.
fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && !n.contains('\\')
                && !n.chars().any(char::is_control)
                && n.len() <= 512 =>
        {
            n.to_owned()
        }
        _ => "/".to_owned(),
    }
}

fn page(status: StatusCode, title: &str, body: &Markup) -> Response {
    let content = html! {
        div.signin {
            h1 { (title) }
            (body)
            p { a href="/login" { "Back to sign-in" } }
        }
    };
    html_response(status, crate::web::page(title, &content))
}

fn state_cookie(state: &AppState, value: &str, max_age: u32) -> String {
    let secure = if state.https { "; Secure" } else { "" };
    format!("{STATE_COOKIE}={value}; Path=/auth; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(name)?.strip_prefix('='))
}

async fn record(state: &AppState, actor: &str, outcome: Outcome, origin: &Origin, detail: Option<&str>) {
    let e = Event {
        actor,
        action: "signin.halite-id",
        target: None,
        outcome,
        address: origin.address.as_deref(),
        detail,
    };
    audit::record(&state.db, e).await;
}

fn now() -> i64 {
    i64::try_from(crate::ca::unix_now()).unwrap_or(i64::MAX)
}

#[derive(Deserialize)]
struct StartQuery {
    next: Option<String>,
}

async fn start(State(state): State<AppState>, Query(q): Query<StartQuery>) -> Response {
    let Some(sso) = state.sso.clone() else {
        return page(
            StatusCode::NOT_FOUND,
            "Not available",
            &html! { p { "Signing in through Halite ID isn't set up here." } },
        );
    };
    let (url, pending) = match sso.client.begin().await {
        Ok(ok) => ok,
        Err(e) => {
            tracing::warn!("Halite ID sign-in can't start: {e}");
            return page(
                StatusCode::BAD_GATEWAY,
                "Halite ID can't be reached",
                &html! { p { "Halite ID didn't answer, so you can't sign in through it right now. Try again in a moment." } p.muted { "The local admin account can still sign in with its password." } },
            );
        }
    };
    let next = safe_next(q.next.as_deref());
    let _ = sqlx::query("DELETE FROM oidc_pending WHERE started_at < $1")
        .bind(now() - 600)
        .execute(&state.db)
        .await;
    let stored = sqlx::query(
        "INSERT INTO oidc_pending (state, nonce, verifier, next, started_at) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&pending.state)
    .bind(&pending.nonce)
    .bind(&pending.verifier)
    .bind(&next)
    .bind(i64::try_from(pending.started_at).unwrap_or(i64::MAX))
    .execute(&state.db)
    .await;
    if let Err(e) = stored {
        tracing::error!("cannot store a Halite ID sign-in: {e}");
        return page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong",
            &html! { p { "Try again." } },
        );
    }
    (
        StatusCode::SEE_OTHER,
        [(header::SET_COOKIE, state_cookie(&state, &pending.state, 600)), (header::LOCATION, url)],
    )
        .into_response()
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Client(origin): Client,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let Some(sso) = state.sso.clone() else {
        return page(
            StatusCode::NOT_FOUND,
            "Not available",
            &html! { p { "Signing in through Halite ID isn't set up here." } },
        );
    };
    let start_again = |why: &str| {
        page(StatusCode::BAD_REQUEST, "Start again", &html! { p { (why) " Start signing in again." } })
    };
    let Some(returned) = q.state.as_deref() else { return start_again("Halite ID's answer is incomplete.") };
    // The answer must come back to the browser that started this sign-in.
    if cookie_value(&headers, STATE_COOKIE) != Some(returned) {
        record(&state, "unknown", Outcome::Denied, &origin, Some("state cookie missing or different")).await;
        return start_again("This answer doesn't belong to a sign-in started in this browser.");
    }
    let row: Option<(String, String, String, i64)> = sqlx::query_as(
        "DELETE FROM oidc_pending WHERE state = $1 RETURNING nonce, verifier, next, started_at",
    )
    .bind(returned)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some((nonce, verifier, next, started_at)) = row else {
        return start_again("This sign-in was already used or took too long.");
    };
    if let Some(error) = &q.error {
        let detail = format!(
            "{error}{}",
            q.error_description.as_deref().map_or_else(String::new, |d| format!(": {d}"))
        );
        record(&state, "unknown", Outcome::Denied, &origin, Some(&detail)).await;
        return page(
            StatusCode::FORBIDDEN,
            "Not signed in",
            &html! { p { "Halite ID didn't sign you in (" (detail) ")." } },
        );
    }
    let Some(code) = q.code.as_deref() else { return start_again("Halite ID's answer is incomplete.") };
    let pending = Pending {
        state: returned.to_owned(),
        nonce,
        verifier,
        started_at: u64::try_from(started_at).unwrap_or(0),
    };
    let who = match sso.client.finish(&pending, returned, code).await {
        Ok(who) => who,
        Err(e) => {
            tracing::warn!("Halite ID sign-in failed: {e}");
            record(&state, "unknown", Outcome::Denied, &origin, Some(&e.to_string())).await;
            return page(StatusCode::BAD_GATEWAY, "Not signed in", &html! { p { (e.to_string()) } });
        }
    };
    let actor = who.login.clone().unwrap_or_else(|| format!("halite-id:{}", who.subject));
    if !who.used_second_factor() {
        record(&state, &actor, Outcome::Denied, &origin, Some("no second factor in amr")).await;
        return page(
            StatusCode::FORBIDDEN,
            "Not signed in",
            &html! { p { "Halite Deploy needs a sign-in with a second factor (an authenticator code or a passkey). Sign in to Halite ID again with one." } },
        );
    }
    let Some(role) = best_role(&who.roles) else {
        record(&state, &actor, Outcome::Denied, &origin, Some("no role in Halite Deploy")).await;
        return page(
            StatusCode::FORBIDDEN,
            "No access",
            &html! { p { "Your Halite ID account has no role in Halite Deploy. Ask an admin to add you to one of its groups in Halite ID." } },
        );
    };
    match accounts::sign_in_sso(
        &state.db,
        &who.subject,
        who.login.as_deref(),
        role,
        &sso.local_admin,
        &origin,
    )
    .await
    {
        Ok((token, login, how)) => {
            let detail = match how {
                SsoAccount::Known => format!("role {}", role.as_str()),
                SsoAccount::Linked => format!("linked to the existing account; role {}", role.as_str()),
                SsoAccount::Created => format!("account created; role {}", role.as_str()),
            };
            record(&state, &login, Outcome::Ok, &origin, Some(&detail)).await;
            signed_in(&state, &token, &next)
        }
        Err(e) => {
            if matches!(e, SsoRefusal::Db(_)) {
                tracing::error!("Halite ID sign-in: {e}");
            } else {
                record(&state, &actor, Outcome::Denied, &origin, Some(&e.to_string())).await;
            }
            page(StatusCode::FORBIDDEN, "Not signed in", &html! { p { (e.to_string()) "." } })
        }
    }
}

/// The answer after a successful sign-in: the session cookie, and a page that moves on by
/// itself. The session cookie is SameSite=Strict, and a redirect straight from Halite
/// ID's navigation wouldn't send it on the next request.
fn signed_in(state: &AppState, token: &str, next: &str) -> Response {
    let body = html! {
        (maud::DOCTYPE)
        html lang="en" {
            head { meta charset="utf-8"; meta http-equiv="refresh" content=(format!("0;url={next}")); title { "Signed in" } }
            body { p { "Signed in. " a href=(next) { "Continue" } } }
        }
    };
    let mut resp = html_response(StatusCode::OK, body);
    let h = resp.headers_mut();
    h.append(header::SET_COOKIE, crate::signin::set_cookie(state, token).parse().expect("cookie header"));
    h.append(header::SET_COOKIE, state_cookie(state, "", 0).parse().expect("cookie header"));
    resp
}

/// Builds the Halite ID sign-in from the configuration, if there is one.
///
/// # Errors
/// What's wrong with it.
pub fn configured(cfg: Option<&HaliteIdConfig>, public_url: &str) -> Result<Option<Arc<Sso>>, String> {
    cfg.map(|c| Sso::from_config(c, public_url).map(Arc::new)).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_map_to_the_highest_and_next_stays_local() {
        let r = |v: &[&str]| best_role(&v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(r(&["viewer", "admin"]), Some(Role::Admin));
        assert_eq!(r(&["deployer"]), Some(Role::Deployer));
        assert_eq!(r(&["user", "owner"]), None, "unknown roles give no access");
        assert_eq!(safe_next(Some("/projects/vclubroom")), "/projects/vclubroom");
        for bad in [
            "//evil.example",
            "https://evil.example",
            "/\\evil",
            "x",
            "/\t/evil.example",
            "/\n/evil.example",
            "/\u{7f}x",
        ] {
            assert_eq!(safe_next(Some(bad)), "/", "{bad}");
        }
    }
}
