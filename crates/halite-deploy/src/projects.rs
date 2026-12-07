//! Projects: what the dashboard deploys. Each maps a dashboard name to a project an
//! agent reports (its name in the agent's config), plus the image repositories its
//! versions come from.

use sqlx::PgPool;

use crate::ca::unix_now;

/// Most image repositories per project.
pub const MAX_IMAGES: usize = halite_deploy_proto::MAX_IMAGES;

/// One project, with its agent's name and its last job.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ProjectRow {
    /// Database ID.
    pub id: i64,
    /// Dashboard name.
    pub name: String,
    /// The agent running it.
    pub agent_id: i64,
    /// That agent's name.
    pub agent_name: String,
    /// The project's name in the agent's configuration.
    pub agent_project: String,
    /// Image repositories, as a JSON array: the ones stored here, which versions are read from.
    pub images: String,
    /// Image repositories the agent's config lists for the project that differ from the
    /// stored ones, as a JSON array, waiting for an admin to accept them (epic F1, story S1;
    /// the owner's decision of 2026-12-07): until then versions are still read from `images`.
    pub pending_images: Option<String>,
    /// The display name the agent's config gives the project, if any.
    pub display_name: Option<String>,
    /// The description the agent's config gives the project, if any.
    pub description: Option<String>,
    /// The deploy time limit the agent gives the project, if set (e.g. `45m`).
    pub timeout: Option<String>,
    /// The settings an app changed, with who and when, as JSON (story S2b).
    pub changed: Option<String>,
    /// What the last finished job left live, if known.
    pub live: Option<String>,
    /// The last job's state.
    pub last_state: Option<String>,
    /// Who asked for the last job.
    pub last_by: Option<String>,
    /// When the last job was asked for.
    pub last_at: Option<i64>,
}

/// A project couldn't be added.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    /// The input is unusable.
    #[error("{0}")]
    Invalid(String),
    /// The name, or the agent's project, is already a project.
    #[error("a project with this name, or for this server's project, already exists")]
    Exists,
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Whether an image repository reference looks right (`registry/path`, lowercase).
#[must_use]
pub fn valid_image(image: &str) -> bool {
    halite_deploy_proto::valid_image(image)
}

/// Adds a project for a project the agent reports.
///
/// # Errors
/// [`ProjectError`] for bad names or images, an agent that doesn't report the project,
/// or a duplicate.
pub async fn add(
    pool: &PgPool,
    name: &str,
    agent_id: i64,
    agent_project: &str,
    images: &[String],
) -> Result<i64, ProjectError> {
    if name.parse::<halite_deploy_proto::ProjectName>().is_err() {
        return Err(ProjectError::Invalid(
            "project names use lowercase letters, digits and dashes (1-63)".into(),
        ));
    }
    if images.len() > MAX_IMAGES {
        return Err(ProjectError::Invalid(format!("at most {MAX_IMAGES} image repositories")));
    }
    if let Some(bad) = images.iter().find(|i| !valid_image(i)) {
        return Err(ProjectError::Invalid(format!(
            "{bad:?} isn't an image repository like ghcr.io/owner/name"
        )));
    }
    let reported: Option<(String,)> =
        sqlx::query_as("SELECT projects FROM agents WHERE id = $1 AND revoked_at IS NULL")
            .bind(agent_id)
            .fetch_optional(pool)
            .await?;
    let reports = reported
        .and_then(|(json,)| serde_json::from_str::<Vec<String>>(&json).ok())
        .is_some_and(|p| p.iter().any(|x| x == agent_project));
    if !reports {
        return Err(ProjectError::Invalid(
            "that server doesn't report this project (is the agent connected and configured?)".into(),
        ));
    }
    let inserted: Result<(i64,), _> = sqlx::query_as(
        "INSERT INTO projects (name, agent_id, agent_project, images, created_at) VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(name)
    .bind(agent_id)
    .bind(agent_project)
    .bind(serde_json::to_string(images).unwrap_or_else(|_| "[]".into()))
    .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
    .fetch_one(pool)
    .await;
    match inserted {
        Ok((id,)) => Ok(id),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(ProjectError::Exists),
        Err(e) => Err(e.into()),
    }
}

/// The project with this name.
///
/// # Errors
/// The database error.
pub async fn find(pool: &PgPool, name: &str) -> Result<Option<ProjectRow>, sqlx::Error> {
    Ok(list(pool).await?.into_iter().find(|p| p.name == name))
}

/// Makes the image repositories the project's agent lists for it the project's own, if they
/// are still exactly `expected` (what the admin saw). False if they aren't (changed since,
/// or nothing pending).
///
/// # Errors
/// The database error.
pub async fn accept_images(pool: &PgPool, name: &str, expected: &[String]) -> Result<bool, sqlx::Error> {
    let Some(p) = find(pool, name).await? else { return Ok(false) };
    let pending: Vec<String> =
        p.pending_images.as_deref().and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
    if pending.is_empty() || pending != expected {
        return Ok(false);
    }
    sqlx::query("UPDATE projects SET images = $1 WHERE id = $2")
        .bind(serde_json::to_string(&pending).unwrap_or_else(|_| "[]".into()))
        .bind(p.id)
        .execute(pool)
        .await?;
    Ok(true)
}

/// Removes a project (its job history stays).
///
/// # Errors
/// The database error.
pub async fn remove(pool: &PgPool, name: &str) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM projects WHERE name = $1").bind(name).execute(pool).await?.rows_affected()
        == 1)
}

/// Every project, by name, with its agent and last job.
///
/// # Errors
/// The database error.
pub async fn list(pool: &PgPool) -> Result<Vec<ProjectRow>, sqlx::Error> {
    sqlx::query_as::<_, ProjectRow>(
        "SELECT p.id, p.name, p.agent_id, a.name AS agent_name, p.agent_project, \
                p.images, \
                CASE WHEN jsonb_array_length(COALESCE(d.def->'images', '[]'::jsonb)) > 0 AND d.def->'images' <> p.images::jsonb \
                     THEN (d.def->'images')::text END AS pending_images, \
                d.def->>'display_name' AS display_name, \
                d.def->>'description' AS description, \
                d.def->>'timeout' AS timeout, \
                (d.def->'changed')::text AS changed, \
                (SELECT j.live FROM jobs j WHERE j.agent_id = p.agent_id AND j.project = p.agent_project AND j.live IS NOT NULL ORDER BY j.id DESC LIMIT 1) AS live, \
                (SELECT j.state FROM jobs j WHERE j.agent_id = p.agent_id AND j.project = p.agent_project ORDER BY j.id DESC LIMIT 1) AS last_state, \
                (SELECT j.requested_by FROM jobs j WHERE j.agent_id = p.agent_id AND j.project = p.agent_project ORDER BY j.id DESC LIMIT 1) AS last_by, \
                (SELECT j.created_at FROM jobs j WHERE j.agent_id = p.agent_id AND j.project = p.agent_project ORDER BY j.id DESC LIMIT 1) AS last_at \
         FROM projects p JOIN agents a ON a.id = p.agent_id \
         LEFT JOIN LATERAL (SELECT e.value AS def FROM jsonb_array_elements(a.definitions::jsonb) e WHERE e.value->>'name' = p.agent_project LIMIT 1) d ON true \
         ORDER BY p.name",
    )
    .fetch_all(pool)
    .await
}

/// The (agent id, agent name, project) pairs agents report that aren't projects yet.
///
/// # Errors
/// The database error.
pub async fn unclaimed(pool: &PgPool) -> Result<Vec<(i64, String, String)>, sqlx::Error> {
    let agents: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT id, name, projects FROM agents WHERE revoked_at IS NULL ORDER BY name")
            .fetch_all(pool)
            .await?;
    let taken: Vec<(i64, String)> =
        sqlx::query_as("SELECT agent_id, agent_project FROM projects").fetch_all(pool).await?;
    let mut out = Vec::new();
    for (id, name, json) in agents {
        for project in serde_json::from_str::<Vec<String>>(&json).unwrap_or_default() {
            if !taken.contains(&(id, project.clone())) {
                out.push((id, name.clone(), project));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_references() {
        for ok in [
            "ghcr.io/42-unix-club/vclubroom-backend",
            "registry.example.net:5000/team/app",
            "docker.io/library/nginx",
        ] {
            assert!(valid_image(ok), "{ok}");
        }
        for bad in ["", "nginx", "GHCR.io/x/y", "ghcr.io/x y", "/abs/path", "ghcr.io/../x", "ghcr.io/x;rm"] {
            assert!(!valid_image(bad), "{bad}");
        }
    }
}
