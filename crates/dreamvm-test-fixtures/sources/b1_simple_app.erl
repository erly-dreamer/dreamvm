%% Minimal OTP application callback for lifecycle and environment tests.
%%
%% Returning the application-master pid keeps the fixture focused on the
%% controller API; supervisor-backed application coverage uses b1b_sup_app.
%%
%% OTP behaviour contract: start(Type, StartArgs) -> {ok, Pid}.
-module(b1_simple_app).
-behaviour(application).
-export([start/2, stop/1]).

start(_Type, _StartArgs) ->
    %% No supervisor spawn: return the calling application-master pid in the
    %% shape required by the application behaviour.
    {ok, self()}.

stop(_State) ->
    ok.
