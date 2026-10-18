%% Literal operand corpus for the OTP differential.
%%
%% A module literal is a tagged pointer into the module's literal area in OTP:
%% moving it into a register or an argument copies nothing, opens no slot and
%% charges no reduction. Each loop below makes 1000 calls whose only variable
%% part is how its arguments or elements are produced. The output is
%% `LOOP <name> context_switches=<n> reductions=<n>`, raw rather than
%% control-subtracted, because the assertion is equality with OTP. Each shape
%% is run once before it is measured.
-module(literal_operand_corpus).
-export([loops/0, noop2/2]).

noop2(_, _) -> ok.

loop(0, _) -> ok;
loop(N, F) -> F(), loop(N - 1, F).

%% A collection moves the copies a process made of its literals and the next
%% touch makes them again, so the shape is touched once after the collection and
%% before the counters are read.
measure(F, Touch) ->
    erlang:garbage_collect(),
    Touch(),
    {Cs0, _} = erlang:statistics(context_switches),
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    {Cs1, _} = erlang:statistics(context_switches),
    {Cs1 - Cs0, R1 - R0}.

%% The shapes run in a process with a roomy heap. DREAM copies a literal into
%% the process the first time it is used and counts that copy as heap, where OTP
%% counts nothing, so a 100-element list filling a default 233-word heap lets
%% the next small allocation trigger a collection. That collection discards the
%% dead copy and the next use pays for a new one, which is DREAM's heap
%% accounting and not the cost of moving a literal that this corpus measures.
loops() ->
    {Pid, Ref} = spawn_opt(fun run_loops/0, [monitor, {min_heap_size, 16384}]),
    receive {'DOWN', Ref, process, Pid, normal} -> ok end.

run_loops() ->
    N = 1000,
    Tag = id(7),
    Cases =
        [{bare, fun() -> ok end},
         {atoms, fun() -> noop2(a, b) end},
         {literal_tuple, fun() -> noop2({v, {3, a}}, y) end},
         {literal_flat_tuple, fun() -> noop2({v, 3}, y) end},
         {literal_map, fun() -> noop2(#{a => {1, 2}, b => 2}, y) end},
         {literal_binary,
          fun() -> noop2(<<"0123456789012345678901234567890123456789abcdefghij">>, y) end},
         {literal_list,
          fun() -> noop2([1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100], y) end},
         {two_literals,
          fun() -> noop2({v, {3, a}}, #{a => {1, 2}, b => 2}) end},
         {literal_element, fun() -> {Tag, {v, {3, a}}} end},
         {literal_returned, fun() -> {v, {3, a}, [1, 2, 3]} end}],
    lists:foreach(
      fun({Name, F}) ->
              {Cs, Red} = measure(fun() -> loop(N, F) end, fun() -> F() end),
              io:format("LOOP ~w context_switches=~w reductions=~w~n", [Name, Cs, Red])
      end, Cases).

id(X) -> X.
