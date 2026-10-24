%% CROSS-MODULE call loop (the "A" / caller half) for the JIT CallExt leg.
%%
%% The call-path workload crosses a MODULE boundary on every iteration.
%% This self-tail loop (call_only to self) makes one call_ext to
%% jit_callext_b:add/2 per iteration, then recurs with the returned value.
%% The selected integer caller can use one bounded MachineChild edge when
%% the child product is already admitted. The child remains a separate closed
%% entry, not an imported native binding.
%%
%% A direct B:add/2 nomination still declines this short scalar leaf, so
%% ordinary calls keep the portable bytecode path.
%%
%% Tests distinguish the paths: direct Nomination remains NoDefinitions,
%% while the recursive caller can use an admitted MachineChild and preserve
%% the original result. A cold scheduler run also checks the exact result
%% without depending on asynchronous admission order.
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
