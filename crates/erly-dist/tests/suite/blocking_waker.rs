//! Unit tests for [`PipeWaker`] and the waker-based [`Adapter::poll`] loop.
//!
//! ADR 0030 contract:
//! - A blocked `poll(LONG_TIMEOUT)` returns promptly after `wake()` is called.
//! - `wake()` on a cloned waker after the adapter is dropped: no panic, no
//!   SIGPIPE, the process continues normally.

use std::time::{Duration, Instant};

use erly_dist::blocking::{AdapterWaker, PipeWaker};

// A concrete adapter is needed to test the waker. We use MockAdapter from
// the otp-harness mock feature, which implements Adapter with a no-op waker
// that doesn't exercise the pipe. Instead, we test via the real DistConnection
// path or a dedicated waker test that exercises the WakeupPipe directly.
//
// The most robust test: exercise the WakeupPipe primitives directly, then
// verify the timing guarantee via a thread that wakes a readiness wait
// parked in poll(2).

use erly_dist::blocking::waker::{WakeupPipe, drain_wakeup};

/// Verify that `PipeWaker::wake()` makes a blocking readiness wait return
/// within a bounded latency.
///
/// A thread sleeps briefly then calls `waker.wake()`. The test thread parks
/// in `poll(2)` with a 30-second timeout (far beyond the test budget). The
/// test asserts that the wait is still pending when the wake is sent and then
/// returns far inside the timeout, proving that `wake()` actually interrupts
/// it.
#[test]
fn wake_interrupts_blocked_readiness_wait() {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::unix::io::AsFd;

    let pipe = WakeupPipe::new().expect("wakeup pipe allocation");
    let waker = PipeWaker::from_tx(std::sync::Arc::clone(&pipe.tx));

    let waker_thread = waker.clone();
    let returned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let returned_seen = std::sync::Arc::clone(&returned);
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        // The wait must still be pending when the wake is sent; otherwise an
        // immediate return would pass for the wrong reason.
        assert!(
            !returned_seen.load(std::sync::atomic::Ordering::SeqCst),
            "the readiness wait returned before the wake was sent"
        );
        waker_thread.wake();
    });

    let start = Instant::now();

    // Block in poll(2) with a 30-second timeout.
    let wakeup_fired = {
        let wakeup_bfd = pipe.rx.as_fd();
        let mut fds = [PollFd::new(wakeup_bfd, PollFlags::POLLIN)];
        let timeout = PollTimeout::try_from(Duration::from_secs(30)).unwrap_or(PollTimeout::MAX);
        let ready = poll(&mut fds, timeout).expect("poll(2) must not fail");
        assert_eq!(ready, 1, "poll(2) must report the wakeup descriptor ready");
        fds[0]
            .revents()
            .is_some_and(|r| r.contains(PollFlags::POLLIN))
    };

    returned.store(true, std::sync::atomic::Ordering::SeqCst);
    let elapsed = start.elapsed();

    // The wait returned: drain the wakeup fd.
    if wakeup_fired {
        drain_wakeup(pipe.rx.as_fd());
    }

    t.join().expect("thread panicked");

    assert!(
        wakeup_fired,
        "expected the wakeup fd to fire, but it did not"
    );
    // The wait has a 30 s timeout; returning anywhere well inside it shows the
    // wake, not the timeout, ended the wait.
    assert!(
        elapsed < Duration::from_secs(10),
        "the readiness wait took {elapsed:?}; expected the wake to end it long before the 30s timeout"
    );
}

/// Verify that `PipeWaker::wake()` after the read end of the wakeup pipe has
/// been dropped does not panic and does not raise SIGPIPE. This covers the
/// pipe primitive only; it does not exercise an adapter's teardown.
///
/// The test process must survive this call; if SIGPIPE were raised (the
/// default handler terminates the process), the test binary would exit and
/// the test framework would report a failure. If `wake()` panicked, the
/// `#[test]` harness would catch it and report a failure.
#[test]
fn wake_after_wakeup_pipe_drop_no_panic_no_sigpipe() {
    let pipe = WakeupPipe::new().expect("wakeup pipe allocation");
    let waker = PipeWaker::from_tx(std::sync::Arc::clone(&pipe.tx));
    let waker_clone = waker.clone();

    // Drop the pipe (read end), as an adapter being destroyed would.
    drop(pipe);

    // Call wake() on both the original and the clone: neither should panic or
    // kill the process via SIGPIPE.
    waker.wake();
    waker_clone.wake();

    // If we reach here, the test passes.
}

// ---------------------------------------------------------------------------
// Integration: DistConnection::poll is interrupted by wake()
// ---------------------------------------------------------------------------
//
// These tests create a real DistConnection (via a scripted in-process harness),
// block in poll with a long timeout, and verify that waker.wake() causes the
// poll to return promptly -- within a tight time budget.
//
// This is the ADR 0030 contract test at the adapter level, as opposed to the
// WakeupPipe primitive test above.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

use erly_dist::blocking::{AddressFamily, ConnectOptions, TickConfig, connect_at};
use erly_dist::{Adapter, DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

const COOKIE: &str = "wakertestcookie";
const HARNESS_CHALLENGE: u32 = 12345;
const HARNESS_CREATION: u32 = 3;

fn local_identity() -> HandshakeIdentity {
    HandshakeIdentity::new(
        NodeName::parse("local@127.0.0.1").expect("valid"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    )
}

fn peer_name() -> NodeName {
    NodeName::parse("peer@127.0.0.1").expect("valid")
}

fn frame(body: &[u8]) -> Vec<u8> {
    let len = body.len() as u16;
    let mut buf = Vec::with_capacity(2 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(body);
    buf
}

fn build_send_challenge(flags: u64, challenge: u32, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut body = Vec::new();
    body.push(b'N');
    body.extend_from_slice(&flags.to_be_bytes());
    body.extend_from_slice(&challenge.to_be_bytes());
    body.extend_from_slice(&creation.to_be_bytes());
    body.extend_from_slice(&name_len.to_be_bytes());
    body.extend_from_slice(name_bytes);
    frame(&body)
}

fn build_challenge_ack(digest: &[u8; 16]) -> Vec<u8> {
    let mut body = vec![b'a'];
    body.extend_from_slice(digest);
    frame(&body)
}

fn build_status(status: &[u8]) -> Vec<u8> {
    let mut body = vec![b's'];
    body.extend_from_slice(status);
    frame(&body)
}

/// MD5(Latin-1(cookie) ++ challenge_decimal_string).
///
/// Matches production `internal::compute_digest`. See
/// `blocking_unit::allow_simultaneous_latin1_cookie_handshake_succeeds` for
/// the rationale (OTP feeds one byte per codepoint, not UTF-8 bytes; the two
/// disagree for codepoints 0x80..=0xFF).
fn test_digest(cookie: &str, challenge: u32) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    for ch in cookie.chars() {
        debug_assert!(
            (ch as u32) <= 0xFF,
            "test_digest harness assumes a Latin-1 cookie; got codepoint U+{:04X}",
            ch as u32
        );
        h.update([ch as u8]);
    }
    h.update(challenge.to_string().as_bytes());
    h.finalize().into()
}

/// Bind a listener and return its address and the harness thread's handle
/// immediately. The thread completes the dist handshake as the acceptor, then
/// keeps the socket open and silent, draining inbound bytes until the peer
/// closes or the 10 s read timeout expires.
fn spawn_idle_harness() -> (SocketAddr, std::thread::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = l.local_addr().expect("local_addr");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = l.accept().expect("accept");
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(5))).ok();

        // Drain send_name frame.
        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).expect("read len");
        let flen = u16::from_be_bytes(len_buf) as usize;
        let mut _f = vec![0u8; flen];
        stream.read_exact(&mut _f).expect("read frame");

        // Send status ok.
        stream.write_all(&build_status(b"ok")).expect("status");

        // Send challenge.
        stream
            .write_all(&build_send_challenge(
                DFlags::default().bits(),
                HARNESS_CHALLENGE,
                HARNESS_CREATION,
                "peer@127.0.0.1",
            ))
            .expect("challenge");

        // Read challenge_reply.
        let mut lb2 = [0u8; 2];
        stream.read_exact(&mut lb2).expect("reply len");
        let rlen = u16::from_be_bytes(lb2) as usize;
        let mut rf = vec![0u8; rlen];
        stream.read_exact(&mut rf).expect("reply");

        // Compute ack and send it.
        let init_challenge = u32::from_be_bytes([rf[1], rf[2], rf[3], rf[4]]);
        let ack = test_digest(COOKIE, init_challenge);
        stream.write_all(&build_challenge_ack(&ack)).expect("ack");

        // Stay open: drain any inbound bytes (ticks, etc.) for up to 10
        // seconds without sending anything. The connection is "idle" from
        // the initiator's perspective -- no messages arrive.
        stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
        let mut drain = [0u8; 256];
        loop {
            match stream.read(&mut drain) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    });
    (addr, handle)
}

/// `DistConnection::poll` returns promptly after `waker.wake()`.
///
/// ADR 0030 contract: a blocked `poll(LONG_TIMEOUT)` must return long before
/// its timeout once `wake()` is called. The readiness wait watches the wakeup
/// descriptor alongside the socket, so it does; a wait that watched only the
/// socket would not.
///
/// The harness peer stays silent, so the only thing that can end the poll
/// early with `Ok` and no events is the wake. The wake may land before or
/// during the wait: the wakeup pipe is level-triggered, so both orders return
/// immediately.
///
/// Fail-when-reverted: drop `wakeup_rx` from `driver::poll`'s readiness set
/// and the `wake()` call is ignored mid-poll; the poll returns after the full
/// 30 s timeout, failing the elapsed assert.
#[test]
fn wake_interrupts_dist_connection_poll() {
    let (addr, _harness) = spawn_idle_harness();

    let opts = ConnectOptions {
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(5),
        tick: TickConfig {
            // Use a long net_ticktime so the dead-peer deadline does not fire
            // during this test.
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            poll_interval: Duration::from_millis(10),
            max_pending_writes_bytes: 16 * 1024 * 1024,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut conn =
        connect_at(addr, &local_identity(), &peer_name(), COOKIE, &opts).expect("connect");

    let waker = conn.waker();

    // Spawn a thread that wakes the connection after 50 ms, provided the poll
    // is still pending then; an immediate empty success must not pass.
    let returned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let returned_seen = std::sync::Arc::clone(&returned);
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !returned_seen.load(std::sync::atomic::Ordering::SeqCst),
            "poll returned before the wake was sent"
        );
        waker.wake();
    });

    let start = Instant::now();

    // Poll with a 30-second timeout. The waker fires after ~50 ms; the poll
    // must return long before the 30 s deadline.
    let result = conn.poll(Duration::from_secs(30));
    returned.store(true, std::sync::atomic::Ordering::SeqCst);
    let elapsed = start.elapsed();

    t.join().expect("waker thread panicked");

    // The silent peer sends nothing, so a wake-ended poll is `Ok` with no
    // events.
    let events = result.expect("poll must return Ok after wake()");
    assert!(
        events.is_empty(),
        "the idle peer sent nothing, but poll returned {events:?}"
    );

    // The wait has a 30 s timeout. Returning anywhere well inside it shows
    // the wake ended it; the margin is generous for a loaded CI machine.
    assert!(
        elapsed < Duration::from_secs(10),
        "poll took {elapsed:?} after wake(); expected it to return long before the 30s timeout"
    );
}
