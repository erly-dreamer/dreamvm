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

/// Return `true` for OS-level errors that signal "the read or write reached
/// its deadline without completing" in a deadline-bounded blocking context.
///
/// `TimedOut` is the canonical syscall-level signal (`SO_RCVTIMEO` /
/// `SO_SNDTIMEO` expiry on Linux); `WouldBlock` is the equivalent on
/// platforms that surface `EAGAIN` for a timed-out blocking syscall (BSDs,
/// some libcs) and is the signal a stream in non-blocking mode emits when
/// no I/O is available -- but only when the caller has installed an
/// explicit deadline does that semantic collapse to "timeout."
///
/// # Contract
///
/// Call this **only** on errors from a `TcpStream` with a configured
/// `set_read_timeout` / `set_write_timeout` (the deadline-bounded
/// blocking shape this adapter uses everywhere). On a stream in
/// non-blocking mode without a configured deadline, `WouldBlock`
/// means "retry, no I/O available yet," not "timeout"; the caller must
/// not collapse the two.
///
/// `pub` so sibling adapter crates (`erly-erldist-tls-blocking`, ...)
/// can reuse the same classification rather than copying it per-crate.
/// Sibling crates inherit this contract.
pub fn is_timeout_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Maximum body length for a dist handshake frame: the wire-level length
/// prefix is a single big-endian `u16`, so any body that does not fit in
/// `u16::MAX` cannot be encoded.
pub(crate) const HANDSHAKE_FRAME_BODY_MAX: usize = u16::MAX as usize;

/// Encode a dist-handshake status frame: `[len:2][b's'][status_bytes]`.
///
/// Returns `HandshakeFrameTooLarge` if `1 + status.len()` would not fit in
/// the wire's `u16` length prefix. All in-tree callers pass static byte
/// strings well under the cap (`b"nok"`, `b"not_allowed"`,
/// `b"ok_simultaneous"`), so the check is defensive against
/// adapter-boundary misuse rather than reachable from a user payload.
pub(crate) fn encode_status_frame(status: &[u8]) -> Result<Vec<u8>, DistBlockingError> {
    let body_len = 1 + status.len();
    if body_len > HANDSHAKE_FRAME_BODY_MAX {
        return Err(DistBlockingError::HandshakeFrameTooLarge {
            len: body_len,
            max: HANDSHAKE_FRAME_BODY_MAX,
        });
    }
    let mut buf = Vec::with_capacity(2 + body_len);
    buf.extend_from_slice(&(body_len as u16).to_be_bytes());
    buf.push(b's');
    buf.extend_from_slice(status);
    Ok(buf)
}

/// Encode a dist `send_challenge` frame (tag `'N'`).
///
/// Returns `HandshakeFrameTooLarge` if the encoded body would not fit in the
/// wire's `u16` length prefix. The `name_len` sub-field is itself a `u16`,
/// so any name longer than `u16::MAX` is also rejected up-front.
/// `NodeName::parse` (erly-symbols) caps names at 255 codepoints (well
/// within `u16`); the check is defensive against the symbol-cap drifting.
pub(crate) fn build_send_challenge_frame(
    flags: u64,
    challenge: u32,
    creation: u32,
    name: &str,
) -> Result<Vec<u8>, DistBlockingError> {
    let name_bytes = name.as_bytes();
    let body_len = 1 + 8 + 4 + 4 + 2 + name_bytes.len();
    if name_bytes.len() > u16::MAX as usize || body_len > HANDSHAKE_FRAME_BODY_MAX {
        return Err(DistBlockingError::HandshakeFrameTooLarge {
            len: body_len,
            max: HANDSHAKE_FRAME_BODY_MAX,
        });
    }
    let name_len = name_bytes.len() as u16;
    let mut buf = Vec::with_capacity(2 + body_len);
    buf.extend_from_slice(&(body_len as u16).to_be_bytes());
    buf.push(b'N');
    buf.extend_from_slice(&flags.to_be_bytes());
    buf.extend_from_slice(&challenge.to_be_bytes());
    buf.extend_from_slice(&creation.to_be_bytes());
    buf.extend_from_slice(&name_len.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    Ok(buf)
}

/// Encode a dist `challenge_ack` frame (tag `'a'`).
///
/// The body is always `1 + 16 = 17` bytes -- well within the `u16` cap --
/// so no overflow check is needed. Kept as a `Vec` return for symmetry
/// with the sibling builders.
pub(crate) fn build_challenge_ack_frame(digest: &[u8; 16]) -> Vec<u8> {
    let body_len = 1 + 16;
    let mut buf = Vec::with_capacity(2 + body_len);
    buf.extend_from_slice(&(body_len as u16).to_be_bytes());
    buf.push(b'a');
    buf.extend_from_slice(digest);
    buf
}

/// Validate that every codepoint in `cookie` fits in a single Latin-1 byte.
///
/// OTP's `gen_digest/2` (`dist_util.erl:546-547`) feeds the cookie atom's
/// byte list into MD5, one byte per codepoint. A codepoint above `0xFF`
/// cannot be represented as one Latin-1 byte; OTP would surface this as
/// `{error, bad_cookie}` before any digest is computed, distinct from the
/// digest-mismatch case (`recv_challenge_reply_failed`).
///
/// Call this once at handshake entry; afterwards [`compute_digest`] is
/// infallible w.r.t. encoding.
pub(crate) fn validate_cookie(cookie: &str) -> Result<(), crate::error::DistBlockingError> {
    if let Some(ch) = cookie.chars().find(|ch| (*ch as u32) > 0xFF) {
        return Err(crate::error::DistBlockingError::CookieNotLatin1 {
            codepoint: ch as u32,
        });
    }
    Ok(())
}

/// Compute `MD5(Latin-1(cookie) ++ challenge_decimal_string)`.
///
/// OTP formula: `erlang:md5([atom_to_list(Cookie)|integer_to_list(Challenge)])`.
/// `atom_to_list/1` yields codepoints; `erlang:md5/1` treats each integer as a
/// single byte (Latin-1, not UTF-8). For pure-ASCII cookies the encodings are
/// identical; codepoints 0x80..=0xFF differ: UTF-8 encodes them as two bytes,
/// OTP feeds one byte per codepoint. Using `cookie.as_bytes()` (UTF-8) produces
/// a wrong digest for such cookies.
///
/// # Precondition
///
/// `cookie` must contain only codepoints <= U+00FF. Call
/// [`validate_cookie`] once at handshake entry; codepoints above the cap
/// are wrapped via `as u8` here, which would produce a wrong digest
/// silently. The validation is moved out so this function is infallible
/// in the hot handshake path.
///
/// Reference: `dist_util.erl:gen_digest/2` lines 546-547.
pub(crate) fn compute_digest(cookie: &str, challenge: u32) -> [u8; 16] {
    use md5::{Digest, Md5};
    debug_assert!(
        cookie.chars().all(|ch| (ch as u32) <= 0xFF),
        "compute_digest called with non-Latin-1 cookie; validate_cookie missed"
    );
    let mut h = Md5::new();
    for ch in cookie.chars() {
        h.update([ch as u8]);
    }
    h.update(challenge.to_string().as_bytes());
    h.finalize().into()
}

#[cfg(test)]
mod is_timeout_tests {
    use super::*;

    #[test]
    fn is_timeout_error_recognises_timed_out() {
        let e = io::Error::from(io::ErrorKind::TimedOut);
        assert!(is_timeout_error(&e));
    }

    #[test]
    fn is_timeout_error_recognises_would_block() {
        // In a deadline-bounded blocking context this is the equivalent
        // signal on platforms that surface EAGAIN for blocking syscalls.
        let e = io::Error::from(io::ErrorKind::WouldBlock);
        assert!(is_timeout_error(&e));
    }

    #[test]
    fn is_timeout_error_rejects_other_kinds() {
        for kind in [
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::Interrupted,
        ] {
            let e = io::Error::from(kind);
            assert!(!is_timeout_error(&e), "unexpected timeout for {kind:?}");
        }
    }
}

#[cfg(test)]
mod frame_cap_tests {
    use super::*;

    #[test]
    fn encode_status_frame_rejects_body_exceeding_u16_cap() {
        // body_len = 1 + status.len(); cap is u16::MAX. A status of
        // u16::MAX bytes makes body_len = u16::MAX + 1, which overflows.
        let oversize = vec![0u8; u16::MAX as usize];
        match encode_status_frame(&oversize) {
            Err(DistBlockingError::HandshakeFrameTooLarge { len, max }) => {
                assert_eq!(len, u16::MAX as usize + 1);
                assert_eq!(max, HANDSHAKE_FRAME_BODY_MAX);
            }
            other => panic!("expected HandshakeFrameTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn encode_status_frame_accepts_max_body() {
        // Largest body the wire allows: u16::MAX bytes total =>
        // status.len() = u16::MAX - 1.
        let just_under = vec![0u8; u16::MAX as usize - 1];
        let frame = encode_status_frame(&just_under).expect("at cap");
        assert_eq!(frame.len(), 2 + u16::MAX as usize);
    }

    #[test]
    fn build_send_challenge_frame_rejects_oversized_name() {
        // A name with u16::MAX bytes pushes body_len past the cap because of
        // the 19-byte header (`'N' + 8 flags + 4 challenge + 4 creation + 2
        // name_len`).
        let huge_name = "x".repeat(u16::MAX as usize);
        match build_send_challenge_frame(0, 0, 0, &huge_name) {
            Err(DistBlockingError::HandshakeFrameTooLarge { len, max }) => {
                assert!(len > max, "len {len} must exceed max {max}");
            }
            other => panic!("expected HandshakeFrameTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn build_send_challenge_frame_accepts_realistic_name() {
        // NodeName cap is 255 codepoints (`erly-symbols` node_name.rs).
        let name = "node@".to_owned() + &"h".repeat(250);
        let frame = build_send_challenge_frame(0, 0, 0, &name).expect("under cap");
        // 2-byte length prefix + 19-byte header + name bytes.
        assert_eq!(frame.len(), 2 + 19 + name.len());
    }
}
