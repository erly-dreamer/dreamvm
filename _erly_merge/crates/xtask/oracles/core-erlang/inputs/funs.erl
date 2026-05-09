%% Curated oracle input: funs.erl
%% Exercises c_fun, c_let, c_letrec.
-module(funs).
-export([apply_twice/2, make_adder/1]).

apply_twice(F, X) ->
    F(F(X)).

make_adder(N) ->
    fun(X) -> X + N end.
