//! Unit tests for [`PipeWaker`] and the waker-based [`Adapter::poll`] loop.
//!
//! ADR 0030 contract:
//! - A blocked `poll(LONG_TIMEOUT)` returns promptly after `wake()` is called.
//! - `wake()` on a cloned waker after the adapter is dropped: no panic, no
//!   SIGPIPE, the process continues normally.

use std::time::{Duration, Instant};

use rizer_erldist_blocking::{AdapterWaker, PipeWaker};

// A concrete adapter is needed to test the waker. We use MockAdapter from
// the otp-harness mock feature, which implements Adapter with a no-op waker
// that doesn't exercise the pipe. Instead, we test via the real DistConnection
// path or a dedicated waker test that exercises the WakeupPipe directly.
//
// The most robust test: exercise the WakeupPipe primitives directly, then
// verify the timing guarantee via a thread that wakes a sleeping FdSet-based
// select.

use rizer_erldist_blocking::waker::{FdSet, WakeupPipe, drain_wakeup, duration_to_timeval, select};

/// Verify that `PipeWaker::wake()` makes a blocking `select(2)` return within
/// a bounded latency.
///
/// A thread sleeps briefly then calls `waker.wake()`. The test thread blocks
/// in `select(2)` with a 30-second timeout (far beyond the test budget). The
/// test asserts that `select` returns within 1 second -- well inside the
/// thread's 50 ms sleep -- proving that `wake()` actually interrupts the wait.
#[test]
fn wake_interrupts_blocked_select() {
    use std::os::unix::io::AsFd;

    let pipe = WakeupPipe::new();
    let waker = PipeWaker::from_tx(std::sync::Arc::clone(&pipe.tx));

    let waker_thread = waker.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        waker_thread.wake();
    });

    let start = Instant::now();

    // Block in select with a 30-second timeout.
    let wakeup_fired = {
        let wakeup_bfd = pipe.rx.as_fd();
        let mut rfds = FdSet::new();
        rfds.insert(wakeup_bfd);
        let mut tv = duration_to_timeval(Duration::from_secs(30));
        let _ = select(None, Some(&mut rfds), None, None, Some(&mut tv));
        rfds.contains(wakeup_bfd)
    };

    let elapsed = start.elapsed();

    // select returned: drain the wakeup fd.
    if wakeup_fired {
        drain_wakeup(pipe.rx.as_fd());
    }

    t.join().expect("thread panicked");

    assert!(
        wakeup_fired,
        "expected the wakeup fd to fire, but it did not"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "select took {elapsed:?}; expected < 1s after 50ms wake"
    );
}

/// Verify that `PipeWaker::wake()` after the adapter (read-end owner) has been
/// dropped does not panic and does not raise SIGPIPE.
///
/// The test process must survive this call; if SIGPIPE were raised (the
/// default handler terminates the process), the test binary would exit and
/// the test framework would report a failure. If `wake()` panicked, the
/// `#[test]` harness would catch it and report a failure.
#[test]
fn wake_after_adapter_drop_no_panic_no_sigpipe() {
    let pipe = WakeupPipe::new();
    let waker = PipeWaker::from_tx(std::sync::Arc::clone(&pipe.tx));
    let waker_clone = waker.clone();

    // Drop the pipe (read end) to simulate adapter destruction.
    drop(pipe);

    // Call wake() on both the original and the clone: neither should panic or
    // kill the process via SIGPIPE.
    waker.wake();
    waker_clone.wake();

    // If we reach here, the test passes.
}
