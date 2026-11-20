%% G7 driver: verify auto_shutdown => any_significant against OTP 29.0.1.
%%
%% The supervisor has a significant transient child `sig` and an ordinary
%% permanent child. When `sig` exits NORMALLY (a transient child is not
%% restarted on a normal exit), auto_shutdown=any_significant fires: the
%% supervisor terminates itself with reason `shutdown`, taking the
%% ordinary child down too.
%%
%% The driver links to the supervisor (start_link), traps exits so the
%% supervisor's `shutdown` arrives as a message rather than killing the
%% driver, monitors the supervisor, triggers the significant child's
%% normal exit, and asserts the supervisor goes DOWN with `shutdown`.
%%
%% OTP 29.0.1 oracle (verified live, erl -eval):
%%   significant child normal exit -> supervisor DOWN reason `shutdown`.
%%
%% Returns `pass` on the expected `shutdown`; crashes on any other
%% reason or on timeout (supervisor stayed alive => auto_shutdown bug).
%%
%% OTP citations:
%%   lib/stdlib/src/supervisor.erl auto_shutdown / significant / shutdown
-module(g7_auto_shutdown_driver).
-export([run/0]).

run() ->
    process_flag(trap_exit, true),
    {ok, Sup} = g7_auto_shutdown_sup:start_link(),
    Ref = erlang:monitor(process, Sup),
    PSig = significant_pid(Sup),

    %% Significant transient child exits normally => not restarted =>
    %% auto_shutdown any_significant terminates the supervisor.
    gen_server:cast(PSig, {exit, normal}),
    receive
        {'DOWN', Ref, process, Sup, shutdown} ->
            pass;
        {'DOWN', Ref, process, Sup, Other} ->
            erlang:error({unexpected_supervisor_exit_reason, Other})
    after 5000 ->
        error(supervisor_did_not_auto_shutdown)
    end.

%% Pid of the `sig` child.
significant_pid(Sup) ->
    Children = supervisor:which_children(Sup),
    {sig, Pid, worker, _} = lists:keyfind(sig, 1, Children),
    true = is_pid(Pid),
    Pid.
