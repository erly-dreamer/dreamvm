//! Integration tests for `dreamvm-cli` using `assert_cmd`.
//!
//! These tests drive the real binary and verify exit codes and stdout/stderr.
//! All tests use the committed `.beam` fixtures from `dreamvm-test-fixtures`.

use assert_cmd::Command;
use predicates::prelude::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Return a `Command` pointed at the `dreamvm-cli` binary.
fn dreamvm_cli() -> Command {
    Command::cargo_bin("dreamvm-cli").expect("dreamvm-cli binary must be built")
}

/// Return the path to a fixture `.beam` file.
fn fixture_path(name: &str) -> std::path::PathBuf {
    dreamvm_test_fixtures::fixture_path(name)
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
// Global flags
// ---------------------------------------------------------------------------

#[test]
fn version_flag_exits_0() {
    dreamvm_cli().arg("--version").assert().success();
}

#[test]
fn help_flag_exits_0() {
    dreamvm_cli().arg("--help").assert().success();
}

#[test]
fn run_help_exits_0() {
    dreamvm_cli().args(["run", "--help"]).assert().success();
}

#[test]
fn inspect_help_exits_0() {
    dreamvm_cli().args(["inspect", "--help"]).assert().success();
}
