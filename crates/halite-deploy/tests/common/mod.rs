//! Shared by the integration tests: a control plane with a real host listener, and a
//! raw host speaking the protocol over mutual TLS.
#![allow(dead_code, unreachable_pub)]

use std::sync::Arc;
use std::time::Duration;

use halite_deploy::ca::Ca;
use halite_deploy::db;
use halite_deploy::hosts;
use halite_deploy::hub::{Hub, HubTiming};
use halite_deploy_proto::{
    FrameDecoder, HostMessage, PROTOCOL_VERSION, ServerMessage, Token, decode, encode,
};
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

pub const WAIT: Duration = Duration::from_secs(5);

pub struct Plane {
    pub _dir: tempfile::TempDir,
    pub data: std::path::PathBuf,
    pub pool: sqlx::PgPool,
    pub ca: Arc<Ca>,
    pub hub: Arc<Hub>,
    pub port: u16,
    pub _stop: watch::Sender<bool>,
}

pub fn fast() -> HubTiming {
    HubTiming {
        handshake: Duration::from_secs(2),
        first_message: Duration::from_secs(2),
        ping: Duration::from_millis(100),
        silence: Duration::from_secs(3),
        recheck: Duration::from_millis(100),
        seen_every: Duration::from_millis(100),
        status: Duration::from_secs(2),
    }
}

pub async fn plane(timing: HubTiming) -> Plane {
    plane_named(timing, "halite.test").await
}

pub async fn plane_named(timing: HubTiming, server_name: &str) -> Plane {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let pool = db::open(&data, &halite_db::testing::database_url().await).await.unwrap();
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
pub fn key_and_csr() -> (KeyPair, String) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let csr = CertificateParams::default().serialize_request(&key).unwrap().pem().unwrap();
    (key, csr)
}

/// A host identity: its key and certificate.
#[derive(Debug)]
pub struct Identity {
    pub key: KeyPair,
    pub cert_pem: String,
}

pub struct Peer {
    pub rd: ReadHalf<TlsStream<TcpStream>>,
    pub wr: WriteHalf<TlsStream<TcpStream>>,
    pub decoder: FrameDecoder,
}

pub fn connector(ca_pem: &str, identity: Option<&Identity>) -> TlsConnector {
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

pub async fn connect(p: &Plane, identity: Option<&Identity>) -> Peer {
    let tcp = TcpStream::connect(("127.0.0.1", p.port)).await.unwrap();
    let tls = connector(&p.ca.cert_pem, identity)
        .connect(ServerName::try_from("halite.test").unwrap(), tcp)
        .await
        .unwrap();
    let (rd, wr) = tokio::io::split(tls);
    Peer { rd, wr, decoder: FrameDecoder::new() }
}

impl Peer {
    pub async fn send(&mut self, m: &HostMessage) {
        self.wr.write_all(&encode(m).unwrap()).await.unwrap();
        self.wr.flush().await.unwrap();
    }

    pub async fn try_recv(&mut self) -> Option<ServerMessage> {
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
    pub async fn recv(&mut self) -> ServerMessage {
        loop {
            match timeout(WAIT, self.try_recv()).await.expect("a message arrives").expect("connection open") {
                ServerMessage::Ping {} => {}
                m => return m,
            }
        }
    }

    pub async fn expect_refused(&mut self, containing: &str) {
        match self.recv().await {
            ServerMessage::Refused { reason } => assert!(reason.as_str().contains(containing), "{reason}"),
            other => panic!("expected refused ({containing}), got {other:?}"),
        }
        let closed = timeout(WAIT, async { while self.try_recv().await.is_some() {} }).await;
        assert!(closed.is_ok(), "connection closed after refusal");
    }

    pub async fn hello(&mut self) {
        self.send(&HostMessage::Hello {
            host_version: "0.1.0".parse().unwrap(),
            protocol: PROTOCOL_VERSION,
            projects: vec!["vclubroom".parse().unwrap()],
            candidates: vec![],
            refresh_data: vec![],
            definitions: vec![],
        })
        .await;
    }
}

pub async fn enrol(p: &Plane, name: &str) -> Identity {
    let token = hosts::add(&p.pool, &name.parse().unwrap()).await.unwrap();
    enrol_with(p, &token).await.expect("enrolled")
}

pub async fn enrol_with(p: &Plane, token: &Token) -> Result<Identity, String> {
    let (key, csr) = key_and_csr();
    let mut peer = connect(p, None).await;
    peer.send(&HostMessage::Enrol {
        token: token.clone(),
        csr: csr.parse().unwrap(),
        host_version: "0.1.0".parse().unwrap(),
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

pub async fn eventually(mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !check() {
        assert!(tokio::time::Instant::now() < deadline, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The current TOTP step, never in the last few seconds of a step. The sign-in helpers set up
/// with the previous step's code; the server accepts one step either side of its own clock, so
/// a step change between computing the code and checking it would refuse that code. Waits out
/// the end of the step if needed (as `settled_now` in signin.rs does).
pub fn settled_step() -> u64 {
    loop {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        if now % halite_auth::totp::STEP < halite_auth::totp::STEP - 5 {
            return now / halite_auth::totp::STEP;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
