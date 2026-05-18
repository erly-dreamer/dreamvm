use std::io;
use std::time::{Duration, Instant};

use crate::error::DistBlockingError;
use crate::events::TimeoutStage;

/// Compute `Instant::now() + timeout` with saturation on overflow.
///
/// The naive `Instant::now() + Duration::from_secs(u64::MAX / 2)` panics
/// because `Instant + Duration` overflows when the requested deadline
/// exceeds `Instant`'s representable range. Callers passing
/// effectively-unbounded timeouts (the no-deadline shape of
/// `DistListener::accept()`) must use this helper to cap at a saner
/// horizon (~10 years from now) rather than crashing the acceptor thread.
pub(crate) fn deadline_after(timeout: Duration) -> Instant {
    Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(60 * 60 * 24 * 365 * 10))
}

/// Map a handshake-phase write error to `DistBlockingError`.
pub(crate) fn handshake_write_err(e: io::Error) -> DistBlockingError {
    if is_timeout_error(&e) {
        DistBlockingError::Timeout {
            stage: TimeoutStage::HandshakeWrite,
        }
    } else {
        DistBlockingError::Write { source: e }
    }
}

/// Return `true` for OS-level timeout errors (`TimedOut` or `WouldBlock`).
///
/// `pub` so sibling adapter crates (`rizer-erldist-tls-blocking`, ...) can
/// reuse the canonical timeout-classification logic rather than copying it
/// per-crate.
pub fn is_timeout_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Encode a dist-handshake status frame: `[len:2][b's'][status_bytes]`.
pub(crate) fn encode_status_frame(status: &[u8]) -> Vec<u8> {
    let body_len = 1 + status.len();
    let mut buf = Vec::with_capacity(2 + body_len);
    buf.extend_from_slice(&(body_len as u16).to_be_bytes());
    buf.push(b's');
    buf.extend_from_slice(status);
    buf
}

/// Encode a dist `send_challenge` frame (tag `'N'`).
pub(crate) fn build_send_challenge_frame(
    flags: u64,
    challenge: u32,
    creation: u32,
    name: &str,
) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let body_len = 1 + 8 + 4 + 4 + 2 + name_bytes.len();
    let mut buf = Vec::with_capacity(2 + body_len);
    buf.extend_from_slice(&(body_len as u16).to_be_bytes());
    buf.push(b'N');
    buf.extend_from_slice(&flags.to_be_bytes());
    buf.extend_from_slice(&challenge.to_be_bytes());
    buf.extend_from_slice(&creation.to_be_bytes());
    buf.extend_from_slice(&name_len.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf
}

/// Encode a dist `challenge_ack` frame (tag `'a'`).
pub(crate) fn build_challenge_ack_frame(digest: &[u8; 16]) -> Vec<u8> {
    let body_len = 1 + 16;
    let mut buf = Vec::with_capacity(2 + body_len);
    buf.extend_from_slice(&(body_len as u16).to_be_bytes());
    buf.push(b'a');
    buf.extend_from_slice(digest);
    buf
}

/// Compute `MD5(cookie_bytes ++ challenge_decimal_string)`.
pub(crate) fn compute_digest(cookie: &str, challenge: u32) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update(cookie.as_bytes());
    h.update(challenge.to_string().as_bytes());
    h.finalize().into()
}
