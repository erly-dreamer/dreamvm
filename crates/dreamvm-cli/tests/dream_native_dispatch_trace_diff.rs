//! Differential: a traced function is reported however DREAM's dispatch reached
//! it, DREAM vs the pinned OTP 29.
//!
//! OTP has ONE breakpoint per function and it sits on the callee's code entry,
//! so it fires whatever route control took. A traced BIF export is not even
//! called directly: the call instruction re-dispatches through the export entry
//! first (`erts/emulator/beam/emu/bif_instrs.tab`: `if
//! (ERTS_UNLIKELY(export->is_bif_traced)) { $SAVE_CONTINUATION_POINTER(...);
//! $DISPATCH_EXPORT(export); }`), and `erts_set_trace_pattern` maintains the bit
//! that selects that route (`erl_bif_trace.c`: `ep->is_bif_traced =
//! erts_export_is_bif_traced(ep);`).
//!
//! DREAM has no single export entry. An MFA resolves through several
//! independent native routes -- the static BIF table, the process-BIF table, the
//! ETS and ETS higher-order tables, the interpreter's ordered intercept chain,
//! and the synchronous fun-apply a native higher-order BIF drives -- and only
//! some of them ran the call-entry seam. The observable result was that whether
//! a function could be traced at all depended on which internal table happened
//! to own it: `erlang:term_to_binary/1` was reported and `/2` was not, because
//! they live in different DREAM tables. `binary_SUITE:rinse_and_repeat/2` is the
//! real consumer of exactly that pair -- it sets
//! `erlang:trace_pattern({erlang, term_to_binary, 2}, true, [])`
//! (`erts/emulator/test/binary_SUITE.erl`) and waits for an event.
//!
//! ## What is compared
//!
//! Both halves, for every route: the `call` trace MESSAGE a traced process
//! produces AND the `call_count` read-back. They are separate breakpoint classes
//! in OTP, stored on separate surfaces in DREAM, and they were separately
//! broken -- an MFA could be counted while staying invisible to `dbg`.
//!
//! ## Why this shape and not a simpler one
//!
//! **The two surfaces are measured in separate runs.** A breakpoint pattern
//! implicitly clears global export tracing in OTP (`erts_set_trace_pattern`
//! turns off global tracing "either explicitly or implicitly before turning on
//! breakpoint tracing"), so asking for `[]` and `[call_count]` at once measures
//! neither.
//!
//! **The tracer is a separate process.** OTP delivers nothing to a process that
//! is its own tracer, so a self-traced version of this probe reports an empty
//! tally on both engines and proves nothing.
//!
//! **The higher-order case goes through a variable.** `lists:foreach(fun M:f/1,
//! L)` reaches `M:f/1` through DREAM's synchronous fun-apply, which is a
//! different arrival from the `call_ext` a direct `M:f(X)` compiles to.
//!
//! ## Deliberately absent
//!
//! * `lists:keyfind/3` -- OTP reports TWO `call` events for a single call, alone
//!   among the `lists` BIF stubs probed (`keysearch/3`, `keymember/3`,
//!   `member/2`, `reverse/2` all report one). DREAM reports one. That is an OTP
//!   re-dispatch artifact rather than a rule about routes, and pinning it here
//!   would assert on the artifact.
//! * `io:format/2` -- DREAM serves `io` natively and never loads `io.beam`, so
//!   the module has no entry in the function table `trace_pattern/3` enumerates
//!   and no breakpoint can be installed on it at all. That is a code-visibility
//!   gap, not a dispatch-route gap.
//!
//! Both are recorded in the parity register.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Each case names an MFA, the trace scope to install, and a thunk
/// that calls it exactly once, and prints `label -> {ev, Events, ct, Count}`.
const PROBE_SRC: &str = r#"-module(dream_dispatch_trace_probe).
-export([main/0, work/1, ho/1]).
-compile({no_inline, [work/1, ho/1]}).

work(X) -> X.
ho(X) -> X.

line(Label, Value) -> io:format("~s -> ~p~n", [Label, Value]).

probe(Label, Mfa, Scope, Fun) ->
    line(Label, {ev, events(Mfa, Scope, Fun), ct, count(Mfa, Fun)}).

%% The `call` trace MESSAGE surface. The tracer must be a separate process.
events({M, F, A} = Mfa, Scope, Fun) ->
    Collector = spawn(fun() -> collect([]) end),
    _ = erlang:trace_pattern(Mfa, true, Scope),
    _ = erlang:trace(self(), true, [call, arity, {tracer, Collector}]),
    _ = Fun(),
    _ = erlang:trace(self(), false, [call]),
    _ = erlang:trace_pattern(Mfa, false, Scope),
    Collector ! {dump, self()},
    receive
        {events, Events} ->
            length([X || {M1, F1, A1} = X <- Events, M1 =:= M, F1 =:= F, A1 =:= A])
    after 5000 -> timeout
    end.

%% The `call_count` BREAKPOINT surface, in its own run: a breakpoint pattern
%% implicitly clears the global export trace the `events/3` run installs.
count(Mfa, Fun) ->
    _ = erlang:trace_pattern(Mfa, true, [call_count]),
    _ = Fun(),
    Result = case erlang:trace_info(Mfa, call_count) of
                 {call_count, N} -> N;
                 Other -> Other
             end,
    _ = erlang:trace_pattern(Mfa, false, [call_count]),
    Result.

collect(Acc) ->
    receive
        {dump, To} -> To ! {events, lists:reverse(Acc)};
        {trace, _Pid, call, Mfa} -> collect([Mfa | Acc]);
        _ -> collect(Acc)
    end.

main() ->
    Tab = ets:new(dispatch_probe, [ordered_set]),
    true = ets:insert(Tab, {1, a}),

    %% --- the route that always worked: the static BIF table ---------------
    probe("a_static_bif", {erlang, term_to_binary, 1}, [],
          fun() -> erlang:term_to_binary(x) end),

    %% --- its sibling, which lives in DREAM's process-BIF table ------------
    probe("b_process_bif_sibling", {erlang, term_to_binary, 2}, [],
          fun() -> erlang:term_to_binary(x, []) end),
    probe("c_process_bif_pinfo", {erlang, process_info, 2}, [],
          fun() -> erlang:process_info(self(), status) end),
    probe("d_process_bif_whereis", {erlang, whereis, 1}, [],
          fun() -> erlang:whereis(init) end),

    %% --- the ETS table and the ETS higher-order table ---------------------
    probe("e_ets_bif", {ets, lookup, 2}, [], fun() -> ets:lookup(Tab, 1) end),
    probe("f_ets_ho_bif", {ets, foldl, 3}, [],
          fun() -> ets:foldl(fun(E, Acc) -> [E | Acc] end, [], Tab) end),

    %% --- the interpreter's intercept chain --------------------------------
    probe("g_intercept_pdict", {erlang, put, 2}, [], fun() -> erlang:put(k, v) end),
    probe("h_intercept_runtime", {erlang, system_info, 1}, [],
          fun() -> erlang:system_info(otp_release) end),
    probe("i_intercept_persistent_term", {persistent_term, put, 2}, [],
          fun() -> persistent_term:put(dispatch_probe_key, 1) end),
    probe("j_intercept_code", {code, which, 1}, [], fun() -> code:which(lists) end),

    %% --- a user function reached through a NATIVE higher-order BIF --------
    %% `fun M:F/A` passed to `lists:foreach/2` arrives at `ho/1` through
    %% DREAM's synchronous fun-apply, not through `call_ext`.
    probe("k_ho_external_fun", {?MODULE, ho, 1}, [local],
          fun() -> lists:foreach(fun ?MODULE:ho/1, [1]) end),

    %% --- bytecode controls ------------------------------------------------
    probe("l_bytecode_static", {?MODULE, work, 1}, [local], fun() -> ?MODULE:work(1) end),
    probe("m_bytecode_apply3", {?MODULE, work, 1}, [local],
          fun() ->
              M = list_to_atom("dream_dispatch_trace_probe"),
              F = list_to_atom("work"),
              apply(M, F, [1])
          end),

    io:format("done -> ok~n"),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path, name: &str, source: &str) {
    let path = out_dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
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
        .args(["-eval", "dream_dispatch_trace_probe:main()."])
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
fn a_traced_function_is_reported_however_dispatch_reached_it() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("native-dispatch-trace");
    compile(
        &otp_root.join("bin").join("erlc"),
        &dir,
        "dream_dispatch_trace_probe",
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
    // silently testing something else. One event and one count for every route:
    // that IS the rule this differential is about.
    for label in [
        "a_static_bif",
        "b_process_bif_sibling",
        "c_process_bif_pinfo",
        "d_process_bif_whereis",
        "e_ets_bif",
        "f_ets_ho_bif",
        "g_intercept_pdict",
        "h_intercept_runtime",
        "i_intercept_persistent_term",
        "j_intercept_code",
        "k_ho_external_fun",
        "l_bytecode_static",
        "m_bytecode_apply3",
    ] {
        let expected = format!("{label} -> {{ev,1,ct,1}}");
        assert!(
            oracle.contains(&expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle}"
        );
    }
    assert!(oracle.contains("done -> ok"), "OTP probe did not finish");

    let dream = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        verdicts(&dream),
        oracle,
        "a traced function must be reported however dispatch reached it\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}
