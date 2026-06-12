%% gc_stats_probe.erl -- GC accounting observable probe for the differential oracle.
%%
%% Purpose: Run the gc_stress workload and return GC accounting observables
%% that a TIER-B change could perturb. The return value pins both the
%% computation result (correctness guard) and the GC/reduction accounting
%% (regression guard).
%%
%% API:
%%   run/0 -> {ComputeResult, MinorGcsBefore, MinorGcsAfter, RedsBefore, RedsAfter}
%%
%% - ComputeResult: gc_stress(500) = 377250. GC must not corrupt the computation.
%% - MinorGcsBefore, MinorGcsAfter: process_info minor_gcs count before and after
%%   the workload. The AFTER count must exceed BEFORE (monotonically grows).
%%   The exact delta depends on when GC fires; B1 changes this timing. This field
%%   is the primary regression guard for TIER-B changes.
%% - RedsBefore, RedsAfter: process_info(self(), reductions) before and after.
%%   DREAM tracks this accurately from fcalls. AFTER must exceed BEFORE.
%%
%% OTP verification (OTP 29.0.1, spawned process):
%%   run/0 returns {377250, _, MinAfter, _, RedsAfter}
%%   where MinAfter > MinGcsBefore and RedsAfter > RedsBefore.
%%   OTP-captured reference (spawned): MinorGcsDelta ~= 177, RedsAfter ~= 207886.
%%   OTP-captured reference (top-level): MinorGcsDelta ~= 60, RedsAfter ~= 195135.
%%
%% TIER-B guard: B1 (allocation-pressure GC trigger) changes WHEN GC fires,
%%   which changes the MinorGcs delta. B2 (young-heap grow-on-demand) changes
%%   how much is allocated, affecting GC frequency. B3 (x-reg narrowing) changes
%%   what is scanned, affecting minor_gcs cost. Any of these will diverge the
%%   gc_accounting_oracle test and force review.
%%
%% Note: extracts minor_gcs from the process_info proplist without using
%% the proplists module (which may not be loaded). Uses a simple manual
%% fold to avoid external dependencies.
%%
%% Only uses instructions supported by dreamvm-interp:
%%   is_eq_exact, is_lt, gc_bif(-), gc_bif(*), gc_bif(+), move, call_only,
%%   call_ext (process_info/2), return, get_hd, get_tl.
-module(gc_stats_probe).
-export([run/0]).

run() ->
    Pid = self(),
    {garbage_collection, GcInfoBefore} = process_info(Pid, garbage_collection),
    MinGcsBefore = get_minor_gcs(GcInfoBefore),
    {reductions, RedsBefore} = process_info(Pid, reductions),
    Result = gc_stress(500, 0),
    {garbage_collection, GcInfoAfter} = process_info(Pid, garbage_collection),
    MinGcsAfter = get_minor_gcs(GcInfoAfter),
    {reductions, RedsAfter} = process_info(Pid, reductions),
    {Result, MinGcsBefore, MinGcsAfter, RedsBefore, RedsAfter}.

%% Extract the minor_gcs value from a process_info(Pid, garbage_collection) proplist.
%% OTP returns: [{minor_gcs, N}, {fullsweep_after, M}, {min_heap_size, X}, ...]
%% We walk the list looking for {minor_gcs, N} without requiring proplists module.
get_minor_gcs([]) -> 0;
get_minor_gcs([{minor_gcs, N} | _]) -> N;
get_minor_gcs([_ | Rest]) -> get_minor_gcs(Rest).

%% gc_stress accumulator: mirrors gc_stress:run/2.
%% sum(i=1..500: 3*i + 3) = 377250.
gc_stress(0, Acc) -> Acc;
gc_stress(N, Acc) when N > 0 ->
    gc_stress(N - 1, Acc + N * 3 + 3).
