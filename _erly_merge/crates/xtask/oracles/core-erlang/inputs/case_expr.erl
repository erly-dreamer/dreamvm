%% Curated oracle input: case_expr.erl
%% Exercises c_case, c_clause, c_alias, c_cons, c_tuple.
-module(case_expr).
-export([classify/1, head/1]).

classify(X) ->
    case X of
        {ok, V} -> {ok, V};
        {error, Reason} -> {error, Reason};
        _ -> unknown
    end.

head([H | _T]) -> H.
