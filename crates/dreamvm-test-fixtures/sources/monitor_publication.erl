%% The local MONITOR request remains pending until a real publication trigger.
%% OTP authority: erl_proc_sig_queue.c::proc_queue_signal and
%% erts_proc_sig_send_pending; erl_message.c::prepend_pending_sig.
-module(monitor_publication).
-export([run/0]).

run() ->
    Dead = dead(),
    OtherDead = dead(),
    Cases = [fun() -> zero(Dead) end,
             fun() -> self_message(Dead) end,
             fun() -> dead_message(Dead) end,
             fun() -> second_monitor(Dead, OtherDead) end,
             fun() -> signal_flush(Dead) end,
             fun() -> cancel(Dead) end,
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

second_monitor(Dead, OtherDead) ->
    First = monitor(process, Dead),
    Second = monitor(process, OtherDead),
    {messages, Messages} = process_info(self(), messages),
    {monitors, Mons} = process_info(self(), monitors),
    erlang:yield(),
    {second_monitor, Messages =:= [{'DOWN', First, process, Dead, noproc}],
     Mons =:= [{process, OtherDead}], down(First, Dead), down(Second, OtherDead)}.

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

unresolved() ->
    Ref = monitor(process, monitor_publication_missing_name),
    Object = {monitor_publication_missing_name, node()},
    {unresolved, down(Ref, Object)}.

live_message() ->
    Peer = spawn(fun() ->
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
    Peer = spawn(fun() -> receive stop -> ok end end),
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
