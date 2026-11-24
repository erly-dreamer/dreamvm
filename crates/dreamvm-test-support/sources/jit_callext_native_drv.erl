%% Drives the generated external caller through ordinary cross-module calls.
%% The loop remains interpreted; hot/1 is the selected acyclic caller region.
%% Each external callee is resolved by the original runtime code server.
%%
%% run(N) = sum(hot(k) for k in 1..N).
%% entry/1 supplies one ordinary incoming call for boundary tests, including
%% inputs that are unsuitable as loop counts.
-module(jit_callext_native_drv).
-export([run/1, entry/1]).

run(N) -> loop(N, 0).

loop(0, Acc) -> Acc;
loop(N, Acc) when is_integer(N), N > 0 ->
    loop(N - 1, jit_callext_native_a:hot(N) + Acc).

entry(N) -> jit_callext_native_a:hot(N).
