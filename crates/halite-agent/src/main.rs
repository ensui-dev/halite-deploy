//! Command line of halite-agent.
//!
//! - `halite-agent --version`
//! - `halite-agent run [--config PATH]`: connect to the control plane and serve it
//!   until SIGTERM or Ctrl-C. Log level from `HALITE_LOG` (error, warn, info, debug).

use std::path::PathBuf;
use std::process::ExitCode;

use halite_agent::{Agent, Config, Timing, config};
use halite_core::About;
use tokio::sync::watch;
use tracing::{error, info};

const ABOUT: About = About::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    Run { config: PathBuf },
    Usage,
}

fn parse(args: &[String]) -> Command {
    match args {
        [flag] if flag == "--version" || flag == "-V" => Command::Version,
        [run] if run == "run" => Command::Run { config: PathBuf::from(config::DEFAULT_PATH) },
        [run, flag, path] if run == "run" && flag == "--config" => {
            Command::Run { config: PathBuf::from(path) }
        }
        _ => Command::Usage,
    }
}

fn usage() -> String {
    format!(
        "usage: {0} --version\n       {0} run [--config PATH]   (default {1})",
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

fn run(path: &std::path::Path) -> ExitCode {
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
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build() {
        Ok(rt) => rt,
        Err(e) => {
            error!("cannot start the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let agent = Agent { config, timing: Timing::default(), about: ABOUT, projects: Vec::new() };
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
        assert_eq!(parse(&args(&["--version"])), Command::Version);
        assert_eq!(parse(&args(&["run"])), Command::Run { config: PathBuf::from(config::DEFAULT_PATH) });
        assert_eq!(
            parse(&args(&["run", "--config", "/tmp/a.toml"])),
            Command::Run { config: PathBuf::from("/tmp/a.toml") }
        );
        for bad in [&[][..], &["deploy"], &["run", "--config"], &["--version", "x"], &["run", "x", "y"]] {
            assert_eq!(parse(&args(bad)), Command::Usage, "{bad:?}");
        }
    }

    #[test]
    fn usage_names_both_commands() {
        let u = usage();
        assert!(u.contains("--version") && u.contains("run [--config PATH]"));
    }
}
