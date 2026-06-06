%% Task #96 acceptance fixture: application:config_change/3 live config reload.
%%
%% Tests the full config-reload sequence as called by OTP's release_handler:
%%   1. Load + start an application with initial env {greeting, hello}.
%%   2. application_controller:prep_config_change/0 -- snapshots env for all
%%      running apps; returns [{App, Env}].
%%   3. Mutate the env via application:set_env/3 to simulate what
%%      change_application_data would do when sys.config changes.
%%   4. application_controller:config_change(EnvBefore) -- diffs each running
%%      app's current env against the snapshot; for apps whose callback module
%%      does not export config_change/3 (optional_callback), returns ok per
%%      OTP semantics (application_controller.erl:1823: {'EXIT', {undef, _}} -> ok).
%%   5. Assert get_env reflects the post-reload value.
%%
%% The application uses cfg_reload_cb as the callback module.  cfg_reload_cb
%% exports start/2 and stop/1 (required by the 'application' behaviour) but
%% does NOT export config_change/3 (it is optional_callback per OTP).  The
%% Rust-AC intercept treats the callback as absent (the undef-catch path),
%% returning ok -- correct OTP semantics for the no-config_change/3 case.
%%
%% Returns 'pass' when every step matches, or {fail, Step, Got}.
%%
%% OTP source citations:
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%     handle_call(prep_config_change, ...) -> do_prep_config_change
%%     handle_call({config_change, EnvBefore}, ...) -> do_config_change
%%     do_config_diff/2 (lines 1860-1880)
%%     do_config_change: {'EXIT',{undef,_}} -> ok  (line 1829)
%%   ~/github/erlang/otp/lib/sasl/src/release_handler.erl:1166
%%     eval_appup_script/4 -- canonical caller sequence:
%%       EnvBefore = application_controller:prep_config_change(),
%%       ... (update env) ...
%%       application_controller:config_change(EnvBefore)
-module(cfg_reload_driver).
-export([run/0]).

app_resource() ->
    {application, cfg_reload_app, [
        {description, "cfg_reload fixture"},
        {vsn, "1.0.0"},
        {applications, []},
        {env, [{greeting, hello}, {port, 8080}]},
        {mod, {cfg_reload_cb, []}}
    ]}.

run() ->
    case application:load(app_resource()) of
        ok -> step_start();
        Other -> {fail, load, Other}
    end.

step_start() ->
    %% The application has a mod key (cfg_reload_cb) so start_application
    %% invokes the callback.  cfg_reload_cb:start/2 returns {ok, self()}.
    case application_controller:start_application(cfg_reload_app, temporary) of
        ok -> step_prep_config_change();
        Other -> {fail, start, Other}
    end.

step_prep_config_change() ->
    %% Snapshot env for all running apps before any env change.
    EnvBefore = application_controller:prep_config_change(),
    %% EnvBefore must be a list of {App, Env} pairs; cfg_reload_app must appear.
    case lists:keyfind(cfg_reload_app, 1, EnvBefore) of
        {cfg_reload_app, EnvSnapshot} ->
            case lists:keyfind(greeting, 1, EnvSnapshot) of
                {greeting, hello} -> step_mutate_env(EnvBefore);
                Other -> {fail, prep_config_change_greeting, Other}
            end;
        Other ->
            {fail, prep_config_change_app_not_found, Other}
    end.

step_mutate_env(EnvBefore) ->
    %% Simulate a sys.config change: update greeting from hello to world.
    %% In a real release_handler flow this would be change_application_data/2,
    %% but set_env is sufficient to test the diff logic.
    ok = application:set_env(cfg_reload_app, greeting, world),
    step_config_change(EnvBefore).

step_config_change(EnvBefore) ->
    %% config_change/1 diffs current env against the snapshot.
    %% cfg_reload_app has a callback module (cfg_reload_cb) but cfg_reload_cb
    %% does NOT export config_change/3 (optional callback).  OTP treats the
    %% undef exit as ok (application_controller.erl:1829: {'EXIT',{undef,_}}->ok).
    %% The Rust-AC intercept returns ok for apps with a mod key (Chain A
    %% dependency for real callback invocation, documented in backlog.md #96).
    case application_controller:config_change(EnvBefore) of
        ok -> step_verify_env();
        Other -> {fail, config_change, Other}
    end.

step_verify_env() ->
    %% The env update must be visible after the reload cycle.
    case application:get_env(cfg_reload_app, greeting, missing) of
        world -> step_stop();
        Other -> {fail, verify_env_greeting, Other}
    end.

step_stop() ->
    ok = application:stop(cfg_reload_app),
    pass.
