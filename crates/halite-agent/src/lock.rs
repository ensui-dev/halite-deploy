//! A per-project lock file, taken for the whole of every deploy or rollback, by the
//! agent and by the break-glass command line alike. It keeps two deploys of the same
//! project from overlapping even when they come from different processes, and even
//! for scripts without a lock of their own.
//!
//! The lock is `flock` on `<state_dir>/<project>.lock`; the kernel releases it when the
//! holder exits, so a crash never leaves it stuck.

use std::fs::{DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use halite_deploy_proto::ProjectName;
use rustix::fs::{FlockOperation, flock};

/// A held project lock; released when dropped.
#[derive(Debug)]
pub struct ProjectLock {
    _file: File,
}

/// The lock couldn't be taken.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another process (or another job in this one) holds it.
    #[error("a deploy of {0} is already running on this server")]
    Busy(ProjectName),
    /// The lock file couldn't be opened or locked.
    #[error("cannot use the lock file {path}: {source}")]
    Io {
        /// The lock file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
}

impl ProjectLock {
    /// Takes the project's lock without waiting.
    ///
    /// # Errors
    /// [`LockError::Busy`] if it's held, [`LockError::Io`] if the file can't be used.
    pub fn try_acquire(state_dir: &Path, project: &ProjectName) -> Result<Self, LockError> {
        let path = state_dir.join(format!("{project}.lock"));
        let io = |source| LockError::Io { path: path.clone(), source };
        DirBuilder::new().recursive(true).mode(0o700).create(state_dir).map_err(io)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(io)?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(Self { _file: file }),
            Err(e) if e == rustix::io::Errno::WOULDBLOCK => Err(LockError::Busy(project.clone())),
            Err(e) => Err(io(e.into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_holder_at_a_time_and_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let p: ProjectName = "vclubroom".parse().unwrap();
        let first = ProjectLock::try_acquire(dir.path(), &p).unwrap();
        assert!(matches!(ProjectLock::try_acquire(dir.path(), &p), Err(LockError::Busy(_))));
        let other = ProjectLock::try_acquire(dir.path(), &"other".parse().unwrap());
        assert!(other.is_ok(), "projects lock independently");
        drop(first);
        assert!(ProjectLock::try_acquire(dir.path(), &p).is_ok());
    }

    #[test]
    fn creates_the_state_directory_privately() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state");
        let _lock = ProjectLock::try_acquire(&dir, &"p".parse().unwrap()).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    }
}
