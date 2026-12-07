//! Changing a project's settings from an app (epic F1, story S2; D100): the display name,
//! description, registry repositories and timeout, sent to the project's agent, which
//! applies them and answers. Never the script, environment, flags or the list of projects:
//! those change on the server.
//!
//! Registry repositories set this way are accepted at once: an admin made the change, with
//! the same confirmation (D97 is about lists that come from an agent's config). On the web,
//! changing the timeout or the registry repositories needs a fresh second factor (D98, D99);
//! on phones the device-key signature is the confirmation.

use halite_deploy_proto::{Field, ProjectChanges, ProjectDefinition, ProjectName};
use serde_json::Value;

use crate::hub::ChangeFailure;
use crate::web::AppState;

/// Why a change wasn't made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChangeError {
    /// No such project.
    #[error("there's no such project")]
    NotFound,
    /// A field's value isn't valid: (field, message).
    #[error("{1}")]
    Invalid(&'static str, String),
    /// The agent didn't apply it.
    #[error("{0}")]
    Agent(ChangeFailure),
    /// The database failed.
    #[error("try again")]
    Server,
}

/// Whether these changes touch what runs (timeout or registry repositories), which needs a
/// fresh second factor on the web.
#[must_use]
pub fn changes_what_runs(changes: &ProjectChanges) -> bool {
    changes.timeout.is_some() || changes.images.is_some()
}

fn one<T: std::str::FromStr>(
    map: &serde_json::Map<String, Value>,
    key: &'static str,
) -> Result<Option<Field<T>>, ChangeError>
where
    T::Err: std::fmt::Display,
{
    match map.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(Field::Clear)),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(Some(Field::Clear)),
        Some(Value::String(s)) => s
            .parse()
            .map(|v| Some(Field::Set(v)))
            .map_err(|e: T::Err| ChangeError::Invalid(key, e.to_string())),
        Some(_) => Err(ChangeError::Invalid(key, "Expected text or null.".into())),
    }
}

/// Reads changes from JSON: a key that's absent is unchanged, `null` clears it, and a
/// value sets it (`images` is a list).
///
/// # Errors
/// [`ChangeError::Invalid`] naming the field.
pub fn from_json(v: &Value) -> Result<ProjectChanges, ChangeError> {
    let Some(map) = v.as_object() else {
        return Err(ChangeError::Invalid("body", "Send a JSON object.".into()));
    };
    if let Some(key) =
        map.keys().find(|k| !["display_name", "description", "images", "timeout"].contains(&k.as_str()))
    {
        return Err(ChangeError::Invalid(
            "body",
            format!(
                "{key} can't be changed from an app: only display_name, description, images and timeout."
            ),
        ));
    }
    let images = match map.get("images") {
        None => None,
        Some(Value::Null) => Some(Field::Clear),
        Some(Value::Array(items)) => {
            let mut list = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(ChangeError::Invalid("images", "Expected a list of repositories.".into()));
                };
                list.push(s.parse().map_err(|e: halite_deploy_proto::InvalidValue| {
                    ChangeError::Invalid("images", e.to_string())
                })?);
            }
            Some(if list.is_empty() { Field::Clear } else { Field::Set(list) })
        }
        Some(_) => {
            return Err(ChangeError::Invalid("images", "Expected a list of repositories, or null.".into()));
        }
    };
    let changes = ProjectChanges {
        display_name: one(map, "display_name")?,
        description: one(map, "description")?,
        images,
        timeout: one(map, "timeout")?,
    };
    if changes.is_empty() {
        return Err(ChangeError::Invalid("body", "Nothing to change.".into()));
    }
    Ok(changes)
}

/// Sends the changes to the project's agent and waits for its answer.
///
/// # Errors
/// [`ChangeError`].
pub async fn change(
    state: &AppState,
    project: &str,
    changes: ProjectChanges,
    by: &str,
) -> Result<ProjectDefinition, ChangeError> {
    let p = match crate::projects::find(&state.db, project).await {
        Ok(Some(p)) => p,
        Ok(None) => return Err(ChangeError::NotFound),
        Err(e) => {
            tracing::error!("changing {project}: {e}");
            return Err(ChangeError::Server);
        }
    };
    let Some(hub) = &state.hub else { return Err(ChangeError::Agent(ChangeFailure::Offline)) };
    let (Ok(agent_project), Ok(by)) = (p.agent_project.parse::<ProjectName>(), by.parse()) else {
        return Err(ChangeError::Server);
    };
    let set_images = matches!(changes.images, Some(Field::Set(_)));
    let definition =
        hub.change_project(p.agent_id, &agent_project, changes, by).await.map_err(ChangeError::Agent)?;
    if set_images {
        // An admin's own change, confirmed like an acceptance: no second review (D97 is
        // about lists that come from an agent's config).
        let images: Vec<String> = definition.images.iter().map(ToString::to_string).collect();
        if let Err(e) = crate::projects::accept_images(&state.db, project, &images).await {
            tracing::error!("accepting {project}'s images: {e}");
        }
    }
    Ok(definition)
}

/// A sentence describing what changed, for the audit log.
#[must_use]
pub fn describe(changes: &ProjectChanges) -> String {
    fn show<T: std::fmt::Display>(f: &Field<T>) -> String {
        match f {
            Field::Set(v) => v.to_string(),
            Field::Clear => "none".into(),
        }
    }
    let mut parts = Vec::new();
    if let Some(f) = &changes.display_name {
        parts.push(format!("display name {}", show(f)));
    }
    if changes.description.is_some() {
        parts.push("description".into());
    }
    if let Some(f) = &changes.images {
        parts.push(match f {
            Field::Set(v) => {
                format!("images {}", v.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))
            }
            Field::Clear => "images none".into(),
        });
    }
    if let Some(f) = &changes.timeout {
        parts.push(format!("timeout {}", show(f)));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_changes_from_json() {
        let c = from_json(
            &json!({"display_name": "The app", "description": null, "images": [], "timeout": "45m"}),
        )
        .unwrap();
        assert_eq!(c.description, Some(Field::Clear));
        assert_eq!(c.images, Some(Field::Clear));
        assert!(changes_what_runs(&c));
        assert!(!changes_what_runs(&from_json(&json!({"display_name": "x"})).unwrap()));
        assert_eq!(describe(&c), "display name The app, description, images none, timeout 45m");
        for (bad, field) in [
            (json!({"script": "/x"}), "body"),
            (json!({}), "body"),
            (json!({"timeout": "soon"}), "timeout"),
            (json!({"images": ["NOT VALID"]}), "images"),
            (json!({"display_name": 3}), "display_name"),
            (json!([1]), "body"),
        ] {
            match from_json(&bad) {
                Err(ChangeError::Invalid(f, _)) => assert_eq!(f, field, "{bad}"),
                other => panic!("{bad}: {other:?}"),
            }
        }
    }
}
