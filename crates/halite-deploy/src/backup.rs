//! Backups and restore of the control plane, through `halite-db`'s shared backup code.
//!
//! A backup is a directory `<UTC time>` (e.g. `20261201T030000Z`) holding:
//! - `database.dump`: `pg_dump` of the control plane's database (safe while serving),
//! - `ca/` (the agents' CA and the listener's certificate) and `secret.key` (which
//!   seals registry credentials and webhook secrets: without it they're lost),
//! - `MANIFEST`: the format, the program version and a SHA-256 of every file.
//!
//! Restoring needs the control plane stopped (it holds `<data_dir>/halite-deploy.lock`
//! while serving); see [`halite_db::backup`] for how the database is replaced.

use std::path::{Path, PathBuf};

pub use halite_db::backup::{BackupError, Restored, list, stamp};
pub use halite_db::lock::{DataLock, LockError};
use halite_db::roles::Roles;

use crate::config::Config;

/// The app's name: in the manifest, the lock file and messages.
pub const APP: &str = "halite-deploy";
/// The files a backup holds besides the database, relative to the data directory.
pub const FILES: [&str; 5] = ["ca/ca.key", "ca/ca.pem", "ca/server.key", "ca/server.pem", "secret.key"];

/// The database's roles as install-deploy.sh sets them up (decided 2026-12-01: the audit log
/// is out of the control plane's own reach): the control plane logs in as `halite-deploy`;
/// `halite_deploy_owner` owns the database, the schema and the audit log.
pub const ROLES: Roles<'static> = Roles {
    database: "halite_deploy",
    app: "halite-deploy",
    owner: "halite_deploy_owner",
    protected_tables: &["audit_log"],
    protected_functions: &[halite_audit::GUARD_FUNCTION],
    guard_sql: halite_audit::GUARD,
};

fn spec(config: &Config) -> halite_db::backup::Spec<'_> {
    halite_db::backup::Spec {
        app: APP,
        version: env!("CARGO_PKG_VERSION"),
        database_url: &config.database_url,
        data_dir: &config.data_dir,
        files: &FILES,
        protection: None,
    }
}

/// Makes a backup under `into`, keeping the newest `keep`. Returns its directory.
///
/// # Errors
/// [`BackupError`] if `pg_dump` fails or a file can't be copied.
pub fn create(config: &Config, into: &Path, keep: usize) -> Result<PathBuf, BackupError> {
    halite_db::backup::create(&spec(config), into, keep)
}

/// Checks a backup (checksums, the dump readable).
///
/// # Errors
/// [`BackupError`] describing the first problem.
pub fn verify(config: &Config, backup: &Path) -> Result<(), BackupError> {
    halite_db::backup::verify(&spec(config), backup)
}

/// Restores a backup (the control plane must be stopped). Returns where the replaced
/// database dump and files were put (and the previous database's new name, for the
/// protected database). A protected database (the installed setup) can only
/// be replaced by PostgreSQL's superuser: pass `as_superuser` (run as root, it goes through
/// `runuser -u postgres`), with `note`, SQL recording the restore in the same transaction.
///
/// # Errors
/// [`BackupError`] if the control plane is running, the backup doesn't verify, or a step
/// fails.
pub fn restore(
    config: &Config,
    backup: &Path,
    as_superuser: Option<(halite_db::backup::Admin<'_>, Option<&str>)>,
) -> Result<Restored, BackupError> {
    let mut spec = spec(config);
    spec.protection =
        as_superuser.map(|(admin, finally)| halite_db::backup::Protection { roles: ROLES, admin, finally });
    halite_db::backup::restore(&spec, backup)
}

/// Takes the data directory's lock (held while serving).
///
/// # Errors
/// [`LockError::Running`] if the control plane already holds it.
pub fn lock(data_dir: &Path) -> Result<DataLock, LockError> {
    halite_db::lock::lock(data_dir, APP)
}
