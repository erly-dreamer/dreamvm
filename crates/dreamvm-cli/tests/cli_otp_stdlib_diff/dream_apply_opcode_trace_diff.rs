//! Differential: a callee entered through the `apply` opcode is traced, DREAM
//! vs the pinned OTP 29.
//!
//! `M:F(Args)` with a run-time `F` does not compile to `call_ext`. The compiler
//! emits the `apply` instruction (`{apply, Arity}` / `{apply_last, Arity,
//! Dealloc}`, with `M` and `F` in `x[Arity]` and `x[Arity+1]`), which jumps
//! straight into the callee's labelled entry. OTP's breakpoint sits on that
//! entry and fires whatever route reached it -- `beam_common.c`'s `i_apply`
//! expands the arguments and lands on the same labelled entry a `call_ext`
//! would -- so the callee is counted and reported exactly as a static call is.
//!
//! DREAM's `Apply` and `ApplyLast` opcodes ran no call-entry seam on their
//! user-module arm, so a callee reached this way was invisible to every tracer:
//! no `call_count`, no `call` event, and no `{return_trace}`. The shape is
//! ordinary: any `Mod:Fun(Args)` where the function name is a variable compiles
//! to it, which is how behaviour dispatch, plugin tables and
//! `lists:foreach(fun(I) -> ?MODULE:F(I) end, L)` all reach their target.
//!
//! ## Why this shape and not a simpler one
//!
//! **The dynamic name must survive into the closure.** `?MODULE:F(I)` where `F`
//! is a locally bound `list_to_atom/1` result compiles back to a non-tail
//! `apply`, which was already counted through a different arm; the same source
//! with `F` arriving as the enclosing function's PARAMETER compiles to
//! `apply_last`, the tail form, which was not. `drive_dyn/2` below is that
//! second shape, and `-compile({no_inline, ...})` keeps the compiler from
//! folding it back.
//!
//! **Cold and warmed workloads are both measured.** Three calls are the
//! un-warmed workload; twenty thousand warm the driver first (enough calls
//! that a JIT would have compiled it) and then count. The probe prints call
//! counters and trace messages only -- it reports no engine receipt -- so the
//! rows pin workload shapes, not an engine attribution. (A parity-register row
//! previously attributed the warm shape to the JIT's callee-entry hooks; it
//! reproduced cold, at three calls, with no JIT involvement at all, so that
//! row's diagnosis was wrong. The warm workload stays to keep the JIT honest
//! as it grows.)
//!
//! **Both surfaces are compared.** `call_count` and the `call` MESSAGE are
//! separate breakpoint classes in OTP and separate registry surfaces in DREAM.
//! They are measured in separate runs, because a breakpoint pattern implicitly
//! clears global export tracing in OTP.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_apply_opcode_probe).
-export([main/0, work/1, drive_dyn/2, drive_lit/1]).
-compile({no_inline, [work/1, drive_dyn/2, drive_lit/1]}).

work(X) -> X.

%% `F` is a parameter, so `?MODULE:F(I)` in the closure body compiles to
%% `{apply_last, 1, 0}` -- the tail form of the apply opcode.
drive_dyn(F, N) -> lists:foreach(fun(I) -> ?MODULE:F(I) end, lists:seq(1, N)).

%% The static control: the same driver with a literal callee, which compiles to
%% `call_ext_only` and was always counted.
drive_lit(N) -> lists:foreach(fun(I) -> ?MODULE:work(I) end, lists:seq(1, N)).

line(Label, Value) -> io:format("~s -> ~p~n", [Label, Value]).

arm() -> erlang:trace_pattern({?MODULE, work, 1}, true, [call_count]).
ci() -> erlang:trace_info({?MODULE, work, 1}, call_count).

%% The `call` MESSAGE surface for one call through the apply opcode. Separate
%% tracer process: OTP delivers nothing to a self-tracer.
events(Fun) ->
    Collector = spawn(fun() -> collect([]) end),
    _ = erlang:trace_pattern({?MODULE, work, 1}, true, [local]),
    _ = erlang:trace(self(), true, [call, arity, {tracer, Collector}]),
    _ = Fun(),
    _ = erlang:trace(self(), false, [call]),
    _ = erlang:trace_pattern({?MODULE, work, 1}, false, [local]),
    Collector ! {dump, self()},
    receive
        {events, Evts} -> length([X || {?MODULE, work, 1} = X <- Evts])
    after 5000 -> timeout
    end.

collect(Acc) ->
    receive
        {dump, To} -> To ! {events, lists:reverse(Acc)};
        {trace, _Pid, call, Mfa} -> collect([Mfa | Acc]);
        _ -> collect(Acc)
    end.

main() ->
    %% Cold: the interpreter's apply arm, three calls, nothing warmed.
    _ = arm(),
    _ = drive_dyn(work, 3),
    line("a_cold_dynamic_count", ci()),

    %% The static control through the same driver shape.
    _ = arm(),
    _ = drive_lit(3),
    line("b_cold_static_count", ci()),

    %% Warm: enough calls for the JIT to compile the driver first.
    _ = drive_dyn(work, 20000),
    _ = arm(),
    _ = drive_dyn(work, 20000),
    line("c_warm_dynamic_count", ci()),
    _ = erlang:trace_pattern({?MODULE, work, 1}, false, [call_count]),

    %% The `call` message surface, same two routes.
    line("d_dynamic_call_events", events(fun() -> drive_dyn(work, 3) end)),
    line("e_static_call_events", events(fun() -> drive_lit(3) end)),

    io:format("done -> ok~n"),
    halt(0).
"#;

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_apply_opcode_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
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
fn a_callee_entered_through_the_apply_opcode_is_traced_like_any_other() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("apply-opcode-trace");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[("dream_apply_opcode_probe", PROBE_SRC)],
    );

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle = support::verdicts(&oracle_text, " -> ");

    // State the oracle's own claim as the exact row inventory, so a future OTP
    // that changed one of these semantics fails here rather than letting the
    // comparison below pass while silently testing something else.
    let expected_oracle = [
        "a_cold_dynamic_count -> {call_count,3}",
        "b_cold_static_count -> {call_count,3}",
        "c_warm_dynamic_count -> {call_count,20000}",
        "d_dynamic_call_events -> 3",
        "e_static_call_events -> 3",
        "done -> ok",
    ]
    .join("\n");
    assert_eq!(
        oracle, expected_oracle,
        "OTP oracle drifted (want the exact six-row inventory)\nOTP said:\n{oracle}"
    );

    let dream = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        support::verdicts(&dream, " -> "),
        oracle,
        "a callee entered through the apply opcode must be counted and reported\
         \n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle_text}"
    );
}
