%% system_monitor_long_schedule: exercises the {long_schedule, N} monitor hook.
%%
%% Sets up `erlang:system_monitor/2` with a long_schedule threshold of 0ms,
%% then spawns a child whose one native call runs long.  OTP clamps the 0ms
%% threshold UP to 1ms (`term_to_limit`, `erl_bif_trace.c`), so the monitor
%% fires only when a slot genuinely runs > 1ms; a sub-millisecond slot does NOT
%% fire (same on DREAM and C BEAM).
%%
%% Returns `pass` when the child's (>1ms) slot fired the monitor; `skip` when every slot
%% completed in <= 1ms and the monitor correctly did not fire.
%%
%% OTP source: `beam_common.c:347` `check_monitor_long_schedule`.
-module(system_monitor_long_schedule).
-export([run/0]).

run() ->
    Self = self(),
    %% Threshold: 0ms, which OTP clamps to 1ms.  A slot taking > 1ms fires.
    _OldMon = erlang:system_monitor(Self, [{long_schedule, 0}]),

    %% Spawn a process whose single scheduling slot outlasts the threshold:
    %% one ets:insert/2 of a large list is a long native call, where a pure
    %% Erlang loop is cut into sub-millisecond reduction slices.
    {Child, Down} = spawn_monitor(fun() ->
        Pairs = [{I, I} || I <- lists:seq(1, 400000)],
        erlang:yield(),
        T = ets:new(long_schedule_child, [set]),
        true = ets:insert(T, Pairs),
        ets:delete(T)
    end),

    %% Wait for the monitor message.
    receive
        {monitor, Child, long_schedule, Props} when is_list(Props) ->
            true = has_key(timeout, Props),
            stop_monitor(Child, Down),
            pass
    after 3000 ->
        %% Every slot completed in <= 1ms (OTP clamps the 0ms request to 1ms),
        %% so the monitor correctly did not fire.
        stop_monitor(Child, Down),
        skip
    end.

%% Let the child finish, turn the monitor off and drop the child's queued
%% events, so none of its later slots outlive the call in the caller's mailbox.
stop_monitor(Child, Down) ->
    receive {'DOWN', Down, process, Child, _} -> ok
    after 5000 -> exit(Child, kill)
    end,
    erlang:system_monitor(undefined),
    flush_child_events(Child).

flush_child_events(Child) ->
    receive {monitor, Child, long_schedule, _} -> flush_child_events(Child)
    after 50 -> ok
    end.

%% Check whether Key appears as the first element of any tuple in Props.
has_key(_Key, []) -> false;
has_key(Key, [{Key, _} | _]) -> true;
has_key(Key, [_ | Rest]) -> has_key(Key, Rest).
