%% Fixed Young work with an independently sized, live Old list.
%% run/3 prints one stable digest after checking every requested Minor.
-module(gc_old_young_control).
-export([run/3]).

run(OldCells, Rounds, BatchCells)
  when is_integer(OldCells), OldCells > 0,
       is_integer(Rounds), Rounds >= 0, Rounds < 30000,
       is_integer(BatchCells), BatchCells > 0 ->
    Parent = self(),
    {Pid, Monitor} = spawn_opt(
        fun() ->
            Result = worker(OldCells, Rounds, BatchCells),
            Parent ! {self(), Result}
        end,
        [monitor, {min_heap_size, 65536}, {fullsweep_after, 65535}]),
    Result = receive
        {Pid, Value} -> Value;
        {'DOWN', Monitor, process, Pid, Reason} -> error({worker_failed, Reason})
    end,
    receive
        {'DOWN', Monitor, process, Pid, normal} -> ok;
        {'DOWN', Monitor, process, Pid, Reason2} -> error({worker_failed, Reason2})
    end,
    io:format("work_digest=~B:~B:~B:~B~n",
              [OldCells, Rounds, BatchCells, Result]).

worker(OldCells, Rounds, BatchCells) ->
    Ballast = make_list(OldCells, []),
    true = erlang:garbage_collect(self(), [{type, major}]),
    SetupBefore = minor_gcs(),
    true = erlang:garbage_collect(self(), [{type, minor}]),
    SetupAfter = minor_gcs(),
    SetupAfter = SetupBefore + 1,
    {garbage_collection_info, Info} = process_info(self(), garbage_collection_info),
    {old_heap_size, OldWords} = lists:keyfind(old_heap_size, 1, Info),
    %% Each cons is two words. This checks occupied Old words, while the final
    %% checksum keeps the complete list reachable throughout the collections.
    true = OldWords >= 2 * OldCells,
    Before = minor_gcs(),
    TemporarySum = rounds(Rounds, BatchCells, Before, Ballast, 0),
    Rounds = minor_gcs() - Before,
    OldSum = sum(Ballast, 0),
    OldSum = OldCells * (OldCells + 1) div 2,
    ExpectedBatch = BatchCells * (BatchCells + 1) div 2,
    TemporarySum = Rounds * ExpectedBatch,
    OldSum + TemporarySum.

rounds(0, _, _, _, Acc) -> Acc;
rounds(Remaining, BatchCells, Before, Ballast, Acc) ->
    %% The helper returns only a scalar, so no temporary list remains rooted
    %% when the explicit collection starts.
    BatchSum = temporary_sum(BatchCells),
    true = erlang:garbage_collect(self(), [{type, minor}]),
    Expected = Before + 1,
    Expected = minor_gcs(),
    rounds(Remaining - 1, BatchCells, Expected, Ballast, Acc + BatchSum).

temporary_sum(Count) -> sum(make_list(Count, []), 0).

make_list(0, Acc) -> Acc;
make_list(N, Acc) -> make_list(N - 1, [N | Acc]).

sum([], Acc) -> Acc;
sum([N | Rest], Acc) -> sum(Rest, Acc + N).

minor_gcs() ->
    {garbage_collection, Info} = process_info(self(), garbage_collection),
    {minor_gcs, Count} = lists:keyfind(minor_gcs, 1, Info),
    Count.
