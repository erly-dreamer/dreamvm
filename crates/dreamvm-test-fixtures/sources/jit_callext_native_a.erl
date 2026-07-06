%% CROSS-MODULE native CallExt caller head -- the NATIVE cross-module workload.
%%
%% WHY THIS EXISTS: the JIT call-path perf harness needs a workload that
%% actually exercises the NATIVE cross-module CallExt lowering (P1/P2), not the
%% DEOPT path. `jit_callext_a:run/2` (the existing callext bench leg) is a
%% self-tail loop whose body makes a cross-module call_ext per iteration; a
%% recursion-mode body cannot coexist with a CallExt, so that leg stays on the
%% deopt path and the JIT/interp delta is flat. This module is the other shape:
%% an ACYCLIC head whose body makes several head-level cross-module CallExts to
%% a leaf callee. Acyclic + pure + module-agnostic -> the head native-lowers
%% every CallExt site (epoch-guarded native call to the callee's baked FuncId),
%% so the JIT/interp delta IS the native cross-module dispatch cost.
%%
%% `hot/1` makes K=4 cross-module CallExts to `jit_callext_b:add/2` per
%% invocation, chained so each callee result feeds the next. It is driven by
%% `jit_callext_native_drv:run/1` (a self-tail loop that calls this function
%% cross-module each iteration). The driver stays on the interpreter (its own
%% recursion-mode body cannot lower its CallExt into hot); each op_call_ext into
%% `hot/1` goes through `try_jit_ext_leaf`, so hot runs natively with its 4
%% native cross-module calls to b:add. The bench's A/B (interp-phase vs
%% jit-phase) isolates the per-hot-invocation native cross-module cost.
%%
%% Activation is pinned end-to-end by `crates/dreamvm/tests/jit_callext_reload.rs`
%% (asserts `ext_caller_lowerings() > 0` for the same head-level CallExt shape
%% under `--features unsafe-jit`).
-module(jit_callext_native_a).
-export([hot/1]).

%% hot(N) = add(add(add(add(N, 1), 2), 3), 4) = N + 10. Fixnum for moderate N.
hot(N) ->
    R1 = jit_callext_b:add(N, 1),
    R2 = jit_callext_b:add(R1, 2),
    R3 = jit_callext_b:add(R2, 3),
    jit_callext_b:add(R3, 4).
