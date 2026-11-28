//! The connection to the control plane: connect out, say hello, stay alive, answer,
//! and reconnect with backoff whenever the connection is lost.

use std::time::Duration;

use halite_cicd_proto::{
    AgentMessage, FrameDecoder, Label, LogLine, Outcome, PROTOCOL_VERSION, ProjectName, ServerMessage,
    decode, encode, is_compatible,
};
use halite_core::About;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout};
use tracing::{info, warn};

use crate::backoff::Backoff;
use crate::config::Config;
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
    /// Projects announced in `Hello` (from the config, from story E2-S2).
    pub projects: Vec<ProjectName>,
}

const READ_BUF: usize = 16 * 1024;
const NOT_YET: &str = "this agent version can't do that yet";

impl Agent {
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
            projects: self.projects.clone(),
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
                    let reply = match reply(message) {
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

/// The agent's answer to a message received after the welcome.
fn reply(message: ServerMessage) -> Result<AgentMessage, String> {
    match message {
        ServerMessage::Ping {} => Ok(AgentMessage::Pong {}),
        ServerMessage::Status { project } => {
            Ok(AgentMessage::StatusError { project, message: LogLine::truncate(NOT_YET) })
        }
        ServerMessage::Deploy { job_id, .. } | ServerMessage::Rollback { job_id, .. } => {
            Ok(AgentMessage::JobResult {
                job_id,
                outcome: Outcome::Rejected,
                live: None,
                previous: None,
                duration_ms: 0,
                message: Some(LogLine::truncate(NOT_YET)),
            })
        }
        other @ (ServerMessage::Welcome { .. } | ServerMessage::Refused { .. }) => {
            Err(format!("unexpected {} after the welcome", kind(&other)))
        }
    }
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

    #[test]
    fn ping_gets_pong_and_jobs_are_refused_for_now() {
        assert_eq!(reply(ServerMessage::Ping {}).unwrap(), AgentMessage::Pong {});
        let deploy = ServerMessage::Deploy {
            job_id: 7,
            project: "p".parse().unwrap(),
            version: "v1.0.0".parse().unwrap(),
            by: "u".parse().unwrap(),
            major: false,
        };
        match reply(deploy).unwrap() {
            AgentMessage::JobResult { job_id: 7, outcome: Outcome::Rejected, message: Some(_), .. } => {}
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            reply(ServerMessage::Status { project: "p".parse().unwrap() }).unwrap(),
            AgentMessage::StatusError { .. }
        ));
        assert!(reply(ServerMessage::Welcome { protocol: 1 }).is_err());
    }

    #[test]
    fn load_is_read_when_available() {
        if std::path::Path::new("/proc/loadavg").exists() {
            let _ = load_milli();
        }
    }
}
