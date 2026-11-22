//! A collection right after `apply` or `call_fun` keeps the callee's arguments
//! and drops what only a stale register still holds, as OTP's does.
//!
//! OTP collects with the live count the heap test names (`allocate_heap` with
//! `Live` equal to the callee's arity here), so X registers at and above it are
//! not roots, while every Y slot of the remaining frames is (`erl_gc.c`
//! `garbage_collect` / `collect_live_heap_frags`). DREAM scans its whole live
//! register window unless the heap test clears the registers above `Live`
//! first, and it spreads `apply` and `call_fun` arguments and a closure's free
//! variables into that window. A register the window misses would leave a live
//! argument pointing at the old heap; a stale one the window keeps would retain
//! dead data.
//!
//! Each route calls `entry/6`, whose first instruction is a heap test for more
//! words than any heap this loop leaves free, so every call collects there. The
//! caller leaves a fresh 1000-byte refc binary in a register above the six
//! arguments (or, for `trimmed_y`, trims it out of its frame first). Inside the
//! callee, `process_info(self(), binary)` still lists that binary unless the
//! collection that just ran dropped it, and `check/7` matches every boxed
//! argument kind against what the caller passed. `live_y` is the control: it
//! holds the binary in a Y slot across the call, so it must stay listed.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

/// `entry/6` builds a tuple of this many elements before anything else.
const ENTRY_TUPLE: usize = 1500;

fn probe() -> String {
    let elems = vec!["A1, A2, A3, A4, A5, A6"; ENTRY_TUPLE / 6].join(", ");
    format!(
        r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
-export([worker/0, entry/6, closure/3]).

main(_) ->
    [io:format("~p|~w~n", [R, run(R)])
     || R <- [apply, apply3, apply2, call_fun, closure, trimmed_y, live_y]].

run(Route) ->
    P = spawn(?MODULE, worker, []),
    P ! {{go, Route, self()}},
    receive {{done, P, Res}} -> Res after 60000 -> timeout end.

worker() ->
    receive {{go, Route, From}} -> From ! {{done, self(), lists:usort(loop(Route, 100, []))}} end.

loop(_, 0, Acc) -> Acc;
loop(Route, N, Acc) ->
    Big = binary:copy(<<(N rem 256)>>, 1000),
    loop(Route, N - 1, [step(Route, args(N), Big) | Acc]).

%% A live argument of every boxed kind.
args(N) -> [{{N}}, [N, N], N bsl 70, float(N), <<N:64>>, #{{k => N}}].

step(apply, [A1, A2, A3, A4, A5, A6], Big) ->
    step_apply(?MODULE, entry, A1, A2, A3, A4, A5, A6, pad, Big);
step(apply3, Args, Big) -> step_apply3(?MODULE, entry, Args, p, p, p, p, Big);
step(apply2, Args, Big) -> step_apply2(fun ?MODULE:entry/6, Args, p, p, p, p, p, Big);
step(call_fun, [A1, A2, A3, A4, A5, A6], Big) ->
    step_fun(fun ?MODULE:entry/6, A1, A2, A3, A4, A5, A6, pad, Big);
step(closure, [A1, A2, A3, A4, A5, A6], _Big) -> step_closure(A1, A2, A3, A4, A5, A6);
step(trimmed_y, Args, Big) -> element(1, step_trim(Args, Big, byte_size(Big)));
step(live_y, Args, Big) -> element(1, step_live(Args, Big)).

%% `apply_last 6`: the arguments in X0-X5, Big untouched in X9.
step_apply(M, F, A1, A2, A3, A4, A5, A6, _Pad, _Big) -> M:F(A1, A2, A3, A4, A5, A6).
%% `erlang:apply/3` and `/2` spread the list into X0-X5; Big stays in X7.
step_apply3(M, F, Args, _, _, _, _, _Big) -> erlang:apply(M, F, Args).
step_apply2(Fun, Args, _, _, _, _, _, _Big) -> erlang:apply(Fun, Args).
%% `call_fun 6`: the arguments in X0-X5, the fun in X6, Big in X8.
step_fun(Fun, A1, A2, A3, A4, A5, A6, _Pad, _Big) -> Fun(A1, A2, A3, A4, A5, A6).
%% `call_fun2` with three arguments puts the three free variables in X3-X5.
step_closure(A1, A2, A3, A4, A5, A6) ->
    Fun = closure(A4, A5, A6),
    Fun(A1, A2, A3).
closure(A4, A5, A6) -> fun(B1, B2, B3) -> entry(B1, B2, B3, A4, A5, A6) end.
%% Big is used from a Y slot, then trimmed out of the frame before the call.
step_trim(Args, Big, Size) ->
    Kept = binary:first(Big) + Size,
    R = erlang:apply(?MODULE, entry, Args),
    {{R, Kept}}.
%% Big is used after the call, so its Y slot is a root during it.
step_live(Args, Big) ->
    R = erlang:apply(?MODULE, entry, Args),
    {{R, byte_size(Big)}}.

%% `allocate_heap` for the tuple with `Live` 6 is the first instruction.
entry(A1, A2, A3, A4, A5, A6) ->
    T = {{{elems}}},
    Visible = length(element(2, process_info(self(), binary))),
    {{check(A1, A2, A3, A4, A5, A6, element(1, A1)), element(tuple_size(T), T) =:= A6, Visible}}.

check({{N}}, [N, N], B, F, <<N:64>>, #{{k := N}}, N) when B =:= N bsl 70, F == N -> ok;
check(_, _, _, _, _, _, _) -> corrupt.
"#
    )
}

#[test]
fn a_collection_right_after_apply_or_call_fun_keeps_live_arguments_and_drops_stale_registers() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("gc-stale-register", ".escript", probe());
    let otp_out = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream_out = result_lines(&run_dream_escript(&otp, &script, &[]));

    // Every route answers one distinct callee result over its 100 calls.
    let dropped = "[{ok,true,0}]";
    let expected = [
        format!("apply|{dropped}"),
        format!("apply3|{dropped}"),
        format!("apply2|{dropped}"),
        format!("call_fun|{dropped}"),
        format!("closure|{dropped}"),
        format!("trimmed_y|{dropped}"),
        "live_y|[{ok,true,1}]".to_owned(),
    ];
    assert_eq!(
        otp_out, expected,
        "the pinned OTP must collect at the callee's entry, drop the stale binary and keep \
         the live one, otherwise the comparison is vacuous"
    );
    assert_eq!(dream_out, otp_out, "DREAM diverged from OTP");
}
