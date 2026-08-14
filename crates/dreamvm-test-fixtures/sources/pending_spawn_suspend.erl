%% A child is visible to its parent before its first scheduler slot. A suspend
%% taken in that interval must survive activation: the child remains suspended,
%% runs no code, and starts only after the matching resume.
%%
%% Run with one scheduler so the parent cannot be preempted between spawn/3 and
%% suspend_process/1. OTP's authority is `erts_internal_suspend_process_2` and
%% `resume_process_1` in erts/emulator/beam/erl_process.c.
-module(pending_spawn_suspend).
-export([run/0, child/1]).

run() ->
    Parent = self(),
    Child = spawn(?MODULE, child, [Parent]),
    Monitor = erlang:monitor(process, Child),
    true = erlang:suspend_process(Child),
    BeforeActivation = status(Child),

    %% Park the parent so the spawn-intent drain installs the child's execution
    %% state. The suspended child must receive no runnable slot in that drain.
    receive after 1 -> ok end,
    AfterActivation = status(Child),
    Held = receive
               {started, Child} -> ran_while_suspended
           after 0 -> held
           end,

    true = erlang:resume_process(Child),
    Started = receive
                  {started, Child} -> started
              after 5000 -> start_timeout
              end,
    Parked = await_status(Child, waiting, 1000),
    Child ! stop,
    Exit = receive
               {'DOWN', Monitor, process, Child, Reason} -> Reason
           after 5000 -> exit_timeout
           end,
    CurrentFunction = same_slot_current_function(),
    {BeforeActivation, AfterActivation, Held, Started, Parked, Exit,
     CurrentFunction}.

child(Parent) ->
    Parent ! {started, self()},
    receive stop -> ok end.

%% Resume and inspect before the parent yields its +S 1 scheduler slot. The
%% process-info request must stay parked until spawn activation seats the
%% child's execution frame, then report that frame instead of the taskless
%% fallback.
same_slot_current_function() ->
    {Child, Monitor} = spawn_monitor(timer, sleep, [5000]),
    true = erlang:suspend_process(Child),
    true = erlang:resume_process(Child),
    CurrentFunction = case erlang:process_info(Child, current_function) of
                          {current_function, MFA} -> MFA;
                          undefined -> undefined
                      end,
    true = erlang:exit(Child, kill),
    receive
        {'DOWN', Monitor, process, Child, killed} -> CurrentFunction
    after 5000 ->
        current_function_cleanup_timeout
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
