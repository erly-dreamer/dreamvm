%% Gate-2 A0 dispatch-slot bench: the hot compiled CALLER head.
%%
%% The A0 measurement workload (retired Gate-2 JIT benchmark, historical doc in Git history): an ACYCLIC
%% head making K=4 chained cross-module calls into `jit_slot_callee:mix/2` --
%% a real, non-inlinable callee entered through its own native frame. As
%% selected today, each site lowers to a guard over the per-callsite export
%% inline cache (epoch-checked `ExportIC`): a warm site calls the resolved
%% native entry directly, an unresolved one falls back to the interpreter's
%% call path. (The retired A0 experiment additionally compared a baked
%% dispatch scheme selected by `DREAMVM_JIT_EXT_DISPATCH=baked`; no runtime
%% reads that variable anymore, and its slot-vs-baked interleaved A/B and
%% caller-stays-interpreted arms are history in Git.)
%%
%% hot(N) chains the callee's result through each following call so the four
%% boundaries cannot be reordered or elided. All values stay fixnum (the
%% callee masks to 14 bits).
-module(jit_slot_caller).
-export([hot/1]).

hot(N) ->
    R1 = jit_slot_callee:mix(N, 3),
    R2 = jit_slot_callee:mix(R1, 5),
    R3 = jit_slot_callee:mix(R2, 7),
    jit_slot_callee:mix(R3, 11).
