//! A project's deployable versions: the `vX.Y.Z` tags (and `vX.Y.Z-rc.N` candidates)
//! every one of its image repositories has, read from the registry, cached for [`FRESH_FOR`], refreshed on demand (at most
//! every [`MIN_REFRESH`]) or by a signed registry webhook. If a refresh fails, the last
//! good list is kept and the error shown with it.

use std::time::Duration;

use halite_deploy_proto::Version;
use sqlx::PgPool;

use crate::ca::unix_now;
use crate::registry::{ImageRef, RegistryClient};
use crate::secrets::Sealer;

/// How long a version list is used without asking the registry again.
pub const FRESH_FOR: Duration = Duration::from_mins(5);
/// The shortest interval between two registry reads for a project.
pub const MIN_REFRESH: Duration = Duration::from_secs(10);

/// A project's versions as last read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Versions {
    /// Deployable releases, newest first.
    pub versions: Vec<Version>,
    /// Why the last read failed, if it did.
    pub error: Option<String>,
    /// When the registry was last read (Unix seconds).
    pub fetched_at: Option<i64>,
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

fn secs(d: Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

/// Stores credentials for a registry host (replacing earlier ones).
///
/// # Errors
/// The database error.
pub async fn set_credentials(
    pool: &PgPool,
    keys: &Sealer,
    host: &str,
    username: &str,
    secret: &str,
) -> Result<(), sqlx::Error> {
    let boxed = keys.seal(&format!("registry:{host}"), secret.as_bytes());
    sqlx::query(
        "INSERT INTO registry_credentials (host, username, secret, updated_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (host) DO UPDATE SET username = excluded.username, secret = excluded.secret, updated_at = excluded.updated_at",
    )
    .bind(host)
    .bind(username)
    .bind(boxed)
    .bind(now())
    .execute(pool)
    .await?;
    Ok(())
}

/// Removes a registry host's credentials; true if there were any.
///
/// # Errors
/// The database error.
pub async fn remove_credentials(pool: &PgPool, host: &str) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM registry_credentials WHERE host = $1")
        .bind(host)
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

/// Hosts with credentials, and their usernames.
///
/// # Errors
/// The database error.
pub async fn credential_hosts(pool: &PgPool) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as("SELECT host, username FROM registry_credentials ORDER BY host").fetch_all(pool).await
}

async fn credentials(pool: &PgPool, keys: Option<&Sealer>, host: &str) -> Option<(String, String)> {
    let keys = keys?;
    let row: Option<(String, Vec<u8>)> =
        sqlx::query_as("SELECT username, secret FROM registry_credentials WHERE host = $1")
            .bind(host)
            .fetch_optional(pool)
            .await
            .ok()?;
    let (user, boxed) = row?;
    let secret = keys.open(&format!("registry:{host}"), &boxed)?;
    Some((user, String::from_utf8(secret).ok()?))
}

async fn cached(pool: &PgPool, project_id: i64) -> Option<Versions> {
    let row: Option<(String, Option<String>, i64)> =
        sqlx::query_as("SELECT versions, error, fetched_at FROM version_cache WHERE project_id = $1")
            .bind(project_id)
            .fetch_optional(pool)
            .await
            .ok()?;
    let (json, error, fetched_at) = row?;
    let names: Vec<String> = serde_json::from_str(&json).unwrap_or_default();
    Some(Versions {
        versions: names.iter().filter_map(|v| v.parse().ok()).collect(),
        error,
        fetched_at: Some(fetched_at),
    })
}

/// The project's versions: from the cache while fresh, else (or with `force`) read from
/// the registry and cached. Candidate versions are left out unless `candidates` (see
/// `chains::accepts_candidates`).
pub async fn get(
    pool: &PgPool,
    client: &RegistryClient,
    keys: Option<&Sealer>,
    project_id: i64,
    images: &[String],
    force: bool,
    candidates: bool,
) -> Versions {
    let mut found = read(pool, client, keys, project_id, images, force, false).await;
    if !candidates {
        found.versions.retain(|v| !v.is_candidate());
    }
    found
}

/// The versions last read for a project, candidates included, without asking the
/// registry; `None` if it was never read.
pub async fn known(pool: &PgPool, project_id: i64) -> Option<Vec<Version>> {
    cached(pool, project_id).await.map(|c| c.versions)
}

/// Reads the registry now, even within [`MIN_REFRESH`] of the last read: for the signed
/// registry webhook, which reports that something was just published. Every version,
/// candidates included.
pub async fn read_now(
    pool: &PgPool,
    client: &RegistryClient,
    keys: Option<&Sealer>,
    project_id: i64,
    images: &[String],
) -> Versions {
    read(pool, client, keys, project_id, images, true, true).await
}

/// [`get`] with every version, candidates included.
async fn read(
    pool: &PgPool,
    client: &RegistryClient,
    keys: Option<&Sealer>,
    project_id: i64,
    images: &[String],
    force: bool,
    now_even_if_recent: bool,
) -> Versions {
    let previous = cached(pool, project_id).await;
    if let Some(c) = &previous {
        let age = now() - c.fetched_at.unwrap_or(0);
        if !now_even_if_recent && ((!force && age < secs(FRESH_FOR)) || age < secs(MIN_REFRESH)) {
            return c.clone();
        }
    }
    if images.is_empty() {
        return Versions {
            error: Some("no image repositories are set for this project".into()),
            ..Versions::default()
        };
    }
    let mut lists = Vec::with_capacity(images.len());
    let mut error = None;
    for image in images {
        let creds = match ImageRef::parse(image) {
            Some(r) => credentials(pool, keys, &r.credentials_host).await,
            None => None,
        };
        match client.tags(image, creds.as_ref().map(|(u, s)| (u.as_str(), s.as_str()))).await {
            Ok(tags) => lists.push(tags),
            Err(e) => {
                error = Some(e.to_string());
                break;
            }
        }
    }
    let result = match error {
        None => {
            Versions { versions: crate::registry::deployable(&lists), error: None, fetched_at: Some(now()) }
        }
        Some(e) => Versions {
            versions: previous.map_or_else(Vec::new, |p| p.versions),
            error: Some(e),
            fetched_at: Some(now()),
        },
    };
    let names: Vec<String> = result.versions.iter().map(ToString::to_string).collect();
    let stored = sqlx::query(
        "INSERT INTO version_cache (project_id, versions, error, fetched_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (project_id) DO UPDATE SET versions = excluded.versions, error = excluded.error, fetched_at = excluded.fetched_at",
    )
    .bind(project_id)
    .bind(serde_json::to_string(&names).unwrap_or_else(|_| "[]".into()))
    .bind(&result.error)
    .bind(now())
    .execute(pool)
    .await;
    if let Err(e) = stored {
        tracing::warn!("cannot cache versions of project #{project_id}: {e}");
    }
    result
}

/// Creates (replacing any earlier one) the project's webhook secret and returns it.
///
/// # Errors
/// The database error.
pub async fn new_webhook_secret(
    pool: &PgPool,
    keys: &Sealer,
    project_id: i64,
) -> Result<String, sqlx::Error> {
    let secret = halite_auth::token::hex(&halite_auth::token::random::<32>());
    let sealed = keys.seal(&format!("webhook:{project_id}"), secret.as_bytes());
    sqlx::query("UPDATE projects SET webhook_secret = $1 WHERE id = $2")
        .bind(sealed)
        .bind(project_id)
        .execute(pool)
        .await?;
    Ok(secret)
}

/// Whether a webhook body is signed with the project's secret: GitHub's
/// `X-Hub-Signature-256: sha256=<hex>` or Forgejo/Gitea's `X-Forgejo-Signature` /
/// `X-Gitea-Signature: <hex>`, checked in constant time.
pub async fn webhook_signed(
    pool: &PgPool,
    keys: &Sealer,
    project_id: i64,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> bool {
    let Ok(Some((Some(sealed),))) =
        sqlx::query_as::<_, (Option<Vec<u8>>,)>("SELECT webhook_secret FROM projects WHERE id = $1")
            .bind(project_id)
            .fetch_optional(pool)
            .await
    else {
        return false;
    };
    let Some(secret) = keys.open(&format!("webhook:{project_id}"), &sealed) else { return false };
    let given = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("sha256="))
        .or_else(|| headers.get("x-forgejo-signature").and_then(|v| v.to_str().ok()))
        .or_else(|| headers.get("x-gitea-signature").and_then(|v| v.to_str().ok()));
    let Some(hex) = given else { return false };
    let Some(tag) = decode_hex(hex.trim()) else { return false };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret);
    ring::hmac::verify(&key, body, &tag).is_ok()
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() > 128 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_decoding() {
        assert_eq!(decode_hex("00ff10").unwrap(), [0, 255, 16]);
        assert!(decode_hex("0").is_none() && decode_hex("zz").is_none());
    }
}
