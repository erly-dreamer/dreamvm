%% Higher-order BIF differential oracle fixture.
%%
%% Each exported function corresponds to one oracle entry: it calls the HO BIF
%% with a concrete fun and returns the OTP-canonical result. The caller
%% (crates/dreamvm/tests/ho_bif_oracle.rs) loads this module plus
%% otp/lists.beam and otp/maps.beam, runs each function, and asserts DREAM's
%% output matches the expected value documented here.
%%
%% OTP canonical values verified against OTP 29.0.1:
%%
%%   erl -noshell -eval \
%%     "io:format(\"~p~n\",[lists:map(fun(X)->X*2 end,[1,2,3,4])]),halt(0)."
%%   % [2,4,6,8]
%%
%%   erl -noshell -eval \
%%     "io:format(\"~p~n\",[lists:foldl(fun(X,A)->X+A end,0,[1,2,3,4])]),halt(0)."
%%   % 10
%%
%%   ... etc. (see per-function comments below)
%%
%% ADR 0008: real .beam fixture; OTP differential oracle.
%% OTP source: lib/stdlib/src/lists.erl, lib/stdlib/src/maps.erl
%% OTP version: 29.0.1
-module(ho_bif_oracle).
-export([
    lists_map_double/0,
    lists_map_empty/0,
    lists_map_negate/0,
    lists_foldl_sum/0,
    lists_foldl_empty/0,
    lists_foldl_product/0,
    lists_foldr_sum/0,
    lists_filter_evens/0,
    lists_filter_none/0,
    lists_filter_all/0,
    lists_foreach_returns_ok/0,
    lists_filtermap_doubles/0,
    lists_all_true/0,
    lists_all_false_short_circuit/0,
    lists_any_true/0,
    lists_any_false/0,
    maps_map_double_values/0,
    maps_map_empty/0,
    maps_filter_keeps_large/0,
    maps_filter_empty_result/0,
    maps_fold_sum_values/0,
    maps_fold_empty/0
]).

%% lists:map/2 -- apply fun element-wise.
%% lists:map(fun(X) -> X*2 end, [1,2,3,4]) = [2,4,6,8]
%% Verified: io:format("~p~n", [lists:map(fun(X)->X*2 end,[1,2,3,4])]) -> [2,4,6,8]
lists_map_double() ->
    lists:map(fun(X) -> X * 2 end, [1, 2, 3, 4]).

%% lists:map/2 -- empty list maps to empty list.
%% lists:map(fun(X) -> X end, []) = []
lists_map_empty() ->
    lists:map(fun(X) -> X end, []).

%% lists:map/2 -- negate integers.
%% lists:map(fun(X) -> -X end, [1,2,3]) = [-1,-2,-3]
%% Verified: io:format("~p~n", [lists:map(fun(X)->-X end,[1,2,3])]) -> [-1,-2,-3]
lists_map_negate() ->
    lists:map(fun(X) -> -X end, [1, 2, 3]).

%% lists:foldl/3 -- sum a list from left.
%% lists:foldl(fun(X, A) -> X+A end, 0, [1,2,3,4]) = 10
%% Verified: io:format("~p~n", [lists:foldl(fun(X,A)->X+A end,0,[1,2,3,4])]) -> 10
lists_foldl_sum() ->
    lists:foldl(fun(X, A) -> X + A end, 0, [1, 2, 3, 4]).

%% lists:foldl/3 -- empty list returns initial accumulator.
%% lists:foldl(fun(X, A) -> X+A end, 42, []) = 42
lists_foldl_empty() ->
    lists:foldl(fun(X, A) -> X + A end, 42, []).

%% lists:foldl/3 -- product of list.
%% lists:foldl(fun(X, A) -> X*A end, 1, [1,2,3,4,5]) = 120
%% Verified: io:format("~p~n", [lists:foldl(fun(X,A)->X*A end,1,[1,2,3,4,5])]) -> 120
lists_foldl_product() ->
    lists:foldl(fun(X, A) -> X * A end, 1, [1, 2, 3, 4, 5]).

%% lists:foldr/3 -- sum from right (same result for commutative op).
%% lists:foldr(fun(X, A) -> X+A end, 0, [1,2,3,4]) = 10
%% Verified: io:format("~p~n", [lists:foldr(fun(X,A)->X+A end,0,[1,2,3,4])]) -> 10
lists_foldr_sum() ->
    lists:foldr(fun(X, A) -> X + A end, 0, [1, 2, 3, 4]).

%% lists:filter/2 -- keep even elements.
%% lists:filter(fun(X) -> X rem 2 == 0 end, [1,2,3,4,5]) = [2,4]
%% Verified: io:format("~p~n", [lists:filter(fun(X)->X rem 2==0 end,[1,2,3,4,5])]) -> [2,4]
lists_filter_evens() ->
    lists:filter(fun(X) -> X rem 2 == 0 end, [1, 2, 3, 4, 5]).

%% lists:filter/2 -- nothing passes predicate.
%% lists:filter(fun(X) -> X > 10 end, [1,2,3]) = []
lists_filter_none() ->
    lists:filter(fun(X) -> X > 10 end, [1, 2, 3]).

%% lists:filter/2 -- all pass predicate.
%% lists:filter(fun(X) -> X > 0 end, [1,2,3]) = [1,2,3]
lists_filter_all() ->
    lists:filter(fun(X) -> X > 0 end, [1, 2, 3]).

%% lists:foreach/2 -- always returns ok.
%% lists:foreach(fun(X) -> X end, [1,2,3]) = ok
%% Verified: io:format("~p~n", [lists:foreach(fun(X)->X end,[1,2,3])]) -> ok
lists_foreach_returns_ok() ->
    lists:foreach(fun(X) -> X end, [1, 2, 3]).

%% lists:filtermap/2 -- keep and transform elements when fun returns {true, V}.
%% lists:filtermap(fun(X) when X rem 2==0 -> {true, X*10}; (_) -> false end, [1,2,3,4,5])
%% = [20, 40]
%% Verified: io:format("~p~n", [lists:filtermap(fun(X) when X rem 2==0->{true,X*10};(_)->false end,[1,2,3,4,5])]) -> [20,40]
lists_filtermap_doubles() ->
    lists:filtermap(
        fun(X) when X rem 2 =:= 0 -> {true, X * 10};
           (_)                     -> false
        end,
        [1, 2, 3, 4, 5]).

%% lists:all/2 -- all elements satisfy predicate -> true.
%% lists:all(fun(X) -> X > 0 end, [1,2,3]) = true
%% Verified: io:format("~p~n", [lists:all(fun(X)->X>0 end,[1,2,3])]) -> true
lists_all_true() ->
    lists:all(fun(X) -> X > 0 end, [1, 2, 3]).

%% lists:all/2 -- first element fails -> false (short-circuit).
%% lists:all(fun(X) -> X > 5 end, [1,2,3]) = false
lists_all_false_short_circuit() ->
    lists:all(fun(X) -> X > 5 end, [1, 2, 3]).

%% lists:any/2 -- at least one element satisfies predicate -> true.
%% lists:any(fun(X) -> X > 2 end, [1,2,3]) = true
%% Verified: io:format("~p~n", [lists:any(fun(X)->X>2 end,[1,2,3])]) -> true
lists_any_true() ->
    lists:any(fun(X) -> X > 2 end, [1, 2, 3]).

%% lists:any/2 -- no element satisfies predicate -> false.
%% lists:any(fun(X) -> X > 10 end, [1,2,3]) = false
lists_any_false() ->
    lists:any(fun(X) -> X > 10 end, [1, 2, 3]).

%% maps:map/2 -- double every value.
%% maps:map(fun(_K, V) -> V*2 end, #{1 => 10, 2 => 20}) = #{1 => 20, 2 => 40}
%% Return value via get so the test can inspect without map-literal comparison.
%% Verified: M=maps:map(fun(_,V)->V*2 end,#{1=>10,2=>20}), io:format("~p ~p~n",[maps:get(1,M),maps:get(2,M)]).
%% -> 20 40
maps_map_double_values() ->
    M = maps:map(fun(_K, V) -> V * 2 end, #{1 => 10, 2 => 20}),
    {maps:get(1, M), maps:get(2, M)}.

%% maps:map/2 -- empty map stays empty.
%% maps:map(fun(_K, V) -> V end, #{}) = #{}
%% map_size(maps:map(fun(_,V)->V end,#{})) = 0
maps_map_empty() ->
    map_size(maps:map(fun(_K, V) -> V end, #{})).

%% maps:filter/2 -- keep entries where value > 15.
%% maps:filter(fun(_K, V) -> V > 15 end, #{1 => 10, 2 => 20, 3 => 30})
%% = #{2 => 20, 3 => 30}  (size 2)
%% Verified: map_size(maps:filter(fun(_,V)->V>15 end,#{1=>10,2=>20,3=>30})) -> 2
maps_filter_keeps_large() ->
    M = maps:filter(fun(_K, V) -> V > 15 end, #{1 => 10, 2 => 20, 3 => 30}),
    map_size(M).

%% maps:filter/2 -- no entry passes predicate -> empty map.
%% maps:filter(fun(_K, V) -> V > 100 end, #{1 => 10, 2 => 20}) = #{}
maps_filter_empty_result() ->
    map_size(maps:filter(fun(_K, V) -> V > 100 end, #{1 => 10, 2 => 20})).

%% maps:fold/3 -- sum all values.
%% maps:fold(fun(_K, V, Acc) -> Acc + V end, 0, #{1 => 10, 2 => 20, 3 => 30}) = 60
%% Verified: io:format("~p~n",[maps:fold(fun(_,V,A)->A+V end,0,#{1=>10,2=>20,3=>30})]) -> 60
maps_fold_sum_values() ->
    maps:fold(fun(_K, V, Acc) -> Acc + V end, 0, #{1 => 10, 2 => 20, 3 => 30}).

%% maps:fold/3 -- empty map returns initial accumulator.
%% maps:fold(fun(_K, V, Acc) -> Acc + V end, 42, #{}) = 42
maps_fold_empty() ->
    maps:fold(fun(_K, V, Acc) -> Acc + V end, 42, #{}).
