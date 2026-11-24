%% R5a placement fixture: the supervisor `r5_dist_app:start/2` boots.
%%
%% Registers as `r5_dist_app_sup` so the probe can `whereis/1` it to confirm the
%% application's start callback actually ran (primary node).  A single permanent
%% worker keeps the tree shaped like a real OTP app without extra moving parts.
-module(r5_dist_app_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).

start_link() ->
    supervisor:start_link({local, ?MODULE}, ?MODULE, []).

init([]) ->
    Child = #{id => r5_dist_app_server,
              start => {r5_dist_app_server, start_link, []},
              restart => permanent,
              shutdown => 5000,
              type => worker,
              modules => [r5_dist_app_server]},
    {ok, {#{strategy => one_for_one, intensity => 1, period => 5}, [Child]}}.
