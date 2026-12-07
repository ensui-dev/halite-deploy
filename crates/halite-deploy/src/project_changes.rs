//! Changing a project's settings from an app (epic F1, story S2; D100): the display name,
//! description, registry repositories and timeout, sent to the project's host, which
//! applies them and answers. Never the script, environment, flags or the list of projects:
//! those change on the server.
//!
//! Registry repositories set this way are accepted at once: an admin made the change, with
//! the same confirmation (D97 is about lists that come from a host's config). On the web,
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
    /// The host didn't apply it.
    #[error("{0}")]
    Host(ChangeFailure),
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

/// Sends the changes to the project's host and waits for its answer.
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
    let Some(hub) = &state.hub else { return Err(ChangeError::Host(ChangeFailure::Offline)) };
    let (Ok(host_project), Ok(by)) = (p.host_project.parse::<ProjectName>(), by.parse()) else {
        return Err(ChangeError::Server);
    };
    let set_images = matches!(changes.images, Some(Field::Set(_)));
    let definition = hub
        .change_project(p.host_id, project, &host_project, changes, by)
        .await
        .map_err(ChangeError::Host)?;
    if set_images {
        // An admin's own change, confirmed like an acceptance: no second review (D97 is
        // about lists that come from a host's config).
        let images: Vec<String> = definition.images.iter().map(ToString::to_string).collect();
        if let Err(e) = crate::projects::accept_images(&state.db, project, &images).await {
            tracing::error!("accepting {project}'s images: {e}");
        }
    }
    Ok(definition)
}

/// A Unix time as a UTC date, e.g. `7 December 2026`.
#[must_use]
pub fn date(at: u64) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = i64::try_from(at / 86_400).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let name = MONTHS[usize::try_from(month - 1).unwrap_or(0)];
    format!("{day} {name} {year}")
}

/// A date as the design writes it in markers: `7 Dec`, with the year when it isn't `now`'s.
fn short_date(at: u64, now: u64) -> String {
    let full = date(at);
    let mut parts = full.split(' ');
    let (day, month, year) =
        (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let month: String = month.chars().take(3).collect();
    if date(now).ends_with(year) { format!("{day} {month}") } else { format!("{day} {month} {year}") }
}

/// "Changed in Halite Deploy · admin-a · 7 Dec" for each setting an app changed, keyed by
/// setting, from a definition's `changed` (JSON). Changes from apps reach a host only through
/// Halite Deploy until Halite Fleet exists, so the app is Halite Deploy.
#[must_use]
pub fn markers(changed_json: Option<&str>) -> std::collections::BTreeMap<String, String> {
    markers_at(changed_json, crate::ca::unix_now())
}

fn markers_at(changed_json: Option<&str>, now: u64) -> std::collections::BTreeMap<String, String> {
    let changed: Vec<halite_deploy_proto::AppChange> =
        changed_json.and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
    changed
        .into_iter()
        .map(|c| {
            let marker = format!("Changed in Halite Deploy · {} · {}", c.by, short_date(c.at, now));
            (c.setting.as_str().to_owned(), marker)
        })
        .collect()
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
    fn dates_and_markers() {
        assert_eq!(date(0), "1 January 1970");
        assert_eq!(date(1_796_601_600), "7 December 2026");
        assert_eq!(date(951_782_400), "29 February 2000");
        let json = Some(r#"[{"setting":"timeout","by":"admin-a","at":1796601600}]"#);
        assert_eq!(markers_at(json, 1_796_700_000)["timeout"], "Changed in Halite Deploy · admin-a · 7 Dec");
        assert_eq!(
            markers_at(json, 1_830_000_000)["timeout"],
            "Changed in Halite Deploy · admin-a · 7 Dec 2026"
        );
        assert!(markers(None).is_empty());
    }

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
