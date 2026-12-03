//! Gates between a chain's stages (epic E7, story S4b, decision D68): a version moves from
//! one stage to the next only by promotion, and only once it passed the stage before:
//!
//! - it's live there, and the job that made it live there succeeded;
//! - the script reports it healthy there, checked afresh when promoting;
//! - the chain's minimum time (0 to 720 hours, counted from that successful job) has passed;
//! - someone with at least the chain's approver role approved it for the next stage.
//!
//! Approving and promoting are separate steps, each audited; the same person may do both.
//! An approval counts only if it was given after the job that put the version live on the
//! stage before succeeded: once that stage changes (a rollback, then the version again),
//! the version needs approving again.
//! On a later stage, admins may still deploy directly: that's recorded as a bypass.

use halite_deploy_proto::Version;
use sqlx::PgPool;

use crate::accounts::Role;
use crate::ca::unix_now;
use crate::chains::{self, Chain};
use crate::projects::{self, ProjectRow};
use crate::status::Checked;

/// An approval of a version for a stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// Who approved it.
    pub by: String,
    /// When (Unix seconds).
    pub at: i64,
}

/// A promotion step: from one stage to the next, in a chain.
#[derive(Debug, Clone)]
pub struct Step {
    /// The chain.
    pub chain: Chain,
    /// The stage the version is live on.
    pub from: ProjectRow,
    /// The stage it would move to.
    pub to: ProjectRow,
}

/// What the gates say about promoting a stage's live version to the next stage.
#[derive(Debug, Clone)]
pub struct Report {
    /// The version live on the stage before, if it's a release (or candidate).
    pub version: Option<Version>,
    /// When the job that made it live there succeeded, if it did.
    pub succeeded_at: Option<i64>,
    /// The last status check of the stage before.
    pub health: Option<Checked>,
    /// When the minimum time is over (the successful job plus the chain's hours).
    pub ready_at: Option<i64>,
    /// The approval for the next stage, if given.
    pub approval: Option<Approval>,
    /// The version is already live on the next stage.
    pub already_there: bool,
    /// It's a candidate version and the next stage doesn't take them.
    pub candidate_refused: bool,
}

/// Whether a status check says this version is live and healthy.
#[must_use]
pub fn healthy_with(health: Option<&Checked>, version: Version) -> bool {
    health.is_some_and(|c| {
        c.result.as_ref().is_ok_and(|s| s.healthy && s.live.as_deref() == Some(version.to_string().as_str()))
    })
}

impl Report {
    /// Why the version can't be promoted now, apart from health (checked afresh when
    /// promoting) and approval; empty when only those remain.
    #[must_use]
    pub fn blockers(&self, now: i64) -> Vec<String> {
        let mut out = Vec::new();
        let Some(v) = self.version else {
            out.push("No release is live on the stage before.".to_owned());
            return out;
        };
        if self.already_there {
            out.push(format!("{v} is already live on the next stage."));
        }
        if self.candidate_refused {
            out.push(chains::CANDIDATES_ONLY_ON_QA.to_owned());
        }
        if self.succeeded_at.is_none() {
            out.push(format!("The job that made {v} live on the stage before didn't succeed."));
        }
        if let Some(at) = self.ready_at.filter(|at| *at > now) {
            out.push(format!("The minimum time isn't over: ready in {}.", wait(at - now)));
        }
        out
    }

    /// Whether it may be promoted now, given a health check made just before.
    #[must_use]
    pub fn ready(&self, now: i64, fresh: Option<&Checked>) -> bool {
        self.blockers(now).is_empty()
            && self.approval.is_some()
            && self.version.is_some_and(|v| healthy_with(fresh, v))
    }
}

/// "3 h 20 min", "45 min", "under a minute".
#[must_use]
pub fn wait(secs: i64) -> String {
    let mins = (secs + 59) / 60;
    match (mins / 60, mins % 60) {
        (0, 0) => "under a minute".to_owned(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

/// The step from this project to the next stage of its chain, if it has one.
///
/// # Errors
/// Database errors.
pub async fn step_from(pool: &PgPool, from: &ProjectRow) -> Result<Option<Step>, sqlx::Error> {
    let Some(chain) = chains::of_project(pool, &from.name).await? else { return Ok(None) };
    let Some((_, _, Some(next))) = chain.place(&from.name) else { return Ok(None) };
    let Some(to) = projects::find(pool, next).await? else { return Ok(None) };
    Ok(Some(Step { chain, from: from.clone(), to }))
}

/// The step that brings versions to this project: from the stage before it, if it's a
/// later stage of a chain.
///
/// # Errors
/// Database errors.
pub async fn step_to(pool: &PgPool, to: &ProjectRow) -> Result<Option<Step>, sqlx::Error> {
    let Some(chain) = chains::of_project(pool, &to.name).await? else { return Ok(None) };
    let Some((_, Some(before), _)) = chain.place(&to.name) else { return Ok(None) };
    let Some(from) = projects::find(pool, before).await? else { return Ok(None) };
    Ok(Some(Step { chain, from, to: to.clone() }))
}

/// When the last finished job on this project succeeded leaving `version` live, if it did.
async fn succeeded_at(pool: &PgPool, p: &ProjectRow, version: Version) -> Result<Option<i64>, sqlx::Error> {
    let last: Option<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT state, live, COALESCE(finished_at, created_at) FROM jobs \
         WHERE agent_id = $1 AND project = $2 AND state NOT IN ('sent', 'running', 'lost') \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(p.agent_id)
    .bind(&p.agent_project)
    .fetch_optional(pool)
    .await?;
    Ok(last.and_then(|(state, live, at)| {
        (state == "succeeded" && live.as_deref() == Some(version.to_string().as_str())).then_some(at)
    }))
}

/// The approval of `version` for the project `to`, if given.
///
/// # Errors
/// Database errors.
pub async fn approval(
    pool: &PgPool,
    to: &ProjectRow,
    version: Version,
) -> Result<Option<Approval>, sqlx::Error> {
    let row: Option<(String, i64)> = sqlx::query_as(
        "SELECT approved_by, approved_at FROM approvals WHERE project_id = $1 AND version = $2",
    )
    .bind(to.id)
    .bind(version.to_string())
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(by, at)| Approval { by, at }))
}

/// What the gates say about the step, from what's stored (the last health check, not a
/// fresh one).
///
/// # Errors
/// Database errors.
pub async fn report(pool: &PgPool, step: &Step) -> Result<Report, sqlx::Error> {
    let version = step.from.live.as_deref().and_then(|l| l.parse::<Version>().ok());
    let health = crate::status::last(pool, step.from.id).await?;
    let Some(v) = version else {
        return Ok(Report {
            version: None,
            succeeded_at: None,
            health,
            ready_at: None,
            approval: None,
            already_there: false,
            candidate_refused: false,
        });
    };
    let succeeded = succeeded_at(pool, &step.from, v).await?;
    let candidate_refused = v.is_candidate() && !chains::accepts_candidates(pool, &step.to).await?;
    Ok(Report {
        version: Some(v),
        succeeded_at: succeeded,
        health,
        ready_at: succeeded.map(|at| at.saturating_add(i64::from(step.chain.min_hours) * 3600)),
        approval: approval(pool, &step.to, v).await?.filter(|a| succeeded.is_some_and(|at| a.at >= at)),
        already_there: step.to.live.as_deref() == Some(v.to_string().as_str()),
        candidate_refused,
    })
}

/// Why this role can't approve promotions in the chain, if it can't.
#[must_use]
pub fn may_approve(chain: &Chain, role: Role) -> Option<String> {
    (role < chain.approver).then(|| {
        format!(
            "In chain {}, promotions are approved by {}.",
            chain.name,
            if chain.approver == Role::Admin { "admins" } else { "deployers and admins" }
        )
    })
}

/// A refused approval or promotion.
#[derive(Debug, thiserror::Error)]
pub enum GateError {
    /// Not allowed, or the gates aren't passed; the message says why.
    #[error("{0}")]
    Refused(String),
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Approves the stage's live `version` for the next stage, as `by` with `role`.
/// `Ok(false)` if it was already approved since it went live there (that approval stays);
/// an older approval is replaced.
///
/// # Errors
/// [`GateError::Refused`] when the role is too low, the version isn't the one live on the
/// stage before, the job that put it live there didn't succeed, or it's already on the next
/// stage; database errors.
pub async fn approve(
    pool: &PgPool,
    step: &Step,
    version: Version,
    by: &str,
    role: Role,
) -> Result<bool, GateError> {
    if let Some(why) = may_approve(&step.chain, role) {
        return Err(GateError::Refused(why));
    }
    let r = report(pool, step).await?;
    if r.version != Some(version) {
        return Err(GateError::Refused(format!(
            "{version} isn't the version live on {}: approve what's live there.",
            step.from.name
        )));
    }
    if r.already_there {
        return Err(GateError::Refused(format!("{version} is already live on {}.", step.to.name)));
    }
    let Some(since) = r.succeeded_at else {
        return Err(GateError::Refused(format!(
            "The job that put {version} live on {} didn't succeed: approve it once a deploy there does.",
            step.from.name
        )));
    };
    let done = sqlx::query(
        "INSERT INTO approvals (project_id, version, approved_by, approved_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (project_id, version) DO UPDATE SET approved_by = $3, approved_at = $4 \
         WHERE approvals.approved_at < $5",
    )
    .bind(step.to.id)
    .bind(version.to_string())
    .bind(by)
    .bind(now())
    .bind(since)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Checks everything a promotion of `version` needs, with a fresh health check of the stage
/// before (the hub asks its agent; up to 75 s). `Ok(())` when it may go ahead. An automatic
/// promotion (`approval_needed` false) skips the approval.
///
/// # Errors
/// [`GateError::Refused`] with the first reason it can't; database errors.
pub async fn check_promotion(
    pool: &PgPool,
    hub: Option<&crate::hub::Hub>,
    step: &Step,
    version: Version,
    approval_needed: bool,
) -> Result<(), GateError> {
    let r = report(pool, step).await?;
    if r.version != Some(version) {
        return Err(GateError::Refused(format!(
            "{version} isn't the version live on {}: promote what's live there.",
            step.from.name
        )));
    }
    if let Some(why) = r.blockers(now()).into_iter().next() {
        return Err(GateError::Refused(why));
    }
    if approval_needed && r.approval.is_none() {
        return Err(GateError::Refused(format!("{version} isn't approved for {} yet.", step.to.name)));
    }
    let fresh = crate::status::check(pool, hub, &step.from).await?;
    if !healthy_with(Some(&fresh), version) {
        let why = match &fresh.result {
            Err(e) => format!("Couldn't check {}'s health: {e}", step.from.name),
            Ok(s) if s.live.as_deref() != Some(version.to_string().as_str()) => format!(
                "{}'s script reports {} live, not {version}.",
                step.from.name,
                s.live.as_deref().unwrap_or("nothing")
            ),
            Ok(_) => format!("{}'s script reports it unhealthy.", step.from.name),
        };
        return Err(GateError::Refused(why));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::status::Snapshot;

    fn v(s: &str) -> Version {
        s.parse().unwrap()
    }

    fn checked(healthy: bool, live: &str) -> Checked {
        Checked {
            at: 1,
            result: Ok(Snapshot {
                healthy,
                live: Some(live.into()),
                previous: None,
                services: BTreeMap::new(),
            }),
        }
    }

    fn passed() -> Report {
        Report {
            version: Some(v("v1.3.0")),
            succeeded_at: Some(1000),
            health: None,
            ready_at: Some(1000 + 24 * 3600),
            approval: Some(Approval { by: "ana".into(), at: 2000 }),
            already_there: false,
            candidate_refused: false,
        }
    }

    #[test]
    fn a_version_passes_once_every_gate_does() {
        let r = passed();
        let later = 1000 + 24 * 3600;
        assert_eq!(r.blockers(later), Vec::<String>::new());
        assert!(r.ready(later, Some(&checked(true, "v1.3.0"))));
        assert!(!r.ready(later, Some(&checked(false, "v1.3.0"))), "unhealthy");
        assert!(!r.ready(later, Some(&checked(true, "v1.2.0"))), "something else is live");
        assert!(!r.ready(later, None), "not checked");
        assert!(!Report { approval: None, ..passed() }.ready(later, Some(&checked(true, "v1.3.0"))));
    }

    #[test]
    fn each_blocker_says_why() {
        let early = 1000 + 3600;
        assert_eq!(passed().blockers(early), ["The minimum time isn't over: ready in 23 h."]);
        let failed = Report { succeeded_at: None, ready_at: None, ..passed() };
        assert_eq!(
            failed.blockers(early),
            ["The job that made v1.3.0 live on the stage before didn't succeed."]
        );
        let there = Report { already_there: true, ..passed() };
        assert_eq!(there.blockers(1000 + 24 * 3600), ["v1.3.0 is already live on the next stage."]);
        let none = Report { version: None, ..passed() };
        assert_eq!(none.blockers(0), ["No release is live on the stage before."]);
    }

    #[test]
    fn waits_read_naturally() {
        assert_eq!(wait(0), "under a minute");
        assert_eq!(wait(30), "1 min");
        assert_eq!(wait(45 * 60), "45 min");
        assert_eq!(wait(3 * 3600), "3 h");
        assert_eq!(wait(3 * 3600 + 20 * 60), "3 h 20 min");
    }
}
