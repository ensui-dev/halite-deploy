//! Messages and framing between `halite-agent` and the `halite-deploy` control plane.
//!
//! - [`types`]: validated values (versions, project names, logins, labels, log lines).
//! - [`messages`]: what each side may send ([`ServerMessage`], [`AgentMessage`]).
//! - [`frame`]: length-prefixed JSON framing, with no I/O.
//!
//! A connection starts with the agent's `Hello`; the control plane answers `Welcome`
//! when [`is_compatible`] accepts the agent's protocol version, `Refused` otherwise.

pub mod frame;
pub mod messages;
pub mod types;

pub use frame::{DecodeError, EncodeError, FrameDecoder, FrameError, decode, encode};
pub use messages::{AgentMessage, DataExport, JobId, Outcome, ServerMessage, Stream};
pub use messages::{AppChange, Field, ProjectChanges, ProjectDefinition, Setting};
pub use types::{
    DataRef, Description, DisplayName, ImageRef, InvalidValue, JobTimeout, Label, LogLine, Login, MAX_IMAGES,
    Pem, ProjectName, Token, Version, VersionLabel, timeout_seconds, valid_image,
};

/// Protocol version sent in the agent's `Hello`; the control plane refuses agents it can't speak to.
pub const PROTOCOL_VERSION: u16 = 1;

/// Largest frame payload in bytes; larger (or empty) frames close the connection.
pub const MAX_FRAME: usize = 65_536;

/// Whether this build can talk to a peer speaking `protocol`. Version 1 accepts only itself.
#[must_use]
pub const fn is_compatible(protocol: u16) -> bool {
    protocol == PROTOCOL_VERSION
}
