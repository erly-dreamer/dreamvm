%% G4 acceptance fixture: supervisor callback with low restart intensity.
%%
%% Declares a one_for_one supervisor with g4_crasher as the sole child.
%% Intensity=2 means at most 2 restarts within 5 seconds.  A third restart
%% attempt within that window causes the supervisor itself to terminate with
%% reason `shutdown` per OTP supervisor.erl:add_restart/1.
%%
%% OTP source citations:
%%   supervisor.erl:add_restart/1 -- intensity/period check
%%   supervisor.erl:restart/2     -- {terminate, NState} path -> {shutdown, _}
%%   OTP docs: "if more than MaxR restarts occur within MaxT seconds, the
%%   supervisor terminates all child processes and then itself. The reason for
%%   the supervisor's own termination in that case will be `shutdown`."
%%
%% Used by g4_max_restart_driver to exercise the exceeded-intensity path.
-module(g4_max_restart_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    %% intensity=2, period=5: up to 2 restarts within 5 seconds are allowed.
    %% The 3rd restart attempt within that window causes supervisor shutdown.
    SupFlags = #{strategy => one_for_one, intensity => 2, period => 5},
    ChildSpecs = [
        #{
            id       => crasher,
            start    => {g1_counter, start_link, []},
            restart  => permanent,
            shutdown => 5000,
            type     => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
