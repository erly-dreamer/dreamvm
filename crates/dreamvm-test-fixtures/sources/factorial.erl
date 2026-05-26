-module(factorial).
-export([fact/1]).
fact(0) -> 1;
fact(N) when is_integer(N), N > 0 -> N * fact(N - 1).
