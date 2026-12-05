%% GAP-11 regression pin: ets:foldl threading a heap-record accumulator
%% through a DEEP pure-Erlang callback call that switches modules.
%%
%% `ets_dict/0` mirrors `dialyzer_codeserver:ets_dict_to_dict/1`
%% (`ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end, dict:new(), Table)`),
%% the conversion that gates both the dialyzer PLT build (DT-4) and the
%% analysis read path (DT-3). The fold closure tail-calls `dict:store/3`, so
%% the closure body switches `cur_module` to `dict`. Pre-fix the native
%% `ets:foldl/3` HO-BIF arm neither pushed nor restored the caller module
%% (`ho_caller_modules`), so on fold completion `cur_module` was left on
%% `dict` and the caller `resume_ip` decoded against the wrong module --
%% surfacing as a `dict` interpreter fault / `{badrecord, ...}`.
%%
%% The `*_deep` and `lists_*` functions run an IDENTICAL callback body via a
%% non-module-switching helper, `lists:foldl`, and a direct call. These always
%% passed and guard the fix against over-reach.
%%
%% OTP 29.0.1 oracle:
%%   ets_deep()    -> [{5,50},{4,40},{3,30},{2,20},{1,10}]
%%   lists_deep()  -> [{5,50},{4,40},{3,30},{2,20},{1,10}]
%%   direct_deep() -> [{2,20},{1,10}]
%%   ets_dict()    -> [{1,10},{2,20},{3,30},{4,40},{5,50}]
%%   lists_dict()  -> [{1,10},{2,20},{3,30},{4,40},{5,50}]
-module(ets_foldl_deep_acc_test).
-export([ets_deep/0, lists_deep/0, direct_deep/0, ets_dict/0, lists_dict/0]).

-record(acc, {n = 0, items = []}).

%% Deep pure-Erlang call (allocates a throwaway list) that threads the record
%% accumulator. Same module as the closure, so it does not switch cur_module.
deep_store(Key, Val, #acc{n = N, items = Items} = A) ->
    _Garbage = lists:seq(1, 200),
    NewItems = [{Key, Val} | Items],
    A#acc{n = N + 1, items = NewItems}.

ets_deep() ->
    T = ets:new(t, [ordered_set]),
    lists:foreach(fun(I) -> ets:insert(T, {I, I * 10}) end, lists:seq(1, 5)),
    R = ets:foldl(fun({K, V}, Acc) -> deep_store(K, V, Acc) end, #acc{}, T),
    ets:delete(T),
    %% The count field travels the same deep calls as the items; pin it so a
    %% lost or duplicated accumulator update fails here, not just in items.
    5 = R#acc.n,
    R#acc.items.

lists_deep() ->
    L = lists:map(fun(I) -> {I, I * 10} end, lists:seq(1, 5)),
    R = lists:foldl(fun({K, V}, Acc) -> deep_store(K, V, Acc) end, #acc{}, L),
    5 = R#acc.n,
    R#acc.items.

direct_deep() ->
    A0 = #acc{},
    A1 = deep_store(1, 10, A0),
    A2 = deep_store(2, 20, A1),
    2 = A2#acc.n,
    A2#acc.items.

%% The exact dialyzer-codeserver shape: ets:foldl threading a real `dict`
%% record through `dict:store/3` (a cross-module tail call). Returns the sorted
%% k/v list so the result is order-stable for the oracle.
ets_dict() ->
    T = ets:new(t, [ordered_set]),
    lists:foreach(fun(I) -> ets:insert(T, {I, I * 10}) end, lists:seq(1, 5)),
    D = ets:foldl(fun({K, V}, Acc) -> dict:store(K, V, Acc) end, dict:new(), T),
    ets:delete(T),
    lists:sort(dict:to_list(D)).

lists_dict() ->
    L = lists:map(fun(I) -> {I, I * 10} end, lists:seq(1, 5)),
    D = lists:foldl(fun({K, V}, Acc) -> dict:store(K, V, Acc) end, dict:new(), L),
    lists:sort(dict:to_list(D)).
