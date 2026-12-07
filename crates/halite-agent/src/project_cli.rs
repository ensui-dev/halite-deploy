//! `halite-agent project add|set|remove|list` (epic Halite Fleet F1, story S1): changing
//! the projects in the config file from the command line, as root.
//!
//! Every change is checked like `halite-agent check` before anything is written, and the
//! file is replaced atomically, so a refused change leaves it exactly as it was. Comments
//! and the layout of the rest of the file are kept. The command line then reloads the
//! agent (`systemctl reload halite-agent`).

use std::fmt::Write as _;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use halite_deploy_proto::ProjectName;
use serde_json::json;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

use crate::config::{self, Config};

/// The settings `add` and `set` can change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// `--script PATH`.
    pub script: Option<String>,
    /// `--image REF`, repeatable: replaces the whole list.
    pub images: Option<Vec<String>>,
    /// `--display-name TEXT`.
    pub display_name: Option<String>,
    /// `--description TEXT`.
    pub description: Option<String>,
    /// `--timeout 45m`.
    pub timeout: Option<String>,
    /// `--clear KEY`, repeatable: `images`, `display_name`, `description` or `timeout`.
    pub clear: Vec<String>,
}

/// One `halite-agent project` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// `project list [--json]`.
    List {
        /// Machine-readable output.
        json: bool,
    },
    /// `project add <name> --script PATH …`.
    Add {
        /// The new project.
        name: ProjectName,
        /// Its settings.
        changes: Changes,
    },
    /// `project set <name> …`.
    Set {
        /// The project to change.
        name: ProjectName,
        /// What to change.
        changes: Changes,
    },
    /// `project remove <name> [--yes]`.
    Remove {
        /// The project to remove.
        name: ProjectName,
        /// Skip the question (for scripts).
        yes: bool,
    },
}

/// A parsed `halite-agent project …` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// The config file.
    pub config: PathBuf,
    /// What to do.
    pub op: Op,
}

/// Keys `--clear` accepts.
pub const CLEARABLE: [&str; 4] = ["images", "display_name", "description", "timeout"];

/// The usage lines for `halite-agent project`.
pub const USAGE: &str = "project list [--json] [--config PATH]\n       \
     {0} project add <name> --script PATH [--image REF]… [--display-name TEXT] [--description TEXT] [--timeout 30m] [--config PATH]\n       \
     {0} project set <name> [--script PATH] [--image REF]… [--display-name TEXT] [--description TEXT] [--timeout 30m] [--clear KEY]… [--config PATH]\n       \
     {0} project remove <name> [--yes] [--config PATH]";

/// Parses the arguments after `project`.
///
/// # Errors
/// What's wrong with them, as a sentence.
pub fn parse(args: &[String]) -> Result<Invocation, String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err("project needs list, add, set or remove".into());
    };
    let mut config = PathBuf::from(config::DEFAULT_PATH);
    let mut positional = Vec::new();
    let mut changes = Changes::default();
    let (mut json, mut yes) = (false, false);
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{arg} needs a value"));
        let edits = matches!(sub.as_str(), "add" | "set");
        match arg.as_str() {
            "--config" => config = PathBuf::from(value()?),
            "--json" if sub == "list" => json = true,
            "--yes" if sub == "remove" => yes = true,
            "--script" if edits => changes.script = Some(value()?),
            "--image" if edits => changes.images.get_or_insert_with(Vec::new).push(value()?),
            "--display-name" if edits => changes.display_name = Some(value()?),
            "--description" if edits => changes.description = Some(value()?),
            "--timeout" if edits => changes.timeout = Some(value()?),
            "--clear" if sub == "set" => {
                let key = value()?.replace('-', "_");
                if !CLEARABLE.contains(&key.as_str()) {
                    return Err(format!("--clear takes one of {}", CLEARABLE.join(", ")));
                }
                changes.clear.push(key);
            }
            a if a.starts_with('-') => return Err(format!("unknown option {a} for project {sub}")),
            a => positional.push(a.to_owned()),
        }
    }
    let name = || -> Result<ProjectName, String> {
        match positional.as_slice() {
            [one] => one.parse().map_err(|e: halite_deploy_proto::InvalidValue| e.to_string()),
            _ => Err(format!("project {sub} needs one project name")),
        }
    };
    let op = match sub.as_str() {
        "list" if positional.is_empty() => Op::List { json },
        "list" => return Err("project list takes no project name".into()),
        "add" => {
            if changes.script.is_none() {
                return Err("project add needs --script PATH".into());
            }
            Op::Add { name: name()?, changes }
        }
        "set" => {
            if changes == Changes::default() {
                return Err("project set needs something to change, like --timeout 45m".into());
            }
            Op::Set { name: name()?, changes }
        }
        "remove" => Op::Remove { name: name()?, yes },
        other => return Err(format!("project {other}? Use list, add, set or remove")),
    };
    Ok(Invocation { config, op })
}

/// Lists the projects, as text or JSON.
#[must_use]
pub fn list(config: &Config, json: bool) -> String {
    if json {
        let projects: Vec<_> = config
            .projects
            .iter()
            .map(|p| {
                json!({
                    "name": p.name.as_str(),
                    "display_name": p.display_name.as_ref().map(halite_deploy_proto::DisplayName::as_str),
                    "description": p.description.as_ref().map(halite_deploy_proto::Description::as_str),
                    "script": p.script.display().to_string(),
                    "timeout_s": p.timeout().as_secs(),
                    "images": p.images.iter().map(ToString::to_string).collect::<Vec<_>>(),
                })
            })
            .collect();
        return serde_json::to_string_pretty(&projects).unwrap_or_default();
    }
    if config.projects.is_empty() {
        return format!(
            "There are no projects on {} yet. Add one with: sudo halite-agent project add <name> --script PATH",
            config.server.name
        );
    }
    let mut out = format!("Projects on {}:\n", config.server.name);
    for p in &config.projects {
        out.push_str(p.name.as_str());
        if let Some(d) = &p.display_name {
            let _ = write!(out, " ({d})");
        }
        let _ = write!(out, ": {}, timeout {}", p.script.display(), duration_text(p.timeout()));
        if !p.images.is_empty() {
            let images: Vec<String> = p.images.iter().map(ToString::to_string).collect();
            let _ = write!(out, ", images {}", images.join(", "));
        }
        out.push('\n');
    }
    out.trim_end().to_owned()
}

fn duration_text(d: std::time::Duration) -> String {
    let s = d.as_secs();
    if s.is_multiple_of(3600) {
        format!("{}h", s / 3600)
    } else if s.is_multiple_of(60) {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// Applies a change to the config file's text and checks the result. Returns the new text
/// and what changed, in words.
///
/// # Errors
/// Sentences saying why nothing was changed.
pub fn edit(text: &str, op: &Op) -> Result<(String, String), Vec<String>> {
    let mut doc: DocumentMut =
        text.parse().map_err(|e| vec![format!("the config file isn't valid TOML: {e}")])?;
    let names = project_names(&doc);
    let (name, summary) = match op {
        Op::List { .. } => return Ok((text.to_owned(), String::new())),
        Op::Add { name, changes } => {
            if names.iter().any(|n| n == name.as_str()) {
                return Err(vec![format!("There's already a project called {name} on this server.")]);
            }
            let mut table = Table::new();
            table["name"] = value(name.as_str());
            table["driver"] = value("script");
            apply(&mut table, changes);
            projects_mut(&mut doc).push(table);
            (name, format!("Added {name}."))
        }
        Op::Set { name, changes } => {
            let Some(table) = find_mut(&mut doc, name) else {
                return Err(vec![unknown(name, &names)]);
            };
            let before = table.clone();
            apply(table, changes);
            let described = describe(&before, table);
            if described.is_empty() {
                return Err(vec![format!("{name} already has those settings: nothing to change.")]);
            }
            (name, format!("Changed {name}: {}.", described.join(", ")))
        }
        Op::Remove { name, .. } => {
            let projects = projects_mut(&mut doc);
            let Some(i) =
                projects.iter().position(|t| t.get("name").and_then(Item::as_str) == Some(name.as_str()))
            else {
                return Err(vec![unknown(name, &names)]);
            };
            projects.remove(i);
            if projects.is_empty() {
                doc.remove("project");
            }
            (name, format!("Removed {name}."))
        }
    };
    let new = doc.to_string();
    let problems = match Config::parse(&new) {
        Ok(c) => c.validate(),
        Err(e) => vec![e],
    };
    if problems.is_empty() {
        Ok((new, summary))
    } else {
        let mut lines: Vec<String> =
            problems.iter().map(|p| format!("{}.", p.trim_end_matches('.'))).collect();
        lines[0] = format!("{name} wasn't changed: {}", lines[0]);
        lines.push("Nothing else was changed.".into());
        Err(lines)
    }
}

fn unknown(name: &ProjectName, names: &[String]) -> String {
    if names.is_empty() {
        format!("There's no project called {name} on this server, and no projects yet.")
    } else {
        format!("There's no project called {name} on this server. Projects: {}.", names.join(", "))
    }
}

fn project_names(doc: &DocumentMut) -> Vec<String> {
    doc.get("project").and_then(Item::as_array_of_tables).map_or_else(Vec::new, |a| {
        a.iter().filter_map(|t| t.get("name").and_then(Item::as_str).map(str::to_owned)).collect()
    })
}

fn projects_mut(doc: &mut DocumentMut) -> &mut ArrayOfTables {
    if doc.get("project").and_then(Item::as_array_of_tables).is_none() {
        doc["project"] = Item::ArrayOfTables(ArrayOfTables::new());
    }
    doc["project"].as_array_of_tables_mut().expect("just made an array of tables")
}

fn find_mut<'a>(doc: &'a mut DocumentMut, name: &ProjectName) -> Option<&'a mut Table> {
    doc.get_mut("project")?
        .as_array_of_tables_mut()?
        .iter_mut()
        .find(|t| t.get("name").and_then(Item::as_str) == Some(name.as_str()))
}

fn apply(table: &mut Table, changes: &Changes) {
    for (key, new) in [
        ("script", &changes.script),
        ("display_name", &changes.display_name),
        ("description", &changes.description),
        ("timeout", &changes.timeout),
    ] {
        if let Some(v) = new {
            table[key] = value(v.as_str());
        }
    }
    if let Some(images) = &changes.images {
        table["images"] = value(images.iter().map(String::as_str).collect::<Array>());
    }
    for key in &changes.clear {
        table.remove(key);
    }
}

/// "timeout 30m → 45m" for each key that changed.
fn describe(before: &Table, after: &Table) -> Vec<String> {
    ["script", "display_name", "description", "timeout", "images"]
        .into_iter()
        .filter_map(|key| {
            let show = |t: &Table| match t.get(key) {
                None if key == "timeout" => "30m (default)".to_owned(),
                None => "none".to_owned(),
                Some(item) => item.as_str().map_or_else(|| item.to_string().trim().to_owned(), str::to_owned),
            };
            let (old, new) = (show(before), show(after));
            (old != new).then(|| format!("{} {old} → {new}", key.replace('_', " ")))
        })
        .collect()
}

/// Replaces the file with `text` atomically, keeping its permissions: a new file next to it,
/// flushed to disk, renamed over it.
///
/// # Errors
/// The I/O error, as a sentence; the file is unchanged.
pub fn write_atomically(path: &Path, text: &str) -> Result<(), String> {
    let mode = std::fs::metadata(path).map_or(0o600, |m| m.permissions().mode() & 0o7777);
    let tmp = path.with_extension(format!("toml.new-{}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        if let Some(dir) = path.parent() {
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    })();
    result.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot write {}: {e}. Nothing was changed.", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn script(dir: &Path) -> String {
        let path = dir.join("deploy.sh");
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    const SERVER: &str = "# The control plane.\n[server]\naddress = \"halite.example.net:7443\"\nname = \"prod\"\nca = \"/etc/halite-agent/ca.pem\"\ncert = \"/etc/halite-agent/agent.pem\"\nkey = \"/etc/halite-agent/agent.key\"\n";

    #[test]
    fn parses_the_project_commands() {
        let add = parse(&args(&[
            "add",
            "site",
            "--script",
            "/s.sh",
            "--image",
            "ghcr.io/a/b",
            "--image",
            "ghcr.io/a/c",
        ]))
        .unwrap();
        let Op::Add { changes, .. } = add.op else { panic!() };
        assert_eq!(changes.images.unwrap(), ["ghcr.io/a/b", "ghcr.io/a/c"]);
        assert!(parse(&args(&["add", "site"])).unwrap_err().contains("--script"));
        assert!(parse(&args(&["set", "site"])).unwrap_err().contains("something to change"));
        assert!(parse(&args(&["set", "site", "--clear", "script"])).unwrap_err().contains("--clear takes"));
        let set = parse(&args(&["set", "site", "--clear", "display-name", "--config", "/c.toml"])).unwrap();
        assert_eq!(set.config, PathBuf::from("/c.toml"));
        assert!(matches!(
            parse(&args(&["remove", "site", "--yes"])).unwrap().op,
            Op::Remove { yes: true, .. }
        ));
        assert!(matches!(parse(&args(&["list", "--json"])).unwrap().op, Op::List { json: true }));
        assert!(parse(&args(&["remove", "site", "--json"])).is_err());
        assert!(parse(&args(&["frobnicate"])).is_err());
    }

    #[test]
    fn adds_changes_and_removes_projects_keeping_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let s = script(dir.path());
        let changes = Changes { script: Some(s.clone()), ..Changes::default() };
        let (text, said) = edit(SERVER, &Op::Add { name: "site".parse().unwrap(), changes }).unwrap();
        assert_eq!(said, "Added site.");
        assert!(text.starts_with("# The control plane.\n[server]"), "comments and layout kept:\n{text}");

        let set = Changes {
            timeout: Some("45m".into()),
            images: Some(vec!["ghcr.io/a/site".into()]),
            ..Changes::default()
        };
        let (text, said) =
            edit(&text, &Op::Set { name: "site".parse().unwrap(), changes: set.clone() }).unwrap();
        assert_eq!(said, r#"Changed site: timeout 30m (default) → 45m, images none → ["ghcr.io/a/site"]."#);
        let c = Config::parse(&text).unwrap();
        assert_eq!(c.projects[0].timeout(), std::time::Duration::from_mins(45));
        assert!(
            edit(&text, &Op::Set { name: "site".parse().unwrap(), changes: set }).unwrap_err()[0]
                .contains("nothing to change")
        );

        let clear = Changes { clear: vec!["timeout".into()], ..Changes::default() };
        let (text, said) = edit(&text, &Op::Set { name: "site".parse().unwrap(), changes: clear }).unwrap();
        assert_eq!(said, "Changed site: timeout 45m → 30m (default).");

        let gone = edit(&text, &Op::Remove { name: "nope".parse().unwrap(), yes: true }).unwrap_err();
        assert_eq!(gone, ["There's no project called nope on this server. Projects: site."]);
        let (text, said) = edit(&text, &Op::Remove { name: "site".parse().unwrap(), yes: true }).unwrap();
        assert_eq!(said, "Removed site.");
        assert_eq!(Config::parse(&text).unwrap().projects, []);
        assert!(text.starts_with("# The control plane."), "{text}");
    }

    #[test]
    fn a_change_that_fails_the_check_changes_nothing() {
        let bad = Changes { script: Some("/nonexistent/deploy.sh".into()), ..Changes::default() };
        let refused = edit(SERVER, &Op::Add { name: "site".parse().unwrap(), changes: bad }).unwrap_err();
        assert!(refused[0].starts_with("site wasn't changed: "), "{refused:?}");
        assert_eq!(refused.last().unwrap(), "Nothing else was changed.");

        let dir = tempfile::tempdir().unwrap();
        let ok = Changes { script: Some(script(dir.path())), ..Changes::default() };
        let (text, _) =
            edit(SERVER, &Op::Add { name: "site".parse().unwrap(), changes: ok.clone() }).unwrap();
        assert!(
            edit(&text, &Op::Add { name: "site".parse().unwrap(), changes: ok }).unwrap_err()[0]
                .contains("already")
        );
        let image = Changes { images: Some(vec!["NOT AN IMAGE".into()]), ..Changes::default() };
        assert!(edit(&text, &Op::Set { name: "site".parse().unwrap(), changes: image }).is_err());
        let timeout = Changes { timeout: Some("soon".into()), ..Changes::default() };
        assert!(edit(&text, &Op::Set { name: "site".parse().unwrap(), changes: timeout }).is_err());
    }

    #[test]
    fn writes_atomically_keeping_the_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomically(&path, "new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary file left");
    }

    #[test]
    fn lists_projects_as_text_and_json() {
        let dir = tempfile::tempdir().unwrap();
        let changes = Changes {
            script: Some(script(dir.path())),
            display_name: Some("The site".into()),
            images: Some(vec!["ghcr.io/a/site".into()]),
            ..Changes::default()
        };
        let (text, _) = edit(SERVER, &Op::Add { name: "site".parse().unwrap(), changes }).unwrap();
        let c = Config::parse(&text).unwrap();
        let listed = list(&c, false);
        assert!(listed.starts_with("Projects on prod:\nsite (The site): "), "{listed}");
        assert!(listed.ends_with(", timeout 30m, images ghcr.io/a/site"), "{listed}");
        let json: serde_json::Value = serde_json::from_str(&list(&c, true)).unwrap();
        assert_eq!(json[0]["timeout_s"], 1800);
        assert!(
            list(&Config::parse(SERVER).unwrap(), false).starts_with("There are no projects on prod yet.")
        );
    }
}
