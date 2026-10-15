%% Exact Small multiplication boundaries for the selected native emitter.
%% Recursive entries retain ordinary nomination and charged tail boundaries.
-module(jit_small_multiply).
-export([scale/2, double/2, square/2]).

scale(0, Value) -> Value;
scale(N, Value) when is_integer(N), N > 0 ->
    scale(N - 1, Value * -3).

double(0, Value) -> Value;
double(N, Value) when is_integer(N), N > 0 ->
    double(N - 1, Value * 2).

square(0, Value) -> Value * Value;
square(N, Value) when is_integer(N), N > 0 ->
    %% Normalize a numeric ETF argument before the first native tail entry.
    %% The final square still exercises the original signed overflow boundary.
    square(N - 1, Value * 1).
