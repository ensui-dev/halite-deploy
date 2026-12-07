//! Command line of halite-deploy, the Halite Deploy control plane.
//!
//! - `halite-deploy --version`
//! - `halite-deploy openapi`: the API's OpenAPI document (its read paths), for the web
//!   frontend's generated types
//! - `halite-deploy check [--config PATH]`: validate the configuration
//! - `halite-deploy serve [--config PATH]`: open the database (applying migrations) and
//!   serve the dashboard until SIGTERM or Ctrl-C. Log level from `HALITE_LOG`.
//!
//! - `halite-deploy audit [--limit N] [--config PATH]`: the latest audit events (default 50)
//!
//! Hosts (servers running halite-host):
//! - `halite-deploy servers add <name> [--config PATH]`: register a server and print its
//!   one-time enrolment command (valid 15 minutes)
//! - `halite-deploy servers token <name> [--config PATH]`: a new enrolment command, to enrol
//!   the same server again (e.g. after reinstalling it)
//! - `halite-deploy servers list [--config PATH]`
//! - `halite-deploy servers revoke <name> [--config PATH]`: stop accepting it (a connected
//!   host is disconnected within seconds)
//!
//! The hosts' certificate authority:
//! - `halite-deploy ca show [--config PATH]`: its fingerprint and expiry
//! - `halite-deploy ca rotate [--config PATH]`: replace it (control plane stopped): the old
//!   one is kept in `<data_dir>/ca.old-<time>/`, users, projects and history stay, and a new
//!   enrolment command is printed for every host (each picks up its new certificate on
//!   its next reconnect)
//!
//! The database (installed by install-deploy.sh, run as root):
//! - `halite-deploy migrate [--config PATH]`: apply pending migrations and exit
//! - `halite-deploy db-setup-sql`, `db-protect-sql`: the SQL the PostgreSQL superuser runs
//!   before and after migrations (roles, database, the audit log out of the control
//!   plane's reach; see `halite_db::roles`)
//!
//! Moving to PostgreSQL (once, see the migrate module):
//! - `halite-deploy migrate-from-sqlite <halite.db> [--config PATH]`: copy an installation's
//!   old SQLite database into the configured, new and empty PostgreSQL database (control
//!   plane stopped; the SQLite file isn't changed)
//!
//! Backups (see the backup module):
//! - `halite-deploy backup [--to DIR] [--keep N] [--config PATH]`: a consistent copy of the
//!   database, the CA and secret.key under DIR (default `<data_dir>/backups`), keeping the
//!   newest N (default 14); safe while serving
//! - `halite-deploy restore <backup> [--config PATH]`: verify, then restore, as root for the
//!   installed (protected) database (control plane
//!   stopped; replaced files are kept in `<data_dir>/pre-restore-<time>/`)
//!
//! Deployment chains (projects in order, e.g. QA then production; see the chains module):
//! - `halite-deploy chain add <name> <project> <project>... [--config PATH]`: 2 to 5
//!   existing projects, first stage first; a project is in at most one chain
//! - `halite-deploy chain list [--config PATH]`
//! - `halite-deploy chain remove <name> [--config PATH]`: the projects stay
//! - `halite-deploy chain gates <name> --approver admin|deployer --min-hours N [--config PATH]`:
//!   who approves promotions, and the hours (0–720) a version must be live on a stage first
//! - `halite-deploy chain auto-promote <name> on|off [--config PATH]`: versions move on by
//!   themselves once live, healthy and past the minimum time (no approval; never a major)
//!
//! Changelogs (epic E8; one per chain, or per project outside a chain; see the changelogs
//! module). `<project>` is any project sharing the changelog:
//! - `halite-deploy changelog token add <project> --name <name> [--config PATH]`: a new upload
//!   token for CI (`HALITE_CHANGELOG_TOKEN`), printed once; makes the changelog if needed
//! - `halite-deploy changelog token revoke <project> <name> [--config PATH]`
//! - `halite-deploy changelog show <project> [--config PATH]`: its tokens, releases and the
//!   latest upload failure
//! - `halite-deploy changelog reopen <project> <version> [--config PATH]`: lets CI upload a
//!   published version again
//!
//! Private container registries (to list versions):
//! - `halite-deploy registry login <host> --username <user> [--config PATH]`: reads the
//!   password or token from standard input (never the command line) and stores it sealed
//! - `halite-deploy registry logout <host> [--config PATH]`
//! - `halite-deploy registry list [--config PATH]`

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use halite_core::About;
use halite_deploy::accounts::{self, Role};
use halite_deploy::audit::{self, Event, Outcome as AuditOutcome};
use halite_deploy::ca::{Ca, unix_now};
use halite_deploy::hosts::{self, HostRow};
use halite_deploy::hub::{Hub, HubTiming};
use halite_deploy::{AppState, Config, config, db, router};
use halite_deploy_proto::ProjectName;
use tracing::{error, info};

const ABOUT: About = About::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    OpenApi,
    Check { config: PathBuf },
    Serve { config: PathBuf },
    Host { config: PathBuf, action: HostAction },
    Chain { config: PathBuf, action: ChainAction },
    Changelog { config: PathBuf, action: ChangelogAction },
    User { config: PathBuf, action: UserAction },
    Audit { config: PathBuf, limit: i64 },
    Registry { config: PathBuf, action: RegistryAction },
    Backup { config: PathBuf, to: Option<PathBuf>, keep: usize },
    Restore { config: PathBuf, from: PathBuf },
    MigrateFromSqlite { config: PathBuf, from: PathBuf },
    Migrate { config: PathBuf },
    DbSql { protect: bool },
    Ca { config: PathBuf, rotate: bool },
    Usage,
}

#[derive(Debug, PartialEq, Eq)]
enum RegistryAction {
    Login(String, String),
    Logout(String),
    List,
}

fn valid_host(h: &str) -> bool {
    !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
}

#[derive(Debug, PartialEq, Eq)]
enum UserAction {
    Add(String, Role),
    Reset(String),
    List,
    Disable(String),
    Role(String, Role),
    Owner(String),
}

#[derive(Debug, PartialEq, Eq)]
enum HostAction {
    Add(ProjectName),
    Token(ProjectName),
    List,
    Revoke(ProjectName),
}

#[derive(Debug, PartialEq, Eq)]
enum ChangelogAction {
    TokenAdd(ProjectName, ProjectName),
    TokenRevoke(ProjectName, ProjectName),
    Show(ProjectName),
    Reopen(ProjectName, String),
}

/// `changelog token add|revoke …`, `changelog show|reopen …`, with the trailing `--config PATH`.
fn parse_changelog(rest: &[String]) -> Command {
    let (words, config) = match rest {
        [words @ .., flag, path] if flag == "--config" => (words, PathBuf::from(path)),
        words => (words, PathBuf::from(config::DEFAULT_PATH)),
    };
    let name = |s: &String| s.parse::<ProjectName>().ok();
    let action = match words {
        [t, add, project, flag, n] if t == "token" && add == "add" && flag == "--name" => {
            name(project).zip(name(n)).map(|(p, n)| ChangelogAction::TokenAdd(p, n))
        }
        [t, revoke, project, n] if t == "token" && revoke == "revoke" => {
            name(project).zip(name(n)).map(|(p, n)| ChangelogAction::TokenRevoke(p, n))
        }
        [show, project] if show == "show" => name(project).map(ChangelogAction::Show),
        [reopen, project, version] if reopen == "reopen" && !version.is_empty() => {
            name(project).map(|p| ChangelogAction::Reopen(p, version.clone()))
        }
        _ => None,
    };
    action.map_or(Command::Usage, |action| Command::Changelog { config, action })
}

#[derive(Debug, PartialEq, Eq)]
enum ChainAction {
    Add(ProjectName, Vec<ProjectName>),
    List,
    Remove(ProjectName),
    Gates(ProjectName, accounts::Role, u16),
    AutoPromote(ProjectName, bool),
}

/// `chain add|list|remove …`, with the trailing `--config PATH`.
fn parse_chain(sub: &str, rest: &[String]) -> Command {
    let (words, config) = match rest {
        [words @ .., flag, path] if flag == "--config" => (words, PathBuf::from(path)),
        words => (words, PathBuf::from(config::DEFAULT_PATH)),
    };
    if sub == "auto-promote" {
        return match words {
            [name, on] if on == "on" || on == "off" => name.parse().map_or(Command::Usage, |name| {
                Command::Chain { config, action: ChainAction::AutoPromote(name, on == "on") }
            }),
            _ => Command::Usage,
        };
    }
    if sub == "gates" {
        return match words {
            [name, a, approver, h, hours] if a == "--approver" && h == "--min-hours" => {
                match (name.parse(), approver.parse::<accounts::Role>(), hours.parse::<u16>()) {
                    (Ok(name), Ok(role), Ok(hours))
                        if role != accounts::Role::Viewer
                            && hours <= halite_deploy::chains::MAX_MIN_HOURS =>
                    {
                        Command::Chain { config, action: ChainAction::Gates(name, role, hours) }
                    }
                    _ => Command::Usage,
                }
            }
            _ => Command::Usage,
        };
    }
    let names: Option<Vec<ProjectName>> = words.iter().map(|w| w.parse().ok()).collect();
    let action = match (sub, names.as_deref()) {
        ("list", Some([])) => ChainAction::List,
        ("remove", Some([name])) => ChainAction::Remove(name.clone()),
        ("add", Some([name, stages @ ..])) if stages.len() >= 2 => {
            ChainAction::Add(name.clone(), stages.to_vec())
        }
        _ => return Command::Usage,
    };
    Command::Chain { config, action }
}

/// `backup`'s `--to DIR` and `--keep N` (1–1000, default 14), and what follows them.
fn backup_options(mut rest: &[String]) -> Option<(Option<PathBuf>, usize, &[String])> {
    let (mut to, mut keep) = (None, 14);
    loop {
        match rest {
            [flag, dir, more @ ..] if flag == "--to" => (to, rest) = (Some(PathBuf::from(dir)), more),
            [flag, n, more @ ..] if flag == "--keep" => match n.parse::<usize>() {
                Ok(n) if (1..=1000).contains(&n) => (keep, rest) = (n, more),
                _ => return None,
            },
            _ => return Some((to, keep, rest)),
        }
    }
}

/// `restore <backup>` and `migrate-from-sqlite <halite.db>`: a command reading one path.
fn from_file(cmd: &str, from: &str, rest: &[String]) -> Command {
    let from = PathBuf::from(from);
    config_path(rest).map_or(Command::Usage, |config| {
        if cmd == "restore" {
            Command::Restore { config, from }
        } else {
            Command::MigrateFromSqlite { config, from }
        }
    })
}

/// The configuration file named by the trailing `--config PATH`, or the default.
fn config_path(rest: &[String]) -> Option<PathBuf> {
    match rest {
        [] => Some(PathBuf::from(config::DEFAULT_PATH)),
        [flag, path] if flag == "--config" => Some(PathBuf::from(path)),
        _ => None,
    }
}

/// The database commands: `migrate`, `db-setup-sql`, `db-protect-sql`, `restore`,
/// `migrate-from-sqlite`.
fn parse_data(args: &[String]) -> Option<Command> {
    match args {
        [cmd, rest @ ..] if cmd == "migrate" => {
            Some(config_path(rest).map_or(Command::Usage, |config| Command::Migrate { config }))
        }
        [cmd] if cmd == "db-setup-sql" || cmd == "db-protect-sql" => {
            Some(Command::DbSql { protect: cmd == "db-protect-sql" })
        }
        [cmd, ..] if cmd == "db-setup-sql" || cmd == "db-protect-sql" => Some(Command::Usage),
        [cmd, from, rest @ ..]
            if (cmd == "restore" || cmd == "migrate-from-sqlite") && !from.starts_with("--") =>
        {
            Some(from_file(cmd, from, rest))
        }
        _ => None,
    }
}

fn parse(args: &[String]) -> Command {
    if let Some(command) = parse_data(args) {
        return command;
    }
    let config = config_path;
    match args {
        [flag] if flag == "--version" || flag == "-V" => Command::Version,
        [cmd] if cmd == "openapi" => Command::OpenApi,
        [cmd, rest @ ..] if cmd == "check" => {
            config(rest).map_or(Command::Usage, |config| Command::Check { config })
        }
        [cmd, rest @ ..] if cmd == "serve" => {
            config(rest).map_or(Command::Usage, |config| Command::Serve { config })
        }
        [cmd, rest @ ..] if cmd == "audit" => {
            let (limit, rest) = match rest {
                [flag, n, rest @ ..] if flag == "--limit" => match n.parse::<i64>() {
                    Ok(n) if (1..=10_000).contains(&n) => (n, rest),
                    _ => return Command::Usage,
                },
                rest => (50, rest),
            };
            config(rest).map_or(Command::Usage, |config| Command::Audit { config, limit })
        }
        [cmd, sub, rest @ ..] if cmd == "user" => {
            let login_ok = |l: &str| l.parse::<halite_deploy_proto::Login>().is_ok();
            let (action, rest): (Option<UserAction>, &[String]) = match (sub.as_str(), rest) {
                ("list", rest) => (Some(UserAction::List), rest),
                ("add", [login, flag, role, rest @ ..]) if flag == "--role" && login_ok(login) => {
                    (role.parse().ok().map(|r| UserAction::Add(login.clone(), r)), rest)
                }
                ("reset", [login, rest @ ..]) if login_ok(login) => {
                    (Some(UserAction::Reset(login.clone())), rest)
                }
                ("disable", [login, rest @ ..]) if login_ok(login) => {
                    (Some(UserAction::Disable(login.clone())), rest)
                }
                ("role", [login, role, rest @ ..]) if login_ok(login) => {
                    (role.parse().ok().map(|r| UserAction::Role(login.clone(), r)), rest)
                }
                ("owner", [login, rest @ ..]) if login_ok(login) => {
                    (Some(UserAction::Owner(login.clone())), rest)
                }
                _ => (None, rest),
            };
            match (action, config(rest)) {
                (Some(action), Some(config)) => Command::User { config, action },
                _ => Command::Usage,
            }
        }
        // `agent` until 0.7, accepted until the next release (D106); `servers` as in the design.
        [cmd, sub, rest @ ..] if cmd == "servers" || cmd == "agent" => {
            let (action, rest) = match (sub.as_str(), rest) {
                ("list", rest) => (Some(HostAction::List), rest),
                (verb @ ("add" | "token" | "revoke"), [name, rest @ ..]) => {
                    let Ok(name) = name.parse::<ProjectName>() else { return Command::Usage };
                    let action = match verb {
                        "add" => HostAction::Add(name),
                        "token" => HostAction::Token(name),
                        _ => HostAction::Revoke(name),
                    };
                    (Some(action), rest)
                }
                _ => (None, rest),
            };
            match (action, config(rest)) {
                (Some(action), Some(config)) => Command::Host { config, action },
                _ => Command::Usage,
            }
        }
        [cmd, sub, rest @ ..] if cmd == "chain" => parse_chain(sub, rest),
        [cmd, rest @ ..] if cmd == "changelog" => parse_changelog(rest),
        [cmd, rest @ ..] if cmd == "backup" => match backup_options(rest) {
            Some((to, keep, rest)) => {
                config(rest).map_or(Command::Usage, |config| Command::Backup { config, to, keep })
            }
            None => Command::Usage,
        },
        [cmd, sub, rest @ ..] if cmd == "ca" && (sub == "show" || sub == "rotate") => {
            config(rest).map_or(Command::Usage, |config| Command::Ca { config, rotate: sub == "rotate" })
        }
        [cmd, sub, rest @ ..] if cmd == "registry" => {
            let (action, rest): (Option<RegistryAction>, &[String]) = match (sub.as_str(), rest) {
                ("list", rest) => (Some(RegistryAction::List), rest),
                ("login", [host, flag, user, rest @ ..])
                    if flag == "--username" && valid_host(host) && !user.is_empty() =>
                {
                    (Some(RegistryAction::Login(host.clone(), user.clone())), rest)
                }
                ("logout", [host, rest @ ..]) if valid_host(host) => {
                    (Some(RegistryAction::Logout(host.clone())), rest)
                }
                _ => (None, rest),
            };
            match (action, config(rest)) {
                (Some(action), Some(config)) => Command::Registry { config, action },
                _ => Command::Usage,
            }
        }
        _ => Command::Usage,
    }
}

async fn ca_command(config: &Config, rotate: bool) -> Result<(), String> {
    let describe = |ca: &Ca| {
        let until = ca
            .expires_at()
            .map_or_else(|| "unknown".to_owned(), |t| halite_deploy::backup::stamp(t)[..8].to_owned());
        format!("fingerprint {} (valid until {until})", ca.fingerprint)
    };
    if !rotate {
        let ca = Ca::load_or_create_for(&config.data_dir, &config.hosts.cert_names())
            .map_err(|e| e.to_string())?;
        println!("Hosts' CA: {}", describe(&ca));
        return Ok(());
    }
    let _lock = halite_deploy::backup::lock(&config.data_dir).map_err(|e| match e {
        halite_deploy::backup::LockError::Running { .. } => {
            "the control plane is running: stop it first (systemctl stop halite-deploy), then rotate"
                .to_owned()
        }
        other @ halite_deploy::backup::LockError::Io { .. } => other.to_string(),
    })?;
    let old =
        Ca::load_or_create_for(&config.data_dir, &config.hosts.cert_names()).map_err(|e| e.to_string())?;
    let aside = config.data_dir.join(format!("ca.old-{}", halite_deploy::backup::stamp(unix_now())));
    std::fs::rename(config.data_dir.join("ca"), &aside)
        .map_err(|e| format!("cannot move the CA aside: {e}"))?;
    let new = match Ca::load_or_create_for(&config.data_dir, &config.hosts.cert_names()) {
        Ok(ca) => ca,
        Err(e) => {
            // Put the old CA back rather than leave the control plane without one.
            let _ = std::fs::remove_dir_all(config.data_dir.join("ca"));
            let _ = std::fs::rename(&aside, config.data_dir.join("ca"));
            return Err(format!("cannot create the new CA (the old one is back in place): {e}"));
        }
    };
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    let detail = format!("{} -> {}", &old.fingerprint[..16], &new.fingerprint[..16]);
    audit_cli(&pool, "ca.rotate", "hosts CA", Some(&detail)).await;
    println!("Old CA: {}\n  kept in {}", describe(&old), aside.display());
    println!("New CA: {}\n", describe(&new));
    let hosts_now: Vec<HostRow> = hosts::list(&pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|a| a.revoked_at.is_none())
        .collect();
    if hosts_now.is_empty() {
        println!("No hosts to enrol again.");
    }
    for a in &hosts_now {
        let Ok(name) = a.name.parse::<ProjectName>() else { continue };
        let token = hosts::token(&pool, &name).await.map_err(|e| e.to_string())?;
        audit_cli(&pool, "host.token", name.as_str(), Some("ca rotation")).await;
        print_enrolment(config, &new, &name, &token);
    }
    println!(
        "Next:\n  1. Start the control plane: systemctl start halite-deploy\n  \
         2. Run each command above on its server, as root. The host picks up its new certificate\n     \
         on its next reconnect (within about a minute); no restart needed. Until then it can't connect.\n     \
         An expired command can be printed again with: halite-deploy servers token <name>\n  \
         3. When every host is back, delete {} (it holds the old CA key; the backups keep a copy).",
        aside.display()
    );
    Ok(())
}

async fn backup_command(config: &Config, to: Option<PathBuf>, keep: usize) -> Result<(), String> {
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    // Both exist once the control plane has served; before that (right after installing)
    // a backup creates them, as serving would.
    Ca::load_or_create_for(&config.data_dir, &config.hosts.cert_names()).map_err(|e| e.to_string())?;
    halite_deploy::secrets::Sealer::load_or_create(&config.data_dir).map_err(|e| e.to_string())?;
    let into = to.unwrap_or_else(|| config.data_dir.join("backups"));
    let done = halite_deploy::backup::create(config, &into, keep).map_err(|e| e.to_string())?;
    audit_cli(&pool, "backup.create", &done.display().to_string(), None).await;
    println!(
        "Backup written to {} (keeping the newest {keep}). Copy it off this server too, encrypted: it holds the CA key and secret.key.",
        done.display()
    );
    Ok(())
}

async fn migrate_command(config: &Config, from: &Path) -> Result<(), String> {
    let counts = halite_deploy::migrate::from_sqlite(config, from).await?;
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    audit_cli(&pool, "db.migrate_from_sqlite", &from.display().to_string(), None).await;
    println!("Copied {} into the PostgreSQL database:", from.display());
    for (table, rows) in counts {
        println!("  {table}: {rows}");
    }
    println!(
        "{} is unchanged (keep it until the new database has run for a while).\nStart the control plane again: systemctl start halite-deploy",
        from.display()
    );
    Ok(())
}

async fn migrate_only(config: &Config) -> Result<(), String> {
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    pool.close().await;
    println!("The database is up to date.");
    Ok(())
}

async fn restore_command(config: &Config, from: &Path) -> Result<(), String> {
    // The installed database is protected (the audit log is out of the control plane's
    // reach): only PostgreSQL's superuser replaces it, so root restores through runuser
    // and records the restore in the same transaction.
    let aside = if rustix::process::geteuid().is_root() {
        if config.database_url != config::DEFAULT_DATABASE_URL {
            return Err("as root, only the local database the installer set up can be restored; \
                        for another database_url run restore as the service user"
                .into());
        }
        let now = i64::try_from(unix_now()).unwrap_or(i64::MAX);
        let note = format!(
            "INSERT INTO audit_log (at, actor, action, target, outcome) VALUES ({now}, {}, 'backup.restore', {}, 'ok');",
            halite_db::roles::literal(&halite_deploy::audit::cli_actor()),
            halite_db::roles::literal(&from.display().to_string())
        );
        halite_deploy::backup::restore(config, from, Some((halite_db::backup::Admin::Peer, Some(&note))))
            .map_err(|e| e.to_string())?
    } else {
        let aside = halite_deploy::backup::restore(config, from, None).map_err(|e| e.to_string())?;
        let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
        audit_cli(&pool, "backup.restore", &from.display().to_string(), None).await;
        aside
    };
    println!("Restored {} into {}.", from.display(), config.data_dir.display());
    println!(
        "The database and files it replaced are in {} (restore that to go back).",
        aside.aside.display()
    );
    if let Some(kept) = &aside.kept_database {
        println!(
            "The previous database is kept as {kept}; drop it once all is well: sudo -u postgres dropdb {kept}"
        );
    }
    println!("Start the control plane again: systemctl start halite-deploy");
    Ok(())
}

async fn registry_command(config: &Config, action: RegistryAction) -> Result<(), String> {
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    match action {
        RegistryAction::Login(host, user) => {
            let keys = halite_deploy::secrets::Sealer::load_or_create(&config.data_dir)
                .map_err(|e| e.to_string())?;
            eprintln!("Password or token for {user} at {host} (read from standard input):");
            let mut secret = String::new();
            std::io::stdin().read_line(&mut secret).map_err(|e| e.to_string())?;
            let secret = secret.trim_end_matches(['\r', '\n']);
            if secret.is_empty() {
                return Err("no password or token given".into());
            }
            halite_deploy::versions::set_credentials(&pool, &keys, &host, &user, secret)
                .await
                .map_err(|e| e.to_string())?;
            audit_cli(&pool, "registry.login", &host, None).await;
            println!("Credentials for {host} stored (sealed with {}/secret.key).", config.data_dir.display());
        }
        RegistryAction::Logout(host) => {
            if halite_deploy::versions::remove_credentials(&pool, &host).await.map_err(|e| e.to_string())? {
                audit_cli(&pool, "registry.logout", &host, None).await;
                println!("Credentials for {host} removed.");
            } else {
                println!("No credentials stored for {host}.");
            }
        }
        RegistryAction::List => {
            let hosts = halite_deploy::versions::credential_hosts(&pool).await.map_err(|e| e.to_string())?;
            if hosts.is_empty() {
                println!("No registry credentials; public images need none.");
            }
            for (host, user) in hosts {
                println!("{host}: {user}");
            }
        }
    }
    Ok(())
}

fn usage() -> String {
    format!(
        "usage: {0} --version\n       {0} openapi\n       {0} check [--config PATH]\n       {0} serve [--config PATH]\n       \
         {0} servers add|token|revoke <name> [--config PATH]\n       {0} servers list [--config PATH]\n       \
         {0} chain add <name> <project> <project>... [--config PATH]   (first stage first)\n       \
         {0} chain list|remove [<name>] [--config PATH]\n       \
         {0} chain gates <name> --approver admin|deployer --min-hours N [--config PATH]   (N: 0-720)\n       \
         {0} chain auto-promote <name> on|off [--config PATH]\n       \
         {0} changelog token add <project> --name <name> [--config PATH]\n       \
         {0} changelog token revoke <project> <name> [--config PATH]\n       \
         {0} changelog show <project> [--config PATH]\n       {0} changelog reopen <project> <version> [--config PATH]\n       \
         {0} user add <login> --role admin|deployer|viewer [--config PATH]\n       \
         {0} user reset|disable <login> [--config PATH]\n       {0} user list [--config PATH]\n       \
         {0} user role <login> admin|deployer|viewer [--config PATH]\n       {0} user owner <login> [--config PATH]\n       \
         {0} audit [--limit N] [--config PATH]\n       \
         {0} registry login <host> --username <user> [--config PATH]   (secret on stdin)\n       \
         {0} registry logout <host> [--config PATH]\n       {0} registry list [--config PATH]\n       \
         {0} backup [--to DIR] [--keep N] [--config PATH]\n       {0} restore <backup dir> [--config PATH]\n       \
         {0} migrate-from-sqlite <halite.db> [--config PATH]\n       {0} migrate [--config PATH]\n       \
         {0} db-setup-sql|db-protect-sql   (for the PostgreSQL superuser, see install-deploy.sh)\n       \
         {0} ca show|rotate [--config PATH]\n(default config {1})",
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

fn check(path: &Path) -> ExitCode {
    match Config::load(path) {
        Ok(c) => {
            if let Some(id) = &c.halite_id
                && let Err(e) = id.client_secret()
            {
                eprintln!("invalid configuration in {}: halite_id.client_secret_file: {e}", path.display());
                return ExitCode::FAILURE;
            }
            if let Err(e) = c.web.frontend_secret() {
                eprintln!("invalid configuration in {}: web.frontend_secret_file: {e}", path.display());
                return ExitCode::FAILURE;
            }
            println!(
                "configuration OK: dashboard on {} ({}), data in {}{}",
                c.web.listen,
                c.web.public_url,
                c.data_dir.display(),
                c.halite_id
                    .as_ref()
                    .map_or_else(String::new, |id| format!("; sign-in through Halite ID at {}", id.issuer))
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(config: Config) -> Result<(), String> {
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&config.data_dir)
            .map_err(|e| format!("{}: {e}", config.data_dir.display()))?;
    }
    let _lock = halite_deploy::backup::lock(&config.data_dir).map_err(|e| match e {
        halite_deploy::backup::LockError::Running { path: p, .. } => {
            format!("another halite-deploy is already serving this data directory (it holds {})", p.display())
        }
        other @ halite_deploy::backup::LockError::Io { .. } => other.to_string(),
    })?;
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    let ca =
        Ca::load_or_create_for(&config.data_dir, &config.hosts.cert_names()).map_err(|e| e.to_string())?;
    let ca_fingerprint = ca.fingerprint.clone();
    let keys = halite_deploy::secrets::Sealer::load_or_create(&config.data_dir).map_err(|e| e.to_string())?;
    let hub = Hub::new(pool.clone(), std::sync::Arc::new(ca), HubTiming::default());
    let acceptor = hub.acceptor().map_err(|e| e.to_string())?;
    let host_listener = tokio::net::TcpListener::bind(config.hosts.listen)
        .await
        .map_err(|e| format!("cannot listen for hosts on {}: {e}", config.hosts.listen))?;
    let web_listener = tokio::net::TcpListener::bind(config.web.listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", config.web.listen))?;

    let sso = halite_deploy::sso::configured(config.halite_id.as_ref(), &config.web.public_url)
        .map_err(|e| format!("Halite ID sign-in: {e}"))?;
    if let Some(s) = &sso {
        tracing::info!(
            "signing in through Halite ID at {}; local admin {}",
            s.client.config().issuer,
            s.local_admin
        );
    }

    let (stop, stopping) = tokio::sync::watch::channel(false);
    let hosts_task = tokio::spawn(hub.clone().serve(host_listener, acceptor, stopping.clone()));
    let mut state =
        AppState::new(pool.clone(), ABOUT, &config.web.public_url, config.web.client_ip_header.as_deref())
            .with_hub(hub.clone())
            .with_enrolment(halite_deploy::web::Enrolment {
                address: config.hosts.address.clone(),
                ca_fingerprint: ca_fingerprint.clone(),
            })
            .with_keys(std::sync::Arc::new(keys));
    if let Some(s) = sso {
        state = state.with_sso(s);
    }
    if let Some(secret) =
        config.web.frontend_secret().map_err(|e| format!("web.frontend_secret_file: {e}"))?
    {
        state = state.with_frontend_secret(&secret);
    }
    match halite_deploy::refresh::interrupted(&pool).await {
        Ok(0) => {}
        Ok(n) => tracing::warn!("{n} data refresh(es) were interrupted by the restart"),
        Err(e) => tracing::warn!("cannot end interrupted data refreshes: {e}"),
    }
    tokio::spawn(halite_deploy::auto_promote::run(state.clone()));
    let app = router(state);
    let prune_pool = pool.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_mins(10));
        loop {
            every.tick().await;
            if let Err(e) = accounts::prune(&prune_pool).await {
                tracing::warn!("cannot prune expired sessions: {e}");
            }
        }
    });
    info!(
        "{ABOUT}: dashboard on http://{} (public {}), hosts on {} ({})",
        config.web.listen, config.web.public_url, config.hosts.listen, config.hosts.address
    );
    let mut web_stopping = stopping.clone();
    let web = axum::serve(web_listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(async move {
            let _ = web_stopping.changed().await;
        });
    let signal = async {
        wait_for_signal().await;
        let _ = stop.send(true);
    };
    let (web_result, ()) = tokio::join!(web, signal);
    web_result.map_err(|e| e.to_string())?;
    let _ = hosts_task.await;
    pool.close().await;
    info!("stopped");
    Ok(())
}

/// Prints the command an admin runs on the server to enrol it.
fn print_enrolment(config: &Config, ca: &Ca, name: &ProjectName, token: &halite_deploy_proto::Token) {
    println!(
        "On {name}, as root, within {} minutes:\n\n  halite-host enrol --server {} --token {} --ca-sha256 {}\n",
        hosts::TOKEN_LIFETIME.as_secs() / 60,
        config.hosts.address,
        token.expose(),
        ca.fingerprint
    );
}

fn ago(t: Option<i64>) -> String {
    let Some(t) = t else { return "never".into() };
    let secs = i64::try_from(unix_now()).unwrap_or(i64::MAX).saturating_sub(t).max(0);
    match secs {
        0..60 => format!("{secs} s ago"),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

fn describe(a: &HostRow) -> String {
    let state = if a.revoked_at.is_some() {
        "revoked".to_owned()
    } else if a.enrolled_at.is_none() {
        "waiting for enrolment".to_owned()
    } else {
        format!("enrolled, last seen {}", ago(a.last_seen_at))
    };
    let version = a.host_version.as_deref().map_or(String::new(), |v| format!(", host {v}"));
    let projects = if a.projects == "[]" { String::new() } else { format!(", projects {}", a.projects) };
    format!("{}: {state}{version}{projects}", a.name)
}

async fn host_command(config: &Config, action: HostAction) -> Result<(), String> {
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    let ca =
        || Ca::load_or_create_for(&config.data_dir, &config.hosts.cert_names()).map_err(|e| e.to_string());
    match action {
        HostAction::Add(name) => {
            let ca = ca()?;
            let token = hosts::add(&pool, &name).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "host.add", name.as_str(), None).await;
            println!("Host {name} added.");
            print_enrolment(config, &ca, &name, &token);
        }
        HostAction::Token(name) => {
            let ca = ca()?;
            let token = hosts::token(&pool, &name).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "host.token", name.as_str(), None).await;
            print_enrolment(config, &ca, &name, &token);
        }
        HostAction::List => {
            let all = hosts::list(&pool).await.map_err(|e| e.to_string())?;
            if all.is_empty() {
                println!("No hosts yet: add one with `halite-deploy servers add <name>`.");
            }
            for a in &all {
                println!("{}", describe(a));
            }
        }
        HostAction::Revoke(name) => {
            hosts::revoke(&pool, &name).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "host.revoke", name.as_str(), None).await;
            println!("Host {name} revoked: its certificate is no longer accepted.");
        }
    }
    pool.close().await;
    Ok(())
}

async fn chain_command(config: &Config, action: ChainAction) -> Result<(), String> {
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    match action {
        ChainAction::Add(name, stages) => {
            let stages: Vec<String> = stages.iter().map(|s| s.as_str().to_owned()).collect();
            halite_deploy::chains::add(&pool, name.as_str(), &stages).await.map_err(|e| e.to_string())?;
            let order = stages.join(" → ");
            audit_cli(&pool, "chain.add", name.as_str(), Some(&order)).await;
            println!("Chain {name} added: {order}.");
        }
        ChainAction::List => {
            let all = halite_deploy::chains::list(&pool).await.map_err(|e| e.to_string())?;
            if all.is_empty() {
                println!(
                    "No chains yet: add one with `halite-deploy chain add <name> <qa project> <production project>`."
                );
            }
            for c in &all {
                println!(
                    "{}: {} ({})",
                    c.name,
                    c.stages.join(" → "),
                    halite_deploy::chains::describe_gates(c)
                );
            }
        }
        ChainAction::Remove(name) => {
            if !halite_deploy::chains::remove(&pool, name.as_str()).await.map_err(|e| e.to_string())? {
                return Err(format!("there's no chain named {name}"));
            }
            audit_cli(&pool, "chain.remove", name.as_str(), None).await;
            println!("Chain {name} removed; its projects stay.");
        }
        ChainAction::AutoPromote(name, on) => {
            if !halite_deploy::chains::set_auto_promote(&pool, name.as_str(), on)
                .await
                .map_err(|e| e.to_string())?
            {
                return Err(format!("there's no chain named {name}"));
            }
            audit_cli(&pool, "chain.auto_promote", name.as_str(), Some(if on { "on" } else { "off" })).await;
            if on {
                println!("Chain {name} now promotes automatically: no approval, never a major version.");
            } else {
                println!("Chain {name} no longer promotes automatically.");
            }
        }
        ChainAction::Gates(name, approver, hours) => {
            if !halite_deploy::chains::set_gates(&pool, name.as_str(), approver, hours)
                .await
                .map_err(|e| e.to_string())?
            {
                return Err(format!("there's no chain named {name}"));
            }
            let detail = format!("approver {}, minimum {hours} h", approver.as_str());
            audit_cli(&pool, "chain.gates", name.as_str(), Some(&detail)).await;
            println!(
                "Chain {name}: promotions approved by {}s and up, {hours} h on each stage first.",
                approver.as_str()
            );
        }
    }
    pool.close().await;
    Ok(())
}

async fn changelog_command(config: &Config, action: ChangelogAction) -> Result<(), String> {
    use halite_deploy::changelogs;
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    let existing = async |project: &ProjectName| -> Result<changelogs::Changelog, String> {
        changelogs::of_project(&pool, project.as_str()).await.map_err(|e| e.to_string())?.ok_or_else(|| {
            format!("{project} has no changelog yet: make one with `changelog token add {project} --name ci`")
        })
    };
    match action {
        ChangelogAction::TokenAdd(project, name) => {
            let c =
                changelogs::ensure_for_project(&pool, project.as_str()).await.map_err(|e| e.to_string())?;
            let secret = changelogs::add_upload_token(&pool, c.id, name.as_str(), &audit::cli_actor())
                .await
                .map_err(|e| match e {
                    sqlx::Error::Database(d) if d.is_unique_violation() => {
                        format!("changelog {} already has a token named {name}; revoke it first", c.slug)
                    }
                    e => e.to_string(),
                })?;
            audit_cli(&pool, "changelog.token_add", &format!("changelog {}", c.slug), Some(name.as_str()))
                .await;
            println!(
                "Upload token {name} for changelog {} ({}). It's shown only now: store it in your CI's secrets as \
                 HALITE_CHANGELOG_TOKEN.\n\n  {secret}\n\nThen, in CI after tagging:\n  \
                 halite-changelog publish --changelog {} --server {}\n",
                c.slug,
                c.projects.join(", "),
                c.slug,
                config.web.public_url
            );
        }
        ChangelogAction::TokenRevoke(project, name) => {
            let c = existing(&project).await?;
            if !changelogs::revoke_token(&pool, c.id, "upload", name.as_str())
                .await
                .map_err(|e| e.to_string())?
            {
                return Err(format!("changelog {} has no live token named {name}", c.slug));
            }
            audit_cli(&pool, "changelog.token_revoke", &format!("changelog {}", c.slug), Some(name.as_str()))
                .await;
            println!("Token {name} revoked: uploads with it are refused from now on.");
        }
        ChangelogAction::Show(project) => {
            let c = existing(&project).await?;
            println!("Changelog {}: {}", c.slug, c.projects.join(" → "));
            let tokens = changelogs::tokens(&pool, c.id).await.map_err(|e| e.to_string())?;
            if tokens.is_empty() {
                println!("  No tokens.");
            }
            for (kind, name, by, _, used) in tokens {
                println!("  {kind} token {name}, made by {by}, last used {}", ago(used));
            }
            let releases = changelogs::releases(&pool, c.id).await.map_err(|e| e.to_string())?;
            if releases.is_empty() {
                println!("  No releases uploaded yet.");
            }
            for r in releases {
                let reopened = if r.reopened_at.is_some() { ", reopened" } else { "" };
                println!(
                    "  {} ({}): {} entries, {} breaking, uploaded {} by {}{reopened}",
                    r.version,
                    r.date.as_deref().unwrap_or("no date"),
                    r.entries,
                    r.breaking,
                    ago(Some(r.uploaded_at)),
                    r.uploaded_by
                );
            }
            if let Some(f) = changelogs::last_failure(&pool, c.id).await.map_err(|e| e.to_string())? {
                println!(
                    "  The changelog for {} wasn't uploaded ({}): {}",
                    f.version,
                    ago(Some(f.at)),
                    f.reason
                );
            }
        }
        ChangelogAction::Reopen(project, version) => {
            let c = existing(&project).await?;
            if !changelogs::reopen(&pool, c.id, &version).await.map_err(|e| e.to_string())? {
                return Err(format!("changelog {} has no version {version}", c.slug));
            }
            audit_cli(&pool, "changelog.reopen", &format!("changelog {}", c.slug), Some(&version)).await;
            println!("{version} reopened: CI's next upload of it replaces it.");
        }
    }
    pool.close().await;
    Ok(())
}

/// Records a command-line administration event.
async fn audit_cli(pool: &sqlx::PgPool, action: &str, target: &str, detail: Option<&str>) {
    let actor = audit::cli_actor();
    let e = Event {
        actor: &actor,
        action,
        target: Some(target),
        outcome: AuditOutcome::Ok,
        address: None,
        detail,
    };
    audit::record(pool, e).await;
}

async fn user_command(config: &Config, action: UserAction) -> Result<(), String> {
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    let link = |token: &str| format!("{}/setup/{token}", config.web.public_url);
    let hours = accounts::SETUP_LIFETIME.as_secs() / 3600;
    match action {
        UserAction::Add(login, role) => {
            let token = accounts::add(&pool, &login, role).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "user.add", &login, Some(role.as_str())).await;
            println!(
                "User {login} added ({}). Send them this link, valid {hours} hour(s), to choose a password and set up two-factor:\n\n  {}\n",
                role.as_str(),
                link(&token)
            );
        }
        UserAction::Reset(login) => {
            let token = accounts::reset(&pool, &login).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "user.reset", &login, None).await;
            println!(
                "{login}'s password and two-factor were cleared and their sessions ended. New setup link, valid {hours} hour(s):\n\n  {}\n",
                link(&token)
            );
        }
        UserAction::List => {
            let all = accounts::list(&pool).await.map_err(|e| e.to_string())?;
            if all.is_empty() {
                println!("No users yet: add one with `halite-deploy user add <login> --role admin`.");
            }
            for u in all {
                let state = if u.disabled_at.is_some() {
                    "disabled"
                } else if u.ready {
                    "active"
                } else {
                    "setup pending"
                };
                let owner = if u.owner { " (owner)" } else { "" };
                println!("{}: {}{owner}, {state}", u.login, u.role);
            }
        }
        UserAction::Disable(login) => {
            accounts::disable(&pool, &login).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "user.disable", &login, None).await;
            println!("{login} disabled and signed out everywhere (re-enable with `user reset`).");
        }
        // The server's command line can do what the owner does, including recovering
        // ownership if the owner's account is lost.
        UserAction::Role(login, role) => {
            let target = accounts::find(&pool, &login).await.map_err(|e| e.to_string())?;
            if role != Role::Admin
                && target.role() == Role::Admin
                && target.disabled_at.is_none()
                && accounts::active_admins(&pool).await.map_err(|e| e.to_string())? <= 1
            {
                return Err(format!("{login} is the last admin"));
            }
            accounts::set_role(&pool, &login, role).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "user.role", &login, Some(role.as_str())).await;
            println!("{login} is now {}.", role.as_str());
        }
        UserAction::Owner(login) => {
            accounts::transfer_ownership(&pool, &login).await.map_err(|e| e.to_string())?;
            audit_cli(&pool, "user.owner", &login, None).await;
            println!("{login} is now the owner: they make, change, reset and disable admins.");
        }
    }
    pool.close().await;
    Ok(())
}

async fn audit_command(config: &Config, limit: i64) -> Result<(), String> {
    let pool = db::open(&config.data_dir, &config.database_url).await.map_err(|e| e.to_string())?;
    let entries = audit::recent(&pool, limit).await.map_err(|e| e.to_string())?;
    for e in entries.iter().rev() {
        let when = ago(Some(e.at));
        let target = e.target.as_deref().map_or(String::new(), |t| format!(" {t}"));
        let from = e.address.as_deref().map_or(String::new(), |a| format!(" from {a}"));
        let detail = e.detail.as_deref().map_or(String::new(), |d| format!(" ({d})"));
        println!("#{} {when}: {} {}{target} {}{from}{detail}", e.id, e.actor, e.action, e.outcome);
    }
    if entries.is_empty() {
        println!("The audit log is empty.");
    }
    pool.close().await;
    Ok(())
}

/// Refuses to run admin commands as root when the data directory belongs to another user
/// (the service account): files root created there would lock the service out.
fn wrong_user(data_dir: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let owner = std::fs::metadata(data_dir).ok()?.uid();
    let me = rustix::process::geteuid().as_raw();
    (me != owner).then(|| {
        format!(
            "{} belongs to another user (uid {owner}); run admin commands as that user, e.g. `sudo -u halite-deploy halite-deploy ...`",
            data_dir.display()
        )
    })
}

/// [`admin`], but also as root (a restore of the protected database needs root).
fn admin_or_root<F, Fut>(path: &Path, command: F) -> ExitCode
where
    F: FnOnce(Config) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    run_admin(path, command, rustix::process::geteuid().is_root())
}

/// Loads the configuration and runs an admin command on a small runtime.
fn admin<F, Fut>(path: &Path, command: F) -> ExitCode
where
    F: FnOnce(Config) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    run_admin(path, command, false)
}

fn run_admin<F, Fut>(path: &Path, command: F, any_user: bool) -> ExitCode
where
    F: FnOnce(Config) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let config = match Config::load(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(problem) = (!any_user).then(|| wrong_user(&config.data_dir)).flatten() {
        eprintln!("{problem}");
        return ExitCode::FAILURE;
    }
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| rt.block_on(command(config)));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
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
        Command::OpenApi => {
            print!("{}", halite_deploy::api::openapi_json());
            ExitCode::SUCCESS
        }
        Command::Check { config } => check(&config),
        Command::Serve { config } => {
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_max_level(log_level())
                .with_target(false)
                .init();
            let config = match Config::load(&config) {
                Ok(c) => c,
                Err(e) => {
                    error!("{e}");
                    return ExitCode::FAILURE;
                }
            };
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    error!("cannot start the runtime: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match runtime.block_on(serve(config)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    error!("{e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Audit { config, limit } => admin(&config, |c| async move { audit_command(&c, limit).await }),
        Command::User { config, action } => admin(&config, |c| async move { user_command(&c, action).await }),
        Command::Host { config, action } => admin(&config, |c| async move { host_command(&c, action).await }),
        Command::Chain { config, action } => {
            admin(&config, |c| async move { chain_command(&c, action).await })
        }
        Command::Changelog { config, action } => {
            admin(&config, |c| async move { changelog_command(&c, action).await })
        }
        Command::Backup { config, to, keep } => {
            admin(&config, |c| async move { backup_command(&c, to, keep).await })
        }
        Command::Ca { config, rotate } => admin(&config, |c| async move { ca_command(&c, rotate).await }),
        Command::Restore { config, from } => {
            admin_or_root(&config, |c| async move { restore_command(&c, &from).await })
        }
        Command::Migrate { config } => admin(&config, |c| async move { migrate_only(&c).await }),
        Command::DbSql { protect } => {
            let roles = halite_deploy::backup::ROLES;
            print!("{}", if protect { roles.protect_script() } else { roles.setup_sql() });
            ExitCode::SUCCESS
        }
        Command::Registry { config, action } => {
            admin(&config, |c| async move { registry_command(&c, action).await })
        }
        Command::MigrateFromSqlite { config, from } => {
            admin(&config, |c| async move { migrate_command(&c, &from).await })
        }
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
    fn parses_the_changelog_commands() {
        let c = PathBuf::from(config::DEFAULT_PATH);
        let n = |s: &str| s.parse::<ProjectName>().unwrap();
        assert_eq!(
            parse(&args(&["changelog", "token", "add", "shop-prod", "--name", "ci"])),
            Command::Changelog {
                config: c.clone(),
                action: ChangelogAction::TokenAdd(n("shop-prod"), n("ci"))
            }
        );
        assert_eq!(
            parse(&args(&["changelog", "token", "revoke", "shop-prod", "ci", "--config", "/a"])),
            Command::Changelog {
                config: PathBuf::from("/a"),
                action: ChangelogAction::TokenRevoke(n("shop-prod"), n("ci"))
            }
        );
        assert_eq!(
            parse(&args(&["changelog", "show", "solo"])),
            Command::Changelog { config: c.clone(), action: ChangelogAction::Show(n("solo")) }
        );
        assert_eq!(
            parse(&args(&["changelog", "reopen", "solo", "v1.0.0"])),
            Command::Changelog { config: c, action: ChangelogAction::Reopen(n("solo"), "v1.0.0".into()) }
        );
        for bad in [
            &["changelog"][..],
            &["changelog", "token", "add", "shop-prod"],
            &["changelog", "token", "add", "Shop", "--name", "ci"],
            &["changelog", "show"],
        ] {
            assert_eq!(parse(&args(bad)), Command::Usage, "{bad:?}");
        }
    }

    #[test]
    fn parses_the_commands() {
        let default = PathBuf::from(config::DEFAULT_PATH);
        assert_eq!(parse(&args(&["--version"])), Command::Version);
        assert_eq!(parse(&args(&["serve"])), Command::Serve { config: default.clone() });
        assert_eq!(parse(&args(&["check"])), Command::Check { config: default });
        assert_eq!(
            parse(&args(&["serve", "--config", "/a"])),
            Command::Serve { config: PathBuf::from("/a") }
        );
        assert_eq!(
            parse(&args(&["servers", "add", "prod", "--config", "/a"])),
            Command::Host { config: PathBuf::from("/a"), action: HostAction::Add("prod".parse().unwrap()) }
        );
        assert_eq!(
            parse(&args(&["registry", "login", "ghcr.io", "--username", "bot"])),
            Command::Registry {
                config: PathBuf::from(config::DEFAULT_PATH),
                action: RegistryAction::Login("ghcr.io".into(), "bot".into())
            }
        );
        assert_eq!(
            parse(&args(&["registry", "login", "ghcr.io", "--username", "bot", "secret"])),
            Command::Usage
        );
        assert_eq!(parse(&args(&["registry", "logout", "bad host"])), Command::Usage);
        assert_eq!(
            parse(&args(&["backup", "--keep", "3", "--to", "/b"])),
            Command::Backup {
                config: PathBuf::from(config::DEFAULT_PATH),
                to: Some(PathBuf::from("/b")),
                keep: 3
            }
        );
        assert_eq!(parse(&args(&["backup", "--keep", "0"])), Command::Usage);
        assert_eq!(
            parse(&args(&["restore", "/b/20261128T101500Z", "--config", "/c"])),
            Command::Restore { config: PathBuf::from("/c"), from: PathBuf::from("/b/20261128T101500Z") }
        );
        assert_eq!(parse(&args(&["restore"])), Command::Usage);
        assert_eq!(
            parse(&args(&["migrate-from-sqlite", "/var/lib/halite-deploy/halite.db"])),
            Command::MigrateFromSqlite {
                config: PathBuf::from(config::DEFAULT_PATH),
                from: PathBuf::from("/var/lib/halite-deploy/halite.db")
            }
        );
        assert_eq!(parse(&args(&["migrate-from-sqlite", "--config", "/c"])), Command::Usage);
        assert_eq!(
            parse(&args(&["migrate", "--config", "/c"])),
            Command::Migrate { config: PathBuf::from("/c") }
        );
        assert_eq!(parse(&args(&["db-protect-sql"])), Command::DbSql { protect: true });
        assert_eq!(parse(&args(&["db-setup-sql", "--config", "/c"])), Command::Usage);
        assert_eq!(
            parse(&args(&["ca", "rotate"])),
            Command::Ca { config: PathBuf::from(config::DEFAULT_PATH), rotate: true }
        );
        assert_eq!(
            parse(&args(&["ca", "show", "--config", "/c"])),
            Command::Ca { config: PathBuf::from("/c"), rotate: false }
        );
        assert_eq!(parse(&args(&["ca", "burn"])), Command::Usage);
        assert_eq!(
            parse(&args(&["servers", "list"])),
            Command::Host { config: PathBuf::from(config::DEFAULT_PATH), action: HostAction::List }
        );
        assert_eq!(
            parse(&args(&["agent", "list"])),
            Command::Host { config: PathBuf::from(config::DEFAULT_PATH), action: HostAction::List },
            "the 0.7 name, for one release"
        );
        for bad in [
            &[][..],
            &["run"],
            &["serve", "x"],
            &["--version", "x"],
            &["servers"],
            &["servers", "add"],
            &["servers", "add", "Bad Name"],
            &["servers", "remove", "x"],
            &["servers", "list", "x"],
        ] {
            assert_eq!(parse(&args(bad)), Command::Usage, "{bad:?}");
        }
        assert!(usage().contains("serve [--config PATH]"));
    }

    #[test]
    fn parses_the_chain_commands() {
        let names = |l: &[&str]| l.iter().map(|n| n.parse().unwrap()).collect::<Vec<ProjectName>>();
        assert_eq!(
            parse(&args(&["chain", "add", "vclubroom", "vclubroom-qa", "vclubroom-prod", "--config", "/c"])),
            Command::Chain {
                config: PathBuf::from("/c"),
                action: ChainAction::Add(
                    "vclubroom".parse().unwrap(),
                    names(&["vclubroom-qa", "vclubroom-prod"])
                )
            }
        );
        assert_eq!(
            parse(&args(&["chain", "remove", "vclubroom"])),
            Command::Chain {
                config: PathBuf::from(config::DEFAULT_PATH),
                action: ChainAction::Remove("vclubroom".parse().unwrap())
            }
        );
        assert_eq!(
            parse(&args(&["chain", "list", "--config", "/c"])),
            Command::Chain { config: PathBuf::from("/c"), action: ChainAction::List }
        );
        assert_eq!(
            parse(&args(&[
                "chain",
                "gates",
                "app",
                "--approver",
                "deployer",
                "--min-hours",
                "24",
                "--config",
                "/c"
            ])),
            Command::Chain {
                config: PathBuf::from("/c"),
                action: ChainAction::Gates("app".parse().unwrap(), accounts::Role::Deployer, 24)
            }
        );
        assert_eq!(
            parse(&args(&["chain", "auto-promote", "app", "on"])),
            Command::Chain {
                config: PathBuf::from(config::DEFAULT_PATH),
                action: ChainAction::AutoPromote("app".parse().unwrap(), true)
            }
        );
        for bad in [
            &["chain", "auto-promote", "app", "yes"][..],
            &["chain", "gates", "app", "--approver", "viewer", "--min-hours", "0"],
            &["chain", "gates", "app", "--approver", "admin", "--min-hours", "721"],
            &["chain", "gates", "app", "--approver", "admin"],
        ] {
            assert_eq!(parse(&args(bad)), Command::Usage, "{bad:?}");
        }
        for bad in [
            &["chain", "add", "vclubroom", "only-one"][..],
            &["chain", "add", "vclubroom", "qa", "Bad Name"],
            &["chain", "list", "x"],
            &["chain", "remove"],
            &["chain", "drop", "x"],
            &["chain", "add", "vclubroom", "qa", "prod", "--config"],
        ] {
            assert_eq!(parse(&args(bad)), Command::Usage, "{bad:?}");
        }
    }
}
