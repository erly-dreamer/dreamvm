%% Exact closure fixtures for the `ho_only` entries in lists_oracle.toml.
%%
%% The Rust replay discovers those entries from the committed oracle and calls
%% the export with the same name. Keep these bodies aligned with the OTP calls
%% documented beside each entry; the expected return or exception remains
%% owned by the committed oracle verified against the mise.toml-pinned OTP.
-module(lists_ho_oracle).

-export([
    map_2_doubles_list/0,
    map_2_empty_list/0,
    foreach_2_returns_ok/0,
    foreach_2_empty_returns_ok/0,
    foldl_3_sum/0,
    foldl_3_empty_returns_acc/0,
    filter_2_gt2/0,
    filter_2_none_pass/0,
    sort_2_ascending/0,
    sort_2_descending/0
]).

map_2_doubles_list() ->
    lists:map(fun(X) -> X * 2 end, [1, 2, 3]).

map_2_empty_list() ->
    lists:map(fun(X) -> X end, []).

%% The result alone does not establish that the callback ran for each element,
%% so each visit is accumulated under a fixture-owned dictionary key and its
%% reversed order is asserted before the pinned `ok` return.
foreach_2_returns_ok() ->
    put(foreach_visits, []),
    ok = lists:foreach(fun(X) -> put(foreach_visits, [X | get(foreach_visits)]) end, [1, 2]),
    [2, 1] = erase(foreach_visits),
    ok.

foreach_2_empty_returns_ok() ->
    lists:foreach(fun(X) -> X end, []).

foldl_3_sum() ->
    lists:foldl(fun(X, Acc) -> X + Acc end, 0, [1, 2, 3]).

foldl_3_empty_returns_acc() ->
    lists:foldl(fun(X, Acc) -> X + Acc end, 0, []).

filter_2_gt2() ->
    lists:filter(fun(X) -> X > 2 end, [1, 2, 3, 4]).

filter_2_none_pass() ->
    lists:filter(fun(X) -> X > 10 end, [1, 2, 3]).

sort_2_ascending() ->
    lists:sort(fun(A, B) -> A =< B end, [3, 1, 2]).

sort_2_descending() ->
    lists:sort(fun(A, B) -> A >= B end, [3, 1, 2]).
