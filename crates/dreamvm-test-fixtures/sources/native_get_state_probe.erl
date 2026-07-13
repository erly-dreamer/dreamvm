-module(native_get_state_probe).
-export([get_state/1, busy/1]).

get_state(Pid) ->
    dreamvm_native:get_state(Pid).

busy(Pid) ->
    dreamvm_native:get_state(Pid, 10).
