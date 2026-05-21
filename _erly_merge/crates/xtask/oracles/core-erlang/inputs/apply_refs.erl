%% Curated oracle input: apply_refs.erl
%% Exercises literal apply/3 target recovery, external-fun make_fun
%% references, and a cross-language (Elixir) remote call. The oracle
%% compiles with no_copt, so the optimiser does not fold apply/3 into
%% a direct call -- the erlang:apply / erlang:make_fun nodes survive.
-module(apply_refs).
-export([a3/0, a3_var/1, a3_dyn/2, ref/0, xlang/1]).

a3() -> apply(lists, reverse, [[1, 2, 3]]).

a3_var(X) -> apply(lists, reverse, [X]).

a3_dyn(M, F) -> apply(M, F, []).

ref() -> fun lists:map/2.

xlang(L) -> 'Elixir.Enum':map(L, fun(X) -> X end).
