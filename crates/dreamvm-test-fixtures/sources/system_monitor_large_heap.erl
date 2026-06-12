%% system_monitor_large_heap: exercises the {large_heap, N} system_monitor hook.
%%
%% Sets up `erlang:system_monitor/2` with a large_heap threshold, then spawns a
%% child that builds many distinct heap-resident terms, KEEPS THEM LIVE across
%% an explicit `erlang:garbage_collect/0`, and uses them afterwards. Because the
%% terms are live at the collection point, the post-GC heap (`young + old`)
%% stays above the threshold and the monitor message
%% `{monitor, Pid, large_heap, Props}` fires.
%%
%% Regression note: this is the deferred-GC regression. `garbage_collect/0`
%% must collect SYNCHRONOUSLY with the caller's live frame as the root set
%% (OTP `bif.c::erts_garbage_collect(BIF_P, 0, NULL, 0)`). DREAM achieves this
%% by yielding the slot immediately after the BIF returns, so the slot-boundary
%% GC runs before the trailing `deallocate`/`return` drop the frame -- the live
%% terms survive and the heap stays large. If the GC were deferred until after
%% `deallocate` (the old bug), the frame would be torn down, every term reaped,
%% and the monitor would never fire.
%%
%% OTP semantics verified against 29.0.1: with the terms kept live across the
%% GC, `large_heap` fires; with them dead (e.g. `_Big` unused after the call),
%% it does not -- the hook reflects genuine retained-heap size, not allocation
%% history.
%%
%% OTP source: `erl_gc.c:884-888` + `erl_trace.c::monitor_large_heap_session`.
-module(system_monitor_large_heap).
-export([run/0]).

run() ->
    Self = self(),
    %% Threshold in DREAM heap-term units. The child keeps >threshold distinct
    %% terms live across the GC, so post-GC `young + old` exceeds it.
    Threshold = 20,
    _OldMon = erlang:system_monitor(Self, [{large_heap, Threshold}]),

    %% Spawn a child that allocates many distinct live terms, forces GC while
    %% they are still live, then consumes them (proving they survived).
    _Child = spawn(fun() ->
        %% A list of 60 distinct tagged tuples. Each element is a separate
        %% heap term; binding the whole list keeps them all reachable.
        Live = build_terms(60),
        %% Force GC at slot boundary -- the list is live (used below).
        erlang:garbage_collect(),
        %% Consume the live terms AFTER the GC so the compiler must keep them
        %% rooted across the garbage_collect/0 call.
        Sum = sum_tags(Live),
        Self ! {child_done, Sum}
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

%% Build a list of N distinct tagged tuples without using any OTP module calls.
build_terms(0) -> [];
build_terms(N) -> [{tag, N, [N, N]} | build_terms(N - 1)].

%% Sum the integer tag of every element -- forces the list to stay live.
sum_tags([]) -> 0;
sum_tags([{tag, N, _} | Rest]) -> N + sum_tags(Rest).
