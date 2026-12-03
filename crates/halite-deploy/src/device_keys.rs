//! Device keys for signed actions from the Halite app (story CICD-B, decision D40).
//!
//! A phone registers an EC P-256 public key (SPKI DER) that lives in its secure hardware
//! and needs the person's biometrics or PIN for each use. A deploy, rollback or abandon
//! from the app then carries a signature by that key (ECDSA P-256 SHA-256, DER) over
//! these lines, joined by `\n`:
//!
//! ```text
//! halite-signed-request-v1
//! POST
//! /api/v1/projects/vclubroom/deploy        (the path and query as the server sees it)
//! <base64url of the body's SHA-256>
//! <the one-time nonce from POST /api/v1/nonce>
//! <the key's key_id>
//! <the access token's jti>
//! ```
//!
//! so a stolen access token alone can't act, a signature can't be replayed (single-use
//! nonce, 60 seconds), and it's tied to the request, the key and the sign-in.

use halite_auth::token;
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use sqlx::PgPool;

use crate::ca::unix_now;

/// How long a nonce can be used.
pub const NONCE_LIFETIME: i64 = 60;
/// Most active keys per account.
pub const MAX_KEYS: i64 = 10;
/// How recent the sign-in must be to register a key (seconds).
pub const FRESH_SIGN_IN: u64 = 300;
/// How long answers are kept by idempotency key.
pub const IDEMPOTENCY_LIFETIME: i64 = 24 * 3600;
/// The first line of what's signed.
pub const SIGNED_REQUEST_V1: &str = "halite-signed-request-v1";

/// The DER prefix of a P-256 public key's `SubjectPublicKeyInfo` (id-ecPublicKey,
/// prime256v1, a 66-byte bit string); the uncompressed point follows.
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
    0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

/// The uncompressed point of a P-256 SPKI DER key, if it is one (and the point is on the
/// curve: ring rejects others when verifying, so check by parsing it here too).
#[must_use]
pub fn p256_point(spki: &[u8]) -> Option<&[u8]> {
    let point = spki.strip_prefix(&P256_SPKI_PREFIX[..])?;
    (point.len() == 65 && point[0] == 4).then_some(point)
}

/// What the device key signs for a request.
#[must_use]
pub fn signing_input(method: &str, path: &str, body: &[u8], nonce: &str, key_id: &str, jti: &str) -> Vec<u8> {
    let body_hash = halite_oidc::jose::b64url(ring::digest::digest(&ring::digest::SHA256, body).as_ref());
    [SIGNED_REQUEST_V1, method, path, &body_hash, nonce, key_id, jti].join("\n").into_bytes()
}

/// Whether `signature` (DER) by the P-256 point verifies over `input`.
#[must_use]
pub fn verifies(point: &[u8], input: &[u8], signature: &[u8]) -> bool {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point).verify(input, signature).is_ok()
}

/// A registered key.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DeviceKey {
    /// Its public ID (sent by the app).
    pub key_id: String,
    /// What the app called it (e.g. "Halite app").
    pub name: String,
    /// When it was registered.
    pub created_at: i64,
    /// When it last signed a request.
    pub last_used_at: Option<i64>,
}

/// Registering a key failed.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The key or its name isn't acceptable.
    #[error("{message}")]
    Invalid {
        /// The request field at fault (`name` or `public_key`).
        field: &'static str,
        /// What's wrong with it.
        message: &'static str,
    },
    /// The account has [`MAX_KEYS`] keys already.
    #[error("this account has {MAX_KEYS} device keys already; remove one first")]
    TooMany,
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Registers a key for a user; returns its key ID.
///
/// # Errors
/// [`KeyError`].
pub async fn add(pool: &PgPool, user_id: i64, name: &str, spki: &[u8]) -> Result<String, KeyError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(KeyError::Invalid { field: "name", message: "a device key's name has 1-100 characters" });
    }
    if p256_point(spki).is_none() {
        return Err(KeyError::Invalid {
            field: "public_key",
            message: "that isn't a P-256 public key (SubjectPublicKeyInfo, DER)",
        });
    }
    let mut tx = pool.begin().await?;
    // Serialise registrations per account, so the limit holds.
    sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE").bind(user_id).execute(&mut *tx).await?;
    let (count,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM device_keys WHERE user_id = $1 AND revoked_at IS NULL")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
    if count >= MAX_KEYS {
        return Err(KeyError::TooMany);
    }
    let key_id = token::new_token("hdk_");
    sqlx::query(
        "INSERT INTO device_keys (key_id, user_id, name, public_key, created_at) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&key_id)
    .bind(user_id)
    .bind(name)
    .bind(spki)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(key_id)
}

/// A user's active keys, newest first.
///
/// # Errors
/// The database error.
pub async fn list(pool: &PgPool, user_id: i64) -> Result<Vec<DeviceKey>, sqlx::Error> {
    sqlx::query_as(
        "SELECT key_id, name, created_at, last_used_at FROM device_keys WHERE user_id = $1 AND revoked_at IS NULL ORDER BY id DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

/// Revokes one of a user's keys; true if it was active.
///
/// # Errors
/// The database error.
pub async fn revoke(pool: &PgPool, user_id: i64, key_id: &str) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE device_keys SET revoked_at = $1 WHERE key_id = $2 AND user_id = $3 AND revoked_at IS NULL",
    )
    .bind(now())
    .bind(key_id)
    .bind(user_id)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// The public point of a user's active key.
///
/// # Errors
/// The database error.
pub async fn point_of(pool: &PgPool, user_id: i64, key_id: &str) -> Result<Option<Vec<u8>>, sqlx::Error> {
    let row: Option<(Vec<u8>,)> = sqlx::query_as(
        "SELECT public_key FROM device_keys WHERE key_id = $1 AND user_id = $2 AND revoked_at IS NULL",
    )
    .bind(key_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(spki,)| p256_point(&spki).map(<[u8]>::to_vec)))
}

/// Notes that a key signed a request.
///
/// # Errors
/// The database error.
pub async fn used(pool: &PgPool, key_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE device_keys SET last_used_at = $1 WHERE key_id = $2")
        .bind(now())
        .bind(key_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// A new one-time nonce for a user; returns it and when it expires.
///
/// # Errors
/// The database error.
pub async fn new_nonce(pool: &PgPool, user_id: i64) -> Result<(String, i64), sqlx::Error> {
    sqlx::query("DELETE FROM api_nonces WHERE expires_at < $1").bind(now()).execute(pool).await?;
    let nonce = token::new_token("hnc_");
    let expires_at = now() + NONCE_LIFETIME;
    sqlx::query("INSERT INTO api_nonces (nonce, user_id, expires_at) VALUES ($1, $2, $3)")
        .bind(&nonce)
        .bind(user_id)
        .bind(expires_at)
        .execute(pool)
        .await?;
    Ok((nonce, expires_at))
}

/// Uses up a user's nonce; true if it was theirs and unexpired.
///
/// # Errors
/// The database error.
pub async fn take_nonce(pool: &PgPool, user_id: i64, nonce: &str) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM api_nonces WHERE nonce = $1 AND user_id = $2 AND expires_at >= $3")
        .bind(nonce)
        .bind(user_id)
        .bind(now())
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

/// How long a claimed idempotency key may stay without an answer (a crash mid-request)
/// before it can be claimed again.
pub const CLAIM_LIFETIME: i64 = 300;

/// What claiming an idempotency key found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Earlier {
    /// Claimed now: do it, then [`remember`] (or [`release`] on a server error).
    New,
    /// The same request is being done right now (a retry raced the first try).
    InProgress,
    /// The same request was answered: send this again.
    Answered {
        /// The HTTP status.
        status: u16,
        /// The JSON body.
        body: String,
    },
    /// The key was used for a different request.
    Conflict,
}

/// Claims an idempotency key for a request, atomically: only one request per key runs.
///
/// # Errors
/// The database error.
pub async fn claim(
    pool: &PgPool,
    user_id: i64,
    key: &str,
    request_hash: &str,
) -> Result<Earlier, sqlx::Error> {
    sqlx::query("DELETE FROM api_idempotency WHERE created_at < $1 OR (status = 0 AND created_at < $2)")
        .bind(now() - IDEMPOTENCY_LIFETIME)
        .bind(now() - CLAIM_LIFETIME)
        .execute(pool)
        .await?;
    // Status 0 marks a claim without an answer yet.
    let claimed = sqlx::query(
        "INSERT INTO api_idempotency (user_id, key, request_hash, status, body, created_at) VALUES ($1, $2, $3, 0, '', $4) \
         ON CONFLICT (user_id, key) DO NOTHING",
    )
    .bind(user_id)
    .bind(key)
    .bind(request_hash)
    .bind(now())
    .execute(pool)
    .await?;
    if claimed.rows_affected() == 1 {
        return Ok(Earlier::New);
    }
    let row: Option<(String, i32, String)> = sqlx::query_as(
        "SELECT request_hash, status, body FROM api_idempotency WHERE user_id = $1 AND key = $2",
    )
    .bind(user_id)
    .bind(key)
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some((hash, _, _)) if hash != request_hash => Earlier::Conflict,
        // Still unanswered, or gone between the two statements (expired; a retry claims it).
        None | Some((_, 0, _)) => Earlier::InProgress,
        Some((_, status, body)) => Earlier::Answered { status: u16::try_from(status).unwrap_or(500), body },
    })
}

/// Stores the answer for a claimed idempotency key.
///
/// # Errors
/// The database error.
pub async fn remember(
    pool: &PgPool,
    user_id: i64,
    key: &str,
    status: u16,
    body: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE api_idempotency SET status = $1, body = $2 WHERE user_id = $3 AND key = $4 AND status = 0",
    )
    .bind(i32::from(status))
    .bind(body)
    .bind(user_id)
    .bind(key)
    .execute(pool)
    .await?;
    Ok(())
}

/// Gives a claimed key back (the request failed on the server's side; a retry may run).
///
/// # Errors
/// The database error.
pub async fn release(pool: &PgPool, user_id: i64, key: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM api_idempotency WHERE user_id = $1 AND key = $2 AND status = 0")
        .bind(user_id)
        .bind(key)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

    use super::*;

    #[test]
    fn a_signature_over_the_agreed_lines_verifies() {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        let spki = [&P256_SPKI_PREFIX[..], pair.public_key().as_ref()].concat();
        let point = p256_point(&spki).unwrap();
        let input = signing_input("POST", "/api/v1/projects/app/deploy", b"{}", "hnc_1", "hdk_1", "jti");
        assert!(
            String::from_utf8(input.clone()).unwrap().starts_with("halite-signed-request-v1\nPOST\n/api/v1/")
        );
        let sig = pair.sign(&rng, &input).unwrap();
        assert!(verifies(point, &input, sig.as_ref()));
        let other = signing_input("POST", "/api/v1/projects/app/rollback", b"{}", "hnc_1", "hdk_1", "jti");
        assert!(!verifies(point, &other, sig.as_ref()), "another path");
        assert!(p256_point(&spki[1..]).is_none());
        assert!(p256_point(&[&P256_SPKI_PREFIX[..], &[4u8; 64]].concat()).is_none(), "too short");
    }
}
