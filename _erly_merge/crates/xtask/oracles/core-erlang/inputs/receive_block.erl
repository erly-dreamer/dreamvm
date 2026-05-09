%% Curated oracle input: receive_block.erl
%% Exercises c_receive with after clause.
-module(receive_block).
-export([wait/1]).

wait(Timeout) ->
    receive
        {msg, Payload} -> {ok, Payload}
    after Timeout ->
        timeout
    end.
