//! Random secrets (session IDs, setup links, CSRF tokens) and their hashes.

use std::fmt::Write as _;

use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};

/// `N` random bytes from the operating system.
///
/// # Panics
/// If the system random source fails (nothing secure can be done then).
#[must_use]
pub fn random<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    SystemRandom::new().fill(&mut buf).expect("the system random source works");
    buf
}

/// Lowercase hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// A new secret: `prefix` followed by 256 random bits in hex.
#[must_use]
pub fn new_token(prefix: &str) -> String {
    format!("{prefix}{}", hex(&random::<32>()))
}

/// SHA-256 of a secret, lowercase hex: what gets stored, so a database leak doesn't
/// reveal usable secrets.
#[must_use]
pub fn hash(secret: &str) -> String {
    hex(digest(&SHA256, secret.as_bytes()).as_ref())
}

/// Compares two byte strings in time independent of where they differ.
#[must_use]
pub fn equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_prefixed_and_hashed() {
        let a = new_token("hs1_");
        assert!(a.starts_with("hs1_") && a.len() == 4 + 64);
        assert_ne!(a, new_token("hs1_"));
        assert_eq!(hash(&a).len(), 64);
        assert_eq!(hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn comparison() {
        assert!(equal(b"same", b"same"));
        assert!(!equal(b"same", b"sane"));
        assert!(!equal(b"short", b"longer"));
        assert!(equal(b"", b""));
    }
}
