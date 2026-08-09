//! Differential: the `call_count` breakpoint state machine and the call sites
//! that fire it, DREAM vs the pinned OTP 29.
//!
//! `cprof`, `eprof`, `fprof` and `tprof` all sit on the same substrate --
//! `erlang:trace_pattern(MFA, How, [call_count | call_time | call_memory])`
//! plus a per-MFA `erlang:trace_info/2` read-back. Four defects in that
//! substrate made every one of Mix's four `profile.*` task suites fail, and
//! this pins all four:
//!
//! 1. **Re-arming a breakpoint did not zero its counter.** OTP zeroes on every
//!    set, not only on `restart`: `beam_bp.c::set_function_break` runs
//!    `erts_atomic_set_nob(&bp->count->acount, 0)` for any `count_op` other
//!    than `ERTS_BREAK_PAUSE`, and a freshly allocated breakpoint starts at
//!    zero. A second `cprof:start/0` in the same VM therefore reported the
//!    first run's calls plus the second run's.
//!
//! 2. **Disabling a pattern left the concrete counters behind.** DREAM stores
//!    the pattern rather than per-function breakpoints, and `false` removed
//!    only the pattern's own key, so `cprof:stop/0` -- the `{'_','_','_'}`
//!    wildcard -- left every narrower pattern armed and every accumulated
//!    count readable.
//!
//! 3. **The `{'_','_','_'}` wildcard reported zero matching functions.** That
//!    is the pattern all four profilers install, and Mix prints the number
//!    verbatim as "Profile done over N matching functions".
//!
//! 4. **Entering a function through a fun was not counted at all.** OTP's
//!    breakpoint sits on the callee's labelled entry and fires however control
//!    reached it, including `i_call_fun`. DREAM counted `call`, `call_ext` and
//!    `apply/{2,3}` but not fun invocation, so an external capture
//!    (`&Mod.f/1`) and every anonymous lambda body were missing from profiler
//!    output entirely.
//!
//! ## Why this shape and not a simpler one
//!
//! **Every arm enables tracing twice.** A counter that never resets looks
//! correct in any single-shot test: steps `a` and `b` below differ only in that
//! `b` re-installs the pattern that is already installed, and that is the whole
//! bug. The same applies to `f`/`g` (clear, then re-arm) and to `i` (a broader
//! wildcard arriving on top of a narrower armed pattern).
//!
//! **The fun arms are reached through a variable.** `F(1)` where `F` arrived as
//! an argument is a genuine `call_fun`; writing `Mod:f(1)` -- or capturing and
//! immediately calling in the same scope -- lets the compiler emit `call_ext`,
//! which was already counted. `viafun/2` and `each/2` therefore take the fun as
//! a parameter and are marked `no_inline`.
//!
//! **`erlang:apply/2` is reached through run-time atoms.** A static
//! `erlang:apply(F, Args)` compiles to the `i_apply_fun` instruction and never
//! touches the export entry, so OTP does NOT count it; the same call written as
//! `apply(M, F, A)` with `M`/`F` bound at run time lands on the export entry
//! and is counted once. `eprof` profiles through exactly that shape
//! (`eprof:profile/2` runs the workload as `erlang:apply(erlang, apply, [Fun,
//! []])`), so its `erlang.apply/2` row exists only because of it. Both forms
//! are probed, because getting only the static one right would look like a pass.
//!
//! ## What is compared and what is not
//!
//! Counter values, the per-module match count and the fun-entry rows are all
//! deterministic for a given `.beam` and are compared verbatim. The
//! `{'_','_','_'}` match count is a live total over whatever the VM happens to
//! have loaded, so only its sign is compared -- the defect it guards was an
//! exact zero.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. `main/0` walks the breakpoint state machine and the fun-entry
/// call sites, printing one `label -> value` line per step.
const PROBE_SRC: &str = r#"-module(dream_callprof_probe).
-export([main/0, work/1, viafun/2, each/2, lam/1, args/1]).
-compile({no_inline, [work/1, viafun/2, each/2, lam/1, args/1]}).

%% Opaque argument list. `apply(M, F, [A, B])` with a LITERAL list is expanded
%% by the compiler into a direct call, which skips the export entry; the list
%% has to arrive from somewhere the compiler cannot see through.
args(F) -> [F, []].

work(0) -> 0;
work(N) -> work(N - 1).

%% The fun arrives as a parameter, so this really is `call_fun` and not a
%% compiler-folded `call_ext`.
viafun(F, X) -> F(X).

each(_, []) -> ok;
each(F, [H | T]) -> _ = F(H), each(F, T).

%% A closure over `N`: its generated function carries the captured variable, so
%% OTP reports it at arity 2 under a name like `-lam/1-fun-0-`.
lam(N) ->
    L = fun(X) -> X + N end,
    each(L, [1, 2, 3]).

ci() -> erlang:trace_info({?MODULE, work, 1}, call_count).

arm() -> erlang:trace_pattern({?MODULE, '_', '_'}, true, [call_count]).
off() -> erlang:trace_pattern({?MODULE, '_', '_'}, false, [call_count]).

%% Every lambda generated from `lam/1`, with its current counter.
lambda_counts() ->
    lists:sort(
      [{A, C}
       || {F, A} <- ?MODULE:module_info(functions),
          lists:prefix("-lam/1-fun-", atom_to_list(F)),
          {call_count, C} <- [erlang:trace_info({?MODULE, F, A}, call_count)],
          is_integer(C)]).

line(Label, Value) -> io:format("~s -> ~p~n", [Label, Value]).

main() ->
    %% Warm every function so the pattern install sees loaded code.
    _ = work(1),
    _ = viafun(fun ?MODULE:work/1, 1),
    _ = lam(1),

    %% --- the breakpoint state machine -------------------------------------
    Matched = arm(),
    line("a_module_matches", Matched),
    _ = work(9),
    line("b_after_10_calls", ci()),
    %% Re-arm the pattern that is already armed: OTP zeroes the counter.
    _ = arm(),
    line("c_after_rearm", ci()),
    _ = work(4),
    line("d_after_5_more", ci()),
    %% pause stops counting but keeps the counter readable.
    _ = erlang:trace_pattern({?MODULE, '_', '_'}, pause, [call_count]),
    line("e_after_pause", ci()),
    _ = work(4),
    line("f_paused_5_more", ci()),
    %% false removes the breakpoint AND its counter.
    _ = off(),
    line("g_after_false", ci()),
    _ = arm(),
    line("h_rearm_after_false", ci()),
    _ = work(2),
    line("i_after_3_more", ci()),
    %% A broader wildcard arriving on top: OTP zeroes the covered counters.
    Wildcard = erlang:trace_pattern({'_', '_', '_'}, true, [call_count]),
    line("j_wildcard_nonzero", Wildcard > 0),
    line("k_after_wildcard_arm", ci()),
    %% ... and clearing the wildcard clears what it covers.
    _ = erlang:trace_pattern({'_', '_', '_'}, false, [call_count]),
    line("l_after_wildcard_false", ci()),

    %% --- fun entry --------------------------------------------------------
    _ = arm(),
    _ = viafun(fun ?MODULE:work/1, 0),
    line("m_external_fun_entry", ci()),
    _ = off(),

    _ = arm(),
    _ = lam(1),
    line("n_lambda_entries", lambda_counts()),
    _ = off(),

    %% The `call` trace MESSAGE for a fun entry, which is a different surface
    %% from the counters above: `fprof` reads only these.
    line("q_fun_call_events", call_events()),

    %% --- erlang:apply/2 ---------------------------------------------------
    %% Static form: compiles to `i_apply_fun`, never reaches the export entry.
    _ = erlang:trace_pattern({erlang, apply, 2}, true, [call_time]),
    _ = erlang:trace(self(), true, [call]),
    _ = erlang:apply(fun() -> 1 end, []),
    _ = erlang:trace_pattern({erlang, apply, 2}, pause, [call_time]),
    line("o_static_apply2", apply2_calls()),
    _ = erlang:trace_pattern({erlang, apply, 2}, false, [call_time]),

    %% Dynamic form: `M` and `F` are bound at run time, so control lands on the
    %% export entry -- this is the shape `eprof` profiles through.
    _ = erlang:trace_pattern({erlang, apply, 2}, true, [call_time]),
    M = list_to_atom("erlang"),
    F = list_to_atom("apply"),
    _ = apply(M, F, args(fun() -> 1 end)),
    _ = erlang:trace_pattern({erlang, apply, 2}, pause, [call_time]),
    line("p_dynamic_apply2", apply2_calls()),
    _ = erlang:trace_pattern({erlang, apply, 2}, false, [call_time]),
    _ = erlang:trace(self(), false, [call]),

    io:format("done -> ok~n"),
    halt(0).

%% Run `lam/1` under a `[local]` pattern with the `call` process flag and
%% tally the resulting trace MESSAGES per function. Generated lambda names are
%% normalised to `lambda` so the tally does not depend on the compiler's
%% naming, only on whether the entry was reported at all.
%%
%% The tracer is a SEPARATE process: OTP delivers nothing when a process is its
%% own tracer, so a self-traced version of this step reports an empty tally on
%% both engines and would prove nothing.
call_events() ->
    Collector = spawn(fun() -> collect([]) end),
    erlang:trace_pattern({?MODULE, '_', '_'}, true, [local]),
    erlang:trace(self(), true, [call, arity, {tracer, Collector}]),
    _ = lam(1),
    erlang:trace(self(), false, [call]),
    erlang:trace_pattern({?MODULE, '_', '_'}, false, [local]),
    Collector ! {dump, self()},
    receive
        {events, Events} -> tally([{name(F), A} || {?MODULE, F, A} <- Events])
    after 5000 -> timeout
    end.

collect(Acc) ->
    receive
        {dump, To} -> To ! {events, lists:reverse(Acc)};
        {trace, _Pid, call, Mfa} -> collect([Mfa | Acc]);
        _ -> collect(Acc)
    end.

name(F) ->
    case lists:prefix("-lam/1-fun-", atom_to_list(F)) of
        true -> lambda;
        false -> F
    end.

tally(L) ->
    lists:sort(
      maps:to_list(
        lists:foldl(fun(K, M) -> maps:update_with(K, fun(V) -> V + 1 end, 1, M) end, #{}, L))).

%% Sum the per-pid CALL column of the `call_time` accumulator. The microsecond
%% columns are wall-volatile; the call column is exact on both engines.
apply2_calls() ->
    case erlang:trace_info({erlang, apply, 2}, call_time) of
        {call_time, L} when is_list(L) -> lists:sum([N || {_Pid, N, _S, _Us} <- L]);
        {call_time, Other} -> Other
    end.
"#;

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_callprof_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// Keep only the probe's own verdict lines, so banner or logging differences
/// between the two engines cannot fail the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn dream_call_count_breakpoints_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("call-profile-breakpoint");
    compile(
        &otp_root.join("bin").join("erlc"),
        &dir,
        "dream_callprof_probe",
        PROBE_SRC,
    );

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    // State the oracle's own claim, so a future OTP that changed one of these
    // semantics fails here rather than letting the comparison below pass while
    // silently testing something else.
    for expected in [
        // Re-arming an armed breakpoint zeroes it; pause preserves; false drops it.
        "b_after_10_calls -> {call_count,10}",
        "c_after_rearm -> {call_count,0}",
        "d_after_5_more -> {call_count,5}",
        "e_after_pause -> {call_count,5}",
        "f_paused_5_more -> {call_count,5}",
        "g_after_false -> {call_count,false}",
        "h_rearm_after_false -> {call_count,0}",
        "i_after_3_more -> {call_count,3}",
        // The global wildcard matches something, and covers the narrower pattern.
        "j_wildcard_nonzero -> true",
        "k_after_wildcard_arm -> {call_count,0}",
        "l_after_wildcard_false -> {call_count,false}",
        // A call reached only through a fun is counted.
        "m_external_fun_entry -> {call_count,1}",
        "n_lambda_entries -> [{2,3}]",
        // ... and reported as a `call` trace MESSAGE, which is the surface
        // `fprof` reads. The lambda row is the one that was missing.
        "q_fun_call_events -> [{{each,2},4},{{lam,1},1},{{lambda,2},3}]",
        // Only the run-time-resolved `apply/3` lands on `erlang:apply/2`.
        "o_static_apply2 -> 0",
        "p_dynamic_apply2 -> 1",
        "done -> ok",
    ] {
        assert!(
            oracle.contains(expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle}"
        );
    }

    let dream = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "the call_count breakpoint state machine and its call sites must answer \
         exactly as OTP does\n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}
