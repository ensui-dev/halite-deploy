//! halite-agent: runs on each application server, connects out to the Halite Deploy
//! control plane over mutual TLS, and carries out a fixed set of actions for the
//! projects in its local configuration.

pub mod backoff;
pub mod config;
pub mod connection;
pub mod enrol;
pub mod identity;
pub mod lock;
pub mod overrides;
pub mod project_cli;
pub mod script;
pub mod state;
pub mod tls;

pub use config::Config;
pub use connection::{Agent, End, Timing};
