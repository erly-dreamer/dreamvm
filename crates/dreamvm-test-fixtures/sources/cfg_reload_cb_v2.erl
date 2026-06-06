%% cfg_reload_cb_v2: application callback WITH config_change/3.
%%
%% Exports start/2, stop/1, AND config_change/3 (all required by this fixture).
%% config_change/3 is an optional_callback per OTP (application.erl:202); this
%% module exercises the path where the callback IS defined and must be invoked
%% by OTP's do_config_change (application_controller.erl:1823).
%%
%% The callback stores its arguments into persistent_term under the key
%% cfg_reload_cb_v2_invocation so the driver can verify invocation and args
%% without shared mutable state.
%%
%% OTP citation:
%%   ~/github/erlang/otp/lib/kernel/src/application.erl:202
%%     -optional_callbacks([config_change/3, prep_stop/1, start_phase/3]).
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl:1823
%%     case catch Mod:config_change(Changed, New, Removed) of ok -> ok; ...
-module(cfg_reload_cb_v2).
-behaviour(application).
-export([start/2, stop/1, config_change/3]).

start(_StartType, _StartArgs) ->
    {ok, self()}.

stop(_State) ->
    ok.

%% config_change(Changed, New, Removed) -> ok | {error, Reason}
%%
%% OTP calls this from do_config_change when the app env diff is non-empty and
%% the mod key names this module.  The driver verifies we were called with the
%% expected diff values by reading the persistent_term record after
%% config_change/1 returns.
%%
%% OTP reference: application_controller.erl:1823
%%   case catch Mod:config_change(Changed, New, Removed) of
config_change(Changed, New, Removed) ->
    persistent_term:put(cfg_reload_cb_v2_invocation,
                        {changed, Changed, new, New, removed, Removed}),
    ok.
