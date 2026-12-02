//! Auto-deploy to a chain's first stage (epic E7, story S3, decision D64): when the signed
//! registry webhook reports a version that wasn't in the project's list before, the
//! first stage of its chain (usually QA) deploys it, as the `auto-deploy` actor.
//!
//! Only the newest new version is deployed, and only if it's newer than the live one.
//! A new major version is never deployed on its own: its review has to be confirmed by
//! hand. Nothing is deployed the first time a project's versions are read (there's no
//! "before" to compare with), nor when the server is offline or busy; each skip is in
//! the audit log.

use halite_cicd_proto::{Login, ProjectName, Version};

use crate::audit::{self, Event, Outcome};
use crate::projects::ProjectRow;
use crate::web::AppState;

/// The actor recorded for automatic deploys (reserved: no account can have this login).
pub const ACTOR: &str = "auto-deploy";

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
