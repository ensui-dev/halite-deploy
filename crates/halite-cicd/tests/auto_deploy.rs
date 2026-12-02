//! Auto-deploy to a chain's first stage (E7-S3): a signed registry webhook reporting a new
//! version deploys it to the first stage only, as `auto-deploy`; never to later stages,
//! never a new major version.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::routing::get as route_get;
use halite_cicd::{AppState, router};
use halite_cicd_proto::ServerMessage;
use halite_core::About;
use tower::ServiceExt;

mod common;
use common::*;

type Tags = Arc<Mutex<Vec<String>>>;

/// A registry without authentication whose every repository has the tags in `tags`.
async fn registry(tags: Tags) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route(
            "/v2/{*repo}",
            route_get(|State(t): State<Tags>| async move {
                let tags = t.lock().unwrap().clone();
                axum::Json(serde_json::json!({ "name": "team/app", "tags": tags }))
            }),
        )
        .with_state(tags);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn signed_hook(project: &str, secret: &str) -> Request<Body> {
    let body = br#"{"action":"published"}"#;
    let tag = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes()), body);
    Request::post(format!("/hooks/registry/{project}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forgejo-signature", halite_auth::token::hex(tag.as_ref()))
        .body(Body::from(&body[..]))
        .unwrap()
}

async fn audited(pool: &sqlx::PgPool, action: &str, target: &str) -> Vec<(String, String)> {
    halite_cicd::audit::recent(pool, 50)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.action == action && e.target.as_deref() == Some(target))
        .map(|e| (e.outcome, e.detail.unwrap_or_default()))
        .collect()
}

async fn eventually_audited(
    pool: &sqlx::PgPool,
    action: &str,
    target: &str,
    n: usize,
) -> Vec<(String, String)> {
    for _ in 0..100 {
        let found = audited(pool, action, target).await;
        if found.len() >= n {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("no {action} for {target} in the audit log");
}

#[tokio::test]
async fn a_new_version_deploys_itself_to_the_first_stage_only() {
    let plane = plane(halite_cicd::hub::HubTiming { silence: Duration::from_mins(2), ..fast() }).await;
    let pool = plane.pool.clone();
    let id = enrol(&plane, "qa").await;
    let mut qa_agent = connect(&plane, Some(&id)).await;
    qa_agent.hello().await; // reports "vclubroom"
    assert!(matches!(qa_agent.recv().await, ServerMessage::Welcome { .. }));
    let qa = halite_cicd::agents::find(&pool, &"qa".parse().unwrap()).await.unwrap().id;
    halite_cicd::agents::add(&pool, &"prod".parse().unwrap()).await.unwrap();
    let prod = halite_cicd::agents::find(&pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_cicd::agents::connected(&pool, prod, "203.0.113.5:4000", "0.1.0", &["vclubroom".parse().unwrap()])
        .await
        .unwrap();

    let tags: Tags = Arc::new(Mutex::new(vec!["v1.2.0".into()]));
    let image = vec![format!("{}/team/app", registry(tags.clone()).await)];
    let qa_project =
        halite_cicd::projects::add(&pool, "vclubroom-qa", qa, "vclubroom", &image).await.unwrap();
    let prod_project =
        halite_cicd::projects::add(&pool, "vclubroom-prod", prod, "vclubroom", &image).await.unwrap();
    for agent in [qa, prod] {
        sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.2.0', 'earlier', 'succeeded', 'v1.2.0', 1)")
            .bind(agent).execute(&pool).await.unwrap();
    }
    halite_cicd::chains::add(&pool, "vclubroom", &["vclubroom-qa".into(), "vclubroom-prod".into()])
        .await
        .unwrap();

    let keys = Arc::new(halite_cicd::secrets::Sealer::load_or_create(&plane.data).unwrap());
    let state =
        AppState::new(pool.clone(), About::new("halite-cicd", "0.1.0"), "http://localhost:8080", None)
            .with_hub(plane.hub.clone())
            .with_keys(keys.clone());
    let app = router(state);
    let qa_secret = halite_cicd::versions::new_webhook_secret(&pool, &keys, qa_project).await.unwrap();
    let prod_secret = halite_cicd::versions::new_webhook_secret(&pool, &keys, prod_project).await.unwrap();

    // The first read gives "before"; nothing is deployed from it.
    let hook = app.clone().oneshot(signed_hook("vclubroom-qa", &qa_secret)).await.unwrap();
    assert_eq!(hook.status(), StatusCode::ACCEPTED);
    for _ in 0..100 {
        if halite_cicd::versions::known(&pool, qa_project).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(halite_cicd::versions::known(&pool, qa_project).await.unwrap().len(), 1);

    // A new release: the webhook deploys it to QA, as auto-deploy.
    tags.lock().unwrap().push("v1.3.0".into());
    let hook = app.clone().oneshot(signed_hook("vclubroom-qa", &qa_secret)).await.unwrap();
    assert_eq!(hook.status(), StatusCode::ACCEPTED);
    match qa_agent.recv().await {
        ServerMessage::Deploy { version, by, major, project, .. } => {
            assert_eq!(
                (version.to_string(), by.as_str(), major, project.as_str()),
                ("v1.3.0".into(), "auto-deploy", false, "vclubroom")
            );
        }
        other => panic!("{other:?}"),
    }
    let done = eventually_audited(&pool, "chain.auto_deploy", "vclubroom-qa", 1).await;
    assert!(done[0].0 == "ok" && done[0].1.starts_with("v1.3.0, new in the registry: job "), "{done:?}");

    // A new major version waits for a person.
    tags.lock().unwrap().push("v2.0.0".into());
    app.clone().oneshot(signed_hook("vclubroom-qa", &qa_secret)).await.unwrap();
    let skipped = eventually_audited(&pool, "chain.auto_deploy", "vclubroom-qa", 2).await;
    assert!(
        skipped
            .iter()
            .any(|(o, d)| o == "denied"
                && d.starts_with("v2.0.0 is another major version than the live v1.2.0")),
        "{skipped:?}"
    );

    // The last stage (production) only refreshes its list.
    tags.lock().unwrap().push("v1.4.0".into());
    app.clone().oneshot(signed_hook("vclubroom-prod", &prod_secret)).await.unwrap();
    for _ in 0..100 {
        if halite_cicd::versions::known(&pool, prod_project).await.is_some_and(|v| v.len() == 4) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        halite_cicd::versions::known(&pool, prod_project).await.unwrap().len(),
        4,
        "prod's list was read"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        audited(&pool, "chain.auto_deploy", "vclubroom-prod").await,
        vec![],
        "never auto-deploys to prod"
    );
    let prod_jobs: (i64,) = sqlx::query_as("SELECT count(*) FROM jobs WHERE agent_id = $1")
        .bind(prod)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(prod_jobs.0, 1, "only the job from before");

    let taken = halite_cicd::accounts::add(&pool, "auto-deploy", halite_cicd::accounts::Role::Admin).await;
    assert!(matches!(taken, Err(halite_cicd::accounts::AccountError::Reserved(_))), "{taken:?}");
}

#[test]
fn the_auto_deploy_login_is_reserved() {
    assert!(halite_cicd::accounts::RESERVED_LOGINS.contains(&halite_cicd::auto_deploy::ACTOR));
}
