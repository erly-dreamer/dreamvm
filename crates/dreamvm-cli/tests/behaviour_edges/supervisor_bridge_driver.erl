%% supervisor_bridge differential driver (vs OTP 29.0.1).
%%
%% Proves that DREAM supports supervisor_bridge:start_link/2 correctly:
%%   9. supervisor_bridge:start_link/2 with a callback that bridges a plain
%%      process: the bridge starts, the supervisor tree includes it as a live
%%      child, and the bridged plain process is alive.
%%
%% run/0 returns `ok` on full success; any divergence is a badmatch crash.
-module(supervisor_bridge_driver).
-export([run/0, init/1]).

%% This module also acts as the supervisor wrapping the bridge.
-behaviour(supervisor).

init(_) ->
    {ok, {{one_for_one, 5, 10},
          [{bridge_child,
            {supervisor_bridge, start_link, [sb_bridge_cb, []]},
            permanent, 5000, supervisor, [supervisor_bridge]}]}}.

run() ->
    {ok, SupPid} = supervisor:start_link(?MODULE, []),
    true = is_pid(SupPid),

    Children = supervisor:which_children(SupPid),
    [{bridge_child, BridgePid, supervisor, _}] = Children,
    true = is_pid(BridgePid),
    true = is_process_alive(BridgePid),

    %% Shut down the supervisor tree cleanly.
    ok = supervisor:stop(SupPid),

    ok.
