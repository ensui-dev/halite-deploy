//! Framing: each message travels as a 4-byte big-endian length followed by that many
//! bytes of JSON. No I/O here: callers feed bytes in and get messages out, so the same
//! code serves the agent, the control plane, tests and fuzzers.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::MAX_FRAME;

/// Size of the length prefix.
pub const HEADER_LEN: usize = 4;

/// Most bytes a [`FrameDecoder`] buffers: two maximum-size frames. A peer that sends
/// more without them being consumed is misbehaving.
pub const MAX_BUFFERED: usize = 2 * (HEADER_LEN + MAX_FRAME);

/// The byte stream broke the framing rules. The connection must be closed: the
/// decoder can't find the next frame boundary after this.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// A frame announced zero bytes.
    #[error("empty frame")]
    Empty,
    /// A frame announced more than [`MAX_FRAME`] bytes.
    #[error("frame of {0} bytes exceeds the {MAX_FRAME}-byte limit")]
    TooLarge(u32),
    /// More than [`MAX_BUFFERED`] bytes are waiting to be decoded.
    #[error("more than {MAX_BUFFERED} bytes buffered")]
    Overflow,
}

/// A message couldn't be encoded.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    /// Serialisation failed (doesn't happen for this crate's message types).
    #[error("could not serialise message: {0}")]
    Json(#[from] serde_json::Error),
    /// The encoded message is larger than [`MAX_FRAME`].
    #[error("message of {0} bytes exceeds the {MAX_FRAME}-byte limit")]
    TooLarge(usize),
}

/// A frame's payload isn't a valid message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid message: {0}")]
pub struct DecodeError(String);

/// Longest error text kept from the JSON parser (it can quote input).
const MAX_ERROR_TEXT: usize = 200;

/// Encodes a message as one frame (length prefix + JSON).
///
/// # Errors
/// [`EncodeError::TooLarge`] if the JSON is longer than [`MAX_FRAME`] bytes.
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, EncodeError> {
    let payload = serde_json::to_vec(message)?;
    if payload.len() > MAX_FRAME {
        return Err(EncodeError::TooLarge(payload.len()));
    }
    let len = u32::try_from(payload.len()).map_err(|_| EncodeError::TooLarge(payload.len()))?;
    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes one frame's payload into a message. The payload must be exactly one JSON
/// object of the expected kind: unknown types or fields, trailing data, invalid UTF-8
/// or invalid values are all rejected.
///
/// # Errors
/// [`DecodeError`] describing the first problem found.
pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> Result<T, DecodeError> {
    serde_json::from_slice(payload).map_err(|e| {
        let text: String = e.to_string().chars().take(MAX_ERROR_TEXT).collect();
        DecodeError(text)
    })
}

/// Splits a byte stream into frame payloads.
///
/// Push bytes as they arrive, then take frames until [`FrameDecoder::next_frame`]
/// returns `Ok(None)`. Oversized frames are rejected from their length prefix alone,
/// before their bytes are buffered.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    failed: Option<FrameError>,
}

impl FrameDecoder {
    /// A decoder with nothing buffered.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds received bytes.
    ///
    /// # Errors
    /// [`FrameError::Overflow`] if more than [`MAX_BUFFERED`] bytes would be waiting,
    /// or the decoder's earlier error if it already failed.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), FrameError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        if self.buf.len() + bytes.len() > MAX_BUFFERED {
            return Err(self.fail(FrameError::Overflow));
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    /// Takes the next complete frame's payload, if one has fully arrived.
    ///
    /// # Errors
    /// [`FrameError::Empty`] or [`FrameError::TooLarge`] when the next length prefix
    /// breaks the rules; every later call returns the same error.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let Some(header) = self.buf.first_chunk::<HEADER_LEN>() else {
            return Ok(None);
        };
        let len = u32::from_be_bytes(*header);
        if len == 0 {
            return Err(self.fail(FrameError::Empty));
        }
        let Ok(n) = usize::try_from(len) else {
            return Err(self.fail(FrameError::TooLarge(len)));
        };
        if n > MAX_FRAME {
            return Err(self.fail(FrameError::TooLarge(len)));
        }
        if self.buf.len() < HEADER_LEN + n {
            return Ok(None);
        }
        let payload = self.buf[HEADER_LEN..HEADER_LEN + n].to_vec();
        self.buf.drain(..HEADER_LEN + n);
        Ok(Some(payload))
    }

    /// Bytes received but not yet returned as frames.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    fn fail(&mut self, e: FrameError) -> FrameError {
        self.buf = Vec::new();
        self.failed = Some(e.clone());
        e
    }
}
