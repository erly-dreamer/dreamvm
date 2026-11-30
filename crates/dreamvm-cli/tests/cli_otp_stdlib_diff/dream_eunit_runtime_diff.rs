//! VERIFY differential: `eunit` test-runner engine vs pinned OTP.
//!
//! EUnit is ubiquitous -- a huge fraction of Erlang test suites are driven by
//! it, so "EUnit runs the same on DREAM as on OTP" is a batteries-included
//! prerequisite for "just works out of the box." It is pure Erlang layered over
//! the process model (each test runs in its own process, results funnel back
//! through `eunit_proc`/`eunit_serial`): the `eunit` application auto-loads from
//! OTP's real `.beam` on DREAM's native substrate, no C NIF or driver involved.
//! Expected to work, but it was never in the differential suite.
//!
//! ## Method
//!
//! One self-contained escript drives `eunit:test/2` twice over primitive test
//! representations (no header include needed), exercising the engine's core:
//!
//! * `{Description, Fun}` primitives that pass (a returning fun) and fail (a
//!   raising fun) -- the assertion-catch + tally path,
//! * a `{setup, Setup, Cleanup, Instantiator}` fixture -- setup/teardown around
//!   an instantiated subtest,
//! * a `{generator, Fun}` that produces a list of tests at run time -- lazy test
//!   generation.
//!
//! The battery is reduced to the engine's *load-bearing* signals: EUnit's own
//! pass/fail count summaries (`All N tests passed.` / `Failed: X. Skipped: Y.
//! Passed: Z.`) and the `eunit:test/2` return values (`ok` / `error`). Those are
//! deterministic. The per-failure stacktrace and timing are deliberately
//! excluded -- not because they are noise, but because a single divergence in
//! them (DREAM attributes a non-top stack frame's return address to the *next*
//! source line where OTP reports the call-site line) is a cross-cutting
//! interpreter line-table issue, not an EUnit behaviour, and is tracked
//! separately. Everything EUnit itself decides -- what ran, what passed, what
//! failed, how many -- is identical.
//!
//! If this PASSES, the EUnit engine was already at parity. If it FAILS, the gap
//! routes into DREAM's process model / auto-load path, never `eunit.beam`.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, executable_tempfile};

/// The self-contained EUnit driver. Primitive test reps keep it header-free so
/// the exact same source compiles and runs under both engines.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pass = {"add", fun() -> 4 = 2 + 2 end},
    AlsoPass = {"concat", fun() -> "ab" = "a" ++ "b" end},
    %% Compute at run time so the failing match is a runtime error, not a
    %% compile-time "no clause will ever match" warning.
    Fail = {"bad_add", fun() -> X = 2 + 2, 5 = X end},
    Fixture = {setup,
               fun() -> spawn(fun() -> receive stop -> ok end end) end,
               fun(Pid) -> Pid ! stop end,
               fun(Pid) ->
                   [{"pid_alive", fun() -> true = is_process_alive(Pid) end}]
               end},
    Generator = fun() ->
        [{"gen_" ++ integer_to_list(N), fun() -> true = (N > 0) end}
         || N <- [1, 2, 3]]
    end,
    emit("all_pass",
         eunit:test([Pass, AlsoPass, Fixture, {generator, Generator}],
                    [{verbose, false}])),
    emit("with_fail",
         eunit:test([Pass, Fail, AlsoPass], [{verbose, false}])),
    halt(0).

emit(Tag, Result) -> io:format("~s|~p~n", [Tag, Result]).
"#;

fn write_driver() -> TempFile {
    executable_tempfile("eunit-runtime", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return EUnit's load-bearing signal lines, whitespace-trimmed, in order: the
/// `tag|result` return-value lines this driver emits plus EUnit's own pass/fail
/// count summaries. The non-deterministic stacktrace and timing are filtered
/// out.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn eunit driver");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    combined
        .lines()
        .map(str::trim)
        .filter(|l| is_return_value_line(l) || is_count_summary_line(l))
        .map(str::to_string)
        .collect()
}

/// A driver-emitted `tag|value` return line (`all_pass|ok`, `with_fail|error`).
fn is_return_value_line(line: &str) -> bool {
    line.split_once('|').is_some_and(|(tag, _)| {
        !tag.is_empty()
            && tag
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    })
}

/// One of EUnit's own deterministic tally lines: the all-passed summary or the
/// failed/skipped/passed breakdown.
fn is_count_summary_line(line: &str) -> bool {
    line.contains("tests passed")
        || (line.contains("Failed:") && line.contains("Passed:") && line.contains("Skipped:"))
}

/// The `eunit` engine produces byte-identical load-bearing signals on DREAM
/// (`dreamvm escript` -- real `eunit` `.beam` over DREAM's native process model)
/// and the pinned OTP (`escript`): the same fixtures run, the same generators
/// expand, the same tests pass and fail, tallied to the same counts, with the
/// same `ok`/`error` verdicts. OTP runs live as a sanity gate.
#[test]
#[ignore = "OTP-oracle subprocess; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_eunit_runtime_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_eunit_runtime_matches_otp requires mise-pinned OTP");
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_root,
    );
    // Sanity: the OTP oracle must produce the four expected signal rows in
    // order (both count summaries + both return values), or the driver itself
    // is broken and the comparison would be vacuous.
    assert_eq!(
        otp_lines,
        vec![
            "All 6 tests passed.",
            "all_pass|ok",
            "Failed: 1.  Skipped: 0.  Passed: 2.",
            "with_fail|error",
        ],
        "sanity: pinned OTP eunit driver produced unexpected signals:\n{}",
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&support::dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM eunit engine diverged from the pinned OTP (a divergence routes into \
         DREAM's process model / auto-load path, never eunit.beam)"
    );
}
