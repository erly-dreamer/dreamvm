%% Exact Small multiplication boundaries for the selected native emitter.
%% Recursive entries retain ordinary nomination and charged tail boundaries.
-module(jit_small_multiply).
-export([scale/2, square/2]).

scale(0, Value) -> Value;
scale(N, Value) when is_integer(N), N > 0 ->
    scale(N - 1, Value * -3).

square(0, Value) -> Value * Value;
square(N, Value) when is_integer(N), N > 0 ->
    square(N - 1, Value).
