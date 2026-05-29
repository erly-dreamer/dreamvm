//! End-to-end: a real `.beam` fixture calls `logger:info/2` / `logger:error/2`
//! / `logger:debug/1` via `call_ext`, and the events reach the
//! `dreamvm-logging` ring buffer with the right level/text -- proving the BIFs
//! are wired into the merged dispatch table (`dreamvm::build_bif_table`) and
//! that the `allow/2` hot-gate drops below-threshold events before render.
//!
//! The fixture (`crates/dreamvm-test-fixtures/sources/logger_calls.erl`) is
//! compiled against the `mise.toml`-pinned OTP; its bytecode emits
//! `call_ext_only logger:{info,error,debug}` (verified with `beam_disasm`), so
//! this exercises the real dispatch path, not a constructed shim.

use std::sync::Mutex;

use dreamvm_logging::level::{Level, Threshold};
use dreamvm_logging::{backend, set_primary_level};
use dreamvm_test_harness::Harness;

/// Serialises the two tests: both mutate the process-global primary level, and
/// the test harness runs them on parallel threads by default.
static SERIAL: Mutex<()> = Mutex::new(());

/// A unique marker so this test's events are distinguishable from any other
/// test that shares the process-global ring buffer.
fn count_with_substring(sub: &str) -> usize {
    backend::recent_events()
        .iter()
        .filter(|e| e.message.contains(sub))
        .count()
}

#[test]
fn beam_logger_calls_reach_the_ring_buffer_and_respect_the_gate() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Default OTP primary level is notice (5): error (3) passes, info (6) and
    // debug (7) are dropped before render.
    set_primary_level(Threshold::Level(Level::Notice));

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    // error/2: above threshold -> emitted.
    let r = h.call("logger_calls", "emit_error", &[]);
    let _ = r.expect_ok(); // logger:error/2 returns ok

    // info/2: below threshold (info < notice) -> dropped, no event.
    let r = h.call("logger_calls", "emit_info", &[]);
    let _ = r.expect_ok();

    // debug/1: below threshold -> dropped.
    let r = h.call("logger_calls", "emit_debug_below_threshold", &[]);
    let _ = r.expect_ok();

    let events = backend::recent_events();

    // The error event is present at level Error with the rendered message.
    let err_event = events
        .iter()
        .find(|e| e.message.contains("connection failed"))
        .expect("logger:error/2 event must reach the ring buffer");
    assert_eq!(err_event.level, Level::Error);
    assert!(
        err_event.message.contains("timeout"),
        "error event should carry the format args, got {:?}",
        err_event.message
    );

    // The below-threshold info/debug events were dropped before render.
    assert_eq!(
        count_with_substring("user logged in"),
        0,
        "info/2 is below the notice threshold and must be dropped"
    );
    assert_eq!(
        count_with_substring("noisy debug line"),
        0,
        "debug/1 is below the notice threshold and must be dropped"
    );
}

#[test]
fn raising_the_threshold_lets_info_through() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Set primary to debug: now everything passes.
    set_primary_level(Threshold::Level(Level::Debug));

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    let before = count_with_substring("user logged in");
    let r = h.call("logger_calls", "emit_info", &[]);
    let _ = r.expect_ok();
    let after = count_with_substring("user logged in");

    assert_eq!(
        after,
        before + 1,
        "with primary=debug, logger:info/2 must reach the ring buffer"
    );
    let info_event = backend::recent_events()
        .into_iter()
        .rfind(|e| e.message.contains("user logged in"))
        .expect("info event present");
    assert_eq!(info_event.level, Level::Info);

    // Restore the default so other tests in the process see a clean baseline.
    set_primary_level(Threshold::default());
}

#[test]
fn error_logger_report_is_captured_with_sasl_framing() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // error_logger:error_report/1 maps to level error, which passes the
    // default notice threshold.
    set_primary_level(Threshold::Level(Level::Notice));

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    let r = h.call("logger_calls", "emit_error_report", &[]);
    let _ = r.expect_ok();

    let report = backend::recent_events()
        .into_iter()
        .rfind(|e| e.message.contains("=ERROR REPORT="))
        .expect("error_logger:error_report/1 must reach the ring buffer with SASL framing");
    assert_eq!(report.level, Level::Error);
    // The proplist body is rendered into the framed message.
    assert!(
        report.message.contains("reason: killed"),
        "report body should carry the proplist tags, got {:?}",
        report.message
    );
    assert!(
        report.message.contains("module: my_worker"),
        "report body should carry all proplist tags, got {:?}",
        report.message
    );

    set_primary_level(Threshold::default());
}
