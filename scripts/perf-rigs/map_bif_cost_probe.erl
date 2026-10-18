%% Map BIF cost probe: reductions and context switches per call.
%% Usage: erlc map_bif_cost_probe.erl && dreamvm erl -noshell -pa . -eval "map_bif_cost_probe:main(), halt()."
-module(map_bif_cost_probe).
-export([main/0, run/2]).
run(K, N) -> go(K, N).
mk(S) -> maps:from_list([{{k, I}, I} || I <- lists:seq(1, S)]).
pl(S) -> [{{k, I}, I} || I <- lists:seq(1, S)].
go(ctl, N) -> l(N, fun() -> ok end);
go({from_list, S}, N) -> L = pl(S), l(N, fun() -> maps:from_list(L) end);
go({to_list, S}, N) -> M = mk(S), l(N, fun() -> maps:to_list(M) end);
go({fold, S}, N) -> M = mk(S), l(N, fun() -> maps:fold(fun(_, V, A) -> V + A end, 0, M) end);
go({next, S}, N) -> M = mk(S), l(N, fun() -> maps:next(maps:iterator(M)) end);
go({keys, S}, N) -> M = mk(S), l(N, fun() -> maps:keys(M) end);
go({sets_fold, S}, N) -> St = sets:from_list(lists:seq(1, S), [{version, 2}]), l(N, fun() -> sets:fold(fun(E, A) -> E + A end, 0, St) end);
go({cmp, S}, N) -> A = pl(S), B = pl(S), l(N, fun() -> A < B end);
go({subtract, S}, N) -> A = lists:seq(1, S), l(N, fun() -> A -- [3] end).
l(0, _) -> ok; l(N, F) -> F(), l(N - 1, F).
measure(K, N) ->
    erlang:garbage_collect(),
    {_, R0} = process_info(self(), reductions), {C0, _} = statistics(context_switches),
    run(K, N),
    {_, R1} = process_info(self(), reductions), {C1, _} = statistics(context_switches),
    {(R1 - R0) / N, (C1 - C0) / N}.
main() ->
    N = 2000,
    {CR, _} = measure(ctl, N),
    [begin {R, C} = measure(K, N), io:format("~-20w red/call ~8.2f  cs/call ~6.3f~n", [K, R - CR, C]) end
     || K <- [{from_list, 3}, {from_list, 10}, {from_list, 40}, {to_list, 3}, {to_list, 10}, {to_list, 40},
              {fold, 3}, {fold, 10}, {fold, 40}, {next, 3}, {next, 40}, {keys, 10}, {keys, 40},
              {sets_fold, 10}, {sets_fold, 40}, {cmp, 3}, {cmp, 10}, {subtract, 10}]].
