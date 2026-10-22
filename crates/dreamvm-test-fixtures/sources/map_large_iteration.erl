%% map_large_iteration.erl -- large-map iterator differential fixture.
%%
%% Undefined-order traversal is deliberately checked as a set: OTP does not
%% promise key order for hashmaps. Ordered traversal is checked exactly.
%% The direct erts_internal call also pins the observable list-mode
%% continuation shape used by maps:to_list/1.
-module(map_large_iteration).
-export([run/0, compound_hash_iteration/0, iterator_nested_hybrid/0]).

run() ->
    %% Larger than DREAM's one-turn snapshot bound so the same fixture also
    %% exercises scheduler continuation/resume.
    Keys = lists:seq(0, 1199),
    Pairs = [{I, I * 10} || I <- Keys],
    M = maps:from_list(Pairs),

    %% Undefined-order maps:to_list/1 must return every association exactly
    %% once, without assuming ERTS' private HAMT order.
    Pairs = lists:sort(maps:to_list(M)),

    %% The iterator protocol must cover the same set through every bounded
    %% {K,V,Next} batch.
    Pairs = lists:sort(walk(maps:iterator(M), [])),

    %% Ordered iterators retain their user-visible order across continuations.
    Pairs = maps:to_list(maps:iterator(M, ordered)),

    %% A >32-entry hashmap begins list mode with the OTP continuation shape
    %% [Path, Map | Acc]. Draining that shape must still recover every pair.
    [Path, M | Acc] = erts_internal:map_next(0, M, []),
    true = is_integer(Path),
    Pairs = lists:sort(drain_list_mode(Path, M, Acc)),

    %% Iterators retain the immutable map they were created from. Updating a
    %% sibling map cannot alter the old iterator's values or cache.
    OldIter = maps:iterator(M),
    M2 = maps:put(50, changed, M),
    500 = maps:get(50, M),
    changed = maps:get(50, M2),
    Pairs = lists:sort(walk(OldIter, [])),
    ok.

walk(Iter, Acc) ->
    case maps:next(Iter) of
        none ->
            Acc;
        {Key, Value, Next} ->
            walk(Next, [{Key, Value} | Acc])
    end.

drain_list_mode(Path, Map, Acc) ->
    case erts_internal:map_next(Path, Map, Acc) of
        [NextPath, Map | NextAcc] when is_integer(NextPath) ->
            drain_list_mode(NextPath, Map, NextAcc);
        Result ->
            Result
    end.

%% The selected large unordered maps:next/1 producer collects every key hash
%% before emitting its first association. Forty nested-compound keys force
%% the exact-hash producer to visit descendants during collection, rather
%% than taking the immediate-key path.
compound_hash_iteration() ->
    Pairs = [{{compound_key, I, [I, {nested, I}]}, {value, I}}
             || I <- lists:seq(1, 40)],
    Map = maps:from_list(Pairs),
    Rows = walk(maps:iterator(Map), []),
    Indexed = [{I, Key, Value}
               || {Key = {compound_key, I, [I, {nested, I}]},
                   Value = {value, I}} <- Rows],
    lists:keysort(1, Indexed).

%% Nested Hybrid keys exercise retained-root hashing and exact ordered lookup.
%% This checks complete outputs, not a particular private hash collision.
iterator_nested_hybrid() ->
    Pairs = [{{I, maps:from_list([{J, {nested, I, J}} || J <- lists:seq(1, 40)])},
              {value, I}} || I <- lists:seq(1, 96)],
    Expected = lists:sort(Pairs),
    Map = maps:from_list(Pairs),
    Expected = lists:sort(walk(maps:iterator(Map), [])),
    Expected = maps:to_list(maps:iterator(Map, ordered)),
    Expected = lists:sort(maps:to_list(Map)),
    [Path, Map | Acc] = erts_internal:map_next(0, Map, []),
    Expected = lists:sort(drain_list_mode(Path, Map, Acc)),
    Keys = [K || {K, _} <- Expected],
    Keys = lists:sort(maps:keys(Map)),
    Values = [V || {_, V} <- Expected],
    Values = lists:sort(maps:values(Map)),
    Old = maps:iterator(Map),
    [{First, Original} | _] = Expected,
    Updated = maps:put(First, changed, Map),
    Original = maps:get(First, Map),
    changed = maps:get(First, Updated),
    Expected = lists:sort(walk(Old, [])),
    true.
