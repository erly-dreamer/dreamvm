%% A small stock-keeping module compiled into fixtures/inventory.beam.
-module(inventory).
-export([new/0, reserve/3, available/2]).

new() ->
    #{}.

reserve(Stock, Sku, Count) when is_integer(Count), Count > 0 ->
    case maps:get(Sku, Stock, 0) of
        Have when Have >= Count -> {ok, Stock#{Sku := Have - Count}};
        Have -> {error, {short, Sku, Count - Have}}
    end.

available(Stock, Sku) ->
    lists:sum([N || {S, N} <- maps:to_list(Stock), S =:= Sku]).
