//! The history and audit pages, filters and paging, and job output as text.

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

async fn host_with_jobs(s: &Site) -> i64 {
    halite_deploy::hosts::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let id = halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::hosts::connected(
        &s.pool,
        id,
        "203.0.113.5:4000",
        "0.1.0",
        &["app".parse().unwrap(), "web".parse().unwrap(), "old".parse().unwrap()],
    )
    .await
    .unwrap();
    halite_deploy::projects::add(&s.pool, "app", id, "app", &[]).await.unwrap();
    halite_deploy::projects::add(&s.pool, "web", id, "web", &[]).await.unwrap();
    id
}

async fn job(s: &Site, host: i64, project: &str, version: &str, by: &str, state: &str, at: i64) -> i64 {
    sqlx::query_as::<_, (i64,)>("INSERT INTO jobs (host_id, project, action, version, requested_by, state, created_at, duration_ms) VALUES ($1, $2, 'deploy', $3, $4, $5, $6, 4200) RETURNING id")
        .bind(host).bind(project).bind(version).bind(by).bind(state).bind(at)
        .fetch_one(&s.pool).await.unwrap().0
}

#[tokio::test]
async fn the_history_filters_and_pages() {
    let s = site().await;
    let host = host_with_jobs(&s).await;
    job(&s, host, "app", "v1.0.0", "alice-a", "succeeded", 10).await;
    job(&s, host, "web", "v2.0.0", "bob-b", "failed", 11).await;
    job(&s, host, "old", "v0.1.0", "alice-a", "succeeded", 12).await;
    let (cookie, _) = user(&s, "viewer-one", Role::Viewer).await;
    let (status, page) = get(&s, &cookie, "/history").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains("<code>v1.0.0</code>")
            && page.contains("<code>v2.0.0</code>")
            && page.contains("<td>4 s</td>")
    );
    assert!(
        page.contains("old <span class=\"muted\">on prod</span>"),
        "a job without a dashboard project names its host"
    );
    let (_, only_web) = get(&s, &cookie, "/history?project=web").await;
    assert!(only_web.contains("v2.0.0") && !only_web.contains("v1.0.0"));
    let (_, failed) = get(&s, &cookie, "/history?state=failed&by=").await;
    assert!(failed.contains("v2.0.0") && !failed.contains("v1.0.0") && failed.contains("Clear"));
    let (_, alice) = get(&s, &cookie, "/history?by=alice-a").await;
    assert!(alice.contains("v1.0.0") && alice.contains("v0.1.0") && !alice.contains("v2.0.0"));

    for i in 0..55 {
        job(
            &s,
            host,
            "app",
            &format!("v3.0.{i}"),
            "carol-c",
            if i % 2 == 0 { "succeeded" } else { "rejected" },
            100 + i,
        )
        .await;
    }
    let (_, first) = get(&s, &cookie, "/history?project=app").await;
    assert!(first.contains("v3.0.54") && !first.contains("v3.0.4<"), "newest 50");
    let older = first
        .split("href=\"/history?project=app&amp;before=")
        .nth(1)
        .expect("an Older link keeping the filter");
    let before: String = older.chars().take_while(char::is_ascii_digit).collect();
    let (_, second) = get(&s, &cookie, &format!("/history?project=app&before={before}")).await;
    assert!(second.contains("v3.0.4<") && second.contains("v1.0.0") && !second.contains("v3.0.54"));
    assert!(!second.contains("Older"), "last page");
}

#[tokio::test]
async fn only_admins_read_the_audit_log() {
    let s = site().await;
    for (actor, action, outcome) in [
        ("alice-a", "signin.password", halite_deploy::audit::Outcome::Denied),
        ("alice-a", "signin.code", halite_deploy::audit::Outcome::Ok),
        ("webhook", "webhook.registry", halite_deploy::audit::Outcome::Ok),
    ] {
        halite_deploy::audit::record(
            &s.pool,
            halite_deploy::audit::Event {
                actor,
                action,
                target: Some("t"),
                outcome,
                address: Some("198.51.100.7"),
                detail: Some("d"),
            },
        )
        .await;
    }
    let (viewer, _) = user(&s, "viewer-one", Role::Viewer).await;
    let (status, page) = get(&s, &viewer, "/audit").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!page.contains(r#"href="/audit""#), "viewers don't get the Audit entry");
    let (admin, _) = user(&s, "admin-one", Role::Admin).await;
    let (status, page) = get(&s, &admin, "/audit").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains(r#"href="/audit""#)
            && page.contains("198.51.100.7")
            && page.contains("webhook.registry")
    );
    let (_, signins) = get(&s, &admin, "/audit?action=signin.").await;
    assert!(
        signins.contains("signin.password")
            && signins.contains("signin.code")
            && !signins.contains("webhook.registry")
    );
    let (_, denied) = get(&s, &admin, "/audit?action=signin.&outcome=denied").await;
    assert!(denied.contains("signin.password") && !denied.contains("<code>signin.code</code>"));
    let (_, wildcard) = get(&s, &admin, "/audit?action=%25").await;
    assert!(wildcard.contains("No events match."), "% isn't a wildcard");
    let (_, by_actor) = get(&s, &admin, "/audit?actor=webhook").await;
    assert!(by_actor.contains("webhook.registry") && !by_actor.contains("signin.code"));
}

#[tokio::test]
async fn job_output_downloads_as_text_and_projects_show_recent_jobs() {
    let s = site().await;
    let host = host_with_jobs(&s).await;
    let id = job(&s, host, "app", "v1.0.0", "alice-a", "succeeded", 10).await;
    for (seq, stream, line) in [(1, "stdout", "pulling"), (2, "stderr", "warning: slow")] {
        sqlx::query(
            "INSERT INTO job_logs (job_id, seq, stream, line, received_at) VALUES ($1, $2, $3, $4, 1)",
        )
        .bind(id)
        .bind(seq)
        .bind(stream)
        .bind(line)
        .execute(&s.pool)
        .await
        .unwrap();
    }
    let (cookie, _) = user(&s, "viewer-one", Role::Viewer).await;
    let resp = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("/jobs/{id}/log.txt"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    assert_eq!(resp.headers()[header::CONTENT_DISPOSITION], format!("attachment; filename=\"job-{id}.log\""));
    let text = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert_eq!(text, "pulling\n[err] warning: slow\n");
    let (status, _) = get(&s, "halite=nope", &format!("/jobs/{id}/log.txt")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, page) = get(&s, &cookie, &format!("/jobs/{id}")).await;
    assert!(page.contains(&format!("/jobs/{id}/log.txt")));

    let (_, project) = get(&s, &cookie, "/projects/app").await;
    assert!(
        project.contains("Recent jobs")
            && project.contains(&format!(r#"href="/jobs/{id}""#))
            && project.contains("/history?project=app")
    );
}

#[tokio::test]
async fn entries_from_before_the_rename_read_as_hosts() {
    let site = site().await;
    let pool = site.pool.clone();
    for (actor, action) in
        [("agent:prod", "agent.images"), ("host:prod", "host.images"), ("admin-a", "project.change")]
    {
        halite_deploy::audit::record(
            &pool,
            halite_deploy::audit::Event {
                actor,
                action,
                target: Some("app"),
                outcome: halite_deploy::audit::Outcome::Ok,
                address: None,
                detail: None,
            },
        )
        .await;
    }
    let filter = halite_deploy::audit::Filter { actor: Some("host:prod".into()), ..Default::default() };
    let found = halite_deploy::audit::search(&pool, &filter, 10).await.unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|e| e.actor == "host:prod" && e.action == "host.images"));
    let recent = halite_deploy::audit::recent(&pool, 10).await.unwrap();
    assert!(!recent.iter().any(|e| e.actor.starts_with("agent") || e.action.starts_with("agent")));
}
