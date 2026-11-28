//! The agent listener and hub over real mutual TLS: enrolment, authentication by
//! certificate, renewal, revocation, replacement, silence, and the real halite-agent.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use halite_cicd::agents;
use halite_cicd::ca::Ca;
use halite_cicd::db;
use halite_cicd::hub::{Hub, HubTiming};
use halite_cicd_proto::{AgentMessage, FrameDecoder, PROTOCOL_VERSION, ServerMessage, Token, decode, encode};
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

const WAIT: Duration = Duration::from_secs(5);

struct Plane {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    pool: sqlx::SqlitePool,
    ca: Arc<Ca>,
    hub: Arc<Hub>,
    port: u16,
    _stop: watch::Sender<bool>,
}

fn fast() -> HubTiming {
    HubTiming {
        handshake: Duration::from_secs(2),
        first_message: Duration::from_secs(2),
        ping: Duration::from_millis(100),
        silence: Duration::from_secs(3),
        recheck: Duration::from_millis(100),
        seen_every: Duration::from_millis(100),
    }
}

async fn plane(timing: HubTiming) -> Plane {
    plane_named(timing, "halite.test").await
}

async fn plane_named(timing: HubTiming, server_name: &str) -> Plane {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let pool = db::open(&data).await.unwrap();
    let ca = Arc::new(Ca::load_or_create(&data, server_name).unwrap());
    let hub = Hub::new(pool.clone(), ca.clone(), timing);
    let acceptor = hub.acceptor().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stop, stopping) = watch::channel(false);
    tokio::spawn(hub.clone().serve(listener, acceptor, stopping));
    Plane { _dir: dir, data, pool, ca, hub, port, _stop: stop }
}

/// A key and a certificate request for it.
fn key_and_csr() -> (KeyPair, String) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let csr = CertificateParams::default().serialize_request(&key).unwrap().pem().unwrap();
    (key, csr)
}

/// An agent identity: its key and certificate.
#[derive(Debug)]
struct Identity {
    key: KeyPair,
    cert_pem: String,
}

struct Peer {
    rd: ReadHalf<TlsStream<TcpStream>>,
    wr: WriteHalf<TlsStream<TcpStream>>,
    decoder: FrameDecoder,
}

fn connector(ca_pem: &str, identity: Option<&Identity>) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots);
    let config = match identity {
        Some(id) => {
            let chain = CertificateDer::pem_slice_iter(id.cert_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let key = PrivateKeyDer::from_pem_slice(id.key.serialize_pem().as_bytes()).unwrap();
            builder.with_client_auth_cert(chain, key).unwrap()
        }
        None => builder.with_no_client_auth(),
    };
    TlsConnector::from(Arc::new(config))
}

async fn connect(p: &Plane, identity: Option<&Identity>) -> Peer {
    let tcp = TcpStream::connect(("127.0.0.1", p.port)).await.unwrap();
    let tls = connector(&p.ca.cert_pem, identity)
        .connect(ServerName::try_from("halite.test").unwrap(), tcp)
        .await
        .unwrap();
    let (rd, wr) = tokio::io::split(tls);
    Peer { rd, wr, decoder: FrameDecoder::new() }
}

impl Peer {
    async fn send(&mut self, m: &AgentMessage) {
        self.wr.write_all(&encode(m).unwrap()).await.unwrap();
        self.wr.flush().await.unwrap();
    }

    async fn try_recv(&mut self) -> Option<ServerMessage> {
        let mut buf = [0u8; 8192];
        loop {
            if let Some(f) = self.decoder.next_frame().unwrap() {
                return Some(decode(&f).unwrap());
            }
            match self.rd.read(&mut buf).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => self.decoder.push(&buf[..n]).unwrap(),
            }
        }
    }

    /// The next message other than a ping.
    async fn recv(&mut self) -> ServerMessage {
        loop {
            match timeout(WAIT, self.try_recv()).await.expect("a message arrives").expect("connection open") {
                ServerMessage::Ping {} => {}
                m => return m,
            }
        }
    }

    async fn expect_refused(&mut self, containing: &str) {
        match self.recv().await {
            ServerMessage::Refused { reason } => assert!(reason.as_str().contains(containing), "{reason}"),
            other => panic!("expected refused ({containing}), got {other:?}"),
        }
        let closed = timeout(WAIT, async { while self.try_recv().await.is_some() {} }).await;
        assert!(closed.is_ok(), "connection closed after refusal");
    }

    async fn hello(&mut self) {
        self.send(&AgentMessage::Hello {
            agent_version: "0.1.0".parse().unwrap(),
            protocol: PROTOCOL_VERSION,
            projects: vec!["vclubroom".parse().unwrap()],
        })
        .await;
    }
}

async fn enrol(p: &Plane, name: &str) -> Identity {
    let token = agents::add(&p.pool, &name.parse().unwrap()).await.unwrap();
    enrol_with(p, &token).await.expect("enrolled")
}

async fn enrol_with(p: &Plane, token: &Token) -> Result<Identity, String> {
    let (key, csr) = key_and_csr();
    let mut peer = connect(p, None).await;
    peer.send(&AgentMessage::Enrol {
        token: token.clone(),
        csr: csr.parse().unwrap(),
        agent_version: "0.1.0".parse().unwrap(),
    })
    .await;
    match peer.recv().await {
        ServerMessage::Enrolled { certificate, ca, .. } => {
            assert_eq!(ca.as_str(), p.ca.cert_pem);
            Ok(Identity { key, cert_pem: certificate.as_str().to_owned() })
        }
        ServerMessage::Refused { reason } => Err(reason.to_string()),
        other => panic!("{other:?}"),
    }
}

async fn eventually(mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !check() {
        assert!(tokio::time::Instant::now() < deadline, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_enrolled_agent_connects_is_tracked_and_pinged() {
    let p = plane(fast()).await;
    let id = enrol(&p, "prod").await;
    let mut peer = connect(&p, Some(&id)).await;
    peer.hello().await;
    assert_eq!(peer.recv().await, ServerMessage::Welcome { protocol: PROTOCOL_VERSION });
    let connected = p.hub.connected();
    assert_eq!(connected.len(), 1);
    assert_eq!(connected[0].name, "prod");
    assert_eq!(connected[0].projects[0].as_str(), "vclubroom");
    let pinged = timeout(WAIT, peer.try_recv()).await.unwrap();
    assert_eq!(pinged, Some(ServerMessage::Ping {}));
    let row = agents::find(&p.pool, &"prod".parse().unwrap()).await.unwrap();
    assert_eq!(row.agent_version.as_deref(), Some("0.1.0"));
    drop(peer);
    eventually(|| p.hub.connected().is_empty()).await;
}

#[tokio::test]
async fn bad_tokens_and_certificateless_hellos_are_refused() {
    let p = plane(fast()).await;
    let token = agents::add(&p.pool, &"prod".parse().unwrap()).await.unwrap();
    assert!(enrol_with(&p, &token).await.is_ok());
    let again = enrol_with(&p, &token).await.unwrap_err();
    assert!(again.contains("invalid or expired enrolment token"), "{again}");
    let unknown: Token = format!("hl1_{}", "0".repeat(64)).parse().unwrap();
    assert!(enrol_with(&p, &unknown).await.unwrap_err().contains("invalid or expired"));

    let mut peer = connect(&p, None).await;
    peer.hello().await;
    peer.expect_refused("only enrolment is allowed").await;
}

#[tokio::test]
async fn a_revoked_agent_is_disconnected_and_cannot_return() {
    let p = plane(fast()).await;
    let id = enrol(&p, "prod").await;
    let mut peer = connect(&p, Some(&id)).await;
    peer.hello().await;
    assert!(matches!(peer.recv().await, ServerMessage::Welcome { .. }));
    agents::revoke(&p.pool, &"prod".parse().unwrap()).await.unwrap();
    peer.expect_refused("revoked").await;
    eventually(|| p.hub.connected().is_empty()).await;

    let mut back = connect(&p, Some(&id)).await;
    back.hello().await;
    back.expect_refused("isn't accepted").await;
}

#[tokio::test]
async fn renewal_keeps_the_session_and_retires_the_old_certificate() {
    let p = plane(fast()).await;
    let old = enrol(&p, "prod").await;
    let mut peer = connect(&p, Some(&old)).await;
    peer.hello().await;
    assert!(matches!(peer.recv().await, ServerMessage::Welcome { .. }));
    let (key, csr) = key_and_csr();
    peer.send(&AgentMessage::Renew { csr: csr.parse().unwrap() }).await;
    let ServerMessage::Renewed { certificate } = peer.recv().await else { panic!("expected renewed") };
    tokio::time::sleep(Duration::from_millis(400)).await; // several re-checks pass
    assert_eq!(p.hub.connected().len(), 1, "still connected after renewing");
    drop(peer);

    let new = Identity { key, cert_pem: certificate.as_str().to_owned() };
    let mut with_new = connect(&p, Some(&new)).await;
    with_new.hello().await;
    assert!(matches!(with_new.recv().await, ServerMessage::Welcome { .. }));
    let mut with_old = connect(&p, Some(&old)).await;
    with_old.hello().await;
    with_old.expect_refused("isn't accepted").await;
}

#[tokio::test]
async fn a_newer_connection_replaces_the_older_one() {
    let p = plane(fast()).await;
    let id = enrol(&p, "prod").await;
    let mut first = connect(&p, Some(&id)).await;
    first.hello().await;
    assert!(matches!(first.recv().await, ServerMessage::Welcome { .. }));
    let mut second = connect(&p, Some(&id)).await;
    second.hello().await;
    assert!(matches!(second.recv().await, ServerMessage::Welcome { .. }));
    first.expect_refused("replaced by a newer connection").await;
    assert_eq!(p.hub.connected().len(), 1);
}

#[tokio::test]
async fn incompatible_and_silent_agents_are_dropped() {
    let p = plane(HubTiming { silence: Duration::from_millis(400), ..fast() }).await;
    let id = enrol(&p, "prod").await;
    let mut old = connect(&p, Some(&id)).await;
    old.send(&AgentMessage::Hello {
        agent_version: "0.0.1".parse().unwrap(),
        protocol: 99,
        projects: vec![],
    })
    .await;
    old.expect_refused("protocol 99 isn't supported").await;

    let mut silent = connect(&p, Some(&id)).await;
    silent.hello().await;
    assert!(matches!(silent.recv().await, ServerMessage::Welcome { .. }));
    let closed = timeout(WAIT, async { while silent.try_recv().await.is_some() {} }).await;
    assert!(closed.is_ok(), "an agent that never answers is dropped");
}

#[tokio::test]
async fn certificates_from_another_ca_fail_the_handshake() {
    let p = plane(fast()).await;
    let other = tempfile::tempdir().unwrap();
    let other_ca = Ca::load_or_create(other.path(), "halite.test").unwrap();
    let (key, csr) = key_and_csr();
    let foreign = Identity { key, cert_pem: other_ca.sign_agent(&csr, "intruder").unwrap().pem };
    let tcp = TcpStream::connect(("127.0.0.1", p.port)).await.unwrap();
    let result = connector(&p.ca.cert_pem, Some(&foreign))
        .connect(ServerName::try_from("halite.test").unwrap(), tcp)
        .await;
    // TLS 1.3 may report the client-certificate failure on the first read instead.
    if let Ok(tls) = result {
        let (mut rd, _wr) = tokio::io::split(tls);
        let mut b = [0u8; 16];
        assert!(matches!(timeout(WAIT, rd.read(&mut b)).await.unwrap(), Ok(0) | Err(_)), "rejected");
    }
    assert_eq!(p.hub.connected(), Vec::new());
}

#[tokio::test]
async fn the_real_agent_connects_with_an_enrolled_certificate() {
    let p = plane(fast()).await;
    let id = enrol(&p, "prod").await;
    let files = tempfile::tempdir().unwrap();
    let d = files.path();
    std::fs::write(d.join("ca.pem"), &p.ca.cert_pem).unwrap();
    std::fs::write(d.join("agent.pem"), &id.cert_pem).unwrap();
    std::fs::write(d.join("agent.key"), id.key.serialize_pem()).unwrap();
    let text = format!(
        "state_dir = \"{0}/state\"\n[server]\naddress = \"127.0.0.1:{1}\"\nname = \"halite.test\"\nca = \"{0}/ca.pem\"\ncert = \"{0}/agent.pem\"\nkey = \"{0}/agent.key\"\n",
        d.display(),
        p.port
    );
    let config = halite_agent::Config::parse(&text).unwrap();
    let agent = halite_agent::Agent::new(
        config,
        halite_agent::Timing::default(),
        halite_core::About::new("halite-agent", "0.1.0"),
    )
    .unwrap();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(async move { agent.run(rx).await });
    eventually(|| p.hub.connected().iter().any(|c| c.name == "prod" && c.version == "0.1.0")).await;
    stop.send(true).unwrap();
    timeout(WAIT, task).await.unwrap().unwrap().unwrap();
    eventually(|| p.hub.connected().is_empty()).await;
    assert!(p.data.join("ca/ca.key").exists());
}

// ---------- the agent's own enrolment and renewal (halite-agent enrol) ----------

const EXAMPLE: &str = "# agent configuration\nstate_dir = \"STATE\"\n\n[server]\n# filled in by enrol\naddress = \"halite.example.net:7443\"\nname = \"halite.example.net\"\nca = \"/etc/halite-agent/ca.pem\"\ncert = \"/etc/halite-agent/agent.pem\"\nkey = \"/etc/halite-agent/agent.key\"\n";

struct AgentFiles {
    dir: tempfile::TempDir,
    config: std::path::PathBuf,
}

fn agent_files() -> AgentFiles {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("etc").join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, EXAMPLE.replace("STATE", &dir.path().join("state").display().to_string()))
        .unwrap();
    AgentFiles { dir, config }
}

fn request(p: &Plane, files: &AgentFiles, token: Token, ca_sha256: &str) -> halite_agent::enrol::Request {
    halite_agent::enrol::Request {
        server: format!("localhost:{}", p.port),
        token,
        ca_sha256: ca_sha256.to_owned(),
        config: files.config.clone(),
        agent_version: "0.1.0".into(),
    }
}

#[tokio::test]
async fn the_agent_enrols_connects_and_renews_its_certificate() {
    let p = plane_named(fast(), "localhost").await;
    let token = agents::add(&p.pool, &"prod".parse().unwrap()).await.unwrap();
    let files = agent_files();
    let report = halite_agent::enrol::enrol(&request(&p, &files, token, &p.ca.fingerprint)).await.unwrap();
    assert_eq!(report.name, "prod");
    let config_text = std::fs::read_to_string(&files.config).unwrap();
    assert!(
        config_text.contains("# agent configuration")
            && config_text.contains(&format!("localhost:{}", p.port))
    );
    assert_eq!(std::fs::read_to_string(&report.ca).unwrap(), p.ca.cert_pem);
    let enrolled_fp =
        halite_agent::identity::fingerprint(&std::fs::read_to_string(&report.cert).unwrap()).unwrap();
    assert_eq!(
        agents::find(&p.pool, &"prod".parse().unwrap()).await.unwrap().cert_fingerprint.unwrap(),
        enrolled_fp
    );

    // Run it with a renewal threshold of zero: it renews right after the welcome.
    let config = halite_agent::Config::load(&files.config).unwrap();
    let timing = halite_agent::Timing { renew_at: 0.0, ..halite_agent::Timing::default() };
    let agent =
        halite_agent::Agent::new(config, timing, halite_core::About::new("halite-agent", "0.1.0")).unwrap();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(async move { agent.run(rx).await });
    let pool = p.pool.clone();
    let renewed_fp = timeout(WAIT, async {
        loop {
            let fp = agents::find(&pool, &"prod".parse().unwrap()).await.unwrap().cert_fingerprint.unwrap();
            if fp != enrolled_fp {
                return fp;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the agent renewed");
    eventually(|| {
        halite_agent::identity::fingerprint(&std::fs::read_to_string(&report.cert).unwrap()).as_deref()
            == Some(renewed_fp.as_str())
    })
    .await;
    assert_eq!(p.hub.connected().len(), 1, "still connected after renewing");
    stop.send(true).unwrap();
    timeout(WAIT, task).await.unwrap().unwrap().unwrap();

    // A restarted agent connects with the renewed identity from disk.
    let config = halite_agent::Config::load(&files.config).unwrap();
    let agent = halite_agent::Agent::new(
        config,
        halite_agent::Timing::default(),
        halite_core::About::new("halite-agent", "0.1.0"),
    )
    .unwrap();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(async move { agent.run(rx).await });
    eventually(|| p.hub.connected().len() == 1).await;
    stop.send(true).unwrap();
    timeout(WAIT, task).await.unwrap().unwrap().unwrap();
    drop(files.dir);
}

#[tokio::test]
async fn enrolment_with_the_wrong_ca_or_token_writes_nothing() {
    let p = plane_named(fast(), "localhost").await;
    let token = agents::add(&p.pool, &"prod".parse().unwrap()).await.unwrap();
    let files = agent_files();
    let before = std::fs::read_to_string(&files.config).unwrap();

    let wrong = "0".repeat(64);
    let err = halite_agent::enrol::enrol(&request(&p, &files, token.clone(), &wrong)).await.unwrap_err();
    assert!(err.to_string().contains("doesn't match --ca-sha256"), "{err}");

    let bad: Token = format!("hl1_{}", "f".repeat(64)).parse().unwrap();
    let err = halite_agent::enrol::enrol(&request(&p, &files, bad, &p.ca.fingerprint)).await.unwrap_err();
    assert!(err.to_string().contains("invalid or expired enrolment token"), "{err}");

    assert_eq!(std::fs::read_to_string(&files.config).unwrap(), before, "configuration untouched");
    assert!(!files.dir.path().join("state").join("agent.key").exists());
    assert!(!files.dir.path().join("etc").join("ca.pem").exists());
    // The token wasn't used up by the failed attempt with the wrong CA.
    assert!(halite_agent::enrol::enrol(&request(&p, &files, token, &p.ca.fingerprint)).await.is_ok());
}

// ---------- jobs ----------

use halite_cicd::jobs::{self, Action, StartError};
use halite_cicd_proto::{Outcome, Stream};

async fn wait_state(pool: &sqlx::SqlitePool, job: u64, state: &str) -> jobs::JobRow {
    let id = i64::try_from(job).unwrap();
    timeout(WAIT, async {
        loop {
            let row = jobs::get(pool, id).await.unwrap().unwrap();
            if row.state == state {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("job {job} never reached {state}"))
}

/// An enrolled raw agent, connected and welcomed, reporting project vclubroom.
async fn connected_peer(p: &Plane, name: &str) -> (Peer, i64, Identity) {
    let id = enrol(p, name).await;
    let mut peer = connect(p, Some(&id)).await;
    peer.hello().await;
    assert!(matches!(peer.recv().await, ServerMessage::Welcome { .. }));
    let agent_id = agents::find(&p.pool, &name.parse().unwrap()).await.unwrap().id;
    (peer, agent_id, id)
}

fn deploy(version: &str) -> Action {
    Action::Deploy { version: version.parse().unwrap(), major: false }
}

fn result(job_id: u64, outcome: Outcome, live: Option<&str>) -> AgentMessage {
    AgentMessage::JobResult {
        job_id,
        outcome,
        live: live.map(|v| v.parse().unwrap()),
        previous: None,
        duration_ms: 1234,
        message: None,
    }
}

#[tokio::test]
async fn a_job_goes_to_the_agent_and_its_output_and_result_are_recorded() {
    let p = plane(fast()).await;
    let (mut peer, agent_id, _) = connected_peer(&p, "prod").await;
    let by = "mario-f".parse().unwrap();
    let project = "vclubroom".parse().unwrap();
    let job = jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v1.2.3"), &by).await.unwrap();
    match peer.recv().await {
        ServerMessage::Deploy { job_id, project, version, by, major } => {
            assert_eq!(
                (job_id, project.as_str(), version.to_string(), by.as_str(), major),
                (job, "vclubroom", "v1.2.3".into(), "mario-f", false)
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(jobs::get(&p.pool, i64::try_from(job).unwrap()).await.unwrap().unwrap().state, "sent");
    peer.send(&AgentMessage::JobLog {
        job_id: job,
        seq: 0,
        stream: Stream::Stdout,
        line: halite_cicd_proto::LogLine::truncate("✓ pulled"),
    })
    .await;
    peer.send(&AgentMessage::JobLog {
        job_id: job,
        seq: 1,
        stream: Stream::Stderr,
        line: halite_cicd_proto::LogLine::truncate("warning"),
    })
    .await;
    wait_state(&p.pool, job, "running").await;
    peer.send(&result(job, Outcome::Succeeded, Some("v1.2.3"))).await;
    let row = wait_state(&p.pool, job, "succeeded").await;
    assert_eq!(row.live.as_deref(), Some("v1.2.3"));
    assert_eq!(row.duration_ms, Some(1234));
    assert!(row.started_at.is_some() && row.finished_at.is_some());
    let lines = jobs::logs(&p.pool, row.id).await.unwrap();
    assert_eq!(
        lines.iter().map(|l| (l.seq, l.stream.as_str(), l.line.as_str())).collect::<Vec<_>>(),
        [(0, "stdout", "✓ pulled"), (1, "stderr", "warning")]
    );
    assert_eq!(jobs::history(&p.pool, agent_id, "vclubroom", 10).await.unwrap().len(), 1);

    let back = jobs::start(&p.pool, &p.hub, agent_id, &project, &Action::Rollback, &by).await.unwrap();
    assert!(matches!(peer.recv().await, ServerMessage::Rollback { job_id, .. } if job_id == back));
}

#[tokio::test]
async fn jobs_are_refused_when_offline_unknown_or_busy() {
    let p = plane(fast()).await;
    let by: halite_cicd_proto::Login = "u".parse().unwrap();
    let project: halite_cicd_proto::ProjectName = "vclubroom".parse().unwrap();
    let offline_token = agents::add(&p.pool, &"offline".parse().unwrap()).await.unwrap();
    drop(offline_token);
    let offline_id = agents::find(&p.pool, &"offline".parse().unwrap()).await.unwrap().id;
    let err = jobs::start(&p.pool, &p.hub, offline_id, &project, &deploy("v1.0.0"), &by).await.unwrap_err();
    assert!(matches!(err, StartError::Offline(ref n) if n == "offline"), "{err}");

    let (mut peer, agent_id, _) = connected_peer(&p, "prod").await;
    let err = jobs::start(&p.pool, &p.hub, agent_id, &"other".parse().unwrap(), &deploy("v1.0.0"), &by)
        .await
        .unwrap_err();
    assert!(matches!(err, StartError::UnknownProject { .. }), "{err}");

    let first = jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v1.0.0"), &by).await.unwrap();
    let err = jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v1.0.1"), &by).await.unwrap_err();
    assert!(matches!(err, StartError::Busy(_)), "{err}");
    let _ = peer.recv().await;
    peer.send(&result(first, Outcome::Failed, None)).await;
    wait_state(&p.pool, first, "failed").await;
    assert!(
        jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v1.0.1"), &by).await.is_ok(),
        "free again once finished"
    );
}

#[tokio::test]
async fn a_job_lost_with_its_connection_is_resolved_when_the_agent_reports_back() {
    let p = plane(fast()).await;
    let (mut peer, agent_id, id) = connected_peer(&p, "prod").await;
    let by = "u".parse().unwrap();
    let project = "vclubroom".parse().unwrap();
    let job = jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v2.0.0"), &by).await.unwrap();
    let _ = peer.recv().await;
    drop(peer);
    wait_state(&p.pool, job, "lost").await;
    let err = jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v2.0.1"), &by).await.unwrap_err();
    assert!(matches!(err, StartError::Offline(_) | StartError::Busy(_)), "{err}");

    let mut back = connect(&p, Some(&id)).await;
    back.hello().await;
    assert!(matches!(back.recv().await, ServerMessage::Welcome { .. }));
    back.send(&result(999_999, Outcome::Succeeded, None)).await; // stray: ignored
    back.send(&result(job, Outcome::Broken, Some("v1.9.0"))).await;
    let row = wait_state(&p.pool, job, "broken").await;
    assert_eq!(row.live.as_deref(), Some("v1.9.0"));
    back.send(&result(job, Outcome::Succeeded, None)).await; // a repeat changes nothing
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(jobs::get(&p.pool, row.id).await.unwrap().unwrap().state, "broken");
}

#[tokio::test]
async fn an_agent_cannot_touch_another_agents_jobs() {
    let p = plane(fast()).await;
    let (mut owner, owner_id, _) = connected_peer(&p, "owner").await;
    let (mut other, _, _) = connected_peer(&p, "other").await;
    let job = jobs::start(
        &p.pool,
        &p.hub,
        owner_id,
        &"vclubroom".parse().unwrap(),
        &deploy("v1.0.0"),
        &"u".parse().unwrap(),
    )
    .await
    .unwrap();
    let _ = owner.recv().await;
    other
        .send(&AgentMessage::JobLog {
            job_id: job,
            seq: 0,
            stream: Stream::Stdout,
            line: halite_cicd_proto::LogLine::truncate("forged"),
        })
        .await;
    other.send(&result(job, Outcome::Succeeded, Some("v6.6.6"))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let row = jobs::get(&p.pool, i64::try_from(job).unwrap()).await.unwrap().unwrap();
    assert_eq!(row.state, "sent");
    assert_eq!(jobs::logs(&p.pool, row.id).await.unwrap(), vec![]);
}

#[tokio::test]
async fn the_real_agent_runs_a_job_end_to_end() {
    let p = plane_named(fast(), "localhost").await;
    let token = agents::add(&p.pool, &"prod".parse().unwrap()).await.unwrap();
    let files = agent_files();
    halite_agent::enrol::enrol(&request(&p, &files, token, &p.ca.fingerprint)).await.unwrap();
    // A project with a script following the contract.
    let script = files.dir.path().join("deploy.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\ncase \"$1\" in\n  status) echo '{\"live\":\"v1.0.0\",\"previous\":null,\"healthy\":true}' ;;\n  *) echo \"✓ deploying $1\"; echo '✓ healthy' ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut text = std::fs::read_to_string(&files.config).unwrap();
    let _ = writeln!(
        text,
        "\n[[project]]\nname = \"vclubroom\"\ndriver = \"script\"\nscript = \"{}\"",
        script.display()
    );
    std::fs::write(&files.config, text).unwrap();

    let config = halite_agent::Config::load(&files.config).unwrap();
    let agent = halite_agent::Agent::new(
        config,
        halite_agent::Timing::default(),
        halite_core::About::new("halite-agent", "0.1.0"),
    )
    .unwrap();
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(async move { agent.run(rx).await });
    eventually(|| p.hub.connected().len() == 1).await;
    let agent_id = p.hub.connected()[0].id;
    let job = jobs::start(
        &p.pool,
        &p.hub,
        agent_id,
        &"vclubroom".parse().unwrap(),
        &deploy("v1.0.0"),
        &"mario-f".parse().unwrap(),
    )
    .await
    .unwrap();
    let row = wait_state(&p.pool, job, "succeeded").await;
    assert_eq!(row.live.as_deref(), Some("v1.0.0"));
    let lines: Vec<String> = jobs::logs(&p.pool, row.id).await.unwrap().into_iter().map(|l| l.line).collect();
    assert_eq!(lines, ["✓ deploying v1.0.0", "✓ healthy"]);
    stop.send(true).unwrap();
    timeout(WAIT, task).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn enrolments_renewals_and_refusals_are_audited() {
    let p = plane(fast()).await;
    let old = enrol(&p, "prod").await;
    let unknown: Token = format!("hl1_{}", "0".repeat(64)).parse().unwrap();
    assert!(enrol_with(&p, &unknown).await.is_err());
    let mut peer = connect(&p, Some(&old)).await;
    peer.hello().await;
    assert!(matches!(peer.recv().await, ServerMessage::Welcome { .. }));
    let (_, csr) = key_and_csr();
    peer.send(&AgentMessage::Renew { csr: csr.parse().unwrap() }).await;
    assert!(matches!(peer.recv().await, ServerMessage::Renewed { .. }));
    drop(peer);
    let mut stale = connect(&p, Some(&old)).await;
    stale.hello().await;
    stale.expect_refused("isn't accepted").await;
    let actions: Vec<(String, String, String)> = halite_cicd::audit::recent(&p.pool, 20)
        .await
        .unwrap()
        .into_iter()
        .rev()
        .map(|e| (e.actor, e.action, e.outcome))
        .collect();
    let t = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
    assert_eq!(
        actions,
        [
            t("agent:prod", "agent.enrol", "ok"),
            t("anonymous", "agent.enrol", "denied"),
            t("agent:prod", "agent.renew", "ok"),
            t("anonymous", "agent.connect", "denied"),
        ]
    );
}

#[tokio::test]
async fn jobs_starting_and_finishing_are_audited() {
    let p = plane(fast()).await;
    let (mut peer, agent_id, _) = connected_peer(&p, "prod").await;
    let by = "mario-f".parse().unwrap();
    let project = "vclubroom".parse().unwrap();
    let job = jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v1.2.3"), &by).await.unwrap();
    let _ = peer.recv().await;
    assert!(jobs::start(&p.pool, &p.hub, agent_id, &project, &deploy("v1.2.4"), &by).await.is_err());
    peer.send(&result(job, Outcome::Broken, None)).await;
    wait_state(&p.pool, job, "broken").await;
    let events = halite_cicd::audit::recent(&p.pool, 20).await.unwrap();
    let jobs_only: Vec<(String, String, String)> = events
        .into_iter()
        .rev()
        .filter(|e| e.action.starts_with("job."))
        .map(|e| (e.actor, e.action, e.outcome))
        .collect();
    let t = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
    assert_eq!(
        jobs_only,
        [
            t("mario-f", "job.start", "ok"),
            t("mario-f", "job.start", "denied"),
            t("agent:prod", "job.finish", "failed")
        ]
    );
}
