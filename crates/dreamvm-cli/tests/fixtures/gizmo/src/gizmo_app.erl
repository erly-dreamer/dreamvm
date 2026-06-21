%%% gizmo application callback module.
%%%
%%% The `mod` entry in gizmo.app.src names this module, so the OTP
%%% application_controller calls start/2 at application:ensure_all_started
%%% time and stop/1 at application:stop time. start/2 seeds the cross-process
%%% state the workers share (a persistent_term config snapshot, a counters
%%% array for metrics, and a public ETS table) and then starts the top
%%% supervisor, whose pid it returns to the AC.
-module(gizmo_app).
-behaviour(application).

-export([start/2, stop/1]).

%% Shared keys the rest of the app reads. Kept here so the contract lives in
%% one place.
-define(PT_CONFIG, {gizmo, config}).
-define(METRICS, {gizmo, metrics}).
-define(ETS_TABLE, gizmo_registry).

start(_StartType, _StartArgs) ->
    %% persistent_term config snapshot, sourced from the app env so the
    %% `env` proplist in gizmo.app.src is the single source of truth.
    {ok, Greeting} = application:get_env(gizmo, greeting),
    {ok, MaxWidgets} = application:get_env(gizmo, max_widgets),
    Flags = application:get_env(gizmo, feature_flags, []),
    persistent_term:put(?PT_CONFIG,
                        #{greeting => Greeting,
                          max_widgets => MaxWidgets,
                          feature_flags => Flags}),

    %% A counters array for metrics: index 1 = widgets made, 2 = restarts seen.
    Metrics = counters:new(2, [atomics]),
    persistent_term:put(?METRICS, Metrics),

    %% A public named ETS table the gen_server writes and tests read directly.
    _ = ets:new(?ETS_TABLE, [named_table, public, set]),

    gizmo_sup:start_link().

stop(_State) ->
    %% Tidy the process-independent state. ETS owned by the (dying) supervisor
    %% tree is reclaimed automatically; persistent_term is not, so erase it to
    %% leave a clean slate for a subsequent start in the same VM.
    _ = persistent_term:erase(?PT_CONFIG),
    _ = persistent_term:erase(?METRICS),
    ok.
