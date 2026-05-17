%% Curated oracle input: case_expr.erl
%% Exercises c_case, c_clause, c_alias, c_cons, c_tuple.
-module(case_expr).
-export([classify/1, head/1, alias_case/1]).

classify(X) ->
    case X of
        {ok, V} -> {ok, V};
        {error, Reason} -> {error, Reason};
        _ -> unknown
    end.

head([H | _T]) -> H.

%% The `Full = {ok, V}` alias pattern lowers to a c_alias node, which
%% the case_expr oracle is documented to exercise.
alias_case(X) ->
    case X of
        Full = {ok, _V} -> Full;
        _ -> none
    end.
