-module(case_if).
-export([classify/1, signum/1]).

classify(X) when is_integer(X) ->
    case X of
        0 -> zero;
        N when N > 0 -> positive;
        _ -> negative
    end.

signum(X) ->
    if
        X > 0 -> 1;
        X < 0 -> -1;
        true -> 0
    end.
