-module(fiber_via_registry).
-export([whereis_name/1]).

whereis_name({Pid, resolver_probe}) when is_pid(Pid) ->
    Pid;
whereis_name(block_forever) ->
    receive
    after infinity ->
        undefined
    end.
