%% G4 acceptance driver: supervisor terminates when max restart intensity exceeded.
%%
%% OTP semantics verified against OTP-28 (supervisor.erl):
%%
%%   supervisor.erl:add_restart/1 -- intensity/period check.
%%   With intensity=2, period=5: two restarts are allowed within 5 seconds;
%%   a THIRD restart attempt within that window causes:
%%     {terminate, NState}
%%   returned from add_restart/1, leading to:
%%     {shutdown, del_child(Child, NState)}
%%   from restart/2, which terminates the supervisor with reason `shutdown`.
%%
%%   The supervisor also logs a report:
%%     errorContext: shutdown, reason: reached_max_restart_intensity
%%
%%   OTP docs: "if more than MaxR restarts occur within MaxT seconds, the
%%   supervisor terminates all child processes and then itself. The reason
%%   for the supervisor's own termination in that case will be `shutdown`."
%%
%% This driver:
%%   1. Start g4_max_restart_sup (intensity=2, period=5) -> {ok, SupPid}.
%%   2. Monitor SupPid.
%%   3. Kill child 1 -> supervisor restarts it (restart count = 1).
%%   4. Wait for child 2 to appear (yield-poll).
%%   5. Kill child 2 -> supervisor restarts it (restart count = 2).
%%   6. Wait for child 3 to appear (yield-poll).
%%   7. Kill child 3 -> supervisor attempts restart 3; intensity exceeded.
%%      Supervisor terminates with reason `shutdown`.
%%   8. Receive {'DOWN', Ref, process, SupPid, shutdown} -> return pass.
%%
%% OTP citations:
%%   supervisor:add_restart/1    -- lib/stdlib/src/supervisor.erl
%%   supervisor:restart/2        -- {terminate, _} -> {shutdown, _} path
-module(g4_max_restart_driver).
-export([run/0]).

run() ->
    %% supervisor:start_link/2 LINKS the supervisor to this driver. When the
    %% supervisor exits `shutdown` (intensity exceeded), that link delivers an
    %% exit signal to this process. A non-trapping process would itself die
    %% with reason `shutdown` (verified against OTP-28: a process linked to a
    %% process that `exit(shutdown)`s and is not trapping exits terminates with
    %% `shutdown`). We trap exits so the link signal arrives as an
    %% `{'EXIT', SupPid, shutdown}` message instead, letting us observe the
    %% supervisor's self-termination via the monitor DOWN.
    process_flag(trap_exit, true),
    {ok, SupPid} = g4_max_restart_sup:start_link(),
    Ref = erlang:monitor(process, SupPid),
    %% Kill 1: supervisor restarts -> restart count becomes 1.
    [{crasher, Pid1, worker, _}] = supervisor:which_children(SupPid),
    true = is_pid(Pid1),
    exit(Pid1, kill),
    %% Wait for the child to be restarted (pid changes).
    Pid2 = wait_for_new_child(SupPid, Pid1, 100),
    true = is_pid(Pid2),
    %% Kill 2: supervisor restarts -> restart count becomes 2 (at the limit).
    exit(Pid2, kill),
    %% Wait for the child to be restarted again.
    Pid3 = wait_for_new_child(SupPid, Pid2, 100),
    true = is_pid(Pid3),
    %% Kill 3: supervisor attempts restart; intensity exceeded; terminates.
    exit(Pid3, kill),
    %% Supervisor must terminate with reason `shutdown`.
    %% Use receive with a generous timeout so the scheduler has time to
    %% process the EXIT signal, run add_restart, and deliver the DOWN.
    receive
        {'DOWN', Ref, process, SupPid, shutdown} ->
            pass;
        {'DOWN', Ref, process, SupPid, OtherReason} ->
            erlang:error({unexpected_supervisor_exit_reason, OtherReason})
    after 5000 ->
        error(supervisor_did_not_terminate)
    end.

%% Poll supervisor:which_children/1 until the listed child pid differs
%% from OldPid (meaning a restart has occurred).
wait_for_new_child(_SupPid, _OldPid, 0) ->
    error(restart_timeout);
wait_for_new_child(SupPid, OldPid, N) ->
    case supervisor:which_children(SupPid) of
        [{crasher, NewPid, worker, _}] when is_pid(NewPid), NewPid =/= OldPid ->
            NewPid;
        _ ->
            erlang:yield(),
            wait_for_new_child(SupPid, OldPid, N - 1)
    end.
