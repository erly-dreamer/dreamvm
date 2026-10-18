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
    [{iolist_to_binary, fun() -> iolist_to_binary(Iolist) end},
     {md5_200k, fun() -> erlang:md5(Bin) end},
     {maps_from_list, fun() -> maps:from_list(Pairs) end},
     {binary_split_all, fun() -> binary:split(Bin, <<"j">>, [global]) end},
     {binary_matches, fun() -> binary:matches(Bin, <<"ij">>) end},
     {lists_reverse_600k, fun() -> lists:reverse(Big) end},
     {characters_to_binary, fun() -> unicode:characters_to_binary(Chars) end},
     {list_to_binary, fun() -> list_to_binary(Iolist) end},
     {binary_to_list, fun() -> binary_to_list(Bin) end}].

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
