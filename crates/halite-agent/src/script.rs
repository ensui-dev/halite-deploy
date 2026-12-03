//! The script driver: runs a project's own deploy script following Halite's
//! script-driver contract.
//!
//! - The script gets a fixed argument list built here (`<version> --by <login>
//!   [--major]`, `rollback --by <login>`, `status --json`, and for projects that declare
//!   `refresh_data`: `refresh-data export --by <login> [--unscrubbed]` and
//!   `refresh-data import <reference> --by <login>`); the command always comes first,
//!   and no shell is involved.
//! - Its environment is cleared except for the project's configured variables (and a
//!   default `PATH`), so the agent's own environment never leaks into it.
//! - It runs in its own process group; on timeout the whole group gets SIGTERM, then
//!   SIGKILL after [`KILL_GRACE`].
//! - Output lines are streamed as they appear, each cut to the protocol's line limit.
//! - Exit codes map to outcomes: 0 succeeded, 1 failed, 2 rejected, 3 busy, 4 broken.

use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::time::Duration;

use halite_deploy_proto::types::MAX_LOG_LINE;
use halite_deploy_proto::{
    AgentMessage, DataExport, DataRef, JobId, Label, LogLine, Login, Outcome, Stream, Version, VersionLabel,
};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::config::ProjectConfig;
use crate::state::{Finished, now};

/// Limit for `status --json`.
pub const STATUS_TIMEOUT: Duration = Duration::from_mins(1);
/// Time between SIGTERM and SIGKILL when a script is stopped.
pub const KILL_GRACE: Duration = Duration::from_secs(10);
/// Most bytes of `status --json` output read.
const MAX_STATUS_OUTPUT: usize = 64 * 1024;
/// `PATH` for scripts whose project doesn't set one.
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// What the control plane asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Deploy a release.
    Deploy {
        /// Which release.
        version: Version,
        /// Who asked.
        by: Login,
        /// The user confirmed the review of this major version is done.
        major: bool,
    },
    /// Put the previous version back.
    Rollback {
        /// Who asked.
        by: Login,
    },
    /// Export the project's data for another stage (`refresh-data export`).
    ExportData {
        /// Who asked.
        by: Login,
        /// The chain allows a copy that isn't scrubbed of personal data.
        unscrubbed: bool,
    },
    /// Import an export (`refresh-data import <reference>`).
    ImportData {
        /// What the export reported.
        reference: DataRef,
        /// Who asked.
        by: Login,
    },
    /// Report the current state.
    Status,
}

/// The script's arguments for an action. Every form starts with the command (a
/// version, `rollback` or `status`), never with an option: Virtual Clubroom's script,
/// for one, treats options without a command as "build and deploy main".
#[must_use]
pub fn arguments(project: &ProjectConfig, action: &Action) -> Vec<String> {
    match action {
        Action::Deploy { version, by, major } => {
            let mut args = vec![version.to_string(), project.by_flag.clone(), by.to_string()];
            if *major && let Some(flag) = &project.major_flag {
                args.push(flag.clone());
            }
            args
        }
        Action::Rollback { by } => vec!["rollback".to_owned(), project.by_flag.clone(), by.to_string()],
        Action::ExportData { by, unscrubbed } => {
            let mut args =
                vec!["refresh-data".to_owned(), "export".to_owned(), project.by_flag.clone(), by.to_string()];
            if *unscrubbed {
                args.push("--unscrubbed".to_owned());
            }
            args
        }
        Action::ImportData { reference, by } => vec![
            "refresh-data".to_owned(),
            "import".to_owned(),
            reference.to_string(),
            project.by_flag.clone(),
            by.to_string(),
        ],
        Action::Status => vec!["status".to_owned(), "--json".to_owned()],
    }
}

/// Splits a byte stream into lines of at most [`MAX_LOG_LINE`] bytes. Longer lines are
/// cut and end with `…`; invalid UTF-8 is replaced; a trailing `\r` is dropped.
#[derive(Debug, Default)]
pub struct Lines {
    buf: Vec<u8>,
    cut: bool,
}

impl Lines {
    /// Adds bytes; complete lines are appended to `out`.
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<String>) {
        for &b in bytes {
            if b == b'\n' {
                out.push(self.take());
            } else if self.buf.len() < MAX_LOG_LINE - '…'.len_utf8() {
                self.buf.push(b);
            } else {
                self.cut = true;
            }
        }
    }

    /// The last line if the stream ended without a newline.
    pub fn finish(&mut self) -> Option<String> {
        (!self.buf.is_empty() || self.cut).then(|| self.take())
    }

    fn take(&mut self) -> String {
        if self.buf.last() == Some(&b'\r') {
            self.buf.pop();
        }
        let mut line = String::from_utf8_lossy(&self.buf).into_owned();
        if self.cut {
            line.push('…');
        }
        self.buf.clear();
        self.cut = false;
        line
    }
}

/// How a script run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// It exited with this code.
    Code(i32),
    /// A signal killed it.
    Signal(i32),
    /// It ran past its limit and was stopped.
    TimedOut,
    /// It couldn't be started.
    NotStarted(String),
}

/// The result of one script run.
#[derive(Debug, Default)]
struct Ran {
    exit: Option<Exit>,
    last_stdout: Option<String>,
    last_stderr: Option<String>,
    captured: Vec<u8>,
}

/// Starts the script, retrying briefly while it's "text file busy": exec fails with
/// ETXTBSY while any process still holds the file open for writing, e.g. just after git
/// rewrote it, or a child forked elsewhere in this process before the writer closed it.
async fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    let mut attempt = 0u64;
    loop {
        match cmd.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 5 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(20 * attempt)).await;
            }
            other => return other,
        }
    }
}

/// Runs the script with `args`; each output line goes to `on_line`. With `capture`,
/// standard output is also kept (up to [`MAX_STATUS_OUTPUT`] bytes).
async fn run(
    project: &ProjectConfig,
    args: &[String],
    limit: Duration,
    capture: bool,
    mut on_line: impl FnMut(Stream, String),
) -> Ran {
    let mut cmd = Command::new(&project.script);
    cmd.args(args).env_clear();
    if !project.env.contains_key("PATH") {
        cmd.env("PATH", DEFAULT_PATH);
    }
    cmd.envs(&project.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = match spawn(&mut cmd).await {
        Ok(c) => c,
        Err(e) => return Ran { exit: Some(Exit::NotStarted(e.to_string())), ..Ran::default() },
    };
    let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        stop(&mut child).await;
        return Ran { exit: Some(Exit::NotStarted("no output pipes".into())), ..Ran::default() };
    };

    let deadline = Instant::now() + limit;
    let mut ran = Ran::default();
    let (mut lines_out, mut lines_err) = (Lines::default(), Lines::default());
    let (mut buf_out, mut buf_err) = (vec![0u8; 8192], vec![0u8; 8192]);
    let (mut out_open, mut err_open) = (true, true);
    let mut lines = Vec::new();
    let mut emit = |stream: Stream, line: String, ran: &mut Ran| {
        match stream {
            Stream::Stdout => ran.last_stdout = Some(line.clone()),
            Stream::Stderr => ran.last_stderr = Some(line.clone()),
        }
        on_line(stream, line);
    };
    let timed_out = loop {
        if !out_open && !err_open {
            break false;
        }
        tokio::select! {
            r = out.read(&mut buf_out), if out_open => match r {
                Ok(n) if n > 0 => {
                    if capture {
                        let room = MAX_STATUS_OUTPUT.saturating_sub(ran.captured.len());
                        ran.captured.extend_from_slice(&buf_out[..n.min(room)]);
                    }
                    lines_out.push(&buf_out[..n], &mut lines);
                    for l in lines.drain(..) {
                        emit(Stream::Stdout, l, &mut ran);
                    }
                }
                _ => {
                    out_open = false;
                    if let Some(l) = lines_out.finish() {
                        emit(Stream::Stdout, l, &mut ran);
                    }
                }
            },
            r = err.read(&mut buf_err), if err_open => match r {
                Ok(n) if n > 0 => {
                    lines_err.push(&buf_err[..n], &mut lines);
                    for l in lines.drain(..) {
                        emit(Stream::Stderr, l, &mut ran);
                    }
                }
                _ => {
                    err_open = false;
                    if let Some(l) = lines_err.finish() {
                        emit(Stream::Stderr, l, &mut ran);
                    }
                }
            },
            () = sleep_until(deadline) => break true,
        }
    };
    ran.exit = Some(if timed_out {
        stop(&mut child).await;
        Exit::TimedOut
    } else {
        match timeout_at(deadline, child.wait()).await {
            Ok(Ok(status)) => {
                status.code().map_or_else(|| Exit::Signal(status.signal().unwrap_or(0)), Exit::Code)
            }
            Ok(Err(e)) => Exit::NotStarted(e.to_string()),
            Err(_) => {
                stop(&mut child).await;
                Exit::TimedOut
            }
        }
    });
    ran
}

/// Stops the script and everything it started: SIGTERM to its process group, then
/// SIGKILL after [`KILL_GRACE`] if it's still running.
async fn stop(child: &mut Child) {
    use rustix::process::{Pid, Signal, kill_process_group};
    let group = child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw);
    if let Some(g) = group {
        let _ = kill_process_group(g, Signal::TERM);
    }
    if timeout(KILL_GRACE, child.wait()).await.is_err() {
        if let Some(g) = group {
            let _ = kill_process_group(g, Signal::KILL);
        }
        let _ = child.kill().await;
    }
}

/// The outcome and message for a finished deploy or rollback.
fn outcome(
    exit: &Exit,
    last_stdout: Option<&str>,
    last_stderr: Option<&str>,
    limit: Duration,
) -> (Outcome, Option<String>) {
    let last = last_stderr.or(last_stdout).map(str::to_owned);
    match exit {
        Exit::Code(0) => (Outcome::Succeeded, None),
        Exit::Code(1) => (Outcome::Failed, last),
        Exit::Code(2) => (Outcome::Rejected, last),
        Exit::Code(3) => (Outcome::Busy, last),
        Exit::Code(4) => (Outcome::Broken, last),
        Exit::Code(c) => (
            Outcome::Failed,
            Some(match last {
                Some(l) => format!("unexpected exit code {c}: {l}"),
                None => format!("unexpected exit code {c}"),
            }),
        ),
        Exit::Signal(s) => (Outcome::Failed, Some(format!("the script was killed by signal {s}"))),
        Exit::TimedOut => (
            Outcome::Broken,
            Some(format!(
                "timed out after {} s; the script was stopped and production may be in an unknown state; check the project's status",
                limit.as_secs()
            )),
        ),
        Exit::NotStarted(e) => (Outcome::Rejected, Some(format!("cannot start the script: {e}"))),
    }
}

/// Runs a deploy or rollback to the end, passing each output line to `on_line`, then
/// reads `status --json` so the result says what's live. Shared by the agent and the
/// break-glass command line.
pub async fn execute(
    project: &ProjectConfig,
    action: &Action,
    on_line: impl FnMut(Stream, String),
) -> Finished {
    let started = Instant::now();
    if let Some(why) = refusal(project, action) {
        return Finished::now(Outcome::Rejected, &why);
    }
    let limit = project.timeout();
    let ran = run(project, &arguments(project, action), limit, false, on_line).await;
    let exit = ran.exit.unwrap_or(Exit::NotStarted("no exit status".into()));
    let (mut outcome, mut message) =
        outcome(&exit, ran.last_stdout.as_deref(), ran.last_stderr.as_deref(), limit);
    let mut export = None;
    if let (Action::ExportData { unscrubbed, .. }, Outcome::Succeeded) = (action, outcome) {
        match read_export(ran.last_stdout.as_deref(), *unscrubbed) {
            Ok(e) => export = Some(e),
            Err(why) => (outcome, message) = (Outcome::Failed, Some(why)),
        }
    }
    // An export doesn't change what's live; everything else reports it.
    let (live, previous) =
        if matches!(exit, Exit::NotStarted(_)) || matches!(action, Action::ExportData { .. }) {
            (None, None)
        } else {
            status(project).await.map_or((None, None), |s| (s.live, s.previous))
        };
    Finished {
        outcome,
        live,
        previous,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        message: message.map(|m| LogLine::truncate(&m)),
        finished_at: now(),
        export,
    }
}

/// Why the agent refuses an action before running anything, if it does.
fn refusal(project: &ProjectConfig, action: &Action) -> Option<String> {
    match action {
        Action::Deploy { version, .. } if version.is_candidate() && !project.release_candidates => {
            Some(format!(
                "{} doesn't accept candidate versions such as {version}: release_candidates isn't set for it in the agent's configuration",
                project.name
            ))
        }
        Action::ExportData { .. } | Action::ImportData { .. } if !project.refresh_data => Some(format!(
            "{} doesn't take data refreshes: refresh_data isn't set for it in the agent's configuration",
            project.name
        )),
        _ => None,
    }
}

/// The last line of a successful `refresh-data export`, which must be one JSON object
/// `{"reference": "<where>", "scrubbed": true|false}`. A copy that isn't scrubbed is
/// refused unless the chain allows one.
fn read_export(last_stdout: Option<&str>, unscrubbed_allowed: bool) -> Result<DataExport, String> {
    #[derive(Deserialize)]
    struct Reported {
        reference: String,
        scrubbed: bool,
    }
    let bad = || {
        "the export didn't print {\"reference\": \"…\", \"scrubbed\": true|false} as its last line on standard output".to_owned()
    };
    let reported: Reported = serde_json::from_str(last_stdout.unwrap_or("").trim()).map_err(|_| bad())?;
    let reference = reported.reference.parse::<DataRef>().map_err(|_| {
        "the export's reference must be 1-1024 printable ASCII characters without spaces, not starting with -".to_owned()
    })?;
    if !reported.scrubbed && !unscrubbed_allowed {
        return Err("the export reported a copy that isn't scrubbed of personal data, which this chain doesn't allow; it won't be imported".to_owned());
    }
    Ok(DataExport { reference, scrubbed: reported.scrubbed })
}

/// [`execute`] for the agent: output lines become `JobLog` messages for the current
/// connection (dropped, not queued, while nobody can receive them).
pub async fn run_job(
    job_id: JobId,
    project: ProjectConfig,
    action: Action,
    events: mpsc::Sender<AgentMessage>,
) -> Finished {
    let mut seq: u32 = 0;
    execute(&project, &action, |stream, line| {
        let _ = events.try_send(AgentMessage::JobLog { job_id, seq, stream, line: LogLine::truncate(&line) });
        seq = seq.wrapping_add(1);
    })
    .await
}

/// A project's state, read from `status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// What's live.
    pub live: Option<VersionLabel>,
    /// The version before it.
    pub previous: Option<VersionLabel>,
    /// The script's overall verdict.
    pub healthy: bool,
    /// Each service's state.
    pub services: BTreeMap<Label, Label>,
}

/// The fields of `status --json` the agent uses; anything else is ignored.
#[derive(Debug, Deserialize)]
struct StatusJson {
    live: Option<String>,
    previous: Option<String>,
    healthy: bool,
    #[serde(default)]
    services: BTreeMap<String, String>,
}

/// Keeps the characters a [`Label`] allows, cut to its length; `unknown` if nothing is left.
fn label(text: &str) -> Label {
    let kept: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || ".-_@+".contains(c) { c } else { '-' })
        .take(64)
        .collect();
    kept.parse().unwrap_or_else(|_| "unknown".parse().expect("valid label"))
}

/// Runs `status --json` and parses its single JSON object.
///
/// # Errors
/// A message saying why the state couldn't be read.
pub async fn status(project: &ProjectConfig) -> Result<Snapshot, String> {
    let ran = run(project, &arguments(project, &Action::Status), STATUS_TIMEOUT, true, |_, _| {}).await;
    match ran.exit {
        Some(Exit::Code(0)) => {}
        Some(other) => {
            let (_, message) =
                outcome(&other, ran.last_stdout.as_deref(), ran.last_stderr.as_deref(), STATUS_TIMEOUT);
            return Err(format!("status failed: {}", message.unwrap_or_else(|| "exit code 1".into())));
        }
        None => return Err("status failed".into()),
    }
    let parsed: StatusJson = serde_json::from_slice(&ran.captured)
        .map_err(|e| format!("status --json printed invalid JSON: {e}"))?;
    let version = |v: Option<String>| -> Result<Option<VersionLabel>, String> {
        v.map(|s| s.parse::<VersionLabel>().map_err(|e| format!("status --json: {e}"))).transpose()
    };
    Ok(Snapshot {
        live: version(parsed.live)?,
        previous: version(parsed.previous)?,
        healthy: parsed.healthy,
        services: parsed.services.iter().map(|(k, v)| (label(k), label(v))).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn project(extra: &str) -> ProjectConfig {
        let text = format!(
            "[server]\naddress = \"x:1\"\nname = \"x\"\nca = \"/x\"\ncert = \"/x\"\nkey = \"/x\"\n[[project]]\nname = \"p\"\ndriver = \"script\"\nscript = \"/x/deploy.sh\"\n{extra}"
        );
        Config::parse(&text).unwrap().projects.remove(0)
    }

    #[tokio::test]
    async fn a_script_still_open_for_writing_is_started_once_it_is_closed() {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deploy.sh");
        let mut writer =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&path).unwrap();
        writer.write_all(b"#!/bin/sh\necho started\n").unwrap();
        let mut cmd = Command::new(&path);
        cmd.stdout(Stdio::null());
        let closer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(writer);
        });
        let mut child = spawn(&mut cmd).await.expect("started after the writer closed");
        assert!(child.wait().await.unwrap().success());
        closer.await.unwrap();
    }

    /// A project whose script is `body` (a POSIX shell script), with `extra` config lines.
    fn scripted(dir: &std::path::Path, body: &str, extra: &str) -> ProjectConfig {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("deploy.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut p = project(extra);
        p.script = path;
        p
    }

    #[tokio::test]
    async fn data_refreshes_need_the_projects_declaration_and_pass_the_reference() {
        let by: Login = "mario-f".parse().unwrap();
        let export = Action::ExportData { by: by.clone(), unscrubbed: false };
        let undeclared = project("");
        let finished = execute(&undeclared, &export, |_, _| {}).await;
        assert_eq!(finished.outcome, Outcome::Rejected);
        assert!(finished.message.unwrap().to_string().starts_with("p doesn't take data refreshes"));

        let declared = project("refresh_data = true");
        assert_eq!(arguments(&declared, &export), ["refresh-data", "export", "--by", "mario-f"]);
        let open = Action::ExportData { by: by.clone(), unscrubbed: true };
        assert_eq!(
            arguments(&declared, &open),
            ["refresh-data", "export", "--by", "mario-f", "--unscrubbed"]
        );
        let reference: DataRef = "s3://bucket/app/2026-12-03.dump".parse().unwrap();
        let import = Action::ImportData { reference: reference.clone(), by };
        assert_eq!(
            arguments(&declared, &import),
            ["refresh-data", "import", "s3://bucket/app/2026-12-03.dump", "--by", "mario-f"]
        );

        // A successful export reports its reference and that it scrubbed the copy.
        let dir = tempfile::tempdir().unwrap();
        let ok = scripted(
            dir.path(),
            r#"[ "$1" = refresh-data ] || exit 2
echo "dumping"
echo '{"reference": "s3://bucket/app/2026-12-03.dump", "scrubbed": true}'"#,
            "refresh_data = true",
        );
        let finished = execute(&ok, &export, |_, _| {}).await;
        assert_eq!(finished.outcome, Outcome::Succeeded, "{:?}", finished.message);
        assert_eq!(finished.export, Some(DataExport { reference, scrubbed: true }));
        assert_eq!((finished.live, finished.previous), (None, None), "an export doesn't read the status");

        // An unscrubbed copy only when the chain allows it; a missing report fails.
        let raw = scripted(
            dir.path(),
            r#"echo '{"reference": "file:/tmp/x", "scrubbed": false}'"#,
            "refresh_data = true",
        );
        let finished = execute(&raw, &export, |_, _| {}).await;
        assert_eq!(finished.outcome, Outcome::Failed);
        assert!(finished.message.unwrap().to_string().contains("isn't scrubbed"));
        let finished = execute(&raw, &open, |_, _| {}).await;
        assert_eq!(
            (finished.outcome, finished.export.map(|e| e.scrubbed)),
            (Outcome::Succeeded, Some(false))
        );
        let silent = scripted(dir.path(), "echo done", "refresh_data = true");
        let finished = execute(&silent, &export, |_, _| {}).await;
        assert_eq!(finished.outcome, Outcome::Failed);
        assert!(finished.message.unwrap().to_string().contains("as its last line"));
        let spaced = scripted(
            dir.path(),
            r#"echo '{"reference": "has space", "scrubbed": true}'"#,
            "refresh_data = true",
        );
        assert_eq!(execute(&spaced, &export, |_, _| {}).await.outcome, Outcome::Failed);
        let dashed = scripted(
            dir.path(),
            r#"echo '{"reference": "--unscrubbed", "scrubbed": true}'"#,
            "refresh_data = true",
        );
        let finished = execute(&dashed, &export, |_, _| {}).await;
        assert_eq!(finished.outcome, Outcome::Failed);
        assert!(
            finished.message.unwrap().to_string().ends_with("not starting with -"),
            "the message names the rule"
        );
    }

    #[tokio::test]
    async fn candidate_versions_need_the_projects_declaration() {
        let rc: Version = "v1.5.0-rc.2".parse().unwrap();
        let by: Login = "mario-f".parse().unwrap();
        let deploy = Action::Deploy { version: rc, by, major: false };
        let undeclared = project("");
        assert!(!undeclared.release_candidates);
        let finished = execute(&undeclared, &deploy, |_, _| {}).await;
        assert_eq!(finished.outcome, Outcome::Rejected);
        let message = finished.message.unwrap().to_string();
        assert!(message.starts_with("p doesn't accept candidate versions such as v1.5.0-rc.2"), "{message}");
        let declared = project("release_candidates = true");
        assert!(declared.release_candidates);
        assert_eq!(arguments(&declared, &deploy), vec!["v1.5.0-rc.2", "--by", "mario-f"]);
        let finished = execute(&declared, &deploy, |_, _| {}).await;
        assert!(
            finished.message.unwrap().to_string().starts_with("cannot start the script"),
            "a declared project gets as far as running its script"
        );
    }

    #[test]
    fn arguments_follow_the_contract_and_never_start_with_an_option() {
        let p = project("major_flag = \"--major\"");
        let v: Version = "v2.0.0".parse().unwrap();
        let by: Login = "mario-f".parse().unwrap();
        let forms = [
            (Action::Deploy { version: v, by: by.clone(), major: false }, vec!["v2.0.0", "--by", "mario-f"]),
            (
                Action::Deploy { version: v, by: by.clone(), major: true },
                vec!["v2.0.0", "--by", "mario-f", "--major"],
            ),
            (Action::Rollback { by: by.clone() }, vec!["rollback", "--by", "mario-f"]),
            (Action::Status, vec!["status", "--json"]),
        ];
        for (action, expected) in forms {
            let args = arguments(&p, &action);
            assert_eq!(args, expected);
            assert!(!args[0].starts_with('-'), "{args:?}");
        }
        let without_guard = project("by_flag = \"--user\"");
        assert_eq!(
            arguments(&without_guard, &Action::Deploy { version: v, by, major: true }),
            vec!["v2.0.0", "--user", "mario-f"],
            "no major flag configured: none passed"
        );
    }

    #[test]
    fn lines_are_split_capped_and_cleaned() {
        let mut l = Lines::default();
        let mut out = Vec::new();
        l.push(b"one\r\ntw", &mut out);
        l.push(b"o\n\xff\n", &mut out);
        assert_eq!(out, ["one", "two", "\u{fffd}"]);
        l.push(&vec![b'x'; MAX_LOG_LINE * 3], &mut out);
        l.push(b"\nend", &mut out);
        assert!(out[3].len() <= MAX_LOG_LINE && out[3].ends_with('…'));
        assert_eq!(l.finish().as_deref(), Some("end"));
        assert_eq!(l.finish(), None);
    }

    #[test]
    fn exit_codes_map_to_outcomes() {
        let limit = Duration::from_secs(5);
        let o = |e: Exit| outcome(&e, Some("out"), Some("✖ failed: tag not found"), limit);
        assert_eq!(o(Exit::Code(0)), (Outcome::Succeeded, None));
        assert_eq!(o(Exit::Code(1)).0, Outcome::Failed);
        assert_eq!(o(Exit::Code(2)), (Outcome::Rejected, Some("✖ failed: tag not found".into())));
        assert_eq!(o(Exit::Code(3)).0, Outcome::Busy);
        assert_eq!(o(Exit::Code(4)).0, Outcome::Broken);
        assert_eq!(
            o(Exit::Code(9)),
            (Outcome::Failed, Some("unexpected exit code 9: ✖ failed: tag not found".into()))
        );
        assert_eq!(o(Exit::Signal(9)).0, Outcome::Failed);
        let (oc, msg) = o(Exit::TimedOut);
        assert_eq!(oc, Outcome::Broken);
        assert!(msg.unwrap().contains("timed out after 5 s"));
        assert_eq!(o(Exit::NotStarted("no such file".into())).0, Outcome::Rejected);
        assert_eq!(outcome(&Exit::Code(1), Some("last out"), None, limit).1.as_deref(), Some("last out"));
    }

    #[test]
    fn labels_are_sanitised() {
        assert_eq!(label("healthy").as_str(), "healthy");
        assert_eq!(label("reverted ok").as_str(), "reverted-ok");
        assert_eq!(label(&"x".repeat(100)).as_str().len(), 64);
        assert_eq!(label("").as_str(), "unknown");
    }
}
