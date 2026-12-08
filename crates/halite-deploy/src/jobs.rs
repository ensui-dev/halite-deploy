//! Jobs: deploys and rollbacks sent to hosts, their output and how they ended.
//!
//! A job is only started when its host is connected and reports the project (nothing
//! is queued for an offline host), and only one unfinished job per project exists at a
//! time (enforced by a unique index). The host's messages move it along: the first
//! output line makes it `running`, the result sets its outcome. If the connection drops
//! first, it becomes `lost` until the host reconnects and reports the result.

use halite_deploy_proto::{
    DataExport, DataRef, JobId, LogLine, Login, Outcome, ProjectName, ServerMessage, Stream, Version,
    VersionLabel,
};
use sqlx::PgPool;

use crate::audit::{self, Event, Outcome as AuditOutcome};
use crate::ca::unix_now;
use crate::hub::Hub;

/// Most output lines stored per job; later lines are counted but not kept.
pub const MAX_LOG_LINES: i64 = 20_000;

/// What to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Deploy a release (with the user's major-version confirmation).
    Deploy {
        /// Which release.
        version: Version,
        /// The review of this major version is done.
        major: bool,
    },
    /// Put the previous version back.
    Rollback,
    /// Export the project's data for another stage (E7-S5).
    Export {
        /// The chain allows a copy that isn't scrubbed of personal data.
        unscrubbed: bool,
    },
    /// Import an export into the project (E7-S5).
    Import {
        /// What the export reported.
        reference: DataRef,
    },
}

/// One job.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobRow {
    /// The job ID (also the host's).
    pub id: i64,
    /// The host it ran on.
    pub host_id: i64,
    /// The project.
    pub project: String,
    /// `deploy` or `rollback`.
    pub action: String,
    /// The release, for deploys; for rollbacks since 0.10.1, the version it was asked to
    /// return to (the previous version recorded when it was requested, if any).
    pub version: Option<String>,
    /// Whether the major-version confirmation was given.
    pub major: bool,
    /// Who asked.
    pub requested_by: String,
    /// sent, running, lost, or the outcome.
    pub state: String,
    /// The final error line or explanation.
    pub message: Option<String>,
    /// What was live afterwards.
    pub live: Option<String>,
    /// The version before it.
    pub previous: Option<String>,
    /// When it was asked for.
    pub created_at: i64,
    /// When its first output arrived.
    pub started_at: Option<i64>,
    /// When its result arrived.
    pub finished_at: Option<i64>,
    /// How long it took, as reported by the host.
    pub duration_ms: Option<i64>,
    /// The admin who abandoned it, if it was lost and given up on.
    pub abandoned_by: Option<String>,
}

impl JobRow {
    /// Whether it has ended (an outcome, or abandoned).
    #[must_use]
    pub fn finished(&self) -> bool {
        !matches!(self.state.as_str(), "sent" | "running" | "lost")
    }
}

/// One output line.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LogRow {
    /// The host's line number.
    pub seq: i64,
    /// `stdout` or `stderr`.
    pub stream: String,
    /// The text.
    pub line: String,
}

/// A job couldn't be started.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The host isn't connected (jobs aren't queued for offline hosts).
    #[error("host {0} isn't connected")]
    Offline(String),
    /// The host doesn't report this project.
    #[error("host {host} doesn't manage project {project}")]
    UnknownProject {
        /// The host.
        host: String,
        /// The project.
        project: String,
    },
    /// Another job for this project hasn't finished.
    #[error("another job for {project} hasn't finished yet")]
    Busy {
        /// The project.
        project: String,
        /// The unfinished job, if it was still there when looked up.
        job: Option<i64>,
    },
    /// The connection dropped before the command could be sent.
    #[error("host {0} disconnected before the job could be sent")]
    NotSent(String),
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

const fn outcome_state(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Succeeded => "succeeded",
        Outcome::Failed => "failed",
        Outcome::Rejected => "rejected",
        Outcome::Busy => "busy",
        Outcome::Broken => "broken",
    }
}

/// Starts a job on a connected host: records it as `sent` and hands the command to the
/// host's connection.
///
/// # Errors
/// [`StartError`] if the host is offline, doesn't manage the project, the project is
/// busy, or the connection dropped meanwhile.
pub async fn start(
    pool: &PgPool,
    hub: &Hub,
    host_id: i64,
    project: &ProjectName,
    action: &Action,
    by: &Login,
) -> Result<JobId, StartError> {
    let what = match action {
        Action::Deploy { version, major } => {
            format!("deploy {version}{}", if *major { " (major confirmed)" } else { "" })
        }
        Action::Rollback => "rollback".to_owned(),
        Action::Export { unscrubbed } => {
            format!("data export{}", if *unscrubbed { " (unscrubbed allowed)" } else { "" })
        }
        Action::Import { .. } => "data import".to_owned(),
    };
    let result = start_inner(pool, hub, host_id, project, action, by).await;
    let (outcome, target, detail) = match &result {
        Ok(id) => (AuditOutcome::Ok, format!("job {id}"), format!("{what} of {project} on host #{host_id}")),
        Err(e) => (AuditOutcome::Denied, format!("{project} on host #{host_id}"), format!("{what}: {e}")),
    };
    let e = Event {
        actor: by.as_str(),
        action: "job.start",
        target: Some(&target),
        outcome,
        address: None,
        detail: Some(&detail),
    };
    audit::record(pool, e).await;
    result
}

async fn start_inner(
    pool: &PgPool,
    hub: &Hub,
    host_id: i64,
    project: &ProjectName,
    action: &Action,
    by: &Login,
) -> Result<JobId, StartError> {
    let Some(host) = hub.connected().into_iter().find(|c| c.id == host_id) else {
        let name: Option<(String,)> =
            sqlx::query_as("SELECT name FROM hosts WHERE id = $1").bind(host_id).fetch_optional(pool).await?;
        return Err(StartError::Offline(name.map_or_else(|| format!("#{host_id}"), |(n,)| n)));
    };
    if !host.projects.contains(project) {
        return Err(StartError::UnknownProject { host: host.name, project: project.to_string() });
    }
    let (kind, version, major) = match action {
        Action::Deploy { version, major } => ("deploy", Some(version.to_string()), *major),
        // The version it returns to, as the API checks it (J-5): shown in titles and file names.
        Action::Rollback => ("rollback", rollback_target(pool, host_id, project.as_str()).await?, false),
        Action::Export { .. } => ("export", None, false),
        Action::Import { .. } => ("import", None, false),
    };
    let inserted: Result<(i64,), _> = sqlx::query_as(
        "INSERT INTO jobs (host_id, project, action, version, major, requested_by, state, created_at) VALUES ($1, $2, $3, $4, $5, $6, 'sent', $7) RETURNING id",
    )
    .bind(host_id)
    .bind(project.as_str())
    .bind(kind)
    .bind(&version)
    .bind(major)
    .bind(by.as_str())
    .bind(now())
    .fetch_one(pool)
    .await;
    let id = match inserted {
        Ok((id,)) => id,
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            let job = active(pool, host_id, project.as_str()).await?.map(|j| j.id);
            return Err(StartError::Busy { project: project.to_string(), job });
        }
        Err(e) => return Err(e.into()),
    };
    let job_id = JobId::try_from(id).unwrap_or_default();
    let message = match action {
        Action::Deploy { version, major } => ServerMessage::Deploy {
            job_id,
            project: project.clone(),
            version: *version,
            by: by.clone(),
            major: *major,
        },
        Action::Rollback => ServerMessage::Rollback { job_id, project: project.clone(), by: by.clone() },
        Action::Export { unscrubbed } => ServerMessage::ExportData {
            job_id,
            project: project.clone(),
            by: by.clone(),
            unscrubbed: *unscrubbed,
        },
        Action::Import { reference } => ServerMessage::ImportData {
            job_id,
            project: project.clone(),
            reference: reference.clone(),
            by: by.clone(),
        },
    };
    if !hub.send(host_id, message).await {
        sqlx::query("UPDATE jobs SET state = 'rejected', message = $1, finished_at = $2 WHERE id = $3")
            .bind("the host disconnected before the job could be sent")
            .bind(now())
            .bind(id)
            .execute(pool)
            .await?;
        return Err(StartError::NotSent(host.name));
    }
    Ok(job_id)
}

/// Stores an output line of a job running on `host_id` (ignored if the job belongs to
/// another host, or past [`MAX_LOG_LINES`]); the first line marks the job running.
///
/// # Errors
/// The database error.
pub async fn log(
    pool: &PgPool,
    host_id: i64,
    job_id: JobId,
    seq: u32,
    stream: Stream,
    line: &LogLine,
) -> Result<(), sqlx::Error> {
    let id = i64::try_from(job_id).unwrap_or(-1);
    let mut tx = pool.begin().await?;
    let owned: Option<(String,)> = sqlx::query_as("SELECT state FROM jobs WHERE id = $1 AND host_id = $2")
        .bind(id)
        .bind(host_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((state,)) = owned else { return Ok(()) };
    if state == "sent" || state == "lost" {
        sqlx::query("UPDATE jobs SET state = 'running', started_at = coalesce(started_at, $1) WHERE id = $2")
            .bind(now())
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM job_logs WHERE job_id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if count < MAX_LOG_LINES {
        let stream = match stream {
            Stream::Stdout => "stdout",
            Stream::Stderr => "stderr",
        };
        sqlx::query(
            "INSERT INTO job_logs (job_id, seq, stream, line, received_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(i64::from(seq))
        .bind(stream)
        .bind(line.as_str())
        .bind(now())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// The version live before `job`: what the project's last earlier job that reported one left
/// live (`None` for the project's first).
///
/// # Errors
/// The database error.
pub async fn live_before(pool: &PgPool, job: &JobRow) -> Result<Option<String>, sqlx::Error> {
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT live FROM jobs WHERE host_id = $1 AND project = $2 AND id < $3 AND live IS NOT NULL \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(job.host_id)
    .bind(&job.project)
    .bind(job.id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(v,)| v))
}

/// The version a rollback of the project returns to: the one before the live version, as the
/// host reported with the last job that changed it (`None` without one).
///
/// # Errors
/// The database error.
pub async fn rollback_target(
    pool: &PgPool,
    host_id: i64,
    project: &str,
) -> Result<Option<String>, sqlx::Error> {
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT previous FROM jobs WHERE host_id = $1 AND project = $2 AND live IS NOT NULL ORDER BY id DESC LIMIT 1",
    )
    .bind(host_id)
    .bind(project)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(v,)| v))
}

/// The version a job deployed or rolled back to, for titles and file names: a deploy's
/// version, or a rollback's recorded target. A rollback from before targets were recorded
/// falls back to what it left live, if it succeeded. `None` when neither is known.
#[must_use]
pub fn target_version(job: &JobRow) -> Option<String> {
    job.version.clone().filter(|v| !v.is_empty()).or_else(|| {
        (job.action == "rollback" && job.state == "succeeded").then(|| job.live.clone()).flatten()
    })
}

/// Another unfinished job (sent, running or lost) of the job's project, not this one.
///
/// # Errors
/// The database error.
pub async fn other_unfinished(pool: &PgPool, job: &JobRow) -> Result<Option<i64>, sqlx::Error> {
    let row: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM jobs WHERE host_id = $1 AND project = $2 AND id <> $3 \
         AND state IN ('sent', 'running', 'lost') ORDER BY id DESC LIMIT 1",
    )
    .bind(job.host_id)
    .bind(&job.project)
    .bind(job.id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(id,)| id))
}

/// The name of the server (host) a job ran on.
///
/// # Errors
/// The database error.
pub async fn host_name(pool: &PgPool, job: &JobRow) -> Result<String, sqlx::Error> {
    let (name,): (String,) =
        sqlx::query_as("SELECT name FROM hosts WHERE id = $1").bind(job.host_id).fetch_one(pool).await?;
    Ok(name)
}

/// Output lines from `after` on, at most `limit`, as text for a download: one line each, in the
/// host's order, with nothing marking the stream (as the web copies them). `None` past the end.
///
/// # Errors
/// The database error.
pub async fn log_text_page(
    pool: &PgPool,
    job_id: i64,
    after: i64,
    limit: i64,
) -> Result<Option<(String, i64, bool)>, sqlx::Error> {
    let rows = logs_after(pool, job_id, after, limit).await?;
    let Some(last) = rows.last().map(|r| r.seq) else { return Ok(None) };
    let more = i64::try_from(rows.len()).unwrap_or(i64::MAX) >= limit;
    let mut text = String::with_capacity(rows.iter().map(|r| r.line.len() + 1).sum());
    for r in &rows {
        text.push_str(&r.line);
        text.push('\n');
    }
    Ok(Some((text, last, more)))
}

/// How a job ended, as the host reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobResult {
    /// The outcome.
    pub outcome: Outcome,
    /// What was live afterwards.
    pub live: Option<VersionLabel>,
    /// The version before it.
    pub previous: Option<VersionLabel>,
    /// How long it took.
    pub duration_ms: u64,
    /// The final line or explanation.
    pub message: Option<LogLine>,
    /// For a successful data export: where the copy is, and whether it's scrubbed.
    pub export: Option<DataExport>,
}

/// Records a job's result from `host_id`. Only an unfinished job of that host is
/// updated, so repeated or stray results change nothing.
///
/// # Errors
/// The database error.
pub async fn finish(
    pool: &PgPool,
    host_id: i64,
    job_id: JobId,
    result: &JobResult,
) -> Result<(), sqlx::Error> {
    let id = i64::try_from(job_id).unwrap_or(-1);
    sqlx::query(
        "UPDATE jobs SET state = $1, message = $2, live = $3, previous = $4, duration_ms = $5, finished_at = $6, \
         export_reference = $9, export_scrubbed = $10 \
         WHERE id = $7 AND host_id = $8 AND state IN ('sent', 'running', 'lost')",
    )
    .bind(outcome_state(result.outcome))
    .bind(result.message.as_ref().map(LogLine::as_str))
    .bind(result.live.as_ref().map(ToString::to_string))
    .bind(result.previous.as_ref().map(ToString::to_string))
    .bind(i64::try_from(result.duration_ms).unwrap_or(i64::MAX))
    .bind(now())
    .bind(id)
    .bind(host_id)
    .bind(result.export.as_ref().map_or("", |e| e.reference.as_str()))
    .bind(result.export.as_ref().is_some_and(|e| e.scrubbed))
    .execute(pool)
    .await?;
    Ok(())
}

/// What a finished data export reported: where the copy is and whether it's scrubbed;
/// `None` for other jobs, or an export that didn't succeed.
///
/// # Errors
/// The database error.
pub async fn export_of(pool: &PgPool, job_id: i64) -> Result<Option<DataExport>, sqlx::Error> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT export_reference, export_scrubbed FROM jobs WHERE id = $1 AND action = 'export' AND state = 'succeeded'",
    )
    .bind(job_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(r, scrubbed)| r.parse().ok().map(|reference| DataExport { reference, scrubbed })))
}

/// Marks the host's unfinished jobs `lost` (its connection ended).
///
/// # Errors
/// The database error.
pub async fn connection_lost(pool: &PgPool, host_id: i64) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("UPDATE jobs SET state = 'lost' WHERE host_id = $1 AND state IN ('sent', 'running')")
        .bind(host_id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected())
}

/// `SELECT <job columns> FROM jobs <rest>` as a compile-time string.
macro_rules! select_jobs {
    ($rest:literal) => {
        concat!(
            "SELECT id, host_id, project, action, version, major, requested_by, state, message, live, previous, ",
            "created_at, started_at, finished_at, duration_ms, abandoned_by FROM jobs ",
            $rest
        )
    };
}

/// One job.
///
/// # Errors
/// The database error.
pub async fn get(pool: &PgPool, job_id: i64) -> Result<Option<JobRow>, sqlx::Error> {
    sqlx::query_as::<_, JobRow>(select_jobs!("WHERE id = $1")).bind(job_id).fetch_optional(pool).await
}

/// A project's jobs, newest first.
///
/// # Errors
/// The database error.
pub async fn history(
    pool: &PgPool,
    host_id: i64,
    project: &str,
    limit: i64,
) -> Result<Vec<JobRow>, sqlx::Error> {
    sqlx::query_as::<_, JobRow>(select_jobs!("WHERE host_id = $1 AND project = $2 ORDER BY id DESC LIMIT $3"))
        .bind(host_id)
        .bind(project)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// A job's output, in the host's order.
///
/// # Errors
/// The database error.
pub async fn logs(pool: &PgPool, job_id: i64) -> Result<Vec<LogRow>, sqlx::Error> {
    sqlx::query_as::<_, LogRow>("SELECT seq, stream, line FROM job_logs WHERE job_id = $1 ORDER BY seq")
        .bind(job_id)
        .fetch_all(pool)
        .await
}

/// Output lines after `seq` (at most `limit`).
///
/// # Errors
/// The database error.
pub async fn logs_after(
    pool: &PgPool,
    job_id: i64,
    after: i64,
    limit: i64,
) -> Result<Vec<LogRow>, sqlx::Error> {
    sqlx::query_as::<_, LogRow>(
        "SELECT seq, stream, line FROM job_logs WHERE job_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
    )
    .bind(job_id)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// The project's unfinished job on this host, if any.
///
/// # Errors
/// The database error.
pub async fn active(pool: &PgPool, host_id: i64, project: &str) -> Result<Option<JobRow>, sqlx::Error> {
    sqlx::query_as::<_, JobRow>(select_jobs!(
        "WHERE host_id = $1 AND project = $2 AND state IN ('sent', 'running', 'lost')"
    ))
    .bind(host_id)
    .bind(project)
    .fetch_optional(pool)
    .await
}

/// Gives up on a lost job: it ends as `broken`, abandoned by `by`, which frees its
/// project. Returns false unless the job was lost. A result the host reports later is
/// ignored (the job has ended).
///
/// # Errors
/// The database error.
pub async fn abandon(pool: &PgPool, job_id: i64, by: &str) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE jobs SET state = 'broken', abandoned_by = $1, finished_at = $2, \
         message = coalesce(message, 'abandoned: the host never reported a result') WHERE id = $3 AND state = 'lost'",
    )
    .bind(by)
    .bind(now())
    .bind(job_id)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// One job in the history, with its dashboard project's name (if it still has one).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct HistoryRow {
    /// The job.
    #[sqlx(flatten)]
    pub job: JobRow,
    /// The dashboard project it belongs to.
    pub project_name: Option<String>,
    /// The host's name.
    pub host_name: String,
}

/// Filters for [`search`]; empty fields match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// The dashboard project.
    pub project: Option<String>,
    /// The job's states (any of them).
    pub state: Option<Vec<String>>,
    /// Who asked.
    pub requested_by: Option<String>,
    /// Only jobs older than this ID (for paging).
    pub before: Option<i64>,
}

/// Jobs matching `filter`, newest first.
///
/// # Errors
/// The database error.
pub async fn search(pool: &PgPool, filter: &Filter, limit: i64) -> Result<Vec<HistoryRow>, sqlx::Error> {
    sqlx::query_as::<_, HistoryRow>(
        "SELECT j.id, j.host_id, j.project, j.action, j.version, j.major, j.requested_by, j.state, j.message, j.live, \
                j.previous, j.created_at, j.started_at, j.finished_at, j.duration_ms, j.abandoned_by, \
                p.name AS project_name, a.name AS host_name \
         FROM jobs j JOIN hosts a ON a.id = j.host_id \
         LEFT JOIN projects p ON p.host_id = j.host_id AND p.host_project = j.project \
         WHERE ($1 IS NULL OR p.name = $1) AND ($2::text[] IS NULL OR j.state = ANY($2)) AND ($3 IS NULL OR j.requested_by = $3) \
           AND ($4 IS NULL OR j.id < $4) \
         ORDER BY j.id DESC LIMIT $5",
    )
    .bind(&filter.project)
    .bind(&filter.state)
    .bind(&filter.requested_by)
    .bind(filter.before)
    .bind(limit)
    .fetch_all(pool)
    .await
}
