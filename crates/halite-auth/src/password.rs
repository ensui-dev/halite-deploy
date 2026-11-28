//! Passwords: Argon2id with OWASP's recommended parameters (19 MiB, 2 passes, 1 lane),
//! stored as PHC strings that carry their own parameters and salt.

use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};

/// Shortest password accepted (in characters).
pub const MIN_CHARS: usize = 12;
/// Longest password accepted (in characters); longer input is refused, not cut.
pub const MAX_CHARS: usize = 128;

fn argon2() -> Argon2<'static> {
    let params = Params::new(19 * 1024, 2, 1, None).expect("valid Argon2 parameters");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// Why a new password isn't acceptable, or `None`.
#[must_use]
pub fn problem(password: &str) -> Option<String> {
    let chars = password.chars().count();
    if chars < MIN_CHARS {
        return Some(format!("use at least {MIN_CHARS} characters"));
    }
    if chars > MAX_CHARS {
        return Some(format!("use at most {MAX_CHARS} characters"));
    }
    if password.trim() != password {
        return Some("don't start or end with spaces".into());
    }
    None
}

/// Hashes a password with a fresh random salt.
///
/// # Panics
/// Only if Argon2 rejects its own fixed parameters.
#[must_use]
pub fn hash(password: &str) -> String {
    let salt = crate::token::random::<16>();
    argon2().hash_password_with_salt(password.as_bytes(), &salt).expect("Argon2 hashing works").to_string()
}

/// Whether `password` matches a stored hash (false for malformed hashes).
#[must_use]
pub fn verify(password: &str, stored: &str) -> bool {
    argon2().verify_password(password.as_bytes(), stored).is_ok()
}

/// Does the work of a verification without a real hash, so signing in as an unknown
/// user takes as long as with a wrong password.
pub fn verify_nothing(password: &str) {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let dummy = DUMMY.get_or_init(|| hash("not a real password, only spends time"));
    let _ = verify(password, dummy);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_verify_and_carry_their_parameters() {
        let h = hash("correct horse battery");
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{h}");
        assert!(verify("correct horse battery", &h));
        assert!(!verify("correct horse batterY", &h));
        assert_ne!(h, hash("correct horse battery"), "fresh salt each time");
        assert!(!verify("x", "not a hash"));
        verify_nothing("anything");
    }

    #[test]
    fn new_password_rules() {
        assert!(problem("short").unwrap().contains("at least 12"));
        assert!(problem(&"x".repeat(129)).unwrap().contains("at most 128"));
        assert!(problem(" leading space ok?").is_some());
        assert_eq!(problem("a perfectly fine passphrase"), None);
        assert_eq!(problem("ççççççççççç ç"), None, "counts characters, not bytes");
    }
}
