//! Halite Deploy's page frame: the shared Halite UI (halite-common's `halite-ui`) with
//! this app's name, navigation and signed-in user. Components are re-exported so pages
//! keep writing `ui::card`, `ui::badge` and so on.

pub use halite_ui::{
    DOCTYPE, HTMX_CONFIG, HxRequest, Markup, NavItem, Shell, Tone, ago, badge, card, empty, hole, html, icon,
    qr, skeleton, table,
};

use crate::accounts::{Role, Session};

/// The app's name, in the top bar and page titles.
pub const APP: &str = "Halite Deploy";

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
    /// Entry, link, label, icon, lowest role that sees it. Viewer entries first, then the
    /// admin group.
    const ALL: [(Self, &'static str, &'static str, &'static str, Role); 6] = [
        (Self::Overview, "/", "Overview", icon::OVERVIEW, Role::Viewer),
        (Self::Projects, "/projects", "Projects", icon::PROJECTS, Role::Viewer),
        (Self::Servers, "/servers", "Servers", icon::SERVERS, Role::Viewer),
        (Self::History, "/history", "History", icon::HISTORY, Role::Viewer),
        (Self::Audit, "/audit", "Audit log", icon::AUDIT, Role::Admin),
        (Self::Users, "/users", "Users", icon::USERS, Role::Admin),
    ];
}

/// A page for people who aren't signed in (sign-in, setup, errors): no scripts.
#[must_use]
pub fn public_page(title: &str, content: &Markup) -> Markup {
    halite_ui::public_page(APP, title, content)
}

/// A page for a signed-in user: navigation for their role, who's signed in, sign-out.
#[must_use]
pub fn app_page(title: &str, session: &Session, active: Nav, content: &Markup) -> Markup {
    let role = session.user.role();
    let item = |(entry, href, label, glyph, _): &(Nav, &'static str, &'static str, &'static str, Role)| {
        NavItem { href, label, icon: glyph, current: *entry == active }
    };
    let visible = Nav::ALL.iter().filter(|e| role >= e.4);
    let main: Vec<NavItem<'_>> = visible.clone().filter(|e| e.4 < Role::Admin).map(item).collect();
    let admin: Vec<NavItem<'_>> = visible.filter(|e| e.4 >= Role::Admin).map(item).collect();
    let shell = Shell {
        app: APP,
        nav: &main,
        admin_nav: &admin,
        login: &session.user.login,
        role: &session.user.role,
        account: NavItem {
            href: "/account",
            label: "Your account",
            icon: icon::ACCOUNT,
            current: active == Nav::Account,
        },
        csrf: &session.csrf,
    };
    halite_ui::app_page(&shell, title, content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{Session, UserRow};
    use crate::assets::{HL_FILL, HTMX, STYLESHEET};

    fn session() -> Session {
        Session {
            user: UserRow {
                id: 1,
                login: "mario-f".into(),
                role: "admin".into(),
                owner: false,
                ready: true,
                disabled_at: None,
            },
            stage: "full".into(),
            csrf: "abc123".into(),
            confirmed_at: None,
        }
    }

    #[test]
    fn the_side_strip_shows_admin_entries_only_to_admins() {
        let admin = app_page("Overview", &session(), Nav::Overview, &html! {}).into_string();
        assert!(
            admin.contains(r#"<ul class="admin" aria-label="Administration">"#)
                && admin.contains(r#"href="/users""#)
        );
        assert!(admin.contains(r#"id="hl-rail-toggle""#) && admin.contains(r#"id="hl-menu""#));
        assert!(
            admin.contains(&format!(r#"<script src="{}"></script>"#, crate::assets::HL_NAV.path)),
            "nav script loads before paint"
        );
        let mut viewer = session();
        viewer.user.role = "viewer".into();
        let page = app_page("Overview", &viewer, Nav::History, &html! {}).into_string();
        assert!(
            !page.contains("Administration")
                && !page.contains(r#"href="/audit""#)
                && !page.contains(r#"href="/users""#)
        );
        assert!(page.contains(r#"href="/history" preload aria-current="page""#));
        assert!(!page.contains("style=") && !page.contains("<script>"), "nothing the CSP would block");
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
            "otpauth://totp/Halite%20Deploy:mario-f?secret=ABCDEFGHIJKLMNOP&issuer=Halite%20Deploy",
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
