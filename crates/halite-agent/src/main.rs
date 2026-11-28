//! Command line of halite-agent.
//!
//! - `halite-agent --version`
//! - `halite-agent check [--config PATH]`: validate the configuration and certificates,
//!   listing every problem, without connecting.
//! - `halite-agent run [--config PATH]`: connect to the control plane and serve it
//!   until SIGTERM or Ctrl-C. Log level from `HALITE_LOG` (error, warn, info, debug).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use halite_agent::{Agent, Config, Timing, config, tls};
use halite_core::About;
use tokio::sync::watch;
use tracing::{error, info};

const ABOUT: About = About::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    Check { config: PathBuf },
    Run { config: PathBuf },
    Usage,
}

fn parse(args: &[String]) -> Command {
    let config = |rest: &[String]| match rest {
        [] => Some(PathBuf::from(config::DEFAULT_PATH)),
        [flag, path] if flag == "--config" => Some(PathBuf::from(path)),
        _ => None,
    };
    match args {
        [flag] if flag == "--version" || flag == "-V" => Command::Version,
        [cmd, rest @ ..] if cmd == "run" => {
            config(rest).map_or(Command::Usage, |config| Command::Run { config })
        }
        [cmd, rest @ ..] if cmd == "check" => {
            config(rest).map_or(Command::Usage, |config| Command::Check { config })
        }
        _ => Command::Usage,
    }
}

fn usage() -> String {
    format!(
        "usage: {0} --version\n       {0} check [--config PATH]\n       {0} run [--config PATH]   (default {1})",
        ABOUT.name,
        config::DEFAULT_PATH
    )
}

fn log_level() -> tracing::Level {
    match std::env::var("HALITE_LOG").as_deref() {
        Ok("error") => tracing::Level::ERROR,
        Ok("warn") => tracing::Level::WARN,
        Ok("debug") => tracing::Level::DEBUG,
        _ => tracing::Level::INFO,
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
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build() {
        Ok(rt) => rt,
        Err(e) => {
            error!("cannot start the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    info!("{ABOUT} starting");
    let result = runtime.block_on(async {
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args) {
        Command::Version => {
            println!("{ABOUT} protocol {}", halite_cicd_proto::PROTOCOL_VERSION);
            ExitCode::SUCCESS
        }
        Command::Check { config } => check(&config),
        Command::Run { config } => run(&config),
        Command::Usage => {
            eprintln!("{}", usage());
            ExitCode::from(2)
        }
    }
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
        assert_eq!(parse(&args(&["check"])), Command::Check { config: default });
        assert_eq!(parse(&args(&["run", "--config", "/a"])), Command::Run { config: PathBuf::from("/a") });
        assert_eq!(
            parse(&args(&["check", "--config", "/a"])),
            Command::Check { config: PathBuf::from("/a") }
        );
        for bad in [
            &[][..],
            &["deploy"],
            &["run", "--config"],
            &["--version", "x"],
            &["run", "x", "y"],
            &["check", "x"],
        ] {
            assert_eq!(parse(&args(bad)), Command::Usage, "{bad:?}");
        }
    }

    #[test]
    fn usage_names_every_command() {
        let u = usage();
        assert!(
            u.contains("--version")
                && u.contains("check [--config PATH]")
                && u.contains("run [--config PATH]")
        );
    }
}
