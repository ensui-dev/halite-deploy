//! Account pages (password, authenticator, sessions) and user management.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use halite_auth::totp;
use halite_core::About;
use halite_deploy::accounts::{self, Origin, Role};
use halite_deploy::ca::Ca;
use halite_deploy::hub::{Hub, HubTiming};
use halite_deploy::web::Enrolment;
use halite_deploy::{AppState, db, router};
use http_body_util::BodyExt;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8080";

#[allow(dead_code)] // the shared fixture also carries the hub and CA fingerprint
struct Site {
    app: axum::Router,
    pool: sqlx::PgPool,
    hub: Arc<Hub>,
    ca_fingerprint: String,
    _dir: tempfile::TempDir,
}

async fn site() -> Site {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let pool = db::open(&data, &halite_db::testing::database_url().await).await.unwrap();
    let ca = Arc::new(Ca::load_or_create(&data, "halite.test").unwrap());
    let ca_fingerprint = ca.fingerprint.clone();
    let hub = Hub::new(pool.clone(), ca, HubTiming::default());
    let state = AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), ORIGIN, None)
        .with_hub(hub.clone())
        .with_enrolment(Enrolment {
            address: "halite.test:7443".into(),
            ca_fingerprint: ca_fingerprint.clone(),
        });
    Site { app: router(state), pool, hub, ca_fingerprint, _dir: dir }
}

async fn get(site: &Site, cookie: &str, uri: &str) -> (StatusCode, String) {
    let resp = site
        .app
        .clone()
        .oneshot(Request::get(uri).header(header::COOKIE, cookie).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    (status, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
}

async fn post(site: &Site, cookie: &str, uri: &str, form: &str) -> (StatusCode, String) {
    let req = Request::post(uri)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.to_owned()))
        .unwrap();
    let resp = site.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
}

/// Signs `login` in again (another session); returns its cookie.
async fn second_session(site: &Site, login: &str, secret: &str, step: u64) -> String {
    allow_reuse(site, login).await;
    let phone = Origin { address: Some("198.51.100.20".into()), user_agent: Some("Phone".into()) };
    let pending = accounts::sign_in_password(&site.pool, login, PASS.into(), &phone).await.unwrap();
    let full = accounts::sign_in_code(&site.pool, &pending, &code(secret, step), &phone).await.unwrap();
    format!("halite={full}")
}

const PASS: &str = "a long enough passphrase";

fn code(secret: &str, step: u64) -> String {
    format!("{:06}", totp::code_at(&totp::base32_decode(secret).unwrap(), step))
}

/// Lets the next code pass even if its step was used (replay protection is covered by
/// the sign-in tests; these tests need more codes than the ±1 step window gives).
async fn allow_reuse(site: &Site, login: &str) {
    sqlx::query("UPDATE users SET totp_last_step = NULL WHERE login = $1")
        .bind(login)
        .execute(&site.pool)
        .await
        .unwrap();
}

fn step_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP
}

/// Like `user`, but returns the TOTP secret too.
async fn user_with_secret(site: &Site, login: &str, role: Role) -> (String, String, String) {
    let link = accounts::add(&site.pool, login, role).await.unwrap();
    let secret = totp::base32_encode(&totp::new_secret());
    let base = step_now();
    accounts::complete_setup(&site.pool, &link, PASS.into(), &secret, &code(&secret, base)).await.unwrap();
    allow_reuse(site, login).await;
    let pending =
        accounts::sign_in_password(&site.pool, login, PASS.into(), &Origin::default()).await.unwrap();
    let full =
        accounts::sign_in_code(&site.pool, &pending, &code(&secret, base), &Origin::default()).await.unwrap();
    let csrf = accounts::session(&site.pool, &full).await.unwrap().unwrap().csrf;
    (format!("halite={full}"), csrf, secret)
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() { char::from(b).to_string() } else { format!("%{b:02X}") })
        .collect()
}

#[tokio::test]
async fn changing_the_password_needs_the_current_one_and_a_code_and_signs_out_elsewhere() {
    let s = site().await;
    let (cookie, csrf, secret) = user_with_secret(&s, "mario-f", Role::Viewer).await;
    let other = second_session(&s, "mario-f", &secret, step_now()).await;
    let (_, page) = get(&s, &cookie, "/account").await;
    assert!(
        page.contains("re signed in")
            && page.contains("this one")
            && page.contains("198.51.100.20")
            && page.contains("Sign out everywhere else")
    );
    assert!(
        page.contains(r#"href="/account" preload aria-current="page""#)
            && page.contains(r#"<span class="login">mario-f</span>"#)
    );

    let form = |current: &str, new: &str, confirm: &str, c: &str| {
        format!(
            "_csrf={csrf}&current={}&password={}&confirm={}&code={c}",
            enc(current),
            enc(new),
            enc(confirm)
        )
    };
    let (status, body) = post(
        &s,
        &cookie,
        "/account/password",
        &form(
            "wrong password!",
            "another long passphrase",
            "another long passphrase",
            &code(&secret, step_now()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Wrong current password or code."));
    allow_reuse(&s, "mario-f").await;
    let (status, body) =
        post(&s, &cookie, "/account/password", &form(PASS, "another long passphrase", "different", "000000"))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("don&#39;t match") || body.contains("don't match"));
    allow_reuse(&s, "mario-f").await;
    let (status, body) =
        post(&s, &cookie, "/account/password", &form(PASS, "short", "short", &code(&secret, step_now())))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("12"), "password rule shown: {body}");
    let (status, body) = post(
        &s,
        &cookie,
        "/account/password",
        &form(PASS, "another long passphrase", "another long passphrase", &code(&secret, step_now())),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Password changed"));
    assert!(
        accounts::session(&s.pool, other.trim_start_matches("halite=")).await.unwrap().is_none(),
        "the other session ended"
    );
    assert!(
        accounts::session(&s.pool, cookie.trim_start_matches("halite=")).await.unwrap().is_some(),
        "this one stays"
    );
    assert!(
        accounts::sign_in_password(&s.pool, "mario-f", "another long passphrase".into(), &Origin::default())
            .await
            .is_ok()
    );
    let audited = halite_deploy::audit::recent(&s.pool, 10).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "account.password" && e.outcome == "denied"));
    assert!(audited.iter().any(|e| e.action == "account.password" && e.outcome == "ok"));
}

#[tokio::test]
async fn pairing_a_new_authenticator_replaces_the_old_one() {
    let s = site().await;
    let (cookie, csrf, old) = user_with_secret(&s, "mario-f", Role::Viewer).await;
    let (status, page) = get(&s, &cookie, "/account/totp").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("<svg") && page.contains("otpauth://totp/"), "QR code and link shown");
    let new = page.split(r#"name="secret" value=""#).nth(1).unwrap().split('"').next().unwrap().to_owned();
    let form =
        |c: &str, nc: &str| format!("_csrf={csrf}&current={}&code={c}&secret={new}&new_code={nc}", enc(PASS));
    allow_reuse(&s, "mario-f").await;
    let (status, body) = post(&s, &cookie, "/account/totp", &form(&code(&old, step_now()), "000000")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("doesn&#39;t match") || body.contains("doesn't match"));
    assert!(body.contains(&new), "the same new key is kept for another try");
    allow_reuse(&s, "mario-f").await;
    let (status, _) =
        post(&s, &cookie, "/account/totp", &form(&code(&old, step_now()), &code(&new, step_now()))).await;
    assert_eq!(status, StatusCode::OK);
    // The old authenticator no longer signs in; the new one does.
    let pending =
        accounts::sign_in_password(&s.pool, "mario-f", PASS.into(), &Origin::default()).await.unwrap();
    allow_reuse(&s, "mario-f").await;
    assert!(
        accounts::sign_in_code(&s.pool, &pending, &code(&old, step_now()), &Origin::default()).await.is_err()
    );
    allow_reuse(&s, "mario-f").await;
    assert!(
        accounts::sign_in_code(&s.pool, &pending, &code(&new, step_now()), &Origin::default()).await.is_ok()
    );
}

#[tokio::test]
async fn sessions_can_be_signed_out_one_by_one_or_all_others() {
    let s = site().await;
    let (cookie, csrf, secret) = user_with_secret(&s, "mario-f", Role::Viewer).await;
    let a = second_session(&s, "mario-f", &secret, step_now()).await;
    let b = second_session(&s, "mario-f", &secret, step_now()).await;
    let (_, page) = get(&s, &cookie, "/account").await;
    let id = page.split("/account/sessions/").nth(1).unwrap().split('/').next().unwrap().to_owned();
    let (status, _) =
        post(&s, &cookie, &format!("/account/sessions/{id}/end"), &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let alive = |c: &str| {
        let c = c.trim_start_matches("halite=").to_owned();
        let pool = s.pool.clone();
        async move { accounts::session(&pool, &c).await.unwrap().is_some() }
    };
    assert_eq!(
        [alive(&a).await, alive(&b).await].iter().filter(|x| **x).count(),
        1,
        "one other session ended"
    );
    let (status, _) = post(&s, &cookie, "/account/sessions/end-others", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(!alive(&a).await && !alive(&b).await && alive(&cookie).await);
    // Another user's session can't be ended by ID.
    let (other_cookie, other_csrf, _) = user_with_secret(&s, "someone", Role::Viewer).await;
    let (_, mine) = get(&s, &cookie, "/account").await;
    assert!(!mine.contains("/account/sessions/"), "only the current session is left");
    let (_, theirs) = get(&s, &other_cookie, "/account").await;
    assert!(!theirs.contains("/account/sessions/"));
    let (status, _) =
        post(&s, &other_cookie, "/account/sessions/1/end", &format!("_csrf={other_csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(alive(&cookie).await);
}

#[tokio::test]
async fn admins_manage_users_but_never_lock_everyone_out() {
    let s = site().await;
    let (admin, csrf, _) = user_with_secret(&s, "admin-one", Role::Admin).await;
    let (viewer, vcsrf, _) = user_with_secret(&s, "viewer-one", Role::Viewer).await;
    let (status, page) = get(&s, &viewer, "/users").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!page.contains(r#"href="/users""#));
    let (status, _) = post(&s, &viewer, "/users", &format!("_csrf={vcsrf}&login=x&role=admin")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, page) =
        post(&s, &admin, "/users", &format!("_csrf={csrf}&login=new-person&role=deployer")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("http://localhost:8080/setup/hs1_") && page.contains("setup pending"), "{page}");
    let (status, _) = post(&s, &admin, "/users", &format!("_csrf={csrf}&login=Bad&role=viewer")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) =
        post(&s, &admin, "/users/viewer-one/role", &format!("_csrf={csrf}&role=deployer")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(accounts::find(&s.pool, "viewer-one").await.unwrap().role(), Role::Deployer);

    for uri in ["/users/admin-one/role", "/users/admin-one/disable", "/users/admin-one/reset"] {
        let (status, body) = post(&s, &admin, uri, &format!("_csrf={csrf}&role=viewer")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}");
        assert!(body.contains("Your account"), "{uri}");
    }
    let audited = halite_deploy::audit::recent(&s.pool, 30).await.unwrap();
    for action in ["user.add", "user.role"] {
        assert!(audited.iter().any(|e| e.action == action), "{action} audited");
    }
}

#[tokio::test]
async fn the_last_admin_cannot_be_removed_by_another_path() {
    let s = site().await;
    let (admin, csrf, _) = user_with_secret(&s, "admin-one", Role::Admin).await;
    accounts::add(&s.pool, "admin-two", Role::Admin).await.unwrap();
    accounts::disable(&s.pool, "admin-two").await.unwrap();
    // admin-two is disabled: admin-one is the only enabled admin; nobody else can act on
    // it, and admin-one can't act on itself.
    let (status, _) = post(&s, &admin, "/users/admin-one/disable", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(accounts::active_admins(&s.pool).await.unwrap(), 1);
}

#[tokio::test]
async fn only_the_owner_manages_admins_and_can_hand_over() {
    let s = site().await;
    let (admin, csrf, _) = user_with_secret(&s, "admin-one", Role::Admin).await;
    let (viewer, _, _) = user_with_secret(&s, "viewer-one", Role::Viewer).await;
    accounts::set_role(&s.pool, "viewer-one", Role::Admin).await.unwrap();
    accounts::add(&s.pool, "new-person", Role::Deployer).await.unwrap();
    // admin-one, the first admin, is the owner. Another admin manages the others only.
    assert!(accounts::find(&s.pool, "admin-one").await.unwrap().owner);
    let (admin2, csrf2, _) = user_with_secret(&s, "admin-two", Role::Admin).await;
    assert!(!accounts::find(&s.pool, "admin-two").await.unwrap().owner, "only one owner");
    for (uri, form) in [
        ("/users/admin-one/disable", String::new()),
        ("/users/admin-one/reset", String::new()),
        ("/users/viewer-one/role", "&role=viewer".to_owned()),
        ("/users/viewer-one/reset", String::new()),
        ("/users/viewer-one/disable", String::new()),
        ("/users/new-person/role", "&role=admin".to_owned()),
    ] {
        let (status, body) = post(&s, &admin2, uri, &format!("_csrf={csrf2}{form}")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}: {body}");
        assert!(body.contains("Only the owner"), "{uri}");
    }
    let (status, _) = post(&s, &admin2, "/users", &format!("_csrf={csrf2}&login=another&role=admin")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only the owner adds admins");
    let (status, page) = get(&s, &admin2, "/users").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Only the owner changes admins") && page.contains("admin · owner"), "{page}");
    let (status, _) =
        post(&s, &admin2, "/users/new-person/role", &format!("_csrf={csrf2}&role=viewer")).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "admins still manage deployers and viewers");

    // The owner changes admins and can hand ownership over.
    let (status, _) = post(&s, &admin, "/users/viewer-one/role", &format!("_csrf={csrf}&role=viewer")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (status, _) = post(&s, &admin2, "/users/admin-two/owner", &format!("_csrf={csrf2}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only the owner hands ownership over");
    let (status, _) = post(&s, &admin, "/users/admin-two/owner", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (one, two) = (
        accounts::find(&s.pool, "admin-one").await.unwrap(),
        accounts::find(&s.pool, "admin-two").await.unwrap(),
    );
    assert_eq!(
        (one.owner, two.owner, one.role()),
        (false, true, Role::Admin),
        "the old owner stays an admin"
    );
    let (status, _) = post(&s, &admin2, "/users/admin-one/disable", &format!("_csrf={csrf2}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "the new owner may disable another admin");
    let (status, body) = post(&s, &admin2, "/users/admin-one/reset", &format!("_csrf={csrf2}")).await;
    assert_eq!(status, StatusCode::OK, "reset re-enables with a setup link");
    assert!(body.contains("/setup/hs1_"));
    let (status, _) = post(&s, &admin2, "/users/viewer-one/disable", &format!("_csrf={csrf2}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        accounts::session(&s.pool, viewer.trim_start_matches("halite=")).await.unwrap().is_none(),
        "disabled users are signed out"
    );
    let audited = halite_deploy::audit::recent(&s.pool, 30).await.unwrap();
    for action in ["user.disable", "user.reset", "user.owner", "user.role"] {
        assert!(audited.iter().any(|e| e.action == action), "{action} audited");
    }
}
