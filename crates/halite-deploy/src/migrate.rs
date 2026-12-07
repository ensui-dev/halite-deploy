//! The one-time move of an installation's data from its SQLite database (`halite.db`,
//! before v0.3) into PostgreSQL. Run with the control plane stopped, into a new, empty
//! database: `halite-deploy migrate-from-sqlite /var/lib/halite-deploy/halite.db`. The SQLite
//! file isn't changed, so going back is possible until the new database is in use.

use std::path::Path;

use crate::config::Config;

/// Every table, parents before the tables that reference them, under the names the SQLite
/// file has (from before the rename to hosts, D106).
pub const TABLES: [&str; 13] = [
    "settings",
    "agents",
    "enrolment_tokens",
    "users",
    "user_setups",
    "sessions",
    "projects",
    "jobs",
    "job_logs",
    "registry_credentials",
    "version_cache",
    "oidc_pending",
    "audit_log",
];

/// Migration 0012 undone, for the import only: the names the SQLite file uses.
const LEGACY_NAMES: &str = "ALTER TABLE hosts RENAME TO agents;
ALTER TABLE agents RENAME COLUMN host_version TO agent_version;
ALTER TABLE enrolment_tokens RENAME COLUMN host_id TO agent_id;
ALTER TABLE jobs RENAME COLUMN host_id TO agent_id;
ALTER TABLE projects RENAME COLUMN host_id TO agent_id;
ALTER TABLE projects RENAME COLUMN host_project TO agent_project;";

/// Copies everything from the SQLite file at `sqlite` into the configured database.
/// Returns each table with its number of rows.
///
/// # Errors
/// A message if the control plane is running, the database isn't new and empty, or the
/// copy fails (then nothing was written).
pub async fn from_sqlite(config: &Config, sqlite: &Path) -> Result<Vec<(String, u64)>, String> {
    if !sqlite.is_file() {
        return Err(format!("{} doesn't exist", sqlite.display()));
    }
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&config.data_dir)
            .map_err(|e| format!("{}: {e}", config.data_dir.display()))?;
    }
    let _lock = crate::backup::lock(&config.data_dir).map_err(|e| e.to_string())?;
    let pool = crate::db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    let (users, hosts): (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM users), (SELECT count(*) FROM hosts)")
            .fetch_one(&pool)
            .await
            .map_err(|e| e.to_string())?;
    if users + hosts > 0 {
        return Err("the PostgreSQL database already has data: migrate into a new, empty database".into());
    }
    // The schema's own installation time gives way to the old installation's.
    sqlx::query("DELETE FROM settings").execute(&pool).await.map_err(|e| e.to_string())?;
    // The SQLite file predates the rename to hosts (migration 0012): import under its names,
    // then rename again.
    sqlx::raw_sql(LEGACY_NAMES).execute(&pool).await.map_err(|e| e.to_string())?;
    let counts = halite_db::sqlite_import::import(sqlite, &pool, &TABLES).await.map_err(|e| e.to_string());
    sqlx::raw_sql(include_str!("../migrations/0012_hosts.sql"))
        .execute(&pool)
        .await
        .map_err(|e| e.to_string())?;
    if counts.is_ok() {
        // From a release before the owner role (v0.2.0 and older) nobody is the owner yet:
        // as the owner migration did, the oldest active admin becomes it.
        sqlx::query(
            "UPDATE users SET is_owner = true WHERE NOT EXISTS (SELECT 1 FROM users WHERE is_owner) AND id = \
             (SELECT id FROM users WHERE role = 'admin' AND disabled_at IS NULL ORDER BY created_at, id LIMIT 1)",
        )
        .execute(&pool)
        .await
        .map_err(|e| e.to_string())?;
    }
    if counts.is_err() {
        let _ = sqlx::query(
            "INSERT INTO settings (key, value) VALUES ('created_at', to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')) ON CONFLICT DO NOTHING",
        )
        .execute(&pool)
        .await;
    }
    pool.close().await;
    counts
}
