//! The audit log, shared with the other Halite apps (`halite-audit`): an append-only
//! record of security-relevant events, refused changes and deletions by the database.
//!
//! Entries recorded before the rename to hosts (D106) keep what they were recorded with,
//! since the log is append-only: actors `agent:<name>` and actions `agent.…`. They're read
//! here under their new names, `host:<name>` and `host.…`, and found by them.

use sqlx::PgPool;

pub use halite_audit::{DENIED_WINDOW, Entry, Event, Filter, Outcome, SCHEMA, cli_actor, record};

const OLD: &str = "agent";
const NEW: &str = "host";

/// The current name for an actor or action recorded under the old one.
fn renamed(s: &str, sep: char) -> String {
    match s.strip_prefix(OLD).filter(|rest| rest.starts_with(sep)) {
        Some(rest) => format!("{NEW}{rest}"),
        None => s.to_owned(),
    }
}

/// The old name for a current actor or action, to find entries recorded before the rename.
fn old_name(s: &str, sep: char) -> Option<String> {
    s.strip_prefix(NEW).filter(|rest| rest.starts_with(sep)).map(|rest| format!("{OLD}{rest}"))
}

fn shown(mut e: Entry) -> Entry {
    e.actor = renamed(&e.actor, ':');
    e.action = renamed(&e.action, '.');
    e
}

/// The newest entries, under current names.
///
/// # Errors
/// The database error.
pub async fn recent(pool: &PgPool, limit: i64) -> Result<Vec<Entry>, sqlx::Error> {
    Ok(halite_audit::recent(pool, limit).await?.into_iter().map(shown).collect())
}

/// Entries matching `filter`, newest first, under current names; a `host:` actor or `host.`
/// action also finds entries recorded under the old names.
///
/// # Errors
/// The database error.
pub async fn search(pool: &PgPool, filter: &Filter, limit: i64) -> Result<Vec<Entry>, sqlx::Error> {
    let mut entries = halite_audit::search(pool, filter, limit).await?;
    let old_actor = filter.actor.as_deref().and_then(|a| old_name(a, ':'));
    let old_action = filter.action.as_deref().and_then(|a| old_name(a, '.'));
    if old_actor.is_some() || old_action.is_some() {
        let old = Filter {
            actor: old_actor.or_else(|| filter.actor.clone()),
            action: old_action.or_else(|| filter.action.clone()),
            outcome: filter.outcome.clone(),
            before: filter.before,
        };
        entries.extend(halite_audit::search(pool, &old, limit).await?);
        entries.sort_by_key(|e| std::cmp::Reverse(e.id));
        entries.dedup_by_key(|e| e.id);
        entries.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    Ok(entries.into_iter().map(shown).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_names_read_as_new() {
        assert_eq!(renamed("agent:vclubroom-prod", ':'), "host:vclubroom-prod");
        assert_eq!(renamed("agent.images", '.'), "host.images");
        assert_eq!(renamed("agentx", ':'), "agentx");
        assert_eq!(renamed("admin-a", ':'), "admin-a");
        assert_eq!(old_name("host:prod", ':').as_deref(), Some("agent:prod"));
        assert_eq!(old_name("host.", '.').as_deref(), Some("agent."));
        assert_eq!(old_name("hostile", ':'), None);
    }
}
