//! The real API for the web frontend's end-to-end tests (`web/playwright.real.config.ts`): a
//! throwaway PostgreSQL database with a server, two projects and their jobs, and an admin who
//! is signed in. It writes that admin's session cookie value to `E2E_COOKIE_FILE` (and a signed-in
//! viewer's, for signing out, to `E2E_COOKIE_FILE-sign-out`) and serves on
//! `127.0.0.1:E2E_API_PORT` with the frontend secret from `HALITE_FRONTEND_SECRET`, until it's
//! stopped. For tests only: never run against a real database.

use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use halite_auth::totp;
use halite_core::About;
use halite_deploy::accounts::{self, Origin, Role};
use halite_deploy::{AppState, db, hosts, projects, router};
use sqlx::PgPool;

/// A seeded job: project, version, state, start time, the version it left live, its message.
type SeedJob = (&'static str, &'static str, &'static str, i64, Option<&'static str>, Option<&'static str>);

const PASSPHRASE: &str = "a long enough passphrase for the tests";

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let port: u16 = std::env::var("E2E_API_PORT").expect("E2E_API_PORT").parse().expect("a port");
    let secret = std::env::var("HALITE_FRONTEND_SECRET").expect("HALITE_FRONTEND_SECRET");
    let cookie_file = std::env::var("E2E_COOKIE_FILE").expect("E2E_COOKIE_FILE");
    let dir = tempfile::tempdir().expect("a temporary directory");
    let pool = db::open(&dir.path().join("data"), &halite_db::testing::database_url().await)
        .await
        .expect("the database");
    seed(&pool).await;
    let session = sign_in(&pool, "dee", Role::Admin).await;
    if let Some(dir) = std::path::Path::new(&cookie_file).parent() {
        std::fs::create_dir_all(dir).expect("the cookie file's directory");
    }
    std::fs::write(&cookie_file, &session).expect("the cookie file");
    // A second person, for the test that signs out (so the other tests keep their session).
    let leaving = sign_in(&pool, "ana-r", Role::Viewer).await;
    std::fs::write(format!("{cookie_file}-sign-out"), &leaving).expect("the second cookie file");
    let origin = format!("http://127.0.0.1:{port}");
    let state = AppState::new(pool, About::new("halite-deploy", "0.0.0"), &origin, None)
        .with_frontend_secret(&secret);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("the port");
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>())
        .await
        .expect("serving");
}

fn now() -> i64 {
    i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()).unwrap_or(0)
}

/// A person with an authenticator, signed in with both factors; returns the session's cookie value.
async fn sign_in(pool: &PgPool, login: &str, role: Role) -> String {
    let link = accounts::add(pool, login, role).await.expect("the user");
    let secret = totp::base32_encode(&totp::new_secret());
    let step = u64::try_from(now()).unwrap_or(0) / totp::STEP;
    let code = |s: u64| format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap_or_default(), s));
    accounts::complete_setup(pool, &link, PASSPHRASE.into(), &secret, &code(step - 1))
        .await
        .expect("the setup");
    let pending = accounts::sign_in_password(pool, login, PASSPHRASE.into(), &Origin::default())
        .await
        .expect("the passphrase");
    accounts::sign_in_code(pool, &pending, &code(step), &Origin::default()).await.expect("the code")
}

/// Server `prod` (enrolled, not connected) runs `shop` and `blog`. `shop` went v1.4.1, then
/// v1.4.2, then a failed v2.0.0 that left v1.4.2 live; `blog` has a deploy running.
async fn seed(pool: &PgPool) {
    hosts::add(pool, &"prod".parse().expect("a name")).await.expect("the server");
    let host = hosts::find(pool, &"prod".parse().expect("a name")).await.expect("the server").id;
    hosts::connected(
        pool,
        host,
        "203.0.113.5:4000",
        "0.9.0",
        &["shop".parse().expect("a name"), "blog".parse().expect("a name")],
    )
    .await
    .expect("the projects");
    projects::add(pool, "shop", host, "shop", &[]).await.expect("shop");
    projects::add(pool, "blog", host, "blog", &[]).await.expect("blog");
    let t = now();
    let jobs: [SeedJob; 4] = [
        ("shop", "v1.4.1", "succeeded", t - 3 * 86_400, Some("v1.4.1"), None),
        ("shop", "v1.4.2", "succeeded", t - 86_400, Some("v1.4.2"), None),
        ("shop", "v2.0.0", "failed", t - 7_200, Some("v1.4.2"), Some("Health check timed out after 60 s")),
        ("blog", "v0.3.0", "running", t - 30, None, None),
    ];
    for (project, version, state, at, live, message) in jobs {
        let finished = (state != "running").then_some(at + 42);
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO jobs (host_id, project, action, version, requested_by, state, created_at, started_at, \
             finished_at, duration_ms, live, message) VALUES ($1, $2, 'deploy', $3, 'dee', $4, $5, $5, $6, $7, $8, $9) \
             RETURNING id",
        )
        .bind(host)
        .bind(project)
        .bind(version)
        .bind(state)
        .bind(at)
        .bind(finished)
        .bind(finished.map(|_| 42_000_i64))
        .bind(live)
        .bind(message)
        .fetch_one(pool)
        .await
        .expect("a job");
        let lines: &[(&str, &str)] = match state {
            "failed" => &[("stdout", "pulling images"), ("stderr", "health check timed out")],
            "running" => &[("stdout", "pulling images")],
            _ => &[("stdout", "pulling images"), ("stdout", "started")],
        };
        for (seq, (stream, line)) in lines.iter().enumerate() {
            sqlx::query(
                "INSERT INTO job_logs (job_id, seq, stream, line, received_at) VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(i64::try_from(seq).unwrap_or(0))
            .bind(stream)
            .bind(line)
            .bind(at)
            .execute(pool)
            .await
            .expect("a line");
        }
    }
    // shop's last health check predates v1.4.2, so it no longer says what's live; blog's is fresh.
    for (project, at, live, services) in [
        ("shop", t - 3 * 86_400 + 600, "v1.4.1", r#"{"web":"running","worker":"running"}"#),
        ("blog", t - 180, "v0.2.0", r#"{"web":"running"}"#),
    ] {
        sqlx::query(
            "INSERT INTO project_status (project_id, checked_at, healthy, live, services) \
             SELECT id, $2, true, $3, $4 FROM projects WHERE name = $1",
        )
        .bind(project)
        .bind(at)
        .bind(live)
        .bind(services)
        .execute(pool)
        .await
        .expect("a health check");
    }
    sqlx::query("UPDATE hosts SET definitions = $2 WHERE id = $1")
        .bind(host)
        .bind(r#"[{"name":"shop","timeout":"20m"},{"name":"blog"}]"#)
        .execute(pool)
        .await
        .expect("the definitions");
    // As the server reports: the version before the live one is v1.4.1, so a rollback goes there.
    sqlx::query(
        "UPDATE jobs SET previous = 'v1.4.1' WHERE project = 'shop' AND version IN ('v1.4.2', 'v2.0.0')",
    )
    .execute(pool)
    .await
    .expect("the previous version");
}
