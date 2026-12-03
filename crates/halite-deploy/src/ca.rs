//! The control plane's own certificate authority, used only for the agent connection:
//! it signs the agent listener's server certificate and every agent's client
//! certificate. Agents pin this CA, so no public CA is involved or trusted.
//!
//! Files in `<data_dir>/ca/` (directory 0700, keys 0600):
//! - `ca.key`, `ca.pem`: the CA (P-256, valid 10 years), created on first use;
//! - `server.key`, `server.pem`: the agent listener's certificate (valid 1 year),
//!   re-issued when it's within 30 days of expiry or its name changed.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, PKCS_ED25519,
    SerialNumber,
};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};

/// How long agent certificates are valid. Agents renew at two-thirds of this.
pub const AGENT_CERT_LIFETIME: Duration = Duration::from_hours(90 * 24);
const CA_LIFETIME: Duration = Duration::from_hours(10 * 365 * 24);
const SERVER_CERT_LIFETIME: Duration = Duration::from_hours(365 * 24);
const SERVER_RENEW_BEFORE: Duration = Duration::from_hours(30 * 24);
/// Certificates start a little in the past, to tolerate clocks that are slightly off.
const BACKDATE: Duration = Duration::from_mins(5);

/// Something went wrong with the CA.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    /// A file couldn't be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// rcgen refused a key, certificate or request.
    #[error("certificate error: {0}")]
    Cert(#[from] rcgen::Error),
    /// The request uses a key type agents shouldn't use.
    #[error("unsupported key type in the certificate request (use ECDSA P-256 or Ed25519)")]
    KeyType,
}

/// A certificate this CA issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The certificate (PEM).
    pub pem: String,
    /// SHA-256 of its DER encoding, lowercase hex.
    pub fingerprint: String,
    /// Its serial number, lowercase hex.
    pub serial: String,
    /// When it expires (Unix seconds).
    pub not_after: u64,
}

/// The CA, loaded and ready to sign.
pub struct Ca {
    issuer: Issuer<'static, KeyPair>,
    /// The CA certificate (PEM).
    pub cert_pem: String,
    /// SHA-256 of the CA certificate's DER, lowercase hex: what agents pin at enrolment.
    pub fingerprint: String,
    /// The agent listener's certificate chain (server certificate, then the CA) in PEM.
    pub server_chain_pem: String,
    /// The agent listener's private key (PEM).
    pub server_key_pem: String,
}

impl std::fmt::Debug for Ca {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ca").field("fingerprint", &self.fingerprint).finish_non_exhaustive()
    }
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

/// SHA-256 of `bytes`, lowercase hex.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(digest(&SHA256, bytes).as_ref())
}

/// Seconds since 1970.
#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Random bytes from the operating system.
///
/// # Panics
/// If the system random source fails (nothing secure can be done then).
#[must_use]
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    SystemRandom::new().fill(&mut buf).expect("the system random source works");
    buf
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> CaError {
    let path = path.to_owned();
    move |source| CaError::Io { path: path.clone(), source }
}

fn write_private(path: &Path, text: &str) -> Result<(), CaError> {
    let tmp = path.with_extension("tmp");
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io(&tmp))?;
    f.write_all(text.as_bytes()).map_err(io(&tmp))?;
    f.sync_all().map_err(io(&tmp))?;
    fs::rename(&tmp, path).map_err(io(path))
}

fn validity(params: &mut CertificateParams, lifetime: Duration) {
    let now = SystemTime::now();
    params.not_before = (now - BACKDATE).into();
    params.not_after = (now + lifetime).into();
}

fn serial() -> (SerialNumber, String) {
    let mut bytes = random_bytes::<16>();
    bytes[0] &= 0x7f; // keep it positive
    (SerialNumber::from_slice(&bytes), hex(&bytes))
}

fn der_of(pem: &str) -> Result<Vec<u8>, CaError> {
    let parsed = rustls_pem(pem).ok_or(CaError::Cert(rcgen::Error::CouldNotParseCertificate))?;
    Ok(parsed)
}

/// The DER bytes of the first certificate in PEM text.
fn rustls_pem(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE-----"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    base64_decode(&body)
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        if c == b'=' {
            break;
        }
        let v = u32::try_from(ALPHABET.iter().position(|&a| a == c)?).ok()?;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// The expiry of a certificate in PEM (Unix seconds), via x509-parser.
fn not_after_of(pem: &str) -> Option<u64> {
    let der = rustls_pem(pem)?;
    let (_, cert) = x509_parser::parse_x509_certificate(&der).ok()?;
    u64::try_from(cert.validity().not_after.timestamp()).ok()
}

/// The DNS names a certificate in PEM is valid for.
fn dns_names_of(pem: &str) -> Vec<String> {
    let Some(der) = rustls_pem(pem) else { return Vec::new() };
    let Ok((_, cert)) = x509_parser::parse_x509_certificate(&der) else { return Vec::new() };
    let Ok(Some(san)) = cert.subject_alternative_name() else { return Vec::new() };
    san.value
        .general_names
        .iter()
        .filter_map(|n| match n {
            x509_parser::extensions::GeneralName::DNSName(d) => Some((*d).to_owned()),
            _ => None,
        })
        .collect()
}

impl Ca {
    /// Loads the CA from `<data_dir>/ca`, creating it on first use, and makes sure the
    /// agent listener's certificate is valid for `server_name` for at least 30 more days.
    ///
    /// # Errors
    /// [`CaError`] if files can't be read or written, or certificates can't be made.
    pub fn load_or_create(data_dir: &Path, server_name: &str) -> Result<Self, CaError> {
        Self::load_or_create_for(data_dir, &[server_name.to_owned()])
    }

    /// Like [`Ca::load_or_create`], with every name the listener's certificate carries
    /// (the agents' address first, then aliases); a certificate with other names is
    /// replaced.
    ///
    /// # Errors
    /// [`CaError`] if files can't be read or written, or certificates can't be made.
    pub fn load_or_create_for(data_dir: &Path, names: &[String]) -> Result<Self, CaError> {
        let server_name = names.first().map_or("", String::as_str);
        let dir = data_dir.join("ca");
        DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(io(&dir))?;
        let (key_path, cert_path) = (dir.join("ca.key"), dir.join("ca.pem"));
        if !key_path.exists() {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
            let mut params = CertificateParams::default();
            let mut dn = DistinguishedName::new();
            dn.push(DnType::CommonName, format!("Halite Deploy agents CA {}", hex(&random_bytes::<4>())));
            params.distinguished_name = dn;
            params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
            params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
            validity(&mut params, CA_LIFETIME);
            params.serial_number = Some(serial().0);
            let cert = params.self_signed(&key)?;
            write_private(&key_path, &key.serialize_pem())?;
            write_private(&cert_path, &cert.pem())?;
        }
        let key = KeyPair::from_pem(&fs::read_to_string(&key_path).map_err(io(&key_path))?)?;
        let cert_pem = fs::read_to_string(&cert_path).map_err(io(&cert_path))?;
        let issuer = Issuer::from_ca_cert_pem(&cert_pem, key)?;
        let fingerprint = sha256_hex(&der_of(&cert_pem)?);

        let (skey_path, scert_path) = (dir.join("server.key"), dir.join("server.pem"));
        let current = fs::read_to_string(&scert_path).ok();
        let fresh = current.as_deref().is_some_and(|pem| {
            let renew_after = unix_now() + SERVER_RENEW_BEFORE.as_secs();
            not_after_of(pem).is_some_and(|t| t > renew_after) && dns_names_of(pem) == names
        });
        if !fresh || !skey_path.exists() {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
            let mut params = CertificateParams::new(names.to_vec())?;
            let mut dn = DistinguishedName::new();
            dn.push(DnType::CommonName, server_name);
            params.distinguished_name = dn;
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            validity(&mut params, SERVER_CERT_LIFETIME);
            params.serial_number = Some(serial().0);
            let cert = params.signed_by(&key, &issuer)?;
            write_private(&skey_path, &key.serialize_pem())?;
            write_private(&scert_path, &cert.pem())?;
        }
        let server_pem = fs::read_to_string(&scert_path).map_err(io(&scert_path))?;
        let server_key_pem = fs::read_to_string(&skey_path).map_err(io(&skey_path))?;
        Ok(Self {
            issuer,
            server_chain_pem: format!("{server_pem}{cert_pem}"),
            cert_pem,
            fingerprint,
            server_key_pem,
        })
    }

    /// When the CA certificate expires (Unix seconds).
    #[must_use]
    pub fn expires_at(&self) -> Option<u64> {
        not_after_of(&self.cert_pem)
    }

    /// Signs an agent certificate for the key in `csr_pem` (whose own signature is
    /// checked). Only the public key is taken from the request; name, usage and
    /// validity are set here: client authentication only, valid 90 days.
    ///
    /// # Errors
    /// [`CaError`] if the request is invalid or uses an unsupported key type.
    pub fn sign_agent(&self, csr_pem: &str, agent_name: &str) -> Result<Issued, CaError> {
        let csr = CertificateSigningRequestParams::from_pem(csr_pem)?;
        let alg = csr.public_key.algorithm();
        if alg != &PKCS_ECDSA_P256_SHA256 && alg != &PKCS_ED25519 {
            return Err(CaError::KeyType);
        }
        let mut params = CertificateParams::default();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, format!("halite-agent {agent_name}"));
        params.distinguished_name = dn;
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        validity(&mut params, AGENT_CERT_LIFETIME);
        let (serial_number, serial) = serial();
        params.serial_number = Some(serial_number);
        let cert = params.signed_by(&csr.public_key, &self.issuer)?;
        let pem = cert.pem();
        Ok(Issued {
            fingerprint: sha256_hex(cert.der()),
            serial,
            not_after: unix_now() + AGENT_CERT_LIFETIME.as_secs(),
            pem,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn csr(alg: &'static rcgen::SignatureAlgorithm) -> String {
        let key = KeyPair::generate_for(alg).unwrap();
        CertificateParams::new(vec!["ignored.example".into()])
            .unwrap()
            .serialize_request(&key)
            .unwrap()
            .pem()
            .unwrap()
    }

    #[test]
    fn the_ca_reports_its_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let ca = Ca::load_or_create(dir.path(), "halite.test").unwrap();
        let years = (ca.expires_at().unwrap() - unix_now()) / (365 * 86_400);
        assert!((9..=10).contains(&years), "about 10 years: {years}");
    }

    #[test]
    fn creates_once_and_reloads_the_same_ca() {
        let dir = tempfile::tempdir().unwrap();
        let ca = Ca::load_or_create(dir.path(), "halite.test").unwrap();
        assert_eq!(ca.fingerprint.len(), 64);
        for f in ["ca.key", "ca.pem", "server.key", "server.pem"] {
            let mode = fs::metadata(dir.path().join("ca").join(f)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{f}");
        }
        assert_eq!(fs::metadata(dir.path().join("ca")).unwrap().permissions().mode() & 0o777, 0o700);
        let again = Ca::load_or_create(dir.path(), "halite.test").unwrap();
        assert_eq!(again.fingerprint, ca.fingerprint);
        assert_eq!(again.server_chain_pem, ca.server_chain_pem, "a valid server certificate is kept");
        let renamed = Ca::load_or_create(dir.path(), "other.test").unwrap();
        assert_eq!(renamed.fingerprint, ca.fingerprint, "same CA");
        assert_ne!(renamed.server_chain_pem, ca.server_chain_pem, "new server certificate for the new name");
        assert_eq!(dns_names_of(&renamed.server_chain_pem), ["other.test"]);
        let der = rustls_pem(&renamed.server_chain_pem).unwrap();
        let (_, cert) = x509_parser::parse_x509_certificate(&der).unwrap();
        assert_eq!(cert.subject().to_string(), "CN=other.test");

        let names = ["new.test".to_owned(), "other.test".to_owned()];
        let moving = Ca::load_or_create_for(dir.path(), &names).unwrap();
        assert_eq!(moving.fingerprint, ca.fingerprint, "agents keep their pinned CA");
        assert_eq!(dns_names_of(&moving.server_chain_pem), names, "the new name and the old one");
        let kept = Ca::load_or_create_for(dir.path(), &names).unwrap();
        assert_eq!(kept.server_chain_pem, moving.server_chain_pem);
    }

    #[test]
    fn signs_agent_keys_with_its_own_terms() {
        let dir = tempfile::tempdir().unwrap();
        let ca = Ca::load_or_create(dir.path(), "halite.test").unwrap();
        let issued = ca.sign_agent(&csr(&PKCS_ECDSA_P256_SHA256), "vclubroom-prod").unwrap();
        assert_eq!(issued.fingerprint.len(), 64);
        assert_eq!(issued.serial.len(), 32);
        let der = rustls_pem(&issued.pem).unwrap();
        let (_, cert) = x509_parser::parse_x509_certificate(&der).unwrap();
        assert!(cert.subject().to_string().contains("halite-agent vclubroom-prod"));
        assert!(dns_names_of(&issued.pem).is_empty(), "the request's names are ignored");
        let eku = cert.extended_key_usage().unwrap().unwrap().value;
        assert!(eku.client_auth && !eku.server_auth);
        let days = (cert.validity().not_after.timestamp() - cert.validity().not_before.timestamp()) / 86_400;
        assert_eq!(days, 90);
        assert!(ca.sign_agent(&csr(&PKCS_ED25519), "x").is_ok());
    }

    #[test]
    fn rejects_bad_requests() {
        let dir = tempfile::tempdir().unwrap();
        let ca = Ca::load_or_create(dir.path(), "halite.test").unwrap();
        assert!(
            ca.sign_agent(
                "-----BEGIN CERTIFICATE REQUEST-----\nAAAA\n-----END CERTIFICATE REQUEST-----\n",
                "x"
            )
            .is_err()
        );
        // A request whose signature doesn't match its content (tampered) is refused.
        let good = csr(&PKCS_ECDSA_P256_SHA256);
        let mut lines: Vec<String> = good.lines().map(str::to_owned).collect();
        let mid = lines.len() / 2;
        let flipped: String = lines[mid]
            .chars()
            .map(|c| {
                if c == 'A' {
                    'B'
                } else if c == 'B' {
                    'A'
                } else {
                    c
                }
            })
            .collect();
        lines[mid] = flipped;
        assert!(ca.sign_agent(&lines.join("\n"), "x").is_err());
    }

    #[test]
    fn helpers() {
        assert_eq!(hex(&[0, 255, 16]), "00ff10");
        assert_eq!(sha256_hex(b"").len(), 64);
        assert_eq!(base64_decode("aGFsaXRl").unwrap(), b"halite");
        assert_ne!(random_bytes::<16>(), random_bytes::<16>());
    }
}
