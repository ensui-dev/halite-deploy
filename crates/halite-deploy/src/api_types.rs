//! The API's read answers as types, for its OpenAPI document (`halite-deploy openapi`, plan
//! section 9). The web frontend's types are generated from that document, so the two can't drift.
//!
//! The JSON is the same as before these types existed: the handlers turn them into a
//! `serde_json::Value` (whose keys are sorted), so bodies and their ETags are unchanged, and the
//! phone apps see no difference. Strings with a fixed set of values keep `String` in Rust and get
//! their set in the document with `value_type`. Fields that may be `null` are still always sent,
//! so the document marks them required.

use serde::Serialize;
use serde_json::Value;
use utoipa::ToSchema;

/// Turns an answer into the JSON value the handlers send.
pub trait ToValue {
    /// The JSON value (`null` if it can't be serialized, which these types always can).
    fn to_value(&self) -> Value;
}

impl<T: Serialize> ToValue for T {
    fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// A role in Halite Deploy, lowest first.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleName {
    /// Views status, history and logs.
    Viewer,
    /// Also deploys and rolls back.
    Deployer,
    /// Also manages users, servers and projects.
    Admin,
}

/// A job's state: in progress (`sent`, `running`, `lost`) or its outcome.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    /// Sent to the server, no output yet.
    Sent,
    /// Running on the server.
    Running,
    /// The server disconnected during the job; it reports the result when it reconnects.
    Lost,
    /// Finished and succeeded.
    Succeeded,
    /// Finished and failed.
    Failed,
    /// The server refused it (a setup problem).
    Rejected,
    /// The server was busy with another job.
    Busy,
    /// Stopped and can't finish, or abandoned by an admin.
    Broken,
}

/// What a job does.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    /// Deploys a version.
    Deploy,
    /// Returns to the version before the live one.
    Rollback,
}

/// Which output stream a line came from.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// The signed-in person.
#[derive(Debug, Serialize, ToSchema)]
pub struct Me {
    /// Their login.
    pub login: String,
    /// Their role.
    #[schema(value_type = RoleName)]
    pub role: String,
}

/// A server (revoked ones are listed only when asked for).
#[derive(Debug, Serialize, ToSchema)]
pub struct Server {
    /// Its name.
    pub name: String,
    /// Whether it's connected now.
    pub online: bool,
    /// Whether it was revoked (never connects again). Always false unless the list was asked
    /// for with `include_revoked=true`.
    pub revoked: bool,
    /// The `halite-host` version it last reported.
    #[schema(required = true)]
    pub host_version: Option<String>,
    /// `host_version`'s name until 0.7 (D106).
    #[schema(deprecated, required = true)]
    pub agent_version: Option<String>,
    /// When it was last connected (Unix seconds).
    #[schema(required = true)]
    pub last_seen: Option<i64>,
}

/// A project's last finished job.
#[derive(Debug, Serialize, ToSchema)]
pub struct LastDeploy {
    /// The job.
    pub job_id: i64,
    /// When it finished (Unix seconds).
    pub at: i64,
    /// How it ended.
    #[schema(value_type = JobState)]
    pub outcome: String,
}

/// A project, as listed.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectSummary {
    /// Its name in Halite Deploy.
    pub name: String,
    /// The server it runs on.
    pub server: String,
    /// A friendlier name, if set.
    #[schema(required = true)]
    pub display_name: Option<String>,
    /// What it is, if set.
    #[schema(required = true)]
    pub description: Option<String>,
    /// The deploy time limit (e.g. `45m`), if set.
    #[schema(required = true)]
    pub timeout: Option<String>,
    /// Registry repositories the server lists that an admin hasn't accepted yet.
    #[schema(required = true)]
    pub pending_images: Option<Vec<String>>,
    /// The live version, if known.
    #[schema(required = true)]
    pub current_version: Option<String>,
    /// The last finished job.
    #[schema(required = true)]
    pub last_deploy: Option<LastDeploy>,
}

/// A version in the registry.
#[derive(Debug, Serialize, ToSchema)]
pub struct VersionEntry {
    /// The version.
    pub version: String,
    /// A release candidate (only listed where the chain accepts them).
    pub candidate: bool,
    /// When it was published (Unix seconds), when the registry says.
    #[schema(required = true)]
    pub published_at: Option<i64>,
    /// A different major version from the live one.
    pub major_from_current: bool,
}

/// The gates for promoting this stage's live version to the next stage.
#[derive(Debug, Serialize, ToSchema)]
pub struct Promotion {
    /// The next stage's project.
    pub to: String,
    /// The chain.
    pub chain: String,
    /// The lowest role that may approve.
    #[schema(value_type = RoleName)]
    pub approver_role: String,
    /// Hours the version must have been live here.
    pub min_hours: u16,
    /// Whether it's promoted once every gate passes.
    pub auto_promote: bool,
    /// The version that would be promoted.
    #[schema(required = true)]
    pub version: Option<String>,
    /// The next stage already runs it.
    pub already_there: bool,
    /// When it was deployed here (Unix seconds).
    #[schema(required = true)]
    pub succeeded_at: Option<i64>,
    /// When the time gate opens (Unix seconds).
    #[schema(required = true)]
    pub ready_at: Option<i64>,
    /// Whether the last health check found it healthy.
    #[schema(required = true)]
    pub healthy: Option<bool>,
    /// When it was last checked (Unix seconds).
    #[schema(required = true)]
    pub health_checked_at: Option<i64>,
    /// Who approved it.
    #[schema(required = true)]
    pub approved_by: Option<String>,
    /// When (Unix seconds).
    #[schema(required = true)]
    pub approved_at: Option<i64>,
    /// What still stops it, as sentences.
    pub blockers: Vec<String>,
}

/// A project with its versions, recent jobs and chain.
#[derive(Debug, Serialize, ToSchema)]
pub struct Project {
    /// What the list shows.
    #[serde(flatten)]
    pub summary: ProjectSummary,
    /// The registry's versions, newest first.
    pub versions: Vec<VersionEntry>,
    /// Why the registry couldn't be read; `versions` is then the last list read.
    #[schema(required = true)]
    pub versions_error: Option<String>,
    /// When the registry was read (Unix seconds).
    #[schema(required = true)]
    pub versions_read_at: Option<i64>,
    /// Why there's no rollback: `no_previous_version`.
    #[schema(required = true)]
    pub rollback_unavailable: Option<String>,
    /// The version a rollback returns to.
    #[schema(required = true)]
    pub rollback_target: Option<String>,
    /// The last 20 jobs, newest first.
    pub history: Vec<Job>,
    /// The stage before this one in a chain.
    #[schema(required = true)]
    pub promoted_from: Option<String>,
    /// Promoting to the next stage, when there is one.
    #[schema(required = true)]
    pub promotion: Option<Promotion>,
}

/// A deploy or rollback.
#[derive(Debug, Serialize, ToSchema)]
pub struct Job {
    /// Its ID.
    pub id: i64,
    /// The project.
    pub project: String,
    /// What it does.
    #[schema(value_type = JobKind)]
    pub kind: String,
    /// The version deployed, or the one a rollback was asked to return to. An older rollback
    /// that didn't record it gives what it left live if it succeeded, else it's empty.
    pub version: String,
    /// Its state.
    #[schema(value_type = JobState)]
    pub state: String,
    /// Who started it.
    pub by: String,
    /// When it started (Unix seconds).
    pub started_at: i64,
    /// When it finished (Unix seconds).
    #[schema(required = true)]
    pub finished_at: Option<i64>,
    /// How long it took, as the server reported (milliseconds).
    #[schema(required = true)]
    pub duration_ms: Option<i64>,
    /// The server's last error line or explanation.
    #[schema(required = true)]
    pub message: Option<String>,
    /// The admin who abandoned it.
    #[schema(required = true)]
    pub abandoned_by: Option<String>,
    /// When (Unix seconds).
    #[schema(required = true)]
    pub abandoned_at: Option<i64>,
}

/// A job with the versions live around it, as `GET /jobs/{id}` answers.
#[derive(Debug, Serialize, ToSchema)]
pub struct JobDetail {
    /// The job.
    #[serde(flatten)]
    pub job: Job,
    /// The version live before it: what the project's previous finished job left live.
    #[schema(required = true)]
    pub live_before: Option<String>,
    /// The version live after it, as the server reported with its result.
    #[schema(required = true)]
    pub live_after: Option<String>,
    /// The name of the server (host) it ran on.
    pub server: String,
    /// Another unfinished job (sent, running or lost) of the same project, if there is one:
    /// no new job starts for the project until it ends.
    #[schema(required = true)]
    pub running_job: Option<i64>,
}

/// A page of jobs, newest first.
#[derive(Debug, Serialize, ToSchema)]
pub struct JobPage {
    /// The jobs.
    pub items: Vec<Job>,
    /// The `before` cursor for older jobs, when there are more.
    #[schema(required = true)]
    pub next: Option<String>,
}

/// A line of a job's output.
#[derive(Debug, Serialize, ToSchema)]
pub struct LogLine {
    /// Its position.
    pub seq: i64,
    /// Its stream.
    #[schema(value_type = Stream)]
    pub stream: String,
    /// The text.
    pub text: String,
}

/// Lines of a job's output after `after_seq`.
#[derive(Debug, Serialize, ToSchema)]
pub struct LogLines {
    /// The lines.
    pub lines: Vec<LogLine>,
    /// The `after_seq` for the next call.
    pub next_seq: i64,
    /// The job has finished and every line is here.
    pub done: bool,
}

/// An error (RFC 9457).
#[derive(Debug, Serialize, ToSchema)]
pub struct Problem {
    /// Always `about:blank`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The HTTP status's name.
    pub title: String,
    /// The HTTP status.
    pub status: u16,
    /// What went wrong, as a sentence.
    pub detail: String,
    /// What went wrong, for programs (e.g. `not_found`, `invalid_token`, `validation`).
    pub code: String,
    /// With `validation`: the fields that need a change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<FieldError>>,
    /// With `conflict` because another job of the project hasn't finished: that job's ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<i64>,
}

/// A field that needs a change.
#[derive(Debug, Serialize, ToSchema)]
pub struct FieldError {
    /// The field's name.
    pub field: String,
    /// What to change, as a sentence.
    pub message: String,
}
