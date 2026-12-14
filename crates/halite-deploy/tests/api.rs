//! The JSON API for the Halite app (`/api/v1`), with access tokens from a fake Halite ID
//! on a local port (discovery and keys; tokens signed by a test key).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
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

struct Provider {
    issuer: String,
    key: EcdsaKeyPair,
}

impl Provider {
    fn sign(&self, typ: &str, claims: &Value) -> String {
        let header = json!({ "alg": "ES256", "typ": typ, "kid": "k1" });
        let input =
            format!("{}.{}", b64url(header.to_string().as_bytes()), b64url(claims.to_string().as_bytes()));
        let sig = self.key.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
        format!("{input}.{}", b64url(sig.as_ref()))
    }

    /// An access token for the dashboard, for `sub` with these roles and claim changes.
    fn access(&self, sub: &str, login: &str, roles: &[&str], change: impl FnOnce(&mut Value)) -> String {
        let now = i64::try_from(halite_deploy::ca::unix_now()).unwrap();
        let mut claims = json!({
            "iss": self.issuer, "aud": ORIGIN, "sub": sub, "client_id": "halite-app", "iat": now,
            "exp": now + 600, "jti": format!("jti-{sub}"), "scope": "openid profile",
            "preferred_username": login, "roles": roles, "amr": ["pwd", "otp", "mfa"],
        });
        change(&mut claims);
        self.sign("at+jwt", &claims)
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
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/jwks"),
        "id_token_signing_alg_values_supported": ["ES256"],
    });
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
        "x": b64url(&point[1..33]), "y": b64url(&point[33..]) }] });
    let app = axum::Router::new()
        .route("/.well-known/openid-configuration", get(move || async move { axum::Json(discovery) }))
        .route("/jwks", get(move || async move { axum::Json(jwks) }));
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
    headers: axum::http::HeaderMap,
    body: Value,
}

async fn call(s: &Site, uri: &str, token: Option<&str>, etag: Option<&str>) -> Answer {
    let mut req = Request::get(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(e) = etag {
        req = req.header(header::IF_NONE_MATCH, e);
    }
    let resp = s.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
    Answer { status, headers, body }
}

/// A host `prod` (enrolled, not connected) with project `app` live at v1.2.0, and jobs.
async fn seed(s: &Site) -> (i64, i64) {
    halite_deploy::hosts::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let host = halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::hosts::connected(&s.pool, host, "203.0.113.5:4000", "1.1.0", &["app".parse().unwrap()])
        .await
        .unwrap();
    halite_deploy::projects::add(&s.pool, "app", host, "app", &[]).await.unwrap();
    let job = |version: &str, state: &str, at: i64| {
        let pool = s.pool.clone();
        let (version, state) = (version.to_owned(), state.to_owned());
        async move {
            sqlx::query_as::<_, (i64,)>("INSERT INTO jobs (host_id, project, action, version, requested_by, state, created_at, started_at, finished_at) VALUES ($1, 'app', 'deploy', $2, 'lee-m', $3, $4, $4, CASE WHEN $3 IN ('sent', 'running') THEN NULL ELSE $4 + 5 END) RETURNING id")
                .bind(host).bind(version).bind(state).bind(at)
                .fetch_one(&pool).await.unwrap().0
        }
    };
    let done = job("v1.2.0", "succeeded", 100).await;
    let running = job("v1.3.0", "running", 200).await;
    sqlx::query("UPDATE jobs SET live = 'v1.2.0' WHERE id = $1").bind(done).execute(&s.pool).await.unwrap();
    for (seq, line) in ["pulling images", "starting héllo"].iter().enumerate() {
        sqlx::query(
            "INSERT INTO job_logs (job_id, seq, stream, line, received_at) VALUES ($1, $2, 'stdout', $3, 0)",
        )
        .bind(running)
        .bind(i64::try_from(seq).unwrap())
        .bind(line)
        .execute(&s.pool)
        .await
        .unwrap();
    }
    (done, running)
}

#[tokio::test]
async fn the_app_reads_servers_projects_and_jobs() {
    let s = site().await;
    let (done, running) = seed(&s).await;
    let token = s.provider.access("42", "lee-m", &["viewer"], |_| {});

    let servers = call(&s, "/api/v1/servers", Some(&token), None).await;
    assert_eq!(servers.status, StatusCode::OK, "{}", servers.body);
    assert_eq!(servers.body[0]["name"], "prod");
    assert_eq!(servers.body[0]["online"], false, "no hub here");
    assert_eq!(servers.body[0]["host_version"], "1.1.0");

    let projects = call(&s, "/api/v1/projects", Some(&token), None).await;
    assert_eq!(projects.body[0]["name"], "app");
    assert_eq!(projects.body[0]["server"], "prod");
    assert_eq!(projects.body[0]["current_version"], "v1.2.0");
    assert_eq!(projects.body[0]["last_deploy"]["job_id"], done, "the last finished job");
    assert_eq!(projects.body[0]["last_deploy"]["outcome"], "succeeded");

    let jobs = call(&s, "/api/v1/jobs", Some(&token), None).await;
    let items = jobs.body["items"].as_array().unwrap();
    assert_eq!((items.len(), &items[0]["id"]), (2, &json!(running)), "newest first");
    assert_eq!(items[0]["kind"], "deploy");
    assert_eq!(items[0]["by"], "lee-m");
    assert_eq!(jobs.body["next"], Value::Null);

    let detail = call(&s, "/api/v1/projects/app", Some(&token), None).await;
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.body);
    assert_eq!(detail.body["history"].as_array().unwrap().len(), 2);
    assert!(detail.body["versions"].as_array().unwrap().is_empty(), "no images set");
    assert_eq!(detail.body["rollback_target"], Value::Null, "the live job recorded no previous version");
    assert_eq!(detail.body["rollback_unavailable"], "no_previous_version");
    let missing = call(&s, "/api/v1/projects/nothing", Some(&token), None).await;
    assert_eq!((missing.status, &missing.body["code"]), (StatusCode::NOT_FOUND, &json!("not_found")));
    assert_eq!(missing.headers[header::CONTENT_TYPE], "application/problem+json");

    let one = call(&s, &format!("/api/v1/jobs/{running}"), Some(&token), None).await;
    assert_eq!(one.body["state"], "running");
    assert_eq!(one.body["abandoned_by"], Value::Null);
    assert_eq!(
        (&one.body["live_before"], &one.body["live_after"]),
        (&json!("v1.2.0"), &Value::Null),
        "live before: what the finished job left; nothing reported yet"
    );
    let first = call(&s, &format!("/api/v1/jobs/{done}"), Some(&token), None).await;
    assert_eq!(
        (&first.body["live_before"], &first.body["live_after"]),
        (&Value::Null, &json!("v1.2.0")),
        "the project's first job"
    );
    sqlx::query("UPDATE jobs SET state = 'broken', abandoned_by = 'ensui' WHERE id = $1")
        .bind(done)
        .execute(&s.pool)
        .await
        .unwrap();
    let gone = call(&s, &format!("/api/v1/jobs/{done}"), Some(&token), None).await;
    assert_eq!(
        (gone.body["abandoned_by"].as_str(), gone.body["abandoned_at"].as_i64()),
        (Some("ensui"), Some(105))
    );
    sqlx::query("UPDATE jobs SET state = 'succeeded', abandoned_by = NULL WHERE id = $1")
        .bind(done)
        .execute(&s.pool)
        .await
        .unwrap();
    let log = call(&s, &format!("/api/v1/jobs/{running}/log"), Some(&token), None).await;
    assert_eq!(log.body["text"], "pulling images\nstarting héllo\n");
    assert_eq!(log.body["done"], false, "still running");
    let offset = log.body["offset"].as_u64().unwrap();
    let rest = call(&s, &format!("/api/v1/jobs/{running}/log?after={offset}"), Some(&token), None).await;
    assert_eq!((rest.body["text"].as_str(), rest.body["offset"].as_u64()), (Some(""), Some(offset)));
    let part = call(&s, &format!("/api/v1/jobs/{running}/log?after=15"), Some(&token), None).await;
    assert_eq!(part.body["text"], "starting héllo\n");
    let finished = call(&s, &format!("/api/v1/jobs/{done}/log"), Some(&token), None).await;
    assert_eq!(finished.body["done"], true);
    assert_eq!(call(&s, "/api/v1/jobs/x", Some(&token), None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(call(&s, "/api/v1/nothing", Some(&token), None).await.body["code"], "not_found");

    // The account was created from the token, with the token's role, and audited.
    let user = accounts::find(&s.pool, "lee-m").await.unwrap();
    assert_eq!(user.role(), Role::Viewer);
    let audited = halite_audit::recent(&s.pool, 20).await.unwrap();
    assert!(audited.iter().any(|e| e.detail.as_deref().is_some_and(|d| d.contains("from the Halite app"))));
}

#[tokio::test]
async fn unchanged_answers_are_304() {
    let s = site().await;
    seed(&s).await;
    let token = s.provider.access("42", "lee-m", &["viewer"], |_| {});
    let first = call(&s, "/api/v1/projects", Some(&token), None).await;
    let etag = first.headers[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(first.headers[header::CACHE_CONTROL], "private, no-cache");
    let again = call(&s, "/api/v1/projects", Some(&token), Some(&etag)).await;
    assert_eq!((again.status, again.body), (StatusCode::NOT_MODIFIED, Value::Null));
    sqlx::query("UPDATE jobs SET live = 'v1.3.0' WHERE state = 'running'").execute(&s.pool).await.unwrap();
    let changed = call(&s, "/api/v1/projects", Some(&token), Some(&etag)).await;
    assert_eq!(changed.status, StatusCode::OK);
    assert_ne!(changed.headers[header::ETAG].to_str().unwrap(), etag);
}

#[tokio::test]
async fn bad_tokens_and_accounts_are_refused() {
    let s = site().await;
    seed(&s).await;
    let p = &s.provider;
    let renew = |a: &Answer| {
        assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.body);
        assert_eq!(a.body["code"], "invalid_token");
        assert_eq!(a.headers[header::WWW_AUTHENTICATE], "Bearer error=\"invalid_token\"");
    };
    renew(&call(&s, "/api/v1/servers", None, None).await);
    renew(&call(&s, "/api/v1/servers", Some("hat_opaque"), None).await);
    let id_token = p.sign("JWT", &json!({ "iss": p.issuer, "aud": ORIGIN, "sub": "42" }));
    renew(&call(&s, "/api/v1/servers", Some(&id_token), None).await);
    for change in [
        (|c: &mut Value| c["aud"] = json!("https://other.example.net")) as fn(&mut Value),
        |c| c["exp"] = json!(1000),
        |c| c["iss"] = json!("https://evil.example"),
    ] {
        renew(&call(&s, "/api/v1/servers", Some(&p.access("42", "lee-m", &["viewer"], change)), None).await);
    }

    let no_mfa = p.access("42", "lee-m", &["viewer"], |c| c["amr"] = json!(["pwd"]));
    assert_eq!(call(&s, "/api/v1/servers", Some(&no_mfa), None).await.body["code"], "second_factor_required");
    let no_role = p.access("42", "lee-m", &["owner"], |_| {});
    assert_eq!(call(&s, "/api/v1/servers", Some(&no_role), None).await.body["code"], "no_role");

    // A disabled account, and a login tied to another identity.
    let ok = p.access("42", "lee-m", &["deployer"], |_| {});
    assert_eq!(call(&s, "/api/v1/servers", Some(&ok), None).await.status, StatusCode::OK);
    accounts::disable(&s.pool, "lee-m").await.unwrap();
    let refused = call(&s, "/api/v1/servers", Some(&ok), None).await;
    assert_eq!((refused.status, &refused.body["code"]), (StatusCode::FORBIDDEN, &json!("account_refused")));
    let impostor = p.access("43", "lee-m", &["admin"], |_| {});
    assert_eq!(call(&s, "/api/v1/servers", Some(&impostor), None).await.body["code"], "account_refused");
}

#[tokio::test]
async fn refused_tokens_are_rate_limited() {
    let s = site().await;
    let mut last = StatusCode::OK;
    for _ in 0..=halite_deploy::api::REFUSED_PER_ADDRESS {
        last = call(&s, "/api/v1/servers", Some("garbage"), None).await.status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn without_halite_id_there_is_no_api() {
    let dir = tempfile::tempdir().unwrap();
    let pool = db::open(&dir.path().join("data"), &halite_db::testing::database_url().await).await.unwrap();
    let app = router(AppState::new(pool, About::new("halite-deploy", "0.1.0"), ORIGIN, None));
    let resp = app.oneshot(Request::get("/api/v1/servers").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["code"], "not_available");
}

#[tokio::test]
async fn the_app_filters_history_and_reads_its_role() {
    let s = site().await;
    let (done, running) = seed(&s).await;
    let token = s.provider.access("42", "lee-m", &["deployer"], |_| {});

    let me = call(&s, "/api/v1/me", Some(&token), None).await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.body);
    assert_eq!((me.body["login"].as_str(), me.body["role"].as_str()), (Some("lee-m"), Some("deployer")));

    let ids = |a: &Answer| -> Vec<i64> {
        a.body["items"].as_array().unwrap().iter().map(|j| j["id"].as_i64().unwrap()).collect()
    };
    let by_state = call(&s, "/api/v1/jobs?state=succeeded", Some(&token), None).await;
    assert_eq!(ids(&by_state), vec![done]);
    let by_project = call(&s, "/api/v1/jobs?project=app&requested_by=lee-m", Some(&token), None).await;
    assert_eq!(ids(&by_project), vec![running, done]);
    let nobody = call(&s, "/api/v1/jobs?requested_by=someone-else", Some(&token), None).await;
    assert_eq!(ids(&nobody), Vec::<i64>::new());
    let other = call(&s, "/api/v1/jobs?project=nothing", Some(&token), None).await;
    assert_eq!(ids(&other), Vec::<i64>::new());
    let paged = call(&s, &format!("/api/v1/jobs?project=app&before={running}"), Some(&token), None).await;
    assert_eq!(ids(&paged), vec![done]);
    let either = call(&s, "/api/v1/jobs?state=running,succeeded", Some(&token), None).await;
    assert_eq!(ids(&either), vec![running, done], "several states, separated by commas");
    let one_bad = call(&s, "/api/v1/jobs?state=succeeded,done", Some(&token), None).await;
    assert_eq!(one_bad.status, StatusCode::BAD_REQUEST);
    let bad = call(&s, "/api/v1/jobs?state=done", Some(&token), None).await;
    assert_eq!((bad.status, &bad.body["errors"][0]["field"]), (StatusCode::BAD_REQUEST, &json!("state")));
    let empty = call(&s, "/api/v1/jobs?state=&project=", Some(&token), None).await;
    assert_eq!(ids(&empty).len(), 2, "empty filters are ignored");

    let detail = call(&s, "/api/v1/projects/app", Some(&token), None).await;
    assert!(detail.body["versions_read_at"].is_null(), "no images, never read: {}", detail.body);

    // The log, line by line, with each line's stream.
    sqlx::query("INSERT INTO job_logs (job_id, seq, stream, line, received_at) VALUES ($1, 2, 'stderr', 'warning: slow', 0)")
        .bind(running)
        .execute(&s.pool)
        .await
        .unwrap();
    let lines = call(&s, &format!("/api/v1/jobs/{running}/log/lines"), Some(&token), None).await;
    assert_eq!(lines.status, StatusCode::OK, "{}", lines.body);
    let got: Vec<(i64, String, String)> = lines.body["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["seq"].as_i64().unwrap(),
                l["stream"].as_str().unwrap().to_owned(),
                l["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(got.len(), 3);
    assert_eq!(got[2], (2, "stderr".to_owned(), "warning: slow".to_owned()));
    assert_eq!(got[0].1, "stdout");
    assert_eq!((lines.body["next_seq"].as_i64(), lines.body["done"].as_bool()), (Some(2), Some(false)));
    let rest = call(&s, &format!("/api/v1/jobs/{running}/log/lines?after_seq=1"), Some(&token), None).await;
    assert_eq!(rest.body["lines"].as_array().unwrap().len(), 1);
    let none = call(&s, &format!("/api/v1/jobs/{running}/log/lines?after_seq=2"), Some(&token), None).await;
    assert_eq!((none.body["lines"].as_array().unwrap().len(), none.body["next_seq"].as_i64()), (0, Some(2)));
    let finished = call(&s, &format!("/api/v1/jobs/{done}/log/lines"), Some(&token), None).await;
    assert_eq!(finished.body["done"], true);
}

/// A GET answered with text (the log download), with its headers.
async fn call_text(s: &Site, uri: &str, token: Option<&str>) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::get(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let resp = s.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}

/// A rollback job on `app`, as an older or a newer control plane recorded it.
async fn rollback_job(s: &Site, version: Option<&str>, state: &str, live: Option<&str>) -> i64 {
    sqlx::query_as::<_, (i64,)>(
        "INSERT INTO jobs (host_id, project, action, version, requested_by, state, live, created_at, finished_at) \
         SELECT id, 'app', 'rollback', $1, 'lee-m', $2, $3, 300, CASE WHEN $2 IN ('sent', 'running', 'lost') THEN NULL ELSE 305 END \
         FROM hosts WHERE name = 'prod' RETURNING id",
    )
    .bind(version)
    .bind(state)
    .bind(live)
    .fetch_one(&s.pool)
    .await
    .unwrap()
    .0
}

/// J-5, J-6, J-7 and O-1: a rollback's version, the job's server and the project's other
/// unfinished job, and revoked servers on request.
#[tokio::test]
async fn jobs_name_their_server_target_and_the_job_in_the_way() {
    let s = site().await;
    let (done, running) = seed(&s).await;
    let token = s.provider.access("42", "lee-m", &["viewer"], |_| {});

    // J-6 and J-7: the server's name, and the other unfinished job (never the job itself).
    let finished = call(&s, &format!("/api/v1/jobs/{done}"), Some(&token), None).await;
    assert_eq!(finished.status, StatusCode::OK, "{}", finished.body);
    assert_eq!(finished.body["server"], "prod");
    assert_eq!(finished.body["running_job"], json!(running), "another job of app is running");
    let itself = call(&s, &format!("/api/v1/jobs/{running}"), Some(&token), None).await;
    assert_eq!(itself.body["running_job"], Value::Null, "not itself");
    sqlx::query("UPDATE jobs SET state = 'lost' WHERE id = $1").bind(running).execute(&s.pool).await.unwrap();
    let lost = call(&s, &format!("/api/v1/jobs/{done}"), Some(&token), None).await;
    assert_eq!(lost.body["running_job"], json!(running), "a lost job may still be running");
    sqlx::query("UPDATE jobs SET state = 'failed' WHERE id = $1")
        .bind(running)
        .execute(&s.pool)
        .await
        .unwrap();
    let free = call(&s, &format!("/api/v1/jobs/{done}"), Some(&token), None).await;
    assert_eq!(free.body["running_job"], Value::Null, "nothing unfinished");

    // J-5: a recorded target; an older rollback falls back to what it left live, if it succeeded.
    let recorded = rollback_job(&s, Some("v1.1.0"), "failed", Some("v1.2.0")).await;
    let old_ok = rollback_job(&s, None, "succeeded", Some("v1.0.0")).await;
    let old_failed = rollback_job(&s, None, "failed", Some("v1.2.0")).await;
    let version = |id: i64| {
        let s = &s;
        let token = token.clone();
        async move { call(s, &format!("/api/v1/jobs/{id}"), Some(&token), None).await.body["version"].clone() }
    };
    assert_eq!(version(recorded).await, "v1.1.0");
    assert_eq!(version(old_ok).await, "v1.0.0", "what it left live");
    assert_eq!(version(old_failed).await, "", "unknown");
    let listed = call(&s, "/api/v1/jobs", Some(&token), None).await;
    let versions: Vec<&Value> =
        listed.body["items"].as_array().unwrap().iter().map(|j| &j["version"]).collect();
    assert_eq!(versions[..3], [&json!(""), &json!("v1.0.0"), &json!("v1.1.0")], "the list says the same");

    // O-1: revoked servers only when asked for, and marked.
    halite_deploy::hosts::add(&s.pool, &"old".parse().unwrap()).await.unwrap();
    halite_deploy::hosts::revoke(&s.pool, &"old".parse().unwrap()).await.unwrap();
    let servers = call(&s, "/api/v1/servers", Some(&token), None).await;
    let names: Vec<(&Value, &Value)> =
        servers.body.as_array().unwrap().iter().map(|v| (&v["name"], &v["revoked"])).collect();
    assert_eq!(names, [(&json!("prod"), &json!(false))]);
    let all = call(&s, "/api/v1/servers?include_revoked=true", Some(&token), None).await;
    let names: Vec<(&Value, &Value)> =
        all.body.as_array().unwrap().iter().map(|v| (&v["name"], &v["revoked"])).collect();
    assert_eq!(names, [(&json!("old"), &json!(true)), (&json!("prod"), &json!(false))]);
}

/// L-1: the whole output as a file, across several pages of lines, with its file name.
#[tokio::test]
async fn the_whole_output_downloads_as_a_named_file() {
    let s = site().await;
    let (done, running) = seed(&s).await;
    let token = s.provider.access("42", "lee-m", &["viewer"], |_| {});

    // 2,500 lines (more than two pages of 1,000), every fifth on stderr.
    sqlx::query(
        "INSERT INTO job_logs (job_id, seq, stream, line, received_at) \
         SELECT $1, n, CASE WHEN n % 5 = 0 THEN 'stderr' ELSE 'stdout' END, 'line ' || n, 0 FROM generate_series(0, 2499) n",
    )
    .bind(done)
    .execute(&s.pool)
    .await
    .unwrap();
    let (status, headers, text) = call_text(&s, &format!("/api/v1/jobs/{done}/log.txt"), Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"deploy-v1.2.0-app-{done}.log\"").as_str()
    );
    let expected: String = (0..2500).map(|n| ["line ", &n.to_string(), "\n"].concat()).collect();
    assert!(text == expected, "every line once, in order, unmarked ({} bytes)", text.len());

    // A running job's output so far; one with none is empty.
    let (_, _, so_far) = call_text(&s, &format!("/api/v1/jobs/{running}/log.txt"), Some(&token)).await;
    assert_eq!(so_far, "pulling images\nstarting héllo\n");
    let rollback = rollback_job(&s, Some("v1.1.0"), "succeeded", Some("v1.1.0")).await;
    let (status, headers, empty) =
        call_text(&s, &format!("/api/v1/jobs/{rollback}/log.txt"), Some(&token)).await;
    assert_eq!((status, empty.as_str()), (StatusCode::OK, ""));
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"rollback-v1.1.0-app-{rollback}.log\"").as_str()
    );
    let unknown = rollback_job(&s, None, "failed", None).await;
    let (_, headers, _) = call_text(&s, &format!("/api/v1/jobs/{unknown}/log.txt"), Some(&token)).await;
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"rollback-app-{unknown}.log\"").as_str(),
        "no version known"
    );
    // Characters outside [A-Za-z0-9._-] become `_` (a host project's name without a dashboard project).
    sqlx::query("UPDATE jobs SET project = 'a pp/é', version = 'v1.2.0+b\"x' WHERE id = $1")
        .bind(done)
        .execute(&s.pool)
        .await
        .unwrap();
    let (_, headers, _) = call_text(&s, &format!("/api/v1/jobs/{done}/log.txt"), Some(&token)).await;
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"deploy-v1.2.0_b_x-a_pp__-{done}.log\"").as_str()
    );

    // The same checks as /log/lines: a caller, and a job.
    let (status, _, _) = call_text(&s, &format!("/api/v1/jobs/{done}/log.txt"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let missing = call(&s, "/api/v1/jobs/999999/log.txt", Some(&token), None).await;
    assert_eq!((missing.status, &missing.body["code"]), (StatusCode::NOT_FOUND, &json!("not_found")));
}

fn release(version: &str, entries: usize, text_len: usize) -> halite_changelog::model::Release {
    use halite_changelog::model::{Category, Entry, FORMAT, Links, Release, Source};
    Release {
        format: FORMAT,
        version: version.into(),
        date: Some("2026-12-07".into()),
        previous: None,
        suggested: None,
        highlights: vec![],
        entries: (0..entries)
            .map(|i| Entry {
                category: Some(Category::Added),
                breaking: i == 0,
                area: None,
                text: "x".repeat(text_len),
                original: format!("feat: change {i}"),
                source: Source::Commit,
                links: Links::default(),
            })
            .collect(),
        rules: None,
    }
}

async fn post_raw(s: &Site, uri: &str, token: Option<&str>, body: Vec<u8>) -> Answer {
    let mut req = Request::post(uri).header(header::CONTENT_TYPE, "application/json");
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let resp = s.app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Answer { status, headers, body }
}

async fn upload(s: &Site, uri: &str, token: &str, r: &halite_changelog::model::Release) -> Answer {
    post_raw(s, uri, Some(token), serde_json::to_vec(r).unwrap()).await
}

/// E8-S2: CI uploads releases with a changelog's token; the app reads them.
#[tokio::test]
async fn ci_uploads_changelogs_and_the_app_reads_them() {
    use halite_deploy::changelogs;
    let s = site().await;
    halite_deploy::hosts::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let host = halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().id;
    let names: Vec<_> = ["shop-qa", "shop-prod", "solo"].iter().map(|p| p.parse().unwrap()).collect();
    halite_deploy::hosts::connected(&s.pool, host, "203.0.113.5:4000", "1.1.0", &names).await.unwrap();
    for p in ["shop-qa", "shop-prod", "solo"] {
        halite_deploy::projects::add(&s.pool, p, host, p, &[]).await.unwrap();
    }
    halite_deploy::chains::add(&s.pool, "shop", &["shop-qa".into(), "shop-prod".into()]).await.unwrap();

    // One changelog for the chain, made from either stage; its slug is the chain's name.
    let shop = changelogs::ensure_for_project(&s.pool, "shop-prod").await.unwrap();
    assert_eq!((shop.slug.as_str(), shop.chain.as_deref()), ("shop", Some("shop")));
    assert_eq!(shop.projects, ["shop-qa", "shop-prod"]);
    assert_eq!(changelogs::ensure_for_project(&s.pool, "shop-qa").await.unwrap().id, shop.id);
    let solo = changelogs::ensure_for_project(&s.pool, "solo").await.unwrap();
    assert_eq!((solo.slug.as_str(), solo.chain.as_deref()), ("solo", None));
    let ci = changelogs::add_upload_token(&s.pool, shop.id, "ci", "test").await.unwrap();
    assert!(ci.starts_with("hdcu_"));
    let other = changelogs::add_upload_token(&s.pool, solo.id, "ci", "test").await.unwrap();

    // A new version, by slug, then by a stage's name: the same changelog.
    let up = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &release("v1.0.0", 2, 10)).await;
    assert_eq!(up.status, StatusCode::CREATED, "{}", up.body);
    assert_eq!(up.body["replaced"], false);
    let again = upload(&s, "/api/v1/projects/shop-qa/changelog/upload", &ci, &release("v1.0.0", 1, 10)).await;
    assert_eq!((again.status, &again.body["code"]), (StatusCode::CONFLICT, &json!("already_published")));

    // Unreleased is replaced each time; a reopened version can be uploaded once more.
    let u1 = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &release("Unreleased", 1, 10)).await;
    let u2 = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &release("Unreleased", 3, 10)).await;
    assert_eq!((u1.status, u2.status), (StatusCode::CREATED, StatusCode::OK));
    assert!(changelogs::reopen(&s.pool, shop.id, "v1.0.0").await.unwrap());
    let re = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &release("v1.0.0", 4, 10)).await;
    assert_eq!((re.status, &re.body["replaced"]), (StatusCode::OK, &json!(true)));
    let after = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &release("v1.0.0", 4, 10)).await;
    assert_eq!(after.status, StatusCode::CONFLICT, "reopening allows one upload");

    // Refusals: limits, no token, a wrong token, another changelog's token, unknown changelog.
    let mut bad = release("v1.1.0", 1, 10);
    bad.format = 2;
    let invalid = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &bad).await;
    assert_eq!(
        (invalid.status, &invalid.body["errors"][0]["field"]),
        (StatusCode::BAD_REQUEST, &json!("format"))
    );
    let junk = post_raw(&s, "/api/v1/changelogs/shop/upload", Some(&ci), b"{".to_vec()).await;
    assert_eq!((junk.status, &junk.body["code"]), (StatusCode::BAD_REQUEST, &json!("invalid_release")));
    let none = post_raw(&s, "/api/v1/changelogs/shop/upload", None, b"{}".to_vec()).await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
    let wrong = upload(&s, "/api/v1/changelogs/shop/upload", "hdcu_nope", &release("v1.1.0", 1, 10)).await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    let foreign = upload(&s, "/api/v1/changelogs/shop/upload", &other, &release("v1.1.0", 1, 10)).await;
    assert_eq!((foreign.status, &foreign.body["code"]), (StatusCode::FORBIDDEN, &json!("wrong_changelog")));
    let missing = upload(&s, "/api/v1/changelogs/nothing/upload", &ci, &release("v1.1.0", 1, 10)).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    // Larger than the dashboard's 64 KiB body limit is fine; over 1 MiB isn't.
    let big = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &release("v1.2.0", 200, 900)).await;
    assert_eq!(big.status, StatusCode::CREATED, "{}", big.body);
    let huge = post_raw(&s, "/api/v1/changelogs/shop/upload", Some(&ci), vec![b' '; 1024 * 1024 + 1]).await;
    assert_eq!(huge.status, StatusCode::PAYLOAD_TOO_LARGE);

    // A failure report is shown while no upload has succeeded since.
    let body = serde_json::to_vec(&json!({ "version": "v1.3.0", "reason": "no tag\u{7}found" })).unwrap();
    let f = post_raw(&s, "/api/v1/projects/shop-prod/changelog/upload-failures", Some(&ci), body).await;
    assert_eq!(f.status, StatusCode::NO_CONTENT);

    // The app reads it, by slug or a stage's name.
    let token = s.provider.access("42", "lee-m", &["viewer"], |_| {});
    let read = call(&s, "/api/v1/changelogs/shop", Some(&token), None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["projects"], json!(["shop-qa", "shop-prod"]));
    let versions: Vec<&str> =
        read.body["releases"].as_array().unwrap().iter().map(|r| r["version"].as_str().unwrap()).collect();
    assert_eq!(versions.len(), 3, "{versions:?}");
    assert!(versions.contains(&"Unreleased") && versions.contains(&"v1.0.0") && versions.contains(&"v1.2.0"));
    assert_eq!(read.body["last_failure"]["version"], "v1.3.0");
    assert_eq!(read.body["last_failure"]["reason"], "no tagfound", "control characters dropped");
    let by_project = call(&s, "/api/v1/projects/shop-qa/changelog", Some(&token), None).await;
    assert_eq!(by_project.body["slug"], "shop");
    let one = call(&s, "/api/v1/changelogs/shop/releases/v1.0.0", Some(&token), None).await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.body);
    assert_eq!(one.body["release"]["entries"].as_array().unwrap().len(), 4);
    assert_eq!(one.body["uploaded_by"], "ci");
    let unread = call(&s, "/api/v1/changelogs/shop", None, None).await;
    assert_eq!(unread.status, StatusCode::UNAUTHORIZED, "reads need a sign-in");

    // A revoked token stops working; uploads are audited.
    assert!(changelogs::revoke_token(&s.pool, shop.id, "upload", "ci").await.unwrap());
    let revoked = upload(&s, "/api/v1/changelogs/shop/upload", &ci, &release("v1.4.0", 1, 10)).await;
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);
    let (uploads,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM audit_log WHERE action = 'changelog.upload' AND actor = 'changelog-token:ci' AND outcome = 'ok'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(uploads, 5);
}

/// Ending a session is the web's Sign out; the app's access token has no session to end.
#[tokio::test]
async fn the_app_cannot_end_a_web_session() {
    let s = site().await;
    let token = s.provider.access("42", "lee-m", &["viewer"], |_| {});
    let a = post_raw(&s, "/api/v1/session/end", Some(&token), b"{}".to_vec()).await;
    assert_eq!((a.status, a.body["code"].as_str()), (StatusCode::FORBIDDEN, Some("web_only")));
    let a = post_raw(&s, "/api/v1/session/end", None, b"{}".to_vec()).await;
    assert_eq!((a.status, a.body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_token")));
}
