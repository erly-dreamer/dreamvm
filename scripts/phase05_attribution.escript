#!/usr/bin/env escript
%%! -noshell
%%
%% phase05_attribution.escript -- the Phase-0.5 aggregate-perf-gate attribution
%% shim (ADR 0019 / docs/process/backlog.md "## Phase 0.5").
%%
%% WHAT
%%   Snapshots the three portable in-VM counters BEFORE and AFTER a fixed
%%   sampling window, then prints the deltas as a single JSON line. Pure OTP --
%%   `erlang:statistics/1` and `erlang:system_flag/2` exist identically on DREAM
%%   and on C BEAM -- so the SAME shim runs on both legs of the rig and the
%%   numbers are directly comparable. This host has no `perf`/`flamegraph`
%%   (`PERF=1` is an opt-in OS-flamegraph confirmation only), so these in-VM
%%   counters ARE the attribution surface.
%%
%%   The three counters let the orchestrator attribute a class window to:
%%     - GC          -- `garbage_collection` (#collections, words reclaimed),
%%     - scheduler   -- `scheduler_wall_time` (busy vs total per scheduler),
%%     - dispatch    -- `reductions` (the reductions-residual: work the VM did
%%                      that is neither GC nor idle scheduler time),
%%     - mailbox     -- approximated from reductions/run-queue pressure; the
%%                      raw counters are emitted and the script does the split.
%%
%% HOW IT IS DRIVEN
%%   The rig runs this node-side against each LIVE node via the control plane it
%%   already has: `erl -noshell -eval` for the C BEAM leg, and for DREAM either
%%   the same `escript`/`-eval` path or an `erpc`/cluster RPC into the running
%%   daemon. Here the shim is self-contained: it flips scheduler_wall_time on,
%%   waits WINDOW_MS (covering the class's load window), and prints deltas.
%%   The script aligns the window with the ws-load-client run by starting this
%%   shim immediately before driving load and reading its line immediately
%%   after.
%%
%% USAGE
%%   escript scripts/phase05_attribution.escript <WINDOW_MS> [<LABEL>]
%%   erl -noshell -eval 'phase05_attribution:run("5000","mixed")' ...   % module form
%%
%% OUTPUT (one line, stdout)
%%   {"attr":true,"label":"mixed","window_ms":5000,
%%    "reductions":1234567,"gc_count":42,"gc_words":98765,
%%    "wall_total":160000000,"wall_active":42000000,"sched_util":0.262,
%%    "schedulers":4}
%%
%%   `sched_util` = sum(active)/sum(total) over schedulers in the window
%%   (0.0..1.0); `wall_*` are the summed per-scheduler busy/total units.

main(Args) ->
    {WindowMs, Label} =
        case Args of
            [W, L | _] -> {to_int(W), L};
            [W]        -> {to_int(W), "window"};
            []         -> {1000, "window"}
        end,
    run(WindowMs, Label).

run(WindowMs, Label) ->
    %% scheduler_wall_time is opt-in and must be enabled before the first
    %% sample; identical call shape on DREAM and C BEAM.
    _ = (try erlang:system_flag(scheduler_wall_time, true) catch _:_ -> false end),
    Before = snapshot(),
    timer:sleep(WindowMs),
    After = snapshot(),
    Delta = delta(Before, After),
    io:format("~s~n", [json_line(Label, WindowMs, Delta)]),
    %% Leave scheduler_wall_time as we found it is unnecessary for a transient
    %% measurement node; the node exits right after.
    ok.

%% --- counter snapshot ------------------------------------------------------

snapshot() ->
    Red =
        case stat(reductions) of
            {Total, _SinceLast} when is_integer(Total) -> Total;
            _ -> 0
        end,
    {GcCount, GcWords, _} =
        case stat(garbage_collection) of
            {C, W, X} -> {C, W, X};
            _ -> {0, 0, 0}
        end,
    Swt =
        case stat(scheduler_wall_time) of
            L when is_list(L) -> L;
            _ -> []
        end,
    {WallActive, WallTotal, NScheds} = sum_swt(Swt),
    #{reductions => Red,
      gc_count => GcCount,
      gc_words => GcWords,
      wall_active => WallActive,
      wall_total => WallTotal,
      schedulers => NScheds}.

%% scheduler_wall_time is a list of {SchedulerId, ActiveTime, TotalTime}.
sum_swt(L) ->
    lists:foldl(
      fun({_Id, Active, Total}, {AccA, AccT, AccN}) ->
              {AccA + Active, AccT + Total, AccN + 1};
         (_, Acc) ->
              Acc
      end,
      {0, 0, 0},
      L).

%% --- delta + render --------------------------------------------------------

delta(B, A) ->
    Active = mget(A, wall_active) - mget(B, wall_active),
    Total = mget(A, wall_total) - mget(B, wall_total),
    #{reductions => mget(A, reductions) - mget(B, reductions),
      gc_count => mget(A, gc_count) - mget(B, gc_count),
      gc_words => mget(A, gc_words) - mget(B, gc_words),
      wall_active => Active,
      wall_total => Total,
      %% schedulers is a count, not a cumulative counter -- take the AFTER view.
      schedulers => mget(A, schedulers)}.

json_line(Label, WindowMs, D) ->
    Active = mget(D, wall_active),
    Total = mget(D, wall_total),
    Util =
        case Total of
            0 -> 0.0;
            _ -> Active / Total
        end,
    SafeLabel = [C || C <- Label, C =/= $", C =/= $\\],
    lists:flatten(
      io_lib:format(
        "{\"attr\":true,\"label\":\"~s\",\"window_ms\":~w,"
        "\"reductions\":~w,\"gc_count\":~w,\"gc_words\":~w,"
        "\"wall_total\":~w,\"wall_active\":~w,\"sched_util\":~.4f,"
        "\"schedulers\":~w}",
        [SafeLabel, WindowMs,
         mget(D, reductions), mget(D, gc_count), mget(D, gc_words),
         Total, Active, Util, mget(D, schedulers)])).

%% --- tiny helpers ----------------------------------------------------------

%% erlang:statistics/1 is defined on both VMs; the try guards a VM that has not
%% yet implemented a given key rather than crashing the whole shim.
stat(Key) ->
    try erlang:statistics(Key) catch _:_ -> undefined end.

mget(M, K) -> maps:get(K, M, 0).

to_int(S) when is_integer(S) -> S;
to_int(S) ->
    case string:to_integer(S) of
        {I, _} when is_integer(I) -> I;
        _ -> 1000
    end.
