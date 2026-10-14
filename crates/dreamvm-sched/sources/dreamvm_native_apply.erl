%% Native fun entry needs a real caller code location without loading OTP
%% wrappers. This tail call runs under the original applying process and
%% delegates fun semantics to the ordinary interpreter apply/2 authority.
-module(dreamvm_native_apply).
-export([apply/2]).

apply(Fun, Arguments) ->
    erlang:apply(Fun, Arguments).
