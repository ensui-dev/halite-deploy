//! Static files embedded in the binary, served under content-hashed URLs so browsers can
//! cache them forever (a changed file gets a new URL).

use std::sync::LazyLock;

/// The stylesheet's bytes.
const CSS: &[u8] = include_bytes!("../assets/halite.css");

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

/// The stylesheet.
pub static STYLESHEET: LazyLock<Asset> = LazyLock::new(|| Asset {
    path: format!("/static/halite-{:016x}.css", fnv1a(CSS)),
    body: CSS,
    content_type: "text/css; charset=utf-8",
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_carry_the_content_hash() {
        assert!(STYLESHEET.path.starts_with("/static/halite-"));
        assert_eq!(std::path::Path::new(&STYLESHEET.path).extension().and_then(|e| e.to_str()), Some("css"));
        assert_eq!(STYLESHEET.path.len(), "/static/halite-".len() + 16 + ".css".len());
        assert_ne!(fnv1a(b"a"), fnv1a(b"b"));
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
    }
}
