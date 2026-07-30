%% BIF call_ext resolution micro-workload.
%%
%% A self-tail loop whose body makes ONE CROSS-MODULE `call_ext` to the
%% `erlang:++/2` BIF per iteration. OTP's `bif.tab` does NOT classify
%% `erlang:++/2` as a `bif`/`gcbif` (it is a list operator), so the compiler
%% lowers every `++` to `call_ext erlang:++/2` rather than the pre-resolved
%% `bif2`/`gc_bif` shape -- supervisor, proc_lib, and ordinary `++` calls all
%% hit this path. Each iteration resolves the MFA through the interpreter's
%% `dispatch_resolved_mfa` static-BIF point: the per-call `BifTable::lookup`
%% (two `String` allocations + a `HashMap` probe) that the
%% `ExtFunc::bif_ref` cache eliminates.
%%
%% `Acc ++ []` is semantically identity (appending the empty list), so `Acc`
%% stays a fixed-size single-cell list and the loop body is constant-cost:
%% the per-iteration delta A/B is the BIF-resolution overhead, not list work
%% or GC. The compiler does NOT fold `++ []` away (verified: it emits
%% `{call_ext,2,{extfunc,erlang,'++',2}}`), and the result feeds the tail
%% call so it cannot be dead-code-eliminated.
%%
%% Used by `crates/dreamvm/benches/jit_call_paths.rs` (the `callext_bif`
%% leg) and the `callext_bif` row in `scripts/perf-throughput.sh`.
-module(callext_bif_loop).
-export([run/2, call_run/2]).

run(0, Acc) -> Acc;
run(N, Acc) when is_integer(N), N > 0 ->
    run(N - 1, Acc ++ []).

%% Bytecode wrapper for generated-release AOT certification. The wrapper stays
%% interpreted and reaches the retained self-tail loop through a local call.
call_run(N, Acc) ->
    run(N, Acc).
