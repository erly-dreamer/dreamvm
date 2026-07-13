-module(node_import_probe).
-export([add/2, boom/0, deep_undef/0, slow/0]).

add(A, B) ->
    A + B.

boom() ->
    erlang:error({badmatch, undefined}).

deep_undef() ->
    no_such_module_anywhere:huge_gaping_hole().

slow() ->
    receive
    after 5000 ->
        0
    end.
