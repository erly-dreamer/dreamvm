%% system_monitor_large_heap: exercises the {large_heap, N} system_monitor hook.
%%
%% Sets up `erlang:system_monitor/2` with a small large_heap threshold (50 words),
%% then spawns a child process that builds a large list and calls garbage_collect/0.
%% The monitor message `{monitor, Pid, large_heap, Props}` must arrive.
%%
%% Returns `pass` on success.
%%
%% OTP source: `erl_gc.c:884-888` + `erl_trace.c::monitor_large_heap_session`.
-module(system_monitor_large_heap).
-export([run/0]).

run() ->
    Self = self(),
    %% Threshold: 50 words.  We will allocate a list of ~200 integers which
    %% takes >200 words on the heap (each cons cell = 2 words).
    Threshold = 50,
    _OldMon = erlang:system_monitor(Self, [{large_heap, Threshold}]),

    %% Spawn a child that grows its heap above the threshold, forces GC,
    %% then reports back.
    _Child = spawn(fun() ->
        %% Build a 200-element list without using any OTP module calls.
        _Big = build_list(200),
        %% Force GC at slot boundary.
        erlang:garbage_collect(),
        Self ! child_done
    end),

    %% Wait for the monitor message.
    receive
        {monitor, _Pid, large_heap, Props} when is_list(Props) ->
            true = has_key(heap_size, Props),
            true = has_key(old_heap_size, Props),
            erlang:system_monitor(undefined),
            pass
    after 2000 ->
        erlang:system_monitor(undefined),
        error(monitor_message_not_received)
    end.

%% Check whether Key appears as the first element of any tuple in Props.
has_key(_Key, []) -> false;
has_key(Key, [{Key, _} | _]) -> true;
has_key(Key, [_ | Rest]) -> has_key(Key, Rest).

%% Build a list of N integers without using lists:seq/2.
build_list(0) -> [];
build_list(N) -> [N | build_list(N - 1)].
