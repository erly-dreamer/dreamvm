use std::time::Duration;

use erly_inspect::msacc::blocking::_internals::{
    DEFAULT_RPC_TIMEOUT, duration_to_ms, sample_start_timeout,
};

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
    let d = Duration::new(3600, 0);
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

/// The base-plus-window addition saturates instead of panicking: a window
/// whose addition to the fixed base overflows `Duration` yields
/// `Duration::MAX` (matching `duration_to_ms`'s clamp), so `sample` never
/// panics on a caller-supplied window.
#[test]
fn sample_start_timeout_saturates_on_overflow() {
    assert_eq!(sample_start_timeout(Duration::MAX), Duration::MAX);
}
