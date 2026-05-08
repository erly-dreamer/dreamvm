//! EPMD request encoders.
//!
//! Each function constructs a complete EPMD request frame (2-byte
//! big-endian length prefix + tag + body) ready to write to the wire.
//! Inputs are validated before any bytes are produced; a malformed
//! request never reaches the wire.

use crate::error::EpmdError;
use crate::types::RegisterRequest;

/// Encode a `RegisterRequest` into an `ALIVE2_REQ` frame.
///
/// Frame layout: 2-byte big-endian length prefix (covering tag and body),
/// tag byte 120, then body fields in the order specified by
/// `erl_dist_protocol.md`.
///
/// Returns `Err(EpmdError::NameLengthExceeded)` for names longer than
/// 255 bytes and `Err(EpmdError::NameContainsNul)` for names containing
/// NUL bytes.
///
/// Reference: `lib/kernel/src/erl_epmd.erl:438-447`.
pub fn encode_register(_req: &RegisterRequest) -> Result<Vec<u8>, EpmdError> {
    todo!("phase 3 item 3")
}

/// Encode a `PORT_PLEASE2_REQ` frame for the given node name.
///
/// Frame layout: 2-byte big-endian length prefix, tag byte 122, then
/// the name as raw UTF-8 bytes (no NUL terminator on the wire).
///
/// Returns `Err(EpmdError::NameLengthExceeded)` for names longer than
/// 255 bytes and `Err(EpmdError::NameContainsNul)` for names containing
/// NUL bytes.
///
/// Reference: `erts/epmd/src/epmd_srv.c:845-872`.
pub fn encode_port_please(_name: &str) -> Result<Vec<u8>, EpmdError> {
    todo!("phase 3 item 3")
}

/// Encode a `NAMES_REQ` frame.
///
/// Frame layout: 2-byte big-endian length prefix + single tag byte 110.
///
/// Reference: `lib/kernel/src/erl_epmd.erl:660-661`.
pub fn encode_names() -> Vec<u8> {
    todo!("phase 3 item 3")
}

/// Encode a `KILL_REQ` frame.
///
/// Frame layout: 2-byte big-endian length prefix + single tag byte 107.
///
/// Reference: `erts/epmd/src/epmd.h:37`.
pub fn encode_kill() -> Vec<u8> {
    todo!("phase 3 item 3")
}
