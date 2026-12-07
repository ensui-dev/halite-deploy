//! The control plane's configuration file (`/etc/halite-deploy/config.toml` by default).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Default location of the configuration file.
pub const DEFAULT_PATH: &str = "/etc/halite-deploy/config.toml";

/// The whole configuration file. Unknown keys are rejected.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the internal CA and `secret.key` live. Default `/var/lib/halite-deploy`.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// The PostgreSQL database. Default `postgres:///halite_deploy?host=/run/postgresql`:
    /// the local server's Unix socket with peer authentication (the service's user is the
    /// database role, no password).
    #[serde(default = "default_database_url")]
    pub database_url: String,
    /// The web dashboard.
    pub web: WebConfig,
    /// The listener hosts connect to (`[agents]` until 0.7, read until the next release).
    #[serde(alias = "agents")]
    pub hosts: HostsConfig,
    /// Signing in through Halite ID (optional; without it, only local accounts).
    #[serde(default)]
    pub halite_id: Option<HaliteIdConfig>,
}

/// Signing in through Halite ID. The dashboard's redirect URI is
/// `<web.public_url>/auth/callback`; register it at Halite ID with
/// `halite-id client add halite-deploy --name "Halite Deploy" --redirect … --first-party`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HaliteIdConfig {
    /// Halite ID's address, e.g. `https://halite-id.ensui.dev`.
    pub issuer: String,
    /// This dashboard's client ID at Halite ID (default `halite-deploy`).
    #[serde(default = "default_client_id")]
    pub client_id: String,
    /// A file holding the client secret (readable only by the service's user).
    pub client_secret_file: PathBuf,
    /// The one local account that still signs in with its own password and authenticator
    /// (for when Halite ID is down). Every other account signs in through Halite ID.
    pub local_admin: String,
}

/// The database the installer sets up: the local server's socket, peer authentication.
pub const DEFAULT_DATABASE_URL: &str = "postgres:///halite_deploy?host=/run/postgresql";

fn default_database_url() -> String {
    DEFAULT_DATABASE_URL.to_owned()
}

fn default_client_id() -> String {
    "halite-deploy".to_owned()
}

impl HaliteIdConfig {
    /// Reads the client secret from its file (trimmed).
    ///
    /// # Errors
    /// What's wrong with the file.
    pub fn client_secret(&self) -> Result<String, String> {
        let text = std::fs::read_to_string(&self.client_secret_file)
            .map_err(|e| format!("cannot read {}: {e}", self.client_secret_file.display()))?;
        let secret = text.trim().to_owned();
        if secret.is_empty() {
            return Err(format!("{} is empty", self.client_secret_file.display()));
        }
        Ok(secret)
    }
}

/// The host listener (mutual TLS).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostsConfig {
    /// Address to listen on, e.g. `[::]:7443` (IPv4 and IPv6) (firewall it to the hosts' addresses).
    pub listen: SocketAddr,
    /// `host:port` hosts connect to; the host goes into the listener's certificate and
    /// into the enrolment command.
    pub address: String,
    /// Other host names the listener's certificate also carries, e.g. the old address
    /// while hosts move to a new one (each host keeps its pinned CA and certificate).
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl HostsConfig {
    /// The host part of [`HostsConfig::address`]: the name on the listener's certificate.
    #[must_use]
    pub fn server_name(&self) -> &str {
        self.address.rsplit_once(':').map_or(self.address.as_str(), |(host, _)| host)
    }

    /// Every name on the listener's certificate: [`HostsConfig::server_name`], then the
    /// aliases.
    #[must_use]
    pub fn cert_names(&self) -> Vec<String> {
        let mut names = vec![self.server_name().to_owned()];
        names.extend(self.aliases.iter().filter(|a| a.as_str() != self.server_name()).cloned());
        names
    }
}

/// A DNS name fit for a certificate: labels of letters, digits and dashes, 1–253 chars.
fn is_host_name(name: &str) -> bool {
    (1..=253).contains(&name.len())
        && name.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("/var/lib/halite-deploy")
}

/// The web dashboard's listener.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
    /// Address to listen on; normally loopback, published through the Cloudflare Tunnel.
    pub listen: SocketAddr,
    /// The dashboard's public address (e.g. `https://halite.example.net`), used for links,
    /// the Origin check and whether to send HSTS.
    pub public_url: String,
    /// Header with the client's real address, set by a trusted proxy in front (e.g.
    /// `CF-Connecting-IP` behind Cloudflare). Unset: the connection's address is used.
    #[serde(default)]
    pub client_ip_header: Option<String>,
    /// A file holding the secret the web frontend (the Next.js app on this machine) sends in
    /// `Halite-Frontend-Secret` with the person's session cookie, so the API answers as that
    /// person (readable only by the two services' users; at least 32 characters). Unset: the
    /// API takes only Halite ID access tokens.
    #[serde(default)]
    pub frontend_secret_file: Option<PathBuf>,
}

/// The shortest frontend secret accepted (the web frontend refuses shorter ones too).
pub const FRONTEND_SECRET_MIN: usize = 32;

impl WebConfig {
    /// Reads the frontend secret from its file (trimmed), if one is configured.
    ///
    /// # Errors
    /// What's wrong with the file.
    pub fn frontend_secret(&self) -> Result<Option<String>, String> {
        let Some(path) = &self.frontend_secret_file else { return Ok(None) };
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let secret = text.trim().to_owned();
        if secret.chars().count() < FRONTEND_SECRET_MIN {
            return Err(format!("{} must hold at least {FRONTEND_SECRET_MIN} characters", path.display()));
        }
        Ok(Some(secret))
    }
}

/// The configuration couldn't be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file couldn't be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file isn't valid TOML or doesn't match the settings.
    #[error("invalid configuration in {path}: {message}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// The parser's explanation.
        message: String,
    },
    /// The file parsed, but some settings are unusable.
    #[error("invalid configuration in {path}:\n{}", .problems.iter().map(|p| format!("  - {p}")).collect::<Vec<_>>().join("\n"))]
    Invalid {
        /// The file.
        path: PathBuf,
        /// Every problem found.
        problems: Vec<String>,
    },
}

impl Config {
    /// Reads, parses and validates a configuration file.
    ///
    /// # Errors
    /// [`ConfigError`] naming the file and every problem found.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|source| ConfigError::Read { path: path.to_owned(), source })?;
        let config =
            Self::parse(&text).map_err(|message| ConfigError::Parse { path: path.to_owned(), message })?;
        let problems = config.validate();
        if problems.is_empty() {
            Ok(config)
        } else {
            Err(ConfigError::Invalid { path: path.to_owned(), problems })
        }
    }

    /// Parses configuration text.
    ///
    /// # Errors
    /// The parser's message when the text is invalid.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// Every problem with the settings; empty when usable.
    #[must_use]
    pub fn validate(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Err(e) = halite_db::options(&self.database_url, "halite-deploy") {
            problems.push(e.to_string());
        }
        if !self.data_dir.is_absolute() {
            problems.push(format!("data_dir {} must be an absolute path", self.data_dir.display()));
        }
        let url = &self.web.public_url;
        let https = url.starts_with("https://") && url.len() > "https://".len();
        let local_http = url.starts_with("http://localhost") || url.starts_with("http://127.0.0.1");
        if !(https || local_http) {
            problems
                .push(format!("web.public_url {url:?} must be https:// (or http://localhost for testing)"));
        }
        if url.ends_with('/') {
            problems.push(format!("web.public_url {url:?} must not end with /"));
        }
        if let Some(h) = &self.web.client_ip_header
            && (h.is_empty() || !h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        {
            problems.push(format!("web.client_ip_header {h:?} must be a header name like CF-Connecting-IP"));
        }
        let address = &self.hosts.address;
        let valid_address = address.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty()
                && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                && port.parse::<u16>().is_ok_and(|p| p > 0)
        });
        if !valid_address {
            problems
                .push(format!("hosts.address {address:?} must be host:port (a DNS name or IPv4 address)"));
        }
        if self.hosts.aliases.len() > 4 {
            problems.push("hosts.aliases: at most 4 other names".into());
        }
        for a in self.hosts.aliases.iter().filter(|a| !is_host_name(a)) {
            problems.push(format!("hosts.aliases: {a:?} must be a host name, without a port"));
        }
        if let Some(f) = self.web.frontend_secret_file.as_ref().filter(|f| !f.is_absolute()) {
            problems.push(format!("web.frontend_secret_file {} must be an absolute path", f.display()));
        }
        if let Some(id) = &self.halite_id {
            let i = &id.issuer;
            let ok = (i.starts_with("https://") && i.len() > "https://".len())
                || i.starts_with("http://localhost")
                || i.starts_with("http://127.0.0.1");
            if !ok || i.ends_with('/') {
                problems.push(format!("halite_id.issuer {i:?} must be https:// (or http://localhost for testing), without a trailing /"));
            }
            if id.client_id.is_empty() {
                problems.push("halite_id.client_id must not be empty".to_owned());
            }
            if !id.client_secret_file.is_absolute() {
                problems.push(format!(
                    "halite_id.client_secret_file {} must be an absolute path",
                    id.client_secret_file.display()
                ));
            }
            if id.local_admin.trim().is_empty() {
                problems.push("halite_id.local_admin must name the local admin account".to_owned());
            }
        }
        problems
    }

    /// Whether the dashboard is served over HTTPS (so HSTS is sent).
    #[must_use]
    pub fn https(&self) -> bool {
        self.web.public_url.starts_with("https://")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "[web]\nlisten = \"127.0.0.1:8080\"\npublic_url = \"https://halite.example.net\"\n\
                        [hosts]\nlisten = \"0.0.0.0:7443\"\naddress = \"halite.example.net:7443\"\n";

    #[test]
    fn parses_with_defaults() {
        let c = Config::parse(GOOD).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("/var/lib/halite-deploy"));
        assert_eq!(c.web.listen, "127.0.0.1:8080".parse().unwrap());
        assert!(c.https());
        assert_eq!(c.hosts.server_name(), "halite.example.net");
        assert_eq!(c.validate(), Vec::<String>::new());
    }

    #[test]
    fn aliases_add_names_to_the_listener_certificate() {
        assert_eq!(Config::parse(GOOD).unwrap().hosts.cert_names(), ["halite.example.net"]);
        let with = GOOD.replace(
            "address = \"halite.example.net:7443\"\n",
            "address = \"halite.example.net:7443\"\naliases = [\"old.example.net\", \"halite.example.net\"]\n",
        );
        let c = Config::parse(&with).unwrap();
        assert_eq!(c.hosts.cert_names(), ["halite.example.net", "old.example.net"]);
        assert_eq!(c.validate(), Vec::<String>::new());
        for bad in ["old.example.net:7443", "", "-x.net", "a..b", "*.example.net"] {
            let c = Config::parse(&GOOD.replace(
                "address = \"halite.example.net:7443\"\n",
                &format!("address = \"halite.example.net:7443\"\naliases = [{bad:?}]\n"),
            ))
            .unwrap();
            assert_eq!(c.validate().len(), 1, "{bad}");
        }
    }

    #[test]
    fn reads_the_halite_id_section() {
        let with = format!(
            "{GOOD}[halite_id]\nissuer = \"https://id.example.net\"\nclient_secret_file = \"/etc/halite-deploy/oidc-secret\"\nlocal_admin = \"ensui\"\n"
        );
        let c = Config::parse(&with).unwrap();
        let id = c.halite_id.as_ref().unwrap();
        assert_eq!((id.client_id.as_str(), id.local_admin.as_str()), ("halite-deploy", "ensui"));
        assert_eq!(c.validate(), Vec::<String>::new());
        let bad = with
            .replace("https://id.example.net", "http://id.example.net")
            .replace("/etc/halite-deploy/oidc-secret", "secret");
        let problems = Config::parse(&bad).unwrap().validate().join("\n");
        assert!(
            problems.contains("halite_id.issuer") && problems.contains("client_secret_file"),
            "{problems}"
        );
        assert!(Config::parse(GOOD).unwrap().halite_id.is_none(), "optional");
    }

    #[test]
    fn rejects_bad_settings() {
        assert!(Config::parse(&GOOD.replace("listen", "lisen")).is_err());
        assert!(Config::parse(&GOOD.replace("127.0.0.1:8080", "localhost")).is_err(), "must be an address");
        let all = Config::parse(&format!(
            "data_dir = \"rel\"\n{}",
            GOOD.replace("https://halite.example.net", "http://halite.example.net/")
        ))
        .unwrap()
        .validate()
        .join("\n");
        let bad_address =
            Config::parse(&GOOD.replace("halite.example.net:7443", "https://x")).unwrap().validate();
        assert!(bad_address.join("").contains("hosts.address"), "{bad_address:?}");
        for e in ["data_dir rel must be an absolute path", "must be https://", "must not end with /"] {
            assert!(all.contains(e), "{e} in {all}");
        }
        assert_eq!(
            Config::parse(&GOOD.replace("https://halite.example.net", "http://localhost:8080"))
                .unwrap()
                .validate(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn frontend_secret_file_is_absolute_long_and_optional() {
        let with = |path: &str| {
            Config::parse(&GOOD.replace("[hosts]", &format!("frontend_secret_file = \"{path}\"\n[hosts]")))
                .unwrap()
        };
        assert_eq!(Config::parse(GOOD).unwrap().web.frontend_secret(), Ok(None));
        assert!(with("relative/secret").validate().iter().any(|p| p.contains("frontend_secret_file")));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("frontend-secret");
        std::fs::write(&file, "too short\n").unwrap();
        let c = with(file.to_str().unwrap());
        assert!(c.validate().is_empty(), "{:?}", c.validate());
        assert!(c.web.frontend_secret().unwrap_err().contains("at least 32"));
        std::fs::write(&file, format!("{}\n", "s".repeat(32))).unwrap();
        assert_eq!(c.web.frontend_secret(), Ok(Some("s".repeat(32))));
    }
}
