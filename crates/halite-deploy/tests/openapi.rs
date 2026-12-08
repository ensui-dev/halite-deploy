//! The API's OpenAPI document is checked in (`web/lib/api/openapi.json`), and the web frontend's
//! types are generated from it: this fails when the API changes without the document.
//! `UPDATE_OPENAPI=1 cargo test -p halite-deploy --test openapi` writes the new one.

use std::path::Path;

#[test]
fn the_checked_in_openapi_document_is_current() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/lib/api/openapi.json");
    let current = halite_deploy::api::openapi_json();
    if std::env::var_os("UPDATE_OPENAPI").is_some() {
        std::fs::write(&path, &current).unwrap();
    }
    let checked_in = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        checked_in == current,
        "web/lib/api/openapi.json is out of date: run `UPDATE_OPENAPI=1 cargo test -p halite-deploy --test openapi`, \
         then `pnpm api` in web/"
    );
}

#[test]
fn the_document_describes_the_read_paths() {
    let doc: serde_json::Value = serde_json::from_str(&halite_deploy::api::openapi_json()).unwrap();
    for path in [
        "/api/v1/me",
        "/api/v1/servers",
        "/api/v1/projects",
        "/api/v1/projects/{name}",
        "/api/v1/jobs",
        "/api/v1/jobs/{id}",
        "/api/v1/jobs/{id}/log/lines",
        "/api/v1/jobs/{id}/log.txt",
    ] {
        assert!(doc["paths"][path]["get"].is_object(), "{path}");
    }
    let states = &doc["components"]["schemas"]["JobState"]["enum"];
    assert_eq!(states.as_array().map(Vec::len), Some(8), "{states}");
}
