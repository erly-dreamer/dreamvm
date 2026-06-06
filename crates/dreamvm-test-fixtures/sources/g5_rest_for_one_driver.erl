%% G5 acceptance driver: rest_for_one supervisor strategy.
%%
%% Verifies that when the middle child (counter_b) crashes:
%%   - counter_a (predecessor) keeps its original pid.
%%   - counter_b (crashed) gets a new pid.
%%   - counter_c (successor) gets a new pid (terminated and re-started).
%%
%% Protocol:
%%   1. supervisor:start_link/2 -> {ok, SupPid}.
%%   2. Record PidA1, PidB1, PidC1 via which_children/1.
%%   3. exit(PidB1, kill).
%%   4. Poll which_children until PidB2 =/= PidB1 AND PidC2 =/= PidC1.
%%   5. Assert PidA is UNCHANGED: PidA2 =:= PidA1.
%%   6. return pass.
%%
%% OTP citations:
%%   supervisor.erl:restart/4 (rest_for_one arm) lib/stdlib/src/supervisor.erl
%%   supervisor.erl:split_child/2                lib/stdlib/src/supervisor.erl
-module(g5_rest_for_one_driver).
-export([run/0]).

run() ->
    {ok, SupPid} = g5_rest_for_one_sup:start_link(),
    Children1 = supervisor:which_children(SupPid),
    PidA1 = child_pid(counter_a, Children1),
    PidB1 = child_pid(counter_b, Children1),
    PidC1 = child_pid(counter_c, Children1),
    true = is_pid(PidA1),
    true = is_pid(PidB1),
    true = is_pid(PidC1),
    %% Crash the middle child.
    exit(PidB1, kill),
    %% Wait until counter_b and counter_c both have new pids.
    {PidA2, PidB2, PidC2} = wait_for_rest_restart(SupPid, PidA1, PidB1, PidC1, 100),
    %% counter_a must not have restarted (rest_for_one leaves predecessors).
    true = (PidA2 =:= PidA1),
    true = is_pid(PidB2),
    true = is_pid(PidC2),
    true = (PidB2 =/= PidB1),
    true = (PidC2 =/= PidC1),
    pass.

child_pid(Id, Children) ->
    case lists:keyfind(Id, 1, Children) of
        {Id, Pid, worker, _} -> Pid;
        false -> error({child_not_found, Id})
    end.

wait_for_rest_restart(_SupPid, _OldA, _OldB, _OldC, 0) ->
    error(restart_timeout);
wait_for_rest_restart(SupPid, OldA, OldB, OldC, N) ->
    Children = supervisor:which_children(SupPid),
    NewA = child_pid(counter_a, Children),
    NewB = child_pid(counter_b, Children),
    NewC = child_pid(counter_c, Children),
    case is_pid(NewB) andalso is_pid(NewC)
             andalso NewB =/= OldB
             andalso NewC =/= OldC of
        true  -> {NewA, NewB, NewC};
        false ->
            erlang:yield(),
            wait_for_rest_restart(SupPid, OldA, OldB, OldC, N - 1)
    end.
