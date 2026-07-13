-module(node_eval_probe).
-export([add/2, pair/2, boom/0, stuck/0]).

add(A, B) ->
    A + B.

pair(A, B) ->
    {A, B}.

boom() ->
    erlang:error(byebye).

stuck() ->
    receive
    after infinity ->
        ok
    end.
