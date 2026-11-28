//! Account security primitives for Halite apps, with no storage or web framework of
//! their own (each app keeps its users its own way):
//!
//! - [`password`]: Argon2id hashing with OWASP's recommended parameters;
//! - [`totp`]: time-based one-time codes (RFC 6238) for two-factor sign-in, each code
//!   usable once;
//! - [`token`]: random secrets stored only as hashes, constant-time comparison;
//! - [`limit`]: lockout with exponential backoff after repeated failures.
//!
//! Lives in halite-cicd's workspace until Halite ID needs it, then moves to halite-common.

pub mod limit;
pub mod password;
pub mod token;
pub mod totp;
