%% maps:iterator/2 with a *fun* comparator Order.
%%
%% Exercises the higher-order form of maps:iterator/2:
%%
%%     iterator(M, CmpFun) when is_map(M), is_function(CmpFun, 2) ->
%%         Keys = lists:sort(CmpFun, maps:keys(M)),
%%         [Keys | M].
%%
%% (OTP lib/stdlib/src/maps.erl). DREAM routes this from CallExt to the
%% maps HO BIF table (the atom-Order forms ordered/reversed/undefined stay
%% on the regular maps:iterator/2 BIF). Without the routing, the call hits
%% the non-HO BIF, which has no process context to evaluate the comparator
%% and raises badarg. A green `descending/1` walk (keys 3, 2, 1) proves the
%% comparator is honored: dropping the fun would leave the default ascending
%% key order, which `descending/1` rejects (`ascending/1` alone would not;
%% its expected 1, 2, 3 order matches the default).
%%
%% Each function walks the resulting iterator with maps:next/1 and returns
%% the key list in visit order, so the comparator's ordering is observable
%% from the returned term.
-module(maps_iterator_fun).
-export([descending/1, ascending/1, bad_order/1]).

-define(MAP, #{1 => 10, 2 => 20, 3 => 30}).

%% Descending comparator: keys visited 3, 2, 1.
descending(_) ->
    Cmp = fun(A, B) -> A >= B end,
    walk(maps:iterator(?MAP, Cmp), []).

%% Ascending comparator: keys visited 1, 2, 3.
ascending(_) ->
    Cmp = fun(A, B) -> A =< B end,
    walk(maps:iterator(?MAP, Cmp), []).

%% A non-fun, non-atom Order must raise badarg (matches OTP's final
%% iterator(M, Order) -> badarg clause).
bad_order(_) ->
    maps:iterator(?MAP, 42).

%% Walk an iterator via maps:next/1, accumulating keys in visit order.
walk(Iter, Acc) ->
    case maps:next(Iter) of
        none -> lists:reverse(Acc);
        {K, _V, Next} -> walk(Next, [K | Acc])
    end.
