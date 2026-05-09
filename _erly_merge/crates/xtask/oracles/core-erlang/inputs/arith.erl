%% Curated oracle input: arith.erl
%% Exercises c_apply, c_call, c_literal, c_var.
-module(arith).
-export([add/2, double/1]).

add(X, Y) -> X + Y.
double(X) -> X + X.
