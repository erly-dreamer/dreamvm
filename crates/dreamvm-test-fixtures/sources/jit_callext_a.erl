%% CROSS-MODULE call loop (the "A" / caller half) -- the S7 CallExt workload.
%%
%% WHY THIS EXISTS: the JIT call-path perf harness needs a workload whose hot
%% loop crosses a MODULE boundary on every iteration, to isolate the cost of
%% `call_ext` / `call_ext_only` dispatch (S7). As of the harness's authoring
%% the JIT keeps cross-module CallExt on the DEOPT path (a hot-swap-correct
%% native cross-module call needs the code-reload invalidation substrate that
%% does not exist yet -- see docs/crates/dreamvm-jit-cranelift.md). So JIT-on,
%% this loop compiles the self-tail driver but each cross-module `add/2` call
%% unwinds to the interpreter. The A/B still quantifies WHERE the boundary sits
%% today; when S7 lands, the SAME bench reports the win with no change.
%%
%% `run/2` is a SELF-tail loop (`call_only` to self -- the native S3b idiom)
%% whose body makes exactly ONE cross-module CallExt to `jit_callext_b:add/2`
%% per iteration. That isolates the per-iteration cross-module dispatch cost.
%%
%% run(N, 0) = N * (N + 1) / 2  (sum 1..N). Fixnum for moderate N; a plain
%% integer result so `scripts/perf-throughput.sh` can compare it to OTP.
-module(jit_callext_a).
-export([run/2]).

run(0, Acc) -> Acc;
run(N, Acc) when is_integer(N), N > 0 ->
    run(N - 1, jit_callext_b:add(Acc, N)).
