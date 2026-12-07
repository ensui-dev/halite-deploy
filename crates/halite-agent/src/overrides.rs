//! Changes apps make to projects (epic F1, story S2), kept in the agent's state directory
//! (`overrides.json`) and layered over the config file.
//!
//! Only the display name, description, registry repositories and timeout can change this
//! way (the owner's decision of 2026-12-07): the script, environment, flags and the list of
//! projects stay in the config file, changed on the server. Each change remembers the config
//! file's value it replaced; when the file's value differs from that (a hand edit, or
//! `halite-agent project set`), the file wins and the change is dropped.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use halite_deploy_proto::{
    AppChange, Field, Login, MAX_IMAGES, ProjectChanges, ProjectDefinition, ProjectName, Setting,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::config::ProjectConfig;

/// The file in the state directory.
pub const FILE: &str = "overrides.json";

/// The settings an app can change.
pub const KEYS: [&str; 4] = ["display_name", "description", "images", "timeout"];

/// One changed setting: its value (`null` for none), the config file's value it replaced,
/// and who changed it when (story S2b).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    value: Value,
    base: Value,
    #[serde(default)]
    by: Option<Login>,
    #[serde(default)]
    at: u64,
}

fn setting(key: &str) -> Option<Setting> {
    [Setting::DisplayName, Setting::Description, Setting::Images, Setting::Timeout]
        .into_iter()
        .find(|s| s.as_str() == key)
}

impl Entry {
    fn app_change(&self, key: &str) -> Option<AppChange> {
        Some(AppChange { setting: setting(key)?, by: self.by.clone()?, at: self.at })
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Per project, per setting.
type Entries = BTreeMap<String, BTreeMap<String, Entry>>;

/// The projects: the config file's, the apps' changes, and the result.
#[derive(Debug)]
pub struct Projects {
    base: Vec<ProjectConfig>,
    entries: Entries,
    effective: Arc<Vec<ProjectConfig>>,
    path: PathBuf,
    /// App changes the config file replaced, not yet reported to the control plane.
    replaced: Vec<(ProjectName, Vec<AppChange>)>,
}

fn field(p: &ProjectConfig, key: &str) -> Value {
    match key {
        "display_name" => serde_json::to_value(&p.display_name),
        "description" => serde_json::to_value(&p.description),
        "images" if p.images.is_empty() => Ok(Value::Null),
        "images" => serde_json::to_value(&p.images),
        "timeout" => serde_json::to_value(p.timeout_text()),
        _ => Ok(Value::Null),
    }
    .unwrap_or(Value::Null)
}

fn set_field(p: &mut ProjectConfig, key: &str, value: &Value) -> Result<(), String> {
    let bad = |e: serde_json::Error| format!("{key}: {e}");
    match key {
        "display_name" => p.display_name = serde_json::from_value(value.clone()).map_err(bad)?,
        "description" => p.description = serde_json::from_value(value.clone()).map_err(bad)?,
        "images" => {
            p.images = if value.is_null() {
                Vec::new()
            } else {
                serde_json::from_value(value.clone()).map_err(bad)?
            };
        }
        "timeout" => {
            let t: Option<halite_deploy_proto::JobTimeout> =
                serde_json::from_value(value.clone()).map_err(bad)?;
            p.set_timeout_text(t.map(String::from));
        }
        other => return Err(format!("{other} can't be changed from an app")),
    }
    Ok(())
}

fn json<T: Serialize>(f: &Field<T>) -> Result<Value, serde_json::Error> {
    match f {
        Field::Set(v) => serde_json::to_value(v),
        Field::Clear => Ok(Value::Null),
    }
}

/// The project with the entries applied, dropping entries whose base no longer matches;
/// those the config file replaced are returned.
fn layered(base: &ProjectConfig, entries: &mut BTreeMap<String, Entry>) -> (ProjectConfig, Vec<AppChange>) {
    let mut p = base.clone();
    let mut replaced = Vec::new();
    entries.retain(|key, e| {
        if field(base, key) != e.base {
            replaced.extend(e.app_change(key));
            return false;
        }
        set_field(&mut p, key, &e.value).is_ok()
    });
    (p, replaced)
}

impl Projects {
    /// The config file's projects with the changes stored in `state_dir`.
    #[must_use]
    pub fn load(base: Vec<ProjectConfig>, state_dir: &Path) -> Self {
        let path = state_dir.join(FILE);
        let entries = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                warn!("ignoring {}: {e}", path.display());
                Entries::new()
            }),
            Err(_) => Entries::new(),
        };
        let mut projects =
            Self { base, entries, effective: Arc::new(Vec::new()), path, replaced: Vec::new() };
        projects.recompute();
        projects
    }

    /// The projects as they apply now.
    #[must_use]
    pub fn effective(&self) -> Arc<Vec<ProjectConfig>> {
        self.effective.clone()
    }

    /// Replaces the config file's projects (a reload); changes the file overrides are dropped.
    pub fn set_base(&mut self, base: Vec<ProjectConfig>) {
        self.base = base;
        self.recompute();
    }

    fn recompute(&mut self) {
        let before = self.entries.clone();
        let mut effective = Vec::with_capacity(self.base.len());
        let names: Vec<String> = self.base.iter().map(|p| p.name.to_string()).collect();
        self.entries.retain(|name, _| names.contains(name));
        for p in &self.base {
            match self.entries.get_mut(p.name.as_str()) {
                Some(e) => {
                    let (layered, replaced) = layered(p, e);
                    effective.push(layered);
                    if !replaced.is_empty() {
                        self.replaced.push((p.name.clone(), replaced));
                    }
                }
                None => effective.push(p.clone()),
            }
        }
        self.entries.retain(|_, e| !e.is_empty());
        self.effective = Arc::new(effective);
        if self.entries != before
            && let Err(e) = self.save(&self.entries)
        {
            warn!("{e}");
        }
    }

    /// The project's definition as it applies now, with the settings apps changed.
    #[must_use]
    pub fn definition(&self, p: &ProjectConfig) -> ProjectDefinition {
        let mut d = p.full_definition();
        if let Some(entries) = self.entries.get(p.name.as_str()) {
            d.changed = entries.iter().filter_map(|(k, e)| e.app_change(k)).collect();
        }
        d
    }

    /// The definitions for the hello: projects with anything set or changed.
    #[must_use]
    pub fn definitions(&self) -> Vec<ProjectDefinition> {
        self.effective
            .iter()
            .map(|p| self.definition(p))
            .filter(|d| {
                d.display_name.is_some()
                    || d.description.is_some()
                    || !d.images.is_empty()
                    || d.timeout.is_some()
                    || !d.changed.is_empty()
            })
            .collect()
    }

    /// App changes the config file replaced since the last call, to report.
    pub fn take_replaced(&mut self) -> Vec<(ProjectName, Vec<AppChange>)> {
        std::mem::take(&mut self.replaced)
    }

    /// Puts back changes that couldn't be reported.
    pub fn restore_replaced(&mut self, mut replaced: Vec<(ProjectName, Vec<AppChange>)>) {
        replaced.append(&mut self.replaced);
        self.replaced = replaced;
    }

    /// Applies an app's change to a project and stores it. Returns the project as it is now.
    ///
    /// # Errors
    /// Why nothing was changed, as a sentence.
    pub fn change(
        &mut self,
        project: &ProjectName,
        changes: &ProjectChanges,
        by: &Login,
    ) -> Result<ProjectConfig, String> {
        let Some(base) = self.base.iter().find(|p| &p.name == project) else {
            return Err(format!("There's no project called {project} on this server."));
        };
        if changes.is_empty() {
            return Err("Nothing to change.".into());
        }
        let mut entries = self.entries.get(project.as_str()).cloned().unwrap_or_default();
        let mut put = |key: &str, value: Result<Value, serde_json::Error>| -> Result<(), String> {
            let value = value.map_err(|e| e.to_string())?;
            let base_value = field(base, key);
            if value == base_value {
                entries.remove(key);
            } else {
                entries.insert(
                    key.to_owned(),
                    Entry { value, base: base_value, by: Some(by.clone()), at: unix_now() },
                );
            }
            Ok(())
        };
        if let Some(f) = &changes.display_name {
            put("display_name", json(f))?;
        }
        if let Some(f) = &changes.description {
            put("description", json(f))?;
        }
        if let Some(f) = &changes.images {
            if let Field::Set(images) = f {
                if images.len() > MAX_IMAGES {
                    return Err(format!("A project can have at most {MAX_IMAGES} registry repositories."));
                }
                let mut seen = std::collections::BTreeSet::new();
                if let Some(twice) = images.iter().find(|i| !seen.insert(*i)) {
                    return Err(format!("{twice} is listed more than once."));
                }
            }
            let value = match f {
                Field::Set(v) if v.is_empty() => Ok(Value::Null),
                other => json(other),
            };
            put("images", value)?;
        }
        if let Some(f) = &changes.timeout {
            put("timeout", json(f))?;
        }
        let mut check = entries.clone();
        let (result, _) = layered(base, &mut check);
        let mut all = self.entries.clone();
        if entries.is_empty() {
            all.remove(project.as_str());
        } else {
            all.insert(project.to_string(), entries);
        }
        self.save(&all)?;
        self.entries = all;
        self.recompute();
        Ok(result)
    }

    fn save(&self, entries: &Entries) -> Result<(), String> {
        let text = serde_json::to_string_pretty(entries).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension(format!("json.new-{}", std::process::id()));
        let result = (|| -> std::io::Result<()> {
            let mut f =
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        })();
        result.map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("The change couldn't be stored in {}: {e}.", self.path.display())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn base(extra: &str) -> Vec<ProjectConfig> {
        let text = format!(
            "[server]\naddress = \"h:1\"\nname = \"h\"\nca = \"/c\"\ncert = \"/c\"\nkey = \"/k\"\n\
             [[project]]\nname = \"app\"\ndriver = \"script\"\nscript = \"/s.sh\"\n{extra}"
        );
        Config::parse(&text).unwrap().projects
    }

    fn admin() -> Login {
        "admin-a".parse().unwrap()
    }

    fn changes(json: &str) -> ProjectChanges {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn changes_are_stored_layered_and_dropped_when_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let app: ProjectName = "app".parse().unwrap();
        let mut p = Projects::load(base("timeout = \"20m\""), dir.path());
        let now = p
            .change(&app, &changes(r#"{"display_name":{"set":"The app"},"timeout":{"set":"45m"},"images":{"set":["ghcr.io/a/app"]}}"#), &admin())
            .unwrap();
        assert_eq!(now.display_name.as_ref().unwrap().as_str(), "The app");
        assert_eq!(now.timeout(), std::time::Duration::from_mins(45));
        assert_eq!(p.effective()[0].images.len(), 1);

        let again = Projects::load(base("timeout = \"20m\""), dir.path());
        assert_eq!(
            again.effective()[0].timeout(),
            std::time::Duration::from_mins(45),
            "kept across restarts"
        );

        let mut edited = Projects::load(base("timeout = \"1h\""), dir.path());
        assert_eq!(edited.effective()[0].timeout(), std::time::Duration::from_hours(1), "the file wins");
        let replaced = edited.take_replaced();
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].1[0].setting, Setting::Timeout);
        assert_eq!(replaced[0].1[0].by.as_str(), "admin-a");
        assert!(edited.take_replaced().is_empty(), "reported once");
        let d = edited.definition(&edited.effective()[0]);
        let changed: Vec<Setting> = d.changed.iter().map(|c| c.setting).collect();
        assert_eq!(changed, [Setting::DisplayName, Setting::Images], "who changed what is reported");
        assert_eq!(
            edited.effective()[0].display_name.as_ref().unwrap().as_str(),
            "The app",
            "other changes stay"
        );
        let now = edited
            .change(&app, &changes(r#"{"display_name":"clear","images":{"set":[]}}"#), &admin())
            .unwrap();
        assert_eq!((now.display_name, now.images.len()), (None, 0));
        let stored: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(stored, serde_json::json!({}), "nothing left to override");
        edited.set_base(Vec::new());
        assert!(edited.effective().is_empty());
    }

    #[test]
    fn refused_changes_store_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Projects::load(base(""), dir.path());
        let nope: ProjectName = "nope".parse().unwrap();
        assert!(
            p.change(&nope, &changes(r#"{"timeout":{"set":"5m"}}"#), &admin())
                .unwrap_err()
                .contains("no project called nope")
        );
        let app: ProjectName = "app".parse().unwrap();
        let twice = changes(r#"{"images":{"set":["ghcr.io/a/x","ghcr.io/a/x"]}}"#);
        assert!(p.change(&app, &twice, &admin()).unwrap_err().contains("more than once"));
        let many: Vec<String> = (0..11).map(|i| format!("\"ghcr.io/a/i{i}\"")).collect();
        let many = changes(&format!(r#"{{"images":{{"set":[{}]}}}}"#, many.join(",")));
        assert!(p.change(&app, &many, &admin()).unwrap_err().contains("at most 10"));
        assert!(p.change(&app, &ProjectChanges::default(), &admin()).is_err());
        assert!(!dir.path().join(FILE).exists());
        assert!(
            serde_json::from_str::<ProjectChanges>(r#"{"script":{"set":"/x"}}"#).is_err(),
            "never the script"
        );
    }
}
