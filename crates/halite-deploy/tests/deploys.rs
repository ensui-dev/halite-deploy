//! Deploying and rolling back from the dashboard, and the live job page, with a raw
//! host connected over real mutual TLS.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use halite_auth::totp;
use halite_core::About;
use halite_deploy::accounts::{self, Origin, Role};
use halite_deploy::jobs;
use halite_deploy::{AppState, router};
use halite_deploy_proto::{HostMessage, LogLine, Outcome, ServerMessage, Stream};
use http_body_util::BodyExt;
use tower::ServiceExt;

mod common;
use common::*;

const ORIGIN: &str = "http://localhost:8080";

struct Web {
    plane: Plane,
    app: axum::Router,
    pool: sqlx::PgPool,
}

/// A control plane with a connected host `prod` reporting `vclubroom`, the project
/// `vclubroom` with v1.2.0 live, and cached versions v2.0.0, v1.3.0, v1.2.0.
async fn web() -> (Web, Peer, i64) {
    // The raw host here never answers pings: allow a long silence, or under load (slow
    // password hashing while creating users) the hub drops it before the test acts.
    let plane = plane(halite_deploy::hub::HubTiming { silence: Duration::from_mins(2), ..fast() }).await;
    let id = enrol(&plane, "prod").await;
    let mut peer = connect(&plane, Some(&id)).await;
    peer.hello().await;
    assert!(matches!(peer.recv().await, ServerMessage::Welcome { .. }));
    let pool = plane.pool.clone();
    let host_id = halite_deploy::hosts::find(&pool, &"prod".parse().unwrap()).await.unwrap().id;
    let project = halite_deploy::projects::add(&pool, "vclubroom", host_id, "vclubroom", &[]).await.unwrap();
    sqlx::query("INSERT INTO jobs (host_id, project, action, version, requested_by, state, live, created_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.2.0', 'earlier', 'succeeded', 'v1.2.0', 1)")
        .bind(host_id).execute(&pool).await.unwrap();
    let now =
        i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
            .unwrap();
    sqlx::query("INSERT INTO version_cache (project_id, versions, fetched_at) VALUES ($1, '[\"v2.0.0\",\"v1.3.0\",\"v1.2.0\",\"v0.9.0\"]', $2)")
        .bind(project).bind(now).execute(&pool).await.unwrap();
    let state = AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), ORIGIN, None)
        .with_hub(plane.hub.clone());
    (Web { app: router(state), pool, plane }, peer, host_id)
}

/// A signed-in user with this role; returns (cookie, csrf).
async fn user(site: &Web, login: &str, role: Role) -> (String, String) {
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

async fn get(site: &Web, cookie: &str, uri: &str) -> (StatusCode, String) {
    let resp = site
        .app
        .clone()
        .oneshot(Request::get(uri).header(header::COOKIE, cookie).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    (status, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
}

async fn post(site: &Web, cookie: &str, uri: &str, form: &str) -> (StatusCode, String) {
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

fn job_id(location: &str) -> i64 {
    location.strip_prefix("/jobs/").unwrap().parse().unwrap()
}

async fn post_raw(w: &Web, cookie: &str, uri: &str, form: &str) -> axum::response::Response {
    let req = Request::post(uri)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.to_owned()))
        .unwrap();
    w.app.clone().oneshot(req).await.unwrap()
}

#[tokio::test]
async fn deployers_deploy_a_listed_release_and_the_host_gets_it() {
    let (w, mut peer, _) = web().await;
    let (cookie, csrf) = user(&w, "deployer-one", Role::Deployer).await;
    let (_, page) = get(&w, &cookie, "/projects/vclubroom").await;
    assert!(page.contains(r#"name="version" value="v1.3.0""#), "{page}");
    assert!(!page.contains(r#"name="version" value="v1.2.0""#), "no deploy button for the live version");
    assert_eq!(
        page.matches("its review is done").count(),
        2,
        "v2.0.0 and v0.9.0 (another major either way) ask for the confirmation"
    );
    assert!(page.contains("Roll back"));

    for (form, status, text) in [
        (format!("_csrf={csrf}&version=v2.0.0"), StatusCode::BAD_REQUEST, "another major version"),
        (format!("_csrf={csrf}&version=v0.9.0"), StatusCode::BAD_REQUEST, "another major version"),
        (format!("_csrf={csrf}&version=v9.9.9"), StatusCode::BAD_REQUEST, "isn't in every image"),
        (format!("_csrf={csrf}&version=latest"), StatusCode::BAD_REQUEST, "isn't a release"),
        ("_csrf=wrong&version=v1.3.0".to_owned(), StatusCode::FORBIDDEN, "security token"),
    ] {
        let (got, body) = post(&w, &cookie, "/projects/vclubroom/deploy", &form).await;
        assert_eq!(got, status, "{form}");
        assert!(body.contains(text), "{text}: {body}");
    }

    let resp =
        post_raw(&w, &cookie, "/projects/vclubroom/deploy", &format!("_csrf={csrf}&version=v2.0.0&major=1"))
            .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let job = job_id(resp.headers()[header::LOCATION].to_str().unwrap());
    match peer.recv().await {
        ServerMessage::Deploy { job_id, version, by, major, .. } => {
            assert_eq!(
                (i64::try_from(job_id).unwrap(), version.to_string(), by.as_str(), major),
                (job, "v2.0.0".into(), "deployer-one", true)
            );
        }
        other => panic!("{other:?}"),
    }
    let (_, page) = get(&w, &cookie, "/projects/vclubroom").await;
    assert!(page.contains("A job is still running") && page.contains(&format!("/jobs/{job}")));
    assert!(!page.contains(r#"name="version""#) && !page.contains("Roll back"), "no new jobs while one runs");
    let (status, _) =
        post(&w, &cookie, "/projects/vclubroom/deploy", &format!("_csrf={csrf}&version=v1.3.0")).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (viewer, vcsrf) = user(&w, "viewer-one", Role::Viewer).await;
    let (status, _) = post(&w, &viewer, "/projects/vclubroom/rollback", &format!("_csrf={vcsrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, page) = get(&w, &viewer, "/projects/vclubroom").await;
    assert!(!page.contains("Deploy</button>"));
}

#[tokio::test]
async fn the_job_page_streams_output_and_closes_when_the_job_ends() {
    let (w, mut peer, _) = web().await;
    let (cookie, csrf) = user(&w, "deployer-one", Role::Deployer).await;
    let resp = post_raw(&w, &cookie, "/projects/vclubroom/rollback", &format!("_csrf={csrf}")).await;
    let job = job_id(resp.headers()[header::LOCATION].to_str().unwrap());
    let ServerMessage::Rollback { job_id: wire, .. } = peer.recv().await else {
        panic!("expected a rollback")
    };

    let (_, page) = get(&w, &cookie, &format!("/jobs/{job}")).await;
    assert!(
        page.contains(&format!(r#"sse-connect="/jobs/{job}/events?after=0""#)) && page.contains("Rollback")
    );
    assert!(
        page.contains(r#"id="job-state" sse-swap="state" hx-swap="innerHTML""#),
        "state events replace the summary inside, so the element keeps listening"
    );
    let events = w
        .app
        .clone()
        .oneshot(
            Request::get(format!("/jobs/{job}/events?after=0"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(events.status(), StatusCode::OK);
    let mut body = events.into_body();

    peer.send(&HostMessage::JobLog {
        job_id: wire,
        seq: 1,
        stream: Stream::Stdout,
        line: LogLine::truncate("<pulling> images"),
    })
    .await;
    peer.send(&HostMessage::JobLog {
        job_id: wire,
        seq: 2,
        stream: Stream::Stderr,
        line: LogLine::truncate("a warning"),
    })
    .await;
    peer.send(&HostMessage::JobResult {
        job_id: wire,
        outcome: Outcome::Succeeded,
        live: Some("v1.1.0".parse().unwrap()),
        previous: Some("v1.2.0".parse().unwrap()),
        duration_ms: 2500,
        message: None,
        export: None,
    })
    .await;

    let mut text = String::new();
    let all = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.unwrap().into_data() {
                text.push_str(std::str::from_utf8(&data).unwrap());
            }
        }
    })
    .await;
    assert!(all.is_ok(), "the stream ends after `done`: {text}");
    assert!(
        text.contains("event: line") && text.contains("&lt;pulling&gt; images"),
        "output escaped: {text}"
    );
    assert!(text.contains(r#"class="l err""#) && text.contains("a warning"));
    let done = text.split("event: done").nth(1).expect("a done event");
    assert!(done.contains("Succeeded") && done.contains("v1.1.0") && done.contains("Took 3 s."), "{done}");
    assert!(!done.contains("sse-connect"), "the finished region no longer listens");

    let (_, page) = get(&w, &cookie, &format!("/jobs/{job}")).await;
    assert!(!page.contains("sse-connect") && page.contains("a warning"));
    let (status, _) = get(&w, "halite=nope", &format!("/jobs/{job}/events")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn admins_abandon_lost_jobs_only() {
    let (w, mut peer, host_id) = web().await;
    let (admin, csrf) = user(&w, "admin-one", Role::Admin).await;
    let resp =
        post_raw(&w, &admin, "/projects/vclubroom/deploy", &format!("_csrf={csrf}&version=v1.3.0")).await;
    let job = job_id(resp.headers()[header::LOCATION].to_str().unwrap());
    let _ = peer.recv().await;
    let (status, _) = post(&w, &admin, &format!("/jobs/{job}/abandon"), &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::CONFLICT, "a job that isn't lost can't be abandoned");

    drop(peer);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while jobs::get(&w.pool, job).await.unwrap().unwrap().state != "lost" {
        assert!(tokio::time::Instant::now() < deadline, "job never marked lost");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, page) = get(&w, &admin, &format!("/jobs/{job}")).await;
    assert!(page.contains("disconnected during the job") && page.contains("Abandon"));
    let (deployer, dcsrf) = user(&w, "deployer-one", Role::Deployer).await;
    let (status, _) = post(&w, &deployer, &format!("/jobs/{job}/abandon"), &format!("_csrf={dcsrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = post(&w, &admin, &format!("/jobs/{job}/abandon"), &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let row = jobs::get(&w.pool, job).await.unwrap().unwrap();
    assert_eq!((row.state.as_str(), row.abandoned_by.as_deref()), ("broken", Some("admin-one")));
    assert!(
        jobs::active(&w.pool, host_id, "vclubroom").await.unwrap().is_none(),
        "the project is free again"
    );
    let (_, page) = get(&w, &admin, &format!("/jobs/{job}")).await;
    assert!(page.contains("abandoned") && page.contains("Abandoned by admin-one"));
    let audited = halite_deploy::audit::recent(&w.pool, 10).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "job.abandon" && e.actor == "admin-one"));
    let _ = &w.plane;
}

#[tokio::test]
async fn deployers_check_a_projects_health_from_its_page() {
    let (w, mut peer, _) = web().await;
    let (cookie, csrf) = user(&w, "deployer-one", Role::Deployer).await;
    let (_, page) = get(&w, &cookie, "/projects/vclubroom").await;
    assert!(page.contains("Not checked yet") && page.contains("/projects/vclubroom/status"), "{page}");

    let (viewer, vcsrf) = user(&w, "viewer-one", Role::Viewer).await;
    let (status, _) = post(&w, &viewer, "/projects/vclubroom/status", &format!("_csrf={vcsrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, page) = get(&w, &viewer, "/projects/vclubroom").await;
    assert!(!page.contains("/projects/vclubroom/status"), "viewers see the card without the button");

    let form = format!("_csrf={csrf}");
    let host = async {
        let ServerMessage::Status { project } = peer.recv().await else {
            panic!("expected a status request")
        };
        peer.send(&HostMessage::StatusReport {
            project,
            live: Some("v1.2.0".parse().unwrap()),
            previous: None,
            healthy: true,
            services: [("backend".parse().unwrap(), "healthy".parse().unwrap())].into(),
        })
        .await;
    };
    let (resp, ()) = tokio::join!(post_raw(&w, &cookie, "/projects/vclubroom/status", &form), host);
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let (_, page) = get(&w, &cookie, "/projects/vclubroom").await;
    assert!(page.contains(">Healthy<") && page.contains("backend") && page.contains("Checked "), "{page}");

    // A deploy that finished after the check: the check no longer says what's live.
    sqlx::query("INSERT INTO jobs (host_id, project, action, version, requested_by, state, live, created_at, finished_at) SELECT host_id, project, 'deploy', 'v1.3.0', 'later', 'succeeded', 'v1.3.0', 2, extract(epoch from now())::bigint + 60 FROM jobs LIMIT 1")
        .execute(&w.pool)
        .await
        .unwrap();
    let (_, page) = get(&w, &cookie, "/projects/vclubroom").await;
    assert!(page.contains("Live: <code>v1.3.0</code>"), "the project card: {page}");
    assert!(page.contains(", before <code>v1.3.0</code> was deployed."), "{page}");
    assert!(
        !page.contains(">Healthy<") && !page.contains("Live: <code>v1.2.0</code>"),
        "no stale health or live version: {page}"
    );
    assert!(page.contains(">Succeeded<"), "pattern 6's words: {page}");
}

#[tokio::test]
async fn with_no_reported_version_the_card_says_what_the_health_check_found() {
    let (w, _peer, _) = web().await;
    let (cookie, _) = user(&w, "viewer-one", Role::Viewer).await;
    sqlx::query("UPDATE jobs SET live = NULL, finished_at = 10").execute(&w.pool).await.unwrap();
    sqlx::query("INSERT INTO project_status (project_id, checked_at, healthy, live) SELECT id, 20, true, 'v0.2.0' FROM projects")
        .execute(&w.pool)
        .await
        .unwrap();
    let (_, page) = get(&w, &cookie, "/projects/vclubroom").await;
    assert!(page.contains("Live: <code>v0.2.0</code> (from the health check "), "{page}");

    sqlx::query("UPDATE project_status SET checked_at = 5").execute(&w.pool).await.unwrap();
    let (_, page) = get(&w, &cookie, "/projects/vclubroom").await;
    assert!(
        page.contains("Live: <code>unknown</code>"),
        "a check older than the last job isn't used: {page}"
    );
}
