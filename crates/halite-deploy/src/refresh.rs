//! Refreshing a chain stage from production (epic E7, story S5b, D64, D79, D80): the stage
//! gets the last stage's version, then a copy of its data. The last stage's script exports
//! the copy to the project's own storage and reports a reference; the stage's script
//! imports it. Halite Deploy only passes the reference on: it never holds the data.
//!
//! Only for chains with "copy data" on, both projects declared with `refresh_data = true`,
//! started by an admin with a recent second factor. Copies are scrubbed of personal data
//! unless the chain allows unscrubbed copies (a separate setting). A refresh runs its jobs
//! one after another; a failed step ends it.

use std::time::Duration;

use halite_deploy_proto::{Login, ProjectName, Version};
use sqlx::PgPool;

use crate::audit::{self, Event, Outcome};
use crate::ca::unix_now;
use crate::chains::{self, Chain};
use crate::jobs::{self, Action};
use crate::projects::{self, ProjectRow};
use crate::web::AppState;

/// How often a running refresh looks at its current job.
pub const POLL: Duration = Duration::from_millis(500);
/// The longest a refresh waits for one job before giving up on it.
pub const MAX_WAIT: Duration = Duration::from_hours(3);

/// One refresh, as stored.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct RefreshRow {
    /// Its ID.
    pub id: i64,
    /// Who started it.
    pub requested_by: String,
    /// `running`, `succeeded` or `failed`.
    pub state: String,
    /// `version`, `export`, `import` or `done`.
    pub step: String,
    /// The version it brought the stage to, if it deployed one.
    pub version: Option<String>,
    /// The jobs it ran.
    pub deploy_job: Option<i64>,
    /// The export on the last stage.
    pub export_job: Option<i64>,
    /// The import on the stage.
    pub import_job: Option<i64>,
    /// Why it failed.
    pub message: Option<String>,
    /// When it started.
    pub created_at: i64,
    /// When it ended.
    pub finished_at: Option<i64>,
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

/// The stage `target` is refreshed from (its chain's last stage), if it's an earlier stage.
///
/// # Errors
/// Database errors.
pub async fn source_of(
    pool: &PgPool,
    target: &ProjectRow,
) -> Result<Option<(Chain, ProjectRow)>, sqlx::Error> {
    let Some(chain) = chains::of_project(pool, &target.name).await? else { return Ok(None) };
    let Some(last) = chain.stages.last().filter(|l| **l != target.name).cloned() else { return Ok(None) };
    Ok(projects::find(pool, &last).await?.map(|source| (chain, source)))
}

/// The latest refresh of this stage, if any.
///
/// # Errors
/// Database errors.
pub async fn last(pool: &PgPool, target_id: i64) -> Result<Option<RefreshRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, requested_by, state, step, version, deploy_job, export_job, import_job, message, created_at, finished_at \
         FROM refreshes WHERE target_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(target_id)
    .fetch_optional(pool)
    .await
}

/// Ends the refreshes a restart interrupted (their jobs may still finish on their own).
///
/// # Errors
/// Database errors.
pub async fn interrupted(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE refreshes SET state = 'failed', message = 'the control plane restarted during the refresh; check both projects and start it again', finished_at = $1 WHERE state = 'running'",
    )
    .bind(now())
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}

/// Why a refresh can't start now, if it can't (the role and second factor are checked by
/// the caller).
///
/// # Errors
/// Database errors.
async fn refusal(
    state: &AppState,
    chain: &Chain,
    target: &ProjectRow,
    source: &ProjectRow,
) -> Result<Option<String>, sqlx::Error> {
    if !chain.copy_data {
        return Ok(Some(format!(
            "Chain {} doesn't allow copying data: an admin turns it on first.",
            chain.name
        )));
    }
    for p in [source, target] {
        if !crate::agents::takes_refresh_data(&state.db, p.agent_id, &p.agent_project).await? {
            return Ok(Some(format!(
                "{} doesn't take data refreshes: its server's agent must set refresh_data = true for it.",
                p.name
            )));
        }
        let online = state.hub.as_ref().is_some_and(|h| h.connected().iter().any(|c| c.id == p.agent_id));
        if !online {
            return Ok(Some(format!("{}'s server is offline.", p.name)));
        }
        if jobs::active(&state.db, p.agent_id, &p.agent_project).await?.is_some() {
            return Ok(Some(format!("A job is still running on {}.", p.name)));
        }
    }
    let running: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM refreshes WHERE target_id = $1 AND state = 'running'")
            .bind(target.id)
            .fetch_optional(&state.db)
            .await?;
    if running.is_some() {
        return Ok(Some(format!("{} is already being refreshed.", target.name)));
    }
    Ok(None)
}

async fn record(state: &AppState, by: &str, target: &str, outcome: Outcome, detail: &str) {
    audit::record(
        &state.db,
        Event {
            actor: by,
            action: "chain.refresh",
            target: Some(target),
            outcome,
            address: None,
            detail: Some(detail),
        },
    )
    .await;
}

/// Starts refreshing `target` from its chain's last stage, as `by`; runs in the background.
/// Returns the refresh's ID, or why it can't start.
///
/// # Errors
/// The reason, for the person who asked.
pub async fn start(state: &AppState, target: &ProjectRow, by: &str) -> Result<i64, String> {
    let fail = |e: sqlx::Error| {
        tracing::error!("cannot start a refresh: {e}");
        "Try again.".to_owned()
    };
    let Some((chain, source)) = source_of(&state.db, target).await.map_err(fail)? else {
        return Err(format!(
            "{} isn't an earlier stage of a chain: there's nothing to refresh it from.",
            target.name
        ));
    };
    if let Some(why) = refusal(state, &chain, target, &source).await.map_err(fail)? {
        record(state, by, &target.name, Outcome::Denied, &why).await;
        return Err(why);
    }
    let (id,): (i64,) = sqlx::query_as(
        "INSERT INTO refreshes (chain_id, target_id, source_id, requested_by, state, step, created_at) \
         VALUES ($1, $2, $3, $4, 'running', 'version', $5) RETURNING id",
    )
    .bind(chain.id)
    .bind(target.id)
    .bind(source.id)
    .bind(by)
    .bind(now())
    .fetch_one(&state.db)
    .await
    .map_err(fail)?;
    let detail = format!(
        "refresh {id} from {}{}",
        source.name,
        if chain.unscrubbed_data { " (unscrubbed copies allowed)" } else { "" }
    );
    record(state, by, &target.name, Outcome::Ok, &detail).await;
    let (st, by, target_name) = (state.clone(), by.to_owned(), target.name.clone());
    tokio::spawn(async move {
        let result = drive(&st, id, &chain, &source.name, &target_name, &by).await;
        finish(&st, id, &target_name, &by, result).await;
    });
    Ok(id)
}

async fn set_step(pool: &PgPool, id: i64, step: &str, column: &str, job: i64) {
    let sql = match column {
        "deploy_job" => "UPDATE refreshes SET step = $2, deploy_job = $3 WHERE id = $1",
        "export_job" => "UPDATE refreshes SET step = $2, export_job = $3 WHERE id = $1",
        _ => "UPDATE refreshes SET step = $2, import_job = $3 WHERE id = $1",
    };
    if let Err(e) = sqlx::query(sql).bind(id).bind(step).bind(job).execute(pool).await {
        tracing::warn!("cannot record refresh {id}'s step: {e}");
    }
}

/// Starts a job and waits for it to end; `Err` with the reason unless it succeeded.
async fn run_job(state: &AppState, p: &ProjectRow, action: &Action, by: &str) -> Result<i64, String> {
    let (Some(hub), Ok(project), Ok(login)) =
        (state.hub.as_ref(), p.agent_project.parse::<ProjectName>(), by.parse::<Login>())
    else {
        return Err("this control plane has no agent connections".into());
    };
    let id =
        jobs::start(&state.db, hub, p.agent_id, &project, action, &login).await.map_err(|e| e.to_string())?;
    hub.job_changed(i64::try_from(id).ok());
    let id = i64::try_from(id).unwrap_or_default();
    let deadline = tokio::time::Instant::now() + MAX_WAIT;
    loop {
        tokio::time::sleep(POLL).await;
        match jobs::get(&state.db, id).await {
            Ok(Some(job)) if job.finished() => {
                return if job.state == "succeeded" {
                    Ok(id)
                } else {
                    Err(format!(
                        "job {id} on {} ended {}: {}",
                        p.name,
                        job.state,
                        job.message.unwrap_or_default()
                    ))
                };
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("refresh: cannot read job {id}: {e}"),
        }
        if tokio::time::Instant::now() > deadline {
            return Err(format!("job {id} on {} didn't end within {} h", p.name, MAX_WAIT.as_secs() / 3600));
        }
    }
}

/// The refresh's steps in order: the version (if different), the export, the import.
async fn drive(
    state: &AppState,
    id: i64,
    chain: &Chain,
    source: &str,
    target: &str,
    by: &str,
) -> Result<(), String> {
    let find = |name: &str| {
        let pool = state.db.clone();
        let name = name.to_owned();
        async move {
            projects::find(&pool, &name).await.ok().flatten().ok_or_else(|| format!("project {name} is gone"))
        }
    };
    let (src, dst) = (find(source).await?, find(target).await?);
    if let Some(v) = src.live.as_deref().and_then(|l| l.parse::<Version>().ok())
        && dst.live.as_deref() != Some(v.to_string().as_str())
    {
        let dst_major = dst.live.as_deref().and_then(|l| l.parse::<Version>().ok()).map(Version::major);
        let major = dst_major.is_some_and(|m| m != v.major());
        let _ = sqlx::query("UPDATE refreshes SET version = $2 WHERE id = $1")
            .bind(id)
            .bind(v.to_string())
            .execute(&state.db)
            .await;
        let job = run_job(state, &dst, &Action::Deploy { version: v, major }, by).await?;
        set_step(&state.db, id, "export", "deploy_job", job).await;
    } else {
        let _ = sqlx::query("UPDATE refreshes SET step = 'export' WHERE id = $1")
            .bind(id)
            .execute(&state.db)
            .await;
    }
    let export = run_job(state, &src, &Action::Export { unscrubbed: chain.unscrubbed_data }, by).await?;
    set_step(&state.db, id, "import", "export_job", export).await;
    let Some(copy) = jobs::export_of(&state.db, export).await.map_err(|e| e.to_string())? else {
        return Err(format!("job {export} didn't report where the copy is"));
    };
    if !copy.scrubbed && !chain.unscrubbed_data {
        return Err("the export isn't scrubbed of personal data, which this chain doesn't allow".into());
    }
    let import =
        run_job(state, &find(target).await?, &Action::Import { reference: copy.reference }, by).await?;
    set_step(&state.db, id, "done", "import_job", import).await;
    Ok(())
}

async fn finish(state: &AppState, id: i64, target: &str, by: &str, result: Result<(), String>) {
    let (st, message) = match &result {
        Ok(()) => ("succeeded", None),
        Err(why) => ("failed", Some(why.as_str())),
    };
    if let Err(e) =
        sqlx::query("UPDATE refreshes SET state = $2, message = $3, finished_at = $4 WHERE id = $1")
            .bind(id)
            .bind(st)
            .bind(message)
            .bind(now())
            .execute(&state.db)
            .await
    {
        tracing::error!("cannot record the end of refresh {id}: {e}");
    }
    match result {
        Ok(()) => record(state, by, target, Outcome::Ok, &format!("refresh {id} finished")).await,
        Err(why) => record(state, by, target, Outcome::Failed, &format!("refresh {id} failed: {why}")).await,
    }
}
