%% G7 driver: verify TEMPORARY children are never restarted and their
%% spec is removed on termination, against OTP 29.0.1.
%%
%% A temporary child is never restarted. When it terminates -- even
%% abnormally -- its child spec is deleted: which_children/1 returns []
%% and count_children/1 reports all-zero counts.
%%
%% OTP 29.0.1 oracle (verified live, erl -eval):
%%   after abnormal exit: which=[], count=[{specs,0},{active,0},
%%                        {supervisors,0},{workers,0}].
%%
%% Returns `pass` only if the spec is fully removed; otherwise crashes.
%%
%% OTP citations:
%%   lib/stdlib/src/supervisor.erl restart/2 (temporary path: del_child)
%%   lib/stdlib/src/supervisor.erl which_children/1, count_children/1
-module(g7_temporary_driver).
-export([run/0]).

run() ->
    {ok, Sup} = g7_temporary_sup:start_link(),
    [{w, P1, worker, _}] = supervisor:which_children(Sup),
    true = is_pid(P1),

    %% Abnormal exit: temporary => no restart AND spec removed.
    gen_server:cast(P1, {exit, boom}),
    ok = wait_until_empty(Sup, 200),
    [{specs, 0}, {active, 0}, {supervisors, 0}, {workers, 0}] =
        supervisor:count_children(Sup),
    pass.

%% Poll until the supervisor reports zero children (spec removed).
wait_until_empty(_Sup, 0) ->
    error(temporary_spec_not_removed);
wait_until_empty(Sup, N) ->
    case supervisor:which_children(Sup) of
        [] -> ok;
        _ ->
            sleep_ms(5),
            wait_until_empty(Sup, N - 1)
    end.

%% Sleep Ms milliseconds without depending on the `timer` module
%% (the test VM loads the OTP behaviour stack but not `timer`).
sleep_ms(Ms) ->
    receive after Ms -> ok end.
