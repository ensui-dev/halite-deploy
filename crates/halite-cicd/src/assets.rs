//! Static files embedded in the binary, served under content-hashed URLs so browsers can
//! cache them forever (a changed file gets a new URL). Nothing is loaded from other
//! origins: the Content Security Policy allows only this one.

use std::sync::LazyLock;

/// An embedded file and the URL it's served at.
#[derive(Debug)]
pub struct Asset {
    /// URL path, including the content hash.
    pub path: String,
    /// The bytes.
    pub body: &'static [u8],
    /// Its media type.
    pub content_type: &'static str,
}

/// FNV-1a: a small, stable hash; enough to change the URL when the content changes.
const fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    hash
}

fn asset(stem: &str, ext: &str, body: &'static [u8], content_type: &'static str) -> Asset {
    Asset { path: format!("/static/{stem}-{:016x}.{ext}", fnv1a(body)), body, content_type }
}

const JS: &str = "text/javascript; charset=utf-8";

/// The stylesheet.
pub static STYLESHEET: LazyLock<Asset> = LazyLock::new(|| {
    asset("halite", "css", include_bytes!("../assets/halite.css"), "text/css; charset=utf-8")
});
/// htmx 2.0.11 (see assets/vendor/VENDOR.md).
pub static HTMX: LazyLock<Asset> =
    LazyLock::new(|| asset("htmx", "js", include_bytes!("../assets/vendor/htmx.min.js"), JS));
/// htmx's server-sent-events extension 2.2.4.
pub static HTMX_SSE: LazyLock<Asset> =
    LazyLock::new(|| asset("htmx-ext-sse", "js", include_bytes!("../assets/vendor/htmx-ext-sse.min.js"), JS));
/// htmx's preload extension 2.1.2.
pub static HTMX_PRELOAD: LazyLock<Asset> = LazyLock::new(|| {
    asset("htmx-ext-preload", "js", include_bytes!("../assets/vendor/htmx-ext-preload.min.js"), JS)
});

/// The `hl-fill` element that fills streamed page holes.
pub static HL_FILL: LazyLock<Asset> =
    LazyLock::new(|| asset("hl-fill", "js", include_bytes!("../assets/hl-fill.js"), JS));

/// The side navigation strip (collapse, phone drawer).
pub static HL_NAV: LazyLock<Asset> =
    LazyLock::new(|| asset("hl-nav", "js", include_bytes!("../assets/hl-nav.js"), JS));

/// Every embedded file.
#[must_use]
pub fn all() -> [&'static Asset; 6] {
    [&STYLESHEET, &HTMX, &HTMX_SSE, &HTMX_PRELOAD, &HL_FILL, &HL_NAV]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_carry_the_content_hash() {
        for a in all() {
            assert!(a.path.starts_with("/static/"), "{}", a.path);
            assert!(a.path.contains(&format!("{:016x}", fnv1a(a.body))));
        }
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
    }

    /// The vendored files are exactly the ones recorded in VENDOR.md.
    #[test]
    fn vendored_files_match_their_recorded_hashes() {
        let sha = |b: &[u8]| {
            ring::digest::digest(&ring::digest::SHA256, b).as_ref().iter().fold(String::new(), |mut s, x| {
                use std::fmt::Write as _;
                let _ = write!(s, "{x:02x}");
                s
            })
        };
        assert_eq!(sha(HTMX.body), "d6fdc75f204e6bdefa99b69bf1e6d4ac69b8a364f77929f45c13476b4000f717");
        assert_eq!(sha(HTMX_SSE.body), "98a46496de0c3605fbffdce9167ba427bdd9553184f83f149c261891a92c0136");
        assert_eq!(
            sha(HTMX_PRELOAD.body),
            "2ac8ccf77deee4f8e87366d6b606085eed755b02513746ead7573395e717d26e"
        );
    }
}
