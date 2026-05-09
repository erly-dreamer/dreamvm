%% arith.erl -- exercises guards and list comprehensions.
-module(arith).
-export([positive/1, doubled/1]).

positive(N) when is_integer(N), N > 0 -> true;
positive(_) -> false.

doubled(L) when is_list(L) ->
    [X * 2 || X <- L, is_integer(X)].
