use std::io::{self, Write};
use std::net::TcpStream;

use crate::error::DistBlockingError;
use crate::events::TimeoutStage;

/// Write as much of `buf` as the socket accepts without blocking.
///
/// Successfully written bytes are drained from `buf`. Returns `Ok(())` when
/// `buf` is empty, or the I/O error if the write fails.
pub(crate) fn try_flush_write_buf(buf: &mut Vec<u8>, socket: &mut TcpStream) -> io::Result<()> {
    while !buf.is_empty() {
        match socket.write(buf) {
            Ok(0) => break,
            Ok(n) => {
                buf.drain(..n);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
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
pub(crate) fn is_timeout_error(e: &io::Error) -> bool {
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
