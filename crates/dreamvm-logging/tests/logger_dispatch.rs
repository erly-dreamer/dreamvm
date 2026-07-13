//! End-to-end: a real `.beam` fixture calls `dreamvm_internal:emit_log_event/1`
//! via `call_ext`, and the event reaches the `dreamvm-logging` ring buffer with
//! the right level -- proving the BIF is wired into the merged dispatch table
//! (`dreamvm::build_bif_table`) and that the ring-buffer bridge works.
//!
//! This test does NOT require `logger_server` or `persistent_term`
//! initialisation: `emit_log_event/1` bridges directly to `backend::emit`,
//! bypassing OTP's `logger_config` allow-gate (the event has already been
//! allowed by `logger_backend` before `dreamvm_log_handler:log/2` calls us).
//!
//! The fixture (`crates/dreamvm-test-fixtures/sources/logger_calls.erl`)
//! is compiled against the `mise.toml`-pinned OTP.

use dreamvm_logging::backend;
use dreamvm_logging::level::Level;
use dreamvm_test_harness::Harness;

#[test]
fn emit_log_event_bif_reaches_ring_buffer() {
    // dreamvm_internal:emit_log_event/1 called with a well-formed OTP log-event
    // map must push the event into the ring buffer with the correct level.
    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    // Unique marker so we can find OUR event in the shared ring.
    let before = backend::recent_events()
        .iter()
        .filter(|e| e.message.contains("ring buffer test via emit_log_event"))
        .count();

    let res = h.call("logger_calls", "call_emit_log_event", &[]);
    let _ = res.expect_ok(); // dreamvm_internal:emit_log_event/1 returns ok

    let after = backend::recent_events()
        .iter()
        .filter(|e| e.message.contains("ring buffer test via emit_log_event"))
        .count();

    assert_eq!(
        after,
        before + 1,
        "dreamvm_internal:emit_log_event/1 must push the event into the ring buffer"
    );

    let event = backend::recent_events()
        .into_iter()
        .rfind(|e| e.message.contains("ring buffer test via emit_log_event"))
        .expect("event must be in the ring buffer");

    assert_eq!(
        event.level,
        Level::Error,
        "event level must be Error (as passed in the log-event map)"
    );
}
