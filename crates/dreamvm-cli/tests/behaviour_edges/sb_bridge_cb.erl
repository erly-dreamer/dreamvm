%% supervisor_bridge callback for the supervisor_bridge_driver test.
%%
%% Bridges a plain non-OTP process under a supervisor via supervisor_bridge.
%% init/1 starts the plain process, registers it as `sb_bridge_worker`, and
%% returns {ok, Pid, State}. terminate/2 sends the worker a stop request; it
%% does not wait for the worker to exit.
-module(sb_bridge_cb).
-behaviour(supervisor_bridge).
-export([init/1, terminate/2]).

init(_Args) ->
    %% The bridged "worker" -- a plain process that just parks.
    BridgedPid = spawn(fun() -> receive stop -> ok end end),
    true = register(sb_bridge_worker, BridgedPid),
    {ok, BridgedPid, BridgedPid}.

terminate(_Reason, BridgedPid) ->
    BridgedPid ! stop,
    ok.
