//! VERIFY differential: `common_test` end-to-end run vs pinned OTP 29.0.5.
//!
//! Common Test is a first-class framework real projects run for their
//! integration suites. It is large but pure Erlang (the `test_server` engine,
//! the CT master/controller, HTML log generation) layered over the process
//! model, timers, and IO capture -- no C NIF on the core run path. It auto-loads
//! from OTP's real `.beam` on DREAM's native substrate, so it is *expected* to
//! work, but a full `ct:run_test/1` was never in the differential suite.
//!
//! ## Method
//!
//! A minimal but complete CT suite (`basic_SUITE`) exercises the framework's
//! spine: `all/0`, `init/end_per_suite` (threading a value into the `Config`),
//! `init/end_per_testcase`, two passing test cases (one reading the suite
//! config, one a plain assertion), and one deliberately failing case. One
//! escript compiles the suite and drives `ct:run_test/1` with an explicit
//! `logdir`, emitting two deterministic `tag|value` lines:
//!
//! * `ct_result|{Ok, Failed, {UserSkip, AutoSkip}}` -- CT's own pass/fail tally,
//! * `ct_logs|{IndexHtml, AllRunsHtml, CtRunDirCount}` -- the generated
//!   log-structure shape (the `index.html` + `all_runs.html` roots and the
//!   `ct_run.<node>.<ts>` run directory CT writes).
//!
//! Each engine runs in its own working directory (its own compiled suite + log
//! tree) so the runs never collide; the two `tag|value` lines must be identical:
//! the same tests pass and fail, tallied the same, producing the same log
//! structure. The whole run is process/timer/IO-heavy, which also exercises
//! DREAM's escript boot-eval robustness under a realistic quiescing workload.
//!
//! If this PASSES, Common Test end-to-end was already at parity. If it FAILS,
//! the gap routes into DREAM's process model / timer / IO-capture substrate or
//! the CT auto-load path, never `test_server`/`ct_*` `.beam`. (This proves the
//! core `ct:run_test` path; CT breadth -- `ct_peer`/`ct_master`, hooks, cover,
//! event handlers -- remains separately scheduled.)

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempDir, result_lines, tempdir};

/// A minimal complete CT suite: suite + testcase fixtures, two passing cases
/// (one reads the suite `Config`), one deliberately failing case.
const SUITE_ERL: &str = r#"-module(basic_SUITE).
-export([all/0, init_per_suite/1, end_per_suite/1,
         init_per_testcase/2, end_per_testcase/2]).
-export([tc_pass/1, tc_math/1, tc_fail/1]).

all() -> [tc_pass, tc_math, tc_fail].

init_per_suite(Config) -> [{suite_key, 42} | Config].
end_per_suite(_Config) -> ok.
init_per_testcase(_Name, Config) -> Config.
end_per_testcase(_Name, _Config) -> ok.

tc_pass(Config) ->
    42 = proplists:get_value(suite_key, Config),
    ok.

tc_math(_Config) ->
    4 = 2 + 2,
    ok.

tc_fail(_Config) ->
    X = 2 + 2,
    5 = X.   %% deliberate failure
"#;

/// Compile the suite and drive `ct:run_test/1`, emitting the tally and the
/// generated-log-structure shape. `main([Dir, LogDir])`: `Dir` holds the suite
/// source + compiled `.beam`; `LogDir` receives CT's HTML log tree.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir, LogDir]) ->
    {ok, _} = compile:file(filename:join(Dir, "basic_SUITE"),
                           [{outdir, Dir}, return_errors]),
    ok = filelib:ensure_dir(filename:join(LogDir, "x")),
    R = ct:run_test([{suite, filename:join(Dir, "basic_SUITE")},
                     {logdir, LogDir}, {auto_compile, false}]),
    io:format("ct_result|~p~n", [R]),
    io:format("ct_logs|~p~n",
              [{filelib:is_regular(filename:join(LogDir, "index.html")),
                filelib:is_regular(filename:join(LogDir, "all_runs.html")),
                length(filelib:wildcard(filename:join(LogDir, "ct_run.*")))}]),
    halt(0).
"#;

/// Lay out a self-contained CT working directory (suite source + escript + an
/// empty `logs/` dir) and return it. Each engine gets its own so runs never
/// collide.
fn work_dir(label: &str) -> TempDir {
    let dir = tempdir(label);
    std::fs::write(dir.join("basic_SUITE.erl"), SUITE_ERL).expect("write suite");
    std::fs::write(dir.join("ct.escript"), DRIVER).expect("write ct driver");
    std::fs::create_dir_all(dir.join("logs")).expect("create logdir");
    dir
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand)
/// against `work`, returning its `tag|value` lines.
fn run_driver(bin: &Path, prefix_args: &[&str], work: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(work.join("ct.escript"))
        .arg(work)
        .arg(work.join("logs"))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn common_test driver");
    result_lines(&String::from_utf8_lossy(&out.stdout))
}

/// A full `ct:run_test/1` produces byte-identical results on DREAM (`dreamvm
/// escript` -- real `common_test` `.beam` over DREAM's native process model) and
/// OTP 29.0.5 (`escript`): the same 2-ok/1-failed tally and the same generated
/// log structure. OTP runs live as a sanity gate.
#[test]
#[ignore = "OTP-oracle subprocess; runs a full ct:run_test; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_common_test_suite_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_common_test_suite_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let otp_work = work_dir("ct-otp");
    let dream_work = work_dir("ct-dream");

    let otp_lines = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &otp_work,
        &otp_root,
    );
    // Sanity: OTP must complete the suite with the expected 2-ok/1-failed tally
    // and a generated log tree, or the harness is broken and the diff is moot.
    assert_eq!(
        otp_lines,
        vec!["ct_result|{2,1,{0,0}}", "ct_logs|{true,true,1}"],
        "sanity: OTP 29.0.5 ct:run_test produced unexpected signals:\n{}",
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&support::dream_bin(), &["escript"], &dream_work, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM common_test run diverged from OTP 29.0.5 (a divergence routes into \
         DREAM's process model / timer / IO substrate or the CT auto-load path, \
         never test_server/ct_*.beam)"
    );
}
