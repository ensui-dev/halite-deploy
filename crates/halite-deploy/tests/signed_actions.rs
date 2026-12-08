//! Signed actions from the Halite app (CICD-B): device keys, nonces, signatures and
//! idempotency, with a real host connected over mutual TLS and access tokens from a
//! fake Halite ID on a local port.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use halite_core::About;
use halite_deploy::config::HaliteIdConfig;
use halite_deploy::{AppState, router};
use halite_deploy_proto::{HostMessage, ServerMessage};
use http_body_util::BodyExt;
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair,
};
use serde_json::{Value, json};
use tower::ServiceExt;

mod common;
use common::*;

const ORIGIN: &str = "http://localhost:8080";
const SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
    0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

fn b64url(bytes: &[u8]) -> String {
    halite_oidc::jose::b64url(bytes)
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

struct Provider {
    issuer: String,
    key: EcdsaKeyPair,
}

impl Provider {
    fn access(&self, sub: &str, login: &str, roles: &[&str], auth_time: u64) -> String {
        let claims = json!({
            "iss": self.issuer, "aud": ORIGIN, "sub": sub, "client_id": "halite-app", "iat": now(),
            "exp": now() + 600, "jti": format!("jti-{sub}-{auth_time}"), "preferred_username": login,
            "roles": roles, "amr": ["pwd", "otp", "mfa"], "auth_time": auth_time,
        });
        let header = json!({ "alg": "ES256", "typ": "at+jwt", "kid": "k1" });
        let input =
            format!("{}.{}", b64url(header.to_string().as_bytes()), b64url(claims.to_string().as_bytes()));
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
    let p = Arc::new(Provider { issuer: issuer.clone(), key });
    let point = p.key.public_key().as_ref().to_vec();
    let discovery = json!({
        "issuer": issuer, "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"), "jwks_uri": format!("{issuer}/jwks"),
    });
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
        "x": b64url(&point[1..33]), "y": b64url(&point[33..]) }] });
    let app = axum::Router::new()
        .route("/.well-known/openid-configuration", get(move || async move { axum::Json(discovery) }))
        .route("/jwks", get(move || async move { axum::Json(jwks) }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    p
}

/// The phone's device key.
struct Phone {
    pair: EcdsaKeyPair,
}

impl Phone {
    fn new() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        Self {
            pair: EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap(),
        }
    }
    fn spki(&self) -> Vec<u8> {
        [&SPKI_PREFIX[..], self.pair.public_key().as_ref()].concat()
    }
    fn sign(&self, input: &[u8]) -> String {
        b64url(self.pair.sign(&SystemRandom::new(), input).unwrap().as_ref())
    }
}

/// Fails if the host gets a deploy or rollback within half a second (pings are fine).
async fn no_job_sent(peer: &mut Peer) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while let Ok(Some(m)) = tokio::time::timeout_at(deadline, peer.try_recv()).await {
        assert!(
            !matches!(m, ServerMessage::Deploy { .. } | ServerMessage::Rollback { .. }),
            "unexpected {m:?}"
        );
    }
}

/// The next deploy or rollback the host gets (skipping pings).
async fn next_job(peer: &mut Peer) -> ServerMessage {
    loop {
        let m = peer.recv().await;
        if matches!(m, ServerMessage::Deploy { .. } | ServerMessage::Rollback { .. }) {
            return m;
        }
    }
}

struct Site {
    plane: Plane,
    app: axum::Router,
    provider: Arc<Provider>,
}

/// A control plane with a connected host `prod` reporting `vclubroom`, live at v1.2.0
/// after a deploy from v1.1.0, with versions v2.0.0, v1.3.0, v1.2.0 cached; Halite ID on.
async fn site() -> (Site, Peer) {
    let plane = plane(halite_deploy::hub::HubTiming { silence: Duration::from_mins(2), ..fast() }).await;
    let id = enrol(&plane, "prod").await;
    let mut peer = connect(&plane, Some(&id)).await;
    peer.hello().await;
    assert!(matches!(peer.recv().await, ServerMessage::Welcome { .. }));
    let pool = plane.pool.clone();
    let host_id = halite_deploy::hosts::find(&pool, &"prod".parse().unwrap()).await.unwrap().id;
    let project = halite_deploy::projects::add(&pool, "vclubroom", host_id, "vclubroom", &[]).await.unwrap();
    sqlx::query("INSERT INTO jobs (host_id, project, action, version, requested_by, state, live, previous, created_at, finished_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.2.0', 'earlier', 'succeeded', 'v1.2.0', 'v1.1.0', 1, 2)")
        .bind(host_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO version_cache (project_id, versions, fetched_at) VALUES ($1, '[\"v2.0.0\",\"v1.3.0\",\"v1.2.0\"]', $2)")
        .bind(project).bind(i64::try_from(now()).unwrap()).execute(&pool).await.unwrap();
    let provider = provider().await;
    let secret_file = plane.data.join("oidc-secret");
    std::fs::write(&secret_file, "hcs_test\n").unwrap();
    let cfg = HaliteIdConfig {
        issuer: provider.issuer.clone(),
        client_id: "halite-deploy".into(),
        client_secret_file: secret_file,
        local_admin: "ensui".into(),
    };
    let sso = halite_deploy::sso::configured(Some(&cfg), ORIGIN).unwrap().unwrap();
    let state = AppState::new(pool, About::new("halite-deploy", "0.1.0"), ORIGIN, None)
        .with_hub(plane.hub.clone())
        .with_sso(sso);
    (Site { plane, app: router(state), provider }, peer)
}

async fn send(s: &Site, req: Request<Body>) -> (StatusCode, Value) {
    let resp = s.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() })
}

fn post(path: &str, token: &str, body: &str) -> axum::http::request::Builder {
    let _ = body;
    Request::post(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
}

fn get_with(path: &str, token: &str) -> Request<Body> {
    Request::get(path).header(header::AUTHORIZATION, format!("Bearer {token}")).body(Body::empty()).unwrap()
}

async fn register(s: &Site, token: &str, phone: &Phone) -> (StatusCode, Value) {
    let body =
        json!({ "name": "Halite app", "public_key": b64url(&phone.spki()), "attestation": null }).to_string();
    send(s, post("/api/v1/device-keys", token, &body).body(Body::from(body.clone())).unwrap()).await
}

async fn nonce(s: &Site, token: &str) -> String {
    let (status, v) = send(s, post("/api/v1/nonce", token, "").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["nonce"].as_str().unwrap().to_owned()
}

/// A signed POST: (path signed, path sent) may differ to test tampering.
#[allow(clippy::too_many_arguments)]
async fn signed(
    s: &Site,
    token: &str,
    jti: &str,
    phone: &Phone,
    key_id: &str,
    (signed_path, sent_path): (&str, &str),
    body: &str,
    idempotency: &str,
) -> (StatusCode, Value) {
    let nonce = nonce(s, token).await;
    let input =
        halite_deploy::device_keys::signing_input("POST", signed_path, body.as_bytes(), &nonce, key_id, jti);
    let req = post(sent_path, token, body)
        .header("Halite-Device-Key", key_id)
        .header("Halite-Nonce", &nonce)
        .header("Halite-Signature", phone.sign(&input))
        .header("Idempotency-Key", idempotency)
        .body(Body::from(body.to_owned()))
        .unwrap();
    send(s, req).await
}

#[tokio::test]
async fn a_registered_phone_deploys_once_per_idempotency_key() {
    let (s, mut peer) = site().await;
    let p = &s.provider;
    let token = p.access("42", "lee-m", &["deployer"], now() - 10);
    let jti = "jti-42-".to_owned() + &(now() - 10).to_string();
    let phone = Phone::new();

    // Registering needs a recent sign-in.
    let stale = p.access("42", "lee-m", &["deployer"], now() - 3600);
    assert_eq!(register(&s, &stale, &phone).await.1["code"], "reauthentication_required");
    let bad = json!({ "name": "", "public_key": b64url(&phone.spki()) }).to_string();
    let (status, v) =
        send(&s, post("/api/v1/device-keys", &token, &bad).body(Body::from(bad.clone())).unwrap()).await;
    assert_eq!((status, &v["errors"][0]["field"]), (StatusCode::BAD_REQUEST, &json!("name")), "{v}");
    let (status, key) = register(&s, &token, &phone).await;
    assert_eq!(status, StatusCode::CREATED, "{key}");
    let key_id = key["key_id"].as_str().unwrap().to_owned();
    // The phone and the web page can read the caller's keys; someone else gets 404.
    let (status, list) = send(&s, get_with("/api/v1/device-keys", &token)).await;
    assert_eq!((status, list.as_array().map(Vec::len)), (StatusCode::OK, Some(1)), "{list}");
    assert_eq!((&list[0]["key_id"], &list[0]["name"]), (&json!(key_id), &json!("Halite app")));
    let (status, one) = send(&s, get_with(&format!("/api/v1/device-keys/{key_id}"), &token)).await;
    assert_eq!(
        (status, &one["key_id"], &one["last_used_at"]),
        (StatusCode::OK, &json!(key_id), &Value::Null)
    );
    let someone = p.access("43", "lena-v", &["deployer"], now() - 10);
    assert_eq!(
        send(&s, get_with(&format!("/api/v1/device-keys/{key_id}"), &someone)).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(send(&s, get_with("/api/v1/device-keys", &someone)).await.1, json!([]));
    let deploy = "/api/v1/projects/vclubroom/deploy";
    let body = r#"{"version":"v1.3.0","confirm_major":false}"#;

    // Without a signature, with a bad one, or with a reused nonce: refused, nothing sent.
    let (status, v) = send(&s, post(deploy, &token, body).body(Body::from(body)).unwrap()).await;
    assert_eq!((status, &v["code"]), (StatusCode::UNAUTHORIZED, &json!("device_signature_required")));
    let (_, v) = signed(
        &s,
        &token,
        &jti,
        &phone,
        &key_id,
        ("/api/v1/projects/vclubroom/rollback", deploy),
        body,
        "k-0",
    )
    .await;
    assert_eq!(v["code"], "bad_signature", "signed for another path");
    let (_, v) = signed(&s, &token, "another-jti", &phone, &key_id, (deploy, deploy), body, "k-0").await;
    assert_eq!(v["code"], "bad_signature", "signed for another sign-in");
    let other = Phone::new();
    let (_, v) = signed(&s, &token, &jti, &other, &key_id, (deploy, deploy), body, "k-0").await;
    assert_eq!(v["code"], "bad_signature", "another phone's key");
    let (_, v) = signed(&s, &token, &jti, &phone, "hdk_nothing", (deploy, deploy), body, "k-0").await;
    assert_eq!(v["code"], "unknown_device_key");
    let major = r#"{"version":"v2.0.0","confirm_major":false}"#;
    let (status, v) = signed(&s, &token, &jti, &phone, &key_id, (deploy, deploy), major, "k-major").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("major_confirmation_required")));
    no_job_sent(&mut peer).await;

    // Signed: the host gets the deploy.
    let (status, job) = signed(&s, &token, &jti, &phone, &key_id, (deploy, deploy), body, "k-1").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{job}");
    assert_eq!(
        (job["kind"].as_str(), job["version"].as_str(), job["by"].as_str()),
        (Some("deploy"), Some("v1.3.0"), Some("lee-m"))
    );
    match next_job(&mut peer).await {
        ServerMessage::Deploy { version, by, .. } => {
            assert_eq!((version.to_string(), by.as_str()), ("v1.3.0".to_owned(), "lee-m"));
        }
        other => panic!("expected a deploy, got {other:?}"),
    }
    // A retry (new nonce and signature, same idempotency key) gets the same answer, once.
    let (status, again) = signed(&s, &token, &jti, &phone, &key_id, (deploy, deploy), body, "k-1").await;
    assert_eq!((status, &again["id"]), (StatusCode::ACCEPTED, &job["id"]));
    no_job_sent(&mut peer).await;
    let other_body = r#"{"version":"v1.2.0","confirm_major":false}"#;
    let (status, v) = signed(&s, &token, &jti, &phone, &key_id, (deploy, deploy), other_body, "k-1").await;
    assert_eq!((status, &v["code"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("idempotency_key_reused")));

    // Removing the key stops it.
    let req = Request::delete(format!("/api/v1/device-keys/{key_id}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&s, req).await.0, StatusCode::NO_CONTENT);
    assert_eq!(
        send(&s, get_with(&format!("/api/v1/device-keys/{key_id}"), &token)).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, v) = signed(&s, &token, &jti, &phone, &key_id, (deploy, deploy), body, "k-2").await;
    assert_eq!(v["code"], "unknown_device_key");
}

#[tokio::test]
async fn roles_and_rollback_targets_are_checked() {
    let (s, mut peer) = site().await;
    let p = &s.provider;
    let auth_time = now() - 10;
    let phone = Phone::new();
    let viewer = p.access("7", "viewer-v", &["viewer"], auth_time);
    let (status, key) = register(&s, &viewer, &phone).await;
    assert_eq!(status, StatusCode::CREATED);
    let viewer_key = key["key_id"].as_str().unwrap().to_owned();
    let detail = send(
        &s,
        Request::get("/api/v1/projects/vclubroom")
            .header(header::AUTHORIZATION, format!("Bearer {viewer}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .1;
    assert_eq!(detail["rollback_target"], "v1.1.0", "{detail}");
    let rollback = "/api/v1/projects/vclubroom/rollback";
    let back = r#"{"version":"v1.1.0","confirm_major":false}"#;
    let (status, v) = signed(
        &s,
        &viewer,
        &format!("jti-7-{auth_time}"),
        &phone,
        &viewer_key,
        (rollback, rollback),
        back,
        "r-0",
    )
    .await;
    assert_eq!((status, &v["code"]), (StatusCode::FORBIDDEN, &json!("insufficient_role")));

    let deployer = p.access("42", "lee-m", &["deployer"], auth_time);
    let jti = format!("jti-42-{auth_time}");
    let (_, key) = register(&s, &deployer, &phone).await;
    let key_id = key["key_id"].as_str().unwrap().to_owned();
    let wrong = r#"{"version":"v1.0.0","confirm_major":false}"#;
    let (status, v) = signed(&s, &deployer, &jti, &phone, &key_id, (rollback, rollback), wrong, "r-1").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("rollback_target_changed")));
    assert!(v["detail"].as_str().unwrap().contains("v1.1.0"), "{v}");
    let (status, job) = signed(&s, &deployer, &jti, &phone, &key_id, (rollback, rollback), back, "r-2").await;
    assert_eq!((status, &job["kind"]), (StatusCode::ACCEPTED, &json!("rollback")), "{job}");
    assert!(matches!(next_job(&mut peer).await, ServerMessage::Rollback { .. }));
    assert_eq!(job["version"], "v1.1.0", "J-5: the version it returns to is recorded");

    // C-4: while it hasn't finished, another job is a conflict naming it.
    let deploy = "/api/v1/projects/vclubroom/deploy";
    let body = r#"{"version":"v1.3.0","confirm_major":false}"#;
    let (status, v) = signed(&s, &deployer, &jti, &phone, &key_id, (deploy, deploy), body, "d-busy").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("conflict")), "{v}");
    assert_eq!(v["job_id"], job["id"], "{v}");
    no_job_sent(&mut peer).await;

    // Abandoning is for admins, and only for lost jobs.
    let abandon = format!("/api/v1/jobs/{}/abandon", job["id"]);
    let (_, v) = signed(&s, &deployer, &jti, &phone, &key_id, (&abandon, &abandon), "", "a-0").await;
    assert_eq!(v["code"], "insufficient_role");
    let admin = p.access("1", "admin-a", &["admin"], auth_time);
    let (_, key) = register(&s, &admin, &phone).await;
    let admin_key = key["key_id"].as_str().unwrap().to_owned();
    let (status, v) = signed(
        &s,
        &admin,
        &format!("jti-1-{auth_time}"),
        &phone,
        &admin_key,
        (&abandon, &abandon),
        "",
        "a-1",
    )
    .await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("conflict")), "still running, not lost");
}

#[tokio::test]
async fn an_idempotency_key_runs_one_request_at_a_time() {
    use halite_deploy::device_keys::{Earlier, claim, release, remember};
    let plane = plane(fast()).await;
    let pool = &plane.pool;
    halite_deploy::accounts::add(pool, "lee-m", halite_deploy::accounts::Role::Deployer).await.unwrap();
    let user = halite_deploy::accounts::find(pool, "lee-m").await.unwrap().id;
    assert_eq!(claim(pool, user, "k", "h1").await.unwrap(), Earlier::New);
    assert_eq!(claim(pool, user, "k", "h1").await.unwrap(), Earlier::InProgress, "a racing retry waits");
    assert_eq!(claim(pool, user, "k", "h2").await.unwrap(), Earlier::Conflict, "another request");
    remember(pool, user, "k", 202, r#"{"id":1}"#).await.unwrap();
    assert_eq!(
        claim(pool, user, "k", "h1").await.unwrap(),
        Earlier::Answered { status: 202, body: r#"{"id":1}"#.into() }
    );
    // A server error gives the key back.
    assert_eq!(claim(pool, user, "k2", "h").await.unwrap(), Earlier::New);
    release(pool, user, "k2").await.unwrap();
    assert_eq!(claim(pool, user, "k2", "h").await.unwrap(), Earlier::New);
    // Concurrent claims: exactly one wins.
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let pool = pool.clone();
        set.spawn(async move { claim(&pool, user, "k3", "h").await.unwrap() });
    }
    let results = set.join_all().await;
    assert_eq!(results.iter().filter(|r| **r == Earlier::New).count(), 1, "{results:?}");
}

#[tokio::test]
async fn a_later_chain_stage_takes_deploys_only_by_promotion_or_an_admins_bypass() {
    let (s, mut peer) = site().await;
    let pool = s.plane.pool.clone();
    halite_deploy::hosts::add(&pool, &"qa".parse().unwrap()).await.unwrap();
    let qa = halite_deploy::hosts::find(&pool, &"qa".parse().unwrap()).await.unwrap().id;
    halite_deploy::hosts::connected(&pool, qa, "203.0.113.5:4000", "0.1.0", &["vclubroom".parse().unwrap()])
        .await
        .unwrap();
    halite_deploy::projects::add(&pool, "vclubroom-qa", qa, "vclubroom", &[]).await.unwrap();
    halite_deploy::chains::add(&pool, "vclubroom", &["vclubroom-qa".into(), "vclubroom".into()])
        .await
        .unwrap();

    let p = &s.provider;
    let auth_time = now() - 10;
    let phone = Phone::new();
    let deploy = "/api/v1/projects/vclubroom/deploy";
    let body = r#"{"version":"v1.3.0","confirm_major":false}"#;
    let deployer = p.access("42", "lee-m", &["deployer"], auth_time);
    let (_, key) = register(&s, &deployer, &phone).await;
    let key_id = key["key_id"].as_str().unwrap().to_owned();
    let jti = format!("jti-42-{auth_time}");
    let (status, v) = signed(&s, &deployer, &jti, &phone, &key_id, (deploy, deploy), body, "d-1").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("promotion_required")), "{v}");
    assert!(v["detail"].as_str().unwrap().contains("promotion from vclubroom-qa"), "{v}");

    let admin = p.access("1", "admin-a", &["admin"], auth_time);
    let (_, key) = register(&s, &admin, &phone).await;
    let admin_key = key["key_id"].as_str().unwrap().to_owned();
    let jti = format!("jti-1-{auth_time}");
    let (status, v) = signed(&s, &admin, &jti, &phone, &admin_key, (deploy, deploy), body, "d-2").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("bypass_confirmation_required")), "{v}");
    no_job_sent(&mut peer).await;
    let bypass = r#"{"version":"v1.3.0","confirm_major":false,"bypass_gates":true}"#;
    // A sign-in older than a few minutes doesn't skip the gates.
    let old_time = now() - 3600;
    let old = p.access("1", "admin-a", &["admin"], old_time);
    let (status, v) =
        signed(&s, &old, &format!("jti-1-{old_time}"), &phone, &admin_key, (deploy, deploy), bypass, "d-old")
            .await;
    assert_eq!((status, &v["code"]), (StatusCode::UNAUTHORIZED, &json!("reauthentication_required")), "{v}");
    let (status, job) = signed(&s, &admin, &jti, &phone, &admin_key, (deploy, deploy), bypass, "d-3").await;
    assert_eq!((status, &job["kind"]), (StatusCode::ACCEPTED, &json!("deploy")), "{job}");
    assert!(matches!(next_job(&mut peer).await, ServerMessage::Deploy { .. }));
    let bypassed: Vec<_> = halite_deploy::audit::recent(&pool, 50)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "chain.bypass")
        .map(|e| (e.actor, e.detail.unwrap_or_default()))
        .collect();
    assert_eq!(bypassed.len(), 1);
    assert_eq!(bypassed[0].0, "admin-a");
    assert!(
        bypassed[0].1.ends_with("v1.3.0, not promoted from vclubroom-qa (chain vclubroom)"),
        "{bypassed:?}"
    );
}

#[tokio::test]
async fn a_phone_approves_and_promotes_through_the_gates() {
    let (s, mut prod) = site().await;
    let pool = s.plane.pool.clone();
    let id = enrol(&s.plane, "qa").await;
    let mut qa = connect(&s.plane, Some(&id)).await;
    qa.hello().await;
    assert!(matches!(qa.recv().await, ServerMessage::Welcome { .. }));
    let qa_id = halite_deploy::hosts::find(&pool, &"qa".parse().unwrap()).await.unwrap().id;
    halite_deploy::projects::add(&pool, "vclubroom-qa", qa_id, "vclubroom", &[]).await.unwrap();
    let at = i64::try_from(now()).unwrap() - 60;
    sqlx::query("INSERT INTO jobs (host_id, project, action, version, requested_by, state, live, created_at, finished_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.3.0', 'earlier', 'succeeded', 'v1.3.0', $2, $2)")
        .bind(qa_id).bind(at).execute(&pool).await.unwrap();
    halite_deploy::chains::add(&pool, "vclubroom", &["vclubroom-qa".into(), "vclubroom".into()])
        .await
        .unwrap();

    let p = &s.provider;
    let auth_time = now() - 10;
    let phone = Phone::new();
    let deployer = p.access("42", "lee-m", &["deployer"], auth_time);
    let (_, key) = register(&s, &deployer, &phone).await;
    let key_id = key["key_id"].as_str().unwrap().to_owned();
    let jti = format!("jti-42-{auth_time}");

    let (status, qa_page) = send(&s, get_with("/api/v1/projects/vclubroom-qa", &deployer)).await;
    assert_eq!(status, StatusCode::OK);
    let promo = &qa_page["promotion"];
    assert_eq!(
        (&promo["to"], &promo["version"], &promo["approver_role"]),
        (&json!("vclubroom"), &json!("v1.3.0"), &json!("admin")),
        "{qa_page}"
    );
    assert_eq!((&promo["approved_by"], &promo["blockers"]), (&Value::Null, &json!([])), "{qa_page}");
    let (_, prod_page) = send(&s, get_with("/api/v1/projects/vclubroom", &deployer)).await;
    assert_eq!(
        (&prod_page["promoted_from"], &prod_page["promotion"]),
        (&json!("vclubroom-qa"), &Value::Null)
    );

    let approve = "/api/v1/projects/vclubroom/approve";
    let promote = "/api/v1/projects/vclubroom/promote";
    let body = r#"{"version":"v1.3.0","confirm_major":false}"#;
    let (status, v) = signed(&s, &deployer, &jti, &phone, &key_id, (approve, approve), body, "a-1").await;
    assert_eq!((status, &v["code"]), (StatusCode::FORBIDDEN, &json!("insufficient_role")), "{v}");
    let (status, v) = signed(&s, &deployer, &jti, &phone, &key_id, (promote, promote), body, "p-1").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("not_approved")), "{v}");
    let (status, v) = signed(
        &s,
        &deployer,
        &jti,
        &phone,
        &key_id,
        ("/api/v1/projects/vclubroom-qa/approve", "/api/v1/projects/vclubroom-qa/approve"),
        body,
        "a-2",
    )
    .await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("not_a_later_stage")), "{v}");

    let admin = p.access("1", "admin-a", &["admin"], auth_time);
    let (_, key) = register(&s, &admin, &phone).await;
    let admin_key = key["key_id"].as_str().unwrap().to_owned();
    let ajti = format!("jti-1-{auth_time}");
    let (status, v) = signed(&s, &admin, &ajti, &phone, &admin_key, (approve, approve), body, "a-3").await;
    assert_eq!(
        (status, &v["approved_by"], &v["new"]),
        (StatusCode::OK, &json!("admin-a"), &json!(true)),
        "{v}"
    );
    let (status, v) = signed(&s, &admin, &ajti, &phone, &admin_key, (approve, approve), body, "a-4").await;
    assert_eq!((status, &v["new"]), (StatusCode::OK, &json!(false)), "the first approval stays: {v}");

    let answer = async {
        let ServerMessage::Status { project } = qa.recv().await else { panic!("expected a status request") };
        qa.send(&HostMessage::StatusReport {
            project,
            live: Some("v1.3.0".parse().unwrap()),
            previous: None,
            healthy: true,
            services: [("backend".parse().unwrap(), "healthy".parse().unwrap())].into(),
        })
        .await;
    };
    let ((status, job), ()) =
        tokio::join!(signed(&s, &deployer, &jti, &phone, &key_id, (promote, promote), body, "p-2"), answer);
    assert_eq!((status, &job["kind"]), (StatusCode::ACCEPTED, &json!("deploy")), "{job}");
    match next_job(&mut prod).await {
        ServerMessage::Deploy { version, by, .. } => {
            assert_eq!((version.to_string(), by.as_str()), ("v1.3.0".into(), "lee-m"));
        }
        other => panic!("{other:?}"),
    }
    let promoted: Vec<_> = halite_deploy::audit::recent(&pool, 50)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "chain.promote" && e.outcome == "ok")
        .collect();
    assert_eq!(promoted.len(), 1);
    assert!(promoted[0].detail.as_deref().unwrap().contains("v1.3.0 from vclubroom-qa: job"), "{promoted:?}");
}

#[tokio::test]
async fn an_admin_revokes_a_server_from_the_phone() {
    let (s, _peer) = site().await;
    let p = &s.provider;
    let auth_time = now() - 10;
    let phone = Phone::new();
    let revoke = "/api/v1/servers/prod/revoke";

    let deployer = p.access("42", "lee-m", &["deployer"], auth_time);
    let (_, key) = register(&s, &deployer, &phone).await;
    let key_id = key["key_id"].as_str().unwrap().to_owned();
    let jti = format!("jti-42-{auth_time}");
    let (status, v) = signed(&s, &deployer, &jti, &phone, &key_id, (revoke, revoke), "", "v-0").await;
    assert_eq!((status, &v["code"]), (StatusCode::FORBIDDEN, &json!("insufficient_role")));

    let admin = p.access("1", "admin-a", &["admin"], auth_time);
    let (_, key) = register(&s, &admin, &phone).await;
    let admin_key = key["key_id"].as_str().unwrap().to_owned();
    let jti = format!("jti-1-{auth_time}");
    let unsigned = send(&s, post(revoke, &admin, "").body(Body::empty()).unwrap()).await;
    assert_eq!(unsigned.1["code"], "device_signature_required");
    let missing = "/api/v1/servers/nothing/revoke";
    let (status, _) = signed(&s, &admin, &jti, &phone, &admin_key, (missing, missing), "", "v-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, v) = signed(&s, &admin, &jti, &phone, &admin_key, (revoke, revoke), "", "v-2").await;
    assert_eq!((status, &v["revoked"]), (StatusCode::OK, &json!(true)), "{v}");
    let again = signed(&s, &admin, &jti, &phone, &admin_key, (revoke, revoke), "", "v-2").await;
    assert_eq!(again.0, StatusCode::OK, "the same idempotency key answers the same");
    let (status, v) = signed(&s, &admin, &jti, &phone, &admin_key, (revoke, revoke), "", "v-3").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("conflict")), "already revoked");

    let host = halite_deploy::hosts::find(&s.plane.pool, &"prod".parse().unwrap()).await.unwrap();
    assert!(host.revoked_at.is_some());
    let (_, servers) = send(&s, get_with("/api/v1/servers", &admin)).await;
    assert!(servers.as_array().unwrap().is_empty(), "revoked servers aren't listed: {servers}");
    let audited = halite_audit::recent(&s.plane.pool, 20).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "host.revoke" && e.actor == "admin-a"));
}

#[tokio::test]
async fn an_admin_accepts_the_images_a_servers_config_lists() {
    let (s, _peer) = site().await;
    let p = &s.provider;
    let auth_time = now() - 10;
    let phone = Phone::new();
    let accept = "/api/v1/projects/vclubroom/images/accept";
    let wanted = r#"{"images":["ghcr.io/a/vclubroom"]}"#;

    let admin = p.access("1", "admin-a", &["admin"], auth_time);
    let (_, key) = register(&s, &admin, &phone).await;
    let key_id = key["key_id"].as_str().unwrap().to_owned();
    let jti = format!("jti-1-{auth_time}");
    let (status, v) = signed(&s, &admin, &jti, &phone, &key_id, (accept, accept), wanted, "i-1").await;
    assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &json!("images_changed")), "nothing pending yet");

    sqlx::query("UPDATE hosts SET definitions = $1 WHERE name = 'prod'")
        .bind(r#"[{"name":"vclubroom","images":["ghcr.io/a/vclubroom"]}]"#)
        .execute(&s.plane.pool)
        .await
        .unwrap();
    let (_, project) = send(&s, get_with("/api/v1/projects/vclubroom", &admin)).await;
    assert_eq!(project["pending_images"], json!(["ghcr.io/a/vclubroom"]), "{project}");
    let other = r#"{"images":["ghcr.io/a/other"]}"#;
    let (status, _) = signed(&s, &admin, &jti, &phone, &key_id, (accept, accept), other, "i-2").await;
    assert_eq!(status, StatusCode::CONFLICT, "only exactly what the host lists");

    let (status, v) = signed(&s, &admin, &jti, &phone, &key_id, (accept, accept), wanted, "i-3").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, project) = send(&s, get_with("/api/v1/projects/vclubroom", &admin)).await;
    assert_eq!(project["pending_images"], Value::Null, "{project}");
    let audited = halite_audit::recent(&s.plane.pool, 20).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "project.images.accept" && e.actor == "admin-a"));
}

#[tokio::test]
async fn an_admin_changes_a_project_from_the_phone_and_set_images_need_no_second_acceptance() {
    let (s, mut peer) = site().await;
    let p = &s.provider;
    let auth_time = now() - 10;
    let phone = Phone::new();
    let path = "/api/v1/projects/vclubroom/settings";
    let admin = p.access("1", "admin-a", &["admin"], auth_time);
    let (_, key) = register(&s, &admin, &phone).await;
    let key_id = key["key_id"].as_str().unwrap().to_owned();
    let jti = format!("jti-1-{auth_time}");

    let (status, v) =
        signed(&s, &admin, &jti, &phone, &key_id, (path, path), r#"{"script":"/x"}"#, "c-1").await;
    assert_eq!((status, &v["errors"][0]["field"]), (StatusCode::BAD_REQUEST, &json!("body")), "{v}");

    let body = r#"{"display_name":"The clubroom","images":["ghcr.io/a/vclubroom"]}"#;
    let answer = async {
        loop {
            if let ServerMessage::ChangeProject { request_id, project, changes, .. } = peer.recv().await {
                assert!(changes.images.is_some());
                let definition = halite_deploy_proto::ProjectDefinition {
                    name: project,
                    display_name: Some("The clubroom".parse().unwrap()),
                    description: None,
                    images: vec!["ghcr.io/a/vclubroom".parse().unwrap()],
                    timeout: None,
                    changed: vec![],
                };
                peer.send(&HostMessage::ProjectChanged { request_id, definition }).await;
                break;
            }
        }
    };
    let ((status, v), ()) =
        tokio::join!(signed(&s, &admin, &jti, &phone, &key_id, (path, path), body, "c-2"), answer);
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["definition"]["display_name"], "The clubroom");
    let (_, project) = send(&s, get_with("/api/v1/projects/vclubroom", &admin)).await;
    assert_eq!(project["display_name"], "The clubroom", "{project}");
    assert_eq!(
        project["pending_images"],
        Value::Null,
        "an admin's own change is accepted at once: {project}"
    );
    let row = halite_deploy::projects::find(&s.plane.pool, "vclubroom").await.unwrap().unwrap();
    assert_eq!(row.images, r#"["ghcr.io/a/vclubroom"]"#);
    let audited = halite_audit::recent(&s.plane.pool, 20).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "project.change" && e.actor == "admin-a"));
}
