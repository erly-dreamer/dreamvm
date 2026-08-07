#!/usr/bin/env escript
%%! -noshell
main(_) ->
    ets:new(shared, [public, named_table, set]),
    persistent_term:put(pt_key, {shared, <<"pv">>, [1,2,3]}),
    Parent = self(),
    Pids = [spawn(fun() -> worker(Parent, K) end) || K <- lists:seq(1, 32)],
    [P ! go || P <- Pids],
    io:format("~p~n", [collect(32, 0)]).

worker(Parent, K) ->
    receive go -> ok end,
    R = loop(K, 6000, 0),
    Parent ! {done, R}.

loop(_K, 0, Acc) -> Acc;
loop(K, I, Acc) ->
    ets:insert(shared, {{K, I}, {rec, I, <<"boxed payload">>, #{a => I}}}),
    {shared, _, _} = persistent_term:get(pt_key),
    Add = case ets:lookup(shared, {K, I}) of
              [{_, {rec, V, Bin, M}}] -> V + byte_size(Bin) + map_size(M);
              _ -> 0
          end,
    loop(K, I - 1, Acc + Add).

collect(0, Acc) -> Acc;
collect(N, Acc) -> receive {done, R} -> collect(N - 1, Acc + R) end.
