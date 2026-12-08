//! The API called by the web frontend (D57): the frontend secret plus the person's session
//! cookie, never the cookie alone; signed actions refused that way.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use halite_auth::totp;
use halite_core::About;
use halite_deploy::accounts::{self, Origin, Role};
use halite_deploy::{AppState, db, router};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8080";
const SECRET: &str = "a-frontend-secret-of-at-least-32-characters";

struct Site {
    app: axum::Router,
    pool: sqlx::PgPool,
    _dir: tempfile::TempDir,
}

async fn site(secret: Option<&str>) -> Site {
    let dir = tempfile::tempdir().unwrap();
    let pool = db::open(&dir.path().join("data"), &halite_db::testing::database_url().await).await.unwrap();
    let mut state = AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), ORIGIN, None);
    if let Some(s) = secret {
        state = state.with_frontend_secret(s);
    }
    Site { app: router(state), pool, _dir: dir }
}

/// A user with this role and an authenticator; returns (half-signed-in cookie, signed-in
/// cookie, authenticator secret).
async fn user(site: &Site, login: &str, role: Role) -> (String, String, String) {
    let link = accounts::add(&site.pool, login, role).await.unwrap();
    let secret = totp::base32_encode(&totp::new_secret());
    let base =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = |s: u64| format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), s));
    accounts::complete_setup(&site.pool, &link, "a long enough passphrase".into(), &secret, &code(base - 1))
        .await
        .unwrap();
    let origin = Origin::default();
    let pass = || accounts::sign_in_password(&site.pool, login, "a long enough passphrase".into(), &origin);
    let half = pass().await.unwrap();
    let pending = pass().await.unwrap();
    let full = accounts::sign_in_code(&site.pool, &pending, &code(base), &Origin::default()).await.unwrap();
    (format!("halite={half}"), format!("halite={full}"), secret)
}

async fn call(
    site: &Site,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    secret: Option<&str>,
) -> (StatusCode, Value) {
    call_with(site, method, uri, cookie, secret, &[], if method == "POST" { "{}" } else { "" }).await
}

/// As `call`, with more headers and a body.
async fn call_with(
    site: &Site,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    secret: Option<&str>,
    extra: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    if let Some(s) = secret {
        req = req.header("Halite-Frontend-Secret", s);
    }
    for (name, value) in extra {
        req = req.header(*name, *value);
    }
    let body = Body::from(body.to_owned());
    let resp = site
        .app
        .clone()
        .oneshot(req.header(header::CONTENT_TYPE, "application/json").body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) },
    )
}

#[tokio::test]
async fn the_frontend_reads_as_the_signed_in_person() {
    let s = site(Some(SECRET)).await;
    let (_, cookie, _) = user(&s, "dee", Role::Deployer).await;
    let (status, body) = call(&s, "GET", "/api/v1/me", Some(&cookie), Some(SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["login"].as_str(), body["role"].as_str()), (Some("dee"), Some("deployer")));
    let (status, body) = call(&s, "GET", "/api/v1/servers", Some(&cookie), Some(SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_cookie_alone_or_a_wrong_secret_reads_nothing() {
    let s = site(Some(SECRET)).await;
    let (_, cookie, _) = user(&s, "dee", Role::Admin).await;
    // No secret: the cookie is ignored, and without Halite ID there's no token path either.
    let (status, body) = call(&s, "GET", "/api/v1/me", Some(&cookie), None).await;
    assert_ne!(status, StatusCode::OK, "{body}");
    let wrong = "b".repeat(SECRET.len());
    let (status, body) = call(&s, "GET", "/api/v1/me", Some(&cookie), Some(&wrong)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_frontend")));
    let (status, body) =
        call(&s, "GET", "/api/v1/me", Some(&cookie), Some(&SECRET[..SECRET.len() - 1])).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_frontend")));
}

#[tokio::test]
async fn without_a_configured_secret_the_frontend_path_is_closed() {
    let s = site(None).await;
    let (_, cookie, _) = user(&s, "dee", Role::Admin).await;
    let (status, body) = call(&s, "GET", "/api/v1/me", Some(&cookie), Some(SECRET)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_frontend")));
}

#[tokio::test]
async fn a_missing_or_half_finished_sign_in_is_signed_out() {
    let s = site(Some(SECRET)).await;
    let (half, _, _) = user(&s, "dee", Role::Admin).await;
    for cookie in [None, Some(half.as_str()), Some("halite=not-a-session")] {
        let (status, body) = call(&s, "GET", "/api/v1/me", cookie, Some(SECRET)).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::UNAUTHORIZED, Some("invalid_token")),
            "{cookie:?}"
        );
    }
}

#[tokio::test]
async fn adding_a_phone_is_refused_on_the_web() {
    let s = site(Some(SECRET)).await;
    let (_, cookie, _) = user(&s, "dee", Role::Admin).await;
    let (status, body) = call(&s, "POST", "/api/v1/device-keys", Some(&cookie), Some(SECRET)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("not_available_on_web")));
}

/// Signed actions from the web need a second factor from the last few minutes instead of a
/// phone's signature (the owner, 2026-12-07), and still an idempotency key.
#[tokio::test]
async fn signed_actions_on_the_web_need_a_recent_second_factor() {
    let s = site(Some(SECRET)).await;
    let (_, cookie, secret) = user(&s, "dee", Role::Admin).await;
    let revoke = |key: Option<&'static str>| {
        let extra: Vec<(&str, &str)> = key.map_or_else(Vec::new, |k| vec![("Idempotency-Key", k)]);
        let (s, cookie) = (&s, cookie.clone());
        async move {
            call_with(s, "POST", "/api/v1/servers/prod/revoke", Some(&cookie), Some(SECRET), &extra, "{}")
                .await
        }
    };
    // Signing in counts as a confirmation; let it age.
    sqlx::query("UPDATE sessions SET confirmed_at = 0").execute(&s.pool).await.unwrap();
    let (status, body) = revoke(Some("k1")).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("reauthentication_required"))
    );

    let confirm = |code: String| {
        let (s, cookie) = (&s, cookie.clone());
        async move {
            call_with(
                s,
                "POST",
                "/api/v1/session/confirm",
                Some(&cookie),
                Some(SECRET),
                &[],
                &format!("{{\"code\":\"{code}\"}}"),
            )
            .await
        }
    };
    let (status, body) = confirm("abcdef".into()).await;
    assert_eq!((status, body["errors"][0]["field"].as_str()), (StatusCode::BAD_REQUEST, Some("code")));
    // The sign-in used this step's code; a code can't be used twice, so start over.
    sqlx::query("UPDATE users SET totp_last_step = NULL").execute(&s.pool).await.unwrap();
    let step =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), step));
    let (status, body) = confirm(code.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, _) = confirm(code).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a code counts once");

    let (status, body) = revoke(None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("idempotency_key_required")));
    let (status, body) = revoke(Some("k2")).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found")),
        "past the confirmation, on to the action: there's no server prod"
    );
    let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM audit_log WHERE action = 'session.confirm'")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    // The refused codes fold into one entry within a minute (halite-audit).
    assert_eq!(n, 2, "the confirmation and the refused codes are audited");
    let (detail,): (String,) =
        sqlx::query_as("SELECT detail FROM audit_log WHERE action = 'session.confirm' AND outcome = 'ok'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(detail, "from the web: a fresh code");

    // Without the frontend's secret the endpoint doesn't take the cookie at all.
    let (status, _) = call(&s, "POST", "/api/v1/session/confirm", Some(&cookie), None).await;
    assert_ne!(status, StatusCode::NO_CONTENT);
}

/// The web's Sign out ends the forwarded session only, and is audited like the dashboard's own.
#[tokio::test]
async fn the_web_signs_its_session_out() {
    let s = site(Some(SECRET)).await;
    let (half, cookie, _) = user(&s, "dee", Role::Viewer).await;
    let sessions = || async {
        let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM sessions").fetch_one(&s.pool).await.unwrap();
        n
    };
    assert_eq!(sessions().await, 2, "the half-finished sign-in and the full one");

    // The cookie alone (a cross-site request can't know the secret) doesn't sign anyone out.
    let (status, _) = call(&s, "POST", "/api/v1/session/end", Some(&cookie), None).await;
    assert_ne!(status, StatusCode::NO_CONTENT);
    let wrong = "b".repeat(SECRET.len());
    let (status, body) = call(&s, "POST", "/api/v1/session/end", Some(&cookie), Some(&wrong)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_frontend")));
    assert_eq!(sessions().await, 2);

    let (status, body) = call(&s, "POST", "/api/v1/session/end", Some(&cookie), Some(SECRET)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(sessions().await, 1, "only the caller's session ends");
    let (status, body) = call(&s, "GET", "/api/v1/me", Some(&cookie), Some(SECRET)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_token")));

    // Again, or with a half-finished sign-in: there's no session to end.
    for c in [cookie.as_str(), half.as_str()] {
        let (status, body) = call(&s, "POST", "/api/v1/session/end", Some(c), Some(SECRET)).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_token")), "{c}");
    }

    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT actor, outcome, detail FROM audit_log WHERE action = 'signout'")
            .fetch_all(&s.pool)
            .await
            .unwrap();
    assert_eq!(rows, vec![("dee".to_owned(), "ok".to_owned(), Some("from the web".to_owned()))]);
}
