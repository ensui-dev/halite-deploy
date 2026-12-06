//! The agent's persisted state: the last finished jobs, so a job the control plane
//! sends again (for example after a reconnect) is answered from the record instead of
//! running twice.
//!
//! Stored as JSON in `<state_dir>/state.json` (mode 0600), replaced atomically on
//! every change: written to a temporary file, flushed to disk, renamed over the old
//! file, and the directory flushed. A job that was running when the agent stopped is
//! resolved as failed at the next start, with a message saying to check the project's
//! status, because whether it finished is unknown.
//!
//! Each result also carries whether it has been delivered to the control plane:
//! results finished while disconnected (or interrupted by a stop) are sent after the
//! next welcome, so none is lost.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use halite_deploy_proto::{AgentMessage, DataExport, JobId, LogLine, Outcome, ProjectName, VersionLabel};
use serde::{Deserialize, Serialize};

/// How many jobs are remembered.
pub const MAX_JOBS: usize = 100;
const FORMAT_VERSION: u32 = 1;
const INTERRUPTED: &str =
    "the agent stopped while this job was running; check the project's status before retrying";

/// How a job ended, as reported to the control plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finished {
    /// Outcome.
    pub outcome: Outcome,
    /// What was live afterwards, if known.
    pub live: Option<VersionLabel>,
    /// The version before it, if known.
    pub previous: Option<VersionLabel>,
    /// How long the job took.
    pub duration_ms: u64,
    /// The final error line or explanation.
    pub message: Option<LogLine>,
    /// When it finished (seconds since 1970).
    pub finished_at: u64,
    /// For a successful data export: what the script reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<DataExport>,
}

impl Finished {
    /// A result with no versions, finishing now.
    #[must_use]
    pub fn now(outcome: Outcome, message: &str) -> Self {
        Self {
            outcome,
            live: None,
            previous: None,
            duration_ms: 0,
            message: Some(LogLine::truncate(message)),
            finished_at: now(),
            export: None,
        }
    }

    /// The message that reports this result for `job_id`.
    #[must_use]
    pub fn to_message(&self, job_id: JobId) -> AgentMessage {
        AgentMessage::JobResult {
            job_id,
            outcome: self.outcome,
            live: self.live.clone(),
            previous: self.previous.clone(),
            duration_ms: self.duration_ms,
            message: self.message.clone(),
            export: self.export.clone(),
        }
    }
}

/// One remembered job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRecord {
    /// The control plane's job ID.
    pub job_id: JobId,
    /// The project it was for.
    pub project: ProjectName,
    /// When it started (seconds since 1970).
    pub started_at: u64,
    /// How it ended; `None` while running.
    pub finished: Option<Finished>,
    /// Whether the result has been delivered to the control plane.
    #[serde(default)]
    pub reported: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    version: u32,
    jobs: Vec<JobRecord>,
}

/// The state couldn't be read or written.
#[derive(Debug, thiserror::Error)]
#[error("state in {path}: {source}")]
pub struct StateError {
    /// The file or directory.
    pub path: PathBuf,
    /// Why.
    pub source: std::io::Error,
}

/// The remembered jobs, kept on disk.
#[derive(Debug)]
pub struct StateStore {
    dir: PathBuf,
    jobs: Vec<JobRecord>,
}

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl StateStore {
    /// Opens (creating if needed, mode 0700) the state directory and loads the state.
    /// Returns warnings to log: a damaged state file moved aside, jobs interrupted by a stop.
    ///
    /// # Errors
    /// [`StateError`] if the directory or file can't be created, read or written.
    pub fn open(dir: &Path) -> Result<(Self, Vec<String>), StateError> {
        let err = |path: &Path| {
            let path = path.to_owned();
            move |source| StateError { path: path.clone(), source }
        };
        DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(err(dir))?;
        let path = dir.join("state.json");
        let mut warnings = Vec::new();
        let jobs = match fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(err(&path)(e)),
            Ok(bytes) => match serde_json::from_slice::<StateFile>(&bytes) {
                Ok(file) if file.version == FORMAT_VERSION => file.jobs,
                other => {
                    let why = match other {
                        Ok(file) => format!("unknown format version {}", file.version),
                        Err(e) => e.to_string(),
                    };
                    let aside = dir.join(format!("state.json.damaged-{}", now()));
                    fs::rename(&path, &aside).map_err(err(&path))?;
                    warnings.push(format!("state file was unreadable ({why}); moved to {}", aside.display()));
                    Vec::new()
                }
            },
        };
        let mut store = Self { dir: dir.to_owned(), jobs };
        let mut changed = false;
        for job in store.jobs.iter_mut().filter(|j| j.finished.is_none()) {
            warnings.push(format!(
                "job {} for {} was interrupted by a stop; reported as failed",
                job.job_id, job.project
            ));
            job.finished = Some(Finished::now(Outcome::Failed, INTERRUPTED));
            job.reported = false;
            changed = true;
        }
        if changed {
            store.save()?;
        }
        Ok((store, warnings))
    }

    /// The remembered job with this ID.
    #[must_use]
    pub fn lookup(&self, job_id: JobId) -> Option<&JobRecord> {
        self.jobs.iter().find(|j| j.job_id == job_id)
    }

    /// Records that a job started (before running it), so a stop mid-job is noticed.
    ///
    /// # Errors
    /// [`StateError`] if the state can't be written.
    pub fn begin(&mut self, job_id: JobId, project: ProjectName) -> Result<(), StateError> {
        self.jobs.retain(|j| j.job_id != job_id);
        self.jobs.push(JobRecord { job_id, project, started_at: now(), finished: None, reported: false });
        self.trim();
        self.save()
    }

    /// Records how a job ended (begun or not).
    ///
    /// # Errors
    /// [`StateError`] if the state can't be written.
    pub fn finish(
        &mut self,
        job_id: JobId,
        project: ProjectName,
        finished: Finished,
    ) -> Result<(), StateError> {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id) {
            job.finished = Some(finished);
            job.reported = false;
        } else {
            let started_at = finished.finished_at;
            self.jobs.push(JobRecord {
                job_id,
                project,
                started_at,
                finished: Some(finished),
                reported: false,
            });
            self.trim();
        }
        self.save()
    }

    /// Finished results not yet delivered, oldest first.
    #[must_use]
    pub fn unreported(&self) -> Vec<(JobId, Finished)> {
        self.jobs
            .iter()
            .filter(|j| !j.reported)
            .filter_map(|j| j.finished.clone().map(|f| (j.job_id, f)))
            .collect()
    }

    /// Records that a result was delivered.
    ///
    /// # Errors
    /// [`StateError`] if the state can't be written.
    pub fn mark_reported(&mut self, job_id: JobId) -> Result<(), StateError> {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id && !j.reported) {
            job.reported = true;
            return self.save();
        }
        Ok(())
    }

    /// Drops the oldest finished jobs beyond [`MAX_JOBS`] (running jobs are kept).
    fn trim(&mut self) {
        while self.jobs.len() > MAX_JOBS {
            match self.jobs.iter().position(|j| j.finished.is_some()) {
                Some(i) => {
                    self.jobs.remove(i);
                }
                None => break,
            }
        }
    }

    fn save(&self) -> Result<(), StateError> {
        let path = self.dir.join("state.json");
        let tmp = self.dir.join("state.json.tmp");
        let err = |p: &Path| {
            let p = p.to_owned();
            move |source| StateError { path: p.clone(), source }
        };
        let bytes =
            serde_json::to_vec_pretty(&StateFile { version: FORMAT_VERSION, jobs: self.jobs.clone() })
                .map_err(|e| StateError { path: path.clone(), source: std::io::Error::other(e) })?;
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(err(&tmp))?;
        f.write_all(&bytes).map_err(err(&tmp))?;
        f.sync_all().map_err(err(&tmp))?;
        fs::rename(&tmp, &path).map_err(err(&path))?;
        File::open(&self.dir).and_then(|d| d.sync_all()).map_err(err(&self.dir))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn p(name: &str) -> ProjectName {
        name.parse().unwrap()
    }

    #[test]
    fn starts_empty_and_creates_a_private_directory() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state");
        let (store, warnings) = StateStore::open(&dir).unwrap();
        assert!(warnings.is_empty() && store.lookup(1).is_none());
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn finished_jobs_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = StateStore::open(dir.path()).unwrap();
        store.begin(7, p("vclubroom")).unwrap();
        store.finish(7, p("vclubroom"), Finished::now(Outcome::Succeeded, "ok")).unwrap();
        let mode = fs::metadata(dir.path().join("state.json")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!dir.path().join("state.json.tmp").exists());

        let (again, warnings) = StateStore::open(dir.path()).unwrap();
        assert_eq!(warnings, Vec::<String>::new());
        let job = again.lookup(7).unwrap();
        assert_eq!(job.finished.as_ref().unwrap().outcome, Outcome::Succeeded);
    }

    #[test]
    fn a_job_interrupted_by_a_stop_is_reported_as_failed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = StateStore::open(dir.path()).unwrap();
        store.begin(3, p("vclubroom")).unwrap();
        drop(store); // the agent stops mid-job

        let (again, warnings) = StateStore::open(dir.path()).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let f = again.lookup(3).unwrap().finished.as_ref().unwrap();
        assert_eq!(f.outcome, Outcome::Failed);
        assert!(f.message.as_ref().unwrap().as_str().contains("check the project's status"));
        let (third, w) = StateStore::open(dir.path()).unwrap();
        assert!(w.is_empty() && third.lookup(3).is_some(), "resolved once, persisted");
    }

    #[test]
    fn a_damaged_state_file_is_moved_aside() {
        for content in ["{not json", r#"{"version":99,"jobs":[]}"#, r#"{"version":1,"jobs":[],"x":1}"#] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("state.json"), content).unwrap();
            let (store, warnings) = StateStore::open(dir.path()).unwrap();
            assert!(store.lookup(1).is_none());
            assert!(warnings[0].contains("moved to"), "{warnings:?}");
            let aside = fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().starts_with("state.json.damaged-"));
            assert!(aside);
        }
    }

    #[test]
    fn keeps_only_the_newest_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = StateStore::open(dir.path()).unwrap();
        for id in 0..(MAX_JOBS as u64 + 20) {
            store.finish(id, p("p"), Finished::now(Outcome::Rejected, "x")).unwrap();
        }
        assert!(store.lookup(0).is_none() && store.lookup(19).is_none());
        assert!(store.lookup(20).is_some() && store.lookup(MAX_JOBS as u64 + 19).is_some());
        let (again, _) = StateStore::open(dir.path()).unwrap();
        assert_eq!(again.jobs.len(), MAX_JOBS);
    }

    #[test]
    fn results_are_delivered_once_even_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = StateStore::open(dir.path()).unwrap();
        store.begin(1, p("a")).unwrap();
        assert_eq!(store.unreported(), [], "running jobs have nothing to report");
        store.finish(1, p("a"), Finished::now(Outcome::Succeeded, "ok")).unwrap();
        store.finish(2, p("b"), Finished::now(Outcome::Busy, "busy")).unwrap();
        assert_eq!(store.unreported().iter().map(|(id, _)| *id).collect::<Vec<_>>(), [1, 2]);
        store.mark_reported(1).unwrap();
        drop(store);
        let (again, _) = StateStore::open(dir.path()).unwrap();
        assert_eq!(again.unreported().iter().map(|(id, _)| *id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn an_interrupted_job_is_queued_for_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = StateStore::open(dir.path()).unwrap();
        store.begin(4, p("a")).unwrap();
        drop(store);
        let (again, _) = StateStore::open(dir.path()).unwrap();
        assert_eq!(again.unreported()[0].1.outcome, Outcome::Failed);
    }

    #[test]
    fn results_become_job_result_messages() {
        let f = Finished::now(Outcome::Busy, "another deploy is running");
        match f.to_message(5) {
            AgentMessage::JobResult { job_id: 5, outcome: Outcome::Busy, message: Some(m), .. } => {
                assert_eq!(m.as_str(), "another deploy is running");
            }
            other => panic!("{other:?}"),
        }
    }
}
