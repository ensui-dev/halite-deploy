//! Backups and restore of the data directory.
//!
//! A backup is a directory `<UTC time>` (e.g. `20261128T101500Z`) holding:
//! - `halite.db`: a consistent copy made with `VACUUM INTO` (safe while serving),
//! - `ca/` (the agents' CA and the listener's certificate) and `secret.key` (which
//!   seals registry credentials and webhook secrets: without it they're lost),
//! - `MANIFEST`: the format, the program version and a SHA-256 of every file.
//!
//! Directories are 0700 and files 0600. Older backups beyond `keep` are deleted.
//!
//! Restoring needs the control plane stopped (it holds `<data_dir>/halite-cicd.lock`
//! while serving). The backup is verified (checksums, SQLite integrity check) before
//! anything is touched; the files it replaces are moved to `pre-restore-<time>/`.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sqlx::SqlitePool;

use crate::ca::unix_now;

/// The files a backup holds, relative to the data directory.
pub const FILES: [&str; 6] =
    ["halite.db", "ca/ca.key", "ca/ca.pem", "ca/server.key", "ca/server.pem", "secret.key"];
/// The lock file the serving control plane holds.
pub const LOCK_FILE: &str = "halite-cicd.lock";
const MANIFEST_FORMAT: &str = "halite-cicd-backup 1";

/// A backup or restore failed.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// A file operation failed.
    #[error("{path}: {message}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        message: String,
    },
    /// The database copy failed.
    #[error("database: {0}")]
    Db(#[from] sqlx::Error),
    /// The backup isn't usable.
    #[error("{0}")]
    Invalid(String),
    /// The control plane is running.
    #[error("the control plane is running (it holds {0}); stop it first: systemctl stop halite-cicd")]
    Running(PathBuf),
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> BackupError + '_ {
    move |e| BackupError::Io { path: path.to_path_buf(), message: e.to_string() }
}

/// `YYYYMMDDTHHMMSSZ` for Unix seconds (UTC).
#[must_use]
pub fn stamp(unix: u64) -> String {
    let days = i64::try_from(unix / 86_400).unwrap_or(0);
    let secs = unix % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z", secs / 3600, secs / 60 % 60, secs % 60)
}

fn sha256(path: &Path) -> Result<String, BackupError> {
    let bytes = fs::read(path).map_err(io(path))?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    Ok(digest.as_ref().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    }))
}

fn private_dir(path: &Path) -> Result<(), BackupError> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path).map_err(io(path))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(io(path))
}

fn copy_private(from: &Path, to: &Path) -> Result<(), BackupError> {
    let bytes = fs::read(from).map_err(io(from))?;
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(to).map_err(io(to))?;
    f.write_all(&bytes).map_err(io(to))?;
    f.sync_all().map_err(io(to))
}

/// Makes a backup of `data_dir` (using the open `pool` for the database copy) under
/// `into`, then deletes the oldest backups there beyond `keep`. Returns its directory.
///
/// # Errors
/// [`BackupError`] if any file can't be copied or the database can't be copied.
pub async fn create(
    pool: &SqlitePool,
    data_dir: &Path,
    into: &Path,
    keep: usize,
) -> Result<PathBuf, BackupError> {
    private_dir(into)?;
    // Names sort by time: a second backup within the same second gets -002, -003, …,
    // always above the highest suffix there (even if earlier ones were pruned).
    let base = stamp(unix_now());
    let taken: Vec<u32> = list(into)?
        .iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
        .filter_map(|n| {
            n.strip_prefix(&base).map(|rest| rest.strip_prefix('-').and_then(|s| s.parse().ok()).unwrap_or(1))
        })
        .collect();
    let name = match taken.iter().max() {
        None => base,
        Some(n) => format!("{base}-{:03}", n + 1),
    };
    let partial = into.join(format!(".{name}.partial"));
    private_dir(&partial)?;
    private_dir(&partial.join("ca"))?;
    let db_copy = partial.join("halite.db");
    let target =
        db_copy.to_str().ok_or_else(|| BackupError::Invalid("the backup path isn't valid UTF-8".into()))?;
    sqlx::query("VACUUM INTO ?").bind(target).execute(pool).await?;
    fs::set_permissions(&db_copy, fs::Permissions::from_mode(0o600)).map_err(io(&db_copy))?;
    for file in &FILES[1..] {
        copy_private(&data_dir.join(file), &partial.join(file))?;
    }
    let mut manifest =
        format!("{MANIFEST_FORMAT}\nversion {}\ncreated {}\n", env!("CARGO_PKG_VERSION"), unix_now());
    for file in FILES {
        let _ = writeln!(manifest, "sha256 {} {file}", sha256(&partial.join(file))?);
    }
    let manifest_path = partial.join("MANIFEST");
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&manifest_path)
        .map_err(io(&manifest_path))?;
    f.write_all(manifest.as_bytes()).map_err(io(&manifest_path))?;
    f.sync_all().map_err(io(&manifest_path))?;
    let done = into.join(&name);
    fs::rename(&partial, &done).map_err(io(&done))?;
    prune(into, keep)?;
    Ok(done)
}

/// The backups under `dir`, oldest first.
///
/// # Errors
/// [`BackupError::Io`] if the directory can't be read.
pub fn list(dir: &Path) -> Result<Vec<PathBuf>, BackupError> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut all: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(io(dir))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.join("MANIFEST").is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.as_bytes().first().is_some_and(u8::is_ascii_digit))
        })
        .collect();
    all.sort();
    Ok(all)
}

fn prune(dir: &Path, keep: usize) -> Result<(), BackupError> {
    let all = list(dir)?;
    let excess = all.len().saturating_sub(keep.max(1));
    for old in &all[..excess] {
        fs::remove_dir_all(old).map_err(io(old))?;
    }
    Ok(())
}

/// Checks a backup: format, every file present with the recorded checksum, and the
/// database passing SQLite's integrity check.
///
/// # Errors
/// [`BackupError::Invalid`] describing the first problem.
pub async fn verify(backup: &Path) -> Result<(), BackupError> {
    let manifest_path = backup.join("MANIFEST");
    let manifest = fs::read_to_string(&manifest_path).map_err(io(&manifest_path))?;
    if manifest.lines().next() != Some(MANIFEST_FORMAT) {
        return Err(BackupError::Invalid(format!("{} isn't a halite-cicd backup", backup.display())));
    }
    for file in FILES {
        let recorded = manifest
            .lines()
            .find_map(|l| {
                l.strip_prefix("sha256 ")
                    .and_then(|r| r.split_once(' '))
                    .filter(|(_, f)| *f == file)
                    .map(|(h, _)| h.to_owned())
            })
            .ok_or_else(|| BackupError::Invalid(format!("the manifest doesn't list {file}")))?;
        let path = backup.join(file);
        if !path.is_file() {
            return Err(BackupError::Invalid(format!("{file} is missing from the backup")));
        }
        if sha256(&path)? != recorded {
            return Err(BackupError::Invalid(format!(
                "{file} doesn't match its checksum: the backup is damaged"
            )));
        }
    }
    let options =
        sqlx::sqlite::SqliteConnectOptions::new().filename(backup.join("halite.db")).read_only(true);
    let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect_with(options).await?;
    let (result,): (String,) = sqlx::query_as("PRAGMA integrity_check").fetch_one(&pool).await?;
    pool.close().await;
    if result != "ok" {
        return Err(BackupError::Invalid(format!("the database copy fails the integrity check: {result}")));
    }
    Ok(())
}

/// Holds `<data_dir>/halite-cicd.lock` while the control plane serves.
#[derive(Debug)]
pub struct DataLock {
    _file: File,
}

/// Takes the data directory's lock, or says the control plane already holds it.
///
/// # Errors
/// [`BackupError::Running`] if another process holds it; [`BackupError::Io`] otherwise.
pub fn lock(data_dir: &Path) -> Result<DataLock, BackupError> {
    let path = data_dir.join(LOCK_FILE);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(io(&path))?;
    match file.try_lock() {
        Ok(()) => Ok(DataLock { _file: file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(BackupError::Running(path)),
        Err(std::fs::TryLockError::Error(e)) => Err(io(&path)(e)),
    }
}

/// Restores a verified backup into `data_dir` (the control plane must be stopped). The
/// files it replaces are moved to `<data_dir>/pre-restore-<time>/`, which is returned
/// (`None` when there was nothing to replace).
///
/// # Errors
/// [`BackupError`] if the control plane is running, the backup doesn't verify, or files
/// can't be moved.
pub async fn restore(backup: &Path, data_dir: &Path) -> Result<Option<PathBuf>, BackupError> {
    private_dir(data_dir)?;
    let _lock = lock(data_dir)?;
    verify(backup).await?;
    let aside = data_dir.join(format!("pre-restore-{}", stamp(unix_now())));
    let mut moved = false;
    let mut existing: Vec<&str> = FILES.to_vec();
    existing.extend(["halite.db-wal", "halite.db-shm"]);
    for file in existing {
        let path = data_dir.join(file);
        if path.exists() {
            let to = aside.join(file);
            private_dir(to.parent().unwrap_or(&aside))?;
            fs::rename(&path, &to).map_err(io(&path))?;
            moved = true;
        }
    }
    private_dir(&data_dir.join("ca"))?;
    for file in FILES {
        copy_private(&backup.join(file), &data_dir.join(file))?;
    }
    Ok(moved.then_some(aside))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_utc_dates() {
        assert_eq!(stamp(0), "19700101T000000Z");
        assert_eq!(stamp(951_782_400), "20000229T000000Z");
        assert_eq!(stamp(1_795_860_199), "20261128T100319Z");
    }
}
