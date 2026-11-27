%% Gate-2 A0 dispatch-slot bench: the hot compiled CALLER head.
%%
%% The A0 measurement workload (retired Gate-2 JIT benchmark, historical doc in Git history): an ACYCLIC
%% head making K=4 chained cross-module calls into `jit_slot_callee:mix/2` --
%% a real, non-inlinable callee entered through its own native frame. Under
%% the A0 slot scheme each site lowers to an epoch guard + a dispatch-slot
%% entry load + `call_indirect`; under the pre-A0 baked scheme
%% (`DREAMVM_JIT_EXT_DISPATCH=baked`) each site is an epoch guard + a direct
%% call to the callee's baked FuncId. The same fixture therefore carries the
%% slot-vs-baked interleaved A/B, and its interp phase is the
%% caller-stays-interpreted baseline (what the pre-A0 scheme produces whenever
%% the callee cannot lower -- the "whole-region deoptimization at the call
%% site" comparison arm).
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
