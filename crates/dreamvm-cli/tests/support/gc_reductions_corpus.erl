%% The reductions a collection costs the process it collects, as OTP's
%% `gc_cost` (erl_gc.c) bills them: a tenth of the live words it left plus a
%% hundredth of the words a resize moved, for a collection the process asks
%% for (`erts_internal:garbage_collect/1`, `BUMP_REDS`), hibernation
%% (`garbage_collect_hibernate`, twice the final heap), one another process
%% asks for (`scheduler_gc_proc` in the system task), and the copy of a
%% released literal area it holds (`erts_garbage_collect_literals`).
%%
%% Each case runs twice, keeping a list of a few thousand elements live and
%% keeping the empty list, and prints the difference: the collection's cost
%% for those words, apart from the calls and signals around it. Every case
%% stays below a slice, so nothing caps it.
-module(gc_reductions_corpus).
-export([main/0, woke/1]).

main() ->
    lists:foreach(
      fun({Name, F, Len}) ->
              io:format("GCREDS ~w ~w~n", [Name, F(lists:seq(1, Len)) - F([])])
      end,
      [{major_self, fun major_self/1, 3000},
       {minor_self, fun minor_self/1, 3000},
       {hibernate, fun hibernate/1, 2000},
       {remote_major, fun remote_major/1, 3000},
       {remote_minor, fun remote_minor/1, 3000},
       {literal_copy, fun literal_copy/1, 3000}]).

%% An explicit collection of the caller.
major_self(Keep) -> self_cost(Keep, fun() -> erlang:garbage_collect() end).
minor_self(Keep) ->
    self_cost(Keep, fun() -> erlang:garbage_collect(self(), [{type, minor}]) end).

self_cost(Keep0, Collect) ->
    run(fun() ->
                Keep = copy(Keep0),
                Collect(),
                %% A fresh slice, so the measured collection is not capped.
                erlang:yield(),
                {reductions, R0} = process_info(self(), reductions),
                Collect(),
                {reductions, R1} = process_info(self(), reductions),
                {R1 - R0, Keep}
        end).

%% A process's reductions across `erlang:hibernate/3` with `Keep` live.
hibernate(Keep0) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        Keep = copy(Keep0),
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

woke(_) -> receive stop -> ok end.

remote_major(Keep) -> remote_cost(Keep, []).
remote_minor(Keep) -> remote_cost(Keep, [{type, minor}]).

%% A waiting process's reductions across a collection another process asks
%% for.
remote_cost(Keep0, Opts) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        Keep = copy(Keep0),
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

%% A waiting process's reductions across the collection that copies a
%% released persistent_term value it still holds.
literal_copy(Keep) ->
    persistent_term:put(gc_reductions_corpus, {Keep}),
    Parent = self(),
    Pid = spawn(fun() ->
                        Held = persistent_term:get(gc_reductions_corpus),
                        Parent ! {ready, self()},
                        receive stop -> tuple_size(Held) end
                end),
    receive {ready, Pid} -> ok end,
    wait_waiting(Pid),
    {reductions, R0} = process_info(Pid, reductions),
    persistent_term:erase(gc_reductions_corpus),
    timer:sleep(200),
    {reductions, R1} = process_info(Pid, reductions),
    Pid ! stop,
    R1 - R0.

%% A fresh copy on the calling process's heap.
copy(List) -> [X || X <- List].

wait_waiting(Pid) ->
    case process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> timer:sleep(1), wait_waiting(Pid)
    end.

run(F) ->
    Parent = self(),
    Pid = spawn(fun() -> Parent ! {self(), F()} end),
    receive {Pid, {R, _Keep}} -> R end.
