//! Gates and promotion between a chain's stages (E7-S4b): approval by the chain's approver
//! role, the minimum time, a fresh health check, then "Promote vX to <next stage>"; on a
//! later stage, only admins deploy directly, and that's recorded as a bypass.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use halite_auth::totp;
use halite_core::About;
use halite_deploy::accounts::{self, Origin, Role};
use halite_deploy::{AppState, router};
use halite_deploy_proto::{AgentMessage, ServerMessage};
use http_body_util::BodyExt;
use tower::ServiceExt;

mod common;
use common::*;

const ORIGIN: &str = "http://localhost:8080";

struct Web {
    _plane: Plane,
    app: axum::Router,
    pool: sqlx::PgPool,
    state: AppState,
}

/// Agents `qa` and `prod`, both reporting `vclubroom`; projects `app-qa` (v1.3.0 live,
/// deployed successfully) and `app-prod` (v1.2.0 live) in chain `app`; cached versions
/// v1.3.0 and v1.2.0 for both.
async fn web() -> (Web, Peer, Peer) {
    let plane = plane(halite_deploy::hub::HubTiming { silence: Duration::from_mins(2), ..fast() }).await;
    let pool = plane.pool.clone();
    let mut peers = Vec::new();
    for name in ["qa", "prod"] {
        let id = enrol(&plane, name).await;
        let mut peer = connect(&plane, Some(&id)).await;
        peer.hello().await;
        assert!(matches!(peer.recv().await, ServerMessage::Welcome { .. }));
        peers.push(peer);
    }
    let now =
        i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
            .unwrap();
    for (agent, project, live) in [("qa", "app-qa", "v1.3.0"), ("prod", "app-prod", "v1.2.0")] {
        let agent_id = halite_deploy::agents::find(&pool, &agent.parse().unwrap()).await.unwrap().id;
        let id = halite_deploy::projects::add(&pool, project, agent_id, "vclubroom", &[]).await.unwrap();
        sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at, finished_at) VALUES ($1, 'vclubroom', 'deploy', $2, 'earlier', 'succeeded', $2, $3, $3)")
            .bind(agent_id).bind(live).bind(now - 60).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO version_cache (project_id, versions, fetched_at) VALUES ($1, '[\"v1.3.0\",\"v1.2.0\"]', $2)")
            .bind(id).bind(now).execute(&pool).await.unwrap();
    }
    halite_deploy::chains::add(&pool, "app", &["app-qa".into(), "app-prod".into()]).await.unwrap();
    let state = AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), ORIGIN, None)
        .with_hub(plane.hub.clone());
    let prod = peers.pop().unwrap();
    let qa = peers.pop().unwrap();
    (Web { app: router(state.clone()), pool, _plane: plane, state }, qa, prod)
}

/// A signed-in user with this role; returns (cookie, csrf).
async fn user(site: &Web, login: &str, role: Role) -> (String, String) {
    let (cookie, csrf, _) = user_with_secret(site, login, role).await;
    (cookie, csrf)
}

/// [`user`], also returning the authenticator secret.
async fn user_with_secret(site: &Web, login: &str, role: Role) -> (String, String, String) {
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
    (format!("halite={full}"), csrf, secret)
}

async fn get(site: &Web, cookie: &str, uri: &str) -> String {
    let resp = site
        .app
        .clone()
        .oneshot(Request::get(uri).header(header::COOKIE, cookie).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

async fn post(site: &Web, cookie: &str, uri: &str, form: &str) -> (StatusCode, String, Option<String>) {
    let req = Request::post(uri)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.to_owned()))
        .unwrap();
    let resp = site.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let location = resp.headers().get(header::LOCATION).map(|l| l.to_str().unwrap().to_owned());
    let body = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    (status, body, location)
}

/// Answers the next status request with this health and live version.
async fn answer_status(peer: &mut Peer, healthy: bool, live: &str) {
    let ServerMessage::Status { project } = peer.recv().await else { panic!("expected a status request") };
    peer.send(&AgentMessage::StatusReport {
        project,
        live: Some(live.parse().unwrap()),
        previous: None,
        healthy,
        services: [("backend".parse().unwrap(), "healthy".parse().unwrap())].into(),
    })
    .await;
}

async fn audited(pool: &sqlx::PgPool, action: &str) -> Vec<(String, String, String)> {
    halite_deploy::audit::recent(pool, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.action == action)
        .map(|e| (e.actor, e.outcome, e.detail.unwrap_or_default()))
        .collect()
}

#[tokio::test]
async fn a_version_is_approved_then_promoted_once_the_gates_pass() {
    let (w, mut qa, mut prod) = web().await;
    let (deployer, dcsrf) = user(&w, "deployer-one", Role::Deployer).await;
    let (admin, acsrf) = user(&w, "admin-one", Role::Admin).await;

    let page = get(&w, &deployer, "/projects/app-qa").await;
    assert!(page.contains("Promotion to app-prod") && page.contains("Approval by an admin"), "{page}");
    assert!(!page.contains("/projects/app-prod/approve") && !page.contains("/projects/app-prod/promote"));

    // The chain asks for an admin's approval: a deployer's is refused, and audited.
    let form = format!("_csrf={dcsrf}&version=v1.3.0");
    let (status, body, _) = post(&w, &deployer, "/projects/app-prod/approve", &form).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("approved by admins"), "{body}");
    let (status, body, _) = post(&w, &deployer, "/projects/app-prod/promote", &form).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("isn't approved"), "{body}");

    // Only what's live on the stage before can be approved.
    let (status, _, _) =
        post(&w, &admin, "/projects/app-prod/approve", &format!("_csrf={acsrf}&version=v1.2.0")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _, location) =
        post(&w, &admin, "/projects/app-prod/approve", &format!("_csrf={acsrf}&version=v1.3.0")).await;
    assert_eq!((status, location.as_deref()), (StatusCode::SEE_OTHER, Some("/projects/app-qa")));
    assert_eq!(
        audited(&w.pool, "chain.approve")
            .await
            .iter()
            .map(|(a, o, _)| (a.as_str(), o.as_str()))
            .collect::<Vec<_>>(),
        [("admin-one", "ok"), ("admin-one", "denied"), ("deployer-one", "denied")]
    );

    // The minimum time holds it back.
    halite_deploy::chains::set_gates(&w.pool, "app", Role::Admin, 24).await.unwrap();
    let page = get(&w, &deployer, "/projects/app-qa").await;
    assert!(page.contains("Approved by") && page.contains("ready in 23 h"), "{page}");
    assert!(!page.contains("/projects/app-prod/promote"), "no Promote before the time is over");
    let (status, body, _) = post(&w, &deployer, "/projects/app-prod/promote", &form).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("minimum time"), "{body}");

    // Without it, the promotion checks the health afresh: unhealthy is refused.
    halite_deploy::chains::set_gates(&w.pool, "app", Role::Admin, 0).await.unwrap();
    let page = get(&w, &deployer, "/projects/app-qa").await;
    assert!(page.contains("Promote v1.3.0 to app-prod"), "{page}");
    let ((status, body, _), ()) = tokio::join!(
        post(&w, &deployer, "/projects/app-prod/promote", &form),
        answer_status(&mut qa, false, "v1.3.0")
    );
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("unhealthy"), "{body}");

    // Healthy (the 10 s reuse window is skipped by clearing the stored check): promoted.
    sqlx::query("DELETE FROM project_status").execute(&w.pool).await.unwrap();
    let ((status, _, location), ()) = tokio::join!(
        post(&w, &deployer, "/projects/app-prod/promote", &form),
        answer_status(&mut qa, true, "v1.3.0")
    );
    assert_eq!(status, StatusCode::SEE_OTHER);
    let job: i64 = location.unwrap().strip_prefix("/jobs/").unwrap().parse().unwrap();
    match prod.recv().await {
        ServerMessage::Deploy { job_id, version, by, .. } => {
            assert_eq!(
                (i64::try_from(job_id).unwrap(), version.to_string(), by.as_str()),
                (job, "v1.3.0".into(), "deployer-one")
            );
        }
        other => panic!("{other:?}"),
    }
    let promoted = audited(&w.pool, "chain.promote").await;
    assert_eq!(promoted[0].0, "deployer-one");
    assert_eq!(promoted[0].1, "ok");
    assert_eq!(promoted[0].2, format!("v1.3.0 from app-qa: job {job}"));
    assert!(promoted[1..].iter().all(|(_, o, _)| o == "denied"), "{promoted:?}");
}

#[tokio::test]
async fn an_approval_counts_only_after_the_version_last_went_live() {
    let (w, _qa, _prod) = web().await;
    let (admin, csrf) = user(&w, "admin-one", Role::Admin).await;
    let form = format!("_csrf={csrf}&version=v1.3.0");
    let (status, _, _) = post(&w, &admin, "/projects/app-prod/approve", &form).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(get(&w, &admin, "/projects/app-qa").await.contains("Approved by"));

    // QA goes back to v1.2.0 and then to v1.3.0 again, later: the old approval no longer counts.
    let qa: i64 = sqlx::query_scalar("SELECT agent_id FROM projects WHERE name = 'app-qa'")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    let later =
        i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
            .unwrap()
            + 3600;
    for (live, at) in [("v1.2.0", later - 1), ("v1.3.0", later)] {
        sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at, finished_at) VALUES ($1, 'vclubroom', 'deploy', $2, 'earlier', 'succeeded', $2, $3, $3)")
            .bind(qa).bind(live).bind(at).execute(&w.pool).await.unwrap();
    }
    let page = get(&w, &admin, "/projects/app-qa").await;
    assert!(page.contains("Approval by an admin") && page.contains("/projects/app-prod/approve"), "{page}");

    // A failed deploy on QA can't be approved.
    sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at, finished_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.3.0', 'earlier', 'failed', 'v1.3.0', $2, $2)")
        .bind(qa).bind(later + 1).execute(&w.pool).await.unwrap();
    let (status, body, _) = post(&w, &admin, "/projects/app-prod/approve", &form).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("didn't succeed"), "{body}");
}

#[tokio::test]
async fn later_stages_take_promotions_and_admins_may_bypass() {
    let (w, _qa, mut prod) = web().await;
    let (deployer, dcsrf) = user(&w, "deployer-one", Role::Deployer).await;
    let (admin, acsrf) = user(&w, "admin-one", Role::Admin).await;

    let page = get(&w, &deployer, "/projects/app-prod").await;
    assert!(page.contains("Versions arrive here by promotion from"), "{page}");
    assert!(!page.contains(r#"name="version" value="v1.3.0""#), "no direct deploy for deployers");
    let (status, body, _) =
        post(&w, &deployer, "/projects/app-prod/deploy", &format!("_csrf={dcsrf}&version=v1.3.0")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("arrive by promotion from app-qa"), "{body}");

    let page = get(&w, &admin, "/projects/app-prod").await;
    assert!(page.contains("Skip the chain") && page.contains(r#"name="bypass""#), "{page}");
    let (status, _, _) =
        post(&w, &admin, "/projects/app-prod/deploy", &format!("_csrf={acsrf}&version=v1.3.0")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the bypass must be ticked");
    let (status, _, _) =
        post(&w, &admin, "/projects/app-prod/deploy", &format!("_csrf={acsrf}&version=v1.3.0&bypass=1"))
            .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(matches!(prod.recv().await, ServerMessage::Deploy { .. }));
    assert_eq!(
        audited(&w.pool, "chain.bypass").await,
        [("admin-one".into(), "ok".into(), "v1.3.0, not promoted from app-qa (chain app)".into())]
    );

    // The first stage deploys as before.
    let page = get(&w, &deployer, "/projects/app-qa").await;
    assert!(page.contains(r#"name="version" value="v1.2.0""#), "{page}");
}

#[tokio::test]
async fn admins_set_a_chains_gates() {
    let (w, _qa, _prod) = web().await;
    let (admin, csrf) = user(&w, "admin-one", Role::Admin).await;
    let page = get(&w, &admin, "/projects").await;
    assert!(page.contains("approval by an admin, no minimum time") && page.contains("Save gates"), "{page}");

    let (status, _, _) =
        post(&w, &admin, "/chains/app/gates", &format!("_csrf={csrf}&approver=deployer&min_hours=24")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let page = get(&w, &admin, "/projects").await;
    assert!(page.contains("approval by a deployer or admin, 24 h on each stage first"), "{page}");
    assert_eq!(audited(&w.pool, "chain.gates").await[0].2, "approver deployer, minimum 24 h");

    for bad in ["approver=viewer&min_hours=0", "approver=admin&min_hours=721", "approver=admin&min_hours=x"] {
        let (status, body, _) = post(&w, &admin, "/chains/app/gates", &format!("_csrf={csrf}&{bad}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: shown again with the error");
        assert!(body.contains("role=\"alert\""), "{bad}: {body}");
    }
    let (deployer, dcsrf) = user(&w, "deployer-one", Role::Deployer).await;
    let (status, _, _) =
        post(&w, &deployer, "/chains/app/gates", &format!("_csrf={dcsrf}&approver=deployer&min_hours=0"))
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn skipping_the_gates_needs_a_recent_second_factor() {
    let (w, _qa, mut prod) = web().await;
    let (admin, csrf, secret) = user_with_secret(&w, "admin-one", Role::Admin).await;
    sqlx::query("UPDATE sessions SET confirmed_at = confirmed_at - 3600").execute(&w.pool).await.unwrap();
    let page = get(&w, &admin, "/projects/app-prod").await;
    assert!(page.contains(r#"name="code""#), "an old confirmation asks for a code: {page}");

    let form = format!("_csrf={csrf}&version=v1.3.0&bypass=1");
    let (status, body, _) = post(&w, &admin, "/projects/app-prod/deploy", &form).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("second factor again"), "{body}");
    let (status, _, _) = post(&w, &admin, "/projects/app-prod/deploy", &format!("{form}&code=000000")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a wrong code");
    assert_eq!(audited(&w.pool, "chain.bypass").await, Vec::new());

    let step =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), step + 1));
    let (status, _, _) = post(&w, &admin, "/projects/app-prod/deploy", &format!("{form}&code={code}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(matches!(prod.recv().await, ServerMessage::Deploy { .. }));
    assert_eq!(audited(&w.pool, "chain.bypass").await.len(), 1);
    let page = get(&w, &admin, "/projects/app-prod").await;
    assert!(!page.contains(r#"name="code""#), "confirmed for a few minutes now");
}

#[tokio::test]
async fn an_auto_promoting_chain_promotes_by_itself_but_never_a_major_version() {
    let (w, mut qa, mut prod) = web().await;
    let (admin, csrf, secret) = user_with_secret(&w, "admin-one", Role::Admin).await;

    // Turning it on needs a recent second factor.
    sqlx::query("UPDATE sessions SET confirmed_at = confirmed_at - 3600").execute(&w.pool).await.unwrap();
    let page = get(&w, &admin, "/projects").await;
    assert!(page.contains("Turn on auto-promote") && page.contains(r#"name="code""#), "{page}");
    let (status, _, _) = post(&w, &admin, "/chains/app/auto-promote", &format!("_csrf={csrf}&on=1")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(halite_deploy::auto_promote::tick(&w.state).await, 0, "still off");
    let step =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), step + 1));
    let (status, _, _) =
        post(&w, &admin, "/chains/app/auto-promote", &format!("_csrf={csrf}&on=1&code={code}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let page = get(&w, &admin, "/projects").await;
    assert!(page.contains("promotes automatically") && page.contains("Turn off auto-promote"), "{page}");
    let card = get(&w, &admin, "/projects/app-qa").await;
    assert!(card.contains("No approval needed: this chain promotes automatically"), "{card}");

    // No approval: the next look promotes v1.3.0, as auto-promote, after a fresh health check.
    let (started, ()) =
        tokio::join!(halite_deploy::auto_promote::tick(&w.state), answer_status(&mut qa, true, "v1.3.0"));
    assert_eq!(started, 1);
    match prod.recv().await {
        ServerMessage::Deploy { version, by, major, .. } => {
            assert_eq!((version.to_string(), by.as_str(), major), ("v1.3.0".into(), "auto-promote", false));
        }
        other => panic!("{other:?}"),
    }
    let promoted = audited(&w.pool, "chain.promote").await;
    assert_eq!(promoted[0].0, "auto-promote");
    assert!(promoted[0].2.ends_with("(automatic)"), "{promoted:?}");
    // One attempt per arrival: it isn't started again, even once the job has ended.
    sqlx::query(
        "UPDATE jobs SET state = 'failed', live = 'v1.2.0', finished_at = created_at WHERE requested_by = 'auto-promote'",
    )
    .execute(&w.pool)
    .await
    .unwrap();
    assert_eq!(halite_deploy::auto_promote::tick(&w.state).await, 0);

    // Another major version waits for a person, and that's recorded once.
    let qa_agent: i64 = sqlx::query_scalar("SELECT agent_id FROM projects WHERE name = 'app-qa'")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    let now =
        i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
            .unwrap();
    sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at, finished_at) VALUES ($1, 'vclubroom', 'deploy', 'v2.0.0', 'earlier', 'succeeded', 'v2.0.0', $2, $2)")
        .bind(qa_agent).bind(now - 1).execute(&w.pool).await.unwrap();
    assert_eq!(halite_deploy::auto_promote::tick(&w.state).await, 0);
    assert_eq!(halite_deploy::auto_promote::tick(&w.state).await, 0);
    let majors: Vec<_> = audited(&w.pool, "chain.promote")
        .await
        .into_iter()
        .filter(|(_, _, d)| d.contains("a person promotes it"))
        .collect();
    assert_eq!(majors.len(), 1, "{majors:?}");

    // With no release live on the next stage, a person promotes the first one too.
    let prod_agent: i64 = sqlx::query_scalar("SELECT agent_id FROM projects WHERE name = 'app-prod'")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at, finished_at) VALUES ($1, 'vclubroom', 'deploy', 'main', 'earlier', 'succeeded', 'main@abc1234', $2, $2)")
        .bind(prod_agent).bind(now - 1).execute(&w.pool).await.unwrap();
    let (started, asked) = tokio::join!(
        halite_deploy::auto_promote::tick(&w.state),
        tokio::time::timeout(Duration::from_millis(500), qa.recv())
    );
    assert_eq!(started, 0);
    assert!(!matches!(asked, Ok(ServerMessage::Status { .. })), "not even a health check: {asked:?}");
    // (Its refusal folds into the earlier one: the audit log records a repeated denial for
    // the same actor and target at most once a minute.)
    let automatic: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE requested_by = 'auto-promote'")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(automatic, 1, "only the v1.3.0 promotion");

    let (status, _, _) = post(&w, &admin, "/chains/app/auto-promote", &format!("_csrf={csrf}&on=0")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let toggles: Vec<String> = audited(&w.pool, "chain.auto_promote")
        .await
        .into_iter()
        .map(|(_, o, d)| format!("{o} {d}"))
        .collect();
    assert_eq!(toggles, ["ok off", "ok on", "denied on: no recent second factor"]);
}

/// Answers the next job this agent gets with success (and, for an export, this report).
async fn finish_next_job(peer: &mut Peer, export: Option<(&str, bool)>) -> ServerMessage {
    let m = loop {
        match peer.recv().await {
            ServerMessage::Ping {} => peer.send(&AgentMessage::Pong {}).await,
            other => break other,
        }
    };
    let job_id = match &m {
        ServerMessage::Deploy { job_id, .. }
        | ServerMessage::ExportData { job_id, .. }
        | ServerMessage::ImportData { job_id, .. } => *job_id,
        other => panic!("expected a job, got {other:?}"),
    };
    // A deploy leaves its version live, as a real agent's status check would say.
    let live = match &m {
        ServerMessage::Deploy { version, .. } => Some(version.to_string().parse().unwrap()),
        _ => None,
    };
    peer.send(&AgentMessage::JobResult {
        job_id,
        outcome: halite_deploy_proto::Outcome::Succeeded,
        live,
        previous: None,
        duration_ms: 10,
        message: None,
        export: export
            .map(|(r, scrubbed)| halite_deploy_proto::DataExport { reference: r.parse().unwrap(), scrubbed }),
    })
    .await;
    m
}

async fn refresh_state(pool: &sqlx::PgPool) -> (String, Option<String>) {
    for _ in 0..100 {
        let r: (String, Option<String>) =
            sqlx::query_as("SELECT state, message FROM refreshes ORDER BY id DESC LIMIT 1")
                .fetch_one(pool)
                .await
                .unwrap();
        if r.0 != "running" {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the refresh didn't end");
}

#[tokio::test]
async fn admins_refresh_qa_from_production_through_the_scripts() {
    let (w, mut qa, mut prod) = web().await;
    let (admin, csrf) = user(&w, "admin-one", Role::Admin).await;
    assert!(!get(&w, &admin, "/projects/app-qa").await.contains("Refresh from app-prod"), "off by default");

    let (status, _, _) =
        post(&w, &admin, "/chains/app/data", &format!("_csrf={csrf}&copy=1&unscrubbed=0")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let page = get(&w, &admin, "/projects/app-qa").await;
    assert!(
        page.contains("Refresh from app-prod") && page.contains("scrubbed of personal data by app-prod"),
        "{page}"
    );
    assert!(get(&w, &admin, "/projects").await.contains("copies data"));

    // Both projects must take data refreshes.
    let (status, body, _) = post(&w, &admin, "/projects/app-qa/data-refresh", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("doesn't take data refreshes"), "{body}");
    sqlx::query("UPDATE agents SET refresh_data = '[\"vclubroom\"]'").execute(&w.pool).await.unwrap();

    // QA gets production's version first, then production exports and QA imports.
    let (status, _, location) =
        post(&w, &admin, "/projects/app-qa/data-refresh", &format!("_csrf={csrf}")).await;
    assert_eq!((status, location.as_deref()), (StatusCode::SEE_OTHER, Some("/projects/app-qa")));
    match finish_next_job(&mut qa, None).await {
        ServerMessage::Deploy { version, by, .. } => {
            assert_eq!((version.to_string(), by.as_str()), ("v1.2.0".into(), "admin-one"));
        }
        other => panic!("{other:?}"),
    }
    match finish_next_job(&mut prod, Some(("s3://bucket/app/1.dump", true))).await {
        ServerMessage::ExportData { unscrubbed, .. } => assert!(!unscrubbed),
        other => panic!("{other:?}"),
    }
    match finish_next_job(&mut qa, None).await {
        ServerMessage::ImportData { reference, .. } => {
            assert_eq!(reference.as_str(), "s3://bucket/app/1.dump");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(refresh_state(&w.pool).await, ("succeeded".into(), None));
    let page = get(&w, &admin, "/projects/app-qa").await;
    assert!(page.contains("Last refreshed by admin-one") && page.contains("Import:"), "{page}");
    let audit: Vec<String> =
        audited(&w.pool, "chain.refresh").await.into_iter().map(|(_, o, d)| format!("{o} {d}")).collect();
    assert!(audit[0].starts_with("ok refresh") && audit[0].ends_with("finished"), "{audit:?}");

    // An export that reports an unscrubbed copy, on a chain that doesn't allow one, isn't imported.
    let (status, _, _) = post(&w, &admin, "/projects/app-qa/data-refresh", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let _ = finish_next_job(&mut prod, Some(("s3://bucket/app/2.dump", false))).await;
    let (state, message) = refresh_state(&w.pool).await;
    assert_eq!(state, "failed");
    assert!(message.unwrap().contains("isn't scrubbed"));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), qa.recv())
            .await
            .map_or(true, |m| !matches!(m, ServerMessage::ImportData { .. })),
        "nothing imported"
    );

    // Unscrubbed copies need their own setting; with it, the export is asked to allow one.
    let (status, _, _) =
        post(&w, &admin, "/chains/app/data", &format!("_csrf={csrf}&copy=1&unscrubbed=1")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(get(&w, &admin, "/projects").await.contains("unscrubbed data copies"));
    let (status, _, _) = post(&w, &admin, "/projects/app-qa/data-refresh", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    match finish_next_job(&mut prod, Some(("s3://bucket/app/3.dump", false))).await {
        ServerMessage::ExportData { unscrubbed, .. } => assert!(unscrubbed),
        other => panic!("{other:?}"),
    }
    let _ = finish_next_job(&mut qa, None).await;
    assert_eq!(refresh_state(&w.pool).await.0, "succeeded");
}

#[tokio::test]
async fn refreshing_needs_an_admin_with_a_recent_second_factor() {
    let (w, _qa, _prod) = web().await;
    let (admin, csrf) = user(&w, "admin-one", Role::Admin).await;
    let (deployer, dcsrf) = user(&w, "deployer-one", Role::Deployer).await;
    sqlx::query("UPDATE agents SET refresh_data = '[\"vclubroom\"]'").execute(&w.pool).await.unwrap();
    sqlx::query("UPDATE sessions SET confirmed_at = confirmed_at - 3600").execute(&w.pool).await.unwrap();

    let (status, _, _) =
        post(&w, &admin, "/chains/app/data", &format!("_csrf={csrf}&copy=1&unscrubbed=0")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "allowing copies needs the second factor");
    halite_deploy::chains::set_data(&w.pool, "app", true, false).await.unwrap();
    let (status, _, _) =
        post(&w, &deployer, "/projects/app-qa/data-refresh", &format!("_csrf={dcsrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "deployers can't");
    let (status, body, _) = post(&w, &admin, "/projects/app-qa/data-refresh", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("second factor again"), "{body}");
    let (status, _, _) =
        post(&w, &admin, "/projects/app-prod/data-refresh", &format!("_csrf={csrf}&code=000000")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a wrong code");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM refreshes").fetch_one(&w.pool).await.unwrap();
    assert_eq!(n, 0);
}
