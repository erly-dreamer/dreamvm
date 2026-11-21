%% Every way of listing a map lists it in OTP's order, whether the listing
%% yields across turns (maps:keys/1 and maps:values/1 of a large map) or
%% not (maps:to_list/1, maps:fold/3, iterators, comprehensions).
-module(map_iteration_order_corpus).
-export([main/0]).

main() ->
    Maps = [{ints, fun(I) -> I end},
            {negs, fun(I) -> -I * 7919 end},
            {bigs, fun(I) -> I * (1 bsl 70) end},
            {atoms, fun(I) -> list_to_atom("k" ++ integer_to_list(I)) end},
            {bins, fun(I) -> integer_to_binary(I) end},
            {tuples, fun(I) -> {I rem 7, I} end},
            {floats, fun(I) -> I / 3 end}],
    [report(Name, N, maps:from_list([{F(I), I} || I <- lists:seq(1, N)]))
     || {Name, F} <- Maps, N <- [33, 1000, 40000]],
    ok.

report(Name, N, M) ->
    Keys = maps:keys(M),
    Values = maps:values(M),
    List = maps:to_list(M),
    Folded = lists:reverse(maps:fold(fun(K, V, A) -> [{K, V} | A] end, [], M)),
    Iterated = iterate(maps:next(maps:iterator(M))),
    Comprehended = [{K, V} || K := V <- M],
    Same = Keys =:= [K || {K, _} <- List]
        andalso Values =:= [V || {_, V} <- List]
        andalso Folded =:= List
        andalso Iterated =:= List
        andalso Comprehended =:= List,
    case Name of
        %% OTP hashes an atom key by its atom-table index (`IHASH_MIX_IMMEDIATE`),
        %% so its order depends on the order atoms were created in; only the
        %% listings' agreement is compared.
        atoms -> io:format("ORDER ~w ~w same=~w~n", [Name, N, Same]);
        _ -> io:format("ORDER ~w ~w keys=~w values=~w list=~w same=~w~n",
                       [Name, N, erlang:phash2(Keys), erlang:phash2(Values),
                        erlang:phash2(List), Same])
    end.

iterate(none) -> [];
iterate({K, V, I}) -> [{K, V} | iterate(maps:next(I))].
