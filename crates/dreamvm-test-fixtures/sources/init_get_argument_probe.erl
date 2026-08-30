%% Exercises the runtime-owned init:get_argument/1 compatibility endpoint.
%%
%% OTP source: erts/preloaded/src/init.erl, get_argument/1 and request/1.
-module(init_get_argument_probe).
-export([read/1, read_pair/2]).

read(Flag) ->
    init:get_argument(Flag).

read_pair(Present, Missing) ->
    {init:get_argument(Present), init:get_argument(Missing)}.
