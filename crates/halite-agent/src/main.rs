//! Command line of halite-agent.
//!
//! - `halite-agent --version`
//! - `halite-agent check [--config PATH]`: validate the configuration and certificates,
//!   listing every problem, without connecting.
//! - `halite-agent run [--config PATH]`: connect to the control plane and serve it
//!   until SIGTERM or Ctrl-C; SIGHUP (`systemctl reload`) rereads the projects. Log level from `HALITE_LOG` (error, warn, info, debug).
//!
//! Projects, as root (each change is checked first, written atomically, then the agent
//! reloads; see [`halite_agent::project_cli`]):
//! - `halite-agent project list [--json]`
//! - `halite-agent project add <name> --script PATH [--image REF]… [--display-name TEXT] [--description TEXT] [--timeout 30m]`
//! - `halite-agent project set <name> [same options] [--clear KEY]…`
//! - `halite-agent project remove <name> [--yes]`
//!
//! Joining a control plane (as root, with the command `halite-deploy agent add` printed):
//! - `halite-agent enrol --server HOST:PORT --token hl1_… --ca-sha256 HEX [--config PATH]`
//!
//! Break glass, for when the control plane is unavailable (same driver, same project
//! lock as jobs from the control plane; output streams to the terminal):
//! - `halite-agent deploy <project> <vX.Y.Z> [--major] [--by LOGIN] [--config PATH]`
//! - `halite-agent rollback <project> [--by LOGIN] [--config PATH]`
//! - `halite-agent status [<project>] [--json] [--config PATH]`
//!
//! Deploy and rollback exit with the script-driver codes: 0 succeeded, 1 failed,
//! 2 rejected, 3 busy, 4 broken.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use halite_agent::config::ProjectConfig;
use halite_agent::lock::{LockError, ProjectLock};
use halite_agent::script::{self, Action};
use halite_agent::{Agent, Config, Timing, config, tls};
use halite_core::About;
use halite_deploy_proto::{Login, Outcome, ProjectName, Stream, Version};
use tokio::sync::watch;
use tracing::{error, info, warn};

const ABOUT: About = About::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    Check { config: PathBuf },
    Run { config: PathBuf },
    Deploy { config: PathBuf, project: ProjectName, version: Version, by: Option<Login>, major: bool },
    Rollback { config: PathBuf, project: ProjectName, by: Option<Login> },
    Status { config: PathBuf, project: Option<ProjectName>, json: bool },
    Enrol { config: PathBuf, server: String, token: halite_deploy_proto::Token, ca_sha256: String },
    Project(halite_agent::project_cli::Invocation),
    Usage(String),
}

/// Positional arguments and options of one subcommand.
#[derive(Default)]
struct Parsed {
    positional: Vec<String>,
    config: Option<PathBuf>,
    by: Option<String>,
    major: bool,
    json: bool,
    server: Option<String>,
    token: Option<String>,
    ca_sha256: Option<String>,
}

fn split(rest: &[String], allowed: &[&str]) -> Result<Parsed, String> {
    let mut p = Parsed::default();
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        let value =
            |it: &mut std::slice::Iter<'_, String>| it.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--config" if allowed.contains(&"--config") => p.config = Some(PathBuf::from(value(&mut it)?)),
            "--by" if allowed.contains(&"--by") => p.by = Some(value(&mut it)?),
            "--major" if allowed.contains(&"--major") => p.major = true,
            "--json" if allowed.contains(&"--json") => p.json = true,
            "--server" if allowed.contains(&"--server") => p.server = Some(value(&mut it)?),
            "--token" if allowed.contains(&"--token") => p.token = Some(value(&mut it)?),
            "--ca-sha256" if allowed.contains(&"--ca-sha256") => p.ca_sha256 = Some(value(&mut it)?),
            a if a.starts_with('-') => return Err(format!("unknown option {a}")),
            a => p.positional.push(a.to_owned()),
        }
    }
    Ok(p)
}

fn parse(args: &[String]) -> Command {
    match try_parse(args) {
        Ok(c) => c,
        Err(e) => Command::Usage(e),
    }
}

fn try_parse(args: &[String]) -> Result<Command, String> {
    let Some((cmd, rest)) = args.split_first() else { return Err(String::new()) };
    let config = |p: &Parsed| p.config.clone().unwrap_or_else(|| PathBuf::from(config::DEFAULT_PATH));
    let login =
        |by: &Option<String>| by.as_deref().map(str::parse::<Login>).transpose().map_err(|e| e.to_string());
    match cmd.as_str() {
        "--version" | "-V" if rest.is_empty() => Ok(Command::Version),
        "check" | "run" => {
            let p = split(rest, &["--config"])?;
            if !p.positional.is_empty() {
                return Err(format!("{cmd} takes no arguments"));
            }
            Ok(if cmd == "check" {
                Command::Check { config: config(&p) }
            } else {
                Command::Run { config: config(&p) }
            })
        }
        "deploy" => {
            let p = split(rest, &["--config", "--by", "--major"])?;
            let [project, version] = p.positional.as_slice() else {
                return Err("deploy needs a project and a version".into());
            };
            Ok(Command::Deploy {
                project: project.parse().map_err(|e: halite_deploy_proto::InvalidValue| e.to_string())?,
                version: version.parse().map_err(|e: halite_deploy_proto::InvalidValue| e.to_string())?,
                by: login(&p.by)?,
                major: p.major,
                config: config(&p),
            })
        }
        "rollback" => {
            let p = split(rest, &["--config", "--by"])?;
            let [project] = p.positional.as_slice() else { return Err("rollback needs a project".into()) };
            Ok(Command::Rollback {
                project: project.parse().map_err(|e: halite_deploy_proto::InvalidValue| e.to_string())?,
                by: login(&p.by)?,
                config: config(&p),
            })
        }
        "status" => {
            let p = split(rest, &["--config", "--json"])?;
            let project = match p.positional.as_slice() {
                [] => None,
                [one] => Some(one.parse().map_err(|e: halite_deploy_proto::InvalidValue| e.to_string())?),
                _ => return Err("status takes at most one project".into()),
            };
            Ok(Command::Status { project, json: p.json, config: config(&p) })
        }
        "project" => Ok(Command::Project(halite_agent::project_cli::parse(rest)?)),
        "enrol" => {
            let p = split(rest, &["--config", "--server", "--token", "--ca-sha256"])?;
            if !p.positional.is_empty() {
                return Err("enrol takes options only".into());
            }
            let (Some(server), Some(token), Some(ca_sha256)) =
                (p.server.clone(), p.token.as_deref(), p.ca_sha256.clone())
            else {
                return Err(
                    "enrol needs --server, --token and --ca-sha256 (from `halite-deploy agent add`)".into()
                );
            };
            let token = token.parse().map_err(|e: halite_deploy_proto::InvalidValue| e.to_string())?;
            Ok(Command::Enrol { config: config(&p), server, token, ca_sha256 })
        }
        _ => Err(String::new()),
    }
}

fn usage(problem: &str) -> String {
    let mut text = String::new();
    if !problem.is_empty() {
        text.push_str(problem);
        text.push('\n');
    }
    let _ = write!(
        text,
        "usage: {0} --version\n       {0} check [--config PATH]\n       {0} run [--config PATH]\n       \
         {0} deploy <project> <vX.Y.Z> [--major] [--by LOGIN] [--config PATH]\n       \
         {0} rollback <project> [--by LOGIN] [--config PATH]\n       \
         {0} status [<project>] [--json] [--config PATH]\n       \
         {0} enrol --server HOST:PORT --token hl1_… --ca-sha256 HEX [--config PATH]\n       \
         {0} {2}\n(default config {1})",
        ABOUT.name,
        config::DEFAULT_PATH,
        halite_agent::project_cli::USAGE.replace("{0}", ABOUT.name)
    );
    text
}

/// The login recorded for a break-glass deploy: `--by`, else the invoking user
/// (`SUDO_USER`, then `USER`) made into a valid login, else `local`.
fn default_login() -> Login {
    ["SUDO_USER", "USER"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|u| {
            let cleaned: String = u
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() { c } else { '-' })
                .collect();
            cleaned.trim_matches('-').chars().take(39).collect::<String>()
        })
        .find_map(|u| u.parse().ok())
        .unwrap_or_else(|| "local".parse().expect("valid login"))
}

fn log_level() -> tracing::Level {
    match std::env::var("HALITE_LOG").as_deref() {
        Ok("error") => tracing::Level::ERROR,
        Ok("warn") => tracing::Level::WARN,
        Ok("debug") => tracing::Level::DEBUG,
        _ => tracing::Level::INFO,
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))
}

/// Reloads the projects from the config file on each SIGHUP (`systemctl reload`). A
/// config that doesn't load, or that changes `[server]` or `state_dir`, is refused with the
/// reason logged, and the agent keeps the projects it had.
async fn reload_on_hangup(path: PathBuf, reloader: halite_agent::connection::Reloader) {
    let Ok(mut hangup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) else {
        warn!("cannot listen for SIGHUP: reload by restarting the agent");
        return;
    };
    while hangup.recv().await.is_some() {
        match Config::load(&path).map_err(|e| e.to_string()).and_then(|c| reloader.reload(c)) {
            Ok(()) => info!("reloaded {}", path.display()),
            Err(e) => error!("not reloaded, keeping the previous projects: {e}"),
        }
    }
}

async fn wait_for_signal() {
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        () = terminate => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

/// Validates everything `run` needs, without connecting, and lists every problem at once
/// (settings and certificate files together).
fn check(path: &Path) -> ExitCode {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let config = match Config::parse(&text) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("invalid configuration in {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let mut problems = config.validate();
    if let Err(e) = tls::build(&config.server) {
        problems.push(e.to_string());
    }
    if !problems.is_empty() {
        eprintln!("invalid configuration in {}:", path.display());
        for p in &problems {
            eprintln!("  - {p}");
        }
        return ExitCode::FAILURE;
    }
    let names: Vec<String> = config.projects.iter().map(|p| p.name.to_string()).collect();
    println!(
        "configuration OK: control plane {} ({}), state in {}, {} project(s){}{}",
        config.server.address,
        config.server.name,
        config.state_dir.display(),
        names.len(),
        if names.is_empty() { "" } else { ": " },
        names.join(", ")
    );
    ExitCode::SUCCESS
}

fn run(path: &Path) -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(log_level())
        .with_target(false)
        .init();
    let config = match Config::load(path) {
        Ok(c) => c,
        Err(e) => {
            error!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let agent = match Agent::new(config, Timing::default(), ABOUT) {
        Ok(a) => a,
        Err(e) => {
            error!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => {
            error!("{e}");
            return ExitCode::FAILURE;
        }
    };
    info!("{ABOUT} starting");
    let reloader = agent.reloader();
    let config_path = path.to_owned();
    let result = rt.block_on(async {
        tokio::spawn(reload_on_hangup(config_path, reloader));
        let (tx, rx) = watch::channel(false);
        tokio::spawn(async move {
            wait_for_signal().await;
            let _ = tx.send(true);
        });
        agent.run(rx).await
    });
    match result {
        Ok(()) => {
            info!("stopped");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// Loads the configuration and finds a project, printing problems.
fn load_project(path: &Path, project: &ProjectName) -> Result<(Config, ProjectConfig), ExitCode> {
    let config = Config::load(path).map_err(|e| {
        eprintln!("{e}");
        ExitCode::FAILURE
    })?;
    let Some(p) = config.project(project).cloned() else {
        eprintln!("project {project} isn't configured in {}", path.display());
        return Err(ExitCode::from(2));
    };
    Ok((config, p))
}

const fn exit_code(outcome: Outcome) -> u8 {
    match outcome {
        Outcome::Succeeded => 0,
        Outcome::Failed => 1,
        Outcome::Rejected => 2,
        Outcome::Busy => 3,
        Outcome::Broken => 4,
    }
}

/// A break-glass deploy or rollback: takes the project lock, runs the driver with
/// output on the terminal, prints a summary, exits with the outcome's code.
fn job(path: &Path, project: &ProjectName, action: &Action) -> ExitCode {
    let (config, p) = match load_project(path, project) {
        Ok(found) => found,
        Err(code) => return code,
    };
    let _lock = match ProjectLock::try_acquire(&config.state_dir, project) {
        Ok(lock) => lock,
        Err(e @ LockError::Busy(_)) => {
            eprintln!("✖ {e}");
            return ExitCode::from(3);
        }
        Err(e) => {
            eprintln!("✖ {e}");
            return ExitCode::from(2);
        }
    };
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let finished = rt.block_on(script::execute(&p, action, |stream, line| match stream {
        Stream::Stdout => println!("{line}"),
        Stream::Stderr => eprintln!("{line}"),
    }));
    let live = finished.live.as_ref().map_or_else(|| "unknown".to_owned(), ToString::to_string);
    match finished.outcome {
        Outcome::Succeeded => println!("halite-agent: {project} succeeded; live: {live}"),
        other => eprintln!(
            "halite-agent: {project} {}{}; live: {live}",
            format!("{other:?}").to_lowercase(),
            finished.message.as_ref().map_or_else(String::new, |m| format!(" ({m})"))
        ),
    }
    ExitCode::from(exit_code(finished.outcome))
}

fn status(path: &Path, project: Option<&ProjectName>, json: bool) -> ExitCode {
    let config = match Config::load(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let projects: Vec<&ProjectConfig> = if let Some(name) = project {
        let Some(p) = config.project(name) else {
            eprintln!("project {name} isn't configured in {}", path.display());
            return ExitCode::from(2);
        };
        vec![p]
    } else {
        config.projects.iter().collect()
    };
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut ok = true;
    for p in projects {
        match rt.block_on(script::status(p)) {
            Ok(s) if json => {
                let services: serde_json::Map<String, serde_json::Value> =
                    s.services.iter().map(|(k, v)| (k.to_string(), v.to_string().into())).collect();
                let line = serde_json::json!({
                    "project": p.name.to_string(),
                    "live": s.live.map(|v| v.to_string()),
                    "previous": s.previous.map(|v| v.to_string()),
                    "healthy": s.healthy,
                    "services": services,
                });
                println!("{line}");
            }
            Ok(s) => {
                let show = |v: Option<&halite_deploy_proto::VersionLabel>| {
                    v.map_or("none".to_owned(), ToString::to_string)
                };
                let services: Vec<String> = s.services.iter().map(|(k, v)| format!("{k} {v}")).collect();
                println!(
                    "{}: live {}, previous {}, {}{}",
                    p.name,
                    show(s.live.as_ref()),
                    show(s.previous.as_ref()),
                    if s.healthy { "healthy" } else { "NOT healthy" },
                    if services.is_empty() { String::new() } else { format!(" ({})", services.join(", ")) }
                );
            }
            Err(e) => {
                ok = false;
                eprintln!("{}: {e}", p.name);
            }
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Enrols this server and updates the configuration.
fn enrol(config: PathBuf, server: String, token: halite_deploy_proto::Token, ca_sha256: String) -> ExitCode {
    let request = halite_agent::enrol::Request {
        server,
        token,
        ca_sha256,
        config,
        agent_version: ABOUT.version.to_owned(),
    };
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(halite_agent::enrol::enrol(&request)) {
        Ok(r) => {
            println!(
                "✓ enrolled as {}\n  CA:          {}\n  certificate: {}\n  key:         {}\n  {} now points at {}\n\n\
                 Next: add projects to {}, then `halite-agent check` and `systemctl restart halite-agent`.",
                r.name,
                r.ca.display(),
                r.cert.display(),
                r.key.display(),
                request.config.display(),
                request.server,
                request.config.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("✖ enrolment failed, nothing was changed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args) {
        Command::Version => {
            println!("{ABOUT} protocol {}", halite_deploy_proto::PROTOCOL_VERSION);
            ExitCode::SUCCESS
        }
        Command::Check { config } => check(&config),
        Command::Run { config } => run(&config),
        Command::Deploy { config, project, version, by, major } => {
            let by = by.unwrap_or_else(default_login);
            job(&config, &project, &Action::Deploy { version, by, major })
        }
        Command::Rollback { config, project, by } => {
            let by = by.unwrap_or_else(default_login);
            job(&config, &project, &Action::Rollback { by })
        }
        Command::Status { config, project, json } => status(&config, project.as_ref(), json),
        Command::Enrol { config, server, token, ca_sha256 } => enrol(config, server, token, ca_sha256),
        Command::Project(invocation) => project(&invocation),
        Command::Usage(problem) => {
            eprintln!("{}", usage(&problem));
            ExitCode::from(2)
        }
    }
}

/// `halite-agent project …`: lists, or changes the config file and reloads the agent.
fn project(invocation: &halite_agent::project_cli::Invocation) -> ExitCode {
    use halite_agent::project_cli::{self, Op};
    let path = &invocation.config;
    if let Op::List { json } = invocation.op {
        return match Config::parse(&std::fs::read_to_string(path).unwrap_or_default()) {
            Ok(c) => {
                println!("{}", project_cli::list(&c, json));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{} can't be read: {e}", path.display());
                ExitCode::FAILURE
            }
        };
    }
    if !rustix::process::geteuid().is_root() {
        eprintln!("halite-agent needs root to change projects. Run it with sudo.");
        return ExitCode::FAILURE;
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let (new, summary) = match project_cli::edit(&text, &invocation.op) {
        Ok(done) => done,
        Err(lines) => {
            for line in lines {
                eprintln!("{line}");
            }
            return ExitCode::FAILURE;
        }
    };
    if let Op::Remove { name, yes: false } = &invocation.op {
        let server = Config::parse(&text).map_or_else(|_| "this server".into(), |c| c.server.name);
        println!("Remove {name} from {server}? Apps can't run it any more; their history is kept.");
        print!("Type the project name to confirm: ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).is_err() || answer.trim() != name.as_str() {
            println!("{name} wasn't removed.");
            return ExitCode::FAILURE;
        }
    }
    if let Err(e) = project_cli::write_atomically(path, &new) {
        eprintln!("{e}");
        return ExitCode::FAILURE;
    }
    let reloaded = std::process::Command::new("systemctl")
        .args(["reload", "halite-agent"])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let next = match &invocation.op {
        Op::Add { .. } => " To deploy it from Halite Deploy, add it on the Projects page.",
        Op::Set { .. } => " It applies from the next job.",
        _ => "",
    };
    if reloaded {
        println!("{summary}{next}");
    } else {
        println!(
            "{summary} The agent wasn't reloaded (is it running?): it applies when you run systemctl reload halite-agent or the agent starts."
        );
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_the_commands() {
        let default = PathBuf::from(config::DEFAULT_PATH);
        assert_eq!(parse(&args(&["--version"])), Command::Version);
        assert_eq!(parse(&args(&["run"])), Command::Run { config: default.clone() });
        assert_eq!(
            parse(&args(&["check", "--config", "/a"])),
            Command::Check { config: PathBuf::from("/a") }
        );
        assert_eq!(
            parse(&args(&["deploy", "vclubroom", "v1.2.3", "--by", "mario-f", "--major", "--config", "/a"])),
            Command::Deploy {
                config: PathBuf::from("/a"),
                project: "vclubroom".parse().unwrap(),
                version: "v1.2.3".parse().unwrap(),
                by: Some("mario-f".parse().unwrap()),
                major: true,
            }
        );
        assert_eq!(
            parse(&args(&["rollback", "--by", "u", "vclubroom"])),
            Command::Rollback {
                config: default.clone(),
                project: "vclubroom".parse().unwrap(),
                by: Some("u".parse().unwrap())
            }
        );
        assert_eq!(
            parse(&args(&["status", "--json"])),
            Command::Status { config: default, project: None, json: true }
        );
    }

    #[test]
    fn rejects_bad_command_lines_with_a_reason() {
        for (bad, reason) in [
            (&[][..], ""),
            (&["deploy", "vclubroom"], "deploy needs a project and a version"),
            (&["deploy", "vclubroom", "1.2.3"], "invalid version"),
            (&["deploy", "Bad", "v1.2.3"], "invalid project name"),
            (&["deploy", "p", "v1.2.3", "--by", "Not Valid"], "invalid login"),
            (&["deploy", "p", "v1.2.3", "--force"], "unknown option --force"),
            (&["rollback", "p", "--major"], "unknown option --major"),
            (&["status", "a", "b"], "at most one project"),
            (&["run", "x"], "run takes no arguments"),
            (&["deploy", "p", "v1.2.3", "--by"], "--by needs a value"),
            (&["enrol", "--server", "h:1"], "enrol needs --server, --token and --ca-sha256"),
            (&["enrol", "--server", "h:1", "--token", "nope", "--ca-sha256", "ab"], "invalid token"),
        ] {
            match parse(&args(bad)) {
                Command::Usage(why) => assert!(why.contains(reason), "{bad:?}: {why}"),
                other => panic!("{bad:?} parsed as {other:?}"),
            }
        }
    }

    #[test]
    fn usage_names_every_command() {
        let u = usage("");
        for c in [
            "--version",
            "check",
            "run",
            "deploy <project> <vX.Y.Z>",
            "rollback <project>",
            "status [<project>]",
            "enrol --server",
        ] {
            assert!(u.contains(c), "{c}");
        }
    }

    #[test]
    fn exit_codes_match_the_script_contract() {
        assert_eq!(
            [Outcome::Succeeded, Outcome::Failed, Outcome::Rejected, Outcome::Busy, Outcome::Broken]
                .map(exit_code),
            [0, 1, 2, 3, 4]
        );
    }
}
