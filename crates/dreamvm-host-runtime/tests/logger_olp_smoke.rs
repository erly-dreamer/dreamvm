//! `logger_olp` overload-protection smoke test.
//!
//! ## What is verified
//!
//! 1. **`logger_olp.beam` loading**: the pinned OTP `logger_olp.beam` (a
//!    `gen_server` implementing the kernel overload-protection loop) loads
//!    into DREAM's `dreamvm-core-code` loader without error.
//!
//! 2. **BIF primitives required by the overload detection logic**:
//!    `logger_olp`'s inner loop relies on four BIF-level operations for its
//!    load-check state machine. The `logger_olp_probe` fixture exercises each
//!    on `dreamvm-core-exec::SimCluster`:
//!    - `process_info(self(), message_queue_len)`
//!    - `erlang:monotonic_time(microsecond)`
//!    - `persistent_term:put/2` + `persistent_term:get/2`
//!    - `process_flag(message_queue_data, off_heap)` and `process_flag(priority, high)`

#![cfg(all(feature = "logging", feature = "beam-core"))]

use std::sync::Arc;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord};

fn run_probe(fun_name: &str) {
    let _ = dreamvm_host_runtime::logging::core_bif_link_anchor()
        + dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(
        load_beam_module(
            dreamvm_test_support::fixtures::fixture_bytes("otp/erlang"),
            &atoms,
        )
        .expect("otp/erlang loads"),
    );
    cs.register_module(
        load_beam_module(
            dreamvm_test_support::fixtures::fixture_bytes("logger_olp_probe"),
            &atoms,
        )
        .expect("logger_olp_probe loads"),
    );

    let mut cluster = SimCluster::with_code_and_atoms(1, 0x1099_0002, Arc::new(cs), atoms);
    let pid = cluster.spawn_beam_mfa("logger_olp_probe", fun_name, &[]);
    let turns = cluster.run_until_quiescent(1_000, 1_000);
    assert!(turns < 1_000, "{fun_name} must terminate promptly");
    let rec = cluster
        .completed_record(pid)
        .unwrap_or_else(|| panic!("{fun_name} must complete"));
    assert!(
        matches!(
            rec.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)
        ),
        "logger_olp_probe:{fun_name}/0 must return ok, got {rec:?}"
    );
}

#[test]
fn logger_olp_beam_loads_cleanly() {
    let atoms = AtomTable::with_bootstrap();
    let bytes = dreamvm_test_support::fixtures::fixture_bytes("otp/logger_olp");
    load_beam_module(bytes, &atoms)
        .expect("otp/logger_olp.beam (pinned OTP) must load into dreamvm-core-code cleanly");
}

#[test]
fn logger_olp_bif_process_info_message_queue_len() {
    run_probe("probe_process_info_mql");
}

#[test]
fn logger_olp_bif_monotonic_time_microsecond() {
    run_probe("probe_monotonic_time");
}

#[test]
fn logger_olp_bif_persistent_term_mode_roundtrip() {
    run_probe("probe_persistent_term_mode");
}

#[test]
fn logger_olp_bif_process_flags_accepted() {
    run_probe("probe_process_flags");
}
