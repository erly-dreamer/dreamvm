%% BIF timers (`erlang:send_after/3,4`, `erlang:start_timer/3,4`) addressed to
%% a local pid live and die with that process: its exit cancels them, and one
%% created for a pid that is already dead is never armed. A timer addressed to
%% a registered name resolves the name only when it fires, so it survives the
%% exit of the process that held the name. `probe/0` returns `{Key, Value}`
%% pairs whose values the pinned OTP determines; remaining times are reduced to
%% `armed` because their exact value depends on timing.
-module(bif_timer_dest_exit).
-export([probe/0]).

-define(LONG, 60000).

probe() ->
    [{killed, after_exit(fun(P) -> exit(P, kill) end)},
     {normal_exit, after_exit(fun(P) -> P ! stop end)},
     {exit_signal, after_exit(fun(P) -> exit(P, shutdown) end)},
     {crashed, after_exit(fun(P) -> P ! crash end)},
     {absolute_time, absolute_time()},
     {already_dead, already_dead()},
     {self_targeted, self_targeted()},
     {owner_exit_keeps_timer, owner_exit_keeps_timer()},
     {suspended_dest_killed, suspended_dest_killed()},
     {registered_name, registered_name()},
     {remote_pid, remote_pid()}].

%% A send_after and a start_timer to a process, then `Stop(P)` and its `DOWN`.
after_exit(Stop) ->
    P = spawn(fun waiter/0),
    T1 = erlang:send_after(?LONG, P, x),
    T2 = erlang:start_timer(?LONG, P, y),
    Before = {state(T1), state(T2)},
    R = monitor(process, P),
    Stop(P),
    receive {'DOWN', R, process, P, _} -> ok end,
    {Before, {erlang:read_timer(T1), erlang:read_timer(T2)},
     {erlang:cancel_timer(T1), erlang:cancel_timer(T2)}}.

waiter() ->
    receive
        stop -> ok;
        crash -> error(crash)
    end.

absolute_time() ->
    P = spawn(fun waiter/0),
    At = erlang:monotonic_time(millisecond) + ?LONG,
    T1 = erlang:send_after(At, P, x, [{abs, true}]),
    T2 = erlang:start_timer(At, P, y, [{abs, true}]),
    Before = {state(T1), state(T2)},
    R = monitor(process, P),
    exit(P, kill),
    receive {'DOWN', R, process, P, _} -> ok end,
    {Before, {erlang:read_timer(T1), erlang:read_timer(T2)}}.

already_dead() ->
    {P, R} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', R, process, P, _} -> ok end,
    T1 = erlang:send_after(?LONG, P, x),
    T2 = erlang:start_timer(?LONG, P, y),
    T3 = erlang:send_after(0, P, z),
    {is_reference(T1), is_reference(T2),
     [erlang:read_timer(T) || T <- [T1, T2, T3]],
     [erlang:cancel_timer(T) || T <- [T1, T2, T3]]}.

%% A process arms timers to itself, hands their references out, and exits.
self_targeted() ->
    Parent = self(),
    {P, R} = spawn_monitor(fun() ->
                                   Parent ! {self(), [erlang:send_after(?LONG, self(), x),
                                                      erlang:start_timer(?LONG, self(), y)]}
                           end),
    Ts = receive {P, Refs} -> Refs end,
    receive {'DOWN', R, process, P, _} -> ok end,
    [erlang:read_timer(T) || T <- Ts].

%% Only the destination's exit cancels a timer: the process that created it
%% may exit while the timer stays armed for its destination.
owner_exit_keeps_timer() ->
    Parent = self(),
    {P, R} = spawn_monitor(fun() ->
                                   Parent ! {self(), [erlang:send_after(?LONG, Parent, x),
                                                      erlang:start_timer(?LONG, Parent, y)]}
                           end),
    Ts = receive {P, Refs} -> Refs end,
    receive {'DOWN', R, process, P, _} -> ok end,
    Armed = [state(T) || T <- Ts],
    [erlang:cancel_timer(T) || T <- Ts],
    Armed.

%% Timers to a suspended process are paused; its exit discards them too.
suspended_dest_killed() ->
    P = spawn(fun waiter/0),
    T1 = erlang:send_after(?LONG, P, x),
    erlang:suspend_process(P),
    T2 = erlang:start_timer(?LONG, P, y),
    R = monitor(process, P),
    exit(P, kill),
    receive {'DOWN', R, process, P, _} -> ok end,
    {erlang:read_timer(T1), erlang:read_timer(T2)}.

%% A name is resolved when the timer fires: the first holder's exit leaves the
%% timer armed, and the next process registered under the name receives it.
registered_name() ->
    Parent = self(),
    P1 = spawn(fun waiter/0),
    true = register(bif_timer_dest, P1),
    Long = erlang:send_after(?LONG, bif_timer_dest, x),
    Short = erlang:start_timer(200, bif_timer_dest, hello),
    R = monitor(process, P1),
    exit(P1, kill),
    receive {'DOWN', R, process, P1, _} -> ok end,
    After = {state(Long), state(Short)},
    P2 = spawn(fun() ->
                       receive Msg -> Parent ! {self(), Msg} end
               end),
    true = register(bif_timer_dest, P2),
    Got = receive
              {P2, {timeout, Short, hello}} -> fired;
              {P2, Other} -> {unexpected, Other}
          after 2000 -> missing
          end,
    erlang:cancel_timer(Long),
    {After, Got}.

remote_pid() ->
    Remote = binary_to_term(<<131, 88, 119, 10, "other@host", 1:32, 0:32, 1:32>>),
    [badarg(fun() -> erlang:send_after(10, Remote, x) end),
     badarg(fun() -> erlang:start_timer(10, Remote, x) end)].

badarg(F) ->
    try F() of
        Other -> {no_error, Other}
    catch
        error:badarg -> badarg
    end.

state(T) ->
    case erlang:read_timer(T) of
        false -> false;
        Ms when is_integer(Ms), Ms > 0 -> armed
    end.
