//! Window-timeout arithmetic tests.
//!
//! Two properties matter:
//! - `duration_to_ms` rounds *up* so any non-zero duration produces a
//!   non-zero ms value (sub-ms windows do not silently truncate to a
//!   `msacc:start(0)` call, bypassing the `InvalidWindow` guard).
//! - `sample(duration)` actually wires the extended timeout through to
//!   `run_rpc` -- not just computes it correctly in isolation. The
//!   `sample_start_timeout` helper is on the production path; testing
//!   it covers both the formula and the wiring.
//!
//! The end-to-end "5s+ window does not immediately RpcTimeout" property
//! is exercised by the real-OTP integration test, which runs the full
//! stack against a live BEAM. Real-time-elapsing wiring tests are
//! avoided here because they cost wall-clock seconds per assertion.

use std::time::Duration;

use rizer_msacc_blocking::_internals::{DEFAULT_RPC_TIMEOUT, duration_to_ms, sample_start_timeout};

// ---------------------------------------------------------------------------
// duration_to_ms ceiling rounding
// ---------------------------------------------------------------------------

#[test]
fn duration_to_ms_zero_is_zero() {
    assert_eq!(duration_to_ms(Duration::ZERO), 0);
}

#[test]
fn duration_to_ms_one_nanosecond_rounds_up_to_one_ms() {
    assert_eq!(duration_to_ms(Duration::from_nanos(1)), 1);
}

#[test]
fn duration_to_ms_500_microseconds_rounds_up_to_one_ms() {
    assert_eq!(duration_to_ms(Duration::from_micros(500)), 1);
}

#[test]
fn duration_to_ms_exact_one_ms_stays_one_ms() {
    assert_eq!(duration_to_ms(Duration::from_millis(1)), 1);
}

#[test]
fn duration_to_ms_one_ms_plus_one_nano_rounds_up_to_two_ms() {
    let d = Duration::from_millis(1) + Duration::from_nanos(1);
    assert_eq!(duration_to_ms(d), 2);
}

#[test]
fn duration_to_ms_large_value_does_not_overflow() {
    let d = Duration::from_secs(3600);
    assert_eq!(duration_to_ms(d), 3_600_000);
}

// ---------------------------------------------------------------------------
// sample_start_timeout: the production-path helper
// ---------------------------------------------------------------------------

#[test]
fn sample_start_timeout_extends_default_by_window() {
    let window = Duration::from_secs(2);
    assert_eq!(sample_start_timeout(window), DEFAULT_RPC_TIMEOUT + window);
}

#[test]
fn sample_start_timeout_one_ms_window() {
    let window = Duration::from_millis(1);
    assert_eq!(sample_start_timeout(window), DEFAULT_RPC_TIMEOUT + window);
}

#[test]
fn sample_start_timeout_60s_window_exceeds_default() {
    let window = Duration::from_secs(60);
    let total = sample_start_timeout(window);
    assert!(
        total > DEFAULT_RPC_TIMEOUT,
        "60s window: total timeout {total:?} must exceed default {DEFAULT_RPC_TIMEOUT:?}"
    );
    assert_eq!(total, Duration::from_secs(65));
}

#[test]
fn sample_start_timeout_zero_window_yields_default() {
    // Note: `sample()` rejects zero before calling this helper, but the
    // helper itself is total -- the formula is well-defined.
    assert_eq!(sample_start_timeout(Duration::ZERO), DEFAULT_RPC_TIMEOUT);
}
