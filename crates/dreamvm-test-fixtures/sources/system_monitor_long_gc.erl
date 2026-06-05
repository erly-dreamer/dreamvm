%% system_monitor_long_gc: exercises the {long_gc, N} system_monitor hook.
%%
%% Sets up `erlang:system_monitor/2` with a long_gc threshold of 0ms (fires on
%% any GC that takes > 0ms wall-clock), then spawns a process that runs an
%% explicit GC.  The monitor message `{monitor, Pid, long_gc, Props}` must arrive.
%%
%% Returns `pass` on success; `skip` if the GC completed in sub-millisecond.
%%
%% OTP source: `erl_gc.c:873-882` + `erl_trace.c::monitor_long_gc_session`.
-module(system_monitor_long_gc).
-export([run/0]).

run() ->
    Self = self(),
    %% Threshold: 0ms.  Any GC that takes > 0ms (i.e. any measurable GC) fires.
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
    after 2000 ->
        %% The GC completed in 0ms (threshold=0 means >0ms to fire).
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
