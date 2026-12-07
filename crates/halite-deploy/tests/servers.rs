//! The servers page: listing, admin actions (add with enrolment command, new command,
//! revoke, with a fresh second factor), role and CSRF checks, audit, and live updates over server-sent events.

use std::sync::Arc;
use std::time::Duration;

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
    let (cookie, csrf, _) = user_with_secret(site, login, role).await;
    (cookie, csrf)
}

/// A signed-in user with this role; returns (cookie, csrf, authenticator secret).
async fn user_with_secret(site: &Site, login: &str, role: Role) -> (String, String, String) {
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

#[tokio::test]
async fn admins_add_servers_and_get_the_enrolment_command() {
    let s = site().await;
    let (cookie, csrf) = user(&s, "admin-one", Role::Admin).await;
    let (status, page) = get(&s, &cookie, "/servers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Add a server") && page.contains("No servers yet."));
    assert!(page.contains(r#"sse-connect="/events""#));

    let (status, enrol) = post(&s, &cookie, "/servers", &format!("_csrf={csrf}&name=vclubroom-prod")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(enrol.contains("halite-host enrol --server halite.test:7443 --token hl1_"), "{enrol}");
    assert!(enrol.contains(&format!("--ca-sha256 {}", s.ca_fingerprint)));

    let (_, page) = get(&s, &cookie, "/servers").await;
    assert!(
        page.contains("vclubroom-prod")
            && page.contains("not enrolled")
            && page.contains("New enrolment command")
    );
    let (status, again) = post(&s, &cookie, "/servers/vclubroom-prod/token", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(again.contains("--token hl1_"));
    let (status, dup) = post(&s, &cookie, "/servers", &format!("_csrf={csrf}&name=vclubroom-prod")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(dup.contains("already exists"));
}

#[tokio::test]
async fn viewers_see_servers_but_cannot_change_them() {
    let s = site().await;
    halite_deploy::hosts::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let (cookie, csrf) = user(&s, "viewer-one", Role::Viewer).await;
    let (_, page) = get(&s, &cookie, "/servers").await;
    assert!(page.contains("prod") && !page.contains("Add a server") && !page.contains("Revoke"));
    for (uri, form) in
        [("/servers", format!("_csrf={csrf}&name=x")), ("/servers/prod/revoke", format!("_csrf={csrf}"))]
    {
        let (status, body) = post(&s, &cookie, uri, &form).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        assert!(body.contains("Only admins can"));
    }
    assert!(
        halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().revoked_at.is_none()
    );
}

#[tokio::test]
async fn revoking_needs_the_csrf_token_a_fresh_second_factor_and_is_audited() {
    let s = site().await;
    halite_deploy::hosts::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let (cookie, csrf, secret) = user_with_secret(&s, "admin-one", Role::Admin).await;
    let (status, _) = post(&s, &cookie, "/servers/prod/revoke", "_csrf=wrong").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let still = || async {
        halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().revoked_at.is_none()
    };
    // The sign-in counts as a recent second factor for 5 minutes: age it.
    sqlx::query("UPDATE sessions SET confirmed_at = 0").execute(&s.pool).await.unwrap();
    // Without a fresh code: a page asking for one, and nothing revoked.
    let (status, page) = post(&s, &cookie, "/servers/prod/revoke", &format!("_csrf={csrf}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("needs your second factor again") && page.contains(r#"name="code""#), "{page}");
    assert!(still().await);
    let (status, page) =
        post(&s, &cookie, "/servers/prod/revoke", &format!("_csrf={csrf}&code=000000")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(page.contains("That code didn't work"), "{page}");
    assert!(still().await);
    let step =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), step + 1));
    let (status, _) = post(&s, &cookie, "/servers/prod/revoke", &format!("_csrf={csrf}&code={code}")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().revoked_at.is_some()
    );
    let audited = halite_deploy::audit::recent(&s.pool, 5).await.unwrap();
    assert!(
        audited.iter().any(|e| e.actor == "admin-one"
            && e.action == "host.revoke"
            && e.target.as_deref() == Some("prod"))
    );
}

#[tokio::test]
async fn the_servers_table_refreshes_live_over_server_sent_events() {
    let s = site().await;
    let (cookie, _) = user(&s, "viewer-one", Role::Viewer).await;
    let resp = s
        .app
        .clone()
        .oneshot(Request::get("/events").header(header::COOKIE, &cookie).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut body = resp.into_body();
    halite_deploy::hosts::add(&s.pool, &"fresh".parse().unwrap()).await.unwrap();
    s.hub.notify();
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame()).await.unwrap().unwrap().unwrap();
    let text = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
    assert!(text.starts_with("event: hosts\n") && text.contains("fresh"), "{text}");

    let (status, _) = get(&s, "halite=nope", "/events").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn accepting_a_servers_images_needs_a_fresh_second_factor() {
    let s = site().await;
    halite_deploy::hosts::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let host = halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::hosts::connected(&s.pool, host, "203.0.113.5:4000", "0.7.0", &["app".parse().unwrap()])
        .await
        .unwrap();
    halite_deploy::projects::add(&s.pool, "app", host, "app", &["ghcr.io/old/app".to_owned()]).await.unwrap();
    let define = |images: &'static str| {
        let pool = s.pool.clone();
        async move {
            sqlx::query("UPDATE hosts SET definitions = $1 WHERE name = 'prod'")
                .bind(format!(r#"[{{"name":"app","images":{images}}}]"#))
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    define(r#"["ghcr.io/new/app"]"#).await;
    let (cookie, csrf, secret) = user_with_secret(&s, "admin-one", Role::Admin).await;
    let stored = || async { halite_deploy::projects::find(&s.pool, "app").await.unwrap().unwrap().images };
    sqlx::query("UPDATE sessions SET confirmed_at = 0").execute(&s.pool).await.unwrap();

    let (status, page) = get(&s, &cookie, "/projects/app").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains("prod names other registry repositories. Deploy keeps reading the current ones until an admin accepts them.")
            && page.contains("Review…")
            && page.contains("<code>ghcr.io/new/app</code> added")
            && page.contains("<code>ghcr.io/old/app</code> removed"),
        "{page}"
    );
    let (status, page) = get(&s, &cookie, "/projects/app/images/accept").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains("Accept these registry repositories for app?")
            && page.contains("Everyone who can see app will see those versions.")
            && page.contains(r#"name="code""#),
        "the code is one inline step: {page}"
    );
    let accept = "/projects/app/images/accept";
    let form = format!("_csrf={csrf}&images=ghcr.io%2Fnew%2Fapp");
    let (status, page) = post(&s, &cookie, accept, &form).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("needs your second factor again") && page.contains(r#"name="code""#), "{page}");
    let (status, page) = post(&s, &cookie, accept, &format!("{form}&code=000000")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(page.contains("That code didn't work"), "{page}");
    assert_eq!(stored().await, r#"["ghcr.io/old/app"]"#, "nothing accepted yet");

    define(r#"["ghcr.io/newer/app"]"#).await;
    let step =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), step + 1));
    let (status, page) = post(&s, &cookie, accept, &format!("{form}&code={code}")).await;
    assert_eq!(status, StatusCode::CONFLICT, "the list changed meanwhile");
    assert!(page.contains("prod changed this list a moment ago. Check the new list."), "{page}");
    assert!(
        page.contains("ghcr.io/newer/app") && !page.contains(r#"name="code""#),
        "still confirmed: {page}"
    );
    let (status, _) = post(&s, &cookie, accept, &format!("_csrf={csrf}&images=ghcr.io%2Fnewer%2Fapp")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(stored().await, r#"["ghcr.io/newer/app"]"#);
    let (_, page) = get(&s, &cookie, "/projects/app?registry=updated").await;
    assert!(
        page.contains("Registry repositories updated.") && !page.contains("names other registry"),
        "{page}"
    );
    let audited = halite_deploy::audit::recent(&s.pool, 5).await.unwrap();
    assert!(audited.iter().any(|e| e.actor == "admin-one" && e.action == "project.images.accept"));
}

#[tokio::test]
async fn project_settings_go_to_the_host_and_what_runs_needs_a_fresh_second_factor() {
    let s = site().await;
    halite_deploy::hosts::add(&s.pool, &"prod".parse().unwrap()).await.unwrap();
    let host = halite_deploy::hosts::find(&s.pool, &"prod".parse().unwrap()).await.unwrap().id;
    halite_deploy::hosts::connected(&s.pool, host, "203.0.113.5:4000", "0.7.0", &["app".parse().unwrap()])
        .await
        .unwrap();
    halite_deploy::projects::add(&s.pool, "app", host, "app", &[]).await.unwrap();
    let (cookie, csrf, _) = user_with_secret(&s, "admin-one", Role::Admin).await;
    let (_, page) = get(&s, &cookie, "/projects/app").await;
    assert!(page.contains("Review changes") && page.contains(r#"name="timeout""#), "{page}");
    assert!(page.contains("prod is offline. Changes need prod to be online."), "{page}");
    assert!(
        page.contains(r#"name="timeout" value="" aria-describedby="settings-timeout-hint" disabled>"#)
            && page.contains(r#"<button type="submit" disabled>Review changes"#),
        "the editor is off while the server is offline: {page}"
    );

    let (status, page) = post(
        &s,
        &cookie,
        "/projects/app/settings/review",
        &format!("_csrf={csrf}&display_name=The+app&timeout=45m&base_display_name=&base_timeout="),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page.contains("Review changes to app") && page.contains("<td>Display name</td>"), "{page}");
    assert!(page.contains("the default, 30 min") && page.contains("<td>45 min</td>"), "{page}");
    assert!(!page.contains("<td>Description</td>"), "only what changes is compared: {page}");
    assert!(page.contains("Save changes") && page.contains("Edit again"), "{page}");
    let (status, page) =
        post(&s, &cookie, "/projects/app/settings/review", &format!("_csrf={csrf}&base_display_name=")).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "nothing changed: {page}");
    let (status, page) = post(
        &s,
        &cookie,
        "/projects/app/settings/edit",
        &format!("_csrf={csrf}&display_name=Kept&timeout=45m"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains(r#"value="Kept""#) && page.contains(r#"value="45 min""#),
        "what was typed is kept: {page}"
    );

    let (status, page) = post(
        &s,
        &cookie,
        "/projects/app/settings",
        &format!("_csrf={csrf}&display_name=The+app&base_display_name=Old+name"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{page}");
    assert!(page.contains("app's settings changed while you were editing"), "{page}");
    let (status, page) =
        post(&s, &cookie, "/projects/app/settings", &format!("_csrf={csrf}&display_name=The+app")).await;
    assert_eq!(status, StatusCode::CONFLICT, "the host isn't connected: {page}");
    assert!(page.contains("prod is offline. Changes need prod to be online."), "{page}");

    sqlx::query("UPDATE sessions SET confirmed_at = 0").execute(&s.pool).await.unwrap();
    let (status, _) =
        post(&s, &cookie, "/projects/app/settings", &format!("_csrf={csrf}&display_name=The+app")).await;
    assert_eq!(status, StatusCode::CONFLICT, "the name needs no second factor");
    let (status, page) =
        post(&s, &cookie, "/projects/app/settings", &format!("_csrf={csrf}&timeout=45m")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(page.contains("needs your second factor again"), "{page}");
    let (status, page) =
        post(&s, &cookie, "/projects/app/settings", &format!("_csrf={csrf}&timeout=soon")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{page}");
    let (viewer, viewer_csrf) = user(&s, "viewer-one", Role::Viewer).await;
    let (status, _) =
        post(&s, &viewer, "/projects/app/settings", &format!("_csrf={viewer_csrf}&display_name=x")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
