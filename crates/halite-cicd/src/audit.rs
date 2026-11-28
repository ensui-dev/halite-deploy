//! The audit log: an append-only record of security-relevant events (sign-ins, account
//! and agent administration, enrolments, renewals, jobs). The database refuses changes
//! and deletions to it (triggers), so it can be trusted to show what happened.
//!
//! Recording never blocks the action it describes: a failure to write is logged as an
//! error instead.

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

/// Records an event (errors are logged, not returned).
pub async fn record(pool: &SqlitePool, e: Event<'_>) {
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let result = sqlx::query("INSERT INTO audit_log (at, actor, action, target, outcome, address, detail) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(i64::try_from(unix_now()).unwrap_or(i64::MAX))
        .bind(cut(e.actor, 100))
        .bind(e.action)
        .bind(e.target.map(|t| cut(t, 200)))
        .bind(e.outcome.as_str())
        .bind(e.address.map(|a| cut(a, 64)))
        .bind(e.detail.map(|d| cut(d, 500)))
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
