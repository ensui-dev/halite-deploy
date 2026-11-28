//! Messages and framing between `halite-agent` and the `halite-cicd` control plane.
//!
//! The codec, message types and version grammar arrive in story E1-S2; see
//! `docs/02-design.md` §2.3 for the protocol.

/// Protocol version sent in the agent's `Hello`; the control plane refuses agents it can't speak to.
pub const PROTOCOL_VERSION: u16 = 1;

/// Largest frame payload in bytes; larger (or empty) frames close the connection.
pub const MAX_FRAME: usize = 65_536;
