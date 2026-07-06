%% CROSS-MODULE native CallExt driver loop -- drives `jit_callext_native_a:hot/1`.
%%
%% The driver half of the NATIVE cross-module CallExt bench workload (see
%% `jit_callext_native_a.erl` for the caller-head rationale). `run/1` is a
%% self-tail loop that makes one cross-module `call_ext` into
%% `jit_callext_native_a:hot/1` per iteration.
%%
%% The driver itself stays on the INTERPRETER even under `--features unsafe-jit`:
%% its body mixes a self-tail `call_only` (recursion-mode) with a cross-module
%% `call_ext` (to hot), and recursion-mode cannot coexist with a CallExt, so the
%% region is rejected and runs interpreted. That is intentional here -- the
%% load-bearing measurement is what happens INSIDE hot each iteration: each
%% `op_call_ext` into hot goes through `try_jit_ext_leaf`, so once hot warms up
%% it runs natively with its 4 native cross-module calls to b:add. The bench's
%% interp/jit A/B is therefore the per-iteration delta between an all-interp hot
%% and a native hot, which is exactly the native cross-module lowering's cost.
%%
%% run(N) = sum(hot(k) for k in 1..N) = sum(k + 10 for k in 1..N).
-module(jit_callext_native_drv).
-export([run/1]).

run(N) -> loop(N, 0).

loop(0, Acc) -> Acc;
loop(N, Acc) when is_integer(N), N > 0 ->
    loop(N - 1, jit_callext_native_a:hot(N) + Acc).
