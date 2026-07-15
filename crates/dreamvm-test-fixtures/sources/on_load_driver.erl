-module(on_load_driver).
-export([run/1]).

run(Module) ->
    Module:answer().
