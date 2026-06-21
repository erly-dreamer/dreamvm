%%% gizmo: public API facade.
%%%
%%% A thin module that aggregates reads across the running system so callers
%%% (and the differential driver) have one place to ask "what is the system's
%%% observable state right now". Pulls the persistent_term config, the counters
%%% metrics, the ETS widget rows, the gen_statem status, and the gen_event
%%% tally into a single snapshot map.
-module(gizmo).

-export([config/0, metric_widgets/0, snapshot/0, worker_generations/0]).

-define(PT_CONFIG, {gizmo, config}).
-define(METRICS, {gizmo, metrics}).
-define(ETS_TABLE, gizmo_registry).
-define(METRIC_WIDGETS, 1).

config() ->
    persistent_term:get(?PT_CONFIG).

metric_widgets() ->
    counters:get(persistent_term:get(?METRICS), ?METRIC_WIDGETS).

%% The {alpha, beta} start generations recorded in ETS by gizmo_worker init.
worker_generations() ->
    Gen = fun(Name) ->
                  case ets:lookup(?ETS_TABLE, {worker_gen, Name}) of
                      [{_, N}] -> N;
                      [] -> 0
                  end
          end,
    {Gen(alpha), Gen(beta)}.

%% A single deterministic snapshot of the running system's observable state.
snapshot() ->
    #{config => config(),
      widget_count => gizmo_server:widget_count(),
      metric_widgets => metric_widgets(),
      event_tally => gizmo_events:tally(),
      state_status => gizmo_state:status(),
      worker_generations => worker_generations()}.
