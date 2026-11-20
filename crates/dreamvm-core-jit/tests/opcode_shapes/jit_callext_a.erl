%% CROSS-MODULE call loop (the "A" / caller half) for the JIT CallExt leg.
%%
%% The call-path workload crosses a MODULE boundary on every iteration.
%% This self-tail loop (call_only to self) makes one call_ext to
%% jit_callext_b:add/2 per iteration, then recurs with the returned value.
%% MachineChild is a distinct admitted purpose, not a widened direct
%% nomination. The jit_machine_child fixture exercises that recursive path.
%% A short direct B:add/2 leaf remains on the portable bytecode path.
%%
%% Call-path tests distinguish direct nomination from MachineChild behavior
%% while preserving the exact result for this recursive source.
%% The cold scheduler case does not depend on asynchronous admission order.
%% The edge keeps its original source-bound debit and child generation.
%% No imported function ID or synthetic result is stored in the caller.
%% If the selected child is unavailable, ordinary CallExt remains available.
%% Selected and interpreted execution return the same BEAM integer.
%%
%% The separate acyclic external caller fixture makes four head-level
%% calls: jit_callext_native_drv:run/1 drives jit_callext_native_a:hot/1.
%%
%% run(N, 0) = N * (N + 1) / 2 (the sum from 1 through N).
%% The result remains a plain BEAM integer for comparison with OTP.
%%
%% Source remains a normal BEAM loop without generated helper code.
-module(jit_callext_a).
-export([run/2]).

run(0, Acc) -> Acc;
run(N, Acc) when is_integer(N), N > 0 ->
    run(N - 1, jit_callext_b:add(Acc, N)).
