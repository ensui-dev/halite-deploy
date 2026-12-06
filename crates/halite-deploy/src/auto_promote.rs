//! Auto-promote (epic E7, story S4d, D64): in a chain with auto-promote on, a version moves
//! to the next stage by itself once the gates other than approval pass: live there after a
//! successful job, the minimum time over, and healthy in a fresh check. Never a major
//! version, nor a first release to a stage with no release live (a person promotes those), and at most one attempt per version and stage each
//! time it arrives on the stage before. Runs every minute, as `auto-promote`.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use halite_deploy_proto::{Login, ProjectName, Version};

use crate::audit::{self, Event, Outcome};
use crate::ca::unix_now;
use crate::chains;
use crate::gates::{self, GateError, Step};
use crate::jobs::{self, Action};
use crate::projects;
use crate::web::AppState;

/// The actor and login automatic promotions run as.
pub const ACTOR: &str = "auto-promote";
/// How often the chains are looked at.
pub const EVERY: Duration = Duration::from_mins(1);

/// Refusals already recorded, so a waiting version isn't recorded every minute: (stage,
/// version, reason). Forgotten when the process restarts.
static REPORTED: Mutex<Option<HashSet<(i64, String, String)>>> = Mutex::new(None);

fn first_time(to: i64, version: Version, why: &str) -> bool {
    let mut seen = REPORTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    seen.get_or_insert_with(HashSet::new).insert((to, version.to_string(), why.to_owned()))
}

fn now() -> i64 {
    i64::try_from(unix_now()).unwrap_or(i64::MAX)
}

async fn record(state: &AppState, to: &str, outcome: Outcome, detail: &str) {
    audit::record(
        &state.db,
        Event {
            actor: ACTOR,
            action: "chain.promote",
            target: Some(to),
            outcome,
            address: None,
            detail: Some(detail),
        },
    )
    .await;
}

/// Looks at every auto-promoting chain once and starts the promotions that are due;
/// returns how many started.
pub async fn tick(state: &AppState) -> usize {
    let Ok(all) = chains::list(&state.db).await else { return 0 };
    let mut started = 0;
    for chain in all.into_iter().filter(|c| c.auto_promote) {
        for pair in chain.stages.windows(2) {
            let (Ok(Some(from)), Ok(Some(to))) =
                (projects::find(&state.db, &pair[0]).await, projects::find(&state.db, &pair[1]).await)
            else {
                continue;
            };
            let step = Step { chain: chain.clone(), from, to };
            if consider(state, &step).await {
                started += 1;
            }
        }
    }
    started
}

/// Promotes the stage's live version if it's due; whether a job started.
async fn consider(state: &AppState, step: &Step) -> bool {
    let Ok(r) = gates::report(&state.db, step).await else { return false };
    let (Some(v), Some(since)) = (r.version, r.succeeded_at) else { return false };
    if !r.blockers(now()).is_empty() {
        return false;
    }
    let to = &step.to;
    // Never a major version: and when no release is live on the next stage (nothing yet,
    // or a build label), whether it's another major can't be told, so a person promotes it.
    let live_major = to.live.as_deref().and_then(|l| l.parse::<Version>().ok()).map(Version::major);
    if live_major != Some(v.major()) {
        let why = match live_major {
            Some(_) => {
                format!("{v} is another major version than the one live on {}: a person promotes it", to.name)
            }
            None => format!(
                "no release is live on {} to compare {v} with: a person promotes the first one",
                to.name
            ),
        };
        if first_time(to.id, v, &why) {
            record(state, &to.name, Outcome::Denied, &why).await;
        }
        return false;
    }
    // One attempt per arrival on the stage before: a failed promotion isn't retried.
    let tried: Option<(i64,)> = sqlx::query_as(
        "SELECT id FROM jobs WHERE agent_id = $1 AND project = $2 AND version = $3 AND requested_by = $4 AND created_at >= $5 LIMIT 1",
    )
    .bind(to.agent_id)
    .bind(&to.agent_project)
    .bind(v.to_string())
    .bind(ACTOR)
    .bind(since)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some(hub) = state.hub.as_ref() else { return false };
    let online = hub.connected().iter().any(|c| c.id == to.agent_id);
    let busy = jobs::active(&state.db, to.agent_id, &to.agent_project).await.ok().flatten().is_some();
    if tried.is_some() || !online || busy {
        return false;
    }
    match gates::check_promotion(&state.db, Some(hub), step, v, false).await {
        Ok(()) => {}
        Err(GateError::Refused(why)) => {
            if first_time(to.id, v, &why) {
                record(state, &to.name, Outcome::Denied, &format!("{v}: {why}")).await;
            }
            return false;
        }
        Err(GateError::Db(e)) => {
            tracing::warn!("auto-promote: {e}");
            return false;
        }
    }
    let (Ok(project), Ok(by)) = (to.agent_project.parse::<ProjectName>(), ACTOR.parse::<Login>()) else {
        return false;
    };
    match jobs::start(
        &state.db,
        hub,
        to.agent_id,
        &project,
        &Action::Deploy { version: v, major: false },
        &by,
    )
    .await
    {
        Ok(id) => {
            hub.job_changed(i64::try_from(id).ok());
            let detail = format!("{v} from {}: job {id} (automatic)", step.from.name);
            record(state, &to.name, Outcome::Ok, &detail).await;
            true
        }
        Err(e) => {
            record(state, &to.name, Outcome::Denied, &format!("{v}: {e}")).await;
            false
        }
    }
}

/// Runs [`tick`] every [`EVERY`] until the process ends.
pub async fn run(state: AppState) {
    let mut every = tokio::time::interval(EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let started = tick(&state).await;
        if started > 0 {
            tracing::info!("auto-promote started {started} promotion(s)");
        }
    }
}
