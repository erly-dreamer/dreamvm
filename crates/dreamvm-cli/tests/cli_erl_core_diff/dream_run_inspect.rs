//! `dreamvm run` and `dreamvm inspect` against committed `.beam` fixtures, including the code search path and `dreamvm.toml` inputs.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::{dream_toml_file, dreamvm_cli};

/// Return the path to a fixture `.beam` file.
fn fixture_path(name: &str) -> std::path::PathBuf {
    dreamvm_test_support::fixtures::fixture_path(name)
}

// ---------------------------------------------------------------------------
// `run` subcommand: happy path
// ---------------------------------------------------------------------------

#[test]
fn run_factorial_20_exits_0_and_prints_correct_value() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "20",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("2432902008176640000"));
}

#[test]
fn run_factorial_0_exits_0_and_prints_1() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "0",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("1"));
}

#[test]
fn run_arith_add_exits_0_and_prints_7() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("arith").to_str().unwrap(),
            "arith:add/2",
            "3",
            "4",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("7"));
}

// ---------------------------------------------------------------------------
// `run` subcommand: run-path tracing subscriber (DREAMVM_LOG_FILE residuals)
// ---------------------------------------------------------------------------

/// `dreamvm run` must install a tracing subscriber so Rust-side `tracing` events
/// go somewhere. Before the fix only the daemon path called
/// `dreamvm_host_runtime::logging::init`, so `DREAMVM_LOG` / `DREAMVM_LOG_FILE` were ignored on
/// the run path entirely. With the subscriber installed and `DREAMVM_LOG_FILE`
/// set, the VM's trace events land in the file (which only exists because the
/// run path opened it).
#[test]
fn run_path_installs_tracing_subscriber_and_routes_to_dream_log_file() {
    let dir = support::tempdir("run-trace");
    let log = dir.join("vm.log");

    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        // trace level guarantees the interpreter emits events during the run.
        .env("DREAMVM_LOG", "trace")
        .env("DREAMVM_LOG_FILE", &log)
        .assert()
        .success();

    assert!(
        log.exists(),
        "run path must open DREAMVM_LOG_FILE (proves the subscriber was installed)"
    );
    let contents = std::fs::read_to_string(&log).expect("read log file");
    assert!(
        !contents.is_empty(),
        "run-path tracing events must reach the file; got empty file"
    );
}

// ---------------------------------------------------------------------------
// `run` subcommand: error paths
// ---------------------------------------------------------------------------

#[test]
fn run_nonexistent_beam_exits_3() {
    dreamvm_cli()
        .args([
            "run",
            "/tmp/nonexistent-dream-test-file.beam",
            "factorial:fact/1",
            "20",
        ])
        .assert()
        .failure()
        .code(3);
}

#[test]
fn run_bad_mfa_syntax_missing_colon_exits_2() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "bad-syntax",
        ])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn run_bad_mfa_syntax_missing_slash_exits_2() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact",
        ])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn run_arity_mismatch_exits_2() {
    // MFA says arity 1 but we pass 2 arguments.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "10",
            "20",
        ])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn run_runtime_exception_exits_1() {
    // exceptions:raise_error/1 raises an Erlang error exception.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("exceptions").to_str().unwrap(),
            "exceptions:raise_error/1",
            "1",
        ])
        .assert()
        .failure()
        .code(1);
}

// ---------------------------------------------------------------------------
// `run` subcommand: ring.beam end-to-end (v0.3 D1)
//
// Exercises the multi-process path: spawn-intent handoff, Scheduler::run_entry,
// CallExt-to-BIF inline advancement, Send opcode advancement, receive-block
// dispatch with cross-process wakeup. The v0.2-shipped substrate returned the
// spawned worker's Pid instead of the hop count because CallExt and Send
// incorrectly popped the call stack on entry to the BIF dispatcher; the fix is
// to advance IP inline (BIF dispatch is synchronous; no frame was pushed).
// ---------------------------------------------------------------------------

#[test]
fn run_ring_single_worker_zero_tokens_returns_0() {
    // run(1, 0): spawns one worker, sends `{next, First}`, takes the `0 ->`
    // arm of the `case` and returns 0 without entering the receive block.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("ring").to_str().unwrap(),
            "ring:run/2",
            "1",
            "0",
        ])
        .assert()
        .success()
        .stdout(predicate::str::diff("0\n"));
}

#[test]
fn run_ring_single_worker_five_tokens_returns_5() {
    // run(1, 5): one worker; token loops back to itself 5 times before the
    // {token, 0} terminator. Count = 5.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("ring").to_str().unwrap(),
            "ring:run/2",
            "1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::diff("5\n"));
}

#[test]
fn run_ring_three_workers_three_hundred_tokens_returns_100() {
    // run(3, 300): three workers in a ring; 300 hops divided evenly => the
    // worker that receives {token, 0} has Count = 100.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("ring").to_str().unwrap(),
            "ring:run/2",
            "3",
            "300",
        ])
        .assert()
        .success()
        .stdout(predicate::str::diff("100\n"));
}

// ---------------------------------------------------------------------------
// `inspect chunks` subcommand
// ---------------------------------------------------------------------------

#[test]
fn inspect_chunks_factorial_exits_0_and_contains_expected_output() {
    dreamvm_cli()
        .args([
            "inspect",
            "chunks",
            fixture_path("factorial").to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Module: factorial"))
        .stdout(predicate::str::contains("Atoms:"))
        .stdout(predicate::str::contains("Code:"))
        .stdout(predicate::str::contains("ExpT:"))
        .stdout(predicate::str::contains("ImpT:"));
}

#[test]
fn inspect_chunks_nonexistent_exits_3() {
    dreamvm_cli()
        .args(["inspect", "chunks", "/tmp/nonexistent-dream-test.beam"])
        .assert()
        .failure()
        .code(3);
}

// ---------------------------------------------------------------------------
// `inspect atoms` subcommand
// ---------------------------------------------------------------------------

#[test]
fn inspect_atoms_factorial_exits_0_and_contains_module_name() {
    dreamvm_cli()
        .args([
            "inspect",
            "atoms",
            fixture_path("factorial").to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("factorial"));
}

#[test]
fn inspect_atoms_nonexistent_exits_3() {
    dreamvm_cli()
        .args(["inspect", "atoms", "/tmp/nonexistent-dream-test.beam"])
        .assert()
        .failure()
        .code(3);
}

// ---------------------------------------------------------------------------
// `inspect ir` subcommand
// ---------------------------------------------------------------------------

#[test]
fn inspect_ir_factorial_fact_1_exits_0() {
    dreamvm_cli()
        .args([
            "inspect",
            "ir",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("factorial:fact/1"));
}

// ---------------------------------------------------------------------------
// `run` with the code search path (-pa / -pz / ERL_LIBS), ADR 0010 / D1.
//
// These prove the CLI resolves a bare module name to a `.beam` on disk via
// the code path -- the on-disk loading the whole D1 chunk is about -- rather
// than requiring an explicit file path.
// ---------------------------------------------------------------------------

/// Copy a committed fixture's bytes into a fresh temp dir as `<module>.beam`
/// and return the dir. This is a genuine on-disk `ebin`-style directory the
/// code path can search; the fixture bytes are real, loadable bytecode.
fn ebin_dir_with(module: &str, fixture: &str) -> support::TempDir {
    let dir = support::tempdir("cli-pa");
    let bytes = dreamvm_test_support::fixtures::fixture_bytes(fixture);
    std::fs::write(dir.join(format!("{module}.beam")), bytes).unwrap();
    dir
}

#[test]
fn run_resolves_module_from_pa_dir() {
    // `factorial` lives only in the -pa dir; the positional arg is the bare
    // module name, not a file path. The CLI must resolve it via the code path.
    let ebin = ebin_dir_with("factorial", "factorial");
    dreamvm_cli()
        .args([
            "run",
            "--pa",
            ebin.to_str().unwrap(),
            "factorial",
            "factorial:fact/1",
            "20",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("2432902008176640000"));
}

#[test]
fn run_unresolvable_module_name_exits_3() {
    // No file, no -pa dir holding it: load error.
    dreamvm_cli()
        .args(["run", "no_such_module", "no_such_module:f/0"])
        .assert()
        .failure()
        .code(3);
}

#[test]
fn run_explicit_file_still_works_with_pa_present() {
    // An explicit existing file takes precedence over name resolution; the
    // -pa flag is accepted but the file path wins (it exists).
    let ebin = ebin_dir_with("factorial", "factorial");
    dreamvm_cli()
        .args([
            "run",
            "--pa",
            ebin.to_str().unwrap(),
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));
}

#[test]
fn dream_toml_code_paths_resolve_a_bare_module() {
    // `factorial` lives only in the ebin dir; the dreamvm.toml [code] paths point
    // the resolver at it (no -pa flag). Proves the file-level code-path rung
    // feeds the same code-server resolver.
    let ebin = ebin_dir_with("factorial", "factorial");
    let toml = dream_toml_file(&format!(
        "[project]\ncode_paths = [{:?}]\n",
        ebin.to_str().unwrap()
    ));
    dreamvm_cli()
        .args([
            "run",
            "--manifest",
            toml.to_str().unwrap(),
            "factorial",
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));
}

#[test]
fn log_level_flag_is_accepted_and_run_succeeds() {
    // The --log-level flag maps to VmConfig and configures the log backend;
    // a recognised level must not affect the run's result.
    dreamvm_cli()
        .args([
            "run",
            "--log-level",
            "debug",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));
}

#[test]
fn malformed_dream_toml_is_a_usage_error() {
    // An unknown key is a loud parse error (deny_unknown_fields), surfaced as a
    // usage-class exit (2), not a silent ignore.
    let toml = dream_toml_file("nonsense_key = true\n");
    dreamvm_cli()
        .args([
            "run",
            "--manifest",
            toml.to_str().unwrap(),
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("dreamvm.toml parse error"));
}
