-module(global).
-export([whereis_name/1]).

whereis_name({Pid, resolver_probe}) when is_pid(Pid) ->
    Pid.
