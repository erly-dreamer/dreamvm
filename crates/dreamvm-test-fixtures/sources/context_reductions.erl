-module(context_reductions).
-export([run/0]).

run() ->
    erlang:system_info(context_reductions).
