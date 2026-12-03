//! `halite-agent enrol`: joins this server to a control plane with the one-time command
//! printed by `halite-deploy agent add`.
//!
//! 1. Generates a key here (it never leaves the server) and a certificate request.
//! 2. Connects without a client certificate, trusting the control plane only if its
//!    certificate chain contains the CA whose SHA-256 is `--ca-sha256` (copied by the
//!    admin from `agent add`), and verifies the server name against that CA.
//! 3. Sends the token and request; on `enrolled`, checks the returned CA is the pinned
//!    one, then saves the CA next to the configuration and the key and certificate in
//!    the state directory, and points the configuration's `[server]` section at them
//!    (other settings and comments are kept). Nothing is written if anything fails.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use halite_deploy_proto::{AgentMessage, FrameDecoder, ServerMessage, Token, decode, encode};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use crate::config::DEFAULT_STATE_DIR;
use crate::identity::{self, IdentityError};

/// What `enrol` needs.
#[derive(Debug, Clone)]
pub struct Request {
    /// `host:port` of the control plane's agent listener.
    pub server: String,
    /// The one-time token.
    pub token: Token,
    /// SHA-256 of the control plane's CA certificate, lowercase hex.
    pub ca_sha256: String,
    /// The configuration file to update.
    pub config: PathBuf,
    /// This agent's version (sent along).
    pub agent_version: String,
}

/// What `enrol` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The agent's name on the control plane.
    pub name: String,
    /// Where the CA was saved.
    pub ca: PathBuf,
    /// Where the certificate was saved.
    pub cert: PathBuf,
    /// Where the key was saved.
    pub key: PathBuf,
}

/// Enrolment failed; nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum EnrolError {
    /// The arguments are unusable.
    #[error("{0}")]
    Arguments(String),
    /// The control plane couldn't be reached or its certificate wasn't trusted.
    #[error("cannot connect to {server}: {message}")]
    Connect {
        /// The address.
        server: String,
        /// Why.
        message: String,
    },
    /// The control plane refused (e.g. invalid or expired token).
    #[error("the control plane refused: {0}")]
    Refused(String),
    /// The exchange broke the protocol.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The key, request or files couldn't be made.
    #[error(transparent)]
    Identity(#[from] IdentityError),
    /// The configuration couldn't be read or updated.
    #[error("{0}")]
    Config(String),
}

/// Trusts a server only through the CA with a given fingerprint, which the server must
/// send in its chain.
#[derive(Debug)]
struct PinnedCa {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCa {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest = |c: &CertificateDer<'_>| {
            identity::hex(ring::digest::digest(&ring::digest::SHA256, c.as_ref()).as_ref())
        };
        let ca = intermediates.iter().find(|c| digest(c) == self.fingerprint).ok_or_else(|| {
            rustls::Error::General("the control plane's CA doesn't match --ca-sha256".into())
        })?;
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.clone().into_owned())?;
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), self.provider.clone())
            .build()
            .map_err(|e| rustls::Error::General(e.to_string()))?;
        verifier.verify_server_cert(end_entity, &[], server_name, ocsp, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Where enrolment puts things, read from the configuration file if it exists.
struct Places {
    text: Option<String>,
    ca: PathBuf,
    cert: PathBuf,
    key: PathBuf,
}

fn places(config: &Path) -> Result<Places, EnrolError> {
    let text = match std::fs::read_to_string(config) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(EnrolError::Config(format!("cannot read {}: {e}", config.display()))),
    };
    let state_dir = match &text {
        Some(t) => {
            let doc: toml_edit::DocumentMut = t.parse().map_err(|e| {
                EnrolError::Config(format!("invalid configuration in {}: {e}", config.display()))
            })?;
            doc.get("state_dir")
                .and_then(|v| v.as_str())
                .map_or_else(|| PathBuf::from(DEFAULT_STATE_DIR), PathBuf::from)
        }
        None => PathBuf::from(DEFAULT_STATE_DIR),
    };
    let config_dir = config.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    Ok(Places {
        text,
        ca: config_dir.join("ca.pem"),
        cert: state_dir.join("agent.pem"),
        key: state_dir.join("agent.key"),
    })
}

/// The configuration text with `[server]` pointing at the enrolled control plane and
/// files; every other setting and comment is kept.
///
/// # Errors
/// A message if the existing text isn't valid TOML.
pub fn updated_config(
    existing: Option<&str>,
    server: &str,
    name: &str,
    ca: &Path,
    cert: &Path,
    key: &Path,
) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut =
        existing.unwrap_or("").parse().map_err(|e| format!("invalid configuration: {e}"))?;
    if !doc.contains_table("server") {
        doc["server"] = toml_edit::table();
    }
    let s = &mut doc["server"];
    s["address"] = toml_edit::value(server);
    s["name"] = toml_edit::value(name);
    s["ca"] = toml_edit::value(ca.display().to_string());
    s["cert"] = toml_edit::value(cert.display().to_string());
    s["key"] = toml_edit::value(key.display().to_string());
    Ok(doc.to_string())
}

async fn exchange(
    request: &Request,
    host: &str,
    csr: halite_deploy_proto::Pem,
) -> Result<(String, String, String), EnrolError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| EnrolError::Protocol(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCa {
            fingerprint: request.ca_sha256.clone(),
            provider,
        }))
        .with_no_client_auth();
    let connect_err = |message: String| EnrolError::Connect { server: request.server.clone(), message };
    let name = ServerName::try_from(host.to_owned()).map_err(|e| connect_err(e.to_string()))?;
    let connect = async {
        let tcp = TcpStream::connect(&request.server).await?;
        TlsConnector::from(Arc::new(config)).connect(name, tcp).await
    };
    let mut tls = timeout(Duration::from_secs(10), connect)
        .await
        .map_err(|_| connect_err("timed out".into()))?
        .map_err(|e| connect_err(e.to_string()))?;
    let version = request.agent_version.parse().unwrap_or_else(|_| "unknown".parse().expect("valid label"));
    let frame = encode(&AgentMessage::Enrol { token: request.token.clone(), csr, agent_version: version })
        .map_err(|e| EnrolError::Protocol(e.to_string()))?;
    tls.write_all(&frame).await.map_err(|e| EnrolError::Protocol(e.to_string()))?;
    tls.flush().await.map_err(|e| EnrolError::Protocol(e.to_string()))?;
    let mut decoder = FrameDecoder::new();
    let mut buf = vec![0u8; 16 * 1024];
    let reply = timeout(Duration::from_secs(30), async {
        loop {
            if let Some(f) = decoder.next_frame().map_err(|e| EnrolError::Protocol(e.to_string()))? {
                return decode::<ServerMessage>(&f).map_err(|e| EnrolError::Protocol(e.to_string()));
            }
            let n = tls.read(&mut buf).await.map_err(|e| EnrolError::Protocol(e.to_string()))?;
            if n == 0 {
                return Err(EnrolError::Protocol("the control plane closed the connection".into()));
            }
            decoder.push(&buf[..n]).map_err(|e| EnrolError::Protocol(e.to_string()))?;
        }
    })
    .await
    .map_err(|_| EnrolError::Protocol("no answer within 30 s".into()))??;
    match reply {
        ServerMessage::Enrolled { name, certificate, ca } => {
            Ok((name.to_string(), certificate.into(), ca.into()))
        }
        ServerMessage::Refused { reason } => Err(EnrolError::Refused(reason.to_string())),
        other => Err(EnrolError::Protocol(format!("unexpected answer: {other:?}"))),
    }
}

/// Enrols this server. Nothing is written unless the control plane enrolled it.
///
/// # Errors
/// [`EnrolError`] saying what failed.
pub async fn enrol(request: &Request) -> Result<Report, EnrolError> {
    let fingerprint = request.ca_sha256.to_lowercase();
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EnrolError::Arguments(
            "--ca-sha256 must be 64 hex digits (copy it from `halite-deploy agent add`)".into(),
        ));
    }
    let request = Request { ca_sha256: fingerprint, ..request.clone() };
    let host = request
        .server
        .rsplit_once(':')
        .filter(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok())
        .map(|(h, _)| h.to_owned())
        .ok_or_else(|| EnrolError::Arguments("--server must be host:port".into()))?;
    let places = places(&request.config)?;
    let (key, csr) = identity::new_key_and_csr()?;

    let (name, certificate, ca) = exchange(&request, &host, csr).await?;
    if identity::fingerprint(&ca).as_deref() != Some(request.ca_sha256.as_str()) {
        return Err(EnrolError::Protocol("the CA sent back isn't the pinned one".into()));
    }
    let config_text =
        updated_config(places.text.as_deref(), &request.server, &host, &places.ca, &places.cert, &places.key)
            .map_err(EnrolError::Config)?;

    std::fs::create_dir_all(places.cert.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|source| IdentityError::Write { path: places.cert.clone(), source })?;
    identity::write_file(&places.ca, &ca, 0o640, identity::dir_owner(&places.ca).map(|(_, g)| (0, g)))?;
    identity::save_identity(&places.key, &places.cert, &key, &certificate)?;
    let owner = identity::dir_owner(&request.config).map(|(_, g)| (0, g));
    identity::write_file(&request.config, &config_text, 0o640, owner)?;
    Ok(Report { name, ca: places.ca, cert: places.cert, key: places.key })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_section_is_set_and_everything_else_kept() {
        let existing = "# my agent\nstate_dir = \"/var/lib/halite-agent\"\n\n[server]\n# where to connect\naddress = \"halite.example.net:7443\"\nname = \"old\"\n\n[[project]]\nname = \"vclubroom\" # production\ndriver = \"script\"\nscript = \"/x\"\n";
        let out = updated_config(
            Some(existing),
            "halite.real.net:7443",
            "halite.real.net",
            Path::new("/etc/halite-agent/ca.pem"),
            Path::new("/var/lib/halite-agent/agent.pem"),
            Path::new("/var/lib/halite-agent/agent.key"),
        )
        .unwrap();
        for kept in ["# my agent", "# where to connect", "name = \"vclubroom\" # production", "[[project]]"] {
            assert!(out.contains(kept), "{kept} kept in:\n{out}");
        }
        assert!(out.contains("address = \"halite.real.net:7443\"") && !out.contains("halite.example.net"));
        assert!(out.contains("key = \"/var/lib/halite-agent/agent.key\""));
        let parsed = crate::config::Config::parse(&out).unwrap();
        assert_eq!(parsed.server.name, "halite.real.net");
        assert_eq!(parsed.projects.len(), 1);
    }

    #[test]
    fn a_missing_configuration_gets_a_server_section() {
        let out =
            updated_config(None, "h:1", "h", Path::new("/c"), Path::new("/a"), Path::new("/k")).unwrap();
        assert!(crate::config::Config::parse(&out).is_ok(), "{out}");
    }
}
