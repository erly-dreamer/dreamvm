%% Curated oracle input: map.erl
%% Exercises c_map, c_map_pair (both is_pat=true and is_pat=false).
-module(map).
-export([make/2, get/2, update/3]).

make(K, V) ->
    #{K => V}.

get(K, M) ->
    maps:get(K, M).

update(K, V, M) ->
    M#{K => V}.
