%% The reductions a collection costs the process it collects, as OTP's
%% `gc_cost` (erl_gc.c) bills them: a tenth of the live words it left plus a
%% hundredth of the words a resize moved, for a collection the process asks
%% for (`erts_internal:garbage_collect/1`, `BUMP_REDS`), hibernation
%% (`garbage_collect_hibernate`, twice the final heap), one another process
%% asks for (`scheduler_gc_proc` in the system task), and the copy of a
%% released literal area it holds (`erts_garbage_collect_literals`).
%%
%% Each case keeps a few thousand words live so the collection's cost
%% dominates what it measures, and stays below a slice so nothing caps it.
-module(gc_reductions_corpus).
-export([main/0, woke/1]).

main() ->
    lists:foreach(
      fun({Name, F}) -> io:format("GCREDS ~w ~w~n", [Name, F()]) end,
      [{major_self, fun major_self/0},
       {minor_self, fun minor_self/0},
       {hibernate, fun hibernate/0},
       {remote_major, fun remote_major/0},
       {remote_minor, fun remote_minor/0},
       {literal_copy, fun literal_copy/0}]).

%% The reductions an explicit collection of the caller costs on top of the
%% same call with nothing live.
major_self() -> self_cost(fun() -> erlang:garbage_collect() end).
minor_self() -> self_cost(fun() -> erlang:garbage_collect(self(), [{type, minor}]) end).

self_cost(Collect) ->
    run(fun() ->
                Keep = lists:seq(1, 3000),
                Collect(),
                {reductions, R0} = process_info(self(), reductions),
                Collect(),
                {reductions, R1} = process_info(self(), reductions),
                _ = length(Keep),
                R1 - R0
        end).

hibernate() ->
    Parent = self(),
    Pid = spawn(fun() ->
                        Keep = lists:seq(1, 2000),
                        erlang:garbage_collect(),
                        Parent ! {ready, self()},
                        receive go -> ok end,
                        erlang:hibernate(?MODULE, woke, [Keep])
                end),
    receive {ready, Pid} -> ok end,
    wait_waiting(Pid),
    {reductions, R0} = process_info(Pid, reductions),
    Pid ! go,
    timer:sleep(50),
    wait_waiting(Pid),
    {reductions, R1} = process_info(Pid, reductions),
    exit(Pid, kill),
    R1 - R0.

remote_major() -> remote_cost([]).
remote_minor() -> remote_cost([{type, minor}]).

%% A waiting process's reductions across a collection another process asks
%% for.
remote_cost(Opts) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        Keep = lists:seq(1, 3000),
                        erlang:garbage_collect(),
                        Parent ! {ready, self()},
                        receive stop -> length(Keep) end
                end),
    receive {ready, Pid} -> ok end,
    wait_waiting(Pid),
    {reductions, R0} = process_info(Pid, reductions),
    true = erlang:garbage_collect(Pid, Opts),
    {reductions, R1} = process_info(Pid, reductions),
    Pid ! stop,
    R1 - R0.

wait_waiting(Pid) ->
    case process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> timer:sleep(1), wait_waiting(Pid)
    end.

run(F) ->
    Parent = self(),
    Pid = spawn(fun() -> Parent ! {self(), F()} end),
    receive {Pid, R} -> R end.
woke(_) -> receive stop -> ok end.

%% A waiting process's reductions across the collection that copies a
%% released persistent_term value it still holds.
literal_copy() ->
    persistent_term:put(gc_reductions_corpus, lists:seq(1, 3000)),
    Parent = self(),
    Pid = spawn(fun() ->
                        Keep = persistent_term:get(gc_reductions_corpus),
                        Parent ! {ready, self()},
                        receive stop -> length(Keep) end
                end),
    receive {ready, Pid} -> ok end,
    wait_waiting(Pid),
    {reductions, R0} = process_info(Pid, reductions),
    persistent_term:erase(gc_reductions_corpus),
    R1 = wait_reductions_change(Pid, R0, 200),
    Pid ! stop,
    R1 - R0.

wait_reductions_change(_Pid, R0, 0) -> R0;
wait_reductions_change(Pid, R0, N) ->
    case process_info(Pid, reductions) of
        {reductions, R0} -> timer:sleep(5), wait_reductions_change(Pid, R0, N - 1);
        {reductions, R} -> timer:sleep(50), {reductions, R2} = process_info(Pid, reductions), max(R, R2)
    end.
