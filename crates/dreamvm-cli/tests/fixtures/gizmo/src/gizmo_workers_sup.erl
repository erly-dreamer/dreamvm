%%% gizmo nested supervisor: rest_for_one.
%%%
%%% Two ordered worker children, `alpha` then `beta`. Under rest_for_one,
%%% crashing `alpha` restarts `alpha` AND every child started after it
%%% (`beta`); crashing `beta` restarts only `beta`. Each worker bumps a
%%% per-name generation counter in the shared ETS table on every init, so a
%%% test can read the generations and prove exactly which children were
%%% restarted.
-module(gizmo_workers_sup).
-behaviour(supervisor).

-export([start_link/0, init/1]).

start_link() ->
    supervisor:start_link({local, ?MODULE}, ?MODULE, []).

init([]) ->
    SupFlags = #{strategy => rest_for_one,
                 intensity => 10,
                 period => 10},
    Children =
        [worker_spec(alpha),
         worker_spec(beta)],
    {ok, {SupFlags, Children}}.

worker_spec(Name) ->
    #{id => Name,
      start => {gizmo_worker, start_link, [Name]},
      restart => permanent,
      type => worker}.
