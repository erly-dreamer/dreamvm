%% G1d acceptance driver: end-to-end supervisor lifecycle.
%%
%% Exercises the supervisor restart machinery:
%%   1. supervisor:start_link/2 with g1_supervisor as callback module
%%        -> {ok, SupPid}
%%   2. supervisor:which_children/1
%%        -> [{Id, Pid1, worker, [Mod]}]
%%   3. exit(Pid1, kill)
%%   4. Brief settle (gen_server:call/3 with a short timeout on a probe)
%%   5. supervisor:which_children/1
%%        -> [{Id, Pid2, worker, [Mod]}] with Pid2 =/= Pid1
%%
%% Returns the atom `pass` on success.
%%
%% OTP citation:
%%   supervisor:start_link/2     in lib/stdlib/src/supervisor.erl
%%   supervisor:which_children/1 in the same file
%%   one_for_one restart strategy: parent crashes -> single child restart
-module(g1d_sup_driver).
-export([run/0]).

run() ->
    {ok, SupPid} = g1_supervisor_drv:start_link(),
    Children1 = supervisor:which_children(SupPid),
    [{counter, Pid1, worker, _Mods1}] = Children1,
    true = is_pid(Pid1),
    %% Crash the worker. one_for_one => supervisor restarts it.
    exit(Pid1, kill),
    %% Wait for restart: poll which_children until the Pid differs.
    Pid2 = wait_for_restart(SupPid, Pid1, 50),
    true = is_pid(Pid2),
    true = (Pid1 =/= Pid2),
    pass.

wait_for_restart(_SupPid, _OldPid, 0) ->
    error(restart_timeout);
wait_for_restart(SupPid, OldPid, N) ->
    case supervisor:which_children(SupPid) of
        [{counter, NewPid, worker, _}] when is_pid(NewPid), NewPid =/= OldPid ->
            NewPid;
        _ ->
            %% Yield + retry. No timer:sleep dependency.
            erlang:yield(),
            wait_for_restart(SupPid, OldPid, N - 1)
    end.
