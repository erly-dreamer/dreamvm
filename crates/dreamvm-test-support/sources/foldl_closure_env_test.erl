%% Phase 3 iter 30 reproducer: a closure with non-empty env passed to
%% lists:foldl/3 must dispatch as a fun-call with both the args and the
%% captured env bound into X-registers.
%%
%% Mirrors the shape that fences kernel boot inside
%% erl_features:init_features/0 -- `lists:foldl(fun(Ftr, {Ftrs, Keys}) ->
%% ... keywords(Ftr, Map) ++ Keys end, {[], []}, Features)` -- a 2-arity
%% closure with env_len=1 (capturing Map).
%%
%% Exports:
%%   foldl_captures_one/2: 2-arity fun, env_len 1; sums the list with each
%%     element multiplied by the captured env (Multiplier) first.
%%   foldl_captures_map/0 -- 2-arity fun whose env is a map (the erl_features
%%     shape); folds a list of keys looking up each one.
-module(foldl_closure_env_test).
-export([foldl_captures_one/2, foldl_captures_map/0]).

%% A 2-arity closure that captures `Multiplier`. Returns Sum*Multiplier over
%% the input list. With Multiplier=2 over [1,2,3] = 12.
foldl_captures_one(Multiplier, List) ->
    lists:foldl(fun(X, Acc) -> Acc + X * Multiplier end, 0, List).

%% Mirrors the erl_features shape: fold a list of atoms against a map, look
%% each one up, accumulate into a tuple. With the constant map, return value
%% is deterministic across runs.
foldl_captures_map() ->
    Map = #{a => 1, b => 2, c => 3},
    lists:foldl(
        fun(K, {Sum, Found}) ->
            case maps:get(K, Map, undef) of
                undef -> {Sum, Found};
                V -> {Sum + V, [K | Found]}
            end
        end,
        {0, []},
        [a, b, c]
    ).
