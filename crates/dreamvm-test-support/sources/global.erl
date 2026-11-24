-module(global).
-export([whereis_name/1]).

whereis_name({Pid, {resolver_gc_probe, Key}}) when is_pid(Pid) ->
    erlang:garbage_collect(),
    self() ! {resolver_probe, self(), get(Key)},
    Pid;
whereis_name({Pid, resolver_probe}) when is_pid(Pid) ->
    Pid.
