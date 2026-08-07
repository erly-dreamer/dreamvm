#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Parent = self(),
    Controllers = [spawn(fun() -> ctrl(Parent) end) || _ <- lists:seq(1, 8)],
    [C ! go || C <- Controllers],
    io:format("~p~n", [collect(8, 0)]).
ctrl(Parent) ->
    receive go -> ok end,
    N = lists:foldl(fun(I, Acc) ->
        Me = self(),
        P = spawn(fun() -> receive {Ref, Payload} -> Me ! {Ref, tuple_size(Payload)} end end),
        Ref = make_ref(),
        P ! {Ref, {rec, I, <<"x">>, [I], #{k => I}}},
        receive {Ref, Sz} -> Acc + Sz end
    end, 0, lists:seq(1, 20000)),
    Parent ! {done, N}.
collect(0, Acc) -> Acc;
collect(K, Acc) -> receive {done, N} -> collect(K-1, Acc+N) end.
