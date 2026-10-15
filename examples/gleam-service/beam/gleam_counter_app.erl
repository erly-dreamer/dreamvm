-module(gleam_counter_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Arguments) -> gleam_counter_sup:start_link().
stop(_State) -> ok.
