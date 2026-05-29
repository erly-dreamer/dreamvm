-module(on_load_test).
-on_load(init/0).
-export([answer/0]).

init() ->
    ok.

answer() ->
    42.
