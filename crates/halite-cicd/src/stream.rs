//! Streamed pages (PPR-style): the page is sent at once with placeholders for its slow
//! parts ("holes"), and each hole's content follows in the same response as soon as it's
//! ready, in any order, filled in by the `hl-fill` custom element (assets/hl-fill.js).
//!
//! In-page navigation (htmx boosted requests) waits for whole responses, so there the
//! holes are rendered as skeletons that load their content from `/fragments/<id>`
//! instead ([`crate::ui::hole`] with `lazy`). Pages are written once either way.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use maud::{Markup, html};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_stream::wrappers::ReceiverStream;

/// Where streamed fills go in a page: just before `</body>`.
pub const MARKER: &str = "<!--hl-holes-->";
/// Longest a hole may take before it's filled with an error message instead.
pub const HOLE_TIMEOUT: Duration = Duration::from_secs(15);

/// A slow part of a page.
pub struct Hole {
    /// The placeholder's element id.
    pub id: std::borrow::Cow<'static, str>,
    /// Renders the content.
    pub content: Pin<Box<dyn Future<Output = Markup> + Send + 'static>>,
}

impl Hole {
    /// A hole filled by `content`.
    pub fn new(
        id: impl Into<std::borrow::Cow<'static, str>>,
        content: impl Future<Output = Markup> + Send + 'static,
    ) -> Self {
        Self { id: id.into(), content: Box::pin(content) }
    }
}

fn fill(id: &str, content: &Markup) -> String {
    html! {
        template id=(format!("hl-fill-{id}")) { (content) }
        hl-fill for=(id) {}
    }
    .into_string()
}

/// Streams `page` (which must contain [`MARKER`] once, before `</body>`): everything up to
/// the marker at once, then each hole's fill as it completes, then the rest.
#[must_use]
pub fn page(page: &Markup, holes: Vec<Hole>) -> Response {
    let html = page.clone().into_string();
    let (head, tail) = match html.split_once(MARKER) {
        Some((h, t)) => (h.to_owned(), t.to_owned()),
        None => (html, String::new()),
    };
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        if tx.send(Ok(Bytes::from(head))).await.is_err() {
            return; // the browser went away
        }
        let mut running = JoinSet::new();
        for hole in holes {
            running.spawn(async move {
                let content = match tokio::time::timeout(HOLE_TIMEOUT, hole.content).await {
                    Ok(markup) => markup,
                    Err(_) => {
                        html! { p.error { "This part took too long to load; reload the page to try again." } }
                    }
                };
                fill(&hole.id, &content)
            });
        }
        while let Some(done) = running.join_next().await {
            let chunk = done.unwrap_or_else(|_| String::new());
            if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                return;
            }
        }
        let _ = tx.send(Ok(Bytes::from(tail))).await;
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")],
        // Ask proxies not to buffer, so holes reach the browser as they're ready.
        [(axum::http::HeaderName::from_static("x-accel-buffering"), "no")],
        Body::from_stream(ReceiverStream::new(rx)),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_put_the_template_before_the_element() {
        let f = fill("agents", &html! { p { "<two> agents" } });
        assert_eq!(
            f,
            r#"<template id="hl-fill-agents"><p>&lt;two&gt; agents</p></template><hl-fill for="agents"></hl-fill>"#
        );
    }
}
