//! Deployment chains (epic E7, decision D64): projects in order, e.g. `vclubroom-qa` then
//! `vclubroom-prod`, usually on separate servers. A new version starts on the first
//! stage and moves on through the chain's gates (later stories). A project is in at
//! most one chain; a project in a chain can't be removed until the chain is. Each chain
//! has gates (E7-S4b, D68): who may approve a promotion, and how long a version must have
//! been live on a stage before it may move on (see the gates module).

use sqlx::PgPool;

use crate::accounts::Role;
use crate::ca::unix_now;

/// Why a candidate version can't be deployed to a project.
pub const CANDIDATES_ONLY_ON_QA: &str = "Candidate versions deploy only to a chain's QA stages, never its last stage, and only when that server's agent sets release_candidates for the project.";

/// Fewest stages in a chain.
pub const MIN_STAGES: usize = 2;
/// Most stages in a chain.
pub const MAX_STAGES: usize = 5;
/// Longest minimum time a chain can ask for (30 days).
pub const MAX_MIN_HOURS: u16 = 720;

/// One chain, with its projects' names in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    /// Database ID.
    pub id: i64,
    /// Its name.
    pub name: String,
    /// The projects, first stage first.
    pub stages: Vec<String>,
    /// The least role that may approve a promotion: admin, or deployer (never viewer).
    pub approver: Role,
    /// Hours a version must have been live on a stage before it may be promoted.
    pub min_hours: u16,
    /// Versions move on by themselves once the gates other than approval pass (never a
    /// major version).
    pub auto_promote: bool,
    /// Earlier stages may be refreshed with a copy of the last stage's data (E7-S5).
    pub copy_data: bool,
    /// Those copies may be unscrubbed (QA is then protected like production).
    pub unscrubbed_data: bool,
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

/// Sets a chain's gates: the least role that approves promotions (admin or deployer) and
/// the minimum hours on a stage (0 to [`MAX_MIN_HOURS`]). `Ok(false)` for an unknown chain.
///
/// # Errors
/// [`ChainError::Invalid`] for a viewer approver or too many hours; database errors.
pub async fn set_gates(
    pool: &PgPool,
    name: &str,
    approver: Role,
    min_hours: u16,
) -> Result<bool, ChainError> {
    if approver == Role::Viewer {
        return Err(ChainError::Invalid("viewers never approve: choose admin or deployer".into()));
    }
    if min_hours > MAX_MIN_HOURS {
        return Err(ChainError::Invalid(format!("the minimum time is 0 to {MAX_MIN_HOURS} hours")));
    }
    let done = sqlx::query("UPDATE chains SET approver_role = $2, min_hours = $3 WHERE name = $1")
        .bind(name)
        .bind(approver.as_str())
        .bind(i32::from(min_hours))
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Turns a chain's auto-promote on or off; `Ok(false)` for an unknown chain. The caller
/// checks the second factor before turning it on.
///
/// # Errors
/// The database error.
pub async fn set_auto_promote(pool: &PgPool, name: &str, on: bool) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("UPDATE chains SET auto_promote = $2 WHERE name = $1")
        .bind(name)
        .bind(on)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// A chain's data-copy settings (E7-S5): copying at all, and unscrubbed copies. Turning
/// copying off also turns unscrubbed copies off. `Ok(false)` for an unknown chain. The
/// caller checks the second factor before turning either on.
///
/// # Errors
/// The database error.
pub async fn set_data(pool: &PgPool, name: &str, copy: bool, unscrubbed: bool) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("UPDATE chains SET copy_data = $2, unscrubbed_data = $3 WHERE name = $1")
        .bind(name)
        .bind(copy)
        .bind(copy && unscrubbed)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// How a chain's gates read, e.g. "approval by an admin, 24 h on each stage first".
#[must_use]
pub fn describe_gates(c: &Chain) -> String {
    let who = if c.approver == Role::Admin { "an admin" } else { "a deployer or admin" };
    let gates = match c.min_hours {
        0 => format!("approval by {who}, no minimum time"),
        h => format!("approval by {who}, {h} h on each stage first"),
    };
    if c.auto_promote {
        format!("{gates}; promotes automatically (no approval, never a major version)")
    } else {
        gates
    }
}

/// Every chain, by name, with its stages in order.
///
/// # Errors
/// The database error.
pub async fn list(pool: &PgPool) -> Result<Vec<Chain>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        name: String,
        approver_role: String,
        min_hours: i32,
        auto_promote: bool,
        copy_data: bool,
        unscrubbed_data: bool,
        stage: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT c.id, c.name, c.approver_role, c.min_hours, c.auto_promote, c.copy_data, c.unscrubbed_data, \
         p.name AS stage FROM chains c \
         LEFT JOIN chain_stages s ON s.chain_id = c.id LEFT JOIN projects p ON p.id = s.project_id \
         ORDER BY c.name, s.position",
    )
    .fetch_all(pool)
    .await?;
    let mut out: Vec<Chain> = Vec::new();
    for r in rows {
        if out.last().is_none_or(|c| c.id != r.id) {
            out.push(Chain {
                id: r.id,
                name: r.name,
                stages: Vec::new(),
                approver: r.approver_role.parse().unwrap_or(Role::Admin),
                min_hours: u16::try_from(r.min_hours).unwrap_or(MAX_MIN_HOURS),
                auto_promote: r.auto_promote,
                copy_data: r.copy_data,
                unscrubbed_data: r.unscrubbed_data,
            });
        }
        if let (Some(stage), Some(chain)) = (r.stage, out.last_mut()) {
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
            approver: Role::Admin,
            min_hours: 0,
            auto_promote: false,
            copy_data: false,
            unscrubbed_data: false,
        };
        assert_eq!(c.place("qa"), Some((0, None, Some("staging"))));
        assert_eq!(c.place("staging"), Some((1, Some("qa"), Some("prod"))));
        assert_eq!(c.place("prod"), Some((2, Some("staging"), None)));
        assert_eq!(c.place("other"), None);
        assert_eq!(describe_gates(&c), "approval by an admin, no minimum time");
        let c = Chain { approver: Role::Deployer, min_hours: 24, ..c };
        assert_eq!(describe_gates(&c), "approval by a deployer or admin, 24 h on each stage first");
        let c = Chain { auto_promote: true, ..c };
        assert!(
            describe_gates(&c).ends_with("; promotes automatically (no approval, never a major version)")
        );
    }
}
