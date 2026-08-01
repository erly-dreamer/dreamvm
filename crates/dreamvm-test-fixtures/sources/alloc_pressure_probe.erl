%% alloc_pressure_probe.erl -- K3 allocation-pressure GC trigger probe.
%%
%% Purpose: build a large list within a single burst of execution (a
%% tail-recursive cons loop, no yielding BIF calls between cells) so the
%% process's young generation would grow unbounded mid-slot without the
%% allocation-pressure trigger.  run/0 returns process-local minor_gcs cadence
%% diagnostics plus the list length.  aot_run/0 returns only the stable list
%% length for generated-release differential coverage; VM GC accounting proves
%% independently that DREAM completed a collection during that run.
%%
%% C BEAM runs `erts_garbage_collect` from the `test_heap`/`HAlloc` overflow
%% path whenever a heap allocation would exceed the young generation, not only
%% at the reduction-yield point (`erl_gc.c::erts_garbage_collect`, driven by
%% `beam_common.c`'s heap-need check).  DREAM's analogue arms a per-slot soft
%% cap at `young_limit` and forces an early yield -> slot-boundary GC once
%% in-slot cons allocation reaches it.  This probe makes that observable: a
%% 20000-cell list far exceeds the 233-word young default, so the build MUST
%% span several mid-build collections.
%%
%% API:
%%   run/0 -> {MinorGcsBefore, MinorGcsAfter, ListLen}
%%   aot_run/0 -> ListLen
%%
%% Only uses instructions supported by dreamvm-interp:
%%   is_eq_exact, is_lt, gc_bif(-), put_list (cons), move, call_only, call_ext
%%   (process_info/2, length/1), return, get_hd, get_tl.
-module(alloc_pressure_probe).
-export([run/0, aot_run/0]).

run() ->
    Pid = self(),
    {garbage_collection, GcInfoBefore} = process_info(Pid, garbage_collection),
    MinGcsBefore = get_minor_gcs(GcInfoBefore),
    %% Build a large list in one tail-recursive burst.  Each step conses one
    %% cell onto the accumulator -- pure young-generation allocation with no
    %% yielding BIF between cells.
    List = build(20000, []),
    {garbage_collection, GcInfoAfter} = process_info(Pid, garbage_collection),
    MinGcsAfter = get_minor_gcs(GcInfoAfter),
    {MinGcsBefore, MinGcsAfter, length(List)}.

%% Generated-release proof entry.  OTP's process-local minor_gcs values vary
%% with launch context, while the complete live-list result is stable.
aot_run() ->
    length(build(20000, [])).

%% build(N, Acc) -> list()
%% Prepend N..1 onto Acc, one cons per step.
build(0, Acc) -> Acc;
build(N, Acc) when N > 0 ->
    build(N - 1, [N | Acc]).

%% Extract minor_gcs from a process_info(Pid, garbage_collection) proplist
%% without requiring the proplists module.
get_minor_gcs([]) -> 0;
get_minor_gcs([{minor_gcs, N} | _]) -> N;
get_minor_gcs([_ | Rest]) -> get_minor_gcs(Rest).
