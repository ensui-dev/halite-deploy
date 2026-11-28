//! The agent's configuration file (`/etc/halite-agent/config.toml` by default).
//!
//! Only the connection settings exist so far; projects arrive in story E2-S2.
//! Unknown keys are rejected so a typo can't silently disable a setting.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Default location of the configuration file.
pub const DEFAULT_PATH: &str = "/etc/halite-agent/config.toml";

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// How to reach the control plane.
    pub server: ServerConfig,
}

/// How to reach the control plane and prove who this agent is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// `host:port` of the control plane's agent listener.
    pub address: String,
    /// Name the control plane's certificate must carry (usually the host name).
    pub name: String,
    /// PEM file with the control plane's CA certificate (pinned: no other CA is trusted).
    pub ca: PathBuf,
    /// PEM file with this agent's certificate (chain).
    pub cert: PathBuf,
    /// PEM file with this agent's private key.
    pub key: PathBuf,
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
    /// The file isn't valid TOML or doesn't match the expected settings.
    #[error("invalid configuration in {path}: {message}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// The parser's explanation, including the line.
        message: String,
    },
}

impl Config {
    /// Reads and parses a configuration file.
    ///
    /// # Errors
    /// [`ConfigError`] naming the file and the problem.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|source| ConfigError::Read { path: path.to_owned(), source })?;
        Self::parse(&text).map_err(|message| ConfigError::Parse { path: path.to_owned(), message })
    }

    /// Parses configuration text.
    ///
    /// # Errors
    /// The parser's message when the text is invalid.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
        [server]
        address = "halite.example.net:7443"
        name = "halite.example.net"
        ca = "/etc/halite-agent/ca.pem"
        cert = "/etc/halite-agent/agent.pem"
        key = "/etc/halite-agent/agent.key"
    "#;

    #[test]
    fn parses_a_complete_file() {
        let c = Config::parse(GOOD).unwrap();
        assert_eq!(c.server.address, "halite.example.net:7443");
        assert_eq!(c.server.key, PathBuf::from("/etc/halite-agent/agent.key"));
    }

    #[test]
    fn rejects_unknown_and_missing_keys() {
        let typo = GOOD.replace("address", "adress");
        let err = Config::parse(&typo).unwrap_err();
        assert!(err.contains("adress"), "{err}");
        assert!(Config::parse("[server]\naddress = \"x:1\"").is_err());
        assert!(Config::parse(&format!("{GOOD}\n[extra]\na = 1")).is_err());
    }

    #[test]
    fn load_names_the_file_on_errors() {
        let err = Config::load(Path::new("/nonexistent/halite.toml")).unwrap_err();
        assert!(err.to_string().contains("/nonexistent/halite.toml"));
    }
}
