%% G7 driver: verify the TRANSIENT restart matrix against OTP 29.0.1.
%%
%% A transient child is restarted ONLY on abnormal termination. The three
%% exit classes a transient child can take, and the supervisor's response:
%%
%%   1. normal exit   -> NO restart. The child spec is retained; the child
%%      becomes an `undefined` placeholder. which_children/1 lists
%%      {w, undefined, worker, [g7_exit_worker]} and count_children/1
%%      reports [{specs,1},{active,0},{supervisors,0},{workers,1}].
%%   2. shutdown exit -> NO restart (shutdown is normal-class, same as 1).
%%   3. abnormal exit -> RESTART. A fresh pid replaces the placeholder.
%%
%% Between steps the driver uses restart_child/2 to bring a stopped
%% placeholder back to a running child, exercising that API too.
%%
%% OTP 29.0.1 oracle (verified live, erl -eval):
%%   after normal stop: which=[{w,undefined,worker,[g7_exit_worker]}],
%%                      count=[{specs,1},{active,0},{supervisors,0},{workers,1}]
%%   after abnormal:    which lists a fresh running pid (active=1).
%%
%% Returns `pass` only if every step matches; otherwise crashes with a
%% tagged error naming the divergent step.
%%
%% OTP citations:
%%   lib/stdlib/src/supervisor.erl restart/2 (transient classification)
%%   lib/stdlib/src/supervisor.erl restart_child/2, which_children/1,
%%                                 count_children/1
-module(g7_transient_driver).
-export([run/0]).

run() ->
    {ok, Sup} = g7_transient_sup:start_link(),
    P1 = running_pid(Sup),

    %% Step 1: normal exit -> NO restart, placeholder retained.
    gen_server:cast(P1, {exit, normal}),
    ok = wait_until_undefined(Sup, 200),
    [{specs, 1}, {active, 0}, {supervisors, 0}, {workers, 1}] =
        supervisor:count_children(Sup),
    [{w, undefined, worker, [g7_exit_worker]}] =
        supervisor:which_children(Sup),

    %% Bring it back via restart_child/2.
    {ok, P2} = supervisor:restart_child(Sup, w),
    true = is_pid(P2),

    %% Step 2: shutdown exit -> NO restart (shutdown is normal-class).
    gen_server:cast(P2, {exit, shutdown}),
    ok = wait_until_undefined(Sup, 200),
    [{w, undefined, worker, [g7_exit_worker]}] =
        supervisor:which_children(Sup),

    {ok, P3} = supervisor:restart_child(Sup, w),
    true = is_pid(P3),

    %% Step 3: abnormal exit -> RESTART with a fresh pid.
    gen_server:cast(P3, {exit, boom}),
    P4 = wait_for_new_running(Sup, P3, 200),
    true = (P4 =/= P3),
    [{specs, 1}, {active, 1}, {supervisors, 0}, {workers, 1}] =
        supervisor:count_children(Sup),
    pass.

%% The single running child's pid (asserts exactly one running child).
running_pid(Sup) ->
    [{w, Pid, worker, _}] = supervisor:which_children(Sup),
    true = is_pid(Pid),
    Pid.

%% Poll until the child is the `undefined` placeholder (not restarted).
wait_until_undefined(_Sup, 0) ->
    error(child_did_not_become_undefined);
wait_until_undefined(Sup, N) ->
    case supervisor:which_children(Sup) of
        [{w, undefined, worker, _}] -> ok;
        _ ->
            sleep_ms(5),
            wait_until_undefined(Sup, N - 1)
    end.

%% Poll until a running child appears with a pid different from Old.
wait_for_new_running(_Sup, _Old, 0) ->
    error(child_did_not_restart);
wait_for_new_running(Sup, Old, N) ->
    case supervisor:which_children(Sup) of
        [{w, Pid, worker, _}] when is_pid(Pid), Pid =/= Old -> Pid;
        _ ->
            sleep_ms(5),
            wait_for_new_running(Sup, Old, N - 1)
    end.

%% Sleep Ms milliseconds without depending on the `timer` module
%% (the test VM loads the OTP behaviour stack but not `timer`).
sleep_ms(Ms) ->
    receive after Ms -> ok end.
