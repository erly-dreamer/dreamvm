%% Reductions charged by term_to_binary/1 and binary_to_term/1, per call.
%%
%% OTP bills both from a work budget it consumes as it walks the term
%% (`B2T_BYTES_PER_REDUCTION` = 128 units per reduction for decoding,
%% `TERM_TO_BINARY_LOOP_FACTOR` = 32 for encoding), and bumps the process by the
%% units spent. The probe runs in a process whose heap is large enough that
%% no collection happens inside it, because OTP also bills collections to the
%% reduction count and those are not part of the codec's rate. Explicit
%% collections outside each bracket materialize physical heap capacity;
%% min_heap_size alone can remain only a logical floor in a lazy heap.
%% The binary
%% virtual heap is sized the same way: the encoded binaries are reference
%% counted, and their accumulated size would otherwise trigger a collection.
-module(etf_reductions_corpus).
-export([main/0]).

main() ->
    Parent = self(),
    spawn_opt(fun() -> run(), Parent ! done end, [{min_heap_size, 4000000}, {min_bin_vheap_size, 400000000}]),
    receive done -> ok end.

shapes() ->
    N = 4000,
    [{list_small, lists:seq(1, N)},
     {list_big_ints, [(1 bsl 40) + I || I <- lists:seq(1, N)]},
     {tuple_255, list_to_tuple(lists:seq(1, 255))},
     {tuples_of_two, [{I, I} || I <- lists:seq(1, N)]},
     {nested_tuple_chain, lists:foldl(fun(I, A) -> {I, A} end, nil, lists:seq(1, N))},
     {string, lists:duplicate(5000, $a)},
     {binary_8k, binary:copy(<<"x">>, 8192)},
     {list_atoms, lists:duplicate(N, abc)},
     {list_floats, [I * 1.5 || I <- lists:seq(1, N)]},
     {map_1000, maps:from_list([{I, I} || I <- lists:seq(1, 1000)])},
     {list_binaries, [<<I:32>> || I <- lists:seq(1, N)]},
     {small_tuple, {a, 1, "ab", <<1, 2>>}}].

run() ->
    Reps = 10,
    Control = reds(fun() -> rep(Reps, fun() -> ok end) end),
    lists:foreach(
      fun({Name, Term}) ->
              Bin = term_to_binary(Term),
              erlang:garbage_collect(),
              Encode = (reds(fun() -> rep(Reps, fun() -> term_to_binary(Term) end) end)
                        - Control) div Reps,
              erlang:garbage_collect(),
              Decode = (reds(fun() -> rep(Reps, fun() -> binary_to_term(Bin) end) end)
                        - Control) div Reps,
              io:format("ETFRED ~w t2b=~w b2t=~w~n", [Name, Encode, Decode])
      end, shapes()).

reds(F) ->
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    R1 - R0.

rep(0, _) -> ok;
rep(N, F) -> F(), rep(N - 1, F).
