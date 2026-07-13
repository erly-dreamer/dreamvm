%% OTP application-controller lifecycle fixture.
%%
%% Exercises the public application API with an inline resource term:
%%   1. application:load/1 with an inline {application, Name, Keys} resource
%%      term, avoiding any dependency on a filesystem .app file.
%%   2. application_controller:start_application/2 starts b1_simple_app.
%%   3. application:which_applications/0 -- must list b1_simple_app as running.
%%   4. application:get_env/3 -- must read a value seeded from the .app env.
%%   5. application:get_all_env/1 -- must list the seeded {greeting, hello}.
%%   6. application:get_key/2 -- must read a static .app key (vsn).
%%   7. application:stop/1 + which_applications/0 -- the app is deregistered.
%%
%% Returns `pass` when every step matches, or a `{fail, Step, Got}` tuple.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/kernel/src/application.erl (load/1,
%%     which_applications/0, get_env/3, stop/1 -> application_controller:*)
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%     (load_application/1, start_application/2, which_applications/0,
%%      get_env/3 over ac_tab, stop_application/1)
-module(b1_app_driver).
-export([run/0]).

app_resource() ->
    {application, b1_simple_app, [
        {description, "B1 boot fixture"},
        {vsn, "1.0.0"},
        {applications, []},
        {env, [{greeting, hello}]},
        {mod, {b1_simple_app, []}}
    ]}.

run() ->
    case application:load(app_resource()) of
        ok -> step_start();
        Other -> {fail, load, Other}
    end.

step_start() ->
    case application_controller:start_application(b1_simple_app, temporary) of
        ok -> step_which();
        Other -> {fail, start, Other}
    end.

step_which() ->
    Apps = application:which_applications(),
    case lists:keyfind(b1_simple_app, 1, Apps) of
        {b1_simple_app, _Descr, _Vsn} -> step_env();
        Other -> {fail, which, Other}
    end.

step_env() ->
    case application:get_env(b1_simple_app, greeting, missing) of
        hello -> step_all_env();
        Other -> {fail, env, Other}
    end.

step_all_env() ->
    Env = application:get_all_env(b1_simple_app),
    case lists:keyfind(greeting, 1, Env) of
        {greeting, hello} -> step_key();
        Other -> {fail, all_env, Other}
    end.

step_key() ->
    case application:get_key(b1_simple_app, vsn) of
        {ok, "1.0.0"} -> step_stop();
        Other -> {fail, key, Other}
    end.

step_stop() ->
    ok = application:stop(b1_simple_app),
    Apps = application:which_applications(),
    case lists:keyfind(b1_simple_app, 1, Apps) of
        false -> pass;
        Other -> {fail, stop, Other}
    end.
