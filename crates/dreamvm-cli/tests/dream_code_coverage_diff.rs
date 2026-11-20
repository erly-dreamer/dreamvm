//! Differential: `code` coverage substrate, DREAM vs pinned OTP 29.
//!
//! Covers `code:coverage_support/0`, `get_coverage_mode/0,1`,
//! `set_coverage_mode/1`, `get_coverage/2` (`function`, `line` and
//! `cover_id_line` levels) and `reset_coverage/1` over the `function`,
//! `function_counters`, `line` and `line_counters` modes. The probe loads real
//! `.beam` files after each mode change, runs them, reads the counters, resets
//! them, and exercises the `badarg` shapes. Both runtimes execute the same
//! probe and every verdict line must match.
//!
//! KNOWN-RED: the core runtime does not implement the coverage substrate.
//! `code:coverage_support/0` answers `false` and `set_coverage_mode/1`,
//! `get_coverage_mode/1`, `get_coverage/2` and `reset_coverage/1` are
//! undefined, so the probe dies at its first mode change. Remove the `ignore`
//! when the substrate is re-hosted (see docs/process/backlog.md).

mod support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_cov_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

guarded(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.

%% Reload `Module` from `Dir` so the current global coverage mode applies to it.
reload(Module, Dir) ->
    _ = code:purge(Module),
    _ = code:delete(Module),
    _ = code:purge(Module),
    File = filename:join(Dir, atom_to_list(Module) ++ ".beam"),
    {ok, Bin} = file:read_file(File),
    {module, Module} = code:load_binary(Module, File, Bin),
    ok.

counted(Level, Module) ->
    lists:sort(code:get_coverage(Level, Module)).

main() ->
    Dir1 = filename:dirname(code:which(?MODULE)),
    line("support", code:coverage_support()),
    line("mode_default", code:get_coverage_mode()),
    line("mode_lists", code:get_coverage_mode(lists)),
    [line("set_" ++ atom_to_list(M), {code:set_coverage_mode(M), code:get_coverage_mode()})
     || M <- [function, function_counters, line, line_counters, none]],
    line("set_invalid_atom", guarded(fun() -> code:set_coverage_mode(invalid_mode) end)),
    line("set_invalid_int", guarded(fun() -> code:set_coverage_mode(42) end)),
    %% function mode
    none = code:set_coverage_mode(function),
    ok = reload(factorial, Dir1),
    line("function_mode_loaded", code:get_coverage_mode(factorial)),
    line("function_mode_lists", code:get_coverage_mode(lists)),
    line("function_initial", counted(function, factorial)),
    120 = factorial:fact(5),
    line("function_called", counted(function, factorial)),
    line("function_reset", code:reset_coverage(factorial)),
    line("function_after_reset", counted(function, factorial)),
    %% function_counters mode
    function = code:set_coverage_mode(function_counters),
    ok = reload(factorial, Dir1),
    line("counters_mode_loaded", code:get_coverage_mode(factorial)),
    line("counters_initial", counted(function, factorial)),
    6 = factorial:fact(3),
    line("counters_after_3", counted(function, factorial)),
    1 = factorial:fact(1),
    line("counters_after_1", counted(function, factorial)),
    line("counters_reset", code:reset_coverage(factorial)),
    line("counters_after_reset", counted(function, factorial)),
    %% line_counters mode over a cover-compiled module
    function_counters = code:set_coverage_mode(line_counters),
    ok = reload(cover_target, Dir1),
    line("lc_mode_loaded", code:get_coverage_mode(cover_target)),
    line("lc_line_initial", counted(line, cover_target)),
    line("lc_cover_id_initial", counted(cover_id_line, cover_target)),
    line("lc_function_initial", counted(function, cover_target)),
    line("lc_run", cover_target:run()),
    line("lc_line_run", counted(line, cover_target)),
    line("lc_cover_id_run", counted(cover_id_line, cover_target)),
    line("lc_function_run", counted(function, cover_target)),
    line("lc_reset", code:reset_coverage(cover_target)),
    line("lc_cover_id_reset", counted(cover_id_line, cover_target)),
    %% line (boolean) mode
    line_counters = code:set_coverage_mode(line),
    ok = reload(cover_target, Dir1),
    line("line_mode_loaded", code:get_coverage_mode(cover_target)),
    line("line_initial", counted(line, cover_target)),
    line("line_run", cover_target:run()),
    line("line_after_run", counted(line, cover_target)),
    line("line_cover_id_after_run", counted(cover_id_line, cover_target)),
    %% a module without line information falls back to none under `line`
    ok = reload(factorial, Dir1),
    line("line_mode_no_lines", code:get_coverage_mode(factorial)),
    line("line_mode_no_lines_get", guarded(fun() -> code:get_coverage(line, factorial) end)),
    %% error shapes
    _ = code:set_coverage_mode(none),
    line("err_bad_level", guarded(fun() -> code:get_coverage(bogus, factorial) end)),
    line("err_missing_module", guarded(fun() -> code:get_coverage(function, no_such_module_xyzzy) end)),
    line("err_mode_missing", guarded(fun() -> code:get_coverage_mode(no_such_module_xyzzy) end)),
    line("err_reset_missing", guarded(fun() -> code:reset_coverage(no_such_module_xyzzy) end)),
    line("err_mode_type", guarded(fun() -> code:get_coverage_mode(7) end)),
    line("err_get_type", guarded(fun() -> code:get_coverage(function, 7) end)),
    halt(0).
"#;

#[test]
#[ignore = "KNOWN-RED: code coverage substrate (set_coverage_mode/get_coverage/reset_coverage) is not implemented on the core runtime"]
fn code_coverage_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-coverage");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_cov_probe", PROBE_SRC)],
    );
    // `factorial` has no line table; `cover_target` is the committed
    // cover-compiled module (cover ids and executable lines).
    for (fixture, module) in [
        ("factorial", "factorial"),
        ("cover_compiled", "cover_target"),
    ] {
        std::fs::write(
            code_dir.join(format!("{module}.beam")),
            dreamvm_test_fixtures::fixture_bytes(fixture),
        )
        .expect("stage fixture");
    }
    support::assert_erl_eval_matches_otp(
        "code coverage",
        &otp_root,
        &code_dir,
        &[],
        "dream_cov_probe:main().",
        &[],
        40,
    );
}
