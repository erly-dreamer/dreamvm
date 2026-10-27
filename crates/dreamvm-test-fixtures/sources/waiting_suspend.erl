%% A process already parked in an unbounded receive remains held across nested
%% suspend_process/1 calls. Messages and a monitor DOWN accepted under the hold
%% stay ordered in its mailbox and run only after the suspender's last matching
%% resume_process/1. A system garbage collection and an untrappable exit remain
%% scheduler-owned signal work: the GC completes under the hold against the
%% parked worker's full live state (a heap payload built before parking must
%% survive it verbatim), while `kill` terminates a separate suspended target
%% without first resuming its BEAM code.
%%
%% The original run uses an unbounded receive. The remaining-duration control
%% also follows OTP process_SUITE:suspend_process_pausing_proc_timer_aux: a
%% real two-second receive is held for five seconds, then must retain enough
%% time to accept a message one second after the final hold is released.
%%
%% OTP authority:
%%   erts/emulator/beam/erl_process.c
%%     erts_internal_suspend_process_2, resume_process_1,
%%     erts_process_state2status
%%   erts/emulator/beam/erl_proc_sig_queue.c
%%     ERTS_MON_TYPE_SUSPEND demonitor handling,
%%     erts_proc_sig_handle_incoming, execute_sys_tasks
-module(waiting_suspend).
-export([run/0, timer_refs_run/0, remaining_timer_run/0, moved_timer_run/0, worker/2, parked_worker/1, watched/0, traced_wait/1, traced_compound_wait/1, traced_dynamic_wait/1, token_receiver/0]).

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

traced_compound_wait(Target) ->
    erlang:seq_trace(label, {compound, [7, 8, 9]}),
    Target ! token_seed,
    receive stop -> ok end.

traced_dynamic_wait(Target) ->
    erlang:seq_trace(label, {compound, [7, 8, Target]}),
    Target ! token_seed,
    receive stop -> ok end.

%% Observe the token installed by the actual selected receive boundary.
token_receiver() ->
    receive _Message -> erlang:seq_trace_info(label) end.

%% Direct-PID BIF timers belong to the recipient cohort, including when another
%% process creates them. Pausing retires their readable refs; name-addressed
%% timers still resolve and deliver under the hold. A bounded controller wait
%% lets zero-delay callbacks settle; refs and mailbox state supply the verdict.
timer_refs_run() ->
    Parent = self(),
    P = spawn(fun() ->
        Parent ! {timer_ready, self()},
        receive named_delivery ->
            receive direct_during -> Parent ! timer_delivered end
        end,
        receive stop -> ok end
    end),
    receive {timer_ready, P} -> ok end,
    true = register(suspend_timer_target, P),
    Old = erlang:start_timer(60000, P, direct_before),
    true = erlang:suspend_process(P),
    true = erlang:suspend_process(P),
    OldPaused = erlang:read_timer(Old) =:= false,
    OldCancel = erlang:cancel_timer(Old) =:= false,
    New = erlang:send_after(0, P, direct_during),
    NewPaused = erlang:read_timer(New) =:= false,
    _ = erlang:send_after(0, suspend_timer_target, named_delivery),
    receive after 50 -> ok end,
    {messages, Messages} = process_info(P, messages),
    NamedDelivered = lists:member(named_delivery, Messages),
    DirectHeld = not lists:member(direct_during, Messages),
    true = erlang:resume_process(P),
    {status, Nested} = process_info(P, status),
    StillPaused = erlang:read_timer(New) =:= false,
    true = erlang:resume_process(P),
    InvalidAfter = erlang:read_timer(Old) =:= false,
    FinalDelivery = receive timer_delivered -> delivered after 5000 -> missing end,
    exit(P, kill),

    Q = spawn(fun() ->
        Parent ! {exit_timer_ready, self()},
        receive exit_tick -> Parent ! exit_timer_delivered end
    end),
    receive {exit_timer_ready, Q} -> ok end,
    {Suspender, Monitor} = spawn_monitor(fun() ->
        true = erlang:suspend_process(Q),
        true = erlang:suspend_process(Q),
        Parent ! exit_timer_held,
        receive finish -> ok end
    end),
    receive exit_timer_held -> ok end,
    _ = erlang:send_after(0, Q, exit_tick),
    receive after 50 -> ok end,
    {messages, ExitMessages} = process_info(Q, messages),
    ExitHeld = not lists:member(exit_tick, ExitMessages),
    exit(Suspender, kill),
    receive {'DOWN', Monitor, process, Suspender, killed} -> ok end,
    ExitDelivery = receive exit_timer_delivered -> delivered after 5000 -> missing end,
    {OldPaused, OldCancel, NewPaused, NamedDelivered, DirectHeld, Nested,
     StillPaused, InvalidAfter, FinalDelivery, ExitHeld, ExitDelivery}.

%% The elapsed lower bound accompanies the exact continued result. It is not
%% a scheduling speed claim; both engines run the same bounded timeout law.
remaining_timer_run() -> {remaining(nested), remaining(suspender_exit)}.
remaining(Release) ->
    Parent = self(),
    {P, Watch} = spawn_monitor(fun() ->
        Parent ! {ready,self()},
        Result = receive go -> continued after 2000 -> expired end,
        Parent ! {result,self(),Result},
        receive stop -> ok end
    end),
    receive {ready,P} -> ok after 5000 -> error(no_ready) end,
    waiting = await_status(P,waiting,1000),
    {Holder,HolderWatch} = case Release of
        nested ->
            true = erlang:suspend_process(P), true = erlang:suspend_process(P),
            {self(),none};
        suspender_exit ->
            H = spawn_monitor(fun() ->
                true = erlang:suspend_process(P), true = erlang:suspend_process(P),
                Parent ! {held,self()}, receive finish -> ok end
            end),
            receive {held,HPid} when HPid =:= element(1,H) -> ok end,
            H
    end,
    receive after 5000 -> ok end,
    {status,suspended} = process_info(P,status),
    Held = receive {result,P,R0} -> R0 after 0 -> held end,
    Partial = case Release of
        nested ->
            true = erlang:resume_process(P),
            {status,FirstStatus} = process_info(P,status), FirstStatus;
        suspender_exit -> suspended
    end,
    Started = erlang:monotonic_time(millisecond),
    case Release of
        nested -> true = erlang:resume_process(P);
        suspender_exit ->
            exit(Holder,kill),
            receive {'DOWN',HolderWatch,process,Holder,killed} -> ok end
    end,
    receive after 1000 -> ok end,
    P ! go,
    Result = receive {result,P,R1} -> R1 after 5000 -> missing end,
    Remaining = erlang:monotonic_time(millisecond) - Started >= 1000,
    P ! stop,
    Down = receive {'DOWN',Watch,process,P,Reason} -> Reason after 5000 -> missing end,
    {Held,Partial,Result,Remaining,Down}.

%% Binding moves a recipient after its original timer is armed. The readable
%% reference still names its old wheel, while suspension is handled at the
%% new home. One scheduler exercises the same source without a physical move.
moved_timer_run() ->
    Parent = self(),
    Destination = erlang:min(2, erlang:system_info(schedulers_online)),
    P = spawn(fun() ->
        _ = erlang:process_flag(scheduler, 1),
        Parent ! {move_ready, self()},
        receive fired -> Parent ! {fired, self()} end,
        receive move -> ok end,
        _ = erlang:process_flag(scheduler, Destination),
        Parent ! {moved, self()},
        receive during_hold -> Parent ! {moved_delivery, self()} end,
        receive stop -> ok end
    end),
    receive {move_ready, P} -> ok after 5000 -> error(no_ready) end,
    Fired = erlang:send_after(0, P, fired),
    receive {fired, P} -> ok after 5000 -> error(no_fire) end,
    Canceled = erlang:send_after(60000, P, canceled),
    true = is_integer(erlang:cancel_timer(Canceled)),
    Old = erlang:start_timer(60000, P, old_home),
    true = is_integer(erlang:read_timer(Old)),
    P ! move,
    receive {moved, P} -> ok after 5000 -> error(no_move) end,
    true = erlang:suspend_process(P),
    InvalidOld = erlang:read_timer(Old) =:= false,
    InvalidFired = erlang:read_timer(Fired) =:= false,
    InvalidCanceled = erlang:read_timer(Canceled) =:= false,
    Held = erlang:send_after(0, P, during_hold),
    InvalidHeld = erlang:read_timer(Held) =:= false,
    true = erlang:resume_process(P),
    Delivery = receive {moved_delivery, P} -> delivered after 5000 -> missing end,
    StillInvalid = erlang:read_timer(Old) =:= false,
    {messages, Messages} = erlang:process_info(P, messages),
    NoRevived = not lists:member(fired, Messages)
        andalso not lists:member(canceled, Messages),
    exit(P, kill),
    {InvalidOld, InvalidFired, InvalidCanceled, InvalidHeld, Delivery,
     StillInvalid, NoRevived}.
