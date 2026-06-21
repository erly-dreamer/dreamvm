%% supervisor_bridge callback for the supervisor_bridge_driver test.
%%
%% Bridges a plain non-OTP process under a supervisor via supervisor_bridge.
%% init/1 starts the plain process and returns {ok, Pid, State}.
%% terminate/2 shuts it down cleanly.
-module(sb_bridge_cb).
-behaviour(supervisor_bridge).
-export([init/1, terminate/2]).

init(_Args) ->
    %% The bridged "worker" -- a plain process that just parks.
    BridgedPid = spawn(fun() -> receive stop -> ok end end),
    {ok, BridgedPid, BridgedPid}.

terminate(_Reason, BridgedPid) ->
    BridgedPid ! stop,
    ok.
