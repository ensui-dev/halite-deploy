//! The projects page: adding projects from what agents report, validation, roles,
//! live version and last deploy, removal.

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

/// An agent named `name` that reported `projects` in its hello.
async fn agent(s: &Site, name: &str, projects: &[&str]) -> i64 {
    halite_deploy::agents::add(&s.pool, &name.parse().unwrap()).await.unwrap();
    let id = halite_deploy::agents::find(&s.pool, &name.parse().unwrap()).await.unwrap().id;
    let reported: Vec<halite_deploy_proto::ProjectName> =
        projects.iter().map(|p| p.parse().unwrap()).collect();
    halite_deploy::agents::connected(&s.pool, id, "203.0.113.5:4000", "0.1.0", &reported).await.unwrap();
    id
}

#[tokio::test]
async fn admins_add_projects_from_what_agents_report() {
    let s = site().await;
    let id = agent(&s, "prod", &["vclubroom", "other"]).await;
    let (cookie, csrf) = user(&s, "admin-one", Role::Admin).await;
    let (_, page) = get(&s, &cookie, "/projects").await;
    assert!(page.contains(&format!(r#"value="{id}:vclubroom""#)) && page.contains("prod / vclubroom"));
    let (status, _) = post(&s, &cookie, "/projects", &format!("_csrf={csrf}&source={id}%3Avclubroom&name=vclubroom-prod&images=ghcr.io%2F42-unix-club%2Fvclubroom-backend")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, page) = get(&s, &cookie, "/projects").await;
    assert!(
        page.contains("<strong>vclubroom-prod</strong>")
            && page.contains("as vclubroom")
            && page.contains("no deploys yet")
    );
    assert!(!page.contains(&format!(r#"value="{id}:vclubroom""#)), "a claimed project isn't offered again");
    let audited = halite_deploy::audit::recent(&s.pool, 5).await.unwrap();
    assert!(audited.iter().any(|e| e.actor == "admin-one" && e.action == "project.add"));

    for (form, expect) in [
        (format!("_csrf={csrf}&source={id}%3Aother&name=Bad+Name"), "lowercase letters"),
        (format!("_csrf={csrf}&source={id}%3Aother&name=x&images=nginx"), "isn't an image repository"),
        (format!("_csrf={csrf}&source={id}%3Anot-reported&name=x"), "doesn't report this project"),
        (format!("_csrf={csrf}&source={id}%3Aother&name=vclubroom-prod"), "already exists"),
    ] {
        let (status, body) = post(&s, &cookie, "/projects", &form).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{form}");
        assert!(body.contains(expect), "{expect} in response to {form}");
    }
}

#[tokio::test]
async fn the_list_shows_what_is_live_and_the_last_deploy() {
    let s = site().await;
    let id = agent(&s, "prod", &["vclubroom"]).await;
    halite_deploy::projects::add(&s.pool, "vclubroom", id, "vclubroom", &[]).await.unwrap();
    sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, live, created_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.2.3', 'mario-f', 'succeeded', 'v1.2.3', 1)")
        .bind(id)
        .execute(&s.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO jobs (agent_id, project, action, version, requested_by, state, created_at) VALUES ($1, 'vclubroom', 'deploy', 'v1.3.0', 'someone', 'rejected', 2)")
        .bind(id)
        .execute(&s.pool)
        .await
        .unwrap();
    let (cookie, _) = user(&s, "viewer-one", Role::Viewer).await;
    let (_, page) = get(&s, &cookie, "/projects").await;
    assert!(page.contains("<code>v1.2.3</code>"), "live comes from the last job that reported it");
    assert!(page.contains("rejected") && page.contains("by someone"), "last deploy is the latest job");
    assert!(!page.contains("Add a project") && !page.contains("Remove"), "viewers can't change projects");
}

#[tokio::test]
async fn removing_a_project_keeps_its_history_and_needs_an_admin() {
    let s = site().await;
    let id = agent(&s, "prod", &["vclubroom"]).await;
    halite_deploy::projects::add(&s.pool, "vclubroom", id, "vclubroom", &[]).await.unwrap();
    let (viewer, vcsrf) = user(&s, "viewer-one", Role::Viewer).await;
    let (status, _) = post(&s, &viewer, "/projects/vclubroom/remove", &format!("_csrf={vcsrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (admin, csrf) = user(&s, "admin-one", Role::Admin).await;
    let (status, _) = post(&s, &admin, "/projects/vclubroom/remove", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(halite_deploy::projects::list(&s.pool).await.unwrap(), vec![]);
}

#[tokio::test]
async fn admins_link_projects_into_a_chain_and_remove_it() {
    let s = site().await;
    let qa = agent(&s, "qa-server", &["vclubroom"]).await;
    let prod = agent(&s, "prod-server", &["vclubroom", "other"]).await;
    halite_deploy::projects::add(&s.pool, "vclubroom-qa", qa, "vclubroom", &[]).await.unwrap();
    halite_deploy::projects::add(&s.pool, "vclubroom-prod", prod, "vclubroom", &[]).await.unwrap();
    halite_deploy::projects::add(&s.pool, "other", prod, "other", &[]).await.unwrap();

    let (viewer, vcsrf) = user(&s, "viewer-one", Role::Viewer).await;
    let form =
        |csrf: &str| format!("_csrf={csrf}&name=vclubroom&stage1=vclubroom-qa&stage2=vclubroom-prod&stage3=");
    let (status, _) = post(&s, &viewer, "/chains", &form(&vcsrf)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (admin, csrf) = user(&s, "admin-one", Role::Admin).await;
    let (_, page) = get(&s, &admin, "/projects").await;
    assert!(page.contains("No chains yet.") && page.contains(r#"name="stage3""#));
    let (status, _) = post(&s, &admin, "/chains", &form(&csrf)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, page) = get(&s, &admin, "/projects").await;
    assert!(page.contains("<strong>vclubroom</strong>"), "{page}");
    assert!(page.contains(r#"<a href="/projects/vclubroom-qa">vclubroom-qa</a> → <a href="/projects/vclubroom-prod">vclubroom-prod</a>"#));
    assert!(page.contains("you need two projects"), "only one project is left outside a chain");
    let (_, detail) = get(&s, &admin, "/projects/vclubroom-prod").await;
    assert!(detail.contains("Stage 2 of 2 in chain <strong>vclubroom</strong>, after <a href=\"/projects/vclubroom-qa\">vclubroom-qa</a>."), "{detail}");
    let audited = halite_deploy::audit::recent(&s.pool, 5).await.unwrap();
    assert!(audited.iter().any(|e| e.actor == "admin-one"
        && e.action == "chain.add"
        && e.detail.as_deref() == Some("vclubroom-qa → vclubroom-prod")));
    let (_, viewer_page) = get(&s, &viewer, "/projects").await;
    assert!(viewer_page.contains("<strong>vclubroom</strong>") && !viewer_page.contains("Add chain"));

    for (form, expect) in [
        (format!("_csrf={csrf}&name=second&stage1=other&stage2=vclubroom-prod"), "already in a chain"),
        (format!("_csrf={csrf}&name=second&stage1=other&stage2=other"), "appears twice"),
        (format!("_csrf={csrf}&name=second&stage1=other"), "2 to 5 projects"),
        (format!("_csrf={csrf}&name=second&stage1=other&stage2=missing"), "no project named missing"),
        (format!("_csrf={csrf}&name=Bad+Name&stage1=other&stage2=vclubroom-qa"), "lowercase letters"),
    ] {
        let (status, body) = post(&s, &admin, "/chains", &form).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{form}");
        assert!(body.contains(expect), "{expect} in response to {form}");
    }
    assert_eq!(
        halite_deploy::chains::list(&s.pool).await.unwrap().len(),
        1,
        "a refused chain leaves nothing behind"
    );

    let (status, body) = post(&s, &admin, "/projects/vclubroom-qa/remove", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("vclubroom-qa is in chain vclubroom: remove the chain first."));

    let (status, _) = post(&s, &viewer, "/chains/vclubroom/remove", &format!("_csrf={vcsrf}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = post(&s, &admin, "/chains/vclubroom/remove", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(halite_deploy::chains::list(&s.pool).await.unwrap(), vec![]);
    assert_eq!(halite_deploy::projects::list(&s.pool).await.unwrap().len(), 3, "the projects stay");
    let audited = halite_deploy::audit::recent(&s.pool, 5).await.unwrap();
    assert!(audited.iter().any(|e| e.action == "chain.remove" && e.target.as_deref() == Some("vclubroom")));
    let (status, _) = post(&s, &admin, "/projects/vclubroom-qa/remove", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "out of the chain, the project can be removed");
}
