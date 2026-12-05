//! End-to-end: a real `.beam` fixture calls `dreamvm_internal:emit_log_event/1`
//! with an ETF binary, and the event reaches the VM's own log ring with the
//! right level, proving the BIF is wired into `CoreBifRegistration` and that
//! each VM records into its own backend.
//!
//! This test does NOT require `logger_server` or `persistent_term`
//! initialisation: `emit_log_event/1` bridges directly to `backend::emit`,
//! bypassing OTP's `logger_config` allow-gate (the event has already been
//! allowed by `logger_backend` before `dreamvm_log_handler:log/2` calls us).
//!
//! The fixture (`crates/dreamvm-test-support/sources/logger_calls.erl`)
//! is compiled against the `mise.toml`-pinned OTP.

#![cfg(all(feature = "logging", feature = "beam-core"))]

use dreamvm_host_runtime::core_vm::{ExecOutcome, VmIsolate};
use dreamvm_host_runtime::logging::level::Level;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// The exact message the fixture sends; asserting equality proves the BIF
/// bridge preserves the event text without alteration.
const MARKER: &str = "ring buffer test via emit_log_event";

#[test]
fn emit_log_event_bif_reaches_the_vm_ring() {
    let _ = dreamvm_host_runtime::logging::core_bif_link_anchor();

    // A run past this many turns fails with `MaxTurnsExceeded`.
    let mut vm = VmIsolate::builder()
        .max_turns(1_000)
        .build()
        .expect("VM boots");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("logger_calls"),
        "logger_calls.beam",
    )
    .expect("logger_calls loads");
    let outcome = vm
        .run_scheduled_etf("logger_calls", "call_emit_log_event", &[])
        .expect("logger_calls terminates promptly");
    assert_eq!(
        outcome,
        ExecOutcome::Value(EtfTerm::Atom(Atom::known("ok"))),
        "dreamvm_internal:emit_log_event/1 must return ok"
    );

    let marked = |events: Vec<dreamvm_host_runtime::logging::LogEvent>| {
        events
            .into_iter()
            .filter(|event| event.message == MARKER)
            .collect::<Vec<_>>()
    };
    let recorded = marked(vm.logging_backend().recent_events());
    assert_eq!(recorded.len(), 1, "the VM's ring holds the event once");
    assert_eq!(
        recorded[0].level,
        Level::Error,
        "event level must be Error (as passed in the log-event map)"
    );
    // This test thread runs no VM, so it reads no ring of its own.
    assert!(marked(dreamvm_host_runtime::logging::recent_events()).is_empty());
    let _ = vm.stop();
}

#[test]
fn an_sdk_vm_ring_is_readable_from_the_host_thread() {
    use dreamvm_host_runtime::{Vm, VmConfig};
    use dreamvm_nif::core_codec::OwnedTerm;

    let _ = dreamvm_host_runtime::logging::core_bif_link_anchor();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(
                dreamvm_test_support::fixtures::fixture_bytes("logger_calls").to_vec(),
            ),
    )
    .expect("VM boots");
    let returned: OwnedTerm = vm
        .node()
        .eval_blocking(
            "logger_calls",
            "call_emit_log_event",
            &[] as &[OwnedTerm],
            std::time::Duration::from_secs(10),
        )
        .expect("logger_calls runs");
    assert_eq!(returned.as_atom(), Some(Atom::known("ok")));

    let backend = vm
        .logging_backend()
        .expect("a BEAM VM records its log events");
    let recorded: Vec<_> = backend
        .recent_events()
        .into_iter()
        .filter(|event| event.message == MARKER)
        .collect();
    assert_eq!(recorded.len(), 1, "the VM's ring holds the event once");
    assert_eq!(recorded[0].level, Level::Error);
    let _ = vm.stop_blocking();
}
