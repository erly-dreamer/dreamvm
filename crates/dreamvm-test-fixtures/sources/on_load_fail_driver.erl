-module(on_load_fail_driver).
-export([run/0]).

run() ->
    on_load_fail:answer().
