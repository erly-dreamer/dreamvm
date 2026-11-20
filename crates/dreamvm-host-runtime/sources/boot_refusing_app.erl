%% An application whose start/2 refuses, for construction-time boot tests.
-module(boot_refusing_app).
-behaviour(application).
-export([start/2, stop/1]).

start(_Type, _Args) -> {error, {refused, by_design}}.

stop(_State) -> ok.
