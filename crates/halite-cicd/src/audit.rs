//! The audit log: an append-only record of security-relevant events (sign-ins, account
//! and agent administration, enrolments, renewals, jobs). The database refuses changes
//! and deletions to it (triggers), so it can be trusted to show what happened.
//!
//! Recording never blocks the action it describes: a failure to write is logged as an
//! error instead.
//!
//! Because nothing can ever be removed, refusals can't be allowed to grow it without
//! bound: a denied event that repeats (same action, actor, target and address) is recorded
//! at most once per [`DENIED_WINDOW`]; the next one recorded says how many were folded in.
//! Successful and failed events are always recorded.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use tracing::error;

use crate::ca::unix_now;

/// How an action ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It happened.
    Ok,
    /// It was refused (wrong credentials, lockout, revoked, …).
    Denied,
    /// It was attempted and broke.
    Failed,
}

impl Outcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Denied => "denied",
            Self::Failed => "failed",
        }
    }
}

/// One event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event<'a> {
    /// Who: a user's login, `agent:<name>`, `cli:<unix user>`, or `anonymous`.
    pub actor: &'a str,
    /// What, as a dotted code, e.g. `signin.password`, `agent.revoke`, `job.start`.
    pub action: &'a str,
    /// On what (a user, an agent, a job), if anything.
    pub target: Option<&'a str>,
    /// How it ended.
    pub outcome: Outcome,
    /// The client's address, if known.
    pub address: Option<&'a str>,
    /// A short detail (cut to 500 characters).
    pub detail: Option<&'a str>,
}

/// How often one repeated refusal is recorded.
pub const DENIED_WINDOW: Duration = Duration::from_mins(1);
/// Most distinct refusals tracked for folding (older ones are forgotten first).
const MAX_TRACKED: usize = 10_000;

/// Repeated refusals: key → (when the last one was recorded, how many were folded since).
static DENIED: LazyLock<Mutex<HashMap<String, (Instant, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// For a denied event: `None` to skip it (folded into the last record), or how many were
/// folded since that record.
fn fold_denied(key: String, now: Instant) -> Option<u64> {
    let mut seen = DENIED.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() >= MAX_TRACKED {
        seen.retain(|_, (at, _)| now.duration_since(*at) < DENIED_WINDOW);
        if seen.len() >= MAX_TRACKED {
            seen.clear();
        }
    }
    match seen.get_mut(&key) {
        Some((at, folded)) if now.duration_since(*at) < DENIED_WINDOW => {
            *folded += 1;
            None
        }
        Some((at, folded)) => {
            let n = *folded;
            *at = now;
            *folded = 0;
            Some(n)
        }
        None => {
            seen.insert(key, (now, 0));
            Some(0)
        }
    }
}

/// Records an event (errors are logged, not returned). Repeated refusals are folded (see
/// the module documentation).
pub async fn record(pool: &SqlitePool, e: Event<'_>) {
    let mut folded_note = None;
    if e.outcome == Outcome::Denied {
        let db = pool.connect_options().get_filename().display().to_string();
        let key = format!(
            "{db}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
            e.action,
            e.actor,
            e.target.unwrap_or(""),
            e.address.unwrap_or("")
        );
        match fold_denied(key, Instant::now()) {
            None => return,
            Some(0) => {}
            Some(n) => folded_note = Some(format!("+{n} more like this in the minute before")),
        }
    }
    let detail = match (e.detail, &folded_note) {
        (Some(d), Some(n)) => Some(format!("{d}; {n}")),
        (None, Some(n)) => Some(n.clone()),
        (d, None) => d.map(str::to_owned),
    };
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let result = sqlx::query("INSERT INTO audit_log (at, actor, action, target, outcome, address, detail) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
        .bind(cut(e.actor, 100))
        .bind(e.action)
        .bind(e.target.map(|t| cut(t, 200)))
        .bind(e.outcome.as_str())
        .bind(e.address.map(|a| cut(a, 64)))
        .bind(detail.as_deref().map(|d| cut(d, 500)))
        .execute(pool)
        .await;
    if let Err(err) = result {
        error!("cannot write the audit log ({} {} by {}): {err}", e.action, e.outcome.as_str(), e.actor);
    }
}

/// The actor for command-line actions: `cli:` and the invoking Unix user.
#[must_use]
pub fn cli_actor() -> String {
    let user =
        std::env::var("SUDO_USER").or_else(|_| std::env::var("USER")).unwrap_or_else(|_| "unknown".into());
    format!("cli:{}", user.chars().filter(char::is_ascii_graphic).take(64).collect::<String>())
}

/// One recorded event.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Entry {
    /// Sequence number.
    pub id: i64,
    /// When (Unix seconds).
    pub at: i64,
    /// Who.
    pub actor: String,
    /// What.
    pub action: String,
    /// On what.
    pub target: Option<String>,
    /// ok, denied or failed.
    pub outcome: String,
    /// From where.
    pub address: Option<String>,
    /// Detail.
    pub detail: Option<String>,
}

/// The most recent events, newest first.
///
/// # Errors
/// The database error.
pub async fn recent(pool: &SqlitePool, limit: i64) -> Result<Vec<Entry>, sqlx::Error> {
    sqlx::query_as::<_, Entry>("SELECT id, at, actor, action, target, outcome, address, detail FROM audit_log ORDER BY id DESC LIMIT ?")
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// Filters for [`search`]; empty fields match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Exact actor.
    pub actor: Option<String>,
    /// Action, or the start of one (`signin.` matches every sign-in event).
    pub action: Option<String>,
    /// ok, denied or failed.
    pub outcome: Option<String>,
    /// Only events older than this ID (for paging).
    pub before: Option<i64>,
}

/// Events matching `filter`, newest first.
///
/// # Errors
/// The database error.
pub async fn search(pool: &SqlitePool, filter: &Filter, limit: i64) -> Result<Vec<Entry>, sqlx::Error> {
    // A prefix match with LIKE's wildcards escaped, so `%` or `_` match only themselves.
    let prefix = filter
        .action
        .as_ref()
        .map(|a| format!("{}%", a.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    sqlx::query_as::<_, Entry>(
        "SELECT id, at, actor, action, target, outcome, address, detail FROM audit_log \
         WHERE (?1 IS NULL OR actor = ?1) AND (?2 IS NULL OR action LIKE ?2 ESCAPE '\\') AND (?3 IS NULL OR outcome = ?3) \
         AND (?4 IS NULL OR id < ?4) ORDER BY id DESC LIMIT ?5",
    )
    .bind(&filter.actor)
    .bind(prefix)
    .bind(&filter.outcome)
    .bind(filter.before)
    .bind(limit)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_refusals_are_folded_per_window() {
        let t0 = Instant::now();
        let key = || "test-fold-key".to_owned();
        assert_eq!(fold_denied(key(), t0), Some(0), "the first is recorded");
        for i in 1..=5 {
            assert_eq!(fold_denied(key(), t0 + Duration::from_secs(i)), None, "folded within the window");
        }
        assert_eq!(
            fold_denied(key(), t0 + DENIED_WINDOW + Duration::from_secs(1)),
            Some(5),
            "then recorded with the count"
        );
        assert_eq!(fold_denied("test-fold-other".into(), t0), Some(0), "other keys are separate");
    }

    #[tokio::test]
    async fn a_flood_of_refusals_adds_one_entry_per_minute() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::open(&dir.path().join("data")).await.unwrap();
        for _ in 0..50 {
            record(
                &pool,
                Event {
                    actor: "webhook",
                    action: "webhook.registry",
                    target: Some("p"),
                    outcome: Outcome::Denied,
                    address: Some("198.51.100.1"),
                    detail: None,
                },
            )
            .await;
        }
        record(
            &pool,
            Event {
                actor: "webhook",
                action: "webhook.registry",
                target: Some("p"),
                outcome: Outcome::Denied,
                address: Some("198.51.100.2"),
                detail: None,
            },
        )
        .await;
        record(
            &pool,
            Event {
                actor: "webhook",
                action: "webhook.registry",
                target: Some("p"),
                outcome: Outcome::Ok,
                address: Some("198.51.100.1"),
                detail: None,
            },
        )
        .await;
        let all = recent(&pool, 100).await.unwrap();
        assert_eq!(all.len(), 3, "one per address for the refusals, and the success");
    }
    use crate::db;

    #[tokio::test]
    async fn events_are_recorded_and_cannot_be_changed_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(&dir.path().join("data")).await.unwrap();
        record(
            &pool,
            Event {
                actor: "mario-f",
                action: "signin.password",
                target: None,
                outcome: Outcome::Denied,
                address: Some("203.0.113.9"),
                detail: Some(&"x".repeat(1000)),
            },
        )
        .await;
        let all = recent(&pool, 10).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(
            (all[0].actor.as_str(), all[0].action.as_str(), all[0].outcome.as_str()),
            ("mario-f", "signin.password", "denied")
        );
        assert_eq!(all[0].detail.as_deref().map(str::len), Some(500));
        for sql in [
            "UPDATE audit_log SET outcome = 'ok'",
            "DELETE FROM audit_log",
            "UPDATE audit_log SET actor = 'someone-else' WHERE id = 1",
        ] {
            let err = sqlx::query(sql).execute(&pool).await.unwrap_err();
            assert!(err.to_string().contains("append-only"), "{sql}: {err}");
        }
        assert_eq!(recent(&pool, 10).await.unwrap(), all);
    }

    #[test]
    fn cli_actor_names_the_unix_user() {
        assert!(cli_actor().starts_with("cli:"));
    }
}
