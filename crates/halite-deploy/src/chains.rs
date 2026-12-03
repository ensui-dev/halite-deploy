//! Deployment chains (epic E7, decision D64): projects in order, e.g. `vclubroom-qa` then
//! `vclubroom-prod`, usually on separate servers. A new version starts on the first
//! stage and moves on through the chain's gates (later stories). A project is in at
//! most one chain; a project in a chain can't be removed until the chain is.

use sqlx::PgPool;

use crate::ca::unix_now;

/// Why a candidate version can't be deployed to a project.
pub const CANDIDATES_ONLY_ON_QA: &str = "Candidate versions deploy only to a chain's QA stages, never its last stage, and only when that server's agent sets release_candidates for the project.";

/// Fewest stages in a chain.
pub const MIN_STAGES: usize = 2;
/// Most stages in a chain.
pub const MAX_STAGES: usize = 5;

/// One chain, with its projects' names in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    /// Database ID.
    pub id: i64,
    /// Its name.
    pub name: String,
    /// The projects, first stage first.
    pub stages: Vec<String>,
}

impl Chain {
    /// Where a project sits: (its position from 0, the stage before, the stage after).
    #[must_use]
    pub fn place(&self, project: &str) -> Option<(usize, Option<&str>, Option<&str>)> {
        let i = self.stages.iter().position(|s| s == project)?;
        let before = i.checked_sub(1).map(|b| self.stages[b].as_str());
        Some((i, before, self.stages.get(i + 1).map(String::as_str)))
    }
}

/// A chain couldn't be added.
#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    /// The input is unusable.
    #[error("{0}")]
    Invalid(String),
    /// The name is taken, or a project is already in a chain.
    #[error("a chain with this name already exists, or one of these projects is already in a chain")]
    Exists,
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Adds a chain of existing projects, first stage first.
///
/// # Errors
/// [`ChainError`] for a bad name, too few or too many stages, a repeated or unknown
/// project, a project already in a chain, or a taken name.
pub async fn add(pool: &PgPool, name: &str, stages: &[String]) -> Result<i64, ChainError> {
    if name.parse::<halite_deploy_proto::ProjectName>().is_err() {
        return Err(ChainError::Invalid(
            "chain names use lowercase letters, digits and dashes (1-63)".into(),
        ));
    }
    if !(MIN_STAGES..=MAX_STAGES).contains(&stages.len()) {
        return Err(ChainError::Invalid(format!(
            "a chain has {MIN_STAGES} to {MAX_STAGES} projects, first stage first"
        )));
    }
    if let Some(dup) = stages.iter().enumerate().find_map(|(i, s)| stages[..i].contains(s).then_some(s)) {
        return Err(ChainError::Invalid(format!("{dup} appears twice; each stage is a different project")));
    }
    let mut tx = pool.begin().await?;
    let mut ids = Vec::with_capacity(stages.len());
    for stage in stages {
        let id: Option<(i64,)> = sqlx::query_as("SELECT id FROM projects WHERE name = $1")
            .bind(stage)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((id,)) = id else {
            return Err(ChainError::Invalid(format!("there's no project named {stage}")));
        };
        ids.push(id);
    }
    let inserted: Result<(i64,), _> =
        sqlx::query_as("INSERT INTO chains (name, created_at) VALUES ($1, $2) RETURNING id")
            .bind(name)
            .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
            .fetch_one(&mut *tx)
            .await;
    let chain_id = match inserted {
        Ok((id,)) => id,
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => return Err(ChainError::Exists),
        Err(e) => return Err(e.into()),
    };
    for (position, project_id) in ids.iter().enumerate() {
        let done =
            sqlx::query("INSERT INTO chain_stages (chain_id, position, project_id) VALUES ($1, $2, $3)")
                .bind(chain_id)
                .bind(i32::try_from(position).unwrap_or(i32::MAX))
                .bind(project_id)
                .execute(&mut *tx)
                .await;
        match done {
            Ok(_) => {}
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => return Err(ChainError::Exists),
            Err(e) => return Err(e.into()),
        }
    }
    tx.commit().await?;
    Ok(chain_id)
}

/// Removes a chain; its projects and their history stay.
///
/// # Errors
/// The database error.
pub async fn remove(pool: &PgPool, name: &str) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM chains WHERE name = $1").bind(name).execute(pool).await?.rows_affected() == 1)
}

/// Every chain, by name, with its stages in order.
///
/// # Errors
/// The database error.
pub async fn list(pool: &PgPool) -> Result<Vec<Chain>, sqlx::Error> {
    let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT c.id, c.name, p.name FROM chains c \
         LEFT JOIN chain_stages s ON s.chain_id = c.id LEFT JOIN projects p ON p.id = s.project_id \
         ORDER BY c.name, s.position",
    )
    .fetch_all(pool)
    .await?;
    let mut out: Vec<Chain> = Vec::new();
    for (id, name, stage) in rows {
        if out.last().is_none_or(|c| c.id != id) {
            out.push(Chain { id, name, stages: Vec::new() });
        }
        if let (Some(stage), Some(chain)) = (stage, out.last_mut()) {
            chain.stages.push(stage);
        }
    }
    Ok(out)
}

/// Whether this project may get candidate versions (`vX.Y.Z-rc.N`): it's a stage of a
/// chain other than the last (a QA stage, never production), and its server's agent
/// declared `release_candidates = true` for it.
///
/// # Errors
/// The database error.
pub async fn accepts_candidates(
    pool: &PgPool,
    project: &crate::projects::ProjectRow,
) -> Result<bool, sqlx::Error> {
    let qa = of_project(pool, &project.name)
        .await?
        .and_then(|c| c.place(&project.name).map(|(_, _, after)| after.is_some()))
        .unwrap_or(false);
    Ok(qa && crate::agents::accepts_candidates(pool, project.agent_id, &project.agent_project).await?)
}

/// The chain this project is in, if any.
///
/// # Errors
/// The database error.
pub async fn of_project(pool: &PgPool, project: &str) -> Result<Option<Chain>, sqlx::Error> {
    Ok(list(pool).await?.into_iter().find(|c| c.stages.iter().any(|s| s == project)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_knows_its_neighbours() {
        let c = Chain {
            id: 1,
            name: "vclubroom".into(),
            stages: vec!["qa".into(), "staging".into(), "prod".into()],
        };
        assert_eq!(c.place("qa"), Some((0, None, Some("staging"))));
        assert_eq!(c.place("staging"), Some((1, Some("qa"), Some("prod"))));
        assert_eq!(c.place("prod"), Some((2, Some("staging"), None)));
        assert_eq!(c.place("other"), None);
    }
}
