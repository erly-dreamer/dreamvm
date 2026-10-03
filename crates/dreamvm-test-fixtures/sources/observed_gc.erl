%% Retain ordinary execution roots across an explicit collection.
-module(observed_gc).
-export([run/1]).

run(Input) ->
    Derived = {retained, Input},
    true = erlang:garbage_collect(),
    {Input, Derived}.
