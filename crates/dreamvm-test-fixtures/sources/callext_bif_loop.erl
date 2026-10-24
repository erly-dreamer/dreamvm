%% A self-tail loop with one cross-module `call_ext` to `erlang:++/2` per
%% iteration. The fixture keeps that external-call source visible instead of
%% lowering the operation to `bif2` or `gc_bif`.
%%
%% The default DREAM integer product can forward the original accumulator for
%% the singleton-list shape `[0] ++ []`. It returns from generated code to the
%% host invocation loop to validate and debit the original call before resuming
%% at its successor. The throughput row therefore measures this repeated
%% boundary, not per-call BIF-table lookup or list copying in that selected
%% path. Other inputs and execution engines use the canonical BIF behavior.
%%
%% Used by `crates/dreamvm/benches/jit_call_paths.rs` (the `callext_bif`
%% leg) and the `callext_bif` row in `scripts/perf-throughput.sh`.
-module(callext_bif_loop).
-export([run/2, call_run/2, run_change/2, call_change/2]).

run(0, Acc) -> Acc;
run(N, Acc) when is_integer(N), N > 0 ->
    run(N - 1, Acc ++ []).

%% Bytecode wrapper for generated-release AOT certification. The wrapper stays
%% interpreted and reaches the retained self-tail loop through a local call.
call_run(N, Acc) ->
    run(N, Acc).

%% Enter the operand-changing loop head through an ordinary local call.
call_change(N, Acc) ->
    run_change(N, Acc).

%% Change the words at the same append source from the left identity to the
%% right identity, then repeat the right identity with stable words.
run_change(0, Acc) -> Acc;
run_change(N, Acc) when is_integer(N), N > 0 ->
    Left = case N of 3 -> Acc; _ -> [] end,
    Right = case N of 3 -> []; _ -> Acc end,
    run_change(N - 1, Left ++ Right).
