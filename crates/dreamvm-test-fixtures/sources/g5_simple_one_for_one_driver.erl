%% G5 acceptance driver: simple_one_for_one supervisor strategy.
%%
%% Verifies:
%%   1. supervisor starts with zero children (template is not auto-started).
%%   2. supervisor:start_child/2 spawns a new dynamic worker.
%%   3. Crashing a dynamic worker causes the supervisor to restart it
%%      (the new pid is different from the old one).
%%
%% Protocol:
%%   1. g5_simple_one_for_one_sup:start_link/0 -> {ok, SupPid}.
%%   2. supervisor:which_children/1 -> [] (no pre-started children).
%%   3. supervisor:start_child(SupPid, []) -> {ok, Pid1}.
%%   4. exit(Pid1, kill).
%%   5. Poll: wait until a child pid appears that is =/= Pid1.
%%   6. return pass.
%%
%% OTP citations:
%%   supervisor:start_child/2  -- lib/stdlib/src/supervisor.erl
%%   supervisor.erl:handle_call({start_child, EArgs}, ...)
%%   supervisor.erl:restart/4 (simple_one_for_one arm)
-module(g5_simple_one_for_one_driver).
-export([run/0]).

run() ->
    {ok, SupPid} = g5_simple_one_for_one_sup:start_link(),
    %% No pre-started children for simple_one_for_one.
    [] = supervisor:which_children(SupPid),
    %% Dynamically spawn a worker.
    {ok, Pid1} = supervisor:start_child(SupPid, []),
    true = is_pid(Pid1),
    %% Crash the dynamic worker.
    exit(Pid1, kill),
    %% Wait for the supervisor to restart it (new pid).
    Pid2 = wait_for_dynamic_restart(SupPid, Pid1, 100),
    true = is_pid(Pid2),
    true = (Pid2 =/= Pid1),
    pass.

%% Poll which_children/1 until the running child pid changes from OldPid.
%% For simple_one_for_one, which_children/1 returns all dynamic children
%% as [{undefined, Pid, worker, _}] entries.
wait_for_dynamic_restart(_SupPid, _OldPid, 0) ->
    error(restart_timeout);
wait_for_dynamic_restart(SupPid, OldPid, N) ->
    Children = supervisor:which_children(SupPid),
    case [Pid || {_, Pid, worker, _} <- Children, is_pid(Pid), Pid =/= OldPid] of
        [NewPid | _] -> NewPid;
        [] ->
            erlang:yield(),
            wait_for_dynamic_restart(SupPid, OldPid, N - 1)
    end.
