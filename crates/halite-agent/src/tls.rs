//! TLS client setup: TLS 1.3 only, the control plane's CA pinned, this agent's
//! certificate presented (mutual TLS), ring as the crypto provider.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

use crate::config::ServerConfig;

/// TLS couldn't be set up from the configured files.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// A PEM file couldn't be read or held nothing usable.
    #[error("cannot load the {what} from {path}: {message}")]
    Load {
        /// Which file it was (CA certificate, agent certificate, agent key).
        what: &'static str,
        /// The file.
        path: PathBuf,
        /// Why.
        message: String,
    },
    /// `server.name` isn't a valid DNS name or IP address.
    #[error("invalid server name {0:?}")]
    Name(String),
    /// rustls refused the certificates or key.
    #[error("TLS setup failed: {0}")]
    Rustls(#[from] rustls::Error),
}

/// Everything needed to open a connection.
#[derive(Clone)]
pub struct Tls {
    /// Performs the handshakes.
    pub connector: TlsConnector,
    /// The name the control plane's certificate must carry.
    pub server_name: ServerName<'static>,
}

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tls").field("server_name", &self.server_name).finish_non_exhaustive()
    }
}

fn load_err(what: &'static str, path: &Path) -> impl Fn(rustls::pki_types::pem::Error) -> TlsError {
    let path = path.to_owned();
    move |e| TlsError::Load { what, path: path.clone(), message: e.to_string() }
}

fn certificates(what: &'static str, path: &Path) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let certs = CertificateDer::pem_file_iter(path)
        .map_err(load_err(what, path))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(load_err(what, path))?;
    if certs.is_empty() {
        return Err(TlsError::Load { what, path: path.to_owned(), message: "no certificate found".into() });
    }
    Ok(certs)
}

/// Builds the TLS client from the configured CA, certificate and key.
///
/// # Errors
/// [`TlsError`] naming the file or setting at fault.
pub fn build(server: &ServerConfig) -> Result<Tls, TlsError> {
    build_with(server, None)
}

/// Like [`build`], but with the agent's certificate and key given as PEM text instead of
/// read from the configured files (a renewed identity that couldn't be saved).
///
/// # Errors
/// [`TlsError`] naming the file or setting at fault.
pub fn build_with(server: &ServerConfig, identity: Option<&(String, String)>) -> Result<Tls, TlsError> {
    let mut roots = RootCertStore::empty();
    for ca in certificates("CA certificate", &server.ca)? {
        roots.add(ca)?;
    }
    let (chain, key) = match identity {
        Some((cert_pem, key_pem)) => {
            let chain = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(load_err("agent certificate", &server.cert))?;
            let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
                .map_err(load_err("agent key", &server.key))?;
            (chain, key)
        }
        None => (
            certificates("agent certificate", &server.cert)?,
            PrivateKeyDer::from_pem_file(&server.key).map_err(load_err("agent key", &server.key))?,
        ),
    };

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key)?;
    let server_name =
        ServerName::try_from(server.name.clone()).map_err(|_| TlsError::Name(server.name.clone()))?;
    Ok(Tls { connector: TlsConnector::from(Arc::new(config)), server_name })
}
