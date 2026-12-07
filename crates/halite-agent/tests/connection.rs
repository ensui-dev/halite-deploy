//! The agent against a real mutual-TLS test server: hello, heartbeats, pings, refusal,
//! dead connections, reconnecting, untrusted servers and shutdown.

use std::sync::Arc;
use std::time::Duration;

use halite_agent::config::ServerConfig;
use halite_agent::{Agent, Config, Timing};
use halite_core::About;
use halite_deploy_proto::{
    AgentMessage, FrameDecoder, LogLine, Outcome, PROTOCOL_VERSION, ProjectName, ServerMessage, decode,
    encode,
};
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

const WAIT: Duration = Duration::from_secs(5);
const SERVER_NAME: &str = "halite.test";

struct Ca {
    cert_pem: String,
    cert_der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
}

fn ca() -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let cert = params.self_signed(&key).unwrap();
    Ca { cert_pem: cert.pem(), cert_der: cert.der().clone(), issuer: Issuer::new(params, key) }
}

fn leaf(ca: &Ca, name: &str, usage: ExtendedKeyUsagePurpose) -> (String, CertificateDer<'static>, KeyPair) {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
    params.extended_key_usages = vec![usage];
    let cert = params.signed_by(&key, &ca.issuer).unwrap();
    (cert.pem(), cert.der().clone(), key)
}

/// A CA, a server certificate and an agent certificate; the agent's files written to a temp dir.
struct Pki {
    _dir: tempfile::TempDir,
    server: ServerConfig,
    acceptor: TlsAcceptor,
    state_dir: std::path::PathBuf,
    script: std::path::PathBuf,
}

fn pki_with_server_ca(port: u16, server_ca: Option<&Ca>) -> Pki {
    let ca = ca();
    let dir = tempfile::tempdir().unwrap();
    let (agent_pem, _, agent_key) = leaf(&ca, "agent-1", ExtendedKeyUsagePurpose::ClientAuth);
    std::fs::write(dir.path().join("ca.pem"), &ca.cert_pem).unwrap();
    std::fs::write(dir.path().join("agent.pem"), agent_pem).unwrap();
    std::fs::write(dir.path().join("agent.key"), agent_key.serialize_pem()).unwrap();
    let script = dir.path().join("deploy.sh");
    std::fs::write(&script, "#!/bin/sh\necho done \"$@\"\n").unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    // The server's certificate normally comes from the same CA; a different one simulates an impostor.
    let (_, server_der, server_key) =
        leaf(server_ca.unwrap_or(&ca), SERVER_NAME, ExtendedKeyUsagePurpose::ServerAuth);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client_roots = rustls::RootCertStore::empty();
    client_roots.add(ca.cert_der.clone()).unwrap();
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(client_roots), provider.clone())
        .build()
        .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![server_der],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der())),
        )
        .unwrap();
    Pki {
        server: ServerConfig {
            address: format!("127.0.0.1:{port}"),
            name: SERVER_NAME.to_owned(),
            ca: dir.path().join("ca.pem"),
            cert: dir.path().join("agent.pem"),
            key: dir.path().join("agent.key"),
        },
        acceptor: TlsAcceptor::from(Arc::new(config)),
        state_dir: dir.path().join("state"),
        script,
        _dir: dir,
    }
}

fn fast() -> Timing {
    Timing {
        heartbeat: Duration::from_millis(100),
        silence: Duration::from_secs(3),
        connect: Duration::from_secs(2),
        hello: Duration::from_secs(2),
        backoff_min: Duration::from_millis(10),
        backoff_max: Duration::from_millis(100),
        stable_after: Duration::from_secs(60),
        renew_at: halite_agent::identity::RENEW_AT,
        renew_check: Duration::from_hours(6),
    }
}

fn agent(pki: &Pki, timing: Timing) -> Agent {
    let config = config(pki, "");
    Agent::new(config, timing, About::new("halite-agent", "0.1.0")).unwrap()
}

/// The test agent's config, with `extra` appended (more projects, for instance).
fn config(pki: &Pki, extra: &str) -> Config {
    let s = &pki.server;
    let text = format!(
        "state_dir = \"{state}\"\n[server]\naddress = \"{}\"\nname = \"{}\"\nca = \"{}\"\ncert = \"{}\"\nkey = \"{}\"\n\
         [[project]]\nname = \"vclubroom\"\ndriver = \"script\"\nscript = \"{script}\"\n",
        s.address,
        s.name,
        s.ca.display(),
        s.cert.display(),
        s.key.display(),
        state = pki.state_dir.display(),
        script = pki.script.display(),
    );
    let config = Config::parse(&format!("{text}{extra}")).unwrap();
    assert_eq!(config.validate(), Vec::<String>::new());
    config
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<(), halite_agent::tls::TlsError>>,
}

fn start(agent: Agent) -> Running {
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(async move { agent.run(rx).await });
    Running { stop, task }
}

impl Running {
    async fn shutdown(self) {
        self.stop.send(true).unwrap();
        timeout(WAIT, self.task).await.expect("agent stops promptly").unwrap().unwrap();
    }
}

/// The control plane's side of one connection.
struct Peer {
    rd: ReadHalf<TlsStream<TcpStream>>,
    wr: WriteHalf<TlsStream<TcpStream>>,
    decoder: FrameDecoder,
}

async fn accept(listener: &TcpListener, acceptor: &TlsAcceptor) -> Peer {
    let (tcp, _) = timeout(WAIT, listener.accept()).await.expect("agent connects").unwrap();
    let tls = timeout(WAIT, acceptor.accept(tcp)).await.unwrap().expect("TLS handshake succeeds");
    let (rd, wr) = tokio::io::split(tls);
    Peer { rd, wr, decoder: FrameDecoder::new() }
}

impl Peer {
    async fn recv(&mut self) -> AgentMessage {
        timeout(WAIT, self.try_recv()).await.expect("a message arrives").expect("connection open")
    }

    async fn try_recv(&mut self) -> Option<AgentMessage> {
        let mut buf = [0u8; 4096];
        loop {
            if let Some(frame) = self.decoder.next_frame().unwrap() {
                return Some(decode(&frame).unwrap());
            }
            match self.rd.read(&mut buf).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => self.decoder.push(&buf[..n]).unwrap(),
            }
        }
    }

    async fn send(&mut self, m: &ServerMessage) {
        self.wr.write_all(&encode(m).unwrap()).await.unwrap();
        self.wr.flush().await.unwrap();
    }

    async fn expect_hello(&mut self) {
        match self.recv().await {
            AgentMessage::Hello {
                protocol,
                projects,
                agent_version,
                candidates,
                refresh_data,
                definitions,
            } => {
                assert_eq!(candidates, vec![]);
                assert_eq!(definitions, vec![]);
                assert_eq!(refresh_data, vec![]);
                assert_eq!(protocol, PROTOCOL_VERSION);
                assert_eq!(agent_version.as_str(), "0.1.0");
                assert_eq!(projects.len(), 1);
            }
            other => panic!("expected hello, got {other:?}"),
        }
    }

    async fn welcome(&mut self) {
        self.expect_hello().await;
        self.send(&ServerMessage::Welcome { protocol: PROTOCOL_VERSION }).await;
    }

    /// Waits until the agent closes this connection.
    async fn expect_closed(&mut self) {
        let closed = timeout(WAIT, async { while self.try_recv().await.is_some() {} }).await;
        assert!(closed.is_ok(), "agent closed the connection");
    }
}

async fn listener() -> (TcpListener, u16) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    (l, port)
}

#[tokio::test]
async fn hello_heartbeat_ping_jobs_and_shutdown() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;

    assert!(matches!(peer.recv().await, AgentMessage::Heartbeat { .. }), "heartbeat after the interval");
    peer.send(&ServerMessage::Ping {}).await;
    loop {
        match peer.recv().await {
            AgentMessage::Pong {} => break,
            AgentMessage::Heartbeat { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    let deploy = ServerMessage::Deploy {
        job_id: 9,
        project: "vclubroom".parse().unwrap(),
        version: "v1.2.3".parse().unwrap(),
        by: "mario-f".parse().unwrap(),
        major: false,
    };
    peer.send(&deploy).await;
    let mut lines = Vec::new();
    loop {
        match peer.recv().await {
            AgentMessage::JobLog { job_id: 9, line, .. } => lines.push(line.to_string()),
            AgentMessage::JobResult { job_id: 9, outcome: Outcome::Succeeded, .. } => break,
            AgentMessage::Heartbeat { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(lines, ["done v1.2.3 --by mario-f"], "the test script echoes its arguments");
    running.shutdown().await;
    peer.expect_closed().await;
}

#[tokio::test]
async fn connects_and_says_hello_quickly() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let started = Instant::now();
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.expect_hello().await;
    let elapsed = started.elapsed();
    eprintln!("start → hello received: {elapsed:?}");
    // The production target is < 50 ms; CI machines vary, so the test only guards against regressions.
    assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
    running.shutdown().await;
}

#[tokio::test]
async fn reconnects_after_the_connection_drops() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let running = start(agent(&pki, fast()));
    for _ in 0..3 {
        let mut peer = accept(&l, &pki.acceptor).await;
        peer.welcome().await;
        drop(peer); // the control plane restarts
    }
    running.shutdown().await;
}

#[tokio::test]
async fn retries_after_being_refused() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.expect_hello().await;
    peer.send(&ServerMessage::Refused { reason: LogLine::truncate("agent revoked") }).await;
    peer.expect_closed().await;
    let mut again = accept(&l, &pki.acceptor).await; // after the (short, in tests) maximum delay
    again.welcome().await;
    running.shutdown().await;
}

#[tokio::test]
async fn drops_a_silent_control_plane() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let timing = Timing { silence: Duration::from_millis(400), ..fast() };
    let running = start(agent(&pki, timing));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    peer.expect_closed().await; // heartbeats keep arriving, but nothing comes back
    let mut again = accept(&l, &pki.acceptor).await;
    again.welcome().await;
    running.shutdown().await;
}

#[tokio::test]
async fn refuses_an_incompatible_protocol() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.expect_hello().await;
    peer.send(&ServerMessage::Welcome { protocol: PROTOCOL_VERSION + 1 }).await;
    peer.expect_closed().await;
    running.shutdown().await;
}

#[tokio::test]
async fn never_says_hello_to_an_untrusted_server() {
    let (l, port) = listener().await;
    let impostor_ca = ca();
    let pki = pki_with_server_ca(port, Some(&impostor_ca));
    let running = start(agent(&pki, fast()));
    for _ in 0..2 {
        let (tcp, _) = timeout(WAIT, l.accept()).await.unwrap().unwrap();
        let handshake = timeout(WAIT, pki.acceptor.accept(tcp)).await.unwrap();
        assert!(handshake.is_err(), "the agent aborts the handshake: certificate not from the pinned CA");
    }
    running.shutdown().await;
}

#[tokio::test]
async fn stops_promptly_while_waiting_to_reconnect() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    drop(l); // nothing listens: every attempt fails
    let timing =
        Timing { backoff_min: Duration::from_secs(30), backoff_max: Duration::from_secs(60), ..fast() };
    let running = start(agent(&pki, timing));
    tokio::time::sleep(Duration::from_millis(100)).await;
    running.shutdown().await;
}

#[tokio::test]
async fn missing_certificate_files_are_reported() {
    let (_l, port) = listener().await;
    let mut pki = pki_with_server_ca(port, None);
    pki.server.cert = "/nonexistent/agent.pem".into();
    let (_stop, rx) = watch::channel(false);
    let err = agent(&pki, fast()).run(rx).await.unwrap_err();
    assert!(err.to_string().contains("/nonexistent/agent.pem"), "{err}");
}

// ---------- jobs over the connection ----------

fn set_script(pki: &Pki, body: &str) {
    std::fs::write(&pki.script, body).unwrap();
}

fn deploy_message(job_id: u64) -> ServerMessage {
    ServerMessage::Deploy {
        job_id,
        project: "vclubroom".parse().unwrap(),
        version: "v1.2.3".parse().unwrap(),
        by: "mario-f".parse().unwrap(),
        major: false,
    }
}

/// Waits for the result of `job_id`, ignoring heartbeats, logs and other results.
async fn result_of(peer: &mut Peer, job_id: u64) -> AgentMessage {
    loop {
        let m = peer.recv().await;
        if matches!(&m, AgentMessage::JobResult { job_id: id, .. } if *id == job_id) {
            return m;
        }
    }
}

#[tokio::test]
async fn a_second_deploy_of_the_same_project_is_busy() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    set_script(&pki, "#!/bin/sh\n[ \"$1\" = status ] && exit 1\nsleep 1\necho deployed\n");
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    peer.send(&deploy_message(1)).await;
    peer.send(&deploy_message(2)).await;
    match result_of(&mut peer, 2).await {
        AgentMessage::JobResult { outcome: Outcome::Busy, message: Some(m), .. } => {
            assert!(m.as_str().contains("another deploy of vclubroom"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    let result = result_of(&mut peer, 1).await;
    assert!(matches!(result, AgentMessage::JobResult { outcome: Outcome::Succeeded, .. }), "{result:?}");
    running.shutdown().await;
}

#[tokio::test]
async fn a_result_finished_while_disconnected_arrives_after_reconnecting() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    set_script(&pki, "#!/bin/sh\n[ \"$1\" = status ] && exit 1\nsleep 1\necho deployed\n");
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    peer.send(&deploy_message(5)).await;
    drop(peer); // the control plane goes away mid-deploy; the deploy carries on
    let mut again = accept(&l, &pki.acceptor).await;
    again.welcome().await;
    let result = result_of(&mut again, 5).await;
    assert!(matches!(result, AgentMessage::JobResult { outcome: Outcome::Succeeded, .. }), "{result:?}");
    running.shutdown().await;
}

#[tokio::test]
async fn a_job_sent_again_while_running_runs_once() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let counter = pki.script.with_file_name("runs");
    set_script(
        &pki,
        &format!("#!/bin/sh\n[ \"$1\" = status ] && exit 1\necho run >> {}\nsleep 1\n", counter.display()),
    );
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    peer.send(&deploy_message(8)).await;
    peer.send(&deploy_message(8)).await;
    let result = result_of(&mut peer, 8).await;
    assert!(matches!(result, AgentMessage::JobResult { outcome: Outcome::Succeeded, .. }), "{result:?}");
    peer.send(&deploy_message(8)).await; // and once more after it finished: the recorded result
    let result = result_of(&mut peer, 8).await;
    assert!(matches!(result, AgentMessage::JobResult { outcome: Outcome::Succeeded, .. }), "{result:?}");
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "run\n", "the script ran exactly once");
    running.shutdown().await;
}

#[tokio::test]
async fn status_requests_are_answered_from_the_script() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    set_script(
        &pki,
        "#!/bin/sh\necho '{\"live\":\"v9.1.1\",\"previous\":\"v9.1.0\",\"healthy\":true,\"services\":{\"backend\":\"healthy\"},\"last\":null}'\n",
    );
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    peer.send(&ServerMessage::Status { project: "vclubroom".parse().unwrap() }).await;
    loop {
        match peer.recv().await {
            AgentMessage::StatusReport { live, healthy, services, .. } => {
                assert_eq!(live.unwrap().to_string(), "v9.1.1");
                assert!(healthy);
                assert_eq!(services.len(), 1);
                break;
            }
            AgentMessage::Heartbeat { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    running.shutdown().await;
}

#[tokio::test]
async fn a_break_glass_deploy_in_progress_makes_jobs_busy() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    let held =
        halite_agent::lock::ProjectLock::try_acquire(&pki.state_dir, &"vclubroom".parse().unwrap()).unwrap();
    peer.send(&deploy_message(21)).await;
    match result_of(&mut peer, 21).await {
        AgentMessage::JobResult { outcome: Outcome::Busy, message: Some(m), .. } => {
            assert!(m.as_str().contains("already running on this server"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    drop(held);
    // A process another test is starting at this moment holds copies of every open file
    // until it execs, the lock file included; wait until the lock is really free.
    let project = "vclubroom".parse().unwrap();
    for _ in 0..100 {
        if halite_agent::lock::ProjectLock::try_acquire(&pki.state_dir, &project).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    peer.send(&deploy_message(22)).await;
    let result = result_of(&mut peer, 22).await;
    assert!(matches!(result, AgentMessage::JobResult { outcome: Outcome::Succeeded, .. }), "{result:?}");
    running.shutdown().await;
}

#[tokio::test]
async fn stopping_waits_for_a_running_deploy_to_finish() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let done = pki.script.with_file_name("finished");
    set_script(
        &pki,
        &format!("#!/bin/sh\n[ \"$1\" = status ] && exit 1\nsleep 1\ntouch {}\n", done.display()),
    );
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    peer.send(&deploy_message(31)).await;
    while !matches!(peer.recv().await, AgentMessage::Heartbeat { .. }) {}
    let asked = std::time::Instant::now();
    running.shutdown().await; // returns only once the deploy is done
    assert!(done.exists(), "the deploy finished before the agent stopped");
    assert!(asked.elapsed() >= Duration::from_millis(500), "{:?}", asked.elapsed());
}

#[tokio::test]
async fn a_reload_says_hello_again_with_the_new_projects() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let agent = agent(&pki, fast());
    let reloader = agent.reloader();
    let running = start(agent);
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;

    let mut moved = config(&pki, "");
    moved.state_dir = pki.state_dir.join("elsewhere");
    assert!(reloader.reload(moved).unwrap_err().contains("restart"), "state_dir needs a restart");
    let mut other_server = config(&pki, "");
    other_server.server.address = "elsewhere.example.net:7443".into();
    assert!(reloader.reload(other_server).unwrap_err().contains("restart"), "[server] needs a restart");

    let extra = format!(
        "\n[[project]]\nname = \"site\"\ndriver = \"script\"\nscript = \"{}\"\ndisplay_name = \"The site\"\nimages = [\"ghcr.io/a/site\"]\n",
        pki.script.display()
    );
    reloader.reload(config(&pki, &extra)).unwrap();
    peer.expect_closed().await;
    let mut peer = accept(&l, &pki.acceptor).await;
    match peer.recv().await {
        AgentMessage::Hello { projects, definitions, .. } => {
            let names: Vec<&str> = projects.iter().map(ProjectName::as_str).collect();
            assert_eq!(names, ["vclubroom", "site"]);
            assert_eq!(definitions.len(), 1);
            assert_eq!(definitions[0].display_name.as_ref().unwrap().as_str(), "The site");
        }
        other => panic!("expected hello, got {other:?}"),
    }
    running.shutdown().await;
}

#[tokio::test]
async fn an_app_changes_a_projects_settings_and_the_agent_keeps_them() {
    use halite_deploy_proto::{Field, ProjectChanges};
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    let changes = ProjectChanges {
        display_name: Some(Field::Set("The clubroom".parse().unwrap())),
        timeout: Some(Field::Set("45m".parse().unwrap())),
        ..ProjectChanges::default()
    };
    let change = |request_id, project: &str| ServerMessage::ChangeProject {
        request_id,
        project: project.parse().unwrap(),
        changes: changes.clone(),
        by: "admin-a".parse().unwrap(),
    };
    peer.send(&change(7, "vclubroom")).await;
    loop {
        match peer.recv().await {
            AgentMessage::ProjectChanged { request_id: 7, definition } => {
                assert_eq!(definition.display_name.unwrap().as_str(), "The clubroom");
                assert_eq!(definition.timeout.unwrap().as_str(), "45m");
                break;
            }
            AgentMessage::Heartbeat { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    peer.send(&change(8, "nope")).await;
    loop {
        match peer.recv().await {
            AgentMessage::ChangeRefused { request_id: 8, reason } => {
                assert!(reason.as_str().contains("no project called nope"), "{reason}");
                break;
            }
            AgentMessage::Heartbeat { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    assert!(pki.state_dir.join(halite_agent::overrides::FILE).exists(), "kept in the state directory");
    running.shutdown().await;
}

#[tokio::test]
async fn app_changes_the_config_file_replaced_are_reported_after_the_welcome() {
    let (l, port) = listener().await;
    let pki = pki_with_server_ca(port, None);
    std::fs::create_dir_all(&pki.state_dir).unwrap();
    std::fs::write(
        pki.state_dir.join(halite_agent::overrides::FILE),
        r#"{"vclubroom":{"timeout":{"value":"45m","base":"20m","by":"admin-a","at":1796601600}}}"#,
    )
    .unwrap();
    let running = start(agent(&pki, fast()));
    let mut peer = accept(&l, &pki.acceptor).await;
    peer.welcome().await;
    loop {
        match peer.recv().await {
            AgentMessage::ChangesReplaced { project, replaced } => {
                assert_eq!(project.as_str(), "vclubroom");
                assert_eq!(replaced[0].by.as_str(), "admin-a");
                break;
            }
            AgentMessage::Heartbeat { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    running.shutdown().await;
}
