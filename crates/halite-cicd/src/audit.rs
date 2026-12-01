//! The audit log, shared with the other Halite apps (`halite-audit`): an append-only
//! record of security-relevant events, refused changes and deletions by the database.

pub use halite_audit::{
    DENIED_WINDOW, Entry, Event, Filter, Outcome, SCHEMA, cli_actor, recent, record, search,
};
