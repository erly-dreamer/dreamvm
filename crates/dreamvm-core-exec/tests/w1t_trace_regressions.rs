//! Trace, system-flag, driver-monitor and debugger readback checks.
//!
//! Each check in `w1t_trace_probe.erl` returns `true` when its results hold. A
//! test runs it through the real loader and interpreter, and where the pinned
//! OTP behaves the same way runs the same compiled module there too.

#![forbid(unsafe_code)]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{ATOM_TRUE, RawWord};
use dreamvm_test_toolchain::output_bounded;

const MODULE: &str = "w1t_trace_probe";
const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

const PROBE_BEAM: &[u8] = include_bytes!("../fixtures/w1t_trace_probe.beam");

/// Runs `MODULE:check()` on `sim` and returns what it returned.
fn run_check(sim: &mut SimCluster, check: &str) -> Option<DetachedTerm> {
    let pid = sim.spawn_beam_mfa(MODULE, check, &[]);
    sim.run_until_quiescent(1_000, 1_000);
    let record = sim.completed_record(pid).expect("the check must finish");
    if let Some((_, DetachedTerm::Immediate(reason))) = &record.uncaught_exception {
        panic!(
            "{check} raised {:?} on DREAM",
            reason.as_atom().and_then(|a| sim.atoms.resolve(a))
        );
    }
    assert!(
        record.uncaught_exception.is_none(),
        "{check} raised on DREAM: {record:?}"
    );
    record.normal_return
}

fn new_sim() -> SimCluster {
    // Links the standard BIFs (`spawn/1`, `monitor/2`, ...).
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let mut sim = SimCluster::new(2, 42);
    let module = load_beam_module(PROBE_BEAM, &sim.atoms).unwrap();
    sim.load_beam_module(module, 100, 100).unwrap();
    sim
}

fn is_true(result: &Option<DetachedTerm>) -> bool {
    matches!(result, Some(DetachedTerm::Immediate(w)) if *w == RawWord::atom(ATOM_TRUE))
}

fn assert_dream_holds(check: &str) {
    let result = run_check(&mut new_sim(), check);
    assert!(is_true(&result), "{check} must hold on DREAM: {result:?}");
}

/// Runs `MODULE:check()` on the pinned OTP and returns what it printed.
fn run_on_otp(check: &str) -> String {
    let eval = format!("io:format(\"~p\", [{MODULE}:{check}()]), halt().");
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args([
                "exec",
                "--",
                "bash",
                "-c",
                "cd \"$1\" && exec erl +S 2 -noshell -pa . -eval \"$2\" < /dev/null",
                "erl",
            ])
            .arg(Path::new(CRATE_DIR).join("fixtures"))
            .arg(eval),
        Duration::from_secs(5),
    );
    assert!(output.status.success(), "{check} failed on OTP: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// The check holds on the pinned OTP and on DREAM.
fn assert_holds(check: &str) {
    assert_eq!(
        run_on_otp(check),
        "true",
        "{check} must hold on the pinned OTP"
    );
    assert_dream_holds(check);
}

#[test]
fn rejected_event_pattern_reports_the_entry_points_arguments() {
    assert_holds("event_pattern_error_args");
}

/// OTP installs an inert tracer for such a state; DREAM refuses it instead of
/// silently tracing to the caller.
#[test]
fn erl_tracer_state_that_names_no_tracer_is_refused() {
    assert_dream_holds("erl_tracer_state_must_name_a_tracer");
}

#[test]
fn sequential_tracer_must_be_a_live_process() {
    assert_holds("sequential_tracer_must_be_live");
}

#[test]
fn driver_monitor_answer_is_not_a_traced_send() {
    assert_holds("ddll_monitor_is_not_send_traced");
}

#[test]
fn breakpoint_readback_is_inactive_once_the_last_line_is_cleared() {
    let mut sim = new_sim();
    let armed = run_check(&mut sim, "arm_breakpoint");
    assert!(
        matches!(armed, Some(DetachedTerm::Immediate(w)) if w.as_small().is_some()),
        "arm_breakpoint: {armed:?}"
    );
    // The reload weaves the instrumented twin into the new generation's slot.
    let module = load_beam_module(PROBE_BEAM, &sim.atoms).unwrap();
    sim.load_beam_module(module, 100, 100).unwrap();
    let result = run_check(&mut sim, "clear_breakpoint_reports_inactive");
    assert!(is_true(&result), "after clearing: {result:?}");
}
