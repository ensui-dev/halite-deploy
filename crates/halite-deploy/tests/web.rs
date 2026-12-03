//! The dashboard's routes and the security layers on every response.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use halite_core::About;
use halite_deploy::assets::STYLESHEET;
use halite_deploy::web::{CSP, MAX_BODY};
use halite_deploy::{AppState, db, router};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn make_app(https: bool) -> (axum::Router, tempfile::TempDir, sqlx::PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let pool = db::open(&dir.path().join("data"), &halite_db::testing::database_url().await).await.unwrap();
    let url = if https { "https://halite.test" } else { "http://localhost:8080" };
    let app = router(AppState::new(pool.clone(), About::new("halite-deploy", "0.1.0"), url, None));
    (app, dir, pool)
}

async fn get(app: &axum::Router, uri: &str) -> axum::response::Response {
    app.clone().oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap()
}

async fn text(resp: axum::response::Response) -> String {
    String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

#[tokio::test]
async fn health_reports_the_database_in_the_shared_shape() {
    let (app, _dir, pool) = make_app(false).await;
    let resp = get(&app, "/healthz").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let json: serde_json::Value = serde_json::from_str(&text(resp).await).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["about"]["name"], "halite-deploy");
    assert_eq!(json["checks"][0]["name"], "database");

    pool.close().await; // the database goes away
    let resp = get(&app, "/healthz").await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let json: serde_json::Value = serde_json::from_str(&text(resp).await).unwrap();
    assert_eq!(json["status"], "down");
    assert!(json["checks"][0]["detail"].is_string());
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let (app, _dir, _pool) = make_app(false).await;
    for uri in ["/", "/healthz", "/nope", STYLESHEET.path.as_str()] {
        let resp = get(&app, uri).await;
        let h = resp.headers();
        assert_eq!(h[header::CONTENT_SECURITY_POLICY], CSP, "{uri}");
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{uri}");
        assert_eq!(h[header::X_FRAME_OPTIONS], "DENY", "{uri}");
        assert_eq!(h[header::REFERRER_POLICY], "same-origin", "{uri}");
        assert_eq!(h["cross-origin-opener-policy"], "same-origin", "{uri}");
        assert!(h.contains_key("permissions-policy"), "{uri}");
        assert!(!h.contains_key(header::STRICT_TRANSPORT_SECURITY), "no HSTS without HTTPS");
    }
    let (secure, _d, _p) = make_app(true).await;
    assert_eq!(get(&secure, "/").await.headers()[header::STRICT_TRANSPORT_SECURITY], "max-age=31536000");
}

#[tokio::test]
async fn pages_are_html_that_isnt_stored_and_link_the_hashed_stylesheet() {
    let (app, _dir, _pool) = make_app(false).await;
    let home = get(&app, "/").await;
    assert_eq!(home.status(), StatusCode::SEE_OTHER, "signed out: sent to sign in");
    assert_eq!(home.headers()[header::LOCATION], "/login");
    let resp = get(&app, "/login").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let body = text(resp).await;
    assert!(body.starts_with("<!DOCTYPE html>"));
    assert!(body.contains(&format!(r#"<link rel="stylesheet" href="{}">"#, STYLESHEET.path)));
    assert!(body.contains("Sign in"));

    let css = get(&app, &STYLESHEET.path).await;
    assert_eq!(css.status(), StatusCode::OK);
    assert_eq!(css.headers()[header::CONTENT_TYPE], "text/css; charset=utf-8");
    assert!(css.headers()[header::CACHE_CONTROL].to_str().unwrap().contains("immutable"));
    assert_eq!(
        get(&app, "/static/halite-0000000000000000.css").await.status(),
        StatusCode::NOT_FOUND,
        "old hashes aren't served"
    );
    for js in
        [&halite_deploy::assets::HTMX, &halite_deploy::assets::HTMX_SSE, &halite_deploy::assets::HTMX_PRELOAD]
    {
        let r = get(&app, &js.path).await;
        assert_eq!(r.status(), StatusCode::OK, "{}", js.path);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
        assert!(r.headers()[header::CACHE_CONTROL].to_str().unwrap().contains("immutable"));
    }
}

#[tokio::test]
async fn unknown_addresses_get_a_404_page() {
    let (app, _dir, _pool) = make_app(false).await;
    let resp = get(&app, "/admin/../../etc/passwd").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(text(resp).await.contains("Not found"));
}

#[tokio::test]
async fn oversized_request_bodies_are_refused() {
    let (app, _dir, _pool) = make_app(false).await;
    let big = vec![b'x'; MAX_BODY + 1];
    let req = Request::post("/").header(header::CONTENT_LENGTH, big.len()).body(Body::from(big)).unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}
