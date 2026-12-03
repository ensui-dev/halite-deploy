//! The agent's identity: its key and certificate, and the control plane's CA.
//!
//! - Keys are ECDSA P-256, generated here; only a certificate request leaves the
//!   server, never the key.
//! - The key and certificate live in the agent's state directory (owned by the agent's
//!   user), so the running agent can replace them when it renews. The CA lives next to
//!   the configuration, root-owned and only readable by the agent, so a compromised
//!   agent process can't change which control plane it trusts.
//! - Files are replaced atomically (temporary file, flush, rename). When run as root
//!   (enrolment), new files take the owner of their directory.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use halite_deploy_proto::Pem;
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use ring::digest::{SHA256, digest};

/// The part of a certificate's lifetime after which it's renewed (two-thirds).
pub const RENEW_AT: f64 = 2.0 / 3.0;

/// An identity operation failed.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// Key or request generation failed.
    #[error("cannot create a key or certificate request: {0}")]
    Generate(#[from] rcgen::Error),
    /// A certificate couldn't be parsed.
    #[error("cannot read the certificate: {0}")]
    Parse(String),
    /// A file couldn't be written.
    #[error("cannot write {path}: {source}")]
    Write {
        /// The file.
        path: std::path::PathBuf,
        /// Why.
        source: std::io::Error,
    },
}

/// A fresh key and a certificate request for it.
///
/// # Errors
/// [`IdentityError::Generate`] if generation fails.
pub fn new_key_and_csr() -> Result<(KeyPair, Pem), IdentityError> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let csr = CertificateParams::default().serialize_request(&key)?.pem()?;
    let csr =
        csr.parse().map_err(|e: halite_deploy_proto::InvalidValue| IdentityError::Parse(e.to_string()))?;
    Ok((key, csr))
}

/// SHA-256 of the first certificate in PEM text, lowercase hex.
#[must_use]
pub fn fingerprint(pem: &str) -> Option<String> {
    let der = first_der(pem)?;
    Some(hex(digest(&SHA256, &der).as_ref()))
}

/// Lowercase hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn first_der(pem: &str) -> Option<Vec<u8>> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    CertificateDer::pem_slice_iter(pem.as_bytes()).next()?.ok().map(|c| c.as_ref().to_vec())
}

/// The validity period of a certificate in PEM, as Unix seconds.
///
/// # Errors
/// [`IdentityError::Parse`] if it isn't a certificate.
pub fn validity(pem: &str) -> Result<(i64, i64), IdentityError> {
    let der = first_der(pem).ok_or_else(|| IdentityError::Parse("no certificate in the file".into()))?;
    let (_, cert) =
        x509_parser::parse_x509_certificate(&der).map_err(|e| IdentityError::Parse(e.to_string()))?;
    Ok((cert.validity().not_before.timestamp(), cert.validity().not_after.timestamp()))
}

/// Whether the certificate has passed `renew_at` (a fraction, e.g. [`RENEW_AT`]) of its lifetime.
///
/// # Errors
/// [`IdentityError::Parse`] if it isn't a certificate.
pub fn renewal_due(pem: &str, renew_at: f64, now: SystemTime) -> Result<bool, IdentityError> {
    let (start, end) = validity(pem)?;
    let now = i64::try_from(now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())).unwrap_or(i64::MAX);
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let threshold = start + ((end - start) as f64 * renew_at) as i64;
    Ok(now >= threshold)
}

/// Writes `text` to `path` atomically with `mode`; when running as root, the file takes
/// `owner` (user and group IDs), normally its directory's.
///
/// # Errors
/// [`IdentityError::Write`].
pub fn write_file(
    path: &Path,
    text: &str,
    mode: u32,
    owner: Option<(u32, u32)>,
) -> Result<(), IdentityError> {
    let err = |p: &Path| {
        let p = p.to_owned();
        move |source| IdentityError::Write { path: p.clone(), source }
    };
    let tmp = path.with_extension("tmp");
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp)
        .map_err(err(&tmp))?;
    f.write_all(text.as_bytes()).map_err(err(&tmp))?;
    f.sync_all().map_err(err(&tmp))?;
    if let Some((uid, gid)) = owner
        && rustix::process::geteuid().is_root()
    {
        std::os::unix::fs::chown(&tmp, Some(uid), Some(gid)).map_err(err(&tmp))?;
    }
    fs::rename(&tmp, path).map_err(err(path))
}

/// The owner (user, group) of the directory a file goes in.
#[must_use]
pub fn dir_owner(path: &Path) -> Option<(u32, u32)> {
    let meta = fs::metadata(path.parent()?).ok()?;
    Some((meta.uid(), meta.gid()))
}

/// Saves a key and certificate (each 0600, owned like their directory).
///
/// # Errors
/// [`IdentityError::Write`].
pub fn save_identity(
    key_path: &Path,
    cert_path: &Path,
    key: &KeyPair,
    cert_pem: &str,
) -> Result<(), IdentityError> {
    write_file(key_path, &key.serialize_pem(), 0o600, dir_owner(key_path))?;
    write_file(cert_path, cert_pem, 0o600, dir_owner(cert_path))
}

/// Whether the agent can write files in the directory of `path` (checked before
/// renewing: a renewed certificate that can't be saved would lock the agent out).
#[must_use]
pub fn can_write_next_to(path: &Path) -> bool {
    let probe = path.with_extension("probe");
    let ok = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&probe).is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn cert_valid_for(days: u64) -> String {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        let now = SystemTime::now();
        params.not_before = now.into();
        params.not_after = (now + Duration::from_hours(days * 24)).into();
        params.self_signed(&key).unwrap().pem()
    }

    #[test]
    fn renewal_is_due_after_two_thirds_of_the_lifetime() {
        let pem = cert_valid_for(90);
        let now = SystemTime::now();
        assert!(!renewal_due(&pem, RENEW_AT, now).unwrap());
        assert!(!renewal_due(&pem, RENEW_AT, now + Duration::from_hours(59 * 24)).unwrap());
        assert!(renewal_due(&pem, RENEW_AT, now + Duration::from_hours(61 * 24)).unwrap());
        assert!(renewal_due(&pem, 0.0, now).unwrap(), "a zero threshold means renew now");
        assert!(validity("not a cert").is_err());
    }

    #[test]
    fn keys_and_requests_are_fresh_p256() {
        let (k1, csr) = new_key_and_csr().unwrap();
        let (k2, _) = new_key_and_csr().unwrap();
        assert_ne!(k1.serialize_pem(), k2.serialize_pem());
        assert!(csr.as_str().contains("BEGIN CERTIFICATE REQUEST"));
        assert_eq!(k1.algorithm(), &PKCS_ECDSA_P256_SHA256);
    }

    #[test]
    fn identity_files_are_private_and_replaced_atomically() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (key, _) = new_key_and_csr().unwrap();
        let (kp, cp) = (dir.path().join("agent.key"), dir.path().join("agent.pem"));
        save_identity(&kp, &cp, &key, &cert_valid_for(1)).unwrap();
        for p in [&kp, &cp] {
            assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(!dir.path().join("agent.tmp").exists());
        assert!(can_write_next_to(&kp));
        assert!(fingerprint(&fs::read_to_string(&cp).unwrap()).is_some_and(|f| f.len() == 64));
    }
}
