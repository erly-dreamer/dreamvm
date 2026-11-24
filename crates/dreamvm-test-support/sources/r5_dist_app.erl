%% R5a distributed-application placement fixture: a minimal application callback.
%%
%% `my_app` in the R5 design (renamed `r5_dist_app` to avoid clashing with any
%% real app on the code path).  The callback registers a known name so the probe
%% can assert the app actually came up (primary node) vs stayed down (standby).
%%
%% A trivial worker is started under a one_for_one supervisor; the supervisor
%% registers locally as `r5_dist_app_sup`.  When the application is the primary
%% start node the AC runs `start/2` and the name binds; on a standby node the AC
%% never runs `start/2`, so the name stays unbound.
-module(r5_dist_app).
-behaviour(application).
-export([start/2, stop/1]).

start(_Type, _Args) ->
    r5_dist_app_sup:start_link().

stop(_State) ->
    ok.
