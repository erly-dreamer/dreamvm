//! Differential: `code` coverage and the `cover` fallback, DREAM vs pinned OTP 29.
//!
//! DREAM has no native coverage substrate, so it answers as an OTP built
//! without `BEAMASM`: `code:coverage_support/0` is `false` and every other
//! coverage BIF raises `badarg`. OTP's own documentation says so for each
//! function (`lib/kernel/src/code.erl`, "badarg - If the runtime system does
//! not support coverage"), and `erts/emulator/beam/erl_bif_coverage.c` returns
//! `false` or `BIF_ERROR(BADARG)` for each in the non-`BEAMASM` branch.
//!
//! The pinned OTP here is a JIT build and no `emu` flavor is installed, so the
//! unsupported answers cannot be taken live from it; the first test pins them
//! against the source-derived verdicts. The second test runs OTP's `cover`
//! module (source instrumentation, no native support needed) on both runtimes
//! and compares every verdict live. The third is the planned native-coverage
//! capability: the same probe on both runtimes with `function`,
//! `function_counters`, `line` and `line_counters` modes.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const UNSUPPORTED_PROBE_SRC: &str = r#"-module(dream_cov_unsupported_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

guarded(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.

main() ->
    line("support", code:coverage_support()),
    line("get_mode", guarded(fun() -> code:get_coverage_mode() end)),
    line("get_mode_module", guarded(fun() -> code:get_coverage_mode(lists) end)),
    line("get_mode_missing", guarded(fun() -> code:get_coverage_mode(no_such_module_xyzzy) end)),
    line("get_mode_type", guarded(fun() -> code:get_coverage_mode(7) end)),
    line("set_none", guarded(fun() -> code:set_coverage_mode(none) end)),
    line("set_function", guarded(fun() -> code:set_coverage_mode(function) end)),
    line("set_line_counters", guarded(fun() -> code:set_coverage_mode(line_counters) end)),
    line("set_invalid", guarded(fun() -> code:set_coverage_mode(invalid_mode) end)),
    line("get_function", guarded(fun() -> code:get_coverage(function, lists) end)),
    line("get_line", guarded(fun() -> code:get_coverage(line, lists) end)),
    line("get_bad_level", guarded(fun() -> code:get_coverage(bogus, lists) end)),
    line("reset", guarded(fun() -> code:reset_coverage(lists) end)),
    line("reset_missing", guarded(fun() -> code:reset_coverage(no_such_module_xyzzy) end)),
    halt(0).
"#;

const UNSUPPORTED_EXPECTED: &str = "support -> false
get_mode -> {error,badarg}
get_mode_module -> {error,badarg}
get_mode_missing -> {error,badarg}
get_mode_type -> {error,badarg}
set_none -> {error,badarg}
set_function -> {error,badarg}
set_line_counters -> {error,badarg}
set_invalid -> {error,badarg}
get_function -> {error,badarg}
get_line -> {error,badarg}
get_bad_level -> {error,badarg}
reset -> {error,badarg}
reset_missing -> {error,badarg}";

const COVER_TARGET_SRC: &str = r#"-module(dream_cover_target).
-export([classify/1, sum_list/1, fib/1, run/0]).

classify(N) when N < 0 ->
    negative;
classify(0) ->
    zero;
classify(N) when N rem 2 =:= 0 ->
    {even, N};
classify(N) ->
    {odd, N}.

sum_list(L) ->
    sum_list(L, 0).

sum_list([], Acc) ->
    Acc;
sum_list([H | T], Acc) ->
    sum_list(T, Acc + H).

fib(0) -> 0;
fib(1) -> 1;
fib(N) when N > 1 -> fib(N - 1) + fib(N - 2).

run() ->
    {classify(-5), classify(0), classify(4), classify(7),
     sum_list([1, 2, 3, 4, 5]), fib(10)}.
"#;

const COVER_PROBE_SRC: &str = r#"-module(dream_cover_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

guarded(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.

main() ->
    Dir = filename:dirname(code:which(?MODULE)),
    Source = filename:join(Dir, "dream_cover_target.erl"),
    line("start", guarded(fun() -> element(1, cover:start()) end)),
    line("compile", guarded(fun() -> cover:compile_module(Source) end)),
    line("is_compiled", cover:is_compiled(dream_cover_target)),
    line("initial_function", lists:sort(element(2, cover:analyse(dream_cover_target, calls, function)))),
    line("run", dream_cover_target:run()),
    line("calls_function", lists:sort(element(2, cover:analyse(dream_cover_target, calls, function)))),
    line("coverage_function", lists:sort(element(2, cover:analyse(dream_cover_target, coverage, function)))),
    line("coverage_line", lists:sort(element(2, cover:analyse(dream_cover_target, coverage, line)))),
    line("calls_module", cover:analyse(dream_cover_target, calls, module)),
    line("coverage_module", cover:analyse(dream_cover_target, coverage, module)),
    line("modules", cover:modules()),
    line("reset", cover:reset(dream_cover_target)),
    line("reset_function", lists:sort(element(2, cover:analyse(dream_cover_target, calls, function)))),
    line("compile_missing", guarded(fun() -> cover:compile_module("/no/such/file.erl") end)),
    line("analyse_unknown", guarded(fun() -> cover:analyse(no_such_module_xyzzy, calls, module) end)),
    line("stop", cover:stop()),
    halt(0).
"#;

const NATIVE_PROBE_SRC: &str = r#"-module(dream_cov_probe).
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
fn unsupported_native_coverage_answers_as_otp_without_beamasm() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-coverage-unsupported");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_cov_unsupported_probe", UNSUPPORTED_PROBE_SRC)],
    );
    let dream = support::run_erl_eval(
        true,
        &otp_root,
        &code_dir,
        &[],
        "dream_cov_unsupported_probe:main().",
        &[],
    );
    assert_eq!(
        dream.code(),
        0,
        "unsupported coverage probe failed: {}",
        dream.combined()
    );
    assert_eq!(
        support::verdicts(&dream.combined(), " -> "),
        UNSUPPORTED_EXPECTED,
        "DREAM must answer like an OTP without native coverage\n{}",
        dream.combined()
    );
}

#[test]
fn cover_module_instrumentation_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("cover-fallback");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_cover_probe", COVER_PROBE_SRC)],
    );
    // `cover:compile_module/1` instruments the source file, so stage it unbuilt.
    std::fs::write(code_dir.join("dream_cover_target.erl"), COVER_TARGET_SRC)
        .expect("write cover target source");
    support::assert_erl_eval_matches_otp(
        "cover fallback",
        &otp_root,
        &code_dir,
        &[],
        "dream_cover_probe:main().",
        &[],
        15,
    );
}

#[test]
#[ignore = "PLANNED CAPABILITY: native code coverage (code:set_coverage_mode/get_coverage/reset_coverage) is not implemented"]
fn planned_native_coverage_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-coverage");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_cov_probe", NATIVE_PROBE_SRC)],
    );
    // `factorial` has no line table; `cover_target` is the committed
    // cover-compiled module (cover ids and executable lines).
    for (fixture, module) in [
        ("factorial", "factorial"),
        ("cover_compiled", "cover_target"),
    ] {
        std::fs::write(
            code_dir.join(format!("{module}.beam")),
            dreamvm_test_support::fixtures::fixture_bytes(fixture),
        )
        .expect("stage fixture");
    }
    support::assert_erl_eval_matches_otp(
        "native code coverage",
        &otp_root,
        &code_dir,
        &[],
        "dream_cov_probe:main().",
        &[],
        40,
    );
}
