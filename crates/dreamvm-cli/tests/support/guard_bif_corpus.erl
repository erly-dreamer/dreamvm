%% Guard-capable BIFs called through the bif and gc_bif instructions.
%%
%% In OTP those instructions run the BIF in place: they bump no reduction and
%% open no slot, unlike a call_ext to the same BIF. Each loop below makes 1000
%% calls of a fun whose body applies one such BIF to a value the compiler cannot
%% fold. Output: `LOOP <name> context_switches=<n> reductions=<n>`, raw.
-module(guard_bif_corpus).
-export([loops/0]).

loop(0, _) -> ok;
loop(N, F) -> F(), loop(N - 1, F).

measure(F, Touch) ->
    erlang:garbage_collect(),
    Touch(),
    {Cs0, _} = erlang:statistics(context_switches),
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    {Cs1, _} = erlang:statistics(context_switches),
    {Cs1 - Cs0, R1 - R0}.

loops() ->
    {Pid, Ref} = spawn_opt(fun run_loops/0, [monitor, {min_heap_size, 16384}]),
    receive {'DOWN', Ref, process, Pid, Reason} -> normal = Reason end.

id(X) -> X.

run_loops() ->
    N = 1000,
    T = id({1, 2, 3}),
    L = id([1, 2, 3]),
    I = id(-5),
    B = id(<<"abcdef">>),
    M = id(#{a => 1, b => 2}),
    Cases =
        [{bare, fun() -> ok end},
         {element, fun() -> 1 + element(2, T) end},
         {hd, fun() -> hd(L) end},
         {tl, fun() -> tl(L) end},
         {tuple_size, fun() -> tuple_size(T) end},
         {abs, fun() -> abs(I) end},
         {byte_size, fun() -> byte_size(B) end},
         {map_size, fun() -> map_size(M) end},
         {is_atom_bif, fun() -> erlang:is_atom(L) end},
         {self_bif, fun() -> self() end}],
    lists:foreach(
      fun(Case) ->
              {Name, F} = Case,
              {Cs, Red} = measure(fun() -> loop(N, F) end, fun() -> F() end),
              io:format("LOOP ~w context_switches=~w reductions=~w~n", [Name, Cs, Red])
      end, Cases).
