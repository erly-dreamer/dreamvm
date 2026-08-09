-module(hamt_put_sharing).
-export([main/0, mk/1]).
mk(0) -> [];
mk(N) -> X = mk(N-1), {X, X}.
main() ->
    Big = mk(20),                       %% compact DAG, 2^20 as a tree
    small(Big), big(Big),
    halt(0).
small(Big) ->                            %% stays a flat map (<= 32 keys)
    T0 = erlang:monotonic_time(millisecond),
    lists:foldl(fun(I, M) -> maps:put(I rem 8, Big, M) end, #{}, lists:seq(1, 200)),
    erlang:display({flat_map_200_puts_ms, erlang:monotonic_time(millisecond) - T0}).
big(Big) ->                              %% crosses 32 keys into a HAMT
    T0 = erlang:monotonic_time(millisecond),
    lists:foldl(fun(I, M) -> maps:put(I, Big, M) end, #{}, lists:seq(1, 200)),
    erlang:display({hamt_map_200_puts_ms, erlang:monotonic_time(millisecond) - T0}).
