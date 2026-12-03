//! The database: the control plane's own PostgreSQL database (decision D38), named by
//! `database_url` in the configuration, with migrations embedded in the binary and applied
//! at start. The data directory still holds the internal CA and `secret.key`.

use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

pub use halite_db::PgPool;

/// The database couldn't be opened or migrated.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The data directory couldn't be created.
    #[error("cannot create the data directory {path}: {source}")]
    Dir {
        /// The directory.
        path: std::path::PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The URL isn't usable.
    #[error(transparent)]
    Url(#[from] halite_db::UrlError),
    /// PostgreSQL refused the connection.
    #[error("cannot connect to the database: {0}")]
    Open(#[from] sqlx::Error),
    /// A migration failed.
    #[error("cannot migrate the database: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

/// Makes sure the data directory exists (0700), connects to `database_url` and applies
/// pending migrations.
///
/// # Errors
/// [`DbError`] if the directory, connection or migrations fail.
pub async fn open(data_dir: &Path, database_url: &str) -> Result<PgPool, DbError> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data_dir)
        .map_err(|source| DbError::Dir { path: data_dir.to_owned(), source })?;
    let pool = halite_db::connect(halite_db::options(database_url, "halite-deploy")?).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

/// A cheap query proving the database answers.
///
/// # Errors
/// The database error, if it doesn't.
pub async fn ping(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1").execute(pool).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[tokio::test]
    async fn opens_migrates_and_reopens() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("data");
        let url = halite_db::testing::database_url().await;
        let pool = open(&dir, &url).await.unwrap();
        ping(&pool).await.unwrap();
        let (created,): (String,) = sqlx::query_as("SELECT value FROM settings WHERE key = 'created_at'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(created.ends_with('Z'));
        pool.close().await;
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        let again = open(&dir, &url).await.unwrap();
        ping(&again).await.unwrap();
    }

    /// sqlx records each applied migration's checksum and refuses to start when a file
    /// changed, so applied migrations are never edited, not even their comments (the
    /// rename to Halite Deploy left their old wording on purpose).
    #[test]
    fn applied_migrations_are_unchanged() {
        let files = [
            (
                include_str!("../migrations/0001_schema.sql"),
                "f8f52b9f44b761df40a7d3ca85b2d029b20bf1dd115aa6ae7bce0602cd33e5fb",
            ),
            (
                include_str!("../migrations/0002_audit.sql"),
                "0d9fe49cbdd19431702a02d33fc3cecfb3a645c44f47b279af1b6fd1748e638f",
            ),
            (
                include_str!("../migrations/0003_device_keys.sql"),
                "e3bd1376df07cfebc6fe4327e347b4bdc2e032b988607bdc99720dd8e13bd872",
            ),
            (
                include_str!("../migrations/0004_chains.sql"),
                "cb175cdda1ae279a265ee29ea5f3e8a2a32a78088dfa169b946fd8c9fcc0a34d",
            ),
            (
                include_str!("../migrations/0005_candidates.sql"),
                "c1430f6bb2051e32a0c079985cb4f46371002416cec4299ad9ac51f0bf221226",
            ),
            (
                include_str!("../migrations/0006_project_status.sql"),
                "863e9f22a60f90886db0139b680b57f127534ec874a6bc6bcfad5301d72736a3",
            ),
        ];
        for (i, (text, sum)) in files.iter().enumerate() {
            assert_eq!(crate::ca::sha256_hex(text.as_bytes()), *sum, "migration {} changed", i + 1);
        }
    }

    #[test]
    fn the_audit_migration_is_the_shared_schema() {
        assert_eq!(include_str!("../migrations/0002_audit.sql"), crate::audit::SCHEMA);
    }
}
