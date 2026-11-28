//! The control plane's configuration file (`/etc/halite-cicd/config.toml` by default).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Default location of the configuration file.
pub const DEFAULT_PATH: &str = "/etc/halite-cicd/config.toml";

/// The whole configuration file. Unknown keys are rejected.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the database (and later the internal CA) live. Default `/var/lib/halite-cicd`.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// The web dashboard.
    pub web: WebConfig,
    /// The listener agents connect to.
    pub agents: AgentsConfig,
}

/// The agent listener (mutual TLS).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsConfig {
    /// Address to listen on, e.g. `[::]:7443` (IPv4 and IPv6) (firewall it to the agents' addresses).
    pub listen: SocketAddr,
    /// `host:port` agents connect to; the host goes into the listener's certificate and
    /// into the enrolment command.
    pub address: String,
}

impl AgentsConfig {
    /// The host part of [`AgentsConfig::address`]: the name on the listener's certificate.
    #[must_use]
    pub fn server_name(&self) -> &str {
        self.address.rsplit_once(':').map_or(self.address.as_str(), |(host, _)| host)
    }
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("/var/lib/halite-cicd")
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
        let address = &self.agents.address;
        let valid_address = address.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty()
                && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                && port.parse::<u16>().is_ok_and(|p| p > 0)
        });
        if !valid_address {
            problems
                .push(format!("agents.address {address:?} must be host:port (a DNS name or IPv4 address)"));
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
                        [agents]\nlisten = \"0.0.0.0:7443\"\naddress = \"halite.example.net:7443\"\n";

    #[test]
    fn parses_with_defaults() {
        let c = Config::parse(GOOD).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("/var/lib/halite-cicd"));
        assert_eq!(c.web.listen, "127.0.0.1:8080".parse().unwrap());
        assert!(c.https());
        assert_eq!(c.agents.server_name(), "halite.example.net");
        assert_eq!(c.validate(), Vec::<String>::new());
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
        assert!(bad_address.join("").contains("agents.address"), "{bad_address:?}");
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
}
