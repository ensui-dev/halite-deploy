//! Auto-deploy to a chain's first stage (E7-S3): a signed registry webhook reporting a new
//! version deploys it to the first stage only, as `auto-deploy`; never to later stages,
//! never a new major version.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::routing::get as route_get;
use halite_core::About;
use halite_deploy::{AppState, router};
use halite_deploy_proto::ServerMessage;
use tower::ServiceExt;

mod common;
use common::*;

type Tags = Arc<Mutex<Vec<String>>>;

/// A registry without authentication whose every repository has the tags in `tags`.
async fn registry(tags: Tags) -> String {
    slow_registry(tags, Arc::default(), Duration::ZERO).await
}

/// [`registry`], counting tag reads in `reads` and taking `delay` over each.
async fn slow_registry(tags: Tags, reads: Arc<std::sync::atomic::AtomicUsize>, delay: Duration) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route(
            "/v2/{*repo}",
            route_get(move |State(t): State<Tags>| async move {
                reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(delay).await;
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
    halite_deploy::audit::recent(pool, 50)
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
    let plane = plane(halite_deploy::hub::HubTiming { silence: Duration::from_mins(2), ..fast() }).await;
    let pool = plane.pool.clone();
    let id = enrol(&plane, "qa").await;
    let mut qa_agent = connect(&plane, Some(&id)).await;
    qa_agent.hello().await; // reports "vclubroom"
    assert!(matches!(qa_agent.recv().await, ServerMessage::Welcome { .. }));
    let qa = halite_deploy::agents::find(&pool, &"qa".parse().unwrap()).await.unwrap().id;
    halite_deploy::agents::add(&pool, &"prod".parse().unwrap()).await.unwrap();
    let prod = halite_deploy::agents::find(&pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::agents::connected(
        &pool,
        prod,
        "203.0.113.5:4000",
        "0.1.0",
        &["vclubroom".parse().unwrap()],
    )
    .await
    .unwrap();

    let tags: Tags = Arc::new(Mutex::new(vec!["v1.2.0".into()]));
    let image = vec![format!("{}/team/app", registry(tags.clone()).await)];
    let qa_project =
        halite_deploy::projects::add(&pool, "vclubroom-qa", qa, "vclubroom", &image).await.unwrap();
    let prod_project =
        halite_deploy::projects::add(&pool, "vclubroom-prod", prod, "vclubroom", &image).await.unwrap();
    for agent in [qa, prod] {
        sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.2.0', 'earlier', 'succeeded', 'v1.2.0', 1)")
            .bind(agent).execute(&pool).await.unwrap();
    }
    halite_deploy::chains::add(&pool, "vclubroom", &["vclubroom-qa".into(), "vclubroom-prod".into()])
        .await
        .unwrap();

    let keys = Arc::new(halite_deploy::secrets::Sealer::load_or_create(&plane.data).unwrap());
    let state =
        AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), "http://localhost:8080", None)
            .with_hub(plane.hub.clone())
            .with_keys(keys.clone());
    let app = router(state);
    let qa_secret = halite_deploy::versions::new_webhook_secret(&pool, &keys, qa_project).await.unwrap();
    let prod_secret = halite_deploy::versions::new_webhook_secret(&pool, &keys, prod_project).await.unwrap();

    // The first read gives "before"; nothing is deployed from it.
    let hook = app.clone().oneshot(signed_hook("vclubroom-qa", &qa_secret)).await.unwrap();
    assert_eq!(hook.status(), StatusCode::ACCEPTED);
    for _ in 0..100 {
        if halite_deploy::versions::known(&pool, qa_project).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(halite_deploy::versions::known(&pool, qa_project).await.unwrap().len(), 1);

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
        if halite_deploy::versions::known(&pool, prod_project).await.is_some_and(|v| v.len() == 4) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        halite_deploy::versions::known(&pool, prod_project).await.unwrap().len(),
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

    let taken =
        halite_deploy::accounts::add(&pool, "auto-deploy", halite_deploy::accounts::Role::Admin).await;
    assert!(matches!(taken, Err(halite_deploy::accounts::AccountError::Reserved(_))), "{taken:?}");
}

#[test]
fn the_auto_deploy_login_is_reserved() {
    assert!(halite_deploy::accounts::RESERVED_LOGINS.contains(&halite_deploy::auto_deploy::ACTOR));
}

#[tokio::test]
async fn a_burst_of_signed_webhooks_makes_at_most_two_registry_reads() {
    let plane = plane(fast()).await;
    let pool = plane.pool.clone();
    halite_deploy::agents::add(&pool, &"prod".parse().unwrap()).await.unwrap();
    let prod = halite_deploy::agents::find(&pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::agents::connected(&pool, prod, "203.0.113.5:4000", "0.1.0", &["app".parse().unwrap()])
        .await
        .unwrap();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tags: Tags = Arc::new(Mutex::new(vec!["v1.0.0".into()]));
    let image =
        vec![format!("{}/team/app", slow_registry(tags, reads.clone(), Duration::from_millis(300)).await)];
    let project = halite_deploy::projects::add(&pool, "app", prod, "app", &image).await.unwrap();
    let keys = Arc::new(halite_deploy::secrets::Sealer::load_or_create(&plane.data).unwrap());
    let app = router(
        AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), "http://localhost:8080", None)
            .with_keys(keys.clone()),
    );
    let secret = halite_deploy::versions::new_webhook_secret(&pool, &keys, project).await.unwrap();
    let mut answers = Vec::new();
    for _ in 0..10 {
        let resp = app.clone().oneshot(signed_hook("app", &secret)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        answers.push(String::from_utf8(body.to_vec()).unwrap());
    }
    assert_eq!(answers[0], "refreshing");
    assert_eq!(answers[1], "refreshing after the current read");
    assert!(answers[2..].iter().all(|a| a == "a refresh is already waiting"), "{answers:?}");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2, "one read, then the one that waited");
    let resp = app.clone().oneshot(signed_hook("app", &secret)).await.unwrap();
    let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    assert_eq!(&body[..], b"refreshing", "idle again afterwards");
}
