-module(tprof_driver).
-export([run/0, run_with_words/0, go/1, alloc/1]).

%% Self-contained tprof differential driver.
%%
%% Drives the REAL OTP `tprof` unified profiler (lib/tools/src/tprof.erl, the
%% OTP 27+ replacement for cprof/eprof) on the DREAM interpreter, once for each
%% of the three profile types, over a deterministic, HEAP-ALLOCATING recursion.
%%
%% `tprof:profile(M, F, A, #{type => T, report => return})` returns
%% `{ReturnValue, {T, TraceInfo}}` where `TraceInfo` is a list of
%% `{Module, Fun, Arity, [{PidOrAll, Count, Measurement}]}` 4-tuples.
%%
%% For each type we reduce the TraceInfo to a stable, VM-comparable summary --
%% the per-MFA hit COUNT, sorted by {Fun, Arity}. The volatile per-call
%% MEASUREMENT (microseconds for call_time, words for call_memory) is dropped:
%% it is allocator/clock dependent and would differ between DREAM and C BEAM
%% even when both account it. The hit COUNT is deterministic for all three
%% types.
%%
%% The recursion ALLOCATES on the heap (`alloc/1` builds a tuple + a 3-list,
%% `go/1` conses) so that `call_memory` has non-zero per-MFA memory to account
%% on C BEAM -- otherwise an integer-only driver records zero words even on a
%% VM that fully supports call_memory, and the differential would be vacuous.
%%
%% Returned shape:
%%   {tprof,
%%     {call_count,  [{Fun, Arity, Count}]},
%%     {call_time,   [{Fun, Arity, Count}]},
%%     {call_memory, [{Fun, Arity, Count}]}}
%%
%% On C BEAM all three lists are populated identically (same call structure ->
%% same hit counts; call_memory's measurement is Words > 0 because alloc/1 and
%% go/1 allocate). The `call_memory` list is the load-bearing differential: it
%% is non-empty on C BEAM, but on a VM that does not account per-call heap
%% allocation it comes back EMPTY -- tprof's `combine_trace({call_memory, Mem})`
%% filters the per-pid list on `Words > 0` (lib/tools/src/tprof.erl), so a
%% zero-word entry is dropped even when the hit count is correct. (See the
%% tprof_differential_probe Rust test for the DREAM-side assertion + the scoped-
%% gap rationale.)
run() ->
    {Summary, _Words} = run_with_words(),
    Summary.

%% Preserve the original summary and expose the same run's raw memory totals.
%% This tuple/cons workload has exact OTP shallow word costs, without a second
%% profile run or including observer-side summary construction in its counters.
run_with_words() ->
    CC = profile(call_count),
    CT = profile(call_time),
    CM = profile(call_memory),
    Summary = {tprof,
               {call_count, summarize(CC)},
               {call_time, summarize(CT)},
               {call_memory, summarize(CM)}},
    Words = lists:sort(
              [{Fun, Arity, lists:sum([W || {_Who, _Count, W} <- Counters])}
               || {Mod, Fun, Arity, Counters} <- CM, Mod =:= ?MODULE]),
    {Summary, {call_memory_words, Words}}.

%% Run one profile of go/1 with the given type, restricted to THIS module's
%% pattern so the summary is stable across VMs (no stdlib funs leaking in).
profile(Type) ->
    {_Ret, {Type, TraceInfo}} =
        tprof:profile(?MODULE, go, [20],
                      #{type => Type,
                        pattern => [{?MODULE, '_', '_'}],
                        report => return}),
    TraceInfo.

%% Reduce a TraceInfo list to sorted {Fun, Arity, Count} triples for this
%% module, dropping the volatile measurement (time/memory) and the pid.
summarize(TraceInfo) ->
    Triples =
        [ {Fun, Arity, total_count(Counters)}
          || {Mod, Fun, Arity, Counters} <- TraceInfo, Mod =:= ?MODULE ],
    lists:sort(Triples).

%% Sum the call COUNT field across the per-pid (or {all,...}) counter tuples.
%% Counter tuples are {PidOrAll, Count, Measurement}.
total_count(Counters) ->
    lists:sum([ Count || {_Who, Count, _Measure} <- Counters ]).

go(0) -> [];
go(N) -> [alloc(N) | go(N - 1)].

%% Allocate on the heap: a 2-tuple wrapping a 3-element list.
alloc(N) -> {N, [N, N, N]}.
