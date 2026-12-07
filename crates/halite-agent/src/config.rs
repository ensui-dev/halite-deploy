//! The agent's configuration file (`/etc/halite-agent/config.toml` by default).
//!
//! It is the agent's source of truth: the control plane can only ask for actions on
//! the projects listed here, and each project's script, environment and flags come
//! from here, never from the network. Unknown keys are rejected so a typo can't
//! silently disable a setting, and [`Config::validate`] reports every problem at once.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use halite_deploy_proto::{Description, DisplayName, ImageRef, MAX_IMAGES, ProjectDefinition, ProjectName};
use serde::Deserialize;

/// Default location of the configuration file.
pub const DEFAULT_PATH: &str = "/etc/halite-agent/config.toml";
/// Default directory for the agent's state.
pub const DEFAULT_STATE_DIR: &str = "/var/lib/halite-agent";
/// Default limit for one deploy or rollback.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_mins(30);

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the agent keeps its state (finished jobs). Default `/var/lib/halite-agent`.
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
    /// How to reach the control plane.
    pub server: ServerConfig,
    /// The projects this agent manages.
    #[serde(default, rename = "project")]
    pub projects: Vec<ProjectConfig>,
}

fn default_state_dir() -> PathBuf {
    PathBuf::from(DEFAULT_STATE_DIR)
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

/// How a project is deployed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Driver {
    /// The project's own deploy script, following Halite's script-driver contract.
    Script,
}

/// One project the agent manages.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// The project's name, as the control plane refers to it.
    pub name: ProjectName,
    /// How it's deployed.
    pub driver: Driver,
    /// Absolute path of the deploy script.
    pub script: PathBuf,
    /// Environment variables the script gets; everything else is cleared.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Flag that confirms a major-version deploy (only for scripts with such a guard).
    pub major_flag: Option<String>,
    /// Flag that passes the user's login. Default `--by`.
    #[serde(default = "default_by_flag")]
    pub by_flag: String,
    /// Whether the script accepts candidate versions (`vX.Y.Z-rc.N`), deployed only to
    /// QA stages of a deployment chain. Default false; leave it off on production.
    #[serde(default)]
    pub release_candidates: bool,
    /// Whether the script takes `refresh-data export` and `refresh-data import <reference>`
    /// (epic E7, story S5): copying data from one chain stage to another. Default false.
    #[serde(default)]
    pub refresh_data: bool,
    /// Limit for one deploy or rollback, e.g. `20m`, `90s`, `1h`. Default 30 minutes.
    #[serde(default, rename = "timeout")]
    timeout_text: Option<String>,
    /// How apps show the project (epic F1, story S1). Default: its name.
    #[serde(default)]
    pub display_name: Option<DisplayName>,
    /// What the project is, for people (epic F1, story S1).
    #[serde(default)]
    pub description: Option<Description>,
    /// The registry repositories its images come from, e.g. `ghcr.io/owner/name` (epic
    /// F1, story S1): apps read the versions there. At most 10.
    #[serde(default)]
    pub images: Vec<ImageRef>,
}

fn default_by_flag() -> String {
    "--by".to_owned()
}

impl ProjectConfig {
    /// What the agent reports about the project in its hello, if it defines any of it.
    #[must_use]
    pub fn definition(&self) -> Option<ProjectDefinition> {
        let d = self.full_definition();
        (d.display_name.is_some() || d.description.is_some() || !d.images.is_empty() || d.timeout.is_some())
            .then_some(d)
    }

    /// The project's definition, even when none of it is set.
    #[must_use]
    pub fn full_definition(&self) -> ProjectDefinition {
        ProjectDefinition {
            name: self.name.clone(),
            display_name: self.display_name.clone(),
            description: self.description.clone(),
            images: self.images.clone(),
            timeout: self.timeout_text.as_deref().and_then(|t| t.parse().ok()),
            changed: Vec::new(),
        }
    }

    /// The timeout as written, if set.
    #[must_use]
    pub fn timeout_text(&self) -> Option<&str> {
        self.timeout_text.as_deref()
    }

    /// Sets the timeout text (from an app's change, story S2).
    pub fn set_timeout_text(&mut self, text: Option<String>) {
        self.timeout_text = text;
    }

    /// The deploy time limit.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout_text.as_deref().and_then(parse_duration).unwrap_or(DEFAULT_TIMEOUT)
    }
}

/// `90s`, `20m`, `1h`: a whole number and one unit.
fn parse_duration(text: &str) -> Option<Duration> {
    let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = number.parse().ok().filter(|&n| n > 0)?;
    match unit {
        "s" => Some(Duration::from_secs(n)),
        "m" => n.checked_mul(60).map(Duration::from_secs),
        "h" => n.checked_mul(3600).map(Duration::from_secs),
        _ => None,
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
    /// The file isn't valid TOML or doesn't match the expected settings.
    #[error("invalid configuration in {path}: {message}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// The parser's explanation, including the line.
        message: String,
    },
    /// The file parsed, but some settings are unusable.
    #[error("invalid configuration in {path}:\n{}", list(.problems))]
    Invalid {
        /// The file.
        path: PathBuf,
        /// Every problem found.
        problems: Vec<String>,
    },
}

fn list(problems: &[String]) -> String {
    let mut s = String::new();
    for p in problems {
        let _ = writeln!(s, "  - {p}");
    }
    s.trim_end().to_owned()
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

    /// Parses configuration text (no checks beyond the format).
    ///
    /// # Errors
    /// The parser's message when the text is invalid.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// The configured project with this name.
    #[must_use]
    pub fn project(&self, name: &ProjectName) -> Option<&ProjectConfig> {
        self.projects.iter().find(|p| &p.name == name)
    }

    /// Every problem with the settings, in file order; empty when usable.
    ///
    /// Scripts must be absolute paths to executable regular files that only their
    /// owner can modify, in a directory others can't write to: the agent runs them,
    /// so whoever can change them could run commands as the agent.
    #[must_use]
    pub fn validate(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.state_dir.is_absolute() {
            problems.push(format!("state_dir {} must be an absolute path", self.state_dir.display()));
        }
        if !self.server.address.contains(':') {
            problems.push(format!("server.address {:?} must be host:port", self.server.address));
        }
        let mut seen = BTreeSet::new();
        for p in &self.projects {
            let name = &p.name;
            if !seen.insert(name.clone()) {
                problems.push(format!("project {name}: listed more than once"));
            }
            problems.extend(script_problems(&p.script).into_iter().map(|e| format!("project {name}: {e}")));
            for key in p.env.keys() {
                let ok = key.bytes().next().is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
                    && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
                if !ok {
                    problems.push(format!(
                        "project {name}: env key {key:?} must be UPPER_CASE letters, digits, _"
                    ));
                }
            }
            for (setting, flag) in [("by_flag", Some(&p.by_flag)), ("major_flag", p.major_flag.as_ref())] {
                if let Some(flag) = flag {
                    let ok = flag.len() > 2
                        && flag.starts_with("--")
                        && flag[2..]
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
                    if !ok {
                        problems
                            .push(format!("project {name}: {setting} {flag:?} must look like --some-flag"));
                    }
                }
            }
            if let Some(t) = &p.timeout_text
                && parse_duration(t).is_none()
            {
                problems.push(format!("project {name}: timeout {t:?} must be like 90s, 20m or 1h"));
            }
            if p.images.len() > MAX_IMAGES {
                problems.push(format!("project {name}: at most {MAX_IMAGES} images, not {}", p.images.len()));
            }
            let mut images = BTreeSet::new();
            for image in &p.images {
                if !images.insert(image) {
                    problems.push(format!("project {name}: image {image} is listed more than once"));
                }
            }
        }
        problems
    }
}

fn script_problems(script: &Path) -> Vec<String> {
    let shown = script.display();
    if !script.is_absolute() {
        return vec![format!("script {shown} must be an absolute path")];
    }
    let meta = match std::fs::metadata(script) {
        Ok(m) => m,
        Err(e) => return vec![format!("script {shown}: {e}")],
    };
    let mut problems = Vec::new();
    let mode = meta.permissions().mode();
    if !meta.is_file() {
        problems.push(format!("script {shown} is not a regular file"));
    }
    if mode & 0o111 == 0 {
        problems.push(format!("script {shown} is not executable"));
    }
    if mode & 0o022 != 0 {
        problems.push(format!(
            "script {shown} can be modified by group or others (mode {:o}); fix: chmod go-w {shown}",
            mode & 0o777
        ));
    }
    // Whoever can write to a directory on the way can swap the script: every directory
    // above it must belong to root or the script's owner, and not be writable by everyone
    // (unless sticky, like /tmp, where only owners can rename).
    let owner = std::os::unix::fs::MetadataExt::uid(&meta);
    for dir in script.ancestors().skip(1) {
        let Ok(d) = std::fs::metadata(dir) else { continue };
        let dmode = d.permissions().mode();
        if dmode & 0o002 != 0 && dmode & 0o1000 == 0 {
            problems.push(format!(
                "script directory {0} is writable by others; fix: chmod o-w {0}",
                dir.display()
            ));
        }
        let duid = std::os::unix::fs::MetadataExt::uid(&d);
        if duid != 0 && duid != owner {
            problems.push(format!(
                "script directory {} belongs to another user (uid {duid}), who could replace the script; move the script, or give the directory to root or the script's owner",
                dir.display()
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = r#"
        [server]
        address = "halite.example.net:7443"
        name = "halite.example.net"
        ca = "/etc/halite-agent/ca.pem"
        cert = "/etc/halite-agent/agent.pem"
        key = "/etc/halite-agent/agent.key"
    "#;

    fn script(dir: &Path, mode: u32) -> PathBuf {
        let path = dir.join("deploy.sh");
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn with_project(extra: &str) -> String {
        format!("{SERVER}\n[[project]]\n{extra}")
    }

    #[test]
    fn parses_server_only_with_defaults() {
        let c = Config::parse(SERVER).unwrap();
        assert_eq!(c.server.address, "halite.example.net:7443");
        assert_eq!(c.state_dir, PathBuf::from(DEFAULT_STATE_DIR));
        assert_eq!(c.projects, []);
        assert_eq!(c.validate(), Vec::<String>::new());
    }

    #[test]
    fn parses_a_project_with_defaults_and_options() {
        let dir = tempfile::tempdir().unwrap();
        let s = script(dir.path(), 0o755);
        let text = with_project(&format!(
            "name = \"vclubroom\"\ndriver = \"script\"\nscript = \"{}\"\nenv = {{ HOME = \"/home/deploy\" }}\nmajor_flag = \"--major\"\ntimeout = \"20m\"",
            s.display()
        ));
        let c = Config::parse(&text).unwrap();
        let p = c.project(&"vclubroom".parse().unwrap()).unwrap();
        assert_eq!(p.by_flag, "--by");
        assert_eq!(p.major_flag.as_deref(), Some("--major"));
        assert_eq!(p.timeout(), Duration::from_mins(20));
        assert_eq!(p.env["HOME"], "/home/deploy");
        assert!(c.validate().is_empty(), "{:?}", c.validate());
    }

    #[test]
    fn a_project_defines_its_images_display_name_and_description() {
        let dir = tempfile::tempdir().unwrap();
        let s = script(dir.path(), 0o755);
        let base = format!("name = \"vclubroom\"\ndriver = \"script\"\nscript = \"{}\"\n", s.display());
        let c = Config::parse(&with_project(&format!(
            "{base}display_name = \"Virtual Clubroom\"\ndescription = \"\"\"The clubroom.\nFor 42 students.\"\"\"\nimages = [\"ghcr.io/ft-unix/vclubroom-backend\", \"ghcr.io/ft-unix/vclubroom-proxy\"]"
        )))
        .unwrap();
        assert!(c.validate().is_empty(), "{:?}", c.validate());
        let d = c.projects[0].definition().unwrap();
        assert_eq!(d.display_name.unwrap().as_str(), "Virtual Clubroom");
        assert_eq!(d.description.unwrap().as_str(), "The clubroom.\nFor 42 students.");
        assert_eq!(d.images.len(), 2);

        let plain = Config::parse(&with_project(&base)).unwrap();
        assert_eq!(plain.projects[0].definition(), None, "nothing defined: nothing reported");
        assert!(Config::parse(&with_project(&format!("{base}images = [\"NOT-AN-IMAGE\"]"))).is_err());
        assert!(Config::parse(&with_project(&format!("{base}display_name = \" padded\""))).is_err());

        let eleven: Vec<String> = (0..11).map(|i| format!("\"ghcr.io/a/i{i}\"")).collect();
        let many = Config::parse(&with_project(&format!("{base}images = [{}]", eleven.join(", ")))).unwrap();
        assert!(many.validate().iter().any(|p| p.contains("at most 10 images")), "{:?}", many.validate());
        let twice =
            Config::parse(&with_project(&format!("{base}images = [\"ghcr.io/a/x\", \"ghcr.io/a/x\"]")))
                .unwrap();
        assert!(
            twice.validate().iter().any(|p| p.contains("listed more than once")),
            "{:?}",
            twice.validate()
        );
    }

    #[test]
    fn rejects_unknown_and_missing_keys_and_bad_values() {
        assert!(Config::parse(&SERVER.replace("address", "adress")).unwrap_err().contains("adress"));
        assert!(Config::parse("[server]\naddress = \"x:1\"").is_err());
        assert!(Config::parse(&with_project("name = \"p\"\ndriver = \"compose\"\nscript = \"/x\"")).is_err());
        assert!(
            Config::parse(&with_project("name = \"Bad Name\"\ndriver = \"script\"\nscript = \"/x\""))
                .is_err()
        );
        assert!(
            Config::parse(&with_project("name = \"p\"\ndriver = \"script\"\nscript = \"/x\"\nshell = true"))
                .is_err()
        );
    }

    #[test]
    fn validation_reports_every_problem() {
        let dir = tempfile::tempdir().unwrap();
        let writable = script(dir.path(), 0o777);
        let text = format!(
            "state_dir = \"relative\"\n{}\n[[project]]\nname = \"a\"\ndriver = \"script\"\nscript = \"{}\"\nenv = {{ \"bad-key\" = \"x\" }}\nby_flag = \"-b\"\ntimeout = \"soon\"\n[[project]]\nname = \"a\"\ndriver = \"script\"\nscript = \"deploy.sh\"\n[[project]]\nname = \"b\"\ndriver = \"script\"\nscript = \"/nonexistent/deploy.sh\"",
            SERVER.replace("halite.example.net:7443", "no-port"),
            writable.display()
        );
        let problems = Config::parse(&text).unwrap().validate();
        let all = problems.join("\n");
        for expected in [
            "state_dir relative must be an absolute path",
            "server.address \"no-port\" must be host:port",
            "can be modified by group or others (mode 777); fix: chmod go-w",
            "env key \"bad-key\"",
            "by_flag \"-b\"",
            "timeout \"soon\"",
            "project a: listed more than once",
            "script deploy.sh must be an absolute path",
            "project b: script /nonexistent/deploy.sh",
        ] {
            assert!(all.contains(expected), "missing {expected:?} in:\n{all}");
        }
    }

    #[test]
    fn non_executable_scripts_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let s = script(dir.path(), 0o644);
        let text = with_project(&format!("name = \"p\"\ndriver = \"script\"\nscript = \"{}\"", s.display()));
        assert!(Config::parse(&text).unwrap().validate().join("\n").contains("is not executable"));
    }

    #[test]
    fn a_writable_directory_above_the_script_is_reported() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let open = dir.path().join("open");
        let inner = open.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let s = script(&inner, 0o755);
        let text = with_project(&format!("name = \"p\"\ndriver = \"script\"\nscript = \"{}\"", s.display()));
        assert!(Config::parse(&text).unwrap().validate().is_empty(), "fine while private");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let problems = Config::parse(&text).unwrap().validate().join("\n");
        assert!(
            problems.contains(&format!("script directory {} is writable by others", open.display())),
            "{problems}"
        );
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(Config::parse(&text).unwrap().validate().is_empty(), "sticky like /tmp is fine");
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_hours(2)));
        for bad in ["", "0m", "m", "10", "1.5h", "10d", "-1s", "99999999999999999999h"] {
            assert_eq!(parse_duration(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn load_names_the_file_and_lists_problems() {
        let err = Config::load(Path::new("/nonexistent/halite.toml")).unwrap_err();
        assert!(err.to_string().contains("/nonexistent/halite.toml"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, with_project("name = \"p\"\ndriver = \"script\"\nscript = \"/nonexistent/x\""))
            .unwrap();
        let text = Config::load(&path).unwrap_err().to_string();
        assert!(text.contains(&*path.to_string_lossy()) && text.contains("  - project p: script"), "{text}");
    }
}
