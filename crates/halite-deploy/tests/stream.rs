//! Streamed pages: the frame first, slow holes after (PPR-style); lazy holes during
//! in-page navigation; fragments only for signed-in users.

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use halite_auth::totp;
use halite_core::About;
use halite_deploy::accounts::{self, Origin, Role};
use halite_deploy::stream::{self, Hole};
use halite_deploy::{AppState, db, router};
use http_body_util::BodyExt;
use maud::html;
use tower::ServiceExt;

/// A page with one 300 ms hole, served by the streaming helper.
fn slow_page() -> axum::Router {
    axum::Router::new().route(
        "/slow",
        get(|| async {
            let page = html! {
                html { body { main { div #slow .hole { "loading…" } } (maud::PreEscaped(stream::MARKER)) } }
            };
            stream::page(
                &page,
                vec![Hole::new("slow", async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    html! { p { "slow part" } }
                })],
            )
        }),
    )
}

#[tokio::test]
async fn the_frame_arrives_before_the_slow_hole() {
    let started = Instant::now();
    let resp = slow_page().oneshot(Request::get("/slow").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let mut body = resp.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    let first_at = started.elapsed();
    let first = String::from_utf8(first.to_vec()).unwrap();
    assert!(first.contains("loading…") && !first.contains("slow part"), "{first}");
    assert!(first_at < Duration::from_millis(100), "first byte after {first_at:?}");
    let mut remainder = String::new();
    while let Some(frame) = body.frame().await {
        remainder.push_str(std::str::from_utf8(&frame.unwrap().into_data().unwrap()).unwrap());
    }
    let done_at = started.elapsed();
    assert!(done_at >= Duration::from_millis(300), "{done_at:?}");
    assert_eq!(
        remainder,
        r#"<template id="hl-fill-slow"><p>slow part</p></template><hl-fill for="slow"></hl-fill></body></html>"#
    );
    eprintln!("first byte {first_at:?}, complete {done_at:?}");
}

async fn signed_in() -> (axum::Router, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let pool = db::open(&dir.path().join("data"), &halite_db::testing::database_url().await).await.unwrap();
    let link = accounts::add(&pool, "mario-f", Role::Admin).await.unwrap();
    let secret = totp::base32_encode(&totp::new_secret());
    let base =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / totp::STEP;
    let code = |s: u64| format!("{:06}", totp::code_at(&totp::base32_decode(&secret).unwrap(), s));
    accounts::complete_setup(&pool, &link, "a long enough passphrase".into(), &secret, &code(base - 1))
        .await
        .unwrap();
    let pending =
        accounts::sign_in_password(&pool, "mario-f", "a long enough passphrase".into(), &Origin::default())
            .await
            .unwrap();
    let full = accounts::sign_in_code(&pool, &pending, &code(base), &Origin::default()).await.unwrap();
    let app =
        router(AppState::new(pool, About::new("halite-deploy", "0.1.0"), "http://localhost:8080", None));
    (app, format!("halite={full}"), dir)
}

async fn text(app: &axum::Router, req: Request<Body>) -> (StatusCode, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
}

#[tokio::test]
async fn the_overview_streams_on_load_and_loads_lazily_during_navigation() {
    let (app, cookie, _dir) = signed_in().await;
    let (status, full) =
        text(&app, Request::get("/").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    let placeholder = full
        .find(r#"<div class="hole" id="agents" aria-busy="true">"#)
        .or_else(|| full.find(r#"id="agents""#))
        .unwrap();
    let filled = full.find(r#"<template id="hl-fill-agents">"#).expect("streamed fill");
    assert!(placeholder < filled && filled < full.find("</body>").unwrap());
    assert!(full.contains("No servers yet."));
    assert!(!full.contains(r#"hx-get="/fragments/agents""#));

    let boosted = Request::get("/")
        .header(header::COOKIE, &cookie)
        .header("hx-request", "true")
        .header("hx-boosted", "true");
    let (_, nav) = text(&app, boosted.body(Body::empty()).unwrap()).await;
    assert!(
        nav.contains(r#"hx-get="/fragments/agents""#) && !nav.contains("hl-fill-agents"),
        "lazy during navigation"
    );

    let (status, frag) = text(
        &app,
        Request::get("/fragments/agents").header(header::COOKIE, &cookie).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(frag.contains("No servers yet.") && !frag.contains("<html"));
    let (status, _) = text(&app, Request::get("/fragments/agents").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "fragments need a session");
    let (status, _) = text(
        &app,
        Request::get("/fragments/nope").header(header::COOKIE, &cookie).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
