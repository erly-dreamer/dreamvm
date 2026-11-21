%% Large map BIFs, and binary_to_term of a large map, give up the scheduler
%% while they build, as OTP's trapping BIFs do. On one scheduler a sibling process can only run between the
%% builder's slices, so the sibling seeing the builder inside the call shows
%% the call yielded. The second time, the sibling also collects the builder's
%% heap, and the call's result must stay exact. Map iteration order is not
%% compared with OTP's; the probe checks only that a map lists its keys the
%% same way however it was built, as OTP's does.
-module(yielding_map_interleave_corpus).
-export([main/0]).

-define(N, 200000).

main() ->
    Keys = [X || {_, X} <- lists:sort([{erlang:phash2(I), I} || I <- lists:seq(1, ?N)])],
    Pairs = [{K, 2 * K} || K <- Keys],
    Map = maps:from_list(Pairs),
    Other = maps:from_list([{K, -K} || K <- lists:seq(?N div 2, ?N + ?N div 2)]),
    Cases = [{from_list, Pairs}, {from_keys, Keys}, {merge, {Map, Other}},
             {keys, Map}, {values, Map}, {binary_to_term, term_to_binary(Map)}],
    %% Warm the calling function past the JIT's threshold on small inputs.
    Small = [{I, I} || I <- lists:seq(1, 8)],
    _ = [hot(Op, small(Op, Small)) || _ <- lists:seq(1, 50), {Op, _} <- Cases],
    [probe(cold, Op, Input) || {Op, Input} <- [hd(Cases), lists:nth(4, Cases)]],
    [probe(hot, Op, Input) || {Op, Input} <- Cases],
    ok.

small(merge, Small) -> {maps:from_list(Small), #{}};
small(binary_to_term, Small) -> term_to_binary(maps:from_list(Small));
small(from_keys, Small) -> [K || {K, _} <- Small];
small(from_list, Small) -> Small;
small(_, Small) -> maps:from_list(Small).

%% Non-tail calls from a function the JIT compiles once it is hot.
hot(from_list, L) -> {ok, maps:from_list(L)};
hot(from_keys, L) -> {ok, maps:from_keys(L, v)};
hot(merge, {A, B}) -> {ok, maps:merge(A, B)};
hot(binary_to_term, B) -> {ok, binary_to_term(B)};
%% Tail calls.
hot(keys, M) -> maps:keys(M);
hot(values, M) -> maps:values(M).

%% The same calls from a function called once, which stays interpreted.
cold(from_list, L) -> {ok, maps:from_list(L)};
cold(keys, M) -> maps:keys(M).

probe(Engine, Op, Input) ->
    Parent = self(),
    Phase = ets:new(phase, [public]),
    ets:insert(Phase, {phase, before}),
    Builder = spawn_link(fun() ->
        receive go -> ok end,
        %% A fresh slot, so the call starts with a whole budget.
        erlang:yield(),
        ets:insert(Phase, {phase, inside}),
        Result = case Engine of
                     hot -> hot(Op, Input);
                     cold -> cold(Op, Input)
                 end,
        ets:insert(Phase, {phase, finished}),
        Parent ! {result, self(), check(Op, Result)}
    end),
    Sibling = spawn_link(fun() -> watch(Phase, Builder, 0, Parent) end),
    Builder ! go,
    Check = receive {result, Builder, C} -> C end,
    Sibling ! stop,
    Seen = receive {seen, S} -> S end,
    ets:delete(Phase),
    io:format("INTERLEAVE ~w ~w result=~p sibling_ran_inside=~w~n",
              [Engine, Op, Check, Seen >= 2]).

watch(Phase, Builder, Seen, Parent) ->
    receive
        stop -> Parent ! {seen, Seen}
    after 0 ->
        Next = case ets:lookup(Phase, phase) of
                   [{phase, inside}] when Seen =:= 1 ->
                       %% OTP defers this collection until the call
                       %% finishes; DREAM collects the parked call's heap.
                       true = erlang:garbage_collect(Builder),
                       2;
                   [{phase, inside}] ->
                       Seen + 1;
                   _ ->
                       Seen
               end,
        erlang:yield(),
        watch(Phase, Builder, Next, Parent)
    end.

check(from_list, {ok, M}) -> map_facts(M);
check(from_keys, {ok, M}) -> map_facts(M);
check(merge, {ok, M}) -> map_facts(M);
check(binary_to_term, {ok, M}) -> map_facts(M);
check(keys, L) -> {length(L), lists:sort(L) =:= lists:seq(1, ?N), L =:= in_order_keys()};
check(values, L) -> {length(L), lists:sort(L) =:= [2 * I || I <- lists:seq(1, ?N)]}.

%% Size, contents, and whether the keys list as those of the same keys put in
%% ascending order do.
map_facts(M) ->
    Same = maps:from_list([{K, x} || K <- lists:sort(maps:keys(M))]),
    {map_size(M), erlang:phash2(lists:sort(maps:to_list(M))), maps:keys(M) =:= maps:keys(Same)}.

in_order_keys() -> maps:keys(maps:from_list([{I, x} || I <- lists:seq(1, ?N)])).
