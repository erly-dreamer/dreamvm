%% The native entry supplies real caller coordinates under the original
%% process. Ordinary apply owns callable resolution, loading and exceptions.
-module(dreamvm_native_apply).
-export([apply/2, apply/3]).

apply(Fun, Arguments) ->
    erlang:apply(Fun, Arguments).

apply(Module, Function, Arguments) ->
    erlang:apply(Module, Function, Arguments).
