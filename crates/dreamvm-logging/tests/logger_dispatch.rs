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
use dreamvm_term::{Repr, Term};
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

    // Baseline the gated substrings: the ring buffer is process-global and
    // shared with sibling tests (e.g. `raising_the_threshold_lets_info_through`
    // emits "user logged in"), so assert a delta rather than an absolute count.
    // A dropped event must not increase its substring's count.
    let info_before = count_with_substring("user logged in");
    let debug_before = count_with_substring("noisy debug line");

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

    // The below-threshold info/debug events were dropped before render: their
    // substring counts must not have increased over the pre-emit baseline.
    assert_eq!(
        count_with_substring("user logged in"),
        info_before,
        "info/2 is below the notice threshold and must be dropped"
    );
    assert_eq!(
        count_with_substring("noisy debug line"),
        debug_before,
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

// ---------------------------------------------------------------------------
// B3b: the config/handler boot-MFA path (Elixir Logger.App) + warn-once
// ---------------------------------------------------------------------------

/// Look up an atom-keyed value in a map term, for structural assertions.
fn map_get<'a>(map: &'a Term, key: &str) -> Option<&'a Term> {
    let Repr::Map(pairs) = &map.0 else {
        return None;
    };
    pairs
        .iter()
        .find(|(k, _)| matches!(&k.0, Repr::Atom(a) if a.atom().as_str() == key))
        .map(|(_, v)| v)
}

fn atom_str(t: &Term) -> Option<&str> {
    match &t.0 {
        Repr::Atom(a) => Some(a.atom().as_str()),
        _ => None,
    }
}

/// The full config/handler MFA dance Elixir's `Logger.App.start/2` runs must
/// complete without an `undef` (which would crash the Logger application on the
/// Phoenix boot path). This drives the real `.beam` import targets:
/// get_primary_config/0, set_primary_config/2, add_primary_filter/2,
/// get_handler_config/1, remove_handler/1, add_handler/3.
#[test]
fn logger_app_boot_mfa_sequence_does_not_undef() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    // boot_sequence returns {ok, got_config | no_config}; either is fine -- the
    // bar is "no undef". A missing MFA would surface as a CallError, not Ok.
    let result = h.call("logger_calls", "boot_sequence", &[]);
    let term = result.expect_ok();
    match &term.0 {
        Repr::Tuple(t) if t.len() == 2 => {
            assert_eq!(
                atom_str(&t[0]),
                Some("ok"),
                "boot_sequence tag, got {term:?}"
            );
        }
        other => panic!("boot_sequence should return a 2-tuple, got {other:?}"),
    }

    set_primary_level(Threshold::default());
}

/// `logger:get_config/0` returns the OTP-shaped map
/// `#{primary, handlers, proxy, module_levels}`, and the nested primary config
/// reflects the live primary level the gate uses.
#[test]
fn get_config_returns_otp_map_shape_with_live_primary_level() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_primary_level(Threshold::Level(Level::Error));

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    let config = h.call("logger_calls", "get_config_call", &[]).expect_ok();

    let primary = map_get(&config, "primary").expect("get_config has a primary key");
    assert!(
        map_get(&config, "handlers").is_some(),
        "get_config has a handlers key, got {config:?}"
    );
    assert!(
        map_get(&config, "proxy").is_some(),
        "get_config has a proxy key"
    );
    assert!(
        map_get(&config, "module_levels").is_some(),
        "get_config has a module_levels key"
    );

    // The primary config reflects the level we set on the gate.
    let level = map_get(primary, "level").expect("primary has a level key");
    assert_eq!(
        atom_str(level),
        Some("error"),
        "get_config primary.level must reflect the live gate threshold, got {level:?}"
    );

    set_primary_level(Threshold::default());
}

/// `add_handler/3` then `get_handler_config/1` round-trips the configured
/// level: `{ok, #{id, level, module}}` with the level the handler was added at.
#[test]
fn add_handler_then_get_handler_config_round_trips_the_level() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    let res = h
        .call("logger_calls", "get_handler_config_default", &[])
        .expect_ok();

    // {ok, Config}
    let Repr::Tuple(t) = &res.0 else {
        panic!("get_handler_config should return a tuple, got {res:?}");
    };
    assert_eq!(t.len(), 2);
    assert_eq!(atom_str(&t[0]), Some("ok"));
    let level = map_get(&t[1], "level").expect("handler config has a level key");
    assert_eq!(
        atom_str(level),
        Some("warning"),
        "handler level must round-trip the value it was added with, got {level:?}"
    );

    set_primary_level(Threshold::default());
}

/// `logger:update_primary_config(#{level => warning})` must take effect on the
/// `allow/2` gate: a subsequent below-warning `info` log is dropped, while an
/// `error` log is emitted. This is the load-bearing proof that the config MFA
/// is real behaviour, not a no-op stub.
#[test]
fn update_primary_config_affects_the_allow_gate() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Start permissive so the change to `warning` is the thing under test.
    set_primary_level(Threshold::Level(Level::Debug));

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    let before_info = count_with_substring("gated info line");
    let before_error = count_with_substring("kept error line");

    // update_primary_config(#{level => warning}); then info (gated) + error (kept).
    h.call("logger_calls", "update_primary_to_warning", &[])
        .expect_ok();

    // The update took effect on the live gate.
    assert_eq!(
        backend::primary_level(),
        Threshold::Level(Level::Warning),
        "update_primary_config must set the backend primary threshold to warning"
    );

    // info (severity 6) is below warning (4): dropped before render.
    assert_eq!(
        count_with_substring("gated info line"),
        before_info,
        "info must be gated out after update_primary_config(level => warning)"
    );
    // error (severity 3) is above warning: emitted.
    assert_eq!(
        count_with_substring("kept error line"),
        before_error + 1,
        "error must still pass the warning threshold"
    );

    set_primary_level(Threshold::default());
}

/// `error_logger:add_report_handler/1` returns `ok` (the gen_event/SASL report
/// handler registration path; supervisors hit it on first crash report).
#[test]
fn error_logger_add_report_handler_returns_ok() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let mut h = Harness::new();
    h.load_fixture("logger_calls")
        .expect("logger_calls fixture loads");

    let res = h
        .call("logger_calls", "add_error_logger_handler", &[])
        .expect_ok();
    assert_eq!(
        atom_str(&res),
        Some("ok"),
        "error_logger:add_report_handler/1 must return ok, got {res:?}"
    );

    set_primary_level(Threshold::default());
}
