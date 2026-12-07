//! The messages exchanged over a host connection.
//!
//! Encoded as JSON objects with a `type` field (decision D8). Unknown types and
//! unknown fields are rejected, so a typo or a newer, incompatible peer fails
//! loudly instead of being half-understood.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::types::{
    DataRef, Description, DisplayName, ImageRef, JobTimeout, Label, LogLine, Login, Pem, ProjectName, Token,
    Version, VersionLabel,
};

/// Identifies a job (one deploy or rollback); assigned by the control plane.
pub type JobId = u64;

/// Control plane → host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerMessage {
    /// Reply to `Hello`: the host is accepted.
    Welcome {
        /// The protocol version both sides speak.
        protocol: u16,
    },
    /// Reply to `Hello`: the host is refused; the connection closes after this.
    Refused {
        /// Why, for the host's log.
        reason: LogLine,
    },
    /// Deploy a release of a project.
    Deploy {
        /// Job this belongs to.
        job_id: JobId,
        /// Which project (must exist in the host's local config).
        project: ProjectName,
        /// Which release.
        version: Version,
        /// Who asked, recorded in the project's deploy history.
        by: Login,
        /// The user confirmed that the review of this major version is done.
        major: bool,
    },
    /// Put the project's previous version back.
    Rollback {
        /// Job this belongs to.
        job_id: JobId,
        /// Which project.
        project: ProjectName,
        /// Who asked.
        by: Login,
    },
    /// Export the project's data for another stage (epic E7, story S5): the script's
    /// `refresh-data export`. Sent only for projects the host declared with
    /// `refresh_data = true`.
    ExportData {
        /// Job this belongs to.
        job_id: JobId,
        /// Which project.
        project: ProjectName,
        /// Who asked.
        by: Login,
        /// The chain allows a copy that isn't scrubbed of personal data.
        unscrubbed: bool,
    },
    /// Import an export into the project: the script's `refresh-data import <reference>`.
    ImportData {
        /// Job this belongs to.
        job_id: JobId,
        /// Which project.
        project: ProjectName,
        /// What the export reported.
        reference: DataRef,
        /// Who asked.
        by: Login,
    },
    /// Change some of a project's settings (epic F1, story S2). The host answers
    /// `ProjectChanged` or `ChangeRefused` with the same `request_id`.
    ChangeProject {
        /// Matches the answer to the request.
        request_id: u64,
        /// Which project.
        project: ProjectName,
        /// What to change.
        changes: ProjectChanges,
        /// Who asked, for the host's log.
        by: Login,
    },
    /// Report the project's current state.
    Status {
        /// Which project.
        project: ProjectName,
    },
    /// Reply to `Enrol`: this host's certificate (and the CA to pin from now on). The
    /// connection closes after this; the host reconnects with the certificate.
    Enrolled {
        /// The host's name on the control plane.
        name: Label,
        /// The host's certificate (PEM).
        certificate: Pem,
        /// The control plane's CA certificate (PEM).
        ca: Pem,
    },
    /// Reply to `Renew`: a fresh certificate for the same key.
    Renewed {
        /// The new certificate (PEM).
        certificate: Pem,
    },
    /// Liveness check; the host answers `Pong`. (An empty struct variant, not a unit
    /// variant, so unknown fields are rejected here too.)
    Ping {},
}

/// Whether a line came from the script's standard output or standard error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    /// Standard output: progress.
    Stdout,
    /// Standard error: the final error line.
    Stderr,
}

/// How a job ended (from the script-driver contract's exit codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Exit 0: the requested version is live and healthy.
    Succeeded,
    /// Exit 1 (or an unexpected code): it failed, and a working version is live.
    Failed,
    /// Exit 2: refused before changing anything.
    Rejected,
    /// Exit 3: another deploy of this project was already running.
    Busy,
    /// Exit 4: it failed and the previous version couldn't be put back. Alert.
    Broken,
}

/// What a successful `refresh-data export` reported on its last line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataExport {
    /// Where the export is, for the importing script.
    pub reference: DataRef,
    /// The script says it scrubbed personal data from the copy.
    pub scrubbed: bool,
}

/// A project's definition as the host's config gives it (epic F1, story S1): its display
/// name, description and registry repositories. Scripts, environments and flags stay on the
/// server and are never sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectDefinition {
    /// The project.
    pub name: ProjectName,
    /// How it's shown, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<DisplayName>,
    /// What it is, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Description>,
    /// Where its images come from (at most [`crate::MAX_IMAGES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageRef>,
    /// Its deploy time limit, if set (story S2); the host's default otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<JobTimeout>,
    /// The settings an app changed, with who and when (story S2b); the rest come from the
    /// config file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<AppChange>,
}

/// A setting an app can change (story S2, D100).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Setting {
    /// The display name.
    DisplayName,
    /// The description.
    Description,
    /// The registry repositories.
    Images,
    /// The deploy time limit.
    Timeout,
}

impl Setting {
    /// Its name in the config file and in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DisplayName => "display_name",
            Self::Description => "description",
            Self::Images => "images",
            Self::Timeout => "timeout",
        }
    }
}

/// Who changed a setting from an app, and when (Unix seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppChange {
    /// The setting.
    pub setting: Setting,
    /// Who changed it.
    pub by: Login,
    /// When.
    pub at: u64,
}

/// One setting in a [`ProjectChanges`]: a new value, or back to none (the default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Field<T> {
    /// This value.
    Set(T),
    /// No value: the setting is removed.
    Clear,
}

/// What an app changes in a project (epic F1, story S2; the owner's decision of 2026-12-07:
/// only these settings, never the script or the list of projects). Absent: unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectChanges {
    /// The display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Field<DisplayName>>,
    /// The description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Field<Description>>,
    /// The registry repositories (still accepted by an admin before they're read, D97).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Field<Vec<ImageRef>>>,
    /// The deploy time limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Field<JobTimeout>>,
}

impl ProjectChanges {
    /// Whether nothing is changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Host → control plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostMessage {
    /// First message after connecting.
    Hello {
        /// The host's own version.
        /// Sent as `agent_version` by halite-agent 0.7 and older; accepted until the next
        /// release (D106).
        #[serde(alias = "agent_version")]
        host_version: Label,
        /// The protocol version it speaks.
        protocol: u16,
        /// The projects in its local config.
        projects: Vec<ProjectName>,
        /// Those of them that accept candidate versions (`vX.Y.Z-rc.N`), declared with
        /// `release_candidates = true`. Left out when empty, so hosts without any
        /// still speak protocol 1 to older control planes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        candidates: Vec<ProjectName>,
        /// Those of them whose script takes `refresh-data export|import`, declared with
        /// `refresh_data = true`. Left out when empty, like `candidates`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refresh_data: Vec<ProjectName>,
        /// How the projects that define any of it are shown and where their images come
        /// from (epic F1, story S1): the host's config is the source of truth. Left out
        /// when empty, like `candidates`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        definitions: Vec<ProjectDefinition>,
    },
    /// First message of an enrolment connection (no client certificate yet): a one-time
    /// token and a certificate request for a key the host generated itself.
    Enrol {
        /// The one-time token from `halite-deploy servers add`.
        token: Token,
        /// Certificate signing request (PEM) for the host's new key.
        csr: Pem,
        /// The host's own version.
        /// Sent as `agent_version` by halite-agent 0.7 and older; accepted until the next
        /// release (D106).
        #[serde(alias = "agent_version")]
        host_version: Label,
    },
    /// Asks for a fresh certificate before the current one expires (for the same key).
    Renew {
        /// Certificate signing request (PEM).
        csr: Pem,
    },
    /// Sent every 15 seconds.
    Heartbeat {
        /// Seconds since the host started.
        uptime_s: u64,
        /// One-minute load average × 1000 (an integer, so JSON can't carry NaN).
        load_milli: u32,
    },
    /// Reply to `Ping` (empty struct variant, like `Ping`).
    Pong {},
    /// One line of a job's output.
    JobLog {
        /// Which job.
        job_id: JobId,
        /// Line number within the job, from 0, so lost or reordered lines show.
        seq: u32,
        /// Which output stream.
        stream: Stream,
        /// The line.
        line: LogLine,
    },
    /// The end of a job.
    JobResult {
        /// Which job.
        job_id: JobId,
        /// How it ended.
        outcome: Outcome,
        /// What's live now, if known.
        live: Option<VersionLabel>,
        /// The version before it, if known.
        previous: Option<VersionLabel>,
        /// How long it took.
        duration_ms: u64,
        /// The script's final error line, or the host's explanation.
        message: Option<LogLine>,
        /// For a successful data export: what the script reported. Left out otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        export: Option<DataExport>,
    },
    /// Reply to `Status`.
    StatusReport {
        /// Which project.
        project: ProjectName,
        /// What's live, if anything.
        live: Option<VersionLabel>,
        /// The version before it, if any.
        previous: Option<VersionLabel>,
        /// The script's overall health verdict.
        healthy: bool,
        /// Each service's state, e.g. `backend` → `healthy`.
        services: BTreeMap<Label, Label>,
    },
    /// Reply to `Status` when the state couldn't be read.
    StatusError {
        /// Which project.
        project: ProjectName,
        /// What went wrong.
        message: LogLine,
    },
    /// Answer to `ChangeProject`: applied; the project's definition as it is now.
    ProjectChanged {
        /// The request's id.
        request_id: u64,
        /// The project, as it is now.
        definition: ProjectDefinition,
    },
    /// Settings an app had changed that the config file now sets differently (a hand edit
    /// or `halite-host project set`): the file's values apply (story S2b). Sent after the
    /// welcome.
    ChangesReplaced {
        /// Which project.
        project: ProjectName,
        /// The app's changes that no longer apply.
        replaced: Vec<AppChange>,
    },
    /// Answer to `ChangeProject`: nothing was changed, and why.
    ChangeRefused {
        /// The request's id.
        request_id: u64,
        /// Why, as a sentence.
        reason: LogLine,
    },
}
