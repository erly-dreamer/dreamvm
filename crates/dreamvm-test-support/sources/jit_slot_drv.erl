%% Gate-2 A0 dispatch-slot bench: the driver loop.
%%
%% Mirrors `jit_callext_native_drv.erl`: `run/1` is a self-tail loop making
%% one cross-module `call_ext` into `jit_slot_caller:hot/1` per iteration.
%% The driver itself stays on the interpreter (its body mixes a self-tail
%% `call_only` with a `call_ext`, which recursion mode does not admit) -- by
%% design: the load-bearing measurement is INSIDE hot, where the JIT lowers
%% each external call through its per-callsite export inline cache (`ExportIC`,
%% epoch guard + resolved native entry, `rt_call_ext` fallback when
%% unresolved), so once warm hot runs natively with its 4 cache-resolved
%% calls into `jit_slot_callee:mix/2`. (The `try_jit_ext_leaf` routing named
%% by earlier revisions of this comment is retired; Git history has it.)
%%
%% run(N) = sum(hot(k) for k in 1..N). hot's result is masked to 14 bits by
%% the callee, but the running sum itself is unmasked; the configured
%% benchmark ranges are what keep it far inside fixnum range.
-module(jit_slot_drv).
-export([run/1]).

run(N) -> loop(N, 0).

loop(0, Acc) -> Acc;
loop(N, Acc) when is_integer(N), N > 0 ->
    loop(N - 1, jit_slot_caller:hot(N) + Acc).
