use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::io::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

use crate::blocking::error::DistBlockingError;
use crate::blocking::events::TimeoutStage;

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

/// Longest single `poll(2)` slice. `PollTimeout` is a millisecond `i32`, and
/// [`deadline_after`] can hand out a ten-year horizon, so the wait is sliced
/// rather than converted whole. One wake every ~24 days is not a tick.
const POLL_SLICE_MAX: Duration = Duration::from_millis(i32::MAX as u64);

/// Shortest single `poll(2)` slice. `PollTimeout` truncates sub-millisecond
/// durations to zero, which would turn the last fraction of a millisecond
/// before the deadline into a busy spin.
const POLL_SLICE_MIN: Duration = Duration::from_millis(1);

/// Accept one connection from `listener`, parking the thread in `poll(2)`
/// until the accept queue is non-empty or `deadline` passes.
///
/// The thread sleeps at the kernel level rather than waking on a fixed tick,
/// so an idle acceptor draws ~zero CPU -- the idle-draw constraint in
/// performance discipline (`CONTRIBUTING.md`). This replaces a
/// `thread::sleep(1 ms)` spin that woke a thousand times a second while
/// waiting and added up to a millisecond of accept latency.
///
/// Returns an `io::Error` of kind [`TimedOut`](io::ErrorKind::TimedOut) when
/// `deadline` passes with no connection. Every other error is the accept's
/// own; the caller decides how to classify it.
///
/// The listener is switched to non-blocking for the duration and switched
/// back before returning -- once per call, on either side of the wait loop,
/// not once per iteration of it. The non-blocking accept is not an optimisation: a
/// `poll`-readable listening socket does *not* guarantee that `accept` will
/// find a connection, because the peer can reset a queued connection between
/// the wake and the accept, and a blocking `accept` would then park past the
/// deadline with no way out. `WouldBlock` sends us back to the wait instead.
///
/// Acceptance at expiry: a connection already in the accept queue when the
/// call enters is accepted regardless of the deadline (so a zero-budget call
/// still drains a queued peer), but once the bounded wait reports that the
/// deadline has passed, no further `accept` is attempted and `TimedOut` is
/// returned.
///
/// If restoring blocking mode fails, that error is returned even when the
/// accept itself succeeded (the accepted connection is dropped): the caller's
/// listener outlives this call, and silently handing back a listener stuck in
/// non-blocking mode would break the untimed [`accept`](TcpListener::accept)
/// entry point's contract on the next call.
///
/// `pub` so the sibling TLS adapter (`crate::blocking::tls`) shares one
/// implementation rather than copying the loop.
pub fn accept_before_deadline(
    listener: &TcpListener,
    deadline: Instant,
) -> io::Result<(TcpStream, SocketAddr)> {
    listener.set_nonblocking(true)?;
    let result = accept_before_deadline_inner(listener, deadline);
    // Restore blocking mode whichever way the accept went: the listener
    // outlives this call and `accept()` (the untimed entry point) expects it.
    // A failed restore is the more consequential failure -- it persists on the
    // listener after this call returns -- so it takes precedence over a failed
    // accept and is reported even at the cost of the accepted connection.
    listener.set_nonblocking(false).and(result)
}

fn accept_before_deadline_inner(
    listener: &TcpListener,
    deadline: Instant,
) -> io::Result<(TcpStream, SocketAddr)> {
    accept_before_deadline_loop(
        deadline,
        || listener.accept(),
        |d| wait_readable_until(listener.as_fd(), d),
    )
}

fn accept_before_deadline_loop<T>(
    deadline: Instant,
    mut try_accept: impl FnMut() -> io::Result<T>,
    mut wait: impl FnMut(Instant) -> io::Result<bool>,
) -> io::Result<T> {
    loop {
        match try_accept() {
            Ok(pair) => return Ok(pair),
            // Accept queue empty, or a queued connection was reset between
            // the wake and the accept: fall through to the wait.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            // A signal landed on the accept itself; stop if the deadline has
            // already passed instead of retrying past the promised time bound.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                continue;
            }
            Err(e) => return Err(e),
        }

        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // The wait's checked return is the expiry verdict: `Ok(false)` means
        // the deadline passed, so stop here instead of accepting a connection
        // that arrived after the promised time bound.
        if !wait(deadline)? {
            return Err(io::ErrorKind::TimedOut.into());
        }
    }
}

/// Park in `poll(2)` until `fd` is readable or `deadline` passes.
///
/// Returns `Ok(true)` when `fd` became readable and `Ok(false)` when the
/// deadline passed first. `EINTR` and an expired slice both re-arm against the
/// remaining time rather than returning; every other `poll` failure is
/// returned, so a persistently failing wait surfaces instead of spinning.
///
/// `poll(2)`, the same readiness primitive the steady-state data path now
/// uses: `select` cannot represent a descriptor at or above `FD_SETSIZE`
/// (`nix`'s `FdSet` panics on one), and a process holding many descriptors
/// can land there. `poll` has no such ceiling.
///
/// `pub` because it is how a non-blocking socket waits: sibling adapters
/// (`crate::blocking::tls`) need the same bounded wait to drain a peer's
/// `close_notify` without a `SO_RCVTIMEO` round trip.
pub fn wait_readable_until(fd: BorrowedFd<'_>, deadline: Instant) -> io::Result<bool> {
    wait_until(fd, nix::poll::PollFlags::POLLIN, deadline)
}

/// Park in `poll(2)` until `fd` is writable or `deadline` passes.
///
/// The write-side counterpart of [`wait_readable_until`], with the same
/// return contract. Used by the driver's close path to bound a final flush of
/// queued bytes on a non-blocking socket.
pub fn wait_writable_until(fd: BorrowedFd<'_>, deadline: Instant) -> io::Result<bool> {
    wait_until(fd, nix::poll::PollFlags::POLLOUT, deadline)
}

fn wait_until(
    fd: BorrowedFd<'_>,
    flags: nix::poll::PollFlags,
    deadline: Instant,
) -> io::Result<bool> {
    use nix::poll::{PollFd, PollTimeout, poll};

    loop {
        let now = Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        let slice = deadline
            .saturating_duration_since(now)
            .clamp(POLL_SLICE_MIN, POLL_SLICE_MAX);
        let timeout = PollTimeout::try_from(slice).unwrap_or(PollTimeout::MAX);
        let mut fds = [PollFd::new(fd, flags)];
        match poll(&mut fds, timeout) {
            // Slice expired with nothing ready: re-check the deadline and, if
            // time remains (the slice is capped at ~24 days), re-arm.
            Ok(0) => continue,
            Ok(_) => return Ok(true),
            Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(io::Error::from(e)),
        }
    }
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

/// Map an error from the acceptor's pre-read of the `send_name` frame.
///
/// The socket carries the `handshake_timeout` read deadline, so a read
/// timeout is expected here and must surface as
/// `Timeout { AcceptHandshakeRead }` rather than a generic `Read` error --
/// the same distinction the acceptor state machine's read loop makes.
pub(crate) fn acceptor_pre_read_err(e: io::Error) -> DistBlockingError {
    if is_timeout_error(&e) {
        DistBlockingError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        }
    } else {
        DistBlockingError::Read { source: e }
    }
}

/// Return `true` for OS-level errors that signal "the read or write reached
/// its deadline without completing" in a deadline-bounded blocking context.
///
/// `TimedOut` is the canonical syscall-level signal (`SO_RCVTIMEO` /
/// `SO_SNDTIMEO` expiry on Linux); `WouldBlock` is the equivalent on
/// platforms that surface `EAGAIN` for a timed-out blocking syscall (BSDs,
/// some libcs) and is also the signal a stream in non-blocking mode emits
/// when no I/O is available. The two collapse to "timeout" only when the
/// caller has installed an explicit deadline.
///
/// # Contract
///
/// Call this **only** on errors from a `TcpStream` in blocking mode with a
/// configured `set_read_timeout` / `set_write_timeout`. That shape is the
/// *handshake* phase -- `connect`, `run_handshake`, the acceptor loops, and
/// the sibling TLS crate's handshake -- where a per-syscall `SO_RCVTIMEO` /
/// `SO_SNDTIMEO` is installed and `WouldBlock` can only mean that deadline
/// expiring.
///
/// It is **not** valid on the steady-state driver path. There the socket is
/// in non-blocking mode for the connection's whole life (see
/// [`BlockingTransport`](crate::blocking::BlockingTransport)), so `WouldBlock` means
/// "retry, no I/O available yet" and `TimedOut` means a genuine `ETIMEDOUT`
/// -- a TCP connection the kernel has given up on. Collapsing those two turns
/// a dead connection into a silent no-op that only surfaces when the net-tick
/// deadline fires. `driver.rs` therefore matches `WouldBlock` explicitly and
/// lets `TimedOut` fall through to the fatal arm.
///
/// `pub` so sibling adapter modules (`crate::blocking::tls`, ...)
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
pub(crate) fn validate_cookie(
    cookie: &str,
) -> Result<(), crate::blocking::error::DistBlockingError> {
    if let Some(ch) = cookie.chars().find(|ch| (*ch as u32) > 0xFF) {
        return Err(crate::blocking::error::DistBlockingError::CookieNotLatin1 {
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
mod frame_wire_tests {
    //! Direct wire-byte tests for the handshake frame encoders.
    //!
    //! Each test asserts the exact byte sequence produced for a known input
    //! against the wire spec at `erts/doc/guides/erl_dist_protocol.md`
    //! (status / send_challenge / challenge_ack sections).

    use super::*;

    #[test]
    fn encode_status_frame_status_ok_simultaneous_bytes() {
        // status frame: [body_len:u16 BE][b's'][status_bytes]
        // status="ok_simultaneous" => body = b's' + 15 bytes = 16 bytes.
        let got = encode_status_frame(b"ok_simultaneous").expect("under cap");
        let mut want = Vec::new();
        want.extend_from_slice(&16u16.to_be_bytes());
        want.push(b's');
        want.extend_from_slice(b"ok_simultaneous");
        assert_eq!(got, want);
    }

    #[test]
    fn encode_status_frame_status_nok_bytes() {
        // status="nok" => body = b's' + 3 bytes = 4 bytes.
        let got = encode_status_frame(b"nok").expect("under cap");
        let want = [0x00, 0x04, b's', b'n', b'o', b'k'];
        assert_eq!(got, want);
    }

    #[test]
    fn build_send_challenge_frame_known_bytes() {
        // send_challenge layout (tag 'N'):
        // [body_len:u16 BE][b'N'][flags:u64 BE][challenge:u32 BE]
        //   [creation:u32 BE][name_len:u16 BE][name]
        let flags: u64 = 0x0123_4567_89AB_CDEF;
        let challenge: u32 = 0xDEAD_BEEF;
        let creation: u32 = 0x0000_0007;
        let name = "foo@bar";
        let got = build_send_challenge_frame(flags, challenge, creation, name).expect("under cap");

        // body = 1 ('N') + 8 + 4 + 4 + 2 + name.len()
        let body_len: u16 = 1 + 8 + 4 + 4 + 2 + name.len() as u16;
        let mut want = Vec::new();
        want.extend_from_slice(&body_len.to_be_bytes());
        want.push(b'N');
        want.extend_from_slice(&flags.to_be_bytes());
        want.extend_from_slice(&challenge.to_be_bytes());
        want.extend_from_slice(&creation.to_be_bytes());
        want.extend_from_slice(&(name.len() as u16).to_be_bytes());
        want.extend_from_slice(name.as_bytes());
        assert_eq!(got, want);
    }

    #[test]
    fn build_challenge_ack_frame_known_bytes() {
        // challenge_ack layout (tag 'a'):
        // [body_len:u16 BE][b'a'][digest:16 bytes]
        // body_len = 17 always.
        let digest: [u8; 16] = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E,
            0x0F, 0x10,
        ];
        let got = build_challenge_ack_frame(&digest);
        let mut want = Vec::new();
        want.extend_from_slice(&17u16.to_be_bytes());
        want.push(b'a');
        want.extend_from_slice(&digest);
        assert_eq!(got, want);
        assert_eq!(got.len(), 2 + 17);
    }
}

#[cfg(test)]
mod frame_roundtrip_tests {
    //! Round-trip tests for the encode-side of each handshake frame.
    //!
    //! The framing pairs are exercised end-to-end through `tests/unit.rs`
    //! against the sans-io `Handshake` state machine on the decode
    //! side. These tests assert that re-parsing the bytes our encoders
    //! produce yields the original field values across the boundary cases:
    //!
    //!   - name length: 0, 1, 255, 256, then 1024 (well under the u16 cap)
    //!   - flags / challenge / creation: zeros, all-ones, mid-pattern
    //!   - digest: every byte distinct
    //!
    //! The decode side is hand-rolled here -- we exercise the encoder
    //! output independently of the state machine to guard against an
    //! encoder bug that would round-trip against a sympathetically broken
    //! decoder.

    use super::*;

    fn manual_decode_status(frame: &[u8]) -> &[u8] {
        assert!(frame.len() >= 3, "status frame too short");
        let body_len = u16::from_be_bytes([frame[0], frame[1]]) as usize;
        assert_eq!(
            body_len,
            frame.len() - 2,
            "length prefix disagrees with body"
        );
        assert_eq!(frame[2], b's', "tag must be 's'");
        &frame[3..]
    }

    fn manual_decode_send_challenge(frame: &[u8]) -> (u64, u32, u32, &str) {
        assert!(frame.len() >= 2 + 19, "send_challenge too short");
        let body_len = u16::from_be_bytes([frame[0], frame[1]]) as usize;
        assert_eq!(body_len, frame.len() - 2);
        let body = &frame[2..];
        assert_eq!(body[0], b'N');
        let flags = u64::from_be_bytes(body[1..9].try_into().unwrap());
        let challenge = u32::from_be_bytes(body[9..13].try_into().unwrap());
        let creation = u32::from_be_bytes(body[13..17].try_into().unwrap());
        let name_len = u16::from_be_bytes(body[17..19].try_into().unwrap()) as usize;
        assert_eq!(body.len(), 19 + name_len, "name length disagrees");
        let name = std::str::from_utf8(&body[19..19 + name_len]).expect("UTF-8");
        (flags, challenge, creation, name)
    }

    fn manual_decode_challenge_ack(frame: &[u8]) -> [u8; 16] {
        assert_eq!(frame.len(), 2 + 17);
        let body_len = u16::from_be_bytes([frame[0], frame[1]]);
        assert_eq!(body_len, 17);
        assert_eq!(frame[2], b'a');
        frame[3..19].try_into().unwrap()
    }

    #[test]
    fn encode_status_frame_roundtrips_across_boundary_lengths() {
        for &len in &[0usize, 1, 255, 256, 1024, u16::MAX as usize - 1] {
            let status: Vec<u8> = (0..len).map(|i| (i % 251 + 1) as u8).collect();
            let frame = encode_status_frame(&status).expect("under cap");
            let decoded = manual_decode_status(&frame);
            assert_eq!(decoded, &status[..], "status length {len}");
        }
    }

    #[test]
    fn build_send_challenge_frame_roundtrips_across_name_lengths() {
        let cases = [
            (0u64, 0u32, 0u32, "n@h"),
            (u64::MAX, u32::MAX, u32::MAX, "n@h"),
            (0xAAAA_5555_AAAA_5555, 0xDEAD_BEEF, 0x0000_0007, "node@host"),
        ];
        for (flags, challenge, creation, base) in cases {
            for &name_len in &[3usize, 7, 255, 256, 1024] {
                // Pad the base name with 'x' so name.len() == name_len.
                let mut name = base.to_owned();
                while name.len() < name_len {
                    name.push('x');
                }
                name.truncate(name_len);
                let frame = build_send_challenge_frame(flags, challenge, creation, &name)
                    .expect("under cap");
                let (f, c, cr, n) = manual_decode_send_challenge(&frame);
                assert_eq!(f, flags);
                assert_eq!(c, challenge);
                assert_eq!(cr, creation);
                assert_eq!(n, name);
            }
        }
    }

    #[test]
    fn build_challenge_ack_frame_roundtrips() {
        let digests: [[u8; 16]; 3] = [
            [0u8; 16],
            [0xFFu8; 16],
            [
                0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D,
                0x0E, 0x0F,
            ],
        ];
        for digest in digests {
            let frame = build_challenge_ack_frame(&digest);
            assert_eq!(manual_decode_challenge_ack(&frame), digest);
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

#[cfg(test)]
mod accept_before_deadline_tests {
    use std::net::TcpStream as StdTcpStream;

    use super::*;

    /// With no peer connecting, the wait parks until the deadline and then
    /// reports `TimedOut`. The elapsed time proves it parked rather than
    /// returning `WouldBlock` on the first non-blocking accept.
    #[test]
    fn times_out_after_parking_for_the_full_slice() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let started = Instant::now();
        let err = accept_before_deadline(&listener, started + Duration::from_millis(80))
            .expect_err("no peer connected");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
        assert!(
            started.elapsed() >= Duration::from_millis(70),
            "returned after {:?}; the wait did not park",
            started.elapsed()
        );
    }

    /// A peer that connects part-way through the wait is accepted, and the
    /// returned peer address is the connector's local address.
    #[test]
    fn accepts_a_connection_that_arrives_during_the_wait() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let joiner = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            StdTcpStream::connect(addr).expect("connect")
        });

        let (stream, peer_addr) =
            accept_before_deadline(&listener, Instant::now() + Duration::from_secs(5))
                .expect("connection accepted");
        let client = joiner.join().expect("connector thread");
        assert_eq!(peer_addr, client.local_addr().expect("client local_addr"));
        assert_eq!(stream.peer_addr().expect("peer_addr"), peer_addr);
    }

    /// The listener is handed back in blocking mode whichever way the wait
    /// went, so the untimed `accept()` entry point still blocks. A leaked
    /// non-blocking flag would make the trailing `accept()` return
    /// `WouldBlock` immediately instead of waiting for the peer.
    ///
    /// The witness must be the untimed `accept()` itself: the timed helper
    /// tolerates a leaked flag (it polls a non-blocking fd and still accepts),
    /// so only a call that must block can tell the two modes apart. The
    /// untimed accept therefore runs on its own thread, and the test thread
    /// bounds the wait so a wedged accept fails with a message instead of
    /// hanging the suite.
    #[test]
    fn restores_blocking_mode_after_a_timeout() {
        use std::sync::mpsc;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let joiner = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            StdTcpStream::connect(addr).expect("connect")
        });

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(listener.accept());
        });
        // The connector sleeps 20 ms before connecting, so a leaked
        // non-blocking flag surfaces as an immediate WouldBlock error here,
        // well before the connection arrives.
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok((_stream, _peer))) => {}
            Ok(Err(err)) => panic!("blocking accept must wait for the peer: {err}"),
            Err(_) => panic!("the untimed accept never returned within 5s"),
        }
        joiner.join().expect("connector thread");
    }

    /// Once the bounded wait reports expiry (`Ok(false)`), no further `accept`
    /// is attempted even if a connection arrived right as the deadline passed.
    ///
    /// Fail-when-reverted: ignoring `wait`'s `bool` return loops back to
    /// `try_accept()` and accepts the post-expiry connection.
    #[test]
    fn does_not_retry_accept_after_wait_expires() {
        let mut accept_calls = 0usize;
        let deadline = Instant::now() + Duration::from_secs(5);
        let err = accept_before_deadline_loop(
            deadline,
            || {
                accept_calls += 1;
                if accept_calls == 1 {
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                } else {
                    Ok("late_peer")
                }
            },
            |_d| Ok(false),
        )
        .expect_err("expired wait must return TimedOut");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            accept_calls, 1,
            "accept must not be retried after wait reported expiry"
        );
    }

    /// An `EINTR` on `accept` past the deadline returns `TimedOut` instead of
    /// retrying `accept` after the promised time bound.
    ///
    /// Fail-when-reverted: unconditional `continue` on `Interrupted` invokes
    /// `try_accept` a second time and accepts the post-deadline peer.
    #[test]
    fn interrupted_accept_past_deadline_returns_timed_out() {
        let mut accept_calls = 0usize;
        let past_deadline = Instant::now() - Duration::from_millis(1);
        let err = accept_before_deadline_loop(
            past_deadline,
            || {
                accept_calls += 1;
                if accept_calls == 1 {
                    Err(io::Error::from(io::ErrorKind::Interrupted))
                } else {
                    Ok("post_deadline_peer")
                }
            },
            |_d| panic!("wait must not be entered after expired EINTR"),
        )
        .expect_err("EINTR past deadline must return TimedOut");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(accept_calls, 1);
    }

    /// A connection already queued at entry is still accepted under a
    /// zero/expired budget.
    #[test]
    fn accepts_already_queued_peer_even_at_expired_deadline() {
        let past_deadline = Instant::now() - Duration::from_millis(1);
        let got = accept_before_deadline_loop(
            past_deadline,
            || Ok("queued_peer"),
            |_d| panic!("wait must not be entered when a peer is already queued"),
        )
        .expect("already-queued peer must be accepted");
        assert_eq!(got, "queued_peer");
    }
}
