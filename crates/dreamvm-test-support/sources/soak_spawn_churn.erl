%% soak_spawn_churn.erl -- spawn/monitor/link churn soak fixture.
%%
%% PURPOSE
%%   Drive sustained spawn churn from a single coordinator and verify the
%%   churn-sensitive correctness invariants:
%%     * every spawned child runs to completion (no lost spawn),
%%     * every monitor delivers exactly one DOWN (no lost / duplicated DOWN),
%%     * the process table returns to baseline after each batch drains
%%       (no zombie / never-reaped processes),
%%     * the VM survives millions of short-lived processes without abort.
%%
%%   The external soak harness samples /proc/<pid>/status VmRSS while this
%%   runs; a leak shows as monotonic RSS growth across batches even though
%%   every batch fully drains back to the baseline process count.
%%
%% API (via `dream run`):
%%   soak_spawn_churn:run(Batches, PerBatch) -> {ok, TotalDowns, PcDrift}
%%     Spawn `PerBatch` monitored children per batch for `Batches` batches.
%%     Each child does a trivial bit of work then exits normal.  After each
%%     batch the coordinator collects exactly `PerBatch` DOWN messages before
%%     starting the next batch (bounded mailbox -- no unbounded growth).
%%     Returns the total DOWN count (must == Batches*PerBatch) and the
%%     process-count drift (process_count at end minus at start; must be 0
%%     once every batch has drained).
%%
%% Correctness anchor for the harness:
%%   TotalDowns == Batches * PerBatch  AND  PcDrift == 0.
-module(soak_spawn_churn).
-export([run/2, child/1]).

run(Batches, PerBatch) when Batches > 0, PerBatch > 0 ->
    PcStart = erlang:system_info(process_count),
    TotalDowns = batches(Batches, PerBatch, 0),
    %% Give any still-exiting children a brief moment, then read drift.  A
    %% process DOWN arriving now is a duplicate or stray terminal.
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            error({unexpected_down, Ref, Pid, Reason})
    after 50 -> ok
    end,
    PcEnd = erlang:system_info(process_count),
    {ok, TotalDowns, PcEnd - PcStart}.

batches(0, _PerBatch, Acc) ->
    Acc;
batches(B, PerBatch, Acc) when B > 0 ->
    Pending = spawn_batch(PerBatch, #{}),
    Got = collect_downs(Pending, 0),
    batches(B - 1, PerBatch, Acc + Got).

%% Spawn PerBatch monitored children.  Each child computes then exits normal,
%% which delivers a {'DOWN', Ref, process, Pid, normal} to the coordinator.
%% Uses the fun form `spawn_monitor/1` so the workload runs on the minimal
%% headless `dream run` path (no OTP stdlib auto-load needed).
spawn_batch(0, Pending) ->
    Pending;
spawn_batch(N, Pending) when N > 0 ->
    {Pid, Ref} = spawn_monitor(fun() -> child(N) end),
    spawn_batch(N - 1, Pending#{Ref => Pid}).

%% Block until every monitor in Pending (Ref => Pid) has delivered exactly one
%% DOWN naming its own child with reason normal.  A DOWN with another
%% reference, pid or reason is an error.  A missing DOWN would hang here (the
%% harness times the run, so a hang is itself a detected defect).
collect_downs(Pending, Got) when map_size(Pending) =:= 0 ->
    Got;
collect_downs(Pending, Got) ->
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            case Pending of
                #{Ref := Pid} when Reason =:= normal ->
                    collect_downs(maps:remove(Ref, Pending), Got + 1);
                _ ->
                    error({unexpected_down, Ref, Pid, Reason})
            end
    end.

%% Child body: a trivial bounded computation then normal exit.  The small
%% sum prevents the compiler from optimising the body to a bare return and
%% exercises a real (if tiny) heap allocation + GC-rootset per child.
child(N) ->
    _ = lists:sum(lists:seq(1, N rem 64 + 1)),
    ok.
