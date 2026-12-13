//! Signing in through Halite ID, end to end, against a fake Halite ID on a local port that
//! serves discovery, keys and a token endpoint answering with ID tokens signed by a test key.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, post};
use halite_core::About;
use halite_deploy::accounts::{self, Role};
use halite_deploy::config::HaliteIdConfig;
use halite_deploy::{AppState, db, router};
use http_body_util::BodyExt;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8080";

fn b64url(bytes: &[u8]) -> String {
    halite_oidc::jose::b64url(bytes)
}

/// The fake provider: the claims its next ID token carries (the test sets the nonce).
struct Provider {
    issuer: String,
    key: EcdsaKeyPair,
    next: Mutex<Value>,
}

impl Provider {
    fn token(&self) -> String {
        let header = json!({ "alg": "ES256", "kid": "k1" });
        let input = format!(
            "{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(self.next.lock().unwrap().to_string().as_bytes())
        );
        let sig = self.key.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
        format!("{input}.{}", b64url(sig.as_ref()))
    }
}

async fn provider() -> Arc<Provider> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let p = Arc::new(Provider { issuer: issuer.clone(), key, next: Mutex::new(json!({})) });
    let point = p.key.public_key().as_ref().to_vec();
    let discovery = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/jwks"),
        "id_token_signing_alg_values_supported": ["ES256"],
    });
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
        "x": b64url(&point[1..33]), "y": b64url(&point[33..]) }] });
    let tp = p.clone();
    let app = axum::Router::new()
        .route("/.well-known/openid-configuration", get(move || async move { axum::Json(discovery) }))
        .route("/jwks", get(move || async move { axum::Json(jwks) }))
        .route(
            "/token",
            post(
                move || async move { axum::Json(json!({ "id_token": tp.token(), "token_type": "Bearer" })) },
            ),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    p
}

struct Site {
    app: axum::Router,
    pool: sqlx::PgPool,
    provider: Arc<Provider>,
    _dir: tempfile::TempDir,
}

async fn site() -> Site {
    let dir = tempfile::tempdir().unwrap();
    let pool = db::open(&dir.path().join("data"), &halite_db::testing::database_url().await).await.unwrap();
    let provider = provider().await;
    let secret_file = dir.path().join("oidc-secret");
    std::fs::write(&secret_file, "hcs_test\n").unwrap();
    let cfg = HaliteIdConfig {
        issuer: provider.issuer.clone(),
        client_id: "halite-deploy".into(),
        client_secret_file: secret_file,
        local_admin: "ensui".into(),
    };
    let sso = halite_deploy::sso::configured(Some(&cfg), ORIGIN).unwrap().unwrap();
    let state = AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), ORIGIN, None).with_sso(sso);
    Site { app: router(state), pool, provider, _dir: dir }
}

struct Answer {
    status: StatusCode,
    location: Option<String>,
    cookies: Vec<String>,
    body: String,
}

async fn send(s: &Site, req: Request<Body>) -> Answer {
    let resp = s.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let location = resp.headers().get(header::LOCATION).map(|v| v.to_str().unwrap().to_owned());
    let cookies =
        resp.headers().get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap().to_owned()).collect();
    let body = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    Answer { status, location, cookies, body }
}

async fn get_page(s: &Site, uri: &str, cookie: Option<&str>) -> Answer {
    let mut req = Request::get(uri);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    send(s, req.body(Body::empty()).unwrap()).await
}

fn query(url: &str, key: &str) -> String {
    url.split_once('?')
        .unwrap()
        .1
        .split('&')
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .unwrap()
        .to_owned()
}

/// Starts a sign-in; returns (state, nonce, the state cookie).
async fn start(s: &Site) -> (String, String, String) {
    let a = get_page(s, "/auth/start?next=/projects", None).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER, "{}", a.body);
    let to = a.location.unwrap();
    assert!(to.starts_with(&format!("{}/authorize?", s.provider.issuer)), "{to}");
    assert_eq!(query(&to, "redirect_uri"), "http%3A%2F%2Flocalhost%3A8080%2Fauth%2Fcallback");
    let cookie = a.cookies.iter().find(|c| c.starts_with("halite_sso=")).unwrap();
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax") && cookie.contains("Path=/auth"),
        "{cookie}"
    );
    let state = query(&to, "state");
    (state.clone(), query(&to, "nonce"), format!("halite_sso={state}"))
}

fn claims(issuer: &str, nonce: &str, login: &str, roles: &[&str], amr: &[&str]) -> Value {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    json!({ "iss": issuer, "aud": "halite-deploy", "sub": format!("sub-{login}"), "iat": now, "exp": now + 600,
        "nonce": nonce, "preferred_username": login, "roles": roles, "amr": amr })
}

/// A whole sign-in for `login` with these roles and methods; returns the callback's answer.
async fn sign_in(s: &Site, login: &str, roles: &[&str], amr: &[&str]) -> Answer {
    let (state, nonce, cookie) = start(s).await;
    *s.provider.next.lock().unwrap() = claims(&s.provider.issuer, &nonce, login, roles, amr);
    get_page(s, &format!("/auth/callback?code=hco_x&state={state}"), Some(&cookie)).await
}

const MFA: &[&str] = &["pwd", "otp", "mfa"];

#[tokio::test]
async fn people_sign_in_through_halite_id_with_its_roles() {
    let s = site().await;
    let a = sign_in(&s, "lee-m", &["deployer"], MFA).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    assert!(a.body.contains(r#"content="0;url=/projects""#), "moves on to the page asked for: {}", a.body);
    let session = a.cookies.iter().find(|c| c.starts_with("halite=")).expect("a session cookie");
    assert!(
        a.cookies.iter().any(|c| c.starts_with("halite_sso=;") && c.contains("Max-Age=0")),
        "the state cookie is cleared"
    );
    let token = session.split(';').next().unwrap().trim_start_matches("halite=");
    let s1 = accounts::session(&s.pool, token).await.unwrap().unwrap();
    assert_eq!(
        (s1.stage.as_str(), s1.user.login.as_str(), s1.user.role.as_str()),
        ("full", "lee-m", "deployer")
    );
    let account = get_page(&s, "/account", Some(&format!("halite={token}"))).await;
    assert!(
        account.body.contains("Signs in with Halite ID") && !account.body.contains("Change your password"),
        "{}",
        account.body
    );
    assert!(account.body.contains(&format!("{}/account", s.provider.issuer)));

    // The role follows Halite ID at each sign-in.
    sign_in(&s, "lee-m", &["viewer", "admin"], MFA).await;
    assert_eq!(accounts::find(&s.pool, "lee-m").await.unwrap().role, "admin");
    let audited = halite_deploy::audit::recent(&s.pool, 10).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "signin.halite-id"
        && e.outcome == "ok"
        && e.detail.as_deref() == Some("account created; role deployer")));
}

#[tokio::test]
async fn sign_ins_without_a_second_factor_or_a_role_are_refused() {
    let s = site().await;
    let a = sign_in(&s, "lee-m", &["deployer"], &["pwd"]).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    assert!(a.body.contains("needs a sign-in with a second factor"), "{}", a.body);
    let a = sign_in(&s, "lee-m", &["user"], MFA).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    assert!(a.body.contains("no role in Halite Deploy"), "{}", a.body);
    assert!(accounts::find(&s.pool, "lee-m").await.is_err(), "no account was created");
}

#[tokio::test]
async fn the_answer_must_come_back_to_the_browser_that_started() {
    let s = site().await;
    let (state, nonce, cookie) = start(&s).await;
    *s.provider.next.lock().unwrap() = claims(&s.provider.issuer, &nonce, "lee-m", &["viewer"], MFA);
    let uri = format!("/auth/callback?code=hco_x&state={state}");
    let a = get_page(&s, &uri, None).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST, "no state cookie");
    let a = get_page(&s, &uri, Some("halite_sso=someone-else")).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST, "another browser's state");
    assert_eq!(get_page(&s, &uri, Some(&cookie)).await.status, StatusCode::OK);
    let again = get_page(&s, &uri, Some(&cookie)).await;
    assert!(
        again.status == StatusCode::BAD_REQUEST && again.body.contains("already used"),
        "single use: {}",
        again.body
    );
    let denied =
        get_page(&s, &format!("/auth/callback?error=access_denied&state={state}"), Some(&cookie)).await;
    assert_eq!(denied.status, StatusCode::BAD_REQUEST, "the state is gone");
}

#[tokio::test]
async fn only_the_local_admin_signs_in_with_a_password() {
    let s = site().await;
    let page = get_page(&s, "/login", None).await;
    assert!(
        page.body.contains("Sign in with Halite ID") && page.body.contains("Local admin sign-in"),
        "{}",
        page.body
    );
    let post = |login: &str| {
        Request::post("/login")
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("login={login}&password=a+long+enough+passphrase")))
            .unwrap()
    };
    accounts::add(&s.pool, "lee-m", Role::Deployer).await.unwrap();
    let a = send(&s, post("lee-m")).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    assert!(a.body.contains("Sign in with Halite ID. Only the local admin"), "{}", a.body);
    // The local admin goes through the usual password check (here: not set up, so refused).
    accounts::add(&s.pool, "ensui", Role::Admin).await.unwrap();
    assert_eq!(send(&s, post("ensui")).await.status, StatusCode::UNAUTHORIZED);

    // And can also sign in through Halite ID: linked by login, role kept.
    let a = sign_in(&s, "ensui", &["viewer"], MFA).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    assert_eq!(accounts::find(&s.pool, "ensui").await.unwrap().role, "admin");
}

fn session_cookie(a: &Answer) -> String {
    a.cookies.iter().find(|c| c.starts_with("halite=")).unwrap().split(';').next().unwrap().to_owned()
}

async fn confirmed_at(s: &Site, login: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT s.confirmed_at FROM sessions s JOIN users u ON u.id = s.user_id WHERE u.login = $1",
    )
    .bind(login)
    .fetch_one(&s.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn people_confirm_it_is_them_again_through_halite_id() {
    let s = site().await;
    let now =
        i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
            .unwrap();
    // Signed in here through an hour-old Halite ID session: not recently confirmed.
    let (state, nonce, cookie) = start(&s).await;
    let mut c = claims(&s.provider.issuer, &nonce, "lee-m", &["admin"], MFA);
    c["auth_time"] = json!(now - 3600);
    *s.provider.next.lock().unwrap() = c;
    let a = get_page(&s, &format!("/auth/callback?code=hco_x&state={state}"), Some(&cookie)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    let session = session_cookie(&a);
    assert_eq!(confirmed_at(&s, "lee-m").await, now - 3600);

    // Confirming again asks Halite ID for a fresh sign-in.
    let again = |s: &Site, session: String| {
        let s = s.app.clone();
        async move {
            let resp = tower::ServiceExt::oneshot(
                s,
                Request::get("/auth/again?next=/projects/app-prod")
                    .header(header::COOKIE, session)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(resp.status(), StatusCode::SEE_OTHER);
            let to = resp.headers()[header::LOCATION].to_str().unwrap().to_owned();
            let sso = resp
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .map(|v| v.to_str().unwrap().to_owned())
                .find(|c| c.starts_with("halite_sso="))
                .unwrap();
            (to, sso.split(';').next().unwrap().to_owned())
        }
    };
    let (to, sso) = again(&s, session.clone()).await;
    assert_eq!((query(&to, "prompt").as_str(), query(&to, "max_age").as_str()), ("login", "0"), "{to}");

    // Someone else signing in at Halite ID doesn't confirm this session.
    let mut c = claims(&s.provider.issuer, &query(&to, "nonce"), "someone-else", &["admin"], MFA);
    c["auth_time"] = json!(now + 1);
    *s.provider.next.lock().unwrap() = c;
    let a =
        get_page(&s, &format!("/auth/callback?code=hco_x&state={}", query(&to, "state")), Some(&sso)).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.body);
    assert_eq!(confirmed_at(&s, "lee-m").await, now - 3600);

    // An old sign-in there (the provider ignored prompt=login) doesn't either.
    let (to, sso) = again(&s, session.clone()).await;
    let mut c = claims(&s.provider.issuer, &query(&to, "nonce"), "lee-m", &["admin"], MFA);
    c["auth_time"] = json!(now - 3600);
    *s.provider.next.lock().unwrap() = c;
    let a =
        get_page(&s, &format!("/auth/callback?code=hco_x&state={}", query(&to, "state")), Some(&sso)).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.body);

    // The same person, just now: confirmed, and back to the page.
    let (to, sso) = again(&s, session).await;
    let mut c = claims(&s.provider.issuer, &query(&to, "nonce"), "lee-m", &["admin"], MFA);
    c["auth_time"] = json!(now + 1);
    *s.provider.next.lock().unwrap() = c;
    let a =
        get_page(&s, &format!("/auth/callback?code=hco_x&state={}", query(&to, "state")), Some(&sso)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    assert!(a.body.contains("url=/projects/app-prod"), "{}", a.body);
    assert_eq!(confirmed_at(&s, "lee-m").await, now + 1);
}

#[tokio::test]
async fn a_boosted_click_on_confirm_loads_the_page_instead_of_starting_in_the_background() {
    // The dashboard boosts its links, so "Confirm it's you with Halite ID" arrives with
    // HX-Request. Its redirect to Halite ID can't be followed in the background: the answer
    // must make htmx load the address as a page, and start nothing yet.
    let s = site().await;
    let pending = |s: &Site| {
        let db = s.pool.clone();
        async move {
            let (n,): (i64,) =
                sqlx::query_as("SELECT count(*) FROM oidc_pending").fetch_one(&db).await.unwrap();
            n
        }
    };
    let before = pending(&s).await;
    for path in ["/auth/again?next=/projects/app-prod", "/auth/start?next=/projects"] {
        let resp = tower::ServiceExt::oneshot(
            s.app.clone(),
            Request::get(path).header("hx-request", "true").body(Body::empty()).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert_eq!(resp.headers()["hx-redirect"], path);
        assert!(resp.headers().get(header::LOCATION).is_none(), "{path}");
        assert!(resp.headers().get(header::SET_COOKIE).is_none(), "{path}");
    }
    assert_eq!(pending(&s).await, before, "a boosted click starts no sign-in");
}
