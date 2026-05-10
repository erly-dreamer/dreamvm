//! Window-timeout arithmetic tests.
//!
//! Verifies that `sample(duration)` extends the per-call deadline by
//! `duration`. Exercises the `_internals::sample_deadline` probe seam
//! so the production API stays free of timing internals.

use std::time::{Duration, Instant};

use rizer_msacc_live::_internals::sample_deadline;

/// The DEFAULT_RPC_TIMEOUT baked into client.rs. Must match.
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);
/// Tolerance for Instant arithmetic on real hardware.
const TOLERANCE: Duration = Duration::from_millis(50);

#[test]
fn sample_deadline_adds_duration_to_default_timeout() {
    let window = Duration::from_secs(2);
    let before = Instant::now();
    let deadline = sample_deadline(before, window);

    let expected_extra = DEFAULT_RPC_TIMEOUT + window;
    let actual_extra = deadline.duration_since(before);

    // The deadline should be DEFAULT_RPC_TIMEOUT + window past `before`.
    assert!(
        actual_extra >= expected_extra,
        "deadline must be at least DEFAULT_RPC_TIMEOUT + window past `before`; \
         expected extra >= {expected_extra:?}, got {actual_extra:?}"
    );
    assert!(
        actual_extra < expected_extra + TOLERANCE,
        "deadline must not exceed expected by more than {TOLERANCE:?}; \
         expected extra ~= {expected_extra:?}, got {actual_extra:?}"
    );
}

#[test]
fn sample_deadline_1ms_window_extends_beyond_default_timeout() {
    let window = Duration::from_millis(1);
    let now = Instant::now();
    let deadline = sample_deadline(now, window);
    let extra = deadline.duration_since(now);

    // Must be strictly more than DEFAULT_RPC_TIMEOUT alone.
    assert!(
        extra > DEFAULT_RPC_TIMEOUT,
        "1ms window must push deadline past DEFAULT_RPC_TIMEOUT; \
         extra={extra:?}"
    );
}

#[test]
fn sample_deadline_large_window() {
    let window = Duration::from_secs(60);
    let now = Instant::now();
    let deadline = sample_deadline(now, window);
    let extra = deadline.duration_since(now);

    let expected = DEFAULT_RPC_TIMEOUT + window;
    assert!(
        extra >= expected,
        "60s window: deadline must be >= {expected:?} past now; got {extra:?}"
    );
}
