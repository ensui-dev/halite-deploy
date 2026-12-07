//! The connection to the control plane: connect out, say hello, stay alive, answer,
//! run jobs, and reconnect with backoff whenever the connection is lost.
//!
//! Jobs outlive connections: a deploy keeps running if the connection drops. Its log
//! lines are streamed while connected (and dropped otherwise); its result is recorded
//! in the state and delivered after the next welcome if it couldn't be sent at once.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use halite_core::About;
use halite_deploy_proto::{
    AgentMessage, FrameDecoder, JobId, Label, LogLine, Outcome, PROTOCOL_VERSION, ProjectName, ServerMessage,
    decode, encode, is_compatible,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout};
use tracing::{error, info, warn};

use crate::backoff::Backoff;
use crate::config::{Config, ProjectConfig};
use crate::identity;
use crate::lock::{LockError, ProjectLock};
use crate::script::{self, Action};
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
    /// The part of the certificate's lifetime after which it's renewed.
    pub renew_at: f64,
    /// How often a long-lived connection re-checks whether renewal is due.
    pub renew_check: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            heartbeat: Duration::from_secs(15),
            silence: Duration::from_mins(1),
            connect: Duration::from_secs(10),
            hello: Duration::from_secs(10),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_mins(1),
            stable_after: Duration::from_mins(1),
            renew_at: crate::identity::RENEW_AT,
            renew_check: Duration::from_hours(6),
        }
    }
}

/// Reloads an agent's projects (epic F1, story S1: `systemctl reload halite-agent`).
#[derive(Debug, Clone)]
pub struct Reloader {
    server: crate::config::ServerConfig,
    state_dir: std::path::PathBuf,
    projects: Arc<Mutex<crate::overrides::Projects>>,
    reloaded: Arc<Notify>,
}

impl Reloader {
    /// Replaces the projects with those of a newly loaded (and validated) configuration,
    /// then has the connection say hello again so the control plane sees them. Jobs
    /// already running keep the settings they started with.
    ///
    /// # Errors
    /// Why the new configuration can't be applied without a restart: `[server]` and
    /// `state_dir` only change on a restart. The projects are left as they were.
    pub fn reload(&self, new: Config) -> Result<(), String> {
        if new.server != self.server {
            return Err(
                "[server] changed: restart the agent to apply it (systemctl restart halite-agent)".into()
            );
        }
        if new.state_dir != self.state_dir {
            return Err(
                "state_dir changed: restart the agent to apply it (systemctl restart halite-agent)".into()
            );
        }
        self.projects.lock().unwrap_or_else(PoisonError::into_inner).set_base(new.projects);
        self.reloaded.notify_one();
        Ok(())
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
    /// The configuration was reloaded; say hello again at once.
    Reloaded,
}

/// Channels between running jobs and the current connection.
#[derive(Debug, Clone)]
pub struct Events {
    /// Log lines and status replies on their way to the control plane.
    pub tx: mpsc::Sender<AgentMessage>,
    /// Signalled when a job result has been recorded and should be delivered.
    pub results: Arc<Notify>,
}

/// How many messages wait for the connection before log lines are dropped.
const EVENT_QUEUE: usize = 1024;
const READ_BUF: usize = 16 * 1024;

/// The agent: configuration, state, and the jobs it's running.
#[derive(Debug, Clone)]
pub struct Agent {
    /// The configuration loaded at start. Its projects are replaced by [`Agent::reload`];
    /// read them with [`Agent::project_configs`].
    pub config: Config,
    /// The projects as last loaded (epic F1, story S1: a reload replaces them).
    projects: Arc<Mutex<crate::overrides::Projects>>,
    /// Signalled by a reload, so the connection says hello again with the new projects.
    reloaded: Arc<Notify>,
    /// Connection timings.
    pub timing: Timing,
    /// This binary's name and version (sent in `Hello`).
    pub about: About,
    state: Arc<Mutex<StateStore>>,
    running: Arc<Mutex<BTreeSet<ProjectName>>>,
    /// The key of a renewal in flight, until the control plane answers.
    pending_renewal: Arc<Mutex<Option<rcgen::KeyPair>>>,
    /// A renewed certificate and key that couldn't be saved, used instead of the files.
    identity_override: Arc<Mutex<Option<(String, String)>>>,
}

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
        Ok(Self {
            projects: Arc::new(Mutex::new(crate::overrides::Projects::load(
                config.projects.clone(),
                &config.state_dir,
            ))),
            reloaded: Arc::new(Notify::new()),
            config,
            timing,
            about,
            state: Arc::new(Mutex::new(state)),
            running: Arc::new(Mutex::new(BTreeSet::new())),
            pending_renewal: Arc::new(Mutex::new(None)),
            identity_override: Arc::new(Mutex::new(None)),
        })
    }

    /// The projects as last loaded.
    #[must_use]
    pub fn project_configs(&self) -> Arc<Vec<ProjectConfig>> {
        self.projects.lock().unwrap_or_else(PoisonError::into_inner).effective()
    }

    /// The project with this name, as last loaded.
    fn project_config(&self, name: &ProjectName) -> Option<ProjectConfig> {
        self.project_configs().iter().find(|p| &p.name == name).cloned()
    }

    /// A handle that reloads the projects from another task (on SIGHUP).
    #[must_use]
    pub fn reloader(&self) -> Reloader {
        Reloader {
            server: self.config.server.clone(),
            state_dir: self.config.state_dir.clone(),
            projects: self.projects.clone(),
            reloaded: self.reloaded.clone(),
        }
    }

    /// The projects announced in `Hello`.
    #[must_use]
    pub fn projects(&self) -> Vec<ProjectName> {
        self.project_configs().iter().map(|p| p.name.clone()).collect()
    }

    /// The projects whose script takes data refreshes (`refresh_data = true`).
    #[must_use]
    pub fn refresh_data(&self) -> Vec<ProjectName> {
        self.project_configs().iter().filter(|p| p.refresh_data).map(|p| p.name.clone()).collect()
    }

    /// The display names, descriptions, images and timeouts, with what apps changed (epic
    /// F1, stories S1 and S2).
    #[must_use]
    pub fn definitions(&self) -> Vec<halite_deploy_proto::ProjectDefinition> {
        self.projects.lock().unwrap_or_else(PoisonError::into_inner).definitions()
    }

    /// Reports app changes the config file replaced (story S2b); kept for the next
    /// connection if sending fails.
    async fn report_replaced<W: AsyncWrite + Unpin>(&self, wr: &mut W) -> Result<(), String> {
        let replaced = self.projects.lock().unwrap_or_else(PoisonError::into_inner).take_replaced();
        for (i, (project, changes)) in replaced.iter().enumerate() {
            let message =
                AgentMessage::ChangesReplaced { project: project.clone(), replaced: changes.clone() };
            if let Err(e) = send(wr, &message).await {
                self.projects
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .restore_replaced(replaced[i..].to_vec());
                return Err(format!("cannot report replaced changes: {e}"));
            }
        }
        Ok(())
    }

    /// The projects that accept candidate versions (`release_candidates = true`).
    #[must_use]
    pub fn candidates(&self) -> Vec<ProjectName> {
        self.project_configs().iter().filter(|p| p.release_candidates).map(|p| p.name.clone()).collect()
    }

    /// Connects, and keeps reconnecting, until `shutdown` turns true (or its sender is
    /// dropped); then waits for running jobs to finish, so stopping or upgrading the
    /// agent never cuts a deploy short.
    ///
    /// # Errors
    /// [`TlsError`] if the configured certificates can't be loaded; nothing else is fatal.
    pub async fn run(&self, shutdown: watch::Receiver<bool>) -> Result<(), TlsError> {
        let result = self.serve(shutdown).await;
        self.wait_for_jobs().await;
        result
    }

    /// Projects with a job running now.
    #[must_use]
    pub fn running_jobs(&self) -> usize {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    async fn wait_for_jobs(&self) {
        let mut announced = false;
        while self.running_jobs() > 0 {
            if !announced {
                info!("waiting for {} running job(s) to finish before stopping", self.running_jobs());
                announced = true;
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    fn build_tls(&self) -> Result<Tls, TlsError> {
        let identity = self.identity_override.lock().unwrap_or_else(PoisonError::into_inner).clone();
        tls::build_with(&self.config.server, identity.as_ref())
    }

    async fn serve(&self, mut shutdown: watch::Receiver<bool>) -> Result<(), TlsError> {
        let mut tls = self.build_tls()?;
        let (tx, mut rx) = mpsc::channel(EVENT_QUEUE);
        let events = Events { tx, results: Arc::new(Notify::new()) };
        let mut backoff = Backoff::new(self.timing.backoff_min, self.timing.backoff_max);
        loop {
            if *shutdown.borrow() {
                return Ok(());
            }
            // Rebuilt for each connection, so a renewed or re-enrolled identity is picked up.
            match self.build_tls() {
                Ok(fresh) => tls = fresh,
                Err(e) => warn!("keeping the previous TLS setup: {e}"),
            }
            let mut welcomed_at = None;
            match self.session(&tls, &mut shutdown, &mut welcomed_at, &events, &mut rx).await {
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
                End::Reloaded => {
                    info!("configuration reloaded: connecting again with the new projects");
                    continue;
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

    /// The hello, with the projects as last loaded.
    fn hello(&self) -> AgentMessage {
        AgentMessage::Hello {
            agent_version: self.about.version.parse().unwrap_or_else(|_| fallback_label()),
            protocol: PROTOCOL_VERSION,
            projects: self.projects(),
            candidates: self.candidates(),
            refresh_data: self.refresh_data(),
            definitions: self.definitions(),
        }
    }

    /// One connection, from connecting to its end.
    async fn session(
        &self,
        tls: &Tls,
        shutdown: &mut watch::Receiver<bool>,
        welcomed_at: &mut Option<Instant>,
        events: &Events,
        rx: &mut mpsc::Receiver<AgentMessage>,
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

        if let Err(e) = send(&mut wr, &self.hello()).await {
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
        if let Err(e) = self.deliver_results(&mut wr).await {
            return End::Lost(e);
        }
        if let Err(e) = self.renew_if_due(&mut wr).await {
            return End::Lost(e);
        }
        if let Err(e) = self.report_replaced(&mut wr).await {
            return End::Lost(e);
        }

        let start = Instant::now();
        let mut renew_check = interval_at(start + self.timing.renew_check, self.timing.renew_check);
        let mut heartbeat = interval_at(start + self.timing.heartbeat, self.timing.heartbeat);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_heard = Instant::now();
        loop {
            let outgoing: Option<AgentMessage> = tokio::select! {
                _ = shutdown.changed() => return close(&mut wr).await,
                () = self.reloaded.notified() => return reconnect(&mut wr).await,
                _ = heartbeat.tick() => Some(AgentMessage::Heartbeat {
                    uptime_s: start.elapsed().as_secs(),
                    load_milli: load_milli(),
                }),
                Some(event) = rx.recv() => Some(event),
                _ = renew_check.tick() => {
                    if let Err(e) = self.renew_if_due(&mut wr).await {
                        return End::Lost(e);
                    }
                    None
                }
                () = events.results.notified() => {
                    if let Err(e) = self.deliver_results(&mut wr).await {
                        return End::Lost(e);
                    }
                    None
                }
                m = next_message(&mut rd, &mut decoder, &mut buf) => {
                    let message = match m {
                        Ok(message) => message,
                        Err(e) => return End::Lost(e),
                    };
                    last_heard = Instant::now();
                    match self.handle(message, events) {
                        Ok(reply) => reply,
                        Err(e) => return End::Lost(e),
                    }
                }
                () = sleep_until(last_heard + self.timing.silence) => {
                    return End::Lost(format!(
                        "nothing heard from the control plane for {} s",
                        self.timing.silence.as_secs()
                    ));
                }
            };
            if let Some(message) = outgoing
                && let Err(e) = send(&mut wr, &message).await
            {
                return End::Lost(format!("cannot send: {e}"));
            }
        }
    }

    /// Sends every recorded result not yet delivered, marking each once sent.
    async fn deliver_results<W: AsyncWrite + Unpin>(&self, wr: &mut W) -> Result<(), String> {
        let pending = self.lock_state().unreported();
        for (job_id, finished) in pending {
            send(wr, &finished.to_message(job_id))
                .await
                .map_err(|e| format!("cannot send a job result: {e}"))?;
            if let Err(e) = self.lock_state().mark_reported(job_id) {
                error!("cannot record that job {job_id} was reported: {e}");
            }
        }
        Ok(())
    }

    /// Starts a renewal when the certificate has passed its renewal point: a new key, a
    /// request for it, `renew` sent; the key waits for the control plane's `renewed`.
    async fn renew_if_due<W: AsyncWrite + Unpin>(&self, wr: &mut W) -> Result<(), String> {
        if self.pending_renewal.lock().unwrap_or_else(PoisonError::into_inner).is_some() {
            return Ok(());
        }
        let current = self.identity_override.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let cert_pem = match current {
            Some((cert, _)) => cert,
            None => match std::fs::read_to_string(&self.config.server.cert) {
                Ok(c) => c,
                Err(e) => {
                    warn!("cannot read {} to check its expiry: {e}", self.config.server.cert.display());
                    return Ok(());
                }
            },
        };
        match identity::renewal_due(&cert_pem, self.timing.renew_at, std::time::SystemTime::now()) {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(e) => {
                warn!("cannot check the certificate's expiry: {e}");
                return Ok(());
            }
        }
        // The control plane switches to the new certificate as soon as it issues it, so a
        // renewal that couldn't be saved would lock the agent out after a restart.
        if !identity::can_write_next_to(&self.config.server.key)
            || !identity::can_write_next_to(&self.config.server.cert)
        {
            warn!(
                "the certificate needs renewing but {} isn't writable by the agent; move agent.key and agent.pem to the state directory",
                self.config.server.key.display()
            );
            return Ok(());
        }
        let (key, csr) = identity::new_key_and_csr().map_err(|e| e.to_string())?;
        *self.pending_renewal.lock().unwrap_or_else(PoisonError::into_inner) = Some(key);
        info!("the certificate has passed its renewal point; asking for a new one");
        send(wr, &AgentMessage::Renew { csr }).await.map_err(|e| format!("cannot send renew: {e}"))
    }

    /// Saves a renewed certificate with the pending key (or keeps them in memory if that fails).
    fn renewed(&self, certificate: &halite_deploy_proto::Pem) -> Result<Option<AgentMessage>, String> {
        let Some(key) = self.pending_renewal.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return Err("unexpected renewed: no renewal was asked for".into());
        };
        let server = &self.config.server;
        match identity::save_identity(&server.key, &server.cert, &key, certificate.as_str()) {
            Ok(()) => {
                *self.identity_override.lock().unwrap_or_else(PoisonError::into_inner) = None;
                let until = identity::validity(certificate.as_str()).map_or(0, |(_, end)| end);
                info!("certificate renewed and saved (valid until Unix time {until})");
            }
            Err(e) => {
                error!(
                    "the renewed certificate couldn't be saved ({e}); using it from memory until restarted, re-enrol if the agent restarts"
                );
                *self.identity_override.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((certificate.as_str().to_owned(), key.serialize_pem()));
            }
        }
        Ok(None)
    }

    fn lock_state(&self) -> MutexGuard<'_, StateStore> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The agent's immediate answer to a message received after the welcome, if any.
    /// Jobs and status requests run in the background and answer through `events`.
    fn handle(&self, message: ServerMessage, events: &Events) -> Result<Option<AgentMessage>, String> {
        match message {
            ServerMessage::Ping {} => Ok(Some(AgentMessage::Pong {})),
            ServerMessage::Status { project } => Ok(self.status(project, events)),
            ServerMessage::ChangeProject { request_id, project, changes, by } => {
                Ok(Some(self.change_project(request_id, &project, &changes, &by)))
            }
            ServerMessage::Deploy { job_id, project, version, by, major } => {
                Ok(self.job(job_id, project, Action::Deploy { version, by, major }, events))
            }
            ServerMessage::Rollback { job_id, project, by } => {
                Ok(self.job(job_id, project, Action::Rollback { by }, events))
            }
            ServerMessage::ExportData { job_id, project, by, unscrubbed } => {
                Ok(self.job(job_id, project, Action::ExportData { by, unscrubbed }, events))
            }
            ServerMessage::ImportData { job_id, project, reference, by } => {
                Ok(self.job(job_id, project, Action::ImportData { reference, by }, events))
            }
            ServerMessage::Renewed { certificate } => self.renewed(&certificate),
            other @ (ServerMessage::Welcome { .. }
            | ServerMessage::Refused { .. }
            | ServerMessage::Enrolled { .. }) => {
                Err(format!("unexpected {} after the welcome", kind(&other)))
            }
        }
    }

    /// Applies an app's change to a project's settings (story S2) and answers.
    fn change_project(
        &self,
        request_id: u64,
        project: &ProjectName,
        changes: &halite_deploy_proto::ProjectChanges,
        by: &halite_deploy_proto::Login,
    ) -> AgentMessage {
        let result =
            self.projects.lock().unwrap_or_else(PoisonError::into_inner).change(project, changes, by);
        match result {
            Ok(now) => {
                info!("{by} changed {project}'s settings from an app");
                let definition =
                    self.projects.lock().unwrap_or_else(PoisonError::into_inner).definition(&now);
                AgentMessage::ProjectChanged { request_id, definition }
            }
            Err(reason) => {
                warn!("refused {by}'s change to {project}: {reason}");
                AgentMessage::ChangeRefused { request_id, reason: LogLine::truncate(&reason) }
            }
        }
    }

    fn status(&self, project: ProjectName, events: &Events) -> Option<AgentMessage> {
        let Some(config) = self.project_config(&project) else {
            return Some(AgentMessage::StatusError {
                message: LogLine::truncate(&unknown(&project)),
                project,
            });
        };
        let tx = events.tx.clone();
        tokio::spawn(async move {
            let reply = match script::status(&config).await {
                Ok(s) => AgentMessage::StatusReport {
                    project,
                    live: s.live,
                    previous: s.previous,
                    healthy: s.healthy,
                    services: s.services,
                },
                Err(e) => AgentMessage::StatusError { project, message: LogLine::truncate(&e) },
            };
            let _ = tx.send(reply).await;
        });
        None
    }

    /// Starts a deploy or rollback, unless this job ID was seen before (its recorded
    /// result is sent again, or nothing while it's still running) or the project is
    /// unknown or already deploying (recorded as rejected or busy).
    fn job(
        &self,
        job_id: JobId,
        project: ProjectName,
        action: Action,
        events: &Events,
    ) -> Option<AgentMessage> {
        let mut state = self.lock_state();
        if let Some(record) = state.lookup(job_id) {
            if record.project != project {
                let text = format!("job {job_id} was already used for project {}", record.project);
                return Some(Finished::now(Outcome::Rejected, &text).to_message(job_id));
            }
            if let Some(finished) = &record.finished {
                info!("job {job_id} was sent again; answering with its recorded result");
                return Some(finished.to_message(job_id));
            }
            info!("job {job_id} was sent again while still running");
            return None;
        }
        let Some(config) = self.project_config(&project) else {
            let finished = Finished::now(Outcome::Rejected, &unknown(&project));
            record(&mut state, job_id, project, finished, events);
            return None;
        };
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.contains(&project) {
            let text = format!("another deploy of {project} is running on this agent");
            record(&mut state, job_id, project, Finished::now(Outcome::Busy, &text), events);
            return None;
        }
        // The cross-process lock: a break-glass deploy from the command line holds it too.
        let lock = match ProjectLock::try_acquire(&self.config.state_dir, &project) {
            Ok(lock) => lock,
            Err(e @ LockError::Busy(_)) => {
                record(&mut state, job_id, project, Finished::now(Outcome::Busy, &e.to_string()), events);
                return None;
            }
            Err(e) => {
                record(&mut state, job_id, project, Finished::now(Outcome::Rejected, &e.to_string()), events);
                return None;
            }
        };
        if let Err(e) = state.begin(job_id, project.clone()) {
            error!("cannot record job {job_id}: {e}");
            let text = format!("the agent can't record this job, so it won't run it: {e}");
            return Some(Finished::now(Outcome::Rejected, &text).to_message(job_id));
        }
        running.insert(project.clone());
        drop(running);
        drop(state);
        info!("job {job_id}: {} for {project}", describe(&action));
        let (agent, events) = (self.clone(), events.clone());
        tokio::spawn(async move {
            let finished = script::run_job(job_id, config, action, events.tx.clone()).await;
            info!("job {job_id} for {project} ended: {:?}", finished.outcome);
            // Free the project before reporting: the server may send the next job for it the
            // moment the result arrives, and that job must not be refused as busy.
            agent.running.lock().unwrap_or_else(PoisonError::into_inner).remove(&project);
            drop(lock);
            record(&mut agent.lock_state(), job_id, project, finished, &events);
        });
        None
    }
}

/// Records a finished job and asks the connection to deliver it.
fn record(state: &mut StateStore, job_id: JobId, project: ProjectName, finished: Finished, events: &Events) {
    if let Err(e) = state.finish(job_id, project, finished) {
        error!("cannot record the result of job {job_id}: {e}");
    }
    events.results.notify_one();
}

fn describe(action: &Action) -> String {
    match action {
        Action::Deploy { version, by, major } => {
            format!("deploy {version} by {by}{}", if *major { " (major version confirmed)" } else { "" })
        }
        Action::Rollback { by } => format!("rollback by {by}"),
        Action::ExportData { by, unscrubbed } => {
            format!("data export by {by}{}", if *unscrubbed { " (unscrubbed allowed)" } else { "" })
        }
        Action::ImportData { by, .. } => format!("data import by {by}"),
        Action::Status => "status".to_owned(),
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
        ServerMessage::ExportData { .. } => "export_data",
        ServerMessage::ImportData { .. } => "import_data",
        ServerMessage::Status { .. } => "status",
        ServerMessage::ChangeProject { .. } => "change_project",
        ServerMessage::Ping {} => "ping",
        ServerMessage::Enrolled { .. } => "enrolled",
        ServerMessage::Renewed { .. } => "renewed",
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
/// Closes the connection after a reload, to say hello again with the new projects.
async fn reconnect<W: AsyncWrite + Unpin>(wr: &mut W) -> End {
    let _ = close(wr).await;
    End::Reloaded
}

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

    fn events() -> (Events, mpsc::Receiver<AgentMessage>) {
        let (tx, rx) = mpsc::channel(16);
        (Events { tx, results: Arc::new(Notify::new()) }, rx)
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
        let (ev, _rx) = events();
        assert_eq!(a.handle(ServerMessage::Ping {}, &ev).unwrap(), Some(AgentMessage::Pong {}));
        assert_eq!(a.handle(deploy(7, "p"), &ev).unwrap(), None, "recorded, delivered by the connection");
        let pending = a.lock_state().unreported();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1.outcome, Outcome::Rejected);
        assert!(pending[0].1.message.as_ref().unwrap().as_str().contains("isn't configured"));
        match a.handle(ServerMessage::Status { project: "p".parse().unwrap() }, &ev).unwrap() {
            Some(AgentMessage::StatusError { message, .. }) => {
                assert!(message.as_str().contains("isn't configured"));
            }
            other => panic!("{other:?}"),
        }
        assert!(a.handle(ServerMessage::Welcome { protocol: 1 }, &ev).is_err());
    }

    #[test]
    fn a_repeated_job_gets_its_recorded_result_even_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (ev, _rx) = events();
        assert_eq!(agent(dir.path()).handle(deploy(11, "p"), &ev).unwrap(), None);
        let again = agent(dir.path()).handle(deploy(11, "p"), &ev).unwrap().expect("recorded result");
        assert!(matches!(again, AgentMessage::JobResult { job_id: 11, outcome: Outcome::Rejected, .. }));
        match agent(dir.path()).handle(deploy(11, "other"), &ev).unwrap() {
            Some(AgentMessage::JobResult { outcome: Outcome::Rejected, message: Some(m), .. }) => {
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
