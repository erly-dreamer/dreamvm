-module(dream_map_scaling_probe).
-export([main/1]).

%% Large maps keyed by compound terms, built and changed one key at a time.
%% OTP does each step in O(log N); a step that rebuilds or scans the whole map
%% makes these loops quadratic. Each result is summarised independently of the
%% map's iteration order.

-define(N, 8000).

main(_) ->
    Keys = [{k, I, <<I:16>>} || I <- lists:seq(1, ?N)],
    Big = maps:from_list([{K, 1} || K <- Keys]),
    Some = lists:sublist(Keys, 2000),
    p("put", fun() -> summary(lists:foldl(fun(K, M) -> M#{K => 1} end, #{}, Keys)) end),
    p("update", fun() -> summary(lists:foldl(fun(K, M) -> M#{K := 2} end, Big, Keys)) end),
    p("get", fun() -> lists:sum([maps:get(K, Big) || K <- Keys]) end),
    p("match", fun() -> length([V || K <- Keys, #{K := V} <- [Big]]) end),
    p("is_map_key", fun() -> length([K || K <- Keys, is_map_key(K, Big)]) end),
    p("from_list_duplicates", fun() ->
        summary(maps:from_list(lists:zip(Keys ++ Keys, lists:seq(1, 2 * ?N))))
    end),
    %% Shrinks past 33 keys, where the result becomes a small map again.
    p("remove", fun() ->
        summary(lists:foldl(fun maps:remove/2, Big, lists:sublist(Keys, ?N - 10)))
    end),
    p("remove_absent", fun() -> Big =:= maps:remove({absent}, Big) end),
    p("merge_small_right", fun() ->
        summary(lists:foldl(fun(K, M) -> maps:merge(M, #{K => 3}) end, Big, Some))
    end),
    p("merge_small_left", fun() ->
        summary(lists:foldl(fun(K, M) -> maps:merge(#{K => 3, extra => K}, M) end, Big, Some))
    end),
    %% Whole-map walks and builds: each is linear on OTP (map_next reads one
    %% chunk from its path; merge and from_list build the trie in bulk).
    p("fold", fun() -> maps:fold(fun(_, V, A) -> A + V end, 0, Big) end),
    p("iterator", fun() -> walk(maps:next(maps:iterator(Big)), 0) end),
    p("to_list", fun() -> length(maps:to_list(Big)) end),
    p("keys_values", fun() -> {length(maps:keys(Big)), lists:sum(maps:values(Big))} end),
    p("from_keys", fun() -> summary(maps:from_keys(Keys, 4)) end),
    p("merge_large", fun() ->
        summary(maps:merge(Big, maps:from_list([{K, 5} || K <- lists:nthtail(?N div 2, Keys)])))
    end),
    halt(0).

walk(none, N) -> N;
walk({_, V, I}, N) -> walk(maps:next(I), N + V).

summary(M) -> {map_size(M), erlang:phash2(lists:sort(maps:to_list(M)))}.

p(Tag, F) ->
    Result = try F() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
