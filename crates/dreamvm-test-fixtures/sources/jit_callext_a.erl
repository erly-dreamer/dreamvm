%% CROSS-MODULE call loop (the "A" / caller half) -- the S7 CallExt DEOPT leg.
%%
%% WHY THIS EXISTS: the JIT call-path perf harness `callext` leg needs a workload
%% whose hot loop crosses a MODULE boundary on every iteration, to isolate the
%% cost of `call_ext` / `call_ext_only` dispatch in the shape that CANNOT
%% native-lower. This `run/2` is a SELF-tail loop (`call_only` to self, the S3b
%% recursion-mode idiom) whose body makes one cross-module `call_ext` to
%% `jit_callext_b:add/2` per iteration. A recursion-mode body cannot coexist
%% with a `CallExt` (the cross-module lowering requires an acyclic head), so this
%% leg compiles nothing useful: each per-iteration `call_ext` unwinds to the
%% interpreter. The A/B quantifies WHERE this boundary sits today -- it is the
%% CONTROL shape for the loop-with-cross-module-call that stays on deopt.
%%
%% The NATIVE cross-module CallExt lowering (P1/P2, which DID land) is exercised
%% by the SEPARATE `callext_native` leg: `jit_callext_native_drv:run/1` driving
%% `jit_callext_native_a:hot/1` (an ACYCLIC head making K=4 head-level cross-
%% module CallExts). See those sources + `jit_callext_native_activation.rs`.
%%
%% `run/2` is the self-tail driver (`call_only` to self) making exactly ONE
%% cross-module CallExt to `jit_callext_b:add/2` per iteration. That isolates the
%% per-iteration cross-module dispatch cost on the deopt path.
%%
%% run(N, 0) = N * (N + 1) / 2  (sum 1..N). Fixnum for moderate N; a plain
%% integer result so `scripts/perf-throughput.sh` can compare it to OTP.
-module(jit_callext_a).
-export([run/2, entry/1]).

%% One ordinary local call admits run/2 before its first external call.
entry(Acc) -> run(1, Acc).

run(0, Acc) -> Acc;
run(N, Acc) when is_integer(N), N > 0 ->
    run(N - 1, jit_callext_b:add(Acc, N)).
