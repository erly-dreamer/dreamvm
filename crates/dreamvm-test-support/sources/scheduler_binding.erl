%% Binding processes to schedulers: `process_flag(scheduler, N)`,
%% `spawn_opt(..., [{scheduler, N}])` and `spawn_request`, with signals sent
%% while a process moves. `probe/0` runs with four schedulers online and
%% `requests_and_offline/0` with two; each returns `{Key, Value}` pairs whose
%% values the pinned OTP determines.
-module(scheduler_binding).
-export([probe/0, requests_and_offline/0]).

probe() ->
    [{bind_from_unbound, bind_and_report(2)},
     {rebind, bind_and_report(3)},
     {rebind_same, bind_and_report(3)},
     {bind_first, bind_and_report(1)},
     {unbind, process_flag(scheduler, 0)},
     {unbind_again, process_flag(scheduler, 0)},
     {flag_badargs, [catch_badarg(fun() -> process_flag(scheduler, N) end)
                     || N <- [-1, 5, foo, 1.0]]},
     {spawn_opt_bound, [spawned_on(N) || N <- [1, 2, 3, 4]]},
     {spawn_opt_unbound, spawned_binding(0)},
     {spawn_opt_badargs, [catch_badarg(fun() -> spawn_opt(fun() -> ok end, [{scheduler, N}]) end)
                          || N <- [-1, 5, foo]]},
     {ordered_across_moves, ordered_across_moves(3000)},
     {signals_follow_moves, signals_follow_moves()}].

%% The previous binding, then the scheduler the caller runs on once bound.
bind_and_report(N) ->
    Old = process_flag(scheduler, N),
    {Old, erlang:system_info(scheduler_id)}.

catch_badarg(F) ->
    try F() of
        _ -> no_error
    catch
        error:badarg -> badarg
    end.

%% A child spawned bound to `N`: the scheduler it starts on and its binding.
spawned_on(N) ->
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() ->
                                   Parent ! {self(), erlang:system_info(scheduler_id),
                                             process_flag(scheduler, N)}
                           end,
                           [monitor, {scheduler, N}]),
    receive
        {Pid, Sched, Binding} ->
            receive {'DOWN', Ref, process, Pid, normal} -> ok end,
            {N, Sched, Binding}
    end.

spawned_binding(N) ->
    Parent = self(),
    Pid = spawn_opt(fun() -> Parent ! {self(), process_flag(scheduler, 0)} end,
                    [{scheduler, N}]),
    receive {Pid, Binding} -> Binding end.

%% A sender on another scheduler streams `Count` messages, then exits, while
%% the receiver moves between all four schedulers every 100 messages. Every
%% message arrives once and in order, and the sender's `DOWN` after the last.
ordered_across_moves(Count) ->
    Self = self(),
    Receiver = spawn_opt(fun() -> receive_moving(Self, Count) end, [{scheduler, 1}]),
    Sender = spawn_opt(fun() ->
                               receive go -> ok end,
                               [Receiver ! {n, I} || I <- lists:seq(1, Count)],
                               exit(done)
                       end,
                       [{scheduler, 2}]),
    Receiver ! {sender, Sender},
    receive {Receiver, Result} -> Result end.

receive_moving(Parent, Count) ->
    Sender = receive {sender, S} -> S end,
    Ref = monitor(process, Sender),
    Sender ! go,
    Got = collect(Count, 1, []),
    Down = receive
               Last -> Last
           end,
    Parent ! {self(), {Got =:= lists:seq(1, Count),
                       Down =:= {'DOWN', Ref, process, Sender, done},
                       erlang:system_info(scheduler_id)}}.

collect(0, _Move, Acc) ->
    lists:reverse(Acc);
collect(Left, Move, Acc) ->
    Next = case length(Acc) rem 100 of
               0 when Acc =/= [] ->
                   process_flag(scheduler, Move rem 4 + 1),
                   Move + 1;
               _ ->
                   Move
           end,
    receive
        {n, I} -> collect(Left - 1, Next, [I | Acc]);
        Other -> collect(Left - 1, Next, [{unexpected, Other} | Acc])
    end.

%% Signals addressed to a process before it moves reach it after the move:
%% a registered name, an alias, a timer, a monitor's `DOWN`, a link's
%% `EXIT`, and `is_process_alive/1` from another scheduler.
signals_follow_moves() ->
    Parent = self(),
    Mover = spawn_opt(fun() -> mover(Parent) end, [{scheduler, 1}]),
    {Alias, Ref} = receive {Mover, ready, A} -> {A, monitor(process, Mover)} end,
    true = is_process_alive(Mover),
    Mover ! move,
    receive {Mover, moved, Sched} -> ok end,
    Alias ! via_alias,
    scheduler_binding_mover ! via_name,
    Alive = is_process_alive(Mover),
    Mover ! report,
    Report = receive {Mover, report, R} -> R end,
    exit(Mover, stop),
    Down = receive {'DOWN', Ref, process, Mover, Reason} -> Reason end,
    {Sched, Alive, Report, Down}.

mover(Parent) ->
    register(scheduler_binding_mover, self()),
    Alias = alias(),
    erlang:send_after(50, self(), timer),
    Parent ! {self(), ready, Alias},
    receive move -> ok end,
    process_flag(scheduler, 4),
    Parent ! {self(), moved, erlang:system_info(scheduler_id)},
    Got = [receive M -> M end || M <- [via_alias, via_name, timer]],
    receive report -> ok end,
    Parent ! {self(), report, Got},
    receive after infinity -> ok end.

%% `spawn_request` with `{scheduler, N}`, its asynchronous `badopt` replies in
%% each reply mode, and a bound child that does not run while its scheduler is
%% offline.
requests_and_offline() ->
    Self = self(),
    Ref = spawn_request(fun() -> report(Self) end, [{scheduler, 2}]),
    RequestBound = receive
                       {spawn_reply, Ref, ok, P} -> Res = entered(P), P ! stop, Res
                   after 2000 -> timeout
                   end,
    RequestBad = [begin
                      R = spawn_request(fun() -> ok end, [{scheduler, V}]),
                      receive {spawn_reply, R, K, X} -> {K, X} after 1000 -> timeout end
                  end || V <- [-1, 3, 1.0]],
    Mode = fun(Opts) ->
                   R = spawn_request(fun() -> ok end, Opts),
                   receive {T, R, K, X} -> {T, K, X} after 300 -> none end
           end,
    Modes = [Mode(O) || O <- [[{bogus, 1}, {reply, no}],
                              [{reply, success_only}, {bogus, 1}],
                              [{reply_tag, t}, {bogus, 1}],
                              [{bogus, 1}, {reply_tag, t}],
                              [{reply, error_only}, {bogus, 1}]]],
    Offline = erlang:system_flag(schedulers_online, 1),
    Parked = spawn_opt(fun() -> report(Self) end, [{scheduler, 2}]),
    timer:sleep(200),
    ParkedReductions = process_info(Parked, reductions),
    ParkedEntered = receive {entered, Parked, _, _} -> ran after 0 -> waiting end,
    Online = erlang:system_flag(schedulers_online, 2),
    Resumed = entered(Parked),
    Parked ! stop,
    [{request_bound, RequestBound},
     {request_bad, RequestBad},
     {badopt_reply_modes, Modes},
     {offline, Offline},
     {parked_reductions, ParkedReductions},
     {parked_entered, ParkedEntered},
     {online, Online},
     {resumed, Resumed}].

report(Parent) ->
    Parent ! {entered, self(), erlang:system_info(scheduler_id), process_flag(scheduler, 0)},
    receive stop -> ok end.

entered(Pid) ->
    receive {entered, Pid, Home, Binding} -> {Home, Binding}
    after 2000 -> timeout
    end.
