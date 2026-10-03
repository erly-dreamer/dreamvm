%% A process already parked in an unbounded receive remains held across nested
%% suspend_process/1 calls. Messages and a monitor DOWN accepted under the hold
%% stay ordered in its mailbox and run only after the suspender's last matching
%% resume_process/1. A system garbage collection and an untrappable exit remain
%% scheduler-owned signal work: the GC completes under the hold against the
%% parked worker's full live state (a heap payload built before parking must
%% survive it verbatim), while `kill` terminates a separate suspended target
%% without first resuming its BEAM code.
%%
%% This fixture deliberately uses no receive timeout. OTP pauses a process
%% receive timer at suspension and restores its remaining duration on the last
%% resume. DREAM's timer representation does not yet preserve that duration,
%% so timed receive suspension is a separately tracked compatibility gap.
%%
%% OTP authority:
%%   erts/emulator/beam/erl_process.c
%%     erts_internal_suspend_process_2, resume_process_1,
%%     erts_process_state2status
%%   erts/emulator/beam/erl_proc_sig_queue.c
%%     ERTS_MON_TYPE_SUSPEND demonitor handling,
%%     erts_proc_sig_handle_incoming, execute_sys_tasks
-module(waiting_suspend).
-export([run/0, worker/2, parked_worker/1, watched/0, traced_wait/1, token_receiver/0]).

run() ->
    Parent = self(),
    {Watched, WatchedMonitor} = spawn_monitor(?MODULE, watched, []),
    {Worker, Monitor} = spawn_monitor(?MODULE, worker, [Parent, Watched]),
    ready = receive ready -> ready after 5000 -> ready_timeout end,
    Initially = await_status(Worker, waiting, 1000),

    true = erlang:suspend_process(Worker),
    true = erlang:suspend_process(Worker),
    Held = status(Worker),

    Worker ! {item, one},
    exit(Watched, kill),
    killed = receive
                 {'DOWN', WatchedMonitor, process, Watched, WatchedReason} ->
                     WatchedReason
             after 5000 ->
                 watched_exit_timeout
             end,
    Worker ! {item, two},
    AfterSignals = status(Worker),
    UnderHold = take_seen(20),

    GcResult = erlang:garbage_collect(Worker),
    AfterGc = status(Worker),
    UnderSystemWork = take_seen(20),

    true = erlang:resume_process(Worker),
    AfterFirstResume = status(Worker),
    UnderNestedHold = take_seen(20),

    true = erlang:resume_process(Worker),
    Order = case {UnderHold, UnderNestedHold} of
                {{ran, Seen}, _} -> Seen;
                {_, {ran, Seen}} -> Seen;
                _ -> receive
                         {seen, Seen} -> Seen
                     after 5000 ->
                         seen_timeout
                     end
            end,

    Worker ! stop,
    Exit = receive
               {'DOWN', Monitor, process, Worker, Reason} -> Reason
           after 5000 ->
               exit_timeout
           end,
    {KillWorker, KillMonitor} = spawn_monitor(?MODULE, parked_worker, [Parent]),
    {kill_ready, KillWorker} = receive
                                   KillReady = {kill_ready, KillWorker} -> KillReady
                               after 5000 ->
                                   kill_ready_timeout
                               end,
    KillInitially = await_status(KillWorker, waiting, 1000),
    true = erlang:suspend_process(KillWorker),
    KillHeld = status(KillWorker),
    exit(KillWorker, kill),
    KillDown = receive
                   {'DOWN', KillMonitor, process, KillWorker, KillReason} -> KillReason
               after 5000 ->
                   kill_exit_timeout
               end,
    KillAlive = erlang:is_process_alive(KillWorker),

    {Initially, Held, AfterSignals, UnderHold, GcResult, AfterGc,
     UnderSystemWork, AfterFirstResume, UnderNestedHold, Order, Exit,
     KillInitially, KillHeld, KillDown, KillAlive}.

worker(Parent, Watched) ->
    Watch = erlang:monitor(process, Watched),
    %% Live heap terms held across the parked receives. The under-hold system
    %% GC must keep them reachable through the saved interpreter state; a
    %% dropped root would corrupt or crash before the final {seen, _} report.
    Payload = {payload, lists:seq(1, 5), [a, {b, c}]},
    Parent ! ready,
    receive
        {item, First} ->
            receive
                {'DOWN', Watch, process, Watched, Reason} ->
                    receive
                        {item, Second} ->
                            Parent ! {seen, [First, {down, Reason}, Second, Payload]},
                            receive stop -> ok end
                    end
            end
    end.

parked_worker(Parent) ->
    Parent ! {kill_ready, self()},
    receive stop -> ok end.

watched() ->
    receive stop -> ok end.

take_seen(Milliseconds) ->
    receive
        {seen, Seen} -> {ran, Seen}
    after Milliseconds ->
        held
    end.

status(Pid) ->
    case erlang:process_info(Pid, status) of
        {status, Status} -> Status;
        undefined -> undefined
    end.

await_status(_Pid, _Wanted, 0) ->
    status_timeout;
await_status(Pid, Wanted, Attempts) ->
    case status(Pid) of
        Wanted -> Wanted;
        _ ->
            receive after 1 -> ok end,
            await_status(Pid, Wanted, Attempts - 1)
    end.

%% A live host-operation sender carries a token prepared by real BEAM code.
traced_wait(Target) ->
    erlang:seq_trace(label, 88),
    Target ! token_seed,
    receive stop -> ok end.

%% Observe the token installed by the actual selected receive boundary.
token_receiver() ->
    receive _Message -> erlang:seq_trace_info(label) end.
