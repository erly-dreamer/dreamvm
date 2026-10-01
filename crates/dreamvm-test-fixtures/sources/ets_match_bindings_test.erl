-module(ets_match_bindings_test).
-export([run/0]).

run() ->
    T = ets:new(match_bindings, [ordered_set]),
    true = ets:insert(T, [{a, 11, 11}, {b, 12, 13}]),
    [[11, a], [12, b]] = ets:match(T, {'$9', '$2', '_'}),
    [[11]] = ets:match(T, {'_', '$7', '$7'}),
    [[], []] = ets:match(T, '_'),
    [] = ets:match(T, {'_', 99, '_'}),
    true = ets:delete(T),
    M = ets:new(match_maps, [set]),
    true = ets:insert(M, {map, #{key => {nested, [1, 2]}, extra => ignored}}),
    [[{nested, [1, 2]}]] = ets:match(M, {'_', #{key => '$4'}}),
    true = ets:delete(M),
    ok.
