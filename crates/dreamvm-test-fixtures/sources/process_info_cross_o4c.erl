%% process_info_cross_o4c: cross-process `process_info/2` snapshot oracle for the
%% O4c key set (observability O4c, ADR 0016 /
%% docs/design/observability-o4-introspection.md).
%%
%% O4c routes three keys through the O4a introspection-signal substrate:
%%   - current_function       -> {current_function, {M, F, A}}
%%   - current_location       -> {current_location, {M, F, A, Loc}}
%%   - garbage_collection_info -> {garbage_collection_info, [{K, V} x 11]}
%%
%% Process A spawns worker B. B descends into a known NON-TAIL call chain
%% (worker -> middle -> inner) and parks in a `receive` at the innermost frame,
%% so its current_function / current_location resolve to the innermost MFA and
%% its stack/heap are stable for the GC snapshot. While B is parked, A
%% introspects it for the three O4c keys.
%%
%% Each value lives in B's layer-7 ProcessImpl (the live ip + call_stack for
%% function/location) or needs a consistent point-in-time view spanning the
%% layer-6 heap and the layer-7 y_top (garbage_collection_info's stack_size
%% element), so DREAM serves them via the snapshot: B serves at its next slot
%% via the shared process_info_self_exec_state builder, A traps and resumes.
%%
%% A self-introspection probe for garbage_collection_info rides the SAME builder
%% through the self-intercept path (one builder, two entry points), proving the
%% self route gathers the heap snapshot too.
%%
%% run/0 returns {ok, B, Proplist}. The oracle pins the term shapes per the O4
%% design's section-7/8 normalisation: the function/location MFA is exact (a
%% BEAM-semantic value); the garbage_collection_info proplist pins the 11 KEYS +
%% fixed ORDER + integer types, not the allocator-dependent byte counts.
-module(process_info_cross_o4c).
-export([run/0, worker/1]).

worker(Parent) ->
    middle(Parent).

middle(Parent) ->
    inner(Parent).

inner(Parent) ->
    Parent ! {ready, self()},
    receive
        stop -> done
    end.

run() ->
    Parent = self(),
    B = spawn(?MODULE, worker, [Parent]),
    %% Synchronise: B signals readiness once it is parked in the innermost
    %% receive. After this, B's ip / call_stack / heap are stable.
    receive
        {ready, B} -> ok
    end,
    CurrentFunction = process_info(B, current_function),
    CurrentLocation = process_info(B, current_location),
    GcInfo          = process_info(B, garbage_collection_info),
    %% Self-introspection rides the SAME builder via the self-intercept; proves
    %% the self route gathers the layer-6 heap snapshot for garbage_collection_info.
    SelfGcInfo = process_info(self(), garbage_collection_info),
    B ! stop,
    {ok, B,
     [{current_function, CurrentFunction},
      {current_location, CurrentLocation},
      {garbage_collection_info, GcInfo},
      {self_gc_info, SelfGcInfo}]}.
