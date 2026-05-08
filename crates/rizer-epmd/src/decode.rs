//! EPMD response decoders.
//!
//! Each function takes a complete reply buffer (`&[u8]`) and returns a
//! typed value. The adapter is responsible for reading until the daemon
//! closes the socket (or until EOF for the one-shot transactions) and
//! handing the full buffer in.

use crate::error::EpmdError;
use crate::types::{KillResponse, NamesResponse, PortResponse, RegisterResponse};

/// Decode an `ALIVE2_X_RESP` (tag 118, 32-bit creation) or legacy
/// `ALIVE2_RESP` (tag 121, 16-bit creation) reply into a
/// `RegisterResponse`.
///
/// The 16-bit creation in the legacy response is widened to `u32` so
/// consumers do not branch on tag age.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is too short,
/// `Err(EpmdError::BadResponseTag)` if the leading tag is not 118 or
/// 121.
///
/// Reference: `erts/epmd/src/epmd_srv.c:817-830` (daemon-side tag
/// selection) and `lib/kernel/src/erl_epmd.erl:489-510`
/// (client-side parser).
pub fn decode_register_response(_bytes: &[u8]) -> Result<RegisterResponse, EpmdError> {
    todo!("phase 3 item 3")
}

/// Decode a `PORT2_RESP` (tag 119) into a `PortResponse`.
///
/// Returns `PortResponse::Found(NodeRegistration)` when `Result == 0`
/// or `PortResponse::NotFound { result }` when `Result > 0`.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is too short,
/// `Err(EpmdError::BadResponseTag)` if the leading tag is not 119,
/// `Err(EpmdError::BadUtf8InResponse)` if the node name field is not
/// valid UTF-8.
///
/// Reference: `erts/epmd/src/epmd_srv.c:875-907`.
pub fn decode_port_response(_bytes: &[u8]) -> Result<PortResponse, EpmdError> {
    todo!("phase 3 item 3")
}

/// Decode a `NAMES_RESP` reply into a `NamesResponse`.
///
/// The reply starts with a 4-byte big-endian EPMD port number followed
/// by zero or more `name <Name> at port <Port>\n` lines. Malformed
/// lines surface as `Err(EpmdError::MalformedNamesLine)`.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is shorter than
/// 4 bytes, `Err(EpmdError::BadUtf8InResponse)` if the body is not
/// valid UTF-8, `Err(EpmdError::MalformedNamesLine)` for any line that
/// does not match the expected format.
///
/// Reference: the `parse_line` / `parse_name` loop at
/// `lib/kernel/src/erl_epmd.erl:691-721`.
pub fn decode_names_response(_bytes: &[u8]) -> Result<NamesResponse, EpmdError> {
    todo!("phase 3 item 3")
}

/// Decode a KILL reply into a `KillResponse`.
///
/// Expects exactly 2 bytes: `b"OK"` maps to `KillResponse::Ok`,
/// `b"NO"` maps to `KillResponse::Refused`.
///
/// Returns `Err(EpmdError::Truncated)` if the buffer is shorter than 2
/// bytes, `Err(EpmdError::KillResponseUnknown)` for any other 2-byte
/// sequence.
///
/// Reference: `erts/epmd/src/epmd_srv.c:1018-1037`.
pub fn decode_kill_response(_bytes: &[u8]) -> Result<KillResponse, EpmdError> {
    todo!("phase 3 item 3")
}
