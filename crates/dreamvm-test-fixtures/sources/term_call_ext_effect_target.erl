%% The value returned by put/2 distinguishes the first call from a replay.
-module(term_call_ext_effect_target).
-export([once/0]).

once() ->
    erlang:put(term_call_ext_effect_target, stored).
