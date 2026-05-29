%% B1b acceptance fixture: boot an OTP application whose start/2 spawns a real
%% supervisor that blocks-then-acks, through the application_master protocol.
%%
%% This is the load-bearing B1b test: it proves that an application callback
%% whose start/2 SPAWNS a supervisor and BLOCKS on the spawned child's init ack
%% boots to {ok, SupPid} -- i.e. the callback's blocking receive parked and
%% resumed without faulting, which B1's synchronous apply_fun re-entry could
%% not do.
%%
%% Steps:
%%   1. application:load/1 with an inline {application, Name, Keys} resource
%%      whose `mod` is {b1b_sup_app, []} (the spawning callback).
%%   2. application_controller:start_application/2 -- DREAM redirects the
%%      caller into dreamvm_app_master:boot/4, which spawns the master that
%%      runs b1b_sup_app:start/2 (= g1_supervisor:start_link/0). The supervisor
%%      boot parks/resumes; the master records {ok, SupPid} and acks. Returns
%%      ok.
%%   3. application:which_applications/0 -- must list b1b_sup_app as running.
%%   4. application:stop/1 + which_applications/0 -- the app is deregistered.
%%
%% Returns `pass` when every step matches, or a {fail, Step, Got} tuple.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/kernel/src/application.erl (load/1,
%%     which_applications/0, stop/1 -> application_controller:*)
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%     (load_application/1, start_application/2 -> application_master:start_link)
%%   ~/github/erlang/otp/lib/kernel/src/application_master.erl (init/3, start_it)
-module(b1b_app_driver).
-export([run/0]).

app_resource() ->
    {application, b1b_sup_app, [
        {description, "B1b spawning-supervisor boot fixture"},
        {vsn, "1.0.0"},
        {applications, []},
        {env, []},
        {mod, {b1b_sup_app, []}}
    ]}.

run() ->
    case application:load(app_resource()) of
        ok -> step_start();
        Other -> {fail, load, Other}
    end.

step_start() ->
    case application_controller:start_application(b1b_sup_app, permanent) of
        ok -> step_which();
        Other -> {fail, start, Other}
    end.

step_which() ->
    Apps = application:which_applications(),
    case lists:keyfind(b1b_sup_app, 1, Apps) of
        {b1b_sup_app, _Descr, _Vsn} -> step_stop();
        Other -> {fail, which, Other}
    end.

step_stop() ->
    ok = application:stop(b1b_sup_app),
    Apps = application:which_applications(),
    case lists:keyfind(b1b_sup_app, 1, Apps) of
        false -> pass;
        Other -> {fail, stop, Other}
    end.
