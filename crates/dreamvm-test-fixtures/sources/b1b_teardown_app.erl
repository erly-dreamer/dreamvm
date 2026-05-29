%% Task #54 acceptance fixture: an application callback whose start/2 spawns a
%% supervisor and registers it under a known name, so the teardown driver can
%% reach the SupPid (and through it the child gen_server) to monitor the tree
%% across application:stop/1.
%%
%% Identical boot shape to b1b_sup_app (spawn-and-synchronise supervisor), with
%% one addition: it registers the top supervisor as `b1b_top_sup`. A separate
%% callback module is used so the registration does not perturb the existing
%% b1b_sup_app boot test.
%%
%% OTP behaviour contract: start(Type, StartArgs) -> {ok, SupPid}.
-module(b1b_teardown_app).
-behaviour(application).
-export([start/2, stop/1]).

start(_Type, _StartArgs) ->
    {ok, SupPid} = g1_supervisor_drv:start_link(),
    register(b1b_top_sup, SupPid),
    {ok, SupPid}.

stop(_State) ->
    ok.
