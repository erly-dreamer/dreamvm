%% map_large_iteration.erl -- Chain T fixture: large map iteration order.
%%
%% Builds a map with 100 entries and iterates over it via maps:to_list/1.
%% The result must be in ascending key order, matching OTP's guarantee for
%% maps:to_list/1 (which returns pairs in sorted key order per OTP docs).
%%
%% OTP source: lib/stdlib/src/maps.erl to_list/1, which delegates to
%% erts_internal:map_next/3 and accumulates pairs in the map's internal
%% iteration order. For flatmaps (<=32 keys) OTP returns sorted order;
%% for hashmaps (>32 keys) the order is unspecified but stable. DREAM
%% guarantees sorted order for both representations.
%%
%% Returns: ok iff every consecutive key pair is strictly ascending.
-module(map_large_iteration).
-export([run/0]).

run() ->
    %% Build a 100-entry map #{0 => 0, 1 => 1, ..., 99 => 99}.
    Pairs = [{I, I} || I <- lists:seq(0, 99)],
    M = maps:from_list(Pairs),
    %% maps:to_list/1 returns {Key, Value} pairs.
    KVs = maps:to_list(M),
    %% Extract keys and verify they are in strictly ascending order.
    Keys = [K || {K, _} <- KVs],
    case is_ascending(Keys) of
        true  -> ok;
        false -> {error, {not_ascending, Keys}}
    end.

is_ascending([]) -> true;
is_ascending([_]) -> true;
is_ascending([A, B | Rest]) when A < B -> is_ascending([B | Rest]);
is_ascending(_) -> false.
