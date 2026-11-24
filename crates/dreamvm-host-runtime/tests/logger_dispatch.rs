//! End-to-end: a real `.beam` fixture calls `dreamvm_internal:emit_log_event/1`
//! with an ETF binary, and the event reaches the `dreamvm-logging` ring with
//! the right level, proving the BIF is wired into `CoreBifRegistration` and
//! that the ring-buffer bridge works.
//!
//! This test does NOT require `logger_server` or `persistent_term`
//! initialisation: `emit_log_event/1` bridges directly to `backend::emit`,
//! bypassing OTP's `logger_config` allow-gate (the event has already been
//! allowed by `logger_backend` before `dreamvm_log_handler:log/2` calls us).
//!
//! The fixture (`crates/dreamvm-test-support/sources/logger_calls.erl`)
//! is compiled against the `mise.toml`-pinned OTP.

#![cfg(feature = "logging")]

use std::sync::Arc;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord};
use dreamvm_host_runtime::logging::level::Level;

#[test]
fn emit_log_event_bif_reaches_ring_buffer() {
    let _ = dreamvm_host_runtime::logging::core_bif_link_anchor();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let erlang_bytes = dreamvm_test_support::fixtures::fixture_bytes("otp/erlang");
    cs.register_module(load_beam_module(erlang_bytes, &atoms).expect("otp/erlang loads"));
    let fixture_bytes = dreamvm_test_support::fixtures::fixture_bytes("logger_calls");
    cs.register_module(load_beam_module(fixture_bytes, &atoms).expect("logger_calls loads"));

    let before = dreamvm_host_runtime::logging::recent_events()
        .iter()
        .filter(|e| e.message.contains("ring buffer test via emit_log_event"))
        .count();

    let mut cluster = SimCluster::with_code_and_atoms(1, 0x1099_0001, Arc::new(cs), atoms);
    let pid = cluster.spawn_beam_mfa("logger_calls", "call_emit_log_event", &[]);
    let turns = cluster.run_until_quiescent(1_000, 1_000);
    assert!(turns < 1_000, "logger_calls must terminate promptly");
    let rec = cluster
        .completed_record(pid)
        .expect("logger_calls completed");
    assert!(
        matches!(
            rec.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)
        ),
        "dreamvm_internal:emit_log_event/1 must return ok, got {rec:?}"
    );

    let after = dreamvm_host_runtime::logging::recent_events()
        .iter()
        .filter(|e| e.message.contains("ring buffer test via emit_log_event"))
        .count();

    assert_eq!(
        after,
        before + 1,
        "dreamvm_internal:emit_log_event/1 must push the event into the ring buffer"
    );

    let event = dreamvm_host_runtime::logging::recent_events()
        .into_iter()
        .rfind(|e| e.message.contains("ring buffer test via emit_log_event"))
        .expect("event must be in the ring buffer");

    assert_eq!(
        event.level,
        Level::Error,
        "event level must be Error (as passed in the log-event map)"
    );
}
