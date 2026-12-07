//! The agent registry: which servers may connect, their enrolment tokens and current
//! certificates.
//!
//! An agent is recognised by its current certificate's SHA-256 fingerprint. Enrolling
//! again or renewing replaces the fingerprint, so an older certificate stops working at
//! once; revoking marks the agent so no certificate of it is accepted. Enrolment tokens
//! are random, single-use, valid 15 minutes, and stored only as hashes.

use std::time::Duration;

use halite_deploy_proto::{ProjectName, Token};
use sqlx::PgPool;

use crate::ca::{Ca, CaError, Issued, hex, random_bytes, sha256_hex, unix_now};

/// How long an enrolment token stays valid.
pub const TOKEN_LIFETIME: Duration = Duration::from_mins(15);

/// One registered agent.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AgentRow {
    /// Database ID.
    pub id: i64,
    /// Its name (e.g. `vclubroom-prod`).
    pub name: String,
    /// When it was added.
    pub created_at: i64,
    /// When it last enrolled, if ever.
    pub enrolled_at: Option<i64>,
    /// SHA-256 of its current certificate.
    pub cert_fingerprint: Option<String>,
    /// When its current certificate expires.
    pub cert_not_after: Option<i64>,
    /// When it was revoked, if it was.
    pub revoked_at: Option<i64>,
    /// When it was last connected.
    pub last_seen_at: Option<i64>,
    /// The address it last connected from.
    pub last_address: Option<String>,
    /// The agent version it reported.
    pub agent_version: Option<String>,
    /// The projects it reported, as a JSON array.
    pub projects: String,
}

/// A registry operation failed.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// An agent with this name already exists.
    #[error("an agent named {0} already exists")]
    Exists(String),
    /// No agent has this name.
    #[error("no agent named {0}")]
    NotFound(String),
    /// The agent was revoked.
    #[error("agent {0} is revoked")]
    Revoked(String),
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Enrolment or renewal was refused.
#[derive(Debug, thiserror::Error)]
pub enum EnrolError {
    /// The token doesn't exist, was used, expired, or belongs to a revoked agent. The
    /// agent is told only this, never which.
    #[error("invalid or expired enrolment token")]
    Invalid,
    /// The certificate request was unusable.
    #[error("{0}")]
    Request(#[from] CaError),
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// `SELECT <every AgentRow column> FROM agents <rest>`, as a compile-time string (sqlx
/// refuses SQL built at run time).
macro_rules! select_agents {
    ($rest:literal) => {
        concat!(
            "SELECT id, name, created_at, enrolled_at, cert_fingerprint, cert_not_after, revoked_at, ",
            "last_seen_at, last_address, agent_version, projects FROM agents ",
            $rest
        )
    };
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

fn new_token() -> Token {
    format!("{}{}", Token::PREFIX, hex(&random_bytes::<32>())).parse().expect("valid token format")
}

/// Adds an agent and returns its first enrolment token.
///
/// # Errors
/// [`AgentError::Exists`] if the name is taken.
pub async fn add(pool: &PgPool, name: &ProjectName) -> Result<Token, AgentError> {
    let inserted = sqlx::query("INSERT INTO agents (name, created_at) VALUES ($1, $2)")
        .bind(name.as_str())
        .bind(now())
        .execute(pool)
        .await;
    match inserted {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(AgentError::Exists(name.to_string()));
        }
        other => {
            other?;
        }
    }
    token(pool, name).await
}

/// Issues a new enrolment token for an existing agent (to enrol it again, e.g. after
/// reinstalling the server). Earlier unused tokens for it stop working.
///
/// # Errors
/// [`AgentError::NotFound`] or [`AgentError::Revoked`].
pub async fn token(pool: &PgPool, name: &ProjectName) -> Result<Token, AgentError> {
    let agent = find(pool, name).await?;
    if agent.revoked_at.is_some() {
        return Err(AgentError::Revoked(agent.name));
    }
    let token = new_token();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM enrolment_tokens WHERE agent_id = $1 AND used_at IS NULL")
        .bind(agent.id)
        .execute(&mut *tx)
        .await?;
    let lifetime = i64::try_from(TOKEN_LIFETIME.as_secs()).unwrap_or(i64::MAX);
    sqlx::query(
        "INSERT INTO enrolment_tokens (token_hash, agent_id, created_at, expires_at) VALUES ($1, $2, $3, $4)",
    )
    .bind(sha256_hex(token.expose().as_bytes()))
    .bind(agent.id)
    .bind(now())
    .bind(now() + lifetime)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(token)
}

/// The agent with this name.
///
/// # Errors
/// [`AgentError::NotFound`].
pub async fn find(pool: &PgPool, name: &ProjectName) -> Result<AgentRow, AgentError> {
    sqlx::query_as::<_, AgentRow>(select_agents!("WHERE name = $1"))
        .bind(name.as_str())
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AgentError::NotFound(name.to_string()))
}

/// Every agent, by name.
///
/// # Errors
/// [`AgentError::Db`].
pub async fn list(pool: &PgPool) -> Result<Vec<AgentRow>, AgentError> {
    Ok(sqlx::query_as::<_, AgentRow>(select_agents!("ORDER BY name")).fetch_all(pool).await?)
}

/// Revokes an agent: no certificate of it is accepted any more, and its unused
/// tokens are deleted. A connected agent is disconnected by the hub within seconds.
///
/// # Errors
/// [`AgentError::NotFound`].
pub async fn revoke(pool: &PgPool, name: &ProjectName) -> Result<(), AgentError> {
    let agent = find(pool, name).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE agents SET revoked_at = coalesce(revoked_at, $1) WHERE id = $2")
        .bind(now())
        .bind(agent.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM enrolment_tokens WHERE agent_id = $1 AND used_at IS NULL")
        .bind(agent.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Enrols an agent: checks the one-time token, signs a certificate for the request's
/// key, records its fingerprint (replacing any earlier one) and uses up the token,
/// all in one transaction. Returns the agent's name and the certificate.
///
/// # Errors
/// [`EnrolError::Invalid`] for any token problem, [`EnrolError::Request`] for a bad request.
pub async fn enrol(
    pool: &PgPool,
    ca: &Ca,
    token: &Token,
    csr: &str,
    from: &str,
) -> Result<(String, Issued), EnrolError> {
    let hash = sha256_hex(token.expose().as_bytes());
    let mut tx = pool.begin().await?;
    let row: Option<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT a.id, a.name, a.revoked_at FROM enrolment_tokens t JOIN agents a ON a.id = t.agent_id \
         WHERE t.token_hash = $1 AND t.used_at IS NULL AND t.expires_at > $2",
    )
    .bind(&hash)
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, name, None)) = row else { return Err(EnrolError::Invalid) };
    let issued = ca.sign_agent(csr, &name)?;
    let used = sqlx::query(
        "UPDATE enrolment_tokens SET used_at = $1, used_from = $2 WHERE token_hash = $3 AND used_at IS NULL",
    )
    .bind(now())
    .bind(from)
    .bind(&hash)
    .execute(&mut *tx)
    .await?;
    if used.rows_affected() != 1 {
        return Err(EnrolError::Invalid); // used concurrently
    }
    store_certificate(&mut tx, id, &issued, true).await?;
    tx.commit().await?;
    Ok((name, issued))
}

/// Signs a fresh certificate for an authenticated agent (a new key is allowed: the
/// current certificate proved who it is) and makes it the only one accepted.
///
/// # Errors
/// [`EnrolError::Invalid`] if the agent was revoked meanwhile, [`EnrolError::Request`] for a bad request.
pub async fn renew(pool: &PgPool, ca: &Ca, agent: &AgentRow, csr: &str) -> Result<Issued, EnrolError> {
    let mut tx = pool.begin().await?;
    let revoked: Option<(Option<i64>,)> = sqlx::query_as("SELECT revoked_at FROM agents WHERE id = $1")
        .bind(agent.id)
        .fetch_optional(&mut *tx)
        .await?;
    if !matches!(revoked, Some((None,))) {
        return Err(EnrolError::Invalid);
    }
    let issued = ca.sign_agent(csr, &agent.name)?;
    store_certificate(&mut tx, agent.id, &issued, false).await?;
    tx.commit().await?;
    Ok(issued)
}

async fn store_certificate(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: i64,
    issued: &Issued,
    enrolling: bool,
) -> Result<(), sqlx::Error> {
    let not_after = i64::try_from(issued.not_after).unwrap_or(i64::MAX);
    let sql = if enrolling {
        "UPDATE agents SET cert_fingerprint = $1, cert_serial = $2, cert_not_after = $3, enrolled_at = $4 WHERE id = $5"
    } else {
        "UPDATE agents SET cert_fingerprint = $1, cert_serial = $2, cert_not_after = $3, enrolled_at = coalesce(enrolled_at, $4) WHERE id = $5"
    };
    sqlx::query(sql)
        .bind(&issued.fingerprint)
        .bind(&issued.serial)
        .bind(not_after)
        .bind(now())
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The agent whose current, unrevoked certificate has this fingerprint.
///
/// # Errors
/// [`AgentError::Db`].
pub async fn authenticate(pool: &PgPool, fingerprint: &str) -> Result<Option<AgentRow>, AgentError> {
    Ok(sqlx::query_as::<_, AgentRow>(select_agents!("WHERE cert_fingerprint = $1 AND revoked_at IS NULL"))
        .bind(fingerprint)
        .fetch_optional(pool)
        .await?)
}

/// Records what an agent said in its hello and where it connected from.
///
/// # Errors
/// [`AgentError::Db`].
pub async fn connected(
    pool: &PgPool,
    id: i64,
    address: &str,
    version: &str,
    projects: &[ProjectName],
) -> Result<(), AgentError> {
    let projects = serde_json::to_string(&projects.iter().map(ProjectName::as_str).collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "UPDATE agents SET last_seen_at = $1, last_address = $2, agent_version = $3, projects = $4 WHERE id = $5",
    )
    .bind(now())
    .bind(address)
    .bind(version)
    .bind(projects)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records which of an agent's projects accept candidate versions (from its hello;
/// names it doesn't also list as projects are dropped).
///
/// # Errors
/// [`AgentError::Db`].
pub async fn set_candidates(
    pool: &PgPool,
    id: i64,
    projects: &[ProjectName],
    candidates: &[ProjectName],
) -> Result<(), AgentError> {
    let names: Vec<&str> =
        candidates.iter().filter(|c| projects.contains(c)).map(ProjectName::as_str).collect();
    sqlx::query("UPDATE agents SET candidates = $1 WHERE id = $2")
        .bind(serde_json::to_string(&names).unwrap_or_else(|_| "[]".into()))
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Whether this agent declared that this project accepts candidate versions.
///
/// # Errors
/// The database error.
pub async fn accepts_candidates(pool: &PgPool, id: i64, project: &str) -> Result<bool, sqlx::Error> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT candidates FROM agents WHERE id = $1 AND revoked_at IS NULL")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(row
        .and_then(|(json,)| serde_json::from_str::<Vec<String>>(&json).ok())
        .is_some_and(|names| names.iter().any(|n| n == project)))
}

/// Records which of the agent's projects take data refreshes (`refresh_data = true`, E7-S5),
/// keeping only projects it reports.
///
/// # Errors
/// [`AgentError::Db`].
pub async fn set_refresh_data(
    pool: &PgPool,
    id: i64,
    projects: &[ProjectName],
    declared: &[ProjectName],
) -> Result<(), AgentError> {
    let names: Vec<&str> =
        declared.iter().filter(|c| projects.contains(c)).map(ProjectName::as_str).collect();
    sqlx::query("UPDATE agents SET refresh_data = $1 WHERE id = $2")
        .bind(serde_json::to_string(&names).unwrap_or_else(|_| "[]".into()))
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Records the project definitions from an agent's hello (epic F1, story S1); definitions
/// of projects it doesn't also list are dropped. Returns the projects whose images changed,
/// with their old and new images, for the audit log: a server's config can change which
/// registry repositories a project's versions are read from.
///
/// # Errors
/// [`AgentError::Db`].
pub async fn set_definitions(
    pool: &PgPool,
    id: i64,
    projects: &[ProjectName],
    definitions: &[halite_deploy_proto::ProjectDefinition],
) -> Result<Vec<String>, AgentError> {
    use halite_deploy_proto::ProjectDefinition;
    let kept: Vec<&ProjectDefinition> = definitions.iter().filter(|d| projects.contains(&d.name)).collect();
    let (before,): (String,) =
        sqlx::query_as("SELECT definitions FROM agents WHERE id = $1").bind(id).fetch_one(pool).await?;
    let before: Vec<ProjectDefinition> = serde_json::from_str(&before).unwrap_or_default();
    let images_of = |defs: &[&ProjectDefinition], name: &ProjectName| -> Vec<String> {
        defs.iter()
            .find(|d| &d.name == name)
            .map_or_else(Vec::new, |d| d.images.iter().map(ToString::to_string).collect())
    };
    let before_refs: Vec<&ProjectDefinition> = before.iter().collect();
    let mut names: Vec<&ProjectName> =
        kept.iter().map(|d| &d.name).chain(before.iter().map(|d| &d.name)).collect();
    names.sort();
    names.dedup();
    let changes = names
        .into_iter()
        .filter_map(|name| {
            let (old, new) = (images_of(&before_refs, name), images_of(&kept, name));
            (old != new).then(|| {
                let show = |v: &[String]| {
                    if v.is_empty() { "none (Halite Deploy's own)".to_owned() } else { v.join(", ") }
                };
                format!("project {name}: images {} → {}", show(&old), show(&new))
            })
        })
        .collect();
    sqlx::query("UPDATE agents SET definitions = $1 WHERE id = $2")
        .bind(serde_json::to_string(&kept).unwrap_or_else(|_| "[]".into()))
        .bind(id)
        .execute(pool)
        .await?;
    Ok(changes)
}

/// Records one project's definition after an app changed it (story S2), keeping the
/// others. Returns the image changes, like [`set_definitions`].
///
/// # Errors
/// [`AgentError::Db`].
pub async fn put_definition(
    pool: &PgPool,
    id: i64,
    definition: &halite_deploy_proto::ProjectDefinition,
) -> Result<Vec<String>, AgentError> {
    use halite_deploy_proto::ProjectDefinition;
    let (stored,): (String,) =
        sqlx::query_as("SELECT definitions FROM agents WHERE id = $1").bind(id).fetch_one(pool).await?;
    let mut all: Vec<ProjectDefinition> = serde_json::from_str(&stored).unwrap_or_default();
    all.retain(|d| d.name != definition.name);
    all.push(definition.clone());
    let names: Vec<ProjectName> = all.iter().map(|d| d.name.clone()).collect();
    set_definitions(pool, id, &names, &all).await
}

/// Whether this agent declared that this project takes data refreshes.
///
/// # Errors
/// The database error.
pub async fn takes_refresh_data(pool: &PgPool, id: i64, project: &str) -> Result<bool, sqlx::Error> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT refresh_data FROM agents WHERE id = $1 AND revoked_at IS NULL")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(row
        .and_then(|(json,)| serde_json::from_str::<Vec<String>>(&json).ok())
        .is_some_and(|names| names.iter().any(|n| n == project)))
}

/// Records that an agent is still connected.
///
/// # Errors
/// [`AgentError::Db`].
pub async fn seen(pool: &PgPool, id: i64) -> Result<(), AgentError> {
    sqlx::query("UPDATE agents SET last_seen_at = $1 WHERE id = $2")
        .bind(now())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};

    use super::*;
    use crate::db;

    fn csr() -> String {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        CertificateParams::default().serialize_request(&key).unwrap().pem().unwrap()
    }

    async fn setup() -> (tempfile::TempDir, PgPool, Ca) {
        let dir = tempfile::tempdir().unwrap();
        let pool =
            db::open(&dir.path().join("data"), &halite_db::testing::database_url().await).await.unwrap();
        let ca = Ca::load_or_create(&dir.path().join("data"), "halite.test").unwrap();
        (dir, pool, ca)
    }

    fn name(s: &str) -> ProjectName {
        s.parse().unwrap()
    }

    #[tokio::test]
    async fn enrol_once_then_authenticate_by_fingerprint() {
        let (_d, pool, ca) = setup().await;
        let token = add(&pool, &name("prod")).await.unwrap();
        assert!(matches!(add(&pool, &name("prod")).await, Err(AgentError::Exists(_))));
        let (agent, issued) = enrol(&pool, &ca, &token, &csr(), "203.0.113.5:4000").await.unwrap();
        assert_eq!(agent, "prod");
        let row = authenticate(&pool, &issued.fingerprint).await.unwrap().unwrap();
        assert_eq!(row.name, "prod");
        assert!(row.enrolled_at.is_some());
        assert!(
            matches!(enrol(&pool, &ca, &token, &csr(), "x").await, Err(EnrolError::Invalid)),
            "single use"
        );
        let stored: (String, Option<String>) =
            sqlx::query_as("SELECT token_hash, used_from FROM enrolment_tokens")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_ne!(stored.0, token.expose(), "only the hash is stored");
        assert_eq!(stored.1.as_deref(), Some("203.0.113.5:4000"));
    }

    #[tokio::test]
    async fn expired_unknown_and_revoked_tokens_all_look_the_same() {
        let (_d, pool, ca) = setup().await;
        let token = add(&pool, &name("prod")).await.unwrap();
        sqlx::query("UPDATE enrolment_tokens SET expires_at = 0").execute(&pool).await.unwrap();
        assert!(matches!(enrol(&pool, &ca, &token, &csr(), "x").await, Err(EnrolError::Invalid)));
        let unknown = new_token();
        assert!(matches!(enrol(&pool, &ca, &unknown, &csr(), "x").await, Err(EnrolError::Invalid)));
        let fresh = token_for(&pool, "prod").await;
        revoke(&pool, &name("prod")).await.unwrap();
        assert!(matches!(enrol(&pool, &ca, &fresh, &csr(), "x").await, Err(EnrolError::Invalid)));
        assert!(matches!(super::token(&pool, &name("prod")).await, Err(AgentError::Revoked(_))));
    }

    async fn token_for(pool: &PgPool, n: &str) -> Token {
        super::token(pool, &name(n)).await.unwrap()
    }

    #[tokio::test]
    async fn a_new_token_replaces_unused_ones_and_reenrolment_replaces_the_certificate() {
        let (_d, pool, ca) = setup().await;
        let first = add(&pool, &name("prod")).await.unwrap();
        let second = token_for(&pool, "prod").await;
        assert!(matches!(enrol(&pool, &ca, &first, &csr(), "x").await, Err(EnrolError::Invalid)), "replaced");
        let (_, old) = enrol(&pool, &ca, &second, &csr(), "x").await.unwrap();
        let third = token_for(&pool, "prod").await;
        let (_, new) = enrol(&pool, &ca, &third, &csr(), "x").await.unwrap();
        assert!(
            authenticate(&pool, &old.fingerprint).await.unwrap().is_none(),
            "old certificate no longer accepted"
        );
        assert!(authenticate(&pool, &new.fingerprint).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn renewal_and_revocation() {
        let (_d, pool, ca) = setup().await;
        let token = add(&pool, &name("prod")).await.unwrap();
        let (_, first) = enrol(&pool, &ca, &token, &csr(), "x").await.unwrap();
        let row = authenticate(&pool, &first.fingerprint).await.unwrap().unwrap();
        let renewed = renew(&pool, &ca, &row, &csr()).await.unwrap();
        assert!(authenticate(&pool, &first.fingerprint).await.unwrap().is_none());
        assert!(authenticate(&pool, &renewed.fingerprint).await.unwrap().is_some());
        revoke(&pool, &name("prod")).await.unwrap();
        assert!(authenticate(&pool, &renewed.fingerprint).await.unwrap().is_none());
        assert!(matches!(renew(&pool, &ca, &row, &csr()).await, Err(EnrolError::Invalid)));
        let listed = list(&pool).await.unwrap();
        assert!(listed[0].revoked_at.is_some());
    }

    #[tokio::test]
    async fn hello_details_are_recorded() {
        let (_d, pool, ca) = setup().await;
        let token = add(&pool, &name("prod")).await.unwrap();
        let (_, issued) = enrol(&pool, &ca, &token, &csr(), "x").await.unwrap();
        let row = authenticate(&pool, &issued.fingerprint).await.unwrap().unwrap();
        connected(&pool, row.id, "203.0.113.5:4000", "0.1.0", &[name("vclubroom")]).await.unwrap();
        let row = find(&pool, &name("prod")).await.unwrap();
        assert_eq!(row.projects, r#"["vclubroom"]"#);
        assert_eq!(row.agent_version.as_deref(), Some("0.1.0"));
    }
}
