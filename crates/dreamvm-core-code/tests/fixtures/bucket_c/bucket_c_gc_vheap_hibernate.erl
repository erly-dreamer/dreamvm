-module(bucket_c_gc_vheap_hibernate).
-export([run_all/0, test_max_heap_size/0, test_bin_vheap_churn/0, test_hibernate_compaction/0, id_wake/2]).

run_all() ->
    #{
        max_heap => test_max_heap_size(),
        bin_vheap => test_bin_vheap_churn(),
        hibernate => test_hibernate_compaction()
    }.

test_max_heap_size() ->
    Self = self(),
    %% Spawn a process with tight max_heap_size that allocates a huge list -> killed
    {Pid1, Ref1} = spawn_opt(
        fun() ->
            Self ! {done, lists:seq(1, 50000)}
        end,
        [monitor, {max_heap_size, #{size => 500, kill => true, error_logger => false}}]
    ),
    Outcome1 = receive
        {'DOWN', Ref1, process, Pid1, Reason1} -> Reason1
    after 2000 ->
        timeout
    end,

    %% Spawn a process with sufficient max_heap_size -> succeeds normally
    {Pid2, Ref2} = spawn_opt(
        fun() ->
            L = lists:seq(1, 20),
            Self ! {ok_sum, lists:sum(L)}
        end,
        [monitor, {max_heap_size, #{size => 10000, kill => true, error_logger => false}}]
    ),
    Res2 = receive
        {ok_sum, S} -> S
    after 2000 ->
        timeout
    end,
    Down2 = receive
        {'DOWN', Ref2, process, Pid2, R2} -> R2
    after 2000 ->
        timeout
    end,
    {Outcome1, Res2, Down2}.

test_bin_vheap_churn() ->
    Self = self(),
    {Pid, Ref} = spawn_opt(
        fun() ->
            {garbage_collection, GC0} = process_info(self(), garbage_collection),
            Minors0 = proplists:get_value(minor_gcs, GC0),
            %% Churn >64-byte refc binaries to force bin_vheap minor_gcs
            _ = lists:foldl(
                fun(I, _Acc) ->
                    binary:copy(<<I:8>>, 4096)
                end,
                <<>>,
                lists:seq(1, 256)
            ),
            {garbage_collection, GC1} = process_info(self(), garbage_collection),
            Minors1 = proplists:get_value(minor_gcs, GC1),
            Self ! {minors_increased, Minors1 > Minors0}
        end,
        [monitor, {min_bin_vheap_size, 233}]
    ),
    Res = receive
        {minors_increased, Flag} -> Flag
    after 2000 ->
        timeout
    end,
    receive
        {'DOWN', Ref, process, Pid, normal} -> ok
    after 2000 ->
        error(worker_down_timeout)
    end,
    Res.

test_hibernate_compaction() ->
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        %% Allocate temporary garbage before hibernating with a small arg
        Garbage = lists:seq(1, 2000),
        _ = length(Garbage),
        erlang:hibernate(?MODULE, id_wake, [Self, kept_arg])
    end),
    %% Wait until hibernating
    ok = wait_hibernating(Pid, 100),
    {current_function, CurFn} = process_info(Pid, current_function),
    {total_heap_size, HeapWhileHib} = process_info(Pid, total_heap_size),
    Pid ! wake,
    WokeVal = receive
        {woke, Val} -> Val
    after 2000 ->
        timeout
    end,
    receive
        {'DOWN', Ref, process, Pid, normal} -> ok
    after 2000 ->
        error(worker_down_timeout)
    end,
    {CurFn, HeapWhileHib < 500, WokeVal}.

id_wake(Parent, Arg) ->
    receive
        wake -> Parent ! {woke, Arg}
    end.

wait_hibernating(_Pid, 0) ->
    timeout;
wait_hibernating(Pid, N) ->
    case process_info(Pid, current_function) of
        {current_function, {erlang, hibernate, 3}} ->
            ok;
        _ ->
            timer:sleep(1),
            wait_hibernating(Pid, N - 1)
    end.
