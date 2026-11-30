//! Diagnostic and introspection results checked against the pinned OTP.
//!
//! Each check in `diagnostics_parity_probe.erl` returns `true` when its
//! results hold. A test runs the check through the real loader and
//! interpreter, then runs the same compiled module on the pinned OTP.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{ATOM_TRUE, RawWord};
use dreamvm_test::toolchain::output_bounded;

const MODULE: &str = "diagnostics_parity_probe";
const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir =
            std::env::temp_dir().join(format!("dreamvm_diagnostics_parity_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let output = output_bounded(
            Command::new("mise")
                .current_dir(CRATE_DIR)
                .args(["exec", "--", "erlc", "+deterministic", "-o"])
                .arg(&dir)
                .arg(format!("tests/{MODULE}.erl"))
                .env("ERL_CRASH_DUMP", "/dev/null"),
            Duration::from_secs(5),
        );
        assert!(output.status.success(), "{output:?}");
        dir
    })
}

/// Runs `MODULE:check()` on DREAM and returns what it returned.
fn run_on_dream(check: &str) -> (SimCluster, Option<DetachedTerm>) {
    // Links the standard BIFs (`integer_to_list/1`, `list_to_atom/1`, ...) and `ets:*`.
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor() + dreamvm_ets::core_bif_link_anchor();
    let bytes = std::fs::read(scratch().join(format!("{MODULE}.beam"))).unwrap();
    let mut sim = SimCluster::new(2, 42);
    let module = load_beam_module(&bytes, &sim.atoms).unwrap();
    sim.load_beam_module(module, 100, 100).unwrap();
    let pid = sim.spawn_beam_mfa(MODULE, check, &[]);
    sim.run_until_quiescent(1_000, 1_000);
    let record = sim.completed_record(pid).expect("the check must finish");
    let result = record.normal_return.clone();
    if let Some((_, DetachedTerm::Immediate(reason))) = &record.uncaught_exception {
        panic!(
            "{check} raised {:?} on DREAM",
            reason.as_atom().and_then(|a| sim.atoms.resolve(a))
        );
    }
    assert!(result.is_some(), "{check} raised on DREAM: {record:?}");
    (sim, result)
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
            .arg(scratch())
            .arg(eval),
        Duration::from_secs(5),
    );
    assert!(output.status.success(), "{check} failed on OTP: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn assert_holds(check: &str) {
    assert_eq!(
        run_on_otp(check),
        "true",
        "{check} must hold on the pinned OTP"
    );
    let (_, result) = run_on_dream(check);
    assert!(
        matches!(result, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_TRUE)),
        "{check} must hold on DREAM: {result:?}"
    );
}

#[test]
fn error_args_report_the_arity_for_a_non_list() {
    assert_holds("error_args");
}

#[test]
fn backtrace_depth_is_capped_at_64() {
    assert_holds("backtrace_depth_cap");
}

#[test]
fn ets_count_counts_live_tables() {
    assert_holds("ets_count");
}

#[test]
fn system_version_reports_live_scheduler_counts() {
    assert_holds("system_version");
}

#[test]
fn system_logger_reads_back_an_exited_process() {
    assert_holds("system_logger_readback");
}

#[test]
fn trace_modifier_flags_keep_the_tracer() {
    assert_holds("trace_modifiers_keep_tracer");
}

#[test]
fn seq_trace_events_carry_the_token_timestamp() {
    assert_holds("seq_trace_timestamps");
}

#[test]
fn receive_trace_keeps_a_large_match_spec_message() {
    assert_holds("receive_trace_large_message");
}

#[test]
fn trace_all_and_timestamp_flags_update_like_otp() {
    assert_holds("trace_flag_updates");
}

#[test]
fn session_destroy_answers_each_handle_like_otp() {
    assert_holds("session_destroy_handles");
}

#[test]
fn logger_drops_its_own_fallback_report() {
    assert_holds("logger_self_fallback");
}

#[test]
fn message_false_match_specs_report_nothing() {
    assert_holds("message_false_suppresses");
}

#[test]
fn system_architecture_names_the_build_target() {
    let otp = run_on_otp("system_architecture");
    let (sim, result) = run_on_dream("system_architecture");
    let Some(DetachedTerm::Immediate(word)) = result else {
        panic!("system_architecture must return an atom: {result:?}");
    };
    let dream = sim.atoms.resolve(word.as_atom().unwrap()).unwrap();
    assert!(
        dream.starts_with(std::env::consts::ARCH),
        "{dream} must name the build architecture"
    );
    // Both runtimes describe the same host.
    assert_eq!(otp, format!("'{dream}'"), "OTP reports {otp}");
}
