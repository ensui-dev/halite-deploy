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

/// A user with this role and an authenticator; returns (half-signed-in cookie, signed-in cookie).
async fn user(site: &Site, login: &str, role: Role) -> (String, String) {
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
    (format!("halite={half}"), format!("halite={full}"))
}

async fn call(
    site: &Site,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    secret: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    if let Some(s) = secret {
        req = req.header("Halite-Frontend-Secret", s);
    }
    let body = if method == "POST" { Body::from("{}") } else { Body::empty() };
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
    let (_, cookie) = user(&s, "dee", Role::Deployer).await;
    let (status, body) = call(&s, "GET", "/api/v1/me", Some(&cookie), Some(SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["login"].as_str(), body["role"].as_str()), (Some("dee"), Some("deployer")));
    let (status, body) = call(&s, "GET", "/api/v1/servers", Some(&cookie), Some(SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_cookie_alone_or_a_wrong_secret_reads_nothing() {
    let s = site(Some(SECRET)).await;
    let (_, cookie) = user(&s, "dee", Role::Admin).await;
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
    let (_, cookie) = user(&s, "dee", Role::Admin).await;
    let (status, body) = call(&s, "GET", "/api/v1/me", Some(&cookie), Some(SECRET)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_frontend")));
}

#[tokio::test]
async fn a_missing_or_half_finished_sign_in_is_signed_out() {
    let s = site(Some(SECRET)).await;
    let (half, _) = user(&s, "dee", Role::Admin).await;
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
async fn signed_actions_and_adding_a_phone_are_refused_on_the_web() {
    let s = site(Some(SECRET)).await;
    let (_, cookie) = user(&s, "dee", Role::Admin).await;
    for uri in ["/api/v1/device-keys", "/api/v1/servers/prod/revoke"] {
        let (status, body) = call(&s, "POST", uri, Some(&cookie), Some(SECRET)).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::FORBIDDEN, Some("not_available_on_web")),
            "{uri}"
        );
    }
}
