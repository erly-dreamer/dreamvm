%% G5 acceptance driver: one_for_all supervisor strategy.
%%
%% Verifies that when one child crashes, the supervisor restarts ALL children.
%%
%% Protocol:
%%   1. supervisor:start_link/2 -> {ok, SupPid}.
%%   2. supervisor:which_children/1 -> [{counter_a, PidA1, ...}, {counter_b, PidB1, ...}].
%%   3. exit(PidA1, kill)  -- crash child A only.
%%   4. Poll which_children until BOTH pids differ from the originals.
%%      If one_for_all: PidA2 =/= PidA1 AND PidB2 =/= PidB1.
%%      If one_for_one: PidB would be unchanged -- that would be a bug.
%%   5. return pass.
%%
%% OTP citations:
%%   supervisor.erl:restart/4 (one_for_all arm)  lib/stdlib/src/supervisor.erl
%%   restart_multiple_children/3                 lib/stdlib/src/supervisor.erl
-module(g5_one_for_all_driver).
-export([run/0]).

run() ->
    {ok, SupPid} = g5_one_for_all_sup:start_link(),
    Children1 = supervisor:which_children(SupPid),
    PidA1 = child_pid(counter_a, Children1),
    PidB1 = child_pid(counter_b, Children1),
    true = is_pid(PidA1),
    true = is_pid(PidB1),
    %% Crash child A. one_for_all => supervisor must also restart child B.
    exit(PidA1, kill),
    %% Wait until BOTH children have new pids.
    {PidA2, PidB2} = wait_for_all_restart(SupPid, PidA1, PidB1, 100),
    true = is_pid(PidA2),
    true = is_pid(PidB2),
    true = (PidA2 =/= PidA1),
    true = (PidB2 =/= PidB1),
    pass.

child_pid(Id, Children) ->
    case lists:keyfind(Id, 1, Children) of
        {Id, Pid, worker, _} -> Pid;
        false -> error({child_not_found, Id})
    end.

wait_for_all_restart(_SupPid, _OldA, _OldB, 0) ->
    error(restart_timeout);
wait_for_all_restart(SupPid, OldA, OldB, N) ->
    Children = supervisor:which_children(SupPid),
    NewA = child_pid(counter_a, Children),
    NewB = child_pid(counter_b, Children),
    case is_pid(NewA) andalso is_pid(NewB)
             andalso NewA =/= OldA
             andalso NewB =/= OldB of
        true  -> {NewA, NewB};
        false ->
            erlang:yield(),
            wait_for_all_restart(SupPid, OldA, OldB, N - 1)
    end.
