%% Task #54 acceptance fixture: application:stop/1 actually tears the
%% supervision tree down (master + top supervisor + children all die), not just
%% deregisters the controller record.
%%
%% This is the failing-before-fix test for gap (1): pre-fix, stop/1 only called
%% application_controller:stop_application (removing the `running` record) and
%% left the application master, its top supervisor, and every gen_server /
%% ETS-owning process / socket under it ALIVE -- a process and resource leak per
%% stop/start cycle. The existing b1b_app_driver only checked
%% which_applications, so it could not catch this.
%%
%% Steps:
%%   1. Boot b1b_teardown_app, whose start/2 spawns a one_for_one supervisor
%%      (g1_supervisor_drv, a g1_counter gen_server child) and registers the
%%      supervisor as `b1b_top_sup` so we can reach it from here.
%%   2. Find the child pid via supervisor:which_children/1.
%%   3. Monitor BOTH the top supervisor and the child gen_server.
%%   4. application:stop/1.
%%   5. Both must deliver {'DOWN', _, process, Pid, _} -- proving the tree died.
%%      (OTP supervisor shutdown exits children with `shutdown`; we accept any
%%      reason so the test asserts death, not the exact teardown reason.)
%%
%% Returns `pass` when both deaths are observed, or a {fail, Step, Got} tuple.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%     handle_call({stop_application, ...}) -> spawn_stopper ->
%%     application_master:stop/1 (line 856, 1451, 1470).
%%   ~/github/erlang/otp/lib/kernel/src/application_master.erl
%%     stop/1 (line 67) -> handle_msg({stop, ...}) -> terminate/2 (line 227, 238)
%%     -- shuts the top supervisor (terminate_child) before exiting.
-module(b1b_teardown_driver).
-export([run/0]).

app_resource() ->
    {application, b1b_teardown_app, [
        {description, "Task 54 teardown fixture"},
        {vsn, "1.0.0"},
        {applications, []},
        {env, []},
        {mod, {b1b_teardown_app, []}}
    ]}.

run() ->
    case application:load(app_resource()) of
        ok -> step_start();
        Other -> {fail, load, Other}
    end.

step_start() ->
    case application_controller:start_application(b1b_teardown_app, permanent) of
        ok -> step_find_child();
        Other -> {fail, start, Other}
    end.

step_find_child() ->
    case whereis(b1b_top_sup) of
        SupPid when is_pid(SupPid) ->
            case supervisor:which_children(SupPid) of
                [{counter, ChildPid, worker, _}] when is_pid(ChildPid) ->
                    step_monitor_and_stop(SupPid, ChildPid);
                Other ->
                    {fail, which_children, Other}
            end;
        Other ->
            {fail, whereis_sup, Other}
    end.

step_monitor_and_stop(SupPid, ChildPid) ->
    SupRef = erlang:monitor(process, SupPid),
    ChildRef = erlang:monitor(process, ChildPid),
    ok = application:stop(b1b_teardown_app),
    %% Both the supervisor and its child must die as a result of the stop.
    case await_down(SupRef, SupPid) of
        ok ->
            case await_down(ChildRef, ChildPid) of
                ok -> pass;
                Other -> {fail, child_down, Other}
            end;
        Other ->
            {fail, sup_down, Other}
    end.

await_down(Ref, Pid) ->
    receive
        {'DOWN', Ref, process, Pid, _Reason} -> ok
    after 5000 ->
        timeout
    end.
