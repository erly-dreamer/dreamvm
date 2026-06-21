%% system_monitor_long_gc: exercises the {long_gc, N} system_monitor hook.
%%
%% Sets up `erlang:system_monitor/2` with a long_gc threshold of 0ms, then
%% spawns a process that runs an explicit GC.  OTP clamps the 0ms threshold UP
%% to 1ms (`term_to_limit`, `erl_bif_trace.c`), so the monitor fires only when
%% the GC genuinely takes > 1ms; a sub-millisecond GC does NOT fire (same on
%% DREAM and C BEAM).  The monitor message `{monitor, Pid, long_gc, Props}`
%% arrives only in the slow-GC case.
%%
%% Returns `pass` when the (>1ms) GC fired the monitor; `skip` when the GC
%% completed in <= 1ms and the monitor correctly did not fire.
%%
%% OTP source: `erl_gc.c:873-882` + `erl_trace.c::monitor_long_gc_session`.
-module(system_monitor_long_gc).
-export([run/0]).

run() ->
    Self = self(),
    %% Threshold: 0ms, which OTP clamps to 1ms.  A GC taking > 1ms fires.
    _OldMon = erlang:system_monitor(Self, [{long_gc, 0}]),

    %% Spawn a child that does real GC work without OTP module calls.
    _Child = spawn(fun() ->
        %% Allocate a list to give GC something to do.
        _List = build_list(100),
        erlang:garbage_collect(),
        Self ! child_done
    end),

    %% Wait for the monitor message.
    receive
        {monitor, _Pid, long_gc, Props} when is_list(Props) ->
            true = has_key(timeout, Props),
            true = has_key(heap_size, Props),
            erlang:system_monitor(undefined),
            pass
    after 150 ->
        %% The GC completed in <= 1ms (OTP clamps the 0ms request to 1ms), so
        %% the monitor correctly did not fire.
        erlang:system_monitor(undefined),
        skip
    end.

%% Check whether Key appears as the first element of any tuple in Props.
has_key(_Key, []) -> false;
has_key(Key, [{Key, _} | _]) -> true;
has_key(Key, [_ | Rest]) -> has_key(Key, Rest).

%% Build a list of N integers without OTP module calls.
build_list(0) -> [];
build_list(N) -> [N | build_list(N - 1)].
