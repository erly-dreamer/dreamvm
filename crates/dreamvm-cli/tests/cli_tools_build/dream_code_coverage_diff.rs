//! Differential: native runtime `code` coverage and the `cover` module, DREAM vs pinned OTP 29.
//!
//! Verifies all five coverage modes (`none`, `function`, `function_counters`, `line`,
//! `line_counters`), `force_line_counters` (`cover`-compiled `.beam` chunks), line-less `.beam`
//! fallback under `line` and `line_counters`, Tier-2 Cranelift JIT hot-loop function and line
//! counter accuracy (`lists:seq(1, 5000)` + 5,000-iteration tail-recursive loops), `erl_kernel_errors`
//! `error_info` stacktrace frames, `SandboxSurface::TrustedNode` capability enforcement, and OTP's
//! `cover` module against live pinned OTP 29.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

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

const HOT_LINE_TARGET_SRC: &str = r#"-module(dream_cov_hot_target).
-export([sum_seq/1, sum_loop/2, same_line/1, module_info/2]).

sum_seq(N) ->
    Seq = lists:seq(1, N),
    lists:foldl(fun(X, Acc) -> local_inc(Acc, X) end, 0, Seq) + sum_loop(N, 0).

local_inc(Acc, X) ->
    Acc + X.

sum_loop(0, Acc) ->
    Acc;
sum_loop(N, Acc) ->
    sum_loop(N - 1, Acc + N).

same_line(1) -> alpha; same_line(2) -> beta.

unused_local() -> never_called.

module_info(A, B) -> {A, B, fun unused_local/0}.
"#;

const EDGE_AND_JIT_PROBE_SRC: &str = r#"-module(dream_cov_edges_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

guarded_with_info(Fun) ->
    try Fun() of
        V -> {ok, V}
    catch
        Class:Reason:Stk ->
            [{M, F, Args, Info} | _] = Stk,
            ErrMod = case lists:keyfind(error_info, 1, Info) of
                {error_info, Map} -> maps:get(module, Map, none);
                false -> none
            end,
            {Class, Reason, {M, F, length(Args), ErrMod}}
    end.

reload_bin(Mod, Bin) ->
    _ = code:purge(Mod),
    _ = code:delete(Mod),
    _ = code:purge(Mod),
    {module, Mod} = code:load_binary(Mod, atom_to_list(Mod) ++ ".beam", Bin),
    ok.

main() ->
    Dir = filename:dirname(code:which(?MODULE)),
    HotSrc = filename:join(Dir, "dream_cov_hot_target.erl"),
    {ok, dream_cov_hot_target, HotLineBin} = compile:file(HotSrc, [binary, line_coverage]),
    {ok, FactBin} = file:read_file(filename:join(Dir, "factorial.beam")),

    %% Builtin checks and preloaded module modes
    line("builtins", [
        erlang:is_builtin(code, coverage_support, 0),
        erlang:is_builtin(code, get_coverage_mode, 0),
        erlang:is_builtin(code, get_coverage_mode, 1),
        erlang:is_builtin(code, set_coverage_mode, 1),
        erlang:is_builtin(code, get_coverage, 2),
        erlang:is_builtin(code, reset_coverage, 1)
    ]),
    line("preloaded_modes", {
        code:get_coverage_mode(erlang),
        code:get_coverage_mode(init),
        code:get_coverage_mode(erts_internal)
    }),

    %% Line-less module loaded under `line_counters` falls back to `none`
    none = code:set_coverage_mode(line_counters),
    ok = reload_bin(factorial, FactBin),
    line("lineless_under_lc_mode", code:get_coverage_mode(factorial)),
    line("lineless_under_lc_get_fn", guarded_with_info(fun() -> code:get_coverage(function, factorial) end)),
    line("lineless_under_lc_get_line", guarded_with_info(fun() -> code:get_coverage(line, factorial) end)),
    line("lineless_under_lc_reset", guarded_with_info(fun() -> code:reset_coverage(factorial) end)),

    %% Pure `+line_coverage` (without `force_line_counters`) under `line` boolean mode:
    %% `line` succeeds with booleans while `cover_id_line` raises `badarg`.
    line_counters = code:set_coverage_mode(line),
    ok = reload_bin(dream_cov_hot_target, HotLineBin),
    line("pure_line_mode", code:get_coverage_mode(dream_cov_hot_target)),
    alpha = dream_cov_hot_target:same_line(1),
    line("pure_line_bool_fn", lists:sort(code:get_coverage(function, dream_cov_hot_target))),
    line("pure_line_bool_ln", code:get_coverage(line, dream_cov_hot_target)),
    line("pure_line_cover_id_err", guarded_with_info(fun() ->
        code:get_coverage(cover_id_line, dream_cov_hot_target)
    end)),

    %% Tier-2 JIT hot-loop (`lists:seq(1, 5000)` + 5,000-iteration self-tail loop) under `line_counters`
    line = code:set_coverage_mode(line_counters),
    ok = reload_bin(dream_cov_hot_target, HotLineBin),
    25005000 = dream_cov_hot_target:sum_seq(5000),
    alpha = dream_cov_hot_target:same_line(1),
    alpha = dream_cov_hot_target:same_line(1),
    beta = dream_cov_hot_target:same_line(2),
    {k, v, _} = dream_cov_hot_target:module_info(k, v),
    line("jit_lc_func", lists:sort(code:get_coverage(function, dream_cov_hot_target))),
    line("jit_lc_line", code:get_coverage(line, dream_cov_hot_target)),
    line("jit_lc_cover_id", code:get_coverage(cover_id_line, dream_cov_hot_target)),
    ok = code:reset_coverage(dream_cov_hot_target),
    line("jit_lc_after_reset", code:get_coverage(line, dream_cov_hot_target)),

    %% Tier-2 JIT hot-loop under `function_counters`
    line_counters = code:set_coverage_mode(function_counters),
    ok = reload_bin(dream_cov_hot_target, HotLineBin),
    25005000 = dream_cov_hot_target:sum_seq(5000),
    line("jit_fc_func", lists:sort(code:get_coverage(function, dream_cov_hot_target))),
    line("jit_fc_line_err", guarded_with_info(fun() ->
        code:get_coverage(line, dream_cov_hot_target)
    end)),

    %% Error-info frames across dynamic `erlang:apply/3` and direct calls
    function_counters = code:set_coverage_mode(none),
    line("err_set_bad_atom", guarded_with_info(fun() -> erlang:apply(code, set_coverage_mode, [bogus]) end)),
    line("err_set_bad_type", guarded_with_info(fun() -> code:set_coverage_mode({not_atom}) end)),
    line("err_get_mode_unloaded", guarded_with_info(fun() -> code:get_coverage_mode(unloaded_mod_xyzzy) end)),
    line("err_get_cov_none_mod", guarded_with_info(fun() -> code:get_coverage(function, lists) end)),
    line("err_get_cov_typo_level", guarded_with_info(fun() -> code:get_coverage(cover_line_id, dream_cov_hot_target) end)),
    line("err_reset_none_mod", guarded_with_info(fun() -> code:reset_coverage(lists) end)),
    line("err_debug_info_unloaded", guarded_with_info(fun() -> code:get_debug_info(unloaded_mod_xyzzy) end)),
    line("code_snifs", lists:usort([MFA || {code, _, _} = MFA <- erlang:system_info(snifs)])),
    line("snifs_count", length(lists:usort(erlang:system_info(snifs)))),
    halt(0).
"#;

#[test]
fn native_coverage_jit_hot_loops_lineless_and_error_info_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-coverage-edges-jit");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_cov_edges_probe", EDGE_AND_JIT_PROBE_SRC)],
    );
    std::fs::write(
        code_dir.join("dream_cov_hot_target.erl"),
        HOT_LINE_TARGET_SRC,
    )
    .expect("write hot line target source");
    std::fs::write(
        code_dir.join("factorial.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("factorial"),
    )
    .expect("stage factorial fixture");
    support::assert_erl_eval_matches_otp(
        "native coverage JIT loops, line-less fallback, and error_info",
        &otp_root,
        &code_dir,
        &[],
        "dream_cov_edges_probe:main().",
        &[],
        20,
    );
}

#[test]
fn native_coverage_sandbox_surface_enforces_trusted_node() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-coverage-sandbox");
    let probe_src = r#"-module(dream_cov_sandbox_probe).
-export([probe/0]).

catch_call(F) ->
    try F() catch Class:Reason -> {Class, Reason} end.

probe() ->
    {
        erlang:is_builtin(code, coverage_support, 0),
        erlang:is_builtin(code, set_coverage_mode, 1),
        catch_call(fun() -> code:coverage_support() end),
        catch_call(fun() -> code:get_coverage_mode() end),
        catch_call(fun() -> code:set_coverage_mode(function) end),
        catch_call(fun() -> erlang:apply(code, coverage_support, []) end)
    }.
"#;
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_cov_sandbox_probe", probe_src)],
    );
    let beam_bytes = std::fs::read(code_dir.join("dream_cov_sandbox_probe.beam"))
        .expect("read compiled sandbox probe");

    for surface in [
        dreamvm_core_bif::SandboxSurface::PureScript,
        dreamvm_core_bif::SandboxSurface::VirtualNode,
        dreamvm_core_bif::SandboxSurface::TrustedNode,
    ] {
        let atoms = std::sync::Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
        let mut cs = dreamvm_core_code::CodeServer::new();
        let m = dreamvm_core_code::beam_loader::load_beam_module(&beam_bytes, &atoms)
            .expect("load sandbox probe");
        cs.register_module(m);
        cs.set_sandbox_surface_mut(surface);
        let mut sim = dreamvm_core_exec::SimCluster::with_code_and_atoms(
            1,
            7,
            std::sync::Arc::new(cs),
            atoms,
        );
        let pid = sim.spawn_beam_mfa("dream_cov_sandbox_probe", "probe", &[]);
        sim.run_until_quiescent(4_000, 64);
        let rec = sim.completed_record(pid).expect("probe completed");
        let ret = rec.normal_return.expect("normal return");
        let mut scratch = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
        let rw = ret.materialize_into(&mut scratch);
        let rendered = scratch
            .with_turn_read(rw, |read, _| {
                dreamvm_core_heap::term_printer::render_term(read, &sim.atoms, None, rw, 1024, None)
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
            .flatten()
            .expect("render return");
        if surface == dreamvm_core_bif::SandboxSurface::TrustedNode {
            assert_eq!(
                rendered, "{true,true,true,none,none,true}",
                "TrustedNode must allow code coverage BIFs"
            );
        } else {
            assert_eq!(
                rendered, "{false,false,{error,undef},{error,undef},{error,undef},{error,undef}}",
                "Surface {surface:?} must block code coverage BIFs across direct, apply/3, and is_builtin/3"
            );
        }
    }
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
