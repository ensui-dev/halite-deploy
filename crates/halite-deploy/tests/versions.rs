//! Versions from the registry: the fake registry below speaks the OCI distribution API
//! (token challenge, optional Basic credentials, paginated tag lists). Covers the
//! detail page, caching, refresh, registry errors, credentials and the signed webhook.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get as route_get;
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
    keys: Arc<halite_deploy::secrets::Sealer>,
    _dir: tempfile::TempDir,
}

async fn site() -> Site {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let pool = db::open(&data, &halite_db::testing::database_url().await).await.unwrap();
    let ca = Arc::new(Ca::load_or_create(&data, "halite.test").unwrap());
    let ca_fingerprint = ca.fingerprint.clone();
    let keys = Arc::new(halite_deploy::secrets::Sealer::load_or_create(&data).unwrap());
    let hub = Hub::new(pool.clone(), ca, HubTiming::default());
    let state = AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), ORIGIN, None)
        .with_hub(hub.clone())
        .with_keys(keys.clone())
        .with_enrolment(Enrolment {
            address: "halite.test:7443".into(),
            ca_fingerprint: ca_fingerprint.clone(),
        });
    Site { app: router(state), pool, hub, ca_fingerprint, keys, _dir: dir }
}

/// A signed-in user with this role; returns (cookie, csrf).
async fn user(site: &Site, login: &str, role: Role) -> (String, String) {
    let link = accounts::add(&site.pool, login, role).await.unwrap();
    let secret = totp::base32_encode(&totp::new_secret());
    let base =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = |s: u64| format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), s));
    accounts::complete_setup(&site.pool, &link, "a long enough passphrase".into(), &secret, &code(base - 1))
        .await
        .unwrap();
    let pending =
        accounts::sign_in_password(&site.pool, login, "a long enough passphrase".into(), &Origin::default())
            .await
            .unwrap();
    let full = accounts::sign_in_code(&site.pool, &pending, &code(base), &Origin::default()).await.unwrap();
    let csrf = accounts::session(&site.pool, &full).await.unwrap().unwrap().csrf;
    (format!("halite={full}"), csrf)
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

#[derive(Clone)]
struct Fake {
    base: String,
    tag_reads: Arc<AtomicUsize>,
    /// `Some((user, password))`: the token endpoint needs these.
    private: Option<(&'static str, &'static str)>,
}

async fn token(
    State(f): State<Fake>,
    headers: HeaderMap,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    assert_eq!(q.get("service").map(String::as_str), Some("fake"));
    if let Some((u, p)) = f.private {
        let want = format!("Basic {}", b64(&format!("{u}:{p}")));
        if headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(want.as_str()) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    axum::Json(serde_json::json!({ "token": format!("tok-{}", q["scope"]) })).into_response()
}

async fn tags(
    State(f): State<Fake>,
    axum::extract::Path(repo): axum::extract::Path<String>,
    headers: HeaderMap,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let repo = repo.trim_end_matches("/tags/list").to_owned();
    let expected = format!("Bearer tok-repository:{repo}:pull");
    if headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
        let challenge =
            format!(r#"Bearer realm="{}/token",service="fake",scope="repository:{repo}:pull""#, f.base);
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, challenge)]).into_response();
    }
    f.tag_reads.fetch_add(1, Ordering::SeqCst);
    let all: Vec<&str> = match repo.as_str() {
        "team/backend" => vec!["latest", "v1.0.0", "v1.1.0", "v1.2.0", "main-abc"],
        "team/proxy" => vec!["v1.1.0", "v1.2.0"],
        "team/candidates" => vec!["v1.2.0", "v1.3.0-rc.1", "v1.3.0-rc.2", "v1.3.0-rc1"],
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    // Two per page, Link to the next.
    let start = q.get("last").and_then(|l| all.iter().position(|t| t == l)).map_or(0, |i| i + 1);
    let page: Vec<&str> = all.iter().skip(start).take(2).copied().collect();
    let mut resp = axum::Json(serde_json::json!({ "name": repo, "tags": page })).into_response();
    if start + 2 < all.len() {
        let link = format!(r#"</v2/{repo}/tags/list?n=2&last={}>; rel="next""#, page.last().unwrap());
        resp.headers_mut().insert(header::LINK, link.parse().unwrap());
    }
    resp
}

fn b64(s: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in s.as_bytes().chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { char::from(T[((n >> (18 - 6 * i)) & 63) as usize]) } else { '=' });
        }
    }
    out
}

async fn fake_registry(private: Option<(&'static str, &'static str)>) -> Fake {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fake = Fake { base, tag_reads: Arc::new(AtomicUsize::new(0)), private };
    let app = axum::Router::new()
        .route("/token", route_get(token))
        .route("/v2/{*repo}", route_get(tags))
        .with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    fake
}

async fn project(s: &Site, fake: &Fake, images: &[&str]) -> i64 {
    halite_deploy::agents::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let id = halite_deploy::agents::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::agents::connected(&s.pool, id, "203.0.113.5:4000", "0.1.0", &["app".parse().unwrap()])
        .await
        .unwrap();
    let images: Vec<String> = images.iter().map(|i| format!("{}/{i}", fake.base)).collect();
    halite_deploy::projects::add(&s.pool, "app", id, "app", &images).await.unwrap()
}

#[tokio::test]
async fn the_detail_page_lists_releases_every_image_has_and_caches_them() {
    let s = site().await;
    let fake = fake_registry(None).await;
    project(&s, &fake, &["team/backend", "team/proxy"]).await;
    let (cookie, csrf) = user(&s, "deployer-one", Role::Deployer).await;
    let (status, page) = get(&s, &cookie, "/projects/app").await;
    assert_eq!(status, StatusCode::OK);
    let at = |v: &str| page.find(&format!("<code>{v}</code>"));
    assert!(at("v1.2.0").is_some() && at("v1.1.0").is_some(), "{page}");
    assert!(at("v1.2.0") < at("v1.1.0"), "newest first");
    assert!(at("v1.0.0").is_none(), "v1.0.0 is missing from the proxy image");
    assert!(!page.contains("latest") && !page.contains("main-abc"));
    let reads = fake.tag_reads.load(Ordering::SeqCst);
    assert_eq!(reads, 3 + 1, "backend has 3 pages, proxy 1");

    let (_, again) = get(&s, &cookie, "/projects/app").await;
    assert!(again.contains("<code>v1.2.0</code>"));
    assert_eq!(fake.tag_reads.load(Ordering::SeqCst), reads, "served from the cache");
    // A refresh right away is held back by the minimum interval; later it reads again.
    sqlx::query("UPDATE version_cache SET fetched_at = fetched_at - 60").execute(&s.pool).await.unwrap();
    let (status, _) = post(&s, &cookie, "/projects/app/refresh", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(fake.tag_reads.load(Ordering::SeqCst), reads * 2);
    assert!(!page.contains("Registry webhook"), "only admins see the webhook");
}

#[tokio::test]
async fn registry_errors_keep_the_last_good_list_and_viewers_cannot_refresh() {
    let s = site().await;
    let fake = fake_registry(None).await;
    let id = project(&s, &fake, &["team/backend"]).await;
    let (cookie, _) = user(&s, "admin-one", Role::Admin).await;
    let (_, page) = get(&s, &cookie, "/projects/app").await;
    assert!(page.contains("<code>v1.2.0</code>"));
    sqlx::query("UPDATE projects SET images = $1 WHERE id = $2")
        .bind(format!(r#"["{}/team/gone"]"#, fake.base))
        .bind(id)
        .execute(&s.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE version_cache SET fetched_at = 0").execute(&s.pool).await.unwrap();
    let (_, page) = get(&s, &cookie, "/projects/app").await;
    assert!(
        page.contains("Couldn&#39;t read the registry") || page.contains("Couldn't read the registry"),
        "{page}"
    );
    assert!(page.contains("404") && page.contains("<code>v1.2.0</code>"), "error shown, last list kept");
    assert!(
        page.contains("nothing published there yet, or private"),
        "without credentials the hint covers both"
    );

    let (viewer, vcsrf) = user(&s, "viewer-one", Role::Viewer).await;
    let (status, _) = post(&s, &viewer, "/projects/app/refresh", &format!("_csrf={vcsrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn private_registries_use_the_stored_credentials() {
    let s = site().await;
    let fake = fake_registry(Some(("bot", "s3cret"))).await;
    project(&s, &fake, &["team/backend"]).await;
    let (cookie, _) = user(&s, "admin-one", Role::Admin).await;
    let (_, page) = get(&s, &cookie, "/projects/app").await;
    assert!(page.contains("401") && page.contains("credentials"), "{page}");
    let host = fake.base.trim_start_matches("http://");
    halite_deploy::versions::set_credentials(&s.pool, &s.keys, host, "bot", "s3cret").await.unwrap();
    let stored: (Vec<u8>,) =
        sqlx::query_as("SELECT secret FROM registry_credentials").fetch_one(&s.pool).await.unwrap();
    assert!(!stored.0.windows(6).any(|w| w == b"s3cret"), "stored sealed");
    sqlx::query("UPDATE version_cache SET fetched_at = 0").execute(&s.pool).await.unwrap();
    let (_, page) = get(&s, &cookie, "/projects/app").await;
    assert!(page.contains("<code>v1.2.0</code>"), "{page}");
}

#[tokio::test]
async fn signed_webhooks_refresh_the_versions() {
    let s = site().await;
    let fake = fake_registry(None).await;
    project(&s, &fake, &["team/backend"]).await;
    let (cookie, csrf) = user(&s, "admin-one", Role::Admin).await;
    let (_, page) = get(&s, &cookie, "/projects/app").await;
    assert!(page.contains("http://localhost:8080/hooks/registry/app"));
    let (status, shown) = post(&s, &cookie, "/projects/app/webhook", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::OK);
    let secret = shown.split("<code>").nth(1).unwrap().split("</code>").next().unwrap().to_owned();
    assert_eq!(secret.len(), 64);
    let reads = fake.tag_reads.load(Ordering::SeqCst);
    sqlx::query("UPDATE version_cache SET fetched_at = fetched_at - 60").execute(&s.pool).await.unwrap();

    let body = br#"{"action":"published"}"#;
    let hook = |sig: Option<(&'static str, String)>| {
        let mut req = Request::post("/hooks/registry/app").header(header::CONTENT_TYPE, "application/json");
        if let Some((name, value)) = sig {
            req = req.header(name, value);
        }
        req.body(Body::from(&body[..])).unwrap()
    };
    let tag = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes()), body);
    let hex = halite_auth::token::hex(tag.as_ref());
    for bad in [
        None,
        Some(("x-hub-signature-256", "sha256=00".to_owned())),
        Some(("x-forgejo-signature", "ab".repeat(32))),
    ] {
        assert_eq!(s.app.clone().oneshot(hook(bad)).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
    let resp = s.app.clone().oneshot(hook(Some(("x-forgejo-signature", hex.clone())))).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    for _ in 0..50 {
        if fake.tag_reads.load(Ordering::SeqCst) > reads {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(fake.tag_reads.load(Ordering::SeqCst) > reads, "the webhook made it read the registry");
    let github =
        s.app.clone().oneshot(hook(Some(("x-hub-signature-256", format!("sha256={hex}"))))).await.unwrap();
    assert_eq!(github.status(), StatusCode::ACCEPTED);
    let audited = halite_deploy::audit::recent(&s.pool, 20).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "webhook.registry" && e.outcome == "denied"));
    assert!(audited.iter().any(|e| e.action == "project.webhook_secret" && e.actor == "admin-one"));
}

#[tokio::test]
async fn candidate_versions_are_offered_only_to_a_qa_stage_whose_agent_accepts_them() {
    let s = site().await;
    let fake = fake_registry(None).await;
    project(&s, &fake, &["team/candidates"]).await;
    let prod = halite_deploy::agents::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::agents::add(&s.pool, &"qa".parse().unwrap()).await.unwrap();
    let qa = halite_deploy::agents::find(&s.pool, &"qa".parse().unwrap()).await.unwrap().id;
    let app: Vec<halite_deploy_proto::ProjectName> = vec!["app".parse().unwrap()];
    halite_deploy::agents::connected(&s.pool, qa, "203.0.113.6:4000", "0.1.0", &app).await.unwrap();
    let image = vec![format!("{}/team/candidates", fake.base)];
    halite_deploy::projects::add(&s.pool, "app-qa", qa, "app", &image).await.unwrap();
    let (cookie, csrf) = user(&s, "deployer-one", Role::Deployer).await;
    let candidate = "Candidate · <code>v1.3.0-rc.2</code>";

    let (_, page) = get(&s, &cookie, "/projects/app-qa").await;
    assert!(page.contains("<code>v1.2.0</code>") && !page.contains("-rc."), "outside a chain: {page}");

    halite_deploy::chains::add(&s.pool, "app", &["app-qa".into(), "app".into()]).await.unwrap();
    let (_, page) = get(&s, &cookie, "/projects/app-qa").await;
    assert!(!page.contains("-rc."), "the QA agent hasn't declared release_candidates");
    let (status, body) =
        post(&s, &cookie, "/projects/app-qa/deploy", &format!("_csrf={csrf}&version=v1.3.0-rc.2")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Candidate versions deploy only to a chain"), "{body}");

    halite_deploy::agents::set_candidates(&s.pool, qa, &app, &app).await.unwrap();
    halite_deploy::agents::set_candidates(&s.pool, prod, &app, &app).await.unwrap();
    let (_, page) = get(&s, &cookie, "/projects/app-qa").await;
    assert!(page.contains(candidate) && page.contains("Candidate · <code>v1.3.0-rc.1</code>"), "{page}");
    assert!(!page.contains("v1.3.0-rc1"), "a tag that isn't -rc.N is ignored");
    let at = |v: &str| page.find(&format!("<code>{v}</code>"));
    assert!(at("v1.3.0-rc.2") < at("v1.3.0-rc.1") && at("v1.3.0-rc.1") < at("v1.2.0"), "newest first");
    let (_, page) = get(&s, &cookie, "/projects/app").await;
    assert!(
        page.contains("<code>v1.2.0</code>") && !page.contains("-rc."),
        "the last stage is production: never candidates, whatever its agent declares"
    );
    let (status, body) =
        post(&s, &cookie, "/projects/app/deploy", &format!("_csrf={csrf}&version=v1.3.0-rc.2")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Candidate versions deploy only to a chain"));

    halite_deploy::agents::set_candidates(&s.pool, qa, &app, &[]).await.unwrap();
    let (_, page) = get(&s, &cookie, "/projects/app-qa").await;
    assert!(!page.contains("-rc."), "an agent that stops declaring it stops getting them");
}
