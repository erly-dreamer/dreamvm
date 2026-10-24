%% The local MONITOR request remains pending until a real publication trigger.
%% OTP authority: erl_proc_sig_queue.c::proc_queue_signal and
%% erts_proc_sig_send_pending; erl_message.c::prepend_pending_sig.
-module(monitor_publication).
-export([run/0, unlink_order/1]).

run() ->
    Dead = dead(),
    OtherDead = dead(),
    Cases = [fun() -> zero(Dead) end,
             fun() -> self_message(Dead) end,
             fun() -> dead_message(Dead) end,
             fun() -> unlinked_does_not_flush(Dead) end,
             fun() -> second_monitor(Dead, OtherDead) end,
             fun() -> gc_service(Dead) end,
             fun() -> signal_flush(Dead) end,
             fun() -> cancel(Dead) end,
             fun() -> reduction_boundary(Dead) end,
             fun() -> allocation_reduction_boundary(Dead) end,
             fun() -> link_flush(Dead) end,
             fun() -> unresolved_does_not_flush(Dead) end,
             fun live_exit/0,
             fun self_monitor/0,
             fun caller_exit/0,
             fun unresolved/0,
             fun live_message/0,
             fun resolved_name/0,
             fun custom_options/0],
    verify([isolated(Case) || Case <- Cases]).

verify([]) -> ok;
verify([Result | Rest]) ->
    verify_tuple(Result, tuple_size(Result)),
    verify(Rest).

verify_tuple(_Result, 1) -> ok;
verify_tuple(Result, Index) ->
    case element(Index, Result) of
        true -> verify_tuple(Result, Index - 1);
        Other -> error({monitor_publication, Result, Index, Other})
    end.

dead() ->
    {Pid, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Pid, normal} -> Pid
    after 2000 -> error(dead_setup_timeout)
    end.

isolated(Fun) ->
    {Pid, Ref} = spawn_monitor(fun() ->
        erlang:yield(),
        exit({result, Fun()})
    end),
    receive {'DOWN', Ref, process, Pid, {result, Result}} -> Result;
            {'DOWN', Ref, process, Pid, Reason} -> error({case_failed, Reason})
    after 5000 -> error(case_timeout)
    end.

zero(Dead) ->
    Ref = monitor(process, Dead),
    Empty = receive {'DOWN', Ref, _, _, _} -> false after 0 -> true end,
    {monitors, Mons} = process_info(self(), monitors),
    erlang:yield(),
    Down = case Empty of true -> down(Ref, Dead); false -> false end,
    {zero, Empty, Mons =:= [{process, Dead}], Down}.

self_message(Dead) ->
    Ref = monitor(process, Dead),
    self() ! marker,
    {messages, Messages} = process_info(self(), messages),
    {monitors, Mons} = process_info(self(), monitors),
    receive marker -> ok after 0 -> error(missing_marker) end,
    erlang:yield(),
    {self_message, Messages =:= [marker], Mons =:= [{process, Dead}], down(Ref, Dead)}.

dead_message(Dead) ->
    Ref = monitor(process, Dead),
    Dead ! ignored,
    {messages, Messages} = process_info(self(), messages),
    erlang:yield(),
    {dead_message, Messages =:= [], down(Ref, Dead)}.

unlinked_does_not_flush(Dead) ->
    Ref = monitor(process, Dead),
    true = unlink(Dead),
    {messages, Messages} = process_info(self(), messages),
    {monitors, Mons} = process_info(self(), monitors),
    erlang:yield(),
    {unlinked_does_not_flush, Messages =:= [], Mons =:= [{process, Dead}],
     down(Ref, Dead)}.

%% The scheduler regression leaves Peer dormant and inspects its original
%% accepted arrivals. A later caller schedule-out cannot hide UNLINK preceding
%% MONITOR, unlike an eventual monitored_by query after receive.
unlink_order(Peer) ->
    true = link(Peer),
    monitor(process, Peer),
    true = unlink(Peer),
    ok.

second_monitor(Dead, OtherDead) ->
    First = monitor(process, Dead),
    Second = monitor(process, OtherDead),
    {messages, Messages} = process_info(self(), messages),
    {monitors, Mons} = process_info(self(), monitors),
    erlang:yield(),
    {second_monitor, Messages =:= [{'DOWN', First, process, Dead, noproc}],
     Mons =:= [{process, OtherDead}], down(First, Dead), down(Second, OtherDead)}.

gc_service(Dead) ->
    Ref = monitor(process, Dead),
    true = garbage_collect(),
    {messages, Messages} = process_info(self(), messages),
    {monitors, Mons} = process_info(self(), monitors),
    erlang:yield(),
    {gc_service, Messages =:= [], Mons =:= [{process, Dead}], down(Ref, Dead)}.

signal_flush(Dead) ->
    Ref = monitor(process, Dead),
    exit(Dead, normal),
    {messages, Messages} = process_info(self(), messages),
    {signal_flush, Messages =:= [{'DOWN', Ref, process, Dead, noproc}], down(Ref, Dead)}.

cancel(Dead) ->
    Ref = monitor(process, Dead),
    Active = demonitor(Ref, [info]),
    erlang:yield(),
    Empty = receive {'DOWN', Ref, _, _, _} -> false after 0 -> true end,
    {cancel, Active, Empty}.

reduction_boundary(Dead) ->
    Ref = monitor(process, Dead),
    spin(5000),
    %% Inspect before receiving: receive itself publishes a pending MONITOR,
    %% so eventual DOWN delivery alone cannot prove the budget boundary did.
    {messages, Messages} = process_info(self(), messages),
    {reduction_boundary, Messages =:= [{'DOWN', Ref, process, Dead, noproc}],
     down(Ref, Dead)}.

spin(0) -> ok;
spin(N) -> spin(N - 1).

%% Copying the original message for every self-inspection forces collection
%% and materialization Service. Those returns must consume the same logical
%% allowance until reduction exhaustion publishes the pending MONITOR.
allocation_reduction_boundary(Dead) ->
    Marker = make_ref(),
    self() ! {ordinary, Marker, lists:seq(1, 32)},
    Ref = monitor(process, Dead, [priority, {tag, Marker}]),
    Ready = poll_priority_monitor(Marker, Ref, 1000),
    First = receive
        {Marker, Ref, process, Dead, noproc} -> priority;
        {ordinary, Marker, _} -> ordinary
    after 0 -> missing end,
    {allocation_reduction_boundary, Ready, First =:= priority}.

poll_priority_monitor(_Marker, _Ref, 0) -> false;
poll_priority_monitor(Marker, Ref, Attempts) ->
    {messages, Messages} = process_info(self(), messages),
    case lists:any(fun
        ({Tag, Monitor, process, _, noproc}) -> Tag =:= Marker andalso Monitor =:= Ref;
        (_) -> false
    end, Messages) of
        true -> true;
        false -> poll_priority_monitor(Marker, Ref, Attempts - 1)
    end.


link_flush(Dead) ->
    process_flag(trap_exit, true),
    Ref = monitor(process, Dead),
    true = link(Dead),
    {messages, Messages} = process_info(self(), messages),
    {link_flush, Messages =:= [{'DOWN', Ref, process, Dead, noproc},
                              {'EXIT', Dead, noproc}]}.

unresolved_does_not_flush(Dead) ->
    Ref = monitor(process, Dead),
    NameRef = monitor(process, monitor_publication_missing_name),
    Object = {monitor_publication_missing_name, node()},
    {messages, Messages} = process_info(self(), messages),
    {monitors, Mons} = process_info(self(), monitors),
    NameDown = receive {'DOWN', NameRef, process, Object, noproc} -> true
               after 0 -> false end,
    erlang:yield(),
    {unresolved_does_not_flush, Messages =:= [], length(Mons) =:= 2,
     NameDown, down(Ref, Dead)}.

%% Pin peers to the other actual scheduler in the two-home differential.
peer(Fun) ->
    Home = erlang:system_info(schedulers_online),
    spawn_opt(fun() ->
        Home = erlang:system_info(scheduler_id),
        Fun()
    end, [{scheduler, Home}]).

live_exit() ->
    Peer = peer(fun() -> receive stop -> ok end end),
    Ref = monitor(process, Peer),
    exit(Peer, kill),
    receive {'DOWN', Ref, process, Peer, killed} -> {live_exit, true}
    after 2000 -> error(live_exit_timeout)
    end.

self_monitor() ->
    Ref = monitor(process, self()),
    {monitors, Mons} = process_info(self(), monitors),
    erlang:yield(),
    {self_monitor, Mons =:= [],
     receive {'DOWN', Ref, _, _, _} -> false after 0 -> true end}.

caller_exit() ->
    Peer = peer(fun() ->
        receive {inspect, Caller} ->
            {monitored_by, Observers} = process_info(self(), monitored_by),
            Caller ! {after_exit, Observers =:= []}
        after 2000 -> error(exit_peer_timeout)
        end
    end),
    {Caller, Ref} = spawn_monitor(fun() -> monitor(process, Peer), ok end),
    receive {'DOWN', Ref, process, Caller, normal} -> ok
    after 2000 -> error(caller_exit_timeout)
    end,
    Peer ! {inspect, self()},
    receive {after_exit, Empty} -> {caller_exit, Empty}
    after 2000 -> error(exit_observe_timeout)
    end.

unresolved() ->
    Ref = monitor(process, monitor_publication_missing_name),
    Object = {monitor_publication_missing_name, node()},
    {messages, Messages} = process_info(self(), messages),
    {monitors, Mons} = process_info(self(), monitors),
    Immediate = receive {'DOWN', Ref, process, Object, noproc} -> true
                after 0 -> false end,
    {unresolved, Messages =:= [], Mons =:= [{process, Object}], Immediate}.

live_message() ->
    Peer = peer(fun() ->
        receive {inspect, Caller} ->
            {monitored_by, Observers} = process_info(self(), monitored_by),
            Caller ! {observed, Observers =:= [Caller]}
        after 2000 -> error(peer_timeout)
        end
    end),
    Ref = monitor(process, Peer),
    Peer ! {inspect, self()},
    Observed = receive {observed, Value} -> Value after 2000 -> error(observe_timeout) end,
    receive {'DOWN', Ref, process, Peer, normal} -> {live_message, Observed}
    after 2000 -> error(live_down_timeout)
    end.

resolved_name() ->
    Peer = peer(fun() -> receive stop -> ok end end),
    true = register(monitor_publication_registered, Peer),
    Ref = monitor(process, monitor_publication_registered),
    {monitors, Mons} = process_info(self(), monitors),
    Peer ! stop,
    Object = {monitor_publication_registered, node()},
    receive {'DOWN', Ref, process, Object, normal} ->
        {resolved_name, Mons =:= [{process, Object}]}
    after 2000 -> error(name_down_timeout)
    end.

custom_options() ->
    Dead = dead(),
    Ref = monitor(process, Dead, [{tag, tagged}, {alias, demonitor}, priority]),
    self() ! marker,
    {messages, Messages} = process_info(self(), messages),
    erlang:yield(),
    Tagged = receive {tagged, Ref, process, Dead, noproc} -> true
             after 2000 -> error(tagged_down_timeout) end,
    Ref ! late,
    {custom_options, Messages =:= [marker], Tagged,
     receive late -> false after 0 -> true end}.

down(Ref, Object) ->
    receive {'DOWN', Ref, process, Object, noproc} -> true
    after 2000 -> error(down_timeout)
    end.
