//! The agent listener and hub over real mutual TLS: enrolment, authentication by
//! certificate, renewal, revocation, replacement, silence, and the real halite-agent.

use std::fmt::Write as _;
use std::time::Duration;

mod common;
use common::*;

use halite_deploy::agents;
use halite_deploy::ca::Ca;
use halite_deploy::hub::HubTiming;
use halite_deploy_proto::{AgentMessage, PROTOCOL_VERSION, ServerMessage, Token};
use rustls::pki_types::ServerName;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::timeout;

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
async fn the_hello_records_which_projects_accept_candidate_versions() {
    let p = plane(fast()).await;
    let id = enrol(&p, "qa").await;
    let mut peer = connect(&p, Some(&id)).await;
    peer.send(&AgentMessage::Hello {
        agent_version: "0.5.0".parse().unwrap(),
        protocol: PROTOCOL_VERSION,
        projects: vec!["app".parse().unwrap(), "other".parse().unwrap()],
        candidates: vec!["app".parse().unwrap(), "not-listed".parse().unwrap()],
        refresh_data: vec![],
        definitions: vec![],
    })
    .await;
    assert_eq!(peer.recv().await, ServerMessage::Welcome { protocol: PROTOCOL_VERSION });
    let agent = agents::find(&p.pool, &"qa".parse().unwrap()).await.unwrap().id;
    assert!(agents::accepts_candidates(&p.pool, agent, "app").await.unwrap());
    assert!(!agents::accepts_candidates(&p.pool, agent, "other").await.unwrap());
    assert!(
        !agents::accepts_candidates(&p.pool, agent, "not-listed").await.unwrap(),
        "only projects the agent also lists count"
    );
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
        candidates: vec![],
        refresh_data: vec![],
        definitions: vec![],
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

use halite_deploy::jobs::{self, Action, StartError};
use halite_deploy_proto::{Outcome, Stream};

async fn wait_state(pool: &sqlx::PgPool, job: u64, state: &str) -> jobs::JobRow {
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
        export: None,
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
        line: halite_deploy_proto::LogLine::truncate("✓ pulled"),
    })
    .await;
    peer.send(&AgentMessage::JobLog {
        job_id: job,
        seq: 1,
        stream: Stream::Stderr,
        line: halite_deploy_proto::LogLine::truncate("warning"),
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
    let by: halite_deploy_proto::Login = "u".parse().unwrap();
    let project: halite_deploy_proto::ProjectName = "vclubroom".parse().unwrap();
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
            line: halite_deploy_proto::LogLine::truncate("forged"),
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
    let actions: Vec<(String, String, String)> = halite_deploy::audit::recent(&p.pool, 20)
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
    let events = halite_deploy::audit::recent(&p.pool, 20).await.unwrap();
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

#[tokio::test]
async fn status_requests_are_shared_answered_and_time_out() {
    use halite_deploy::hub::StatusFailure;
    let p = plane(fast()).await;
    let project: halite_deploy_proto::ProjectName = "vclubroom".parse().unwrap();
    let offline = agents::add(&p.pool, &"offline".parse().unwrap()).await.unwrap();
    drop(offline);
    let offline_id = agents::find(&p.pool, &"offline".parse().unwrap()).await.unwrap().id;
    assert_eq!(p.hub.status(offline_id, &project).await, Err(StatusFailure::Offline));

    let (mut peer, agent_id, _) = connected_peer(&p, "prod").await;
    let (a, b) = (p.hub.clone(), p.hub.clone());
    let (pa, pb) = (project.clone(), project.clone());
    let first = tokio::spawn(async move { a.status(agent_id, &pa).await });
    let second = tokio::spawn(async move { b.status(agent_id, &pb).await });
    assert!(
        matches!(peer.recv().await, ServerMessage::Status { project } if project.as_str() == "vclubroom")
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    peer.send(&AgentMessage::StatusReport {
        project: project.clone(),
        live: Some("v1.2.3".parse().unwrap()),
        previous: None,
        healthy: true,
        services: [("backend".parse().unwrap(), "healthy".parse().unwrap())].into(),
    })
    .await;
    for answer in [first.await.unwrap(), second.await.unwrap()] {
        let report = answer.unwrap();
        assert!(report.healthy);
        assert_eq!(report.live.map(|v| v.to_string()).as_deref(), Some("v1.2.3"));
    }
    assert!(
        timeout(Duration::from_millis(300), peer.recv()).await.is_err(),
        "both callers shared one request"
    );

    let h = p.hub.clone();
    let pr = project.clone();
    let failing = tokio::spawn(async move { h.status(agent_id, &pr).await });
    let _ = peer.recv().await;
    peer.send(&AgentMessage::StatusError {
        project: project.clone(),
        message: halite_deploy_proto::LogLine::truncate("exit 1"),
    })
    .await;
    assert_eq!(failing.await.unwrap(), Err(StatusFailure::Script("exit 1".into())));

    assert_eq!(p.hub.status(agent_id, &project).await, Err(StatusFailure::Timeout(2)));
    let _ = peer.recv().await;

    let h = p.hub.clone();
    let pr = project.clone();
    let cut = tokio::spawn(async move { h.status(agent_id, &pr).await });
    let _ = peer.recv().await;
    drop(peer);
    assert_eq!(cut.await.unwrap(), Err(StatusFailure::Disconnected));
}

#[tokio::test]
async fn a_status_check_is_stored_and_reused_briefly() {
    let p = plane(fast()).await;
    let (mut peer, agent_id, _) = connected_peer(&p, "prod").await;
    halite_deploy::projects::add(&p.pool, "vclubroom", agent_id, "vclubroom", &[]).await.unwrap();
    let row = halite_deploy::projects::find(&p.pool, "vclubroom").await.unwrap().unwrap();
    assert_eq!(halite_deploy::status::last(&p.pool, row.id).await.unwrap(), None);

    let (pool, hub, r) = (p.pool.clone(), p.hub.clone(), row.clone());
    let check = tokio::spawn(async move { halite_deploy::status::check(&pool, Some(&hub), &r).await });
    let _ = peer.recv().await;
    peer.send(&AgentMessage::StatusReport {
        project: "vclubroom".parse().unwrap(),
        live: Some("v1.2.3".parse().unwrap()),
        previous: Some("v1.2.2".parse().unwrap()),
        healthy: false,
        services: [("backend".parse().unwrap(), "starting".parse().unwrap())].into(),
    })
    .await;
    let checked = check.await.unwrap().unwrap();
    let stored = halite_deploy::status::last(&p.pool, row.id).await.unwrap().unwrap();
    assert_eq!(stored, checked);
    let snap = stored.result.unwrap();
    assert!(!snap.healthy);
    assert_eq!((snap.live.as_deref(), snap.previous.as_deref()), (Some("v1.2.3"), Some("v1.2.2")));
    assert_eq!(snap.services.get("backend").map(String::as_str), Some("starting"));

    let again = halite_deploy::status::check(&p.pool, Some(&p.hub), &row).await.unwrap();
    assert_eq!(again.at, checked.at, "a check within 10 s reuses the last answer");
    assert!(timeout(Duration::from_millis(300), peer.recv()).await.is_err());
}

#[tokio::test]
async fn projects_take_their_description_from_the_agents_config_and_images_once_an_admin_accepts() {
    use halite_deploy_proto::ProjectDefinition;
    let p = plane(fast()).await;
    let id = enrol(&p, "prod").await;
    let agent = agents::find(&p.pool, &"prod".parse().unwrap()).await.unwrap().id;
    // Projects are added for projects the agent reports: connect once first.
    let mut peer = connect(&p, Some(&id)).await;
    let hello = |definitions: Vec<ProjectDefinition>| AgentMessage::Hello {
        agent_version: "0.7.0".parse().unwrap(),
        protocol: PROTOCOL_VERSION,
        projects: vec!["app".parse().unwrap(), "plain".parse().unwrap()],
        candidates: vec![],
        refresh_data: vec![],
        definitions,
    };
    peer.send(&hello(vec![])).await;
    assert_eq!(peer.recv().await, ServerMessage::Welcome { protocol: PROTOCOL_VERSION });
    halite_deploy::projects::add(&p.pool, "app", agent, "app", &["ghcr.io/old/app".to_owned()])
        .await
        .unwrap();
    halite_deploy::projects::add(&p.pool, "plain", agent, "plain", &["ghcr.io/old/plain".to_owned()])
        .await
        .unwrap();
    let app = halite_deploy::projects::find(&p.pool, "app").await.unwrap().unwrap();
    assert_eq!((app.images.as_str(), app.pending_images.as_deref()), (r#"["ghcr.io/old/app"]"#, None));
    assert_eq!(app.description, None);
    drop(peer);
    eventually(|| p.hub.connected().is_empty()).await;

    let mut peer = connect(&p, Some(&id)).await;
    peer.send(&hello(vec![
        ProjectDefinition {
            name: "app".parse().unwrap(),
            display_name: Some("The app".parse().unwrap()),
            description: Some("What people use.\nSecond line.".parse().unwrap()),
            images: vec![
                "ghcr.io/new/app-backend".parse().unwrap(),
                "ghcr.io/new/app-proxy".parse().unwrap(),
            ],
            timeout: None,
            changed: vec![],
        },
        ProjectDefinition {
            name: "not-listed".parse().unwrap(),
            display_name: Some("Ignored".parse().unwrap()),
            description: None,
            images: vec![],
            timeout: None,
            changed: vec![],
        },
    ]))
    .await;
    assert_eq!(peer.recv().await, ServerMessage::Welcome { protocol: PROTOCOL_VERSION });
    let app = halite_deploy::projects::find(&p.pool, "app").await.unwrap().unwrap();
    assert_eq!(app.images, r#"["ghcr.io/old/app"]"#, "versions are still read from the stored images");
    let pending: Vec<String> = serde_json::from_str(app.pending_images.as_deref().unwrap()).unwrap();
    assert_eq!(pending, ["ghcr.io/new/app-backend", "ghcr.io/new/app-proxy"], "waiting for an admin");
    assert!(
        !halite_deploy::projects::accept_images(&p.pool, "app", &["ghcr.io/new/app-backend".to_owned()])
            .await
            .unwrap(),
        "only exactly what the agent lists can be accepted"
    );
    assert!(halite_deploy::projects::accept_images(&p.pool, "app", &pending).await.unwrap());
    let app = halite_deploy::projects::find(&p.pool, "app").await.unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&app.images).unwrap(),
        pending,
        "accepted: now the project's own"
    );
    assert_eq!(app.pending_images, None);
    assert!(
        !halite_deploy::projects::accept_images(&p.pool, "app", &pending).await.unwrap(),
        "nothing pending now"
    );
    assert_eq!(app.display_name.as_deref(), Some("The app"));
    assert_eq!(app.description.as_deref(), Some("What people use.\nSecond line."));
    let plain = halite_deploy::projects::find(&p.pool, "plain").await.unwrap().unwrap();
    assert_eq!((plain.images.as_str(), plain.pending_images.as_deref()), (r#"["ghcr.io/old/plain"]"#, None));
    let (stored,): (String,) = sqlx::query_as("SELECT definitions FROM agents WHERE id = $1")
        .bind(agent)
        .fetch_one(&p.pool)
        .await
        .unwrap();
    assert!(!stored.contains("not-listed"), "only listed projects are kept: {stored}");
    let (detail,): (String,) = sqlx::query_as(
        "SELECT detail FROM audit_log WHERE action = 'agent.images' AND actor = 'agent:prod' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&p.pool)
    .await
    .unwrap();
    assert_eq!(
        detail,
        "project app: images none (Halite Deploy's own) → ghcr.io/new/app-backend, ghcr.io/new/app-proxy",
        "a server changing where versions are read from is audited"
    );
}

#[tokio::test]
async fn an_app_changes_a_project_through_its_agent() {
    use halite_deploy::hub::ChangeFailure;
    use halite_deploy_proto::{Field, ProjectChanges, ProjectDefinition};
    let p = plane(fast()).await;
    let id = enrol(&p, "prod").await;
    let agent = agents::find(&p.pool, &"prod".parse().unwrap()).await.unwrap().id;
    let project: halite_deploy_proto::ProjectName = "vclubroom".parse().unwrap();
    let changes =
        ProjectChanges { timeout: Some(Field::Set("45m".parse().unwrap())), ..ProjectChanges::default() };
    let by: halite_deploy_proto::Login = "admin-a".parse().unwrap();
    assert_eq!(
        p.hub.change_project(agent, &project, changes.clone(), by.clone()).await,
        Err(ChangeFailure::Offline),
        "changes aren't queued"
    );

    let mut peer = connect(&p, Some(&id)).await;
    peer.hello().await;
    assert_eq!(peer.recv().await, ServerMessage::Welcome { protocol: PROTOCOL_VERSION });
    let hub = p.hub.clone();
    let (proj, ch, who) = (project.clone(), changes.clone(), by.clone());
    let asked = tokio::spawn(async move { hub.change_project(agent, &proj, ch, who).await });
    let request_id = loop {
        match peer.recv().await {
            ServerMessage::ChangeProject { request_id, project: got, changes: c, by: b } => {
                assert_eq!((got, c, b), (project.clone(), changes.clone(), by.clone()));
                break request_id;
            }
            ServerMessage::Ping {} => {}
            other => panic!("{other:?}"),
        }
    };
    let definition = ProjectDefinition {
        name: project.clone(),
        display_name: None,
        description: None,
        images: vec![],
        timeout: Some("45m".parse().unwrap()),
        changed: vec![],
    };
    peer.send(&AgentMessage::ProjectChanged {
        request_id: request_id + 1000,
        definition: definition.clone(),
    })
    .await;
    peer.send(&AgentMessage::ProjectChanged { request_id, definition: definition.clone() }).await;
    assert_eq!(asked.await.unwrap(), Ok(definition), "only the matching answer counts");
    let (stored,): (String,) = sqlx::query_as("SELECT definitions FROM agents WHERE id = $1")
        .bind(agent)
        .fetch_one(&p.pool)
        .await
        .unwrap();
    assert!(stored.contains(r#""timeout":"45m""#), "{stored}");

    let hub = p.hub.clone();
    let (proj, who) = (project.clone(), by.clone());
    let asked = tokio::spawn(async move { hub.change_project(agent, &proj, changes, who).await });
    let request_id = loop {
        match peer.recv().await {
            ServerMessage::ChangeProject { request_id, .. } => break request_id,
            ServerMessage::Ping {} => {}
            other => panic!("{other:?}"),
        }
    };
    peer.send(&AgentMessage::ChangeRefused {
        request_id,
        reason: halite_deploy_proto::LogLine::truncate("Nothing to change."),
    })
    .await;
    assert_eq!(asked.await.unwrap(), Err(ChangeFailure::Refused("Nothing to change.".into())));
}

#[tokio::test]
async fn app_changes_the_config_file_replaced_are_audited() {
    use halite_deploy_proto::{AppChange, Setting};
    let p = plane(fast()).await;
    let id = enrol(&p, "prod").await;
    let mut peer = connect(&p, Some(&id)).await;
    peer.hello().await;
    assert_eq!(peer.recv().await, ServerMessage::Welcome { protocol: PROTOCOL_VERSION });
    peer.send(&AgentMessage::ChangesReplaced {
        project: "vclubroom".parse().unwrap(),
        replaced: vec![AppChange {
            setting: Setting::Timeout,
            by: "admin-a".parse().unwrap(),
            at: 1_796_601_600,
        }],
    })
    .await;
    let expected =
        "vclubroom's timeout set by admin-a on 7 December 2026 was replaced by the config file on prod";
    for _ in 0..100 {
        let found: Option<(String,)> = sqlx::query_as(
            "SELECT detail FROM audit_log WHERE action = 'project.override_replaced' AND actor = 'agent:prod'",
        )
        .fetch_optional(&p.pool)
        .await
        .unwrap();
        if let Some((detail,)) = found {
            assert_eq!(detail, expected);
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("not audited");
}
