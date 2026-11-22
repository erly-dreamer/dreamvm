//! Differential: `erlang:trace/3` on other processes is synchronous, DREAM vs
//! pinned OTP 29. OTP changes each tracee's flags under its lock (or with the
//! other schedulers blocked, for a bulk spec) before the call returns
//! (`erts_internal_trace_4`, erl_bif_trace.c), so whatever reaches a tracee after
//! the return is traced: a message from a third process, or the tracee's own
//! send. The caller signals the third process and the tracee through an
//! `atomics` flag rather than a message, which no signal ordering covers. A
//! suspended tracee, one exiting as it is traced, and two processes tracing each
//! other still answer.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_trace_sync).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

wait_flag(A) -> case atomics:get(A, 1) of 1 -> ok; _ -> wait_flag(A) end.

loop() -> receive {ping, F} -> F ! pong, loop(); _ -> loop() end.

flush() -> receive _ -> flush() after 0 -> ok end.

%% A third process sends to the tracee once the caller raises the flag.
third_party(Spec) ->
    Me = self(),
    A = atomics:new(1, []),
    P = spawn(fun loop/0),
    C = spawn(fun() -> wait_flag(A), P ! hello, Me ! sent end),
    timer:sleep(1),
    N = erlang:trace(Spec(P), true, ['receive']),
    atomics:put(A, 1, 1),
    receive sent -> ok end,
    P ! {ping, Me},
    receive pong -> ok end,
    Got = receive {trace, P, 'receive', hello} -> traced after 200 -> missed end,
    erlang:trace(all, false, [all]),
    [exit(X, kill) || X <- [P, C]],
    flush(),
    {Got, N > 0}.

%% The tracee itself, spinning on another scheduler, sends once the flag rises.
own_send() ->
    Me = self(),
    A = atomics:new(1, []),
    P = spawn(fun() -> wait_flag(A), Me ! hello, receive stop -> ok end end),
    timer:sleep(1),
    1 = erlang:trace(P, true, [send]),
    atomics:put(A, 1, 1),
    receive hello -> ok end,
    Got = receive {trace, P, send, hello, Me} -> traced after 200 -> missed end,
    erlang:trace(P, false, [all]),
    exit(P, kill),
    flush(),
    Got.

main() ->
    line("third_party_pid",
         lists:usort([third_party(fun(P) -> P end) || _ <- lists:seq(1, 100)])),
    line("third_party_existing",
         lists:usort([third_party(fun(_) -> existing_processes end) || _ <- lists:seq(1, 20)])),
    line("own_send", lists:usort([own_send() || _ <- lists:seq(1, 100)])),
    S = spawn(fun loop/0),
    erlang:suspend_process(S),
    line("suspended", erlang:trace(S, true, [send])),
    true = erlang:resume_process(S),
    exit(S, kill),
    Exiting = [begin
                   D = spawn(fun() -> ok end),
                   try erlang:trace(D, true, [send]) of N -> is_integer(N)
                   catch error:badarg -> true
                   end
               end || _ <- lists:seq(1, 200)],
    line("exiting", lists:usort(Exiting)),
    Me = self(),
    [X, Y] = [spawn(fun() ->
                        receive {peer, O} -> Me ! {self(), erlang:trace(O, true, [send])} end,
                        receive stop -> ok end
                    end) || _ <- [1, 2]],
    X ! {peer, Y},
    Y ! {peer, X},
    line("mutual", [receive {W, R} -> R end || W <- [X, Y]]),
    halt(0).
"#;

#[test]
fn trace_on_other_processes_is_synchronous_as_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-sync");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_trace_sync", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "trace sync",
        &otp_root,
        &code_dir,
        &[],
        "dream_trace_sync:main().",
        &[],
        6,
    );
}
