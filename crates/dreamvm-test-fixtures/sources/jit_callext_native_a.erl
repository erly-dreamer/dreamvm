%% Acyclic external caller whose callee results feed subsequent calls.
%% Selected native execution publishes at each external call and retains
%% inert caller control on the original return frame. The runtime resolves
%% the actual callee; no baked cross-module native function ID is authority.
%% The final call is a tail transfer and retires caller control.
-module(jit_callext_native_a).
-export([hot/1]).

%% hot(N) = add(add(add(add(N, 1), 2), 3), 4) = N + 10. Fixnum for moderate N.
hot(N) ->
    R1 = jit_callext_b:add(N, 1),
    R2 = jit_callext_b:add(R1, 2),
    R3 = jit_callext_b:add(R2, 3),
    jit_callext_b:add(R3, 4).
