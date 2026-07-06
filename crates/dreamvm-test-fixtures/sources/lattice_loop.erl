%% lattice_loop.erl -- LATTICE-ACTIVE self-tail accumulator loop fixtures.
%%
%% Purpose: exercise the Tier-2 unboxed lattice on loops whose header test is
%% is_ge (NOT is_eq_exact), so the catch-all coherence flush does NOT fire every
%% iteration and the lattice carries raw i64 accumulators across the backedge.
%% The gc_stress fixture's run/2 has an is_eq_exact(N, 0) base-case test at its
%% loop header (from the run(0, Acc) -> Acc clause pattern) which triggers the
%% catch-all flush every iteration, leaving the lattice inert; this fixture
%% exists so the lattice path (and its overflow-deopt) is genuinely covered.
%%
%% run/2: same arithmetic workload as gc_stress:run/2 (4 fixnum-arith ops per
%% iteration: N-1, N*3, Acc+N*3, +3) so the benchmark is directly comparable.
%%
%% sum/3: constant-addend accumulator (Acc + Step, N times). Used by the
%% overflow-deopt and yield/resume-deopt tests: starting Acc near FIXNUM_MAX
%% and Step = FIXNUM_MAX overflows i64 in ~9 iterations (well inside the
%% reduction budget), exercising the lattice-active Add overflow deopt.
%%
%% Loop-header guard `when N >= 1` lowers to is_ge (term order == numeric
%% order for fixnums), which is in the lattice catch-all EXCLUSION set, so
%% the lattice PHI stays populated across iterations.
%%
%% OTP verification: run(500, 0) = 377250 (same closed form as gc_stress).
%%
%% Only uses instructions supported by dreamvm-jit-cranelift at Tier 2:
%%   is_ge, gc_bif(-), gc_bif(*), gc_bif(+), move, call_only (tail), return.
-module(lattice_loop).
-export([run/2, sum/3]).

%% run(N, Acc) -> integer()
%%
%% Iterate while N >= 1; on each step add N * 3 + 3 to Acc.
run(N, Acc) when N >= 1 ->
    run(N - 1, Acc + N * 3 + 3);
run(_N, Acc) ->
    Acc.

%% sum(N, Acc, Step) -> integer()
%%
%% Add Step to Acc, N times. Step is constant across iterations.
sum(N, Acc, Step) when N >= 1 ->
    sum(N - 1, Acc + Step, Step);
sum(_N, Acc, _Step) ->
    Acc.
