//! Changelogs (epic E8, story S2; D85 to D93): one per chain, shared by its stages, or one
//! per project outside a chain (D93). Releases arrive from CI, uploaded by
//! `halite-changelog publish` with the changelog's upload token, and are checked against
//! the same limits the command line applies ([`Release::check`]).
//!
//! - **Addressing:** a changelog's slug defaults to its chain's name, or the project's. A
//!   slug can't be another project's name unless that project is in the chain.
//! - **Tokens** belong to the changelog, so one CI token serves every stage. They're shown
//!   once and stored hashed.
//! - **Published versions are final:** an upload for a version that's already there is
//!   refused until an admin reopens it. `Unreleased` is replaced by every upload.
//! - Text from commits is stored as uploaded and must be escaped wherever it's shown.

use halite_auth::token;
use halite_changelog::model::{Invalid, Release};
use sqlx::{PgPool, Row};

use crate::ca::unix_now;

/// The version a CI upload uses for changes after the last tag; it's replaced every time.
pub const UNRELEASED: &str = "Unreleased";
/// Largest upload body.
pub const MAX_UPLOAD: usize = 1024 * 1024;
/// Upload failures kept per changelog.
pub const FAILURES_KEPT: i64 = 20;
/// Characters kept of a failure's reason.
pub const MAX_REASON: usize = 1000;
/// Upload tokens start with this, so they're recognisable in a secret scanner.
pub const UPLOAD_PREFIX: &str = "hdcu_";

/// A changelog, with what it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changelog {
    /// Database ID.
    pub id: i64,
    /// Its address name.
    pub slug: String,
    /// The chain's name, when it belongs to one.
    pub chain: Option<String>,
    /// The projects sharing it: the chain's stages in order, or the one project.
    pub projects: Vec<String>,
}

/// One release in a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseRow {
    /// The version.
    pub version: String,
    /// The tag's date, from the release.
    pub date: Option<String>,
    /// Number of entries.
    pub entries: i32,
    /// Number of breaking entries.
    pub breaking: i32,
    /// The upload token's name.
    pub uploaded_by: String,
    /// When it was uploaded.
    pub uploaded_at: i64,
    /// When an admin reopened it, if they did and CI hasn't uploaded it again yet.
    pub reopened_at: Option<i64>,
}

/// An upload that failed, as halite-changelog reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The version it was for.
    pub version: String,
    /// Why.
    pub reason: String,
    /// When.
    pub at: i64,
}

/// Why something couldn't be done.
#[derive(Debug, thiserror::Error)]
pub enum ChangelogError {
    /// No such project or changelog.
    #[error("not found")]
    NotFound,
    /// The slug is taken by another changelog, or is another project's name.
    #[error("{0}")]
    Slug(String),
    /// The release breaks the limits.
    #[error(transparent)]
    Invalid(#[from] Invalid),
    /// The body isn't a release.
    #[error("the body isn't a release: {0}")]
    Unreadable(String),
    /// The version is already published and hasn't been reopened.
    #[error("{0} is already published. An admin can reopen it to upload it again.")]
    Published(String),
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// A changelog query: what it belongs to and its projects, for one `WHERE` clause.
macro_rules! load_sql {
    ($where:literal) => {
        concat!(
            "SELECT l.id, l.slug, c.name AS chain, \
                    COALESCE((SELECT array_agg(p.name ORDER BY s.position) FROM chain_stages s \
                              JOIN projects p ON p.id = s.project_id WHERE s.chain_id = l.chain_id), \
                             ARRAY(SELECT name FROM projects WHERE id = l.project_id)) AS projects \
             FROM changelogs l LEFT JOIN chains c ON c.id = l.chain_id WHERE ",
            $where
        )
    };
}

async fn load(pool: &PgPool, sql: &'static str, arg: &str) -> Result<Option<Changelog>, sqlx::Error> {
    let row = sqlx::query(sql).bind(arg).fetch_optional(pool).await?;
    Ok(row.map(|r| Changelog {
        id: r.get("id"),
        slug: r.get("slug"),
        chain: r.get("chain"),
        projects: r.get::<Option<Vec<String>>, _>("projects").unwrap_or_default(),
    }))
}

/// The changelog with this slug.
///
/// # Errors
/// The database error.
pub async fn by_slug(pool: &PgPool, slug: &str) -> Result<Option<Changelog>, sqlx::Error> {
    load(pool, load_sql!("l.slug = $1"), slug).await
}

/// The changelog a project shows: its chain's, or its own (without creating one).
///
/// # Errors
/// The database error.
pub async fn of_project(pool: &PgPool, project: &str) -> Result<Option<Changelog>, sqlx::Error> {
    load(
        pool,
        load_sql!(
            "l.chain_id = (SELECT s.chain_id FROM chain_stages s JOIN projects p ON p.id = s.project_id WHERE p.name = $1) \
             OR l.project_id = (SELECT p.id FROM projects p WHERE p.name = $1 \
                                AND NOT EXISTS (SELECT 1 FROM chain_stages s WHERE s.project_id = p.id))"
        ),
        project,
    )
    .await
}

/// The changelog a project shows, created the first time it's needed (its slug is the
/// chain's name, or the project's).
///
/// # Errors
/// [`ChangelogError::NotFound`] for an unknown project, [`ChangelogError::Slug`] if the
/// default slug is taken, or the database error.
pub async fn ensure_for_project(pool: &PgPool, project: &str) -> Result<Changelog, ChangelogError> {
    if let Some(c) = of_project(pool, project).await? {
        return Ok(c);
    }
    let Some(p) = crate::projects::find(pool, project).await? else { return Err(ChangelogError::NotFound) };
    let chain = crate::chains::of_project(pool, project).await?;
    let (slug, chain_id, project_id) = match &chain {
        Some(c) => (c.name.clone(), Some(c.id), None),
        None => (p.name.clone(), None, Some(p.id)),
    };
    // A slug may equal a project's name only if that project shares this changelog.
    let members: Vec<String> = chain.as_ref().map_or_else(|| vec![p.name.clone()], |c| c.stages.clone());
    if !members.contains(&slug) && crate::projects::find(pool, &slug).await?.is_some() {
        return Err(ChangelogError::Slug(format!("{slug} is another project's name.")));
    }
    let inserted = sqlx::query(
        "INSERT INTO changelogs (slug, chain_id, project_id, created_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT DO NOTHING",
    )
    .bind(&slug)
    .bind(chain_id)
    .bind(project_id)
    .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
    .execute(pool)
    .await?;
    if inserted.rows_affected() == 0 {
        // Either someone created it meanwhile, or the slug belongs to another changelog.
        return of_project(pool, project)
            .await?
            .ok_or_else(|| ChangelogError::Slug(format!("Another changelog is already called {slug}.")));
    }
    of_project(pool, project).await?.ok_or(ChangelogError::NotFound)
}

/// Makes an upload token for a changelog and returns the secret (shown once).
///
/// # Errors
/// The database error (including a live token with the same name).
pub async fn add_upload_token(
    pool: &PgPool,
    changelog: i64,
    name: &str,
    by: &str,
) -> Result<String, sqlx::Error> {
    let secret = token::new_token(UPLOAD_PREFIX);
    sqlx::query(
        "INSERT INTO changelog_tokens (changelog_id, name, kind, token_hash, created_by, created_at) \
         VALUES ($1, $2, 'upload', $3, $4, $5)",
    )
    .bind(changelog)
    .bind(name)
    .bind(token::hash(&secret))
    .bind(by)
    .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
    .execute(pool)
    .await?;
    Ok(secret)
}

/// Revokes a changelog's live token by name; false if there was none.
///
/// # Errors
/// The database error.
pub async fn revoke_token(
    pool: &PgPool,
    changelog: i64,
    kind: &str,
    name: &str,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE changelog_tokens SET revoked_at = $1 \
         WHERE changelog_id = $2 AND kind = $3 AND name = $4 AND revoked_at IS NULL",
    )
    .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
    .bind(changelog)
    .bind(kind)
    .bind(name)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// A changelog's live tokens: (kind, name, made by, made at, last used).
///
/// # Errors
/// The database error.
pub async fn tokens(
    pool: &PgPool,
    changelog: i64,
) -> Result<Vec<(String, String, String, i64, Option<i64>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT kind, name, created_by, created_at, last_used_at FROM changelog_tokens \
         WHERE changelog_id = $1 AND revoked_at IS NULL ORDER BY kind, name",
    )
    .bind(changelog)
    .fetch_all(pool)
    .await
}

/// The changelog and token name an upload token belongs to, if it's live; marks it used.
///
/// # Errors
/// The database error.
pub async fn upload_token(pool: &PgPool, secret: &str) -> Result<Option<(i64, String)>, sqlx::Error> {
    if !secret.starts_with(UPLOAD_PREFIX) {
        return Ok(None);
    }
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    sqlx::query_as(
        "UPDATE changelog_tokens SET last_used_at = $2 \
         WHERE token_hash = $1 AND kind = 'upload' AND revoked_at IS NULL \
           AND (expires_at IS NULL OR expires_at > $2) \
         RETURNING changelog_id, name",
    )
    .bind(token::hash(secret))
    .bind(now)
    .fetch_optional(pool)
    .await
}

/// Reads and checks an uploaded body.
///
/// # Errors
/// [`ChangelogError::Unreadable`] or [`ChangelogError::Invalid`].
pub fn parse(body: &[u8]) -> Result<Release, ChangelogError> {
    let release: Release =
        serde_json::from_slice(body).map_err(|e| ChangelogError::Unreadable(e.to_string()))?;
    release.check()?;
    Ok(release)
}

/// Stores an uploaded release: a new version, `Unreleased` (always replaced), or a reopened
/// one. Returns whether it replaced an earlier upload.
///
/// # Errors
/// [`ChangelogError::Published`] for a published version that wasn't reopened, or the
/// database error.
pub async fn store(
    pool: &PgPool,
    changelog: i64,
    release: &Release,
    token_name: &str,
) -> Result<bool, ChangelogError> {
    let json = serde_json::to_string(release).map_err(|e| ChangelogError::Unreadable(e.to_string()))?;
    let entries = i32::try_from(release.entries.len()).unwrap_or(i32::MAX);
    let breaking = i32::try_from(release.entries.iter().filter(|e| e.breaking).count()).unwrap_or(i32::MAX);
    let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
    let mut tx = pool.begin().await?;
    let existing: Option<(Option<i64>,)> = sqlx::query_as(
        "SELECT reopened_at FROM changelog_releases WHERE changelog_id = $1 AND version = $2 FOR UPDATE",
    )
    .bind(changelog)
    .bind(&release.version)
    .fetch_optional(&mut *tx)
    .await?;
    let replaced = match existing {
        None => {
            sqlx::query(
                "INSERT INTO changelog_releases \
                 (changelog_id, version, release, entries, breaking, uploaded_by, uploaded_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(changelog)
            .bind(&release.version)
            .bind(&json)
            .bind(entries)
            .bind(breaking)
            .bind(token_name)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            false
        }
        Some((reopened,)) if reopened.is_some() || release.version == UNRELEASED => {
            sqlx::query(
                "UPDATE changelog_releases SET release = $3, entries = $4, breaking = $5, \
                 uploaded_by = $6, uploaded_at = $7, reopened_at = NULL \
                 WHERE changelog_id = $1 AND version = $2",
            )
            .bind(changelog)
            .bind(&release.version)
            .bind(&json)
            .bind(entries)
            .bind(breaking)
            .bind(token_name)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            true
        }
        Some(_) => return Err(ChangelogError::Published(release.version.clone())),
    };
    tx.commit().await?;
    Ok(replaced)
}

/// Lets CI upload a published version again (an admin's action, audited by the caller);
/// false if there's no such version.
///
/// # Errors
/// The database error.
pub async fn reopen(pool: &PgPool, changelog: i64, version: &str) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE changelog_releases SET reopened_at = $3 WHERE changelog_id = $1 AND version = $2",
    )
    .bind(changelog)
    .bind(version)
    .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
    .execute(pool)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// Records an upload failure, keeping the last [`FAILURES_KEPT`].
///
/// # Errors
/// The database error.
pub async fn record_failure(
    pool: &PgPool,
    changelog: i64,
    version: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    let clean = |s: &str, max: usize| -> String {
        s.chars().filter(|c| !c.is_control() || *c == ' ').take(max).collect()
    };
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO changelog_upload_failures (changelog_id, version, reason, at) VALUES ($1, $2, $3, $4)",
    )
    .bind(changelog)
    .bind(clean(version, halite_changelog::model::limits::VERSION))
    .bind(clean(reason, MAX_REASON))
    .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM changelog_upload_failures WHERE changelog_id = $1 AND id NOT IN \
         (SELECT id FROM changelog_upload_failures WHERE changelog_id = $1 ORDER BY id DESC LIMIT $2)",
    )
    .bind(changelog)
    .bind(FAILURES_KEPT)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The latest failure, if it's newer than the latest upload (so it still matters).
///
/// # Errors
/// The database error.
pub async fn last_failure(pool: &PgPool, changelog: i64) -> Result<Option<Failure>, sqlx::Error> {
    let row: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT f.version, f.reason, f.at FROM changelog_upload_failures f WHERE f.changelog_id = $1 \
         AND f.at >= COALESCE((SELECT max(uploaded_at) FROM changelog_releases WHERE changelog_id = $1), 0) \
         ORDER BY f.id DESC LIMIT 1",
    )
    .bind(changelog)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(version, reason, at)| Failure { version, reason, at }))
}

/// A changelog's releases, newest upload first (`Unreleased` included).
///
/// # Errors
/// The database error.
pub async fn releases(pool: &PgPool, changelog: i64) -> Result<Vec<ReleaseRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT version, release::json->>'date' AS date, entries, breaking, uploaded_by, uploaded_at, reopened_at \
         FROM changelog_releases WHERE changelog_id = $1 ORDER BY uploaded_at DESC, id DESC",
    )
    .bind(changelog)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| ReleaseRow {
            version: r.get("version"),
            date: r.get("date"),
            entries: r.get("entries"),
            breaking: r.get("breaking"),
            uploaded_by: r.get("uploaded_by"),
            uploaded_at: r.get("uploaded_at"),
            reopened_at: r.get("reopened_at"),
        })
        .collect())
}

/// One release as uploaded, with its list row.
///
/// # Errors
/// The database error.
pub async fn release(
    pool: &PgPool,
    changelog: i64,
    version: &str,
) -> Result<Option<(ReleaseRow, String)>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT version, release, release::json->>'date' AS date, entries, breaking, uploaded_by, uploaded_at, reopened_at \
         FROM changelog_releases WHERE changelog_id = $1 AND version = $2",
    )
    .bind(changelog)
    .bind(version)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| {
        (
            ReleaseRow {
                version: r.get("version"),
                date: r.get("date"),
                entries: r.get("entries"),
                breaking: r.get("breaking"),
                uploaded_by: r.get("uploaded_by"),
                uploaded_at: r.get("uploaded_at"),
                reopened_at: r.get("reopened_at"),
            },
            r.get("release"),
        )
    }))
}
