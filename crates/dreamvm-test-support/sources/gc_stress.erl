%% gc_stress.erl -- GC-stress workload fixture.
%%
%% Purpose: allocate aggressively (integer arithmetic over 500 iterations)
%% so that the scheduler's slot-boundary GC trigger fires and exercises
%% ProcessHeap::gc_minor / gc_major with a non-trivial root set.  The
%% final return value (377250) is the canonical differential-oracle anchor
%% verified against OTP 28.3 via `cargo xtask gen-gc-oracle`.
%%
%% Workload: tail-recursive accumulator.  On each of the 500 iterations
%% N * 3 + 3 is added to Acc.  This produces three intermediate register
%% values per step: X0=N, X1=Acc, X2=N-1, X3=N*3, plus the addition
%% results.  All registers are pushed to ProcessHeap at slot start and
%% collected at slot end, making a meaningful root set for the GC to
%% evaluate.
%%
%% Only uses instructions supported by dreamvm-interp at v0.2:
%%   is_eq_exact, is_lt, gc_bif(-), gc_bif(*), gc_bif(+), move,
%%   call_only (tail call), return.
%%
%% OTP verification: run/2 call with N=500, Acc=0 returns 377250.
%%   sum(i=1..500: 3*i + 3) = 3*(500*501 div 2) + 3*500 = 375750 + 1500 = 377250.
-module(gc_stress).
-export([run/2]).

%% run(N, Acc) -> integer()
%%
%% Iterate N times; on each step add N * 3 + 3 to Acc.
%% Returns the accumulated total.
run(0, Acc) -> Acc;
run(N, Acc) when N > 0 ->
    run(N - 1, Acc + N * 3 + 3).
