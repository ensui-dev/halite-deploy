//! Projects' live status on demand: the control plane asks the agent to run the script's
//! `status --json` and keeps the last answer, shown on the project's page and checked
//! before a promotion (epic E7).

use std::collections::BTreeMap;

use halite_deploy_proto::ProjectName;
use sqlx::PgPool;

use crate::ca::unix_now;
use crate::hub::{Hub, StatusFailure, StatusReport};
use crate::projects::ProjectRow;

/// A fresh check within this many seconds of the last one reuses its answer.
pub const REUSE_SECS: i64 = 10;

/// The last status known for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// When it was asked for (Unix seconds).
    pub at: i64,
    /// The report, or why there was none.
    pub result: Result<Snapshot, String>,
}

/// A stored status report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The script's overall health verdict.
    pub healthy: bool,
    /// What's live, if anything.
    pub live: Option<String>,
    /// The version before it.
    pub previous: Option<String>,
    /// Each service's state.
    pub services: BTreeMap<String, String>,
}

impl From<StatusReport> for Snapshot {
    fn from(r: StatusReport) -> Self {
        Self {
            healthy: r.healthy,
            live: r.live.map(|v| v.to_string()),
            previous: r.previous.map(|v| v.to_string()),
            services: r.services.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        }
    }
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

type Row = (i64, Option<bool>, Option<String>, Option<String>, String, Option<String>);

/// The last status stored for a project, if it was ever checked.
///
/// # Errors
/// Database errors.
pub async fn last(pool: &PgPool, project_id: i64) -> Result<Option<Checked>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT checked_at, healthy, live, previous, services, error FROM project_status WHERE project_id = $1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(at, healthy, live, previous, services, error)| Checked {
        at,
        result: match (error, healthy) {
            (Some(e), _) => Err(e),
            (None, h) => Ok(Snapshot {
                healthy: h.unwrap_or(false),
                live,
                previous,
                services: serde_json::from_str(&services).unwrap_or_default(),
            }),
        },
    }))
}

async fn store(pool: &PgPool, project_id: i64, c: &Checked) -> Result<(), sqlx::Error> {
    let (healthy, live, previous, services, error) = match &c.result {
        Ok(s) => (
            Some(s.healthy),
            s.live.clone(),
            s.previous.clone(),
            serde_json::to_string(&s.services).unwrap_or_else(|_| "{}".into()),
            None,
        ),
        Err(e) => (None, None, None, "{}".into(), Some(e.clone())),
    };
    sqlx::query(
        "INSERT INTO project_status (project_id, checked_at, healthy, live, previous, services, error)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (project_id) DO UPDATE SET checked_at = $2, healthy = $3, live = $4,
             previous = $5, services = $6, error = $7",
    )
    .bind(project_id)
    .bind(c.at)
    .bind(healthy)
    .bind(live)
    .bind(previous)
    .bind(services)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(())
}

/// Asks the project's agent for its status now and stores the answer, unless the last
/// check is under [`REUSE_SECS`] old (then that one is returned).
///
/// # Errors
/// Database errors; a failed check is a stored [`Checked`] with an error, not an `Err`.
pub async fn check(pool: &PgPool, hub: Option<&Hub>, p: &ProjectRow) -> Result<Checked, sqlx::Error> {
    if let Some(c) = last(pool, p.id).await?.filter(|c| now() - c.at < REUSE_SECS) {
        return Ok(c);
    }
    let at = now();
    let answer = match (hub, p.agent_project.parse::<ProjectName>()) {
        (Some(hub), Ok(name)) => hub.status(p.agent_id, &name).await,
        (None, _) => Err(StatusFailure::Offline),
        (_, Err(e)) => Err(StatusFailure::Script(e.to_string())),
    };
    let c = Checked { at, result: answer.map(Snapshot::from).map_err(|e| e.to_string()) };
    store(pool, p.id, &c).await?;
    Ok(c)
}
