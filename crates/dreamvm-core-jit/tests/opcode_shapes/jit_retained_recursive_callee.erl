%% The second native bank retains its own recursive prefix before calling C.
-module(jit_retained_recursive_callee).
-export([hold/2]).

hold(0, T) ->
    _ = jit_retained_external_target:paused_zero(),
    T;
hold(N, T) when is_integer(N), N > 0 ->
    _ = hold(N - 1, T),
    T.
