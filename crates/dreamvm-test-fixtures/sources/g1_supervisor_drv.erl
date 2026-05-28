%% G1d acceptance fixture: supervisor wrapping g1_counter.
%%
%% Used by g1d_sup_driver to test end-to-end supervisor restart.
%%
%% Distinct from g1_supervisor (which wraps g1_crasher; v0.3 G1 vintage):
%%   - This callback names the child `counter` (matched verbatim in the
%;     driver) and wraps g1_counter so that an external `exit(Pid, kill)`
%%     can trigger the restart without needing the crasher path.
%%
%% OTP citation:
%%   supervisor:init/1 contract in lib/stdlib/src/supervisor.erl.
-module(g1_supervisor_drv).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 5, period => 5},
    ChildSpecs = [
        #{
            id      => counter,
            start   => {g1_counter, start_link, []},
            restart => permanent,
            shutdown => 5000,
            type    => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
