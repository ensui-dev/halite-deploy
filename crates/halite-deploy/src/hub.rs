//! The host listener and hub: accepts hosts over mutual TLS, enrols new ones, keeps
//! track of connected ones, and keeps their connections healthy.
//!
//! - TLS 1.3 only, with this control plane's server certificate. A client certificate is
//!   optional at the TLS level so new hosts can enrol, but a connection without one may
//!   only send `enrol`; anything else is refused.
//! - With a certificate, the host must be the current, unrevoked holder of it (checked
//!   by fingerprint), say `hello` with a compatible protocol, and gets `welcome`.
//! - The hub pings every [`HubTiming::ping`] (hosts drop a connection after 60 s of
//!   silence), drops hosts silent for [`HubTiming::silence`], and re-checks every
//!   [`HubTiming::recheck`] that the host is still the holder (revoked or enrolled
//!   again elsewhere means disconnected). A newer connection from the same host
//!   replaces an older one.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use halite_deploy_proto::{
    FrameDecoder, HostMessage, Label, LogLine, PROTOCOL_VERSION, Pem, ProjectName, ServerMessage,
    VersionLabel, decode, encode, is_compatible,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use sqlx::PgPool;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

use crate::audit::{self, Event, Outcome as AuditOutcome};
use crate::ca::{Ca, sha256_hex};
use crate::hosts::{self, HostRow};
use crate::jobs;

/// Timings of host connections. Defaults are for production; tests shorten them.
#[derive(Debug, Clone)]
pub struct HubTiming {
    /// Limit for the TLS handshake.
    pub handshake: Duration,
    /// Limit for the first message (hello or enrol).
    pub first_message: Duration,
    /// How often the hub pings each host (hosts give up after 60 s of silence).
    pub ping: Duration,
    /// Silence after which the hub drops a host (hosts heartbeat every 15 s).
    pub silence: Duration,
    /// How often a connected host is re-checked against the registry.
    pub recheck: Duration,
    /// How often `last_seen_at` is written while connected.
    pub seen_every: Duration,
    /// How long to wait for a host's answer to a status request (the script gets 1 minute).
    pub status: Duration,
}

impl Default for HubTiming {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(10),
            first_message: Duration::from_secs(10),
            ping: Duration::from_secs(20),
            silence: Duration::from_mins(1),
            recheck: Duration::from_secs(10),
            seen_every: Duration::from_mins(1),
            status: Duration::from_secs(75),
        }
    }
}

/// Most host connections open at once (including ones still handshaking).
pub const MAX_CONNECTIONS: usize = 256;
const READ_BUF: usize = 16 * 1024;

/// What the hub knows about a connected host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connected {
    /// The host's ID in the registry.
    pub id: i64,
    /// Its name.
    pub name: String,
    /// Where it connected from.
    pub address: SocketAddr,
    /// The host version it reported.
    pub version: String,
    /// The projects it reported.
    pub projects: Vec<ProjectName>,
}

/// A project's state as its script's `status --json` reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    /// What's live, if anything.
    pub live: Option<VersionLabel>,
    /// The version before it, if any.
    pub previous: Option<VersionLabel>,
    /// The script's overall health verdict.
    pub healthy: bool,
    /// Each service's state, e.g. `backend` → `healthy`.
    pub services: BTreeMap<Label, Label>,
}

/// Why a status request got no report.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StatusFailure {
    /// The host isn't connected.
    #[error("the server's host isn't connected")]
    Offline,
    /// The host answered that the state couldn't be read.
    #[error("the status couldn't be read: {0}")]
    Script(String),
    /// No answer in time.
    #[error("the server's host didn't answer within {0} s")]
    Timeout(u64),
    /// The host disconnected before answering.
    #[error("the server's host disconnected before answering")]
    Disconnected,
}

type StatusAnswer = Result<StatusReport, StatusFailure>;

/// Why a project change (story S2) wasn't applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChangeFailure {
    /// The host isn't connected: changes aren't queued.
    #[error("the server's host isn't connected")]
    Offline,
    /// The host refused it; nothing was changed.
    #[error("{0}")]
    Refused(String),
    /// No answer in time.
    #[error("the server's host didn't answer within {0} s")]
    Timeout(u64),
    /// The host disconnected before answering.
    #[error("the server's host disconnected before answering")]
    Disconnected,
}

type ChangeAnswer = Result<halite_deploy_proto::ProjectDefinition, ChangeFailure>;

/// Callers waiting for one project's status; one request is in flight for all of them.
struct PendingStatus {
    sent: Instant,
    waiters: Vec<oneshot::Sender<StatusAnswer>>,
}

struct Session {
    serial: u64,
    info: Connected,
    commands: mpsc::Sender<ServerMessage>,
    kick: watch::Sender<Option<String>>,
}

/// The hub shared by every host connection.
pub struct Hub {
    pool: PgPool,
    ca: Arc<Ca>,
    timing: HubTiming,
    sessions: Mutex<HashMap<i64, Session>>,
    serials: AtomicU64,
    slots: Arc<Semaphore>,
    changes: broadcast::Sender<()>,
    job_events: broadcast::Sender<Option<i64>>,
    statuses: Mutex<HashMap<(i64, String), PendingStatus>>,
    project_changes: Mutex<HashMap<u64, (i64, oneshot::Sender<ChangeAnswer>)>>,
    late_changes: Mutex<HashMap<u64, LateChange>>,
    change_ids: AtomicU64,
}

/// A change that timed out: a host may still apply it and answer late, and then it's audited
/// for the person who asked.
#[derive(Debug)]
struct LateChange {
    host_id: i64,
    project: String,
    by: String,
    what: String,
    since: Instant,
}

/// How long a timed-out change is remembered for a late answer.
const LATE_CHANGE_WINDOW: Duration = Duration::from_secs(600);

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub").field("connected", &self.connected().len()).finish_non_exhaustive()
    }
}

/// The listener couldn't be set up.
#[derive(Debug, thiserror::Error)]
pub enum HubError {
    /// The CA's server certificate or key couldn't be used.
    #[error("host listener TLS setup failed: {0}")]
    Tls(String),
}

/// Why a session ended (logged).
enum End {
    Closed(String),
    Refused(String),
}

impl Hub {
    /// A hub using `pool` for the registry and `ca` for enrolment and renewal.
    #[must_use]
    pub fn new(pool: PgPool, ca: Arc<Ca>, timing: HubTiming) -> Arc<Self> {
        Arc::new(Self {
            pool,
            ca,
            timing,
            sessions: Mutex::new(HashMap::new()),
            serials: AtomicU64::new(0),
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            changes: broadcast::channel(16).0,
            job_events: broadcast::channel(1024).0,
            statuses: Mutex::new(HashMap::new()),
            project_changes: Mutex::new(HashMap::new()),
            late_changes: Mutex::new(HashMap::new()),
            change_ids: AtomicU64::new(1),
        })
    }

    /// The TLS acceptor for the host listener: TLS 1.3, this CA's server certificate,
    /// client certificates from this CA verified when presented (optional, for enrolment).
    ///
    /// # Errors
    /// [`HubError::Tls`] if the certificate, key or CA can't be used.
    pub fn acceptor(&self) -> Result<TlsAcceptor, HubError> {
        let tls = |e: &dyn std::fmt::Display| HubError::Tls(e.to_string());
        let chain: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(self.ca.server_chain_pem.as_bytes())
                .collect::<Result<_, _>>()
                .map_err(|e| tls(&e))?;
        let key = PrivateKeyDer::from_pem_slice(self.ca.server_key_pem.as_bytes()).map_err(|e| tls(&e))?;
        let mut roots = rustls::RootCertStore::empty();
        for ca in CertificateDer::pem_slice_iter(self.ca.cert_pem.as_bytes()) {
            roots.add(ca.map_err(|e| tls(&e))?).map_err(|e| tls(&e))?;
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .allow_unauthenticated()
            .build()
            .map_err(|e| tls(&e))?;
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| tls(&e))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)
            .map_err(|e| tls(&e))?;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }

    /// Notified whenever a host connects or disconnects, or [`Hub::notify`] is called
    /// (e.g. after an admin changes the registry), so pages can refresh live.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }

    /// Tells subscribers that the hosts' state changed.
    pub fn notify(&self) {
        let _ = self.changes.send(());
    }

    /// Woken whenever a job gets output or changes state: `Some(job id)`, or `None` when
    /// several jobs may have changed (a host disconnected). Carries no data: listeners
    /// re-read the job, so a missed or lagged wake-up loses nothing.
    #[must_use]
    pub fn job_events(&self) -> broadcast::Receiver<Option<i64>> {
        self.job_events.subscribe()
    }

    /// Wakes job listeners.
    pub fn job_changed(&self, job: Option<i64>) {
        let _ = self.job_events.send(job);
    }

    /// The hosts connected now.
    #[must_use]
    pub fn connected(&self) -> Vec<Connected> {
        let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all: Vec<Connected> = sessions.values().map(|s| s.info.clone()).collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    /// Sends a message to a connected host. Returns false if it isn't connected.
    pub async fn send(&self, host_id: i64, message: ServerMessage) -> bool {
        let tx = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&host_id)
            .map(|s| s.commands.clone());
        match tx {
            Some(tx) => tx.send(message).await.is_ok(),
            None => false,
        }
    }

    /// Asks a connected host for a project's status (its script's `status --json`) and
    /// waits for the answer. Callers asking for the same project at the same time share
    /// one request.
    ///
    /// # Errors
    /// [`StatusFailure`] when the host is offline, can't read the state, doesn't answer
    /// within [`HubTiming::status`], or disconnects first.
    pub async fn status(&self, host_id: i64, project: &ProjectName) -> StatusAnswer {
        let key = (host_id, project.to_string());
        let (tx, rx) = oneshot::channel();
        let ask = {
            let mut pending = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = pending
                .entry(key.clone())
                .or_insert_with(|| PendingStatus { sent: Instant::now(), waiters: Vec::new() });
            entry.waiters.retain(|w| !w.is_closed());
            // A request older than the time limit is presumed lost: ask again.
            let ask = entry.waiters.is_empty() || entry.sent.elapsed() > self.timing.status;
            if ask {
                entry.sent = Instant::now();
            }
            entry.waiters.push(tx);
            ask
        };
        if ask && !self.send(host_id, ServerMessage::Status { project: project.clone() }).await {
            self.answer_status(host_id, project.as_str(), &Err(StatusFailure::Offline));
        }
        match timeout(self.timing.status, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(StatusFailure::Disconnected),
            Err(_) => Err(StatusFailure::Timeout(self.timing.status.as_secs())),
        }
    }

    /// Asks a connected host to change some of a project's settings (epic F1, story S2) and
    /// waits for its answer: the project's definition as it is now, which is also recorded.
    ///
    /// # Errors
    /// [`ChangeFailure`]: offline (changes aren't queued), refused, no answer in time, or
    /// disconnected first.
    pub async fn change_project(
        &self,
        host_id: i64,
        target: &str,
        project: &ProjectName,
        changes: halite_deploy_proto::ProjectChanges,
        by: halite_deploy_proto::Login,
    ) -> ChangeAnswer {
        let request_id = self.change_ids.fetch_add(1, Ordering::Relaxed);
        let late = LateChange {
            host_id,
            project: target.to_owned(),
            by: by.to_string(),
            what: crate::project_changes::describe(&changes),
            since: Instant::now(),
        };
        let (tx, rx) = oneshot::channel();
        self.project_changes.lock().unwrap_or_else(PoisonError::into_inner).insert(request_id, (host_id, tx));
        let message = ServerMessage::ChangeProject { request_id, project: project.clone(), changes, by };
        if !self.send(host_id, message).await {
            self.project_changes.lock().unwrap_or_else(PoisonError::into_inner).remove(&request_id);
            return Err(ChangeFailure::Offline);
        }
        let answer = match timeout(self.timing.status, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(ChangeFailure::Disconnected),
            Err(_) => Err(ChangeFailure::Timeout(self.timing.status.as_secs())),
        };
        self.project_changes.lock().unwrap_or_else(PoisonError::into_inner).remove(&request_id);
        if matches!(answer, Err(ChangeFailure::Timeout(_))) {
            let mut waiting = self.late_changes.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.retain(|_, l| l.since.elapsed() < LATE_CHANGE_WINDOW);
            waiting.insert(request_id, late);
        }
        answer
    }

    /// Audits app changes the host's config file replaced (story S2b).
    async fn changes_replaced(
        &self,
        host: &HostRow,
        project: &ProjectName,
        replaced: &[halite_deploy_proto::AppChange],
    ) {
        let actor = format!("host:{}", host.name);
        for change in replaced {
            let detail = format!(
                "{}'s {} set by {} on {} was replaced by the config file on {}",
                project,
                change.setting.as_str().replace('_', " "),
                change.by,
                crate::project_changes::date(change.at),
                host.name
            );
            let e = Event {
                actor: &actor,
                action: "project.override_replaced",
                target: Some(project.as_str()),
                outcome: AuditOutcome::Ok,
                address: None,
                detail: Some(&detail),
            };
            audit::record(&self.pool, e).await;
        }
    }

    /// Records a project's definition after a change, audits image changes, and answers.
    async fn project_changed(
        &self,
        host: &HostRow,
        request_id: u64,
        definition: halite_deploy_proto::ProjectDefinition,
    ) {
        match hosts::put_definition(&self.pool, host.id, &definition).await {
            Ok(changes) => {
                let actor = format!("host:{}", host.name);
                for change in &changes {
                    let e = Event {
                        actor: &actor,
                        action: "host.images",
                        target: Some(host.name.as_str()),
                        outcome: AuditOutcome::Ok,
                        address: None,
                        detail: Some(change),
                    };
                    audit::record(&self.pool, e).await;
                }
            }
            Err(e) => warn!("host {}: cannot record {}'s definition: {e}", host.name, definition.name),
        }
        if !self.answer_change(host.id, request_id, Ok(definition)) {
            self.late_change_applied(host, request_id).await;
        }
    }

    /// Audits a change a host applied after the request timed out, for the person who asked.
    async fn late_change_applied(&self, host: &HostRow, request_id: u64) {
        let late = {
            let mut waiting = self.late_changes.lock().unwrap_or_else(PoisonError::into_inner);
            match waiting.get(&request_id) {
                Some(l) if l.host_id == host.id => waiting.remove(&request_id),
                _ => None,
            }
        };
        let Some(late) = late else { return };
        // The same entry as for a timely answer.
        let e = Event {
            actor: &late.by,
            action: "project.change",
            target: Some(&late.project),
            outcome: AuditOutcome::Ok,
            address: None,
            detail: Some(&late.what),
        };
        audit::record(&self.pool, e).await;
    }

    /// Answers whoever waits for a change; false if nobody does any more.
    fn answer_change(&self, host_id: i64, request_id: u64, answer: ChangeAnswer) -> bool {
        let waiter = {
            let mut pending = self.project_changes.lock().unwrap_or_else(PoisonError::into_inner);
            match pending.get(&request_id) {
                Some((a, _)) if *a == host_id => pending.remove(&request_id),
                _ => None,
            }
        };
        match waiter {
            Some((_, tx)) => {
                let _ = tx.send(answer);
                true
            }
            None => false,
        }
    }

    /// Hands an answer to everyone waiting for this project's status.
    fn answer_status(&self, host_id: i64, project: &str, answer: &StatusAnswer) {
        let waiters = self
            .statuses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(host_id, project.to_string()))
            .map_or_else(Vec::new, |p| p.waiters);
        for w in waiters {
            let _ = w.send(answer.clone());
        }
    }

    /// Accepts host connections until `shutdown` turns true.
    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        acceptor: TlsAcceptor,
        mut shutdown: watch::Receiver<bool>,
    ) {
        loop {
            let (tcp, address) = tokio::select! {
                _ = shutdown.changed() => break,
                accepted = listener.accept() => match accepted {
                    Ok(a) => a,
                    Err(e) => {
                        warn!("host listener: accept failed: {e}");
                        continue;
                    }
                },
            };
            let Ok(permit) = self.slots.clone().try_acquire_owned() else {
                warn!("host listener: {address} refused, {MAX_CONNECTIONS} connections already open");
                continue;
            };
            let (hub, acceptor, shutdown) = (self.clone(), acceptor.clone(), shutdown.clone());
            tokio::spawn(async move {
                let _permit = permit;
                hub.connection(tcp, address, &acceptor, shutdown).await;
            });
        }
        let kicks: Vec<_> = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|s| s.kick.clone())
            .collect();
        for k in kicks {
            let _ = k.send(Some("the control plane is stopping".into()));
        }
    }

    async fn connection(
        &self,
        tcp: TcpStream,
        address: SocketAddr,
        acceptor: &TlsAcceptor,
        shutdown: watch::Receiver<bool>,
    ) {
        let _ = tcp.set_nodelay(true);
        let tls = match timeout(self.timing.handshake, acceptor.accept(tcp)).await {
            Ok(Ok(tls)) => tls,
            Ok(Err(e)) => return debug!("host listener: {address}: TLS handshake failed: {e}"),
            Err(_) => return debug!("host listener: {address}: TLS handshake timed out"),
        };
        let fingerprint =
            tls.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| sha256_hex(c.as_ref()));
        let (mut rd, mut wr) = tokio::io::split(tls);
        let mut decoder = FrameDecoder::new();
        let mut buf = vec![0u8; READ_BUF];
        let first = match timeout(self.timing.first_message, next(&mut rd, &mut decoder, &mut buf)).await {
            Ok(Ok(m)) => m,
            Ok(Err(e)) => return debug!("host listener: {address}: {e}"),
            Err(_) => return debug!("host listener: {address}: no first message"),
        };
        let end = match fingerprint {
            None => self.enrolment(first, address, &mut wr).await,
            Some(fingerprint) => {
                self.session(
                    first,
                    fingerprint,
                    address,
                    (&mut rd, &mut wr),
                    (&mut decoder, &mut buf),
                    shutdown,
                )
                .await
            }
        };
        match end {
            End::Closed(why) => info!("host connection from {address} ended: {why}"),
            End::Refused(why) => {
                info!("host connection from {address} refused: {why}");
                let _ = send(&mut wr, &ServerMessage::Refused { reason: LogLine::truncate(&why) }).await;
            }
        }
        let _ = timeout(Duration::from_secs(2), wr.shutdown()).await;
    }

    /// A connection without a certificate: only `enrol` is allowed.
    async fn enrolment<W: AsyncWrite + Unpin>(
        &self,
        first: HostMessage,
        address: SocketAddr,
        wr: &mut W,
    ) -> End {
        let HostMessage::Enrol { token, csr, host_version } = first else {
            return End::Refused(
                "this connection has no client certificate: only enrolment is allowed".into(),
            );
        };
        match hosts::enrol(&self.pool, &self.ca, &token, csr.as_str(), &address.to_string()).await {
            Ok((name, issued)) => {
                let actor = format!("host:{name}");
                let addr = address.to_string();
                let version = host_version.to_string();
                let e = Event {
                    actor: &actor,
                    action: "host.enrol",
                    target: Some(&name),
                    outcome: AuditOutcome::Ok,
                    address: Some(&addr),
                    detail: Some(&version),
                };
                audit::record(&self.pool, e).await;
                let (Ok(certificate), Ok(ca), Ok(label)) =
                    (issued.pem.parse::<Pem>(), self.ca.cert_pem.parse::<Pem>(), name.parse())
                else {
                    return End::Closed("issued certificate couldn't be sent".into());
                };
                info!("host {name} enrolled from {address} (host {host_version})");
                let _ = send(wr, &ServerMessage::Enrolled { name: label, certificate, ca }).await;
                End::Closed(format!("enrolled {name}"))
            }
            Err(e) => {
                let addr = address.to_string();
                let detail = e.to_string();
                let ev = Event {
                    actor: "anonymous",
                    action: "host.enrol",
                    target: None,
                    outcome: AuditOutcome::Denied,
                    address: Some(&addr),
                    detail: Some(&detail),
                };
                audit::record(&self.pool, ev).await;
                End::Refused(detail)
            }
        }
    }

    /// A connection with a certificate: hello, welcome, then the session.
    async fn session<R, W>(
        &self,
        first: HostMessage,
        fingerprint: String,
        address: SocketAddr,
        (rd, wr): (&mut R, &mut W),
        (decoder, buf): (&mut FrameDecoder, &mut Vec<u8>),
        mut shutdown: watch::Receiver<bool>,
    ) -> End
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let Ok(Some(host)) = hosts::authenticate(&self.pool, &fingerprint).await else {
            let addr = address.to_string();
            let detail = format!("certificate {fingerprint} not accepted");
            let e = Event {
                actor: "anonymous",
                action: "host.connect",
                target: None,
                outcome: AuditOutcome::Denied,
                address: Some(&addr),
                detail: Some(&detail),
            };
            audit::record(&self.pool, e).await;
            return End::Refused(
                "this certificate isn't accepted (unknown, replaced or revoked host)".into(),
            );
        };
        let HostMessage::Hello { host_version, protocol, projects, candidates, refresh_data, definitions } =
            first
        else {
            return End::Refused("expected hello".into());
        };
        if !is_compatible(protocol) {
            return End::Refused(format!(
                "protocol {protocol} isn't supported; this control plane speaks {PROTOCOL_VERSION}"
            ));
        }
        let version = host_version.to_string();
        if let Err(e) = hosts::connected(&self.pool, host.id, &address.to_string(), &version, &projects).await
        {
            warn!("cannot record host {}: {e}", host.name);
        }
        if let Err(e) = hosts::set_refresh_data(&self.pool, host.id, &projects, &refresh_data).await {
            tracing::warn!("cannot record host {}'s data-refresh projects: {e}", host.name);
        }
        if let Err(e) = hosts::set_candidates(&self.pool, host.id, &projects, &candidates).await {
            warn!("cannot record host {}'s candidate projects: {e}", host.name);
        }
        match hosts::set_definitions(&self.pool, host.id, &projects, &definitions).await {
            Ok(changes) => {
                let actor = format!("host:{}", host.name);
                let addr = address.to_string();
                for change in &changes {
                    let e = Event {
                        actor: &actor,
                        action: "host.images",
                        target: Some(host.name.as_str()),
                        outcome: AuditOutcome::Ok,
                        address: Some(&addr),
                        detail: Some(change),
                    };
                    audit::record(&self.pool, e).await;
                }
            }
            Err(e) => warn!("cannot record host {}'s project definitions: {e}", host.name),
        }
        let (commands, mut queued) = mpsc::channel(64);
        let (kick, mut kicked) = watch::channel(None);
        let serial = self.register(&host, address, version, projects, commands, kick);
        if send(wr, &ServerMessage::Welcome { protocol: PROTOCOL_VERSION }).await.is_err() {
            self.unregister(host.id, serial);
            return End::Closed("couldn't send welcome".into());
        }
        info!("host {} connected from {address}", host.name);
        let end = self
            .run(&host, fingerprint, (rd, wr), (decoder, buf), &mut queued, &mut kicked, &mut shutdown)
            .await;
        if self.unregister(host.id, serial) {
            match jobs::connection_lost(&self.pool, host.id).await {
                Ok(0) => {}
                Ok(n) => {
                    info!("host {}: {n} unfinished job(s) marked lost until it reports back", host.name);
                    self.job_changed(None);
                }
                Err(e) => warn!("host {}: cannot mark jobs lost: {e}", host.name),
            }
        }
        let _ = hosts::seen(&self.pool, host.id).await;
        end
    }

    #[allow(clippy::too_many_arguments)]
    async fn run<R, W>(
        &self,
        host: &HostRow,
        mut fingerprint: String,
        (rd, wr): (&mut R, &mut W),
        (decoder, buf): (&mut FrameDecoder, &mut Vec<u8>),
        queued: &mut mpsc::Receiver<ServerMessage>,
        kicked: &mut watch::Receiver<Option<String>>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> End
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut ping = interval(self.timing.ping);
        ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
        ping.tick().await;
        let mut recheck = interval(self.timing.recheck);
        recheck.tick().await;
        let (mut last_heard, mut last_seen) = (Instant::now(), Instant::now());
        loop {
            let outgoing = tokio::select! {
                _ = shutdown.changed() => return End::Closed("the control plane is stopping".into()),
                _ = kicked.changed() => {
                    let why = kicked.borrow().clone().unwrap_or_else(|| "disconnected".into());
                    return End::Refused(why);
                }
                _ = ping.tick() => Some(ServerMessage::Ping {}),
                Some(command) = queued.recv() => Some(command),
                _ = recheck.tick() => {
                    match hosts::authenticate(&self.pool, &fingerprint).await {
                        Ok(Some(a)) if a.id == host.id => None,
                        Ok(_) => return End::Refused("this host was revoked or enrolled again".into()),
                        Err(e) => {
                            warn!("cannot re-check host {}: {e}", host.name);
                            None
                        }
                    }
                }
                m = next(rd, decoder, buf) => {
                    let message = match m {
                        Ok(m) => m,
                        Err(e) => return End::Closed(e),
                    };
                    last_heard = Instant::now();
                    if last_seen.elapsed() >= self.timing.seen_every {
                        last_seen = Instant::now();
                        let _ = hosts::seen(&self.pool, host.id).await;
                    }
                    match self.handle(host, message, &mut fingerprint).await {
                        Ok(reply) => reply,
                        Err(end) => return end,
                    }
                }
                () = sleep_until(last_heard + self.timing.silence) => {
                    return End::Closed(format!("nothing heard for {} s", self.timing.silence.as_secs()));
                }
            };
            if let Some(m) = outgoing
                && let Err(e) = send(wr, &m).await
            {
                return End::Closed(format!("cannot send: {e}"));
            }
        }
    }

    /// The hub's answer to a message from a connected host, if any.
    async fn handle(
        &self,
        host: &HostRow,
        message: HostMessage,
        fingerprint: &mut String,
    ) -> Result<Option<ServerMessage>, End> {
        match message {
            HostMessage::Heartbeat { .. } | HostMessage::Pong {} => Ok(None),
            HostMessage::Renew { csr } => {
                match hosts::renew(&self.pool, &self.ca, host, csr.as_str()).await {
                    Ok(issued) => {
                        info!("host {} renewed its certificate", host.name);
                        let actor = format!("host:{}", host.name);
                        let e = Event {
                            actor: &actor,
                            action: "host.renew",
                            target: Some(&host.name),
                            outcome: AuditOutcome::Ok,
                            address: None,
                            detail: None,
                        };
                        audit::record(&self.pool, e).await;
                        fingerprint.clone_from(&issued.fingerprint);
                        match issued.pem.parse::<Pem>() {
                            Ok(certificate) => Ok(Some(ServerMessage::Renewed { certificate })),
                            Err(_) => Ok(None),
                        }
                    }
                    Err(hosts::EnrolError::Invalid) => Err(End::Refused("this host was revoked".into())),
                    Err(e) => {
                        warn!("host {}: renewal refused: {e}", host.name);
                        Ok(None)
                    }
                }
            }
            HostMessage::JobLog { job_id, seq, stream, line } => {
                if let Err(e) = jobs::log(&self.pool, host.id, job_id, seq, stream, &line).await {
                    warn!("host {}: cannot store output of job {job_id}: {e}", host.name);
                }
                self.job_changed(i64::try_from(job_id).ok());
                Ok(None)
            }
            HostMessage::JobResult { job_id, outcome, live, previous, duration_ms, message, export } => {
                info!("host {}: job {job_id} ended: {outcome:?}", host.name);
                let result = jobs::JobResult { outcome, live, previous, duration_ms, message, export };
                let actor = format!("host:{}", host.name);
                let target = format!("job {job_id}");
                let audit_outcome = match outcome {
                    halite_deploy_proto::Outcome::Succeeded => AuditOutcome::Ok,
                    halite_deploy_proto::Outcome::Rejected | halite_deploy_proto::Outcome::Busy => {
                        AuditOutcome::Denied
                    }
                    halite_deploy_proto::Outcome::Failed | halite_deploy_proto::Outcome::Broken => {
                        AuditOutcome::Failed
                    }
                };
                let detail = format!("{outcome:?}").to_lowercase();
                let e = Event {
                    actor: &actor,
                    action: "job.finish",
                    target: Some(&target),
                    outcome: audit_outcome,
                    address: None,
                    detail: Some(&detail),
                };
                audit::record(&self.pool, e).await;
                if let Err(e) = jobs::finish(&self.pool, host.id, job_id, &result).await {
                    warn!("host {}: cannot record the result of job {job_id}: {e}", host.name);
                }
                self.job_changed(i64::try_from(job_id).ok());
                Ok(None)
            }
            HostMessage::StatusReport { project, live, previous, healthy, services } => {
                debug!("host {}: status of {project}: healthy {healthy}", host.name);
                let report = StatusReport { live, previous, healthy, services };
                self.answer_status(host.id, project.as_str(), &Ok(report));
                Ok(None)
            }
            HostMessage::StatusError { project, message } => {
                debug!("host {}: status of {project} failed: {message}", host.name);
                self.answer_status(
                    host.id,
                    project.as_str(),
                    &Err(StatusFailure::Script(message.to_string())),
                );
                Ok(None)
            }
            HostMessage::ProjectChanged { request_id, definition } => {
                self.project_changed(host, request_id, definition).await;
                Ok(None)
            }
            HostMessage::ChangesReplaced { project, replaced } => {
                self.changes_replaced(host, &project, &replaced).await;
                Ok(None)
            }
            HostMessage::ChangeRefused { request_id, reason } => {
                self.answer_change(host.id, request_id, Err(ChangeFailure::Refused(reason.to_string())));
                Ok(None)
            }
            HostMessage::Hello { .. } | HostMessage::Enrol { .. } => {
                Err(End::Refused("unexpected hello or enrol in an established session".into()))
            }
        }
    }

    fn register(
        &self,
        host: &HostRow,
        address: SocketAddr,
        version: String,
        projects: Vec<ProjectName>,
        commands: mpsc::Sender<ServerMessage>,
        kick: watch::Sender<Option<String>>,
    ) -> u64 {
        let serial = self.serials.fetch_add(1, Ordering::Relaxed);
        let info = Connected { id: host.id, name: host.name.clone(), address, version, projects };
        let previous = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.id, Session { serial, info, commands, kick });
        if let Some(old) = previous {
            let _ = old.kick.send(Some("replaced by a newer connection from the same host".into()));
        }
        self.notify();
        serial
    }

    /// Forgets a session; true if it was the host's current one (not already replaced).
    fn unregister(&self, host_id: i64, serial: u64) -> bool {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        if sessions.get(&host_id).is_some_and(|s| s.serial == serial) {
            sessions.remove(&host_id);
            drop(sessions);
            // Waiters see their channel close: "disconnected before answering".
            self.statuses.lock().unwrap_or_else(PoisonError::into_inner).retain(|(a, _), _| *a != host_id);
            self.project_changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|_, (a, _)| *a != host_id);
            self.notify();
            return true;
        }
        false
    }
}

/// Reads until a whole message has arrived. Cancel-safe: bytes are only consumed into
/// `decoder`, which outlives this future.
async fn next<R: AsyncRead + Unpin>(
    rd: &mut R,
    decoder: &mut FrameDecoder,
    buf: &mut [u8],
) -> Result<HostMessage, String> {
    loop {
        if let Some(frame) = decoder.next_frame().map_err(|e| format!("protocol error: {e}"))? {
            return decode(&frame).map_err(|e| format!("protocol error: {e}"));
        }
        let n = rd.read(buf).await.map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Err("the host closed the connection".into());
        }
        decoder.push(&buf[..n]).map_err(|e| format!("protocol error: {e}"))?;
    }
}

async fn send<W: AsyncWrite + Unpin>(wr: &mut W, message: &ServerMessage) -> std::io::Result<()> {
    let frame = encode(message).map_err(std::io::Error::other)?;
    wr.write_all(&frame).await?;
    wr.flush().await
}
