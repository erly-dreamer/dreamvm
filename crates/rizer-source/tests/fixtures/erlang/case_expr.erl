%% case_expr.erl -- case expression with two clauses.
-module(case_expr).
-export([classify/1]).

classify(N) ->
    case N of
        0 -> zero;
        _ -> nonzero
    end.
