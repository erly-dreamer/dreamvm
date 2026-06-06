%% Task #96 acceptance fixture v2: config_change/3 callback is INVOKED.
%%
%% Exercises the full config-reload sequence where the application module
%% DOES export config_change/3.  OTP's do_config_change (application_controller
%% .erl:1823) calls Mod:config_change(Changed, New, Removed) directly; this
%% driver verifies the callback fires with the correct diff args.
%%
%% Steps:
%%   1. Load cfg_reload_app_v2 with env [{greeting, hello}, {port, 8080}].
%%      The app's mod key points at cfg_reload_cb_v2, which exports
%%      config_change/3.
%%   2. Start the application (cfg_reload_cb_v2:start/2 -> {ok, self()}).
%%   3. prep_config_change/0 -- snapshot all running app envs.
%%   4. Mutate greeting := world via application:set_env/3.
%%   5. config_change(EnvBefore) -- OTP should invoke
%%      cfg_reload_cb_v2:config_change/3 with:
%%        Changed = [{greeting, world}]
%%        New     = []
%%        Removed = []
%%   6. Read persistent_term:get(cfg_reload_cb_v2_invocation) and verify
%%      Changed/New/Removed match expectations.
%%   7. Stop the app.
%%
%% Returns 'pass' on success, {fail, Step, Got} on mismatch.
%%
%% OTP source citations:
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%     handle_call({config_change, EnvBefore}, ...) -> do_config_change (line 898)
%%     do_config_change/3 (line 1797)
%%     case catch Mod:config_change(Changed, New, Removed) (line 1823)
%%   ~/github/erlang/otp/lib/sasl/src/release_handler.erl:1166
%%     eval_appup_script/4 -- canonical caller sequence.
-module(cfg_reload_driver_v2).
-export([run/0]).

app_resource() ->
    {application, cfg_reload_app_v2, [
        {description, "cfg_reload v2 fixture"},
        {vsn, "1.0.0"},
        {applications, []},
        {env, [{greeting, hello}, {port, 8080}]},
        {mod, {cfg_reload_cb_v2, []}}
    ]}.

run() ->
    %% Clear any stale invocation record from a previous run.
    persistent_term:erase(cfg_reload_cb_v2_invocation),
    case application:load(app_resource()) of
        ok -> step_start();
        Other -> {fail, load, Other}
    end.

step_start() ->
    case application_controller:start_application(cfg_reload_app_v2, temporary) of
        ok -> step_prep_config_change();
        Other -> {fail, start, Other}
    end.

step_prep_config_change() ->
    EnvBefore = application_controller:prep_config_change(),
    case lists:keyfind(cfg_reload_app_v2, 1, EnvBefore) of
        {cfg_reload_app_v2, EnvSnapshot} ->
            case lists:keyfind(greeting, 1, EnvSnapshot) of
                {greeting, hello} -> step_mutate_env(EnvBefore);
                Other -> {fail, prep_config_change_greeting, Other}
            end;
        Other ->
            {fail, prep_config_change_app_not_found, Other}
    end.

step_mutate_env(EnvBefore) ->
    ok = application:set_env(cfg_reload_app_v2, greeting, world),
    step_config_change(EnvBefore).

step_config_change(EnvBefore) ->
    %% config_change/1 diffs current env vs snapshot.
    %% Because cfg_reload_cb_v2 exports config_change/3, OTP's do_config_change
    %% must invoke it.  The callback stores its args in persistent_term.
    case application_controller:config_change(EnvBefore) of
        ok -> step_verify_callback_invoked();
        Other -> {fail, config_change, Other}
    end.

step_verify_callback_invoked() ->
    %% Retrieve what cfg_reload_cb_v2:config_change/3 stored.
    case persistent_term:get(cfg_reload_cb_v2_invocation, not_called) of
        not_called ->
            {fail, callback_not_invoked, not_called};
        {changed, Changed, new, New, removed, Removed} ->
            step_verify_args(Changed, New, Removed);
        Other ->
            {fail, callback_record_shape, Other}
    end.

step_verify_args(Changed, New, Removed) ->
    %% greeting changed from hello to world -> Changed = [{greeting, world}].
    %% port was not touched -> not in Changed/New/Removed.
    %% No keys were added or removed.
    ExpectedChanged = [{greeting, world}],
    ExpectedNew = [],
    ExpectedRemoved = [],
    if
        Changed =:= ExpectedChanged, New =:= ExpectedNew, Removed =:= ExpectedRemoved ->
            step_stop();
        true ->
            {fail, callback_args,
             {changed_got, Changed, changed_want, ExpectedChanged,
              new_got, New, removed_got, Removed}}
    end.

step_stop() ->
    ok = application:stop(cfg_reload_app_v2),
    pass.
