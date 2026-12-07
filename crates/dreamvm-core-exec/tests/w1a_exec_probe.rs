//! Guest-observable exec and BIF behaviour, driven through a committed `.beam` fixture
//! compiled from `sources/w1a_exec_probe.erl`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{ATOM_TRUE, AtomTable, RawWord};

const PROBE_BEAM: &[u8] = include_bytes!("../fixtures/w1a_exec_probe.beam");

/// Runs `w1a_exec_probe:<fun>/0` to completion and returns what it returned.
fn run_probe(fun: &str) -> Option<DetachedTerm> {
    // Links the standard BIFs (`lists:seq/2`, ...).
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim =
        SimCluster::with_code_and_atoms(1, 0x51A, Arc::new(CodeServer::new()), Arc::clone(&atoms));
    sim.load_beam_module(load_beam_module(PROBE_BEAM, &atoms).unwrap(), 4000, 400_000)
        .unwrap();
    let pid = sim.spawn_beam_mfa("w1a_exec_probe", fun, &[]);
    sim.run_until_quiescent(1_000, 2_000);
    let record = sim.completed_record(pid).expect("the probe completed");
    let reason = match &record.uncaught_exception {
        Some((_, DetachedTerm::Immediate(w))) => w.as_atom().and_then(|a| atoms.resolve(a)),
        _ => None,
    };
    assert!(
        record.uncaught_exception.is_none(),
        "{fun} raised {reason:?}: {record:?}"
    );
    record.normal_return.clone()
}

fn assert_probe_true(fun: &str) {
    assert!(
        matches!(run_probe(fun), Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_TRUE)),
        "w1a_exec_probe:{fun}/0 did not return true: {:?}",
        run_probe(fun)
    );
}

#[test]
fn raise_keeps_the_depth_limited_normalized_frames_otp_keeps() {
    assert_probe_true("raise_depth_and_shapes");
}

#[test]
fn raise_returns_badarg_for_a_list_that_is_not_a_stacktrace() {
    assert_probe_true("raise_rejects_bad_stacktraces");
}

#[test]
fn dtrace_tag_fallbacks_validate_their_argument() {
    assert_probe_true("dt_tag_arguments");
}

#[test]
fn a_bit_construction_error_frame_keeps_its_file_and_line() {
    assert_probe_true("bs_error_keeps_location");
}

#[test]
fn statistics_and_memory_report_integers() {
    assert_probe_true("statistics_shapes");
    assert_probe_true("memory_shapes");
}

#[test]
fn scheduler_wall_time_rows_span_the_dirty_schedulers_system_info_reports() {
    assert_probe_true("wall_time_extent");
}
