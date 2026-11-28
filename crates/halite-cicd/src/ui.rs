//! The dashboard's page frame and components (Maud). Moves to halite-common's halite-ui
//! when a second app needs it.
//!
//! - Every page links the hashed stylesheet; signed-in pages also load htmx and its
//!   preload and server-sent-events extensions from this origin.
//! - htmx is configured not to evaluate code (`allowEval`, `allowScriptTags` off), to
//!   talk only to this origin, not to keep pages in its history cache (they may hold
//!   private data) and not to inject its own inline styles (the CSP forbids them).
//! - `hx-boost` turns links and forms into in-page requests: no full reloads, and the
//!   same pages still work without JavaScript.
//! - htmx requests carry the session's CSRF token in `X-CSRF-Token`.
//! - Components escape every value (Maud does by default).

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use maud::{DOCTYPE, Markup, html};

use crate::accounts::{Role, Session};
use crate::assets::{HL_FILL, HTMX, HTMX_PRELOAD, HTMX_SSE, STYLESHEET};

/// htmx's configuration (read from a meta tag, so no inline script is needed).
pub const HTMX_CONFIG: &str = r#"{"allowEval":false,"allowScriptTags":false,"selfRequestsOnly":true,"historyCacheSize":0,"includeIndicatorStyles":false,"defaultSwapStyle":"innerHTML","scrollIntoViewOnBoost":false}"#;

/// The sections of the navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// The overview (home).
    Overview,
    /// Projects.
    Projects,
    /// Servers (agents).
    Servers,
    /// Job history.
    History,
    /// The audit log (admins).
    Audit,
    /// User management (admins).
    Users,
    /// Your own account (linked from your name, not the menu).
    Account,
}

impl Nav {
    /// Entry, link, label, lowest role that sees it.
    const ALL: [(Self, &'static str, &'static str, Role); 6] = [
        (Self::Overview, "/", "Overview", Role::Viewer),
        (Self::Projects, "/projects", "Projects", Role::Viewer),
        (Self::Servers, "/servers", "Servers", Role::Viewer),
        (Self::History, "/history", "History", Role::Viewer),
        (Self::Audit, "/audit", "Audit", Role::Admin),
        (Self::Users, "/users", "Users", Role::Admin),
    ];
}

/// A QR code of `text` as inline SVG (dark modules on a white quiet zone), for pairing
/// authenticator apps. Empty if the text is too long for a QR code.
#[must_use]
pub fn qr(text: &str) -> Markup {
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else { return html! {} };
    let svg =
        code.render::<qrcode::render::svg::Color<'_>>().min_dimensions(200, 200).quiet_zone(true).build();
    let start = svg.find("<svg").unwrap_or(0);
    html! { div.qr role="img" aria-label="QR code for the authenticator app" { (maud::PreEscaped(&svg[start..])) } }
}

/// What an htmx request says about itself (headers htmx sends).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HxRequest {
    /// The request was made by htmx.
    pub htmx: bool,
    /// It came from a boosted link or form.
    pub boosted: bool,
    /// The id of the element it will update, if any.
    pub target: Option<String>,
}

impl<S: Sync> FromRequestParts<S> for HxRequest {
    type Rejection = std::convert::Infallible;

    #[allow(clippy::unused_async_trait_impl)] // axum's trait asks for a future
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let header = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
        Ok(Self {
            htmx: header("hx-request") == Some("true"),
            boosted: header("hx-boosted") == Some("true"),
            target: header("hx-target").map(|t| t.chars().take(100).collect()),
        })
    }
}

fn head(title: &str, scripts: bool) -> Markup {
    html! {
        head {
            meta charset="utf-8";
            meta name="viewport" content="width=device-width, initial-scale=1";
            meta name="color-scheme" content="light dark";
            title { (title) " · Halite CI/CD" }
            link rel="stylesheet" href=(STYLESHEET.path);
            @if scripts {
                meta name="htmx-config" content=(HTMX_CONFIG);
                // Not deferred: it must be defined before streamed holes arrive.
                script src=(HL_FILL.path) {}
                script src=(HTMX.path) defer {}
                script src=(HTMX_PRELOAD.path) defer {}
                script src=(HTMX_SSE.path) defer {}
            }
        }
    }
}

/// A page for people who aren't signed in (sign-in, setup, errors): no scripts.
#[must_use]
pub fn public_page(title: &str, content: &Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            (head(title, false))
            body { main #content { (content) } }
        }
    }
}

/// A page for a signed-in user: navigation, who's signed in, sign-out, htmx.
#[must_use]
pub fn app_page(title: &str, session: &Session, active: Nav, content: &Markup) -> Markup {
    let csrf_header = format!(r#"{{"X-CSRF-Token":"{}"}}"#, session.csrf);
    html! {
        (DOCTYPE)
        html lang="en" {
            (head(title, true))
            body hx-boost="true" hx-ext="preload" hx-headers=(csrf_header) {
                a.skip href="#content" { "Skip to content" }
                header.bar {
                    a.brand href="/" preload { "Halite CI/CD" }
                    nav aria-label="Main" {
                        @for (item, href, label, _) in Nav::ALL.into_iter().filter(|e| session.user.role() >= e.3) {
                            a href=(href) preload aria-current=[(item == active).then_some("page")] { (label) }
                        }
                    }
                    div.who {
                        a href="/account" aria-current=[(active == Nav::Account).then_some("page")] { (session.user.login) } span { " · " (session.user.role) }
                        form method="post" action="/logout" {
                            input type="hidden" name="_csrf" value=(session.csrf);
                            button.link type="submit" { "Sign out" }
                        }
                    }
                }
                main #content { (content) }
                div #toasts aria-live="polite" {}
                (maud::PreEscaped(crate::stream::MARKER))
            }
        }
    }
}

/// A placeholder for a slow part of a page. Streamed pages fill it in the same response
/// (see [`crate::stream`]); with `lazy` (in-page navigation) it loads its content from
/// `/fragments/<id>` as soon as it's on screen.
#[must_use]
pub fn hole(id: &str, skeleton: &Markup, lazy: bool) -> Markup {
    html! {
        @if lazy {
            div id=(id) .hole aria-busy="true" hx-get=(format!("/fragments/{id}")) hx-trigger="load" hx-swap="innerHTML" { (skeleton) }
        } @else {
            div id=(id) .hole aria-busy="true" { (skeleton) }
        }
    }
}

/// Grey placeholder lines while something loads.
#[must_use]
pub fn skeleton(lines: usize) -> Markup {
    html! { div.skeleton aria-hidden="true" { @for _ in 0..lines { span {} } } }
}

/// How a status should look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Healthy, succeeded, online.
    Good,
    /// Running, starting, needs attention.
    Warn,
    /// Failed, broken, offline.
    Bad,
    /// Neutral information.
    Neutral,
}

/// A small status label.
#[must_use]
pub fn badge(tone: Tone, text: &str) -> Markup {
    let class = match tone {
        Tone::Good => "badge good",
        Tone::Warn => "badge warn",
        Tone::Bad => "badge bad",
        Tone::Neutral => "badge",
    };
    html! { span class=(class) { (text) } }
}

/// A titled box.
#[must_use]
pub fn card(title: &str, body: &Markup) -> Markup {
    html! { section.card { h2 { (title) } (body) } }
}

/// A table with a header row; `rows` are already-rendered cells.
#[must_use]
pub fn table(headers: &[&str], rows: &[Vec<Markup>]) -> Markup {
    html! {
        div.table-wrap {
            table {
                thead { tr { @for h in headers { th scope="col" { (h) } } } }
                tbody { @for row in rows { tr { @for cell in row { td { (cell) } } } } }
            }
        }
    }
}

/// What to show when a list is empty.
#[must_use]
pub fn empty(text: &str) -> Markup {
    html! { p.empty { (text) } }
}

/// "5 min ago"-style time, with the exact time on hover.
#[must_use]
pub fn ago(unix: Option<i64>, now: i64) -> Markup {
    let Some(t) = unix else { return html! { span.muted { "never" } } };
    let secs = now.saturating_sub(t).max(0);
    let text = match secs {
        0..60 => format!("{secs} s ago"),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    };
    html! { time datetime=(t.to_string()) title=(format!("Unix time {t}")) { (text) } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{Session, UserRow};

    fn session() -> Session {
        Session {
            user: UserRow {
                id: 1,
                login: "mario-f".into(),
                role: "admin".into(),
                ready: true,
                disabled_at: None,
            },
            stage: "full".into(),
            csrf: "abc123".into(),
        }
    }

    #[test]
    fn app_pages_load_htmx_safely_and_send_the_csrf_token() {
        let page = app_page("Overview", &session(), Nav::Overview, &html! { p { "hi" } }).into_string();
        assert!(page.contains(&format!(r#"<script src="{}" defer></script>"#, HTMX.path)));
        assert!(page.contains(r#"name="htmx-config""#) && page.contains("&quot;allowEval&quot;:false"));
        assert!(page.contains("&quot;includeIndicatorStyles&quot;:false"));
        assert!(page.contains(r#"hx-boost="true""#));
        assert!(page.contains(r#"hx-headers="{&quot;X-CSRF-Token&quot;:&quot;abc123&quot;}""#));
        assert!(page.contains(r#"aria-current="page""#));
        assert!(!page.contains("<script>"), "no inline scripts");
    }

    #[test]
    fn public_pages_have_no_scripts() {
        let page = public_page("Sign in", &html! {}).into_string();
        assert!(!page.contains("<script"));
        assert!(page.contains(&STYLESHEET.path));
    }

    #[test]
    fn holes_are_streamed_or_lazy() {
        let s = hole("agents", &skeleton(2), false).into_string();
        assert!(s.contains(r#"id="agents""#) && s.contains(r#"aria-busy="true""#) && !s.contains("hx-get"));
        let l = hole("agents", &skeleton(2), true).into_string();
        assert!(l.contains(r#"hx-get="/fragments/agents""#) && l.contains(r#"hx-trigger="load""#));
        let page = app_page("Overview", &session(), Nav::Overview, &html! {}).into_string();
        assert!(
            page.contains(&format!(r#"<script src="{}"></script>"#, HL_FILL.path)),
            "hl-fill isn't deferred"
        );
        assert!(
            page.contains(crate::stream::MARKER) && page.find(crate::stream::MARKER) < page.find("</body>")
        );
    }

    #[test]
    fn components_escape_and_format() {
        let b = badge(Tone::Bad, "<b>broken</b>").into_string();
        assert!(b.contains("&lt;b&gt;broken&lt;/b&gt;") && b.contains("badge bad"));
        let t = table(&["Name"], &[vec![html! { "<x>" }]]).into_string();
        assert!(t.contains("<th scope=\"col\">Name</th>") && t.contains("&lt;x&gt;"));
        assert_eq!(ago(None, 0).into_string(), r#"<span class="muted">never</span>"#);
        assert!(ago(Some(1000), 1000 + 7200).into_string().contains("2 h ago"));
    }
}
#[cfg(test)]
mod qr_tests {
    #[test]
    fn qr_is_inline_svg_without_styles_or_scripts() {
        let m = super::qr(
            "otpauth://totp/Halite%20CI%2FCD:mario-f?secret=ABCDEFGHIJKLMNOP&issuer=Halite%20CI%2FCD",
        )
        .into_string();
        assert!(m.starts_with(r#"<div class="qr""#) && m.contains("<svg") && m.contains("</svg>"), "{m}");
        assert!(
            !m.contains("style=") && !m.contains("<script") && !m.contains("<?xml"),
            "{}",
            &m[..300.min(m.len())]
        );
    }
}
