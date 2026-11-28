//! The connection to the control plane: connect out, say hello, stay alive, answer,
//! and reconnect with backoff whenever the connection is lost.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use halite_cicd_proto::{
    AgentMessage, FrameDecoder, JobId, Label, LogLine, Outcome, PROTOCOL_VERSION, ProjectName, ServerMessage,
    decode, encode, is_compatible,
};
use halite_core::About;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout};
use tracing::{error, info, warn};

use crate::backoff::Backoff;
use crate::config::Config;
use crate::state::{Finished, StateError, StateStore};
use crate::tls::{self, Tls, TlsError};

/// Timings of the connection. The defaults are for production; tests shorten them.
#[derive(Debug, Clone)]
pub struct Timing {
    /// How often the agent sends a heartbeat.
    pub heartbeat: Duration,
    /// Silence from the control plane after which the connection counts as dead
    /// (the control plane pings every 20 s).
    pub silence: Duration,
    /// Limit for the TCP connection plus the TLS handshake.
    pub connect: Duration,
    /// Limit for the control plane's answer to `Hello`.
    pub hello: Duration,
    /// First reconnect delay.
    pub backoff_min: Duration,
    /// Longest reconnect delay.
    pub backoff_max: Duration,
    /// A connection that stayed up this long resets the backoff to its minimum.
    pub stable_after: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            heartbeat: Duration::from_secs(15),
            silence: Duration::from_secs(60),
            connect: Duration::from_secs(10),
            hello: Duration::from_secs(10),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            stable_after: Duration::from_secs(60),
        }
    }
}

/// How one connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// Shutdown was requested; don't reconnect.
    Shutdown,
    /// The control plane refused this agent; retry after the longest delay.
    Refused(String),
    /// Connecting failed or the connection broke; retry with backoff.
    Lost(String),
}

/// The agent's connection logic.
#[derive(Debug, Clone)]
pub struct Agent {
    /// The loaded configuration.
    pub config: Config,
    /// Connection timings.
    pub timing: Timing,
    /// This binary's name and version (sent in `Hello`).
    pub about: About,
    state: Arc<Mutex<StateStore>>,
}

const READ_BUF: usize = 16 * 1024;
const NOT_YET: &str = "this agent version can't do that yet";

impl Agent {
    /// Opens the agent's state and logs any warnings about it (damaged file, interrupted jobs).
    ///
    /// # Errors
    /// [`StateError`] if the state directory or file can't be used.
    pub fn new(config: Config, timing: Timing, about: About) -> Result<Self, StateError> {
        let (state, warnings) = StateStore::open(&config.state_dir)?;
        for w in warnings {
            warn!("{w}");
        }
        Ok(Self { config, timing, about, state: Arc::new(Mutex::new(state)) })
    }

    /// The projects announced in `Hello`.
    #[must_use]
    pub fn projects(&self) -> Vec<ProjectName> {
        self.config.projects.iter().map(|p| p.name.clone()).collect()
    }

    /// Connects, and keeps reconnecting, until `shutdown` turns true (or its sender is dropped).
    ///
    /// # Errors
    /// [`TlsError`] if the configured certificates can't be loaded; nothing else is fatal.
    pub async fn run(&self, mut shutdown: watch::Receiver<bool>) -> Result<(), TlsError> {
        let tls = tls::build(&self.config.server)?;
        let mut backoff = Backoff::new(self.timing.backoff_min, self.timing.backoff_max);
        loop {
            if *shutdown.borrow() {
                return Ok(());
            }
            let mut welcomed_at = None;
            match self.session(&tls, &mut shutdown, &mut welcomed_at).await {
                End::Shutdown => return Ok(()),
                End::Refused(reason) => {
                    warn!("control plane refused this agent: {reason}");
                    backoff.jump_to_max();
                }
                End::Lost(reason) => {
                    warn!("connection lost: {reason}");
                    if welcomed_at.is_some_and(|t: Instant| t.elapsed() >= self.timing.stable_after) {
                        backoff.reset();
                    }
                }
            }
            let delay = backoff.next_delay();
            info!("reconnecting in {:.1} s", delay.as_secs_f64());
            tokio::select! {
                () = sleep(delay) => {}
                _ = shutdown.changed() => return Ok(()),
            }
        }
    }

    /// One connection, from connecting to its end.
    pub async fn session(
        &self,
        tls: &Tls,
        shutdown: &mut watch::Receiver<bool>,
        welcomed_at: &mut Option<Instant>,
    ) -> End {
        let address = &self.config.server.address;
        let connect = async {
            let tcp = TcpStream::connect(address).await?;
            tcp.set_nodelay(true)?;
            tls.connector.connect(tls.server_name.clone(), tcp).await
        };
        let stream = match timeout(self.timing.connect, connect).await {
            Err(_) => return End::Lost(format!("connecting to {address} timed out")),
            Ok(Err(e)) => return End::Lost(format!("cannot connect to {address}: {e}")),
            Ok(Ok(s)) => s,
        };
        let (mut rd, mut wr) = tokio::io::split(stream);
        let mut decoder = FrameDecoder::new();
        let mut buf = vec![0u8; READ_BUF];

        let hello = AgentMessage::Hello {
            agent_version: self.about.version.parse().unwrap_or_else(|_| fallback_label()),
            protocol: PROTOCOL_VERSION,
            projects: self.projects(),
        };
        if let Err(e) = send(&mut wr, &hello).await {
            return End::Lost(format!("cannot send hello: {e}"));
        }
        let answer = tokio::select! {
            r = timeout(self.timing.hello, next_message(&mut rd, &mut decoder, &mut buf)) => r,
            _ = shutdown.changed() => return close(&mut wr).await,
        };
        match answer {
            Err(_) => return End::Lost("no answer to hello".into()),
            Ok(Err(e)) => return End::Lost(e),
            Ok(Ok(ServerMessage::Welcome { protocol })) if is_compatible(protocol) => {}
            Ok(Ok(ServerMessage::Welcome { protocol })) => {
                return End::Lost(format!(
                    "control plane speaks protocol {protocol}, this agent {PROTOCOL_VERSION}"
                ));
            }
            Ok(Ok(ServerMessage::Refused { reason })) => return End::Refused(reason.to_string()),
            Ok(Ok(other)) => return End::Lost(format!("expected welcome, got {}", kind(&other))),
        }
        *welcomed_at = Some(Instant::now());
        info!("connected to {address}");

        let start = Instant::now();
        let mut heartbeat = interval_at(start + self.timing.heartbeat, self.timing.heartbeat);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_heard = Instant::now();
        loop {
            tokio::select! {
                _ = shutdown.changed() => return close(&mut wr).await,
                _ = heartbeat.tick() => {
                    let beat = AgentMessage::Heartbeat {
                        uptime_s: start.elapsed().as_secs(),
                        load_milli: load_milli(),
                    };
                    if let Err(e) = send(&mut wr, &beat).await {
                        return End::Lost(format!("cannot send heartbeat: {e}"));
                    }
                }
                m = next_message(&mut rd, &mut decoder, &mut buf) => {
                    let message = match m {
                        Ok(message) => message,
                        Err(e) => return End::Lost(e),
                    };
                    last_heard = Instant::now();
                    let reply = match self.handle(message) {
                        Ok(reply) => reply,
                        Err(e) => return End::Lost(e),
                    };
                    if let Err(e) = send(&mut wr, &reply).await {
                        return End::Lost(format!("cannot send reply: {e}"));
                    }
                }
                () = sleep_until(last_heard + self.timing.silence) => {
                    return End::Lost(format!(
                        "nothing heard from the control plane for {} s",
                        self.timing.silence.as_secs()
                    ));
                }
            }
        }
    }
}

impl Agent {
    /// The agent's answer to a message received after the welcome.
    fn handle(&self, message: ServerMessage) -> Result<AgentMessage, String> {
        match message {
            ServerMessage::Ping {} => Ok(AgentMessage::Pong {}),
            ServerMessage::Status { project } => {
                let text = if self.config.project(&project).is_some() {
                    NOT_YET.to_owned()
                } else {
                    unknown(&project)
                };
                Ok(AgentMessage::StatusError { project, message: LogLine::truncate(&text) })
            }
            ServerMessage::Deploy { job_id, project, .. }
            | ServerMessage::Rollback { job_id, project, .. } => Ok(self.job(job_id, project)),
            other @ (ServerMessage::Welcome { .. } | ServerMessage::Refused { .. }) => {
                Err(format!("unexpected {} after the welcome", kind(&other)))
            }
        }
    }

    /// Answers a deploy or rollback. A job ID seen before gets its recorded result,
    /// never a second run.
    fn job(&self, job_id: JobId, project: ProjectName) -> AgentMessage {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(record) = state.lookup(job_id) {
            if record.project != project {
                let text = format!("job {job_id} was already used for project {}", record.project);
                return Finished::now(Outcome::Rejected, &text).to_message(job_id);
            }
            if let Some(finished) = &record.finished {
                info!("job {job_id} was sent again; answering with its recorded result");
                return finished.to_message(job_id);
            }
        }
        let finished = if self.config.project(&project).is_some() {
            // Running the project's driver arrives with story E2-S3a.
            Finished::now(Outcome::Rejected, NOT_YET)
        } else {
            Finished::now(Outcome::Rejected, &unknown(&project))
        };
        let reply = finished.to_message(job_id);
        if let Err(e) = state.finish(job_id, project, finished) {
            error!("cannot record job {job_id}: {e}");
        }
        reply
    }
}

fn unknown(project: &ProjectName) -> String {
    format!("project {project} isn't configured on this agent")
}

fn kind(m: &ServerMessage) -> &'static str {
    match m {
        ServerMessage::Welcome { .. } => "welcome",
        ServerMessage::Refused { .. } => "refused",
        ServerMessage::Deploy { .. } => "deploy",
        ServerMessage::Rollback { .. } => "rollback",
        ServerMessage::Status { .. } => "status",
        ServerMessage::Ping {} => "ping",
    }
}

fn fallback_label() -> Label {
    "unknown".parse().expect("valid label")
}

/// Reads until a whole message has arrived. Cancel-safe: bytes are only consumed
/// into `decoder`, which outlives this future.
async fn next_message<R: AsyncRead + Unpin>(
    rd: &mut R,
    decoder: &mut FrameDecoder,
    buf: &mut [u8],
) -> Result<ServerMessage, String> {
    loop {
        if let Some(frame) = decoder.next_frame().map_err(|e| format!("protocol error: {e}"))? {
            return decode(&frame).map_err(|e| format!("protocol error: {e}"));
        }
        let n = rd.read(buf).await.map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Err("the control plane closed the connection".into());
        }
        decoder.push(&buf[..n]).map_err(|e| format!("protocol error: {e}"))?;
    }
}

async fn send<W: AsyncWrite + Unpin>(wr: &mut W, message: &AgentMessage) -> std::io::Result<()> {
    let frame = encode(message).map_err(std::io::Error::other)?;
    wr.write_all(&frame).await?;
    wr.flush().await
}

/// Ends the TLS session cleanly (`close_notify`), then reports a shutdown.
async fn close<W: AsyncWrite + Unpin>(wr: &mut W) -> End {
    let _ = timeout(Duration::from_secs(2), wr.shutdown()).await;
    End::Shutdown
}

/// One-minute load average × 1000, from `/proc/loadavg` (0 if unavailable).
fn load_milli() -> u32 {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|l| l.parse::<f64>().ok()))
        .map_or(0, |l| {
            let milli = (l * 1000.0).round();
            if milli.is_finite() && milli >= 0.0 && milli <= f64::from(u32::MAX) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let v = milli as u32;
                v
            } else {
                0
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(dir: &std::path::Path) -> Agent {
        let config = Config::parse(&format!(
            "state_dir = \"{}\"\n[server]\naddress = \"127.0.0.1:1\"\nname = \"x\"\nca = \"/x\"\ncert = \"/x\"\nkey = \"/x\"",
            dir.display()
        ))
        .unwrap();
        Agent::new(config, Timing::default(), About::new("halite-agent", "0.1.0")).unwrap()
    }

    fn deploy(job_id: JobId, project: &str) -> ServerMessage {
        ServerMessage::Deploy {
            job_id,
            project: project.parse().unwrap(),
            version: "v1.0.0".parse().unwrap(),
            by: "u".parse().unwrap(),
            major: false,
        }
    }

    #[test]
    fn ping_gets_pong_unknown_projects_are_rejected_and_welcome_is_a_protocol_error() {
        let dir = tempfile::tempdir().unwrap();
        let a = agent(dir.path());
        assert_eq!(a.handle(ServerMessage::Ping {}).unwrap(), AgentMessage::Pong {});
        match a.handle(deploy(7, "p")).unwrap() {
            AgentMessage::JobResult { job_id: 7, outcome: Outcome::Rejected, message: Some(m), .. } => {
                assert!(m.as_str().contains("isn't configured"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        match a.handle(ServerMessage::Status { project: "p".parse().unwrap() }).unwrap() {
            AgentMessage::StatusError { message, .. } => {
                assert!(message.as_str().contains("isn't configured"));
            }
            other => panic!("{other:?}"),
        }
        assert!(a.handle(ServerMessage::Welcome { protocol: 1 }).is_err());
    }

    #[test]
    fn a_repeated_job_gets_its_recorded_result_even_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let first = agent(dir.path()).handle(deploy(11, "p")).unwrap();
        let again = agent(dir.path()).handle(deploy(11, "p")).unwrap();
        assert_eq!(first, again);
        match agent(dir.path()).handle(deploy(11, "other")).unwrap() {
            AgentMessage::JobResult { outcome: Outcome::Rejected, message: Some(m), .. } => {
                assert!(m.as_str().contains("already used for project p"), "{m}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn load_is_read_when_available() {
        if std::path::Path::new("/proc/loadavg").exists() {
            let _ = load_milli();
        }
    }
}
