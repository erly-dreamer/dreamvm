%% Yielding-BIF slot-opening and signal corpus for the OTP differential.
%%
%% A yielding BIF traps only when it runs out of reductions, so a short
%% call runs to completion inside the slot that made it. `loops/0` prints the
%% scheduler slots and reductions a thousand calls cost over an empty loop of
%% the same shape; `signals/0` prints results that must be identical on both
%% engines.
-module(yielding_bif_slot_corpus).
-export([loops/0, signals/0, kill_during_from_list/0, ticker_makes_progress/0]).

loops() ->
    lists:foreach(
      fun({Name, Cs, Red}) ->
              io:format("LOOP ~w context_switches=~w reductions=~w~n", [Name, Cs, Red])
      end, query_loops(1000)).

query_loops(N) ->
    Pairs = [{{k, I}, I} || I <- lists:seq(1, 3)],
    Map = maps:from_list(Pairs),
    A = [{a, I} || I <- lists:seq(1, 3)],
    B = [{a, I} || I <- lists:seq(1, 2)] ++ [{a, 4}],
    Cases =
        [{from_list_3, fun() -> maps:from_list(Pairs) end},
         {next_3, fun() -> maps:next(maps:iterator(Map)) end},
         {compare_lt, fun() -> A < B end},
         {compare_ge, fun() -> A >= B end}],
    [begin
         {ControlCs, ControlRed} = measure(fun() -> loop(N, fun() -> ok end) end),
         {Cs, Red} = measure(fun() -> loop(N, F) end),
         {Name, Cs - ControlCs, Red - ControlRed}
     end || {Name, F} <- Cases].

loop(0, _) -> ok;
loop(N, F) -> F(), loop(N - 1, F).

measure(F) ->
    erlang:garbage_collect(),
    {Cs0, _} = erlang:statistics(context_switches),
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    {Cs1, _} = erlang:statistics(context_switches),
    {Cs1 - Cs0, R1 - R0}.

signals() ->
    kill_during_from_list(),
    ticker_makes_progress().

%% A kill that arrives while a long maps:from_list/1 is under construction ends
%% the builder with `killed`, and the builder never reports a result.
kill_during_from_list() ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(
                   fun() ->
                           L = [{I, I} || I <- lists:seq(1, 100000)],
                           Parent ! {building, self()},
                           M = maps:from_list(L),
                           Parent ! {built, map_size(M)}
                   end),
    receive {building, Pid} -> ok end,
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("KILL ~w~n", [Reason])
    after 30000 ->
            io:format("KILL timeout~n")
    end,
    receive {built, _} -> io:format("KILL built~n") after 0 -> ok end.

%% A runnable second process makes progress while the builder constructs a
%% large map.
ticker_makes_progress() ->
    Parent = self(),
    Builder = spawn_link(
                fun() ->
                        L = [{I, I} || I <- lists:seq(1, 50000)],
                        Parent ! {ready, self()},
                        receive go -> ok end,
                        M = maps:from_list(L),
                        Parent ! {built, map_size(M)}
                end),
    receive {ready, Builder} -> ok end,
    Ticker = spawn_link(fun() -> tick(0, Parent) end),
    Builder ! go,
    receive {built, Size} -> ok end,
    Ticker ! stop,
    Ticks = receive {ticks, T} -> T after 5000 -> -1 end,
    io:format("TICK size=~w progressed=~w~n", [Size, Ticks > 0]).

tick(N, Parent) ->
    receive
        stop -> Parent ! {ticks, N}
    after 0 ->
            tick(N + 1, Parent)
    end.
