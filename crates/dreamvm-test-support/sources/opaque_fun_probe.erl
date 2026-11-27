-module(opaque_fun_probe).
-export([opaque/0]).

opaque() ->
    Base = lists:foldl(
        fun(K, Acc) -> maps:put(K, binary:copy(<<K>>, 2048), Acc) end,
        #{},
        lists:seq(1, 40)
    ),
    maps:put(predicate, fun(Value) -> is_atom(Value) end, Base).
