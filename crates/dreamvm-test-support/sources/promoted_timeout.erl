-module(promoted_timeout).
-export([run/0]).

run() ->
    receive after 200 -> ok end,
    erlang:system_info(scheduler_id).
