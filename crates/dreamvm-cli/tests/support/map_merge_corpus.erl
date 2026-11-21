%% maps:merge/2 of tries merges them as OTP does (hashmap_merge): the same
%% result, the same argument returned when it is the result, and the same
%% reductions, at eight loop iterations a reduction.
-module(map_merge_corpus).
-export([main/0]).
main() ->
    P = self(),
    spawn_opt(fun() -> run(), P ! done end, [{min_heap_size, 40000000}]),
    receive done -> ok end.
m(L) -> maps:from_list([{K, V} || {K, V} <- L]).
run() ->
    Big = m([{I, I} || I <- lists:seq(1, 100000)]),
    Cases = [{overlap, m([{I, I} || I <- lists:seq(1, 1000)]), m([{I, -I} || I <- lists:seq(500, 1500)])},
             {disjoint, m([{I, a} || I <- lists:seq(1, 1000)]), m([{I, b} || I <- lists:seq(1001, 2000)])},
             {same, Big, Big},
             {subset, Big, m([{I, x} || I <- lists:seq(1, 50000, 3)])},
             {superset, m([{I, x} || I <- lists:seq(1, 50000, 3)]), Big},
             {flat_left, #{1 => z, 70000 => y, <<"a">> => b}, Big},
             {flat_right, Big, #{1 => z, 70000 => y, <<"a">> => b}},
             {equal_vals, Big, m([{I, I} || I <- lists:seq(1, 100000, 2)])},
             {floats_ints, m([{I, i} || I <- lists:seq(1, 2000)]), m([{I * 1.0, f} || I <- lists:seq(1, 2000)])},
             {big_overlap, Big, m([{I, -I} || I <- lists:seq(50000, 150000)])}],
    [begin
         {reductions, R0} = process_info(self(), reductions),
         M = maps:merge(A, B),
         {reductions, R1} = process_info(self(), reductions),
         io:format("MG ~w size=~w list=~w same_as_b=~w same_as_a=~w reds=~w~n",
                   [N, map_size(M), erlang:phash2(maps:to_list(M)), erts_debug:same(M, B), erts_debug:same(M, A), R1 - R0])
     end || {N, A, B} <- Cases].
