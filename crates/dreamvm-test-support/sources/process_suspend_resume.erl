%% `erlang:suspend_process/1,2`, `resume_process/1`, and `process_display/2`.
%%
%% OTP's authority is `erts_internal_suspend_process_2` and `resume_process_1`
%% in erts/emulator/beam/erl_process.c, `sync_suspend_reply` and
%% `erts_proc_sig_send_sync_suspend` in erl_proc_sig_queue.c,
%% `erts_pause_bif_timers` / `erts_resume_paused_bif_timers` in
%% erl_hl_timer.c, and `erts_internal_process_display_2` in erl_bif_info.c.
%% The suspend count is per (suspender, suspendee) pair; a suspended process
%% does not run, its `receive ... after` timer and its pid-addressed BIF
%% timers are paused, and both sides forget the hold when either exits.
%% Output is pid-free and printed by the program itself.
-module(process_suspend_resume).
-export([run/0]).

run() ->
    io:format("~0p~n", [[{counting, counting()},
                          {async, async()},
                          {dead, dead()},
                          {errors, errors()},
                          {timers, timers()},
                          {exits, exits()},
                          {display, display()}]]).

status(P) ->
    case process_info(P, status) of
        {status, S} -> S;
        undefined -> undefined
    end.

%% Polls until the target reaches Wanted, so the result does not depend on
%% when an asynchronous signal is handled.
await_status(_P, _Wanted, 0) -> status_timeout;
await_status(P, Wanted, N) ->
    case status(P) of
        Wanted -> Wanted;
        _ -> receive after 2 -> ok end, await_status(P, Wanted, N - 1)
    end.

echo() ->
    receive
        {ping, From} -> From ! pong, echo();
        stop -> ok
    end.

pinged(P) ->
    P ! {ping, self()},
    receive pong -> pong after 100 -> no_reply end.

counting() ->
    P = spawn(fun echo/0),
    S1 = erlang:suspend_process(P),
    S2 = erlang:suspend_process(P, [unless_suspending]),
    S3 = erlang:suspend_process(P, []),
    Held = {status(P), pinged(P)},
    R1 = erlang:resume_process(P),
    StillHeld = {status(P), pinged(P)},
    R2 = erlang:resume_process(P),
    Running = receive pong -> resumed_reply after 1000 -> no_reply end,
    Waiting = await_status(P, waiting, 500),
    R3 = try erlang:resume_process(P) catch error:E3 -> {error, E3} end,
    P ! stop,
    [S1, S2, S3, Held, R1, StillHeld, R2, Running, Waiting, R3].

async() ->
    P = spawn(fun echo/0),
    A1 = erlang:suspend_process(P, [{asynchronous, tag1}]),
    T1 = receive {tag1, X1} -> X1 after 1000 -> none end,
    A2 = erlang:suspend_process(P, [asynchronous]),
    A3 = erlang:suspend_process(P, [unless_suspending, {asynchronous, tag2}]),
    T2 = receive {tag2, X2} -> X2 after 1000 -> none end,
    true = erlang:resume_process(P),
    true = erlang:resume_process(P),
    A4 = erlang:suspend_process(P, [{asynchronous, tag3}]),
    true = erlang:resume_process(P),
    T3 = receive {tag3, X3} -> X3 after 1000 -> none end,
    Waiting = await_status(P, waiting, 500),
    P ! stop,
    [A1, T1, A2, A3, T2, A4, T3, Waiting].

dead() ->
    {P, M} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', M, process, P, _} -> ok end,
    D1 = try erlang:suspend_process(P) catch error:E1 -> {error, E1} end,
    D2 = erlang:suspend_process(P, [asynchronous]),
    D3 = erlang:suspend_process(P, [{asynchronous, dead_tag}]),
    T = receive {dead_tag, X} -> X after 1000 -> none end,
    D4 = try erlang:resume_process(P) catch error:E4 -> {error, E4} end,
    D5 = erts_internal:suspend_process(P, []),
    D6 = erts_internal:suspend_process(P, [asynchronous]),
    [D1, D2, D3, T, D4, D5, D6].

errors() ->
    E = fun(F) ->
            try F() of
                V -> {ok, V}
            catch
                C:R:St ->
                    [{erlang, Fn, Args, _} | _] = St,
                    {C, R, Fn, Args}
            end
        end,
    [E(fun() -> erlang:suspend_process(foo) end),
     E(fun() -> erlang:suspend_process(foo, bogus) end),
     E(fun() -> erlang:suspend_process(foo, [bogus]) end),
     E(fun() -> erlang:resume_process(foo) end),
     erts_internal:suspend_process(foo, []),
     erts_internal:suspend_process(self(), [bogus]),
     erts_internal:suspend_process(self(), []),
     element(1, E(fun() -> erlang:suspend_process(self()) end)),
     element(1, E(fun() -> erlang:resume_process(self()) end)),
     erts_internal:process_display(foo, backtrace),
     erts_internal:process_display(foo, other),
     E(fun() -> erlang:process_display(foo, backtrace) end),
     E(fun() -> erlang:process_display(foo, other) end)].

%% A receive timeout and a BIF timer created for a suspended pid both wait out
%% the suspension: neither fires while it is held. A BIF timer started while
%% the target is suspended is paused at once, so its reference reads `false`.
timers() ->
    Parent = self(),
    Q = spawn(fun() ->
                  receive after 60 -> Parent ! {q, timed_out} end,
                  receive m -> Parent ! {q, got_m} end
              end),
    true = erlang:suspend_process(Q),
    T = erlang:send_after(10, Q, m),
    ReadWhilePaused = erlang:read_timer(T),
    CancelWhilePaused = erlang:cancel_timer(T),
    Quiet = receive {q, _} = Early -> {fired_while_suspended, Early} after 150 -> quiet end,
    true = erlang:resume_process(Q),
    First = receive {q, F} -> F after 2000 -> none end,
    Second = receive {q, S} -> S after 2000 -> none end,
    [ReadWhilePaused, CancelWhilePaused, Quiet, First, Second].

%% A suspender's holds die with it; a suspendee's exit cancels them too.
exits() ->
    Parent = self(),
    Target = spawn(fun echo/0),
    {Suspender, SMon} =
        spawn_monitor(fun() ->
                          true = erlang:suspend_process(Target),
                          true = erlang:suspend_process(Target),
                          Parent ! held,
                          receive die -> exit(done) end
                      end),
    receive held -> ok end,
    HeldBySuspender = {status(Target), pinged(Target)},
    Suspender ! die,
    receive {'DOWN', SMon, process, Suspender, _} -> ok end,
    Released = receive pong -> released_reply after 1000 -> no_reply end,
    Target ! stop,
    {Gone, GMon} = spawn_monitor(fun echo/0),
    true = erlang:suspend_process(Gone),
    exit(Gone, kill),
    receive {'DOWN', GMon, process, Gone, Why} -> ok end,
    ResumeGone = try erlang:resume_process(Gone) catch error:E -> {error, E} end,
    [HeldBySuspender, Released, Why, ResumeGone].

display() ->
    P = spawn(fun echo/0),
    _ = pinged(P),
    OtherDisplayed = erlang:process_display(P, backtrace),
    SelfDisplayed = erlang:process_display(self(), backtrace),
    P ! stop,
    [OtherDisplayed, SelfDisplayed].
