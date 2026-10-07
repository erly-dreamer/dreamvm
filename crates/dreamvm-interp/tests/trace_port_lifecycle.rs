//! Real-BEAM differential for future-Port tracing and original lifecycle and Control SEND events.
//!
//! Pinned OTP 29.0.5 returns all true from the same committed fixture. The
//! tcp_inet driver performs no socket traffic or child-executable work.

#[path = "support/portable_terms.rs"]
mod portable_terms;

use dreamvm_test_harness::Harness;
use erly_etf::Term;
use portable_terms::portable;

#[test]
fn future_port_trace_default_delivers_original_open_and_close_events() {
    let mut harness = Harness::new();
    harness
        .load_fixture("trace_port_lifecycle")
        .expect("real Port lifecycle fixture loads");
    let result = harness
        .run_scheduled_etf("trace_port_lifecycle", "run", &[])
        .result
        .map(portable)
        .unwrap_or_else(|error| match error {
            dreamvm::VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "Port trace lifecycle raises {class:?}: {:?}, stacktrace: {:?}",
                        portable(reason),
                        portable(stacktrace),
                    )
                }
                error => panic!("Port trace lifecycle fails: {error}"),
            },
            error => panic!("Port trace lifecycle fails: {error}"),
        });
    assert_eq!(
        result,
        Term::Tuple(vec![Term::Atom(erly_symbols::Atom::known("true")); 7]),
        "future default, inherited flags/tracer, original open/closed grammar, raw Control SEND bytes and disable match OTP"
    );
}
