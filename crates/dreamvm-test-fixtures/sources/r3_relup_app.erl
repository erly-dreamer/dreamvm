-module(r3_relup_app).
-behaviour(application).
-export([start/2, stop/1]).
start(_Type, _Args) -> r3_relup_sup:start_link().
stop(_State) -> ok.
