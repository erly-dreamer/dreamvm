-module(on_load_waiter_driver).
-export([run/0]).

run() ->
    on_load_ok:answer().
