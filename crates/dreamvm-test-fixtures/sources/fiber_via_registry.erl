-module(fiber_via_registry).
-export([whereis_name/1, name/1]).

name(Pid) when is_pid(Pid) ->
    {Pid, resolver_probe}.

whereis_name({Pid, {resolver_gc_probe, Key}}) when is_pid(Pid) ->
    erlang:garbage_collect(),
    self() ! {resolver_probe, self(), get(Key)},
    Pid;
whereis_name({Pid, resolver_probe}) when is_pid(Pid) ->
    Pid;
whereis_name({Pid, {resolver_probe, Key}}) when is_pid(Pid) ->
    self() ! {resolver_probe, self(), get(Key)},
    Pid;
whereis_name(undefined_name) ->
    undefined;
whereis_name(invalid_pid_result) ->
    not_a_pid;
whereis_name(block_with_witness) ->
    self() ! resolver_started,
    receive
    after infinity ->
        undefined
    end;
whereis_name(block_forever) ->
    receive
    after infinity ->
        undefined
    end.
