%% ets_basic_test: minimal ETS round-trip fixture.
%%
%% Exercises ordinary ETS round trips and exact-object deletion through
%% interpreted bytecode. The facade runs these same bytes on pinned OTP.
%%
%% run/0: create a set table, insert {key, 42}, look up key, return the
%%        value field (position 2) of the first result.
-module(ets_basic_test).
-export([run/0]).

run() ->
    pass = delete_objects(),
    Tid = ets:new(test_table, [set]),
    ets:insert(Tid, {key, 42}),
    [{key, Value}] = ets:lookup(Tid, key),
    ets:delete(Tid),
    Value.

%% Ordered key routing is arithmetic, but object deletion remains exact.
delete_objects() ->
    Ordered = ets:new(ordered_delete, [ordered_set]),
    true = ets:insert(Ordered, {1, value}),
    true = ets:delete_object(Ordered, {1.0, value}),
    [{1, value}] = ets:lookup(Ordered, 1.0),
    true = ets:delete_object(Ordered, {1, different}),
    [{1, value}] = ets:lookup(Ordered, 1),
    true = ets:delete_object(Ordered, {1, value}),
    [] = ets:lookup(Ordered, 1),
    true = ets:delete(Ordered),

    DuplicateBag = ets:new(duplicate_delete, [duplicate_bag]),
    true = ets:insert(DuplicateBag, [{key, 1}, {key, 1}, {key, 1.0}]),
    true = ets:delete_object(DuplicateBag, {key, 1}),
    [{key, 1.0}] = ets:lookup(DuplicateBag, key),
    true = ets:delete_object(DuplicateBag, {key, missing}),
    [{key, 1.0}] = ets:lookup(DuplicateBag, key),
    true = ets:delete_object(DuplicateBag, {key, 1.0}),
    [] = ets:lookup(DuplicateBag, key),
    true = ets:delete(DuplicateBag),

    KeyPosition = ets:new(delete_keypos, [set, {keypos, 2}]),
    true = ets:insert(KeyPosition, {value, key}),
    badarg = try ets:delete_object(KeyPosition, {key}) of
        _ -> unexpected_success
    catch error:badarg -> badarg end,
    badarg = try ets:delete_object(KeyPosition, not_a_tuple) of
        _ -> unexpected_success
    catch error:badarg -> badarg end,
    [{value, key}] = ets:lookup(KeyPosition, key),
    true = ets:delete_object(KeyPosition, {value, key}),
    [] = ets:lookup(KeyPosition, key),
    true = ets:delete(KeyPosition),
    pass.
