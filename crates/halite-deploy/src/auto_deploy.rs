//! Auto-deploy to a chain's first stage (epic E7, story S3, decision D64): when the signed
//! registry webhook reports a version that wasn't in the project's list before, the
//! first stage of its chain (usually QA) deploys it, as the `auto-deploy` actor.
//!
//! Only the newest new version is deployed, and only if it's newer than the live one.
//! A new major version is never deployed on its own: its review has to be confirmed by
//! hand. Nothing is deployed the first time a project's versions are read (there's no
//! "before" to compare with), nor when the server is offline or busy; each skip is in
//! the audit log.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use halite_deploy_proto::{Login, ProjectName, Version};

use crate::audit::{self, Event, Outcome};
use crate::projects::ProjectRow;
use crate::web::AppState;

/// The actor recorded for automatic deploys (reserved: no account can have this login).
pub const ACTOR: &str = "auto-deploy";

/// Signed webhooks' registry reads, coalesced per project: at most one read runs and one
/// more waits, whatever the number of calls. Signed reads skip the usual 10-second floor,
/// and webhooks have no replay window, so a replayed request must not mean unlimited
/// registry reads.
#[derive(Debug, Default)]
pub struct Reads {
    /// Projects with a read running, and whether another one is waiting.
    running: Mutex<HashMap<i64, bool>>,
}

/// What a signed webhook call leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Begun {
    /// No read was running: start one.
    Start,
    /// A read is running: one more will follow it.
    Queued,
    /// A read is running and another already waits: nothing more to do.
    Coalesced,
}

impl Reads {
    /// Records a signed call for a project.
    pub fn begin(&self, project_id: i64) -> Begun {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        match running.get_mut(&project_id) {
            None => {
                running.insert(project_id, false);
                Begun::Start
            }
            Some(waiting @ false) => {
                *waiting = true;
                Begun::Queued
            }
            Some(true) => Begun::Coalesced,
        }
    }

    /// A read finished: true if another one waits (and should run now).
    pub fn finish(&self, project_id: i64) -> bool {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(waiting @ true) = running.get_mut(&project_id) {
            *waiting = false;
            return true;
        }
        running.remove(&project_id);
        false
    }

    /// Forgets a project's reads, e.g. when the task running them stopped early.
    fn forget(&self, project_id: i64) {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).remove(&project_id);
    }
}

/// Runs the reads a [`Begun::Start`] stands for: [`after_webhook`], again while another
/// call waits. If the task stops early (a panic), the project is forgotten, so later
/// webhooks start reads again.
pub async fn run_reads(state: AppState, p: ProjectRow, images: Vec<String>) {
    struct Forget<'a>(&'a Reads, i64, bool);
    impl Drop for Forget<'_> {
        fn drop(&mut self) {
            if !self.2 {
                self.0.forget(self.1);
            }
        }
    }
    let reads = state.webhook_reads.clone();
    let mut guard = Forget(&reads, p.id, false);
    loop {
        after_webhook(&state, &p, &images).await;
        if !reads.finish(p.id) {
            break;
        }
    }
    guard.2 = true;
}

/// What to do after the versions were read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Deploy this version.
    Deploy(Version),
    /// Don't, for this reason (recorded in the audit log).
    Skip(String),
    /// Nothing new to deploy.
    Nothing,
}

/// Decides from the versions before and after the webhook's read and what's live.
#[must_use]
pub fn decide(before: Option<&[Version]>, after: &[Version], live: Option<&str>) -> Decision {
    let Some(before) = before else { return Decision::Nothing };
    let Some(newest) = after.iter().filter(|v| !before.contains(v)).max().copied() else {
        return Decision::Nothing;
    };
    let live = live.and_then(|l| l.parse::<Version>().ok());
    match live {
        Some(l) if newest <= l => Decision::Nothing,
        Some(l) if newest.major() != l.major() => Decision::Skip(format!(
            "{newest} is another major version than the live {l}: deploy it from the dashboard once its review is done"
        )),
        _ => Decision::Deploy(newest),
    }
}

/// After a signed webhook: reads the project's versions now and, if it's the first stage
/// of a chain, deploys a new version as [`decide`] says.
pub async fn after_webhook(state: &AppState, p: &ProjectRow, images: &[String]) {
    let before = crate::versions::known(&state.db, p.id).await;
    let read =
        crate::versions::read_now(&state.db, &state.registry, state.keys.as_deref(), p.id, images).await;
    if read.error.is_some() {
        return;
    }
    let first_stage = crate::chains::of_project(&state.db, &p.name)
        .await
        .ok()
        .flatten()
        .is_some_and(|c| c.stages.first() == Some(&p.name));
    if !first_stage {
        return;
    }
    let candidates = crate::chains::accepts_candidates(&state.db, p).await.unwrap_or(false);
    let after: Vec<Version> = read.versions.into_iter().filter(|v| candidates || !v.is_candidate()).collect();
    match decide(before.as_deref(), &after, p.live.as_deref()) {
        Decision::Nothing => {}
        Decision::Skip(why) => record(state, p, Outcome::Denied, &why).await,
        Decision::Deploy(version) => deploy(state, p, version).await,
    }
}

async fn deploy(state: &AppState, p: &ProjectRow, version: Version) {
    let (Some(hub), Ok(project), Ok(by)) =
        (state.hub.as_ref(), p.agent_project.parse::<ProjectName>(), ACTOR.parse::<Login>())
    else {
        record(state, p, Outcome::Denied, &format!("{version}: this control plane has no agent connections"))
            .await;
        return;
    };
    let action = crate::jobs::Action::Deploy { version, major: false };
    match crate::jobs::start(&state.db, hub, p.agent_id, &project, &action, &by).await {
        Ok(id) => {
            hub.job_changed(i64::try_from(id).ok());
            record(state, p, Outcome::Ok, &format!("{version}, new in the registry: job {id}")).await;
        }
        Err(e) => record(state, p, Outcome::Denied, &format!("{version}, new in the registry: {e}")).await,
    }
}

async fn record(state: &AppState, p: &ProjectRow, outcome: Outcome, detail: &str) {
    if outcome == Outcome::Denied {
        tracing::warn!("auto-deploy to {} skipped: {detail}", p.name);
    }
    audit::record(
        &state.db,
        Event {
            actor: ACTOR,
            action: "chain.auto_deploy",
            target: Some(&p.name),
            outcome,
            address: None,
            detail: Some(detail),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(list: &[&str]) -> Vec<Version> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    #[test]
    fn signed_reads_coalesce_to_one_running_and_one_waiting() {
        let r = Reads::default();
        assert_eq!(r.begin(1), Begun::Start);
        assert_eq!(r.begin(1), Begun::Queued);
        assert_eq!(r.begin(1), Begun::Coalesced);
        assert_eq!(r.begin(1), Begun::Coalesced);
        assert_eq!(r.begin(2), Begun::Start, "per project");
        assert!(r.finish(1), "the waiting read runs");
        assert_eq!(r.begin(1), Begun::Queued);
        assert!(r.finish(1));
        assert!(!r.finish(1), "nothing waits any more");
        assert_eq!(r.begin(1), Begun::Start, "idle again");
    }

    #[test]
    fn only_the_newest_new_version_newer_than_live_is_deployed() {
        let before = v(&["v1.2.0", "v1.1.0"]);
        let after = v(&["v1.3.1", "v1.3.0", "v1.2.0", "v1.1.0"]);
        assert_eq!(decide(Some(&before), &after, Some("v1.2.0")), Decision::Deploy(v(&["v1.3.1"])[0]));
        assert_eq!(
            decide(Some(&before), &after, None),
            Decision::Deploy(v(&["v1.3.1"])[0]),
            "nothing live yet"
        );
        assert_eq!(
            decide(Some(&before), &after, Some("main@abc1234")),
            Decision::Deploy(v(&["v1.3.1"])[0]),
            "a label isn't a version to compare with"
        );
        assert_eq!(decide(Some(&before), &before, Some("v1.2.0")), Decision::Nothing, "nothing new");
        assert_eq!(decide(None, &after, Some("v1.2.0")), Decision::Nothing, "first read: no before");
        assert_eq!(
            decide(Some(&before), &v(&["v1.1.1", "v1.2.0"]), Some("v1.2.0")),
            Decision::Nothing,
            "a new patch of an older line isn't newer than live"
        );
    }

    #[test]
    fn candidates_count_and_new_majors_wait_for_a_person() {
        let before = v(&["v1.2.0"]);
        assert_eq!(
            decide(Some(&before), &v(&["v1.3.0-rc.1", "v1.2.0"]), Some("v1.2.0")),
            Decision::Deploy(v(&["v1.3.0-rc.1"])[0])
        );
        assert_eq!(
            decide(
                Some(&v(&["v1.3.0-rc.1", "v1.2.0"])),
                &v(&["v1.3.0", "v1.3.0-rc.1", "v1.2.0"]),
                Some("v1.3.0-rc.1")
            ),
            Decision::Deploy(v(&["v1.3.0"])[0]),
            "the release after its candidate"
        );
        match decide(Some(&before), &v(&["v2.0.0", "v1.2.0"]), Some("v1.2.0")) {
            Decision::Skip(why) => {
                assert!(why.starts_with("v2.0.0 is another major version than the live v1.2.0"), "{why}");
            }
            other => panic!("{other:?}"),
        }
    }
}
