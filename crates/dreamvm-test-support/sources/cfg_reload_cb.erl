%% cfg_reload_cb: minimal application callback for Task #96.
%%
%% Exports start/2 and stop/1 as required by the 'application' behaviour.
%% Does NOT export config_change/3 (it is an optional_callback per OTP
%% application.erl:202).  This exercises the "undef-catch -> ok" path in
%% OTP's do_config_change (application_controller.erl:1829).
%%
%% start/2 returns {ok, self()} (no supervisor spawn; the fixture only
%% needs an application master pid, not a real supervision tree).
%%
%% OTP citation:
%%   ~/github/erlang/otp/lib/kernel/src/application.erl:202
%%     -optional_callbacks([config_change/3, prep_stop/1, start_phase/3]).
-module(cfg_reload_cb).
-behaviour(application).
-export([start/2, stop/1]).

start(_StartType, _StartArgs) ->
    {ok, self()}.

stop(_State) ->
    ok.
