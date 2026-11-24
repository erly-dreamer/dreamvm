%% ets_basic_test: minimal ETS round-trip fixture.
%%
%% Exercises ordinary ETS round trips, exact-object deletion, sparse fixed
%% snapshots, and a sliced compound-key hash through interpreted bytecode. The
%% facade runs these same bytes on pinned OTP.
%%
%% run/0: check deletion, sparse fixed snapshots, and a sliced compound-key
%%        round trip, then insert {key, 42}, look up key, and return the value
%%        field (position 2) of the first result.
-module(ets_basic_test).
-export([run/0, member_table_owner/0, member_private_work/0]).

%% Measure both keys through the same compiled call and receipt bracket.
%% Keep the named table alive while a separate process measures member/2.
%% The test starts its caller only after this owner blocks in receive.
member_table_owner() ->
    member_private_work = ets:new(member_private_work, [named_table, public, set]),
    Deep = deep_key(4096, leaf),
    Shallow = deep_key(1, leaf),
    true = ets:insert(member_private_work, {Deep, present}),
    true = ets:insert(member_private_work, {Shallow, present}),
    receive stop -> ok end.

%% The table is externally populated before this process starts. Build keys
%% before either receipt bracket; the deep key exceeds one semantic work slice.
member_private_work() ->
    Deep = deep_key(4096, leaf),
    Shallow = deep_key(1, leaf),
    Table = member_private_work,
    DeepReds = member_reds(Table, Deep),
    ShallowReds = member_reds(Table, Shallow),
    {reductions, BeforePut} = process_info(self(), reductions),
    _ = erlang:put(member_private_work_followon, ok),
    {reductions, AfterPut} = process_info(self(), reductions),
    {DeepReds, ShallowReds, AfterPut - BeforePut}.

member_reds(Table, Key) ->
    {reductions, Before} = process_info(self(), reductions),
    true = ets:member(Table, Key),
    {reductions, After} = process_info(self(), reductions),
    After - Before.

run() ->
    pass = delete_objects(),
    pass = sparse_fixed_snapshot(),
    pass = hash_pending_roundtrip(),
    pass = counter_updates(),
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

%% Individual deletion under fixation retains empty key anchors between the
%% surviving objects. Snapshot consumers must skip them without changing values.
sparse_fixed_snapshot() ->
    Table = ets:new(sparse_snapshot, [set]),
    try
        lists:foreach(fun(Key) ->
            Value = case Key of
                1 -> <<1:32, 0:992>>;
                96 -> <<96:32, 0:992>>;
                _ -> deleted
            end,
            true = ets:insert(Table, {Key, Value})
        end, lists:seq(1, 96)),
        true = ets:safe_fixtable(Table, true),
        %% OTP keeps deleted binary payloads until unfix. Delete scalar rows
        %% here so binary-info observes only the surviving payloads.
        lists:foreach(fun(Key) -> true = ets:delete(Table, Key) end,
                      lists:seq(2, 95)),
        Expected = [{1, <<1:32, 0:992>>}, {96, <<96:32, 0:992>>}],
        Expected = lists:sort(ets:foldl(fun(Object, Acc) -> [Object | Acc] end,
                                       [], Table)),
        Expected = lists:sort(ets:select(Table, [{'_', [], ['$_']}])),
        [128, 128] = lists:sort([Size || {_Address, Size, _Refs} <-
                                        ets:info(Table, binary)]),
        true = ets:info(Table, fixed),
        true = ets:safe_fixtable(Table, false),
        true = ets:delete_all_objects(Table),
        lists:foreach(fun(Key) -> true = ets:insert(Table, {Key, deleted}) end,
                      lists:seq(1, 96)),
        true = ets:safe_fixtable(Table, true),
        lists:foreach(fun(Key) -> true = ets:delete(Table, Key) end,
                      lists:seq(1, 96)),
        untouched = ets:foldl(fun(_, _) -> error(deleted_object_visible) end,
                             untouched, Table),
        [] = ets:select(Table, [{'_', [], ['$_']}]),
        [] = ets:info(Table, binary),
        true = ets:info(Table, fixed),
        true = ets:safe_fixtable(Table, false),
        false = ets:info(Table, fixed),
        pass
    after
        ets:delete(Table)
    end.
%% Each nested tuple requires exact semantic hash work. At 96 levels this key
%% exceeds the interpreter's 64-work slice and keeps ETS in its Hash stage
%% until the ordinary resumable hash completes.
hash_pending_roundtrip() ->
    Tid = ets:new(hash_pending, [set]),
    Key = deep_key(96, hash_leaf),
    true = ets:insert(Tid, {Key, hash_value}),
    [{Key, hash_value}] = ets:lookup(Tid, Key),
    true = ets:delete(Tid),
    pass.

%% Existing and default-object counter updates preserve compound source roots.
counter_updates() ->
    Key = {counter_key, {nested, key}},
    Untouched = {keep, [nested, {value, 7}]},
    Existing = ets:new(counter_existing, [set]),
    true = ets:insert(Existing, {Key, 5, Untouched}),
    8 = ets:update_counter(Existing, Key, {2, 3}),
    [{Key, 8, Untouched}] = ets:lookup(Existing, Key),
    true = ets:delete(Existing),

    Default = ets:new(counter_default, [set]),
    4 = ets:update_counter(Default, Key, {2, 4}, {ignored_key, 0, Untouched}),
    [{Key, 4, Untouched}] = ets:lookup(Default, Key),
    true = ets:delete(Default),
    pass.

deep_key(0, Tail) -> Tail;
deep_key(Depth, Tail) -> deep_key(Depth - 1, {Depth, Tail}).
