%% Reductions charged by BIFs that build a result term across several slices.
%%
%% The probe runs in a process whose heap and binary virtual heap are large
%% enough that no collection happens, because both VMs bill collections to the
%% reduction count separately from the BIF's own work.
-module(yielding_bif_reductions_corpus).
-export([main/0]).

main() ->
    Parent = self(),
    spawn_opt(fun() -> run(), Parent ! done end,
              [{min_heap_size, 20000000}, {min_bin_vheap_size, 400000000}]),
    receive done -> ok end.

cases() ->
    Bin = binary:copy(<<"abcdefghij">>, 20000),
    Iolist = [[<<"ab">>, "cd", [$e, <<"f">>]] || _ <- lists:seq(1, 20000)],
    Pairs = [{I, I} || I <- lists:seq(1, 20000)],
    Chars = lists:duplicate(50000, 16#e9),
    Big = lists:seq(1, 600000),
    Small10 = [{I, I} || I <- lists:seq(1, 10)],
    Small32 = [{I, I} || I <- lists:seq(1, 32)],
    Mid = [{I, I} || I <- lists:seq(1, 1000)],
    Sub = binary:copy(<<"hello world ">>, 20000),
    Bin2 = <<Bin/binary, "X">>,
    Bin3 = <<Bin/binary, "Y">>,
    Tuples = [{I, I} || I <- lists:seq(1, 4000)],
    Chain = lists:foldl(fun(I, A) -> {I, A} end, nil, lists:seq(1, 4000)),
    [{iolist_to_binary, fun() -> iolist_to_binary(Iolist) end},
     {md5_200k, fun() -> erlang:md5(Bin) end},
     {maps_from_list, fun() -> maps:from_list(Pairs) end},
     {binary_split_all, fun() -> binary:split(Bin, <<"j">>, [global]) end},
     {binary_matches, fun() -> binary:matches(Bin, <<"ij">>) end},
     {lists_reverse_600k, fun() -> lists:reverse(Big) end},
     {characters_to_binary, fun() -> unicode:characters_to_binary(Chars) end},
     {list_to_binary, fun() -> list_to_binary(Iolist) end},
     {binary_to_list, fun() -> binary_to_list(Bin) end},
     {binary_replace, fun() -> binary:replace(Bin, <<"j">>, <<"JJ">>, [global]) end},
     {phash2_ints, fun() -> erlang:phash2(lists:seq(1, 4000)) end},
     {phash2_tuples, fun() -> erlang:phash2(Tuples) end},
     {phash2_chain, fun() -> erlang:phash2(Chain) end},
     {maps_from_list_10, fun() -> maps:from_list(Small10) end},
     {maps_from_list_32, fun() -> maps:from_list(Small32) end},
     {maps_from_list_1000, fun() -> maps:from_list(Mid) end},
     {binary_copy_1m, fun() -> binary:copy(<<"x">>, 1000000) end},
     {binary_longest_common_prefix, fun() -> binary:longest_common_prefix([Bin2, Bin3, Bin]) end},
     {binary_longest_common_suffix, fun() -> binary:longest_common_suffix([Bin2, Bin, Bin]) end},
     {binary_decode_unsigned, fun() -> binary:decode_unsigned(Bin) end},
     {re_run_nomatch, fun() -> re:run(Sub, "zzz") end},
     {re_run_match, fun() -> re:run(Sub, "w[a-z]+d") end},
     {re_split, fun() -> re:split(Sub, " ") end},
     {phash2_binary, fun() -> erlang:phash2(Bin) end}].

run() ->
    Reps = 5,
    Control = reds(fun() -> rep(Reps, fun() -> ok end) end),
    lists:foreach(
      fun({Name, F}) ->
              R = (reds(fun() -> rep(Reps, F) end) - Control) div Reps,
              io:format("YBIFRED ~w ~w~n", [Name, R])
      end, cases()).

reds(F) ->
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    R1 - R0.

rep(0, _) -> ok;
rep(N, F) -> F(), rep(N - 1, F).
