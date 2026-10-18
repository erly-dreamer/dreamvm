%% Reconstruct the recorded process-owned live-data and discarded-allocation
%% cases independently of the existing mailbox-accounting fixture. A list has
%% two heap words per cons cell. Build the retained list before enabling the
%% limit so the explicit remote collection checks the parked live inventory.
%%
%% OTP authority: erl_gc.c::major_collection includes allocated unused space
%% and the prospective young block; minor_collection includes the potential
%% old block and prospective young block before copying or reclaiming garbage.
-module(max_heap_size_policy_probe).
-export([live/0, churn/0, retain/1, churn_loop/1]).

live() ->
    [{Words, live_probe(Words)} || Words <- [1000, 3000, 4000, 6000, 8000]].

live_probe(Words) ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        Data = lists:seq(1, Words div 2),
        process_flag(max_heap_size,
                     #{size => 8192, kill => true, error_logger => false}),
        Parent ! {ready, self()},
        retain(Data)
    end),
    receive
        {ready, Pid} ->
            Collected = erlang:garbage_collect(Pid),
            {Collected, verdict(Pid, Ref)};
        {'DOWN', Ref, process, Pid, Reason} -> {before_ready, Reason}
    after 5000 -> error(live_ready_timeout)
    end.

retain(Data) ->
    receive
        inspect -> {length(Data), hd(Data), lists:last(Data)}
    end.

churn() ->
    [{Iterations, churn_probe(Iterations)} || Iterations <- [1, 10, 100, 1000]].

churn_probe(Iterations) ->
    {Pid, Ref} = spawn_opt(?MODULE, churn_loop, [Iterations],
        [monitor,
         {max_heap_size, #{size => 4096, kill => true, error_logger => false}}]),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    after 5000 -> error(churn_timeout)
    end.

churn_loop(0) -> ok;
churn_loop(Count) ->
    _ = lists:seq(1, 300),
    churn_loop(Count - 1).

verdict(Pid, Ref) ->
    case is_process_alive(Pid) of
        true ->
            exit(Pid, kill),
            receive
                {'DOWN', Ref, process, Pid, killed} -> alive
            after 5000 -> error(cleanup_timeout)
            end;
        false ->
            receive
                {'DOWN', Ref, process, Pid, Reason} -> Reason
            after 5000 -> error(down_timeout)
            end
    end.
