-module(bucket_c_map_collisions).
-export([run_all/0, id/1, test_bulk_vs_sequential/0, test_numeric_exact_keys/0, test_hamt_promotion_and_demotion/0, test_persistent_overwrite/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

run_all() ->
    #{
        bulk_vs_seq => test_bulk_vs_sequential(),
        numeric_exact => test_numeric_exact_keys(),
        promotion_demotion => test_hamt_promotion_and_demotion(),
        persistent_overwrite => test_persistent_overwrite()
    }.

test_bulk_vs_sequential() ->
    Pairs33 = [{K, K * 10 + 1} || K <- lists:seq(1, 33)],
    Bulk33 = maps:from_list(Pairs33),
    Seq33 = lists:foldl(fun({K, V}, Acc) -> maps:put(K, V, Acc) end, id(#{}), Pairs33),
    Eq33 = (id(Bulk33) =:= id(Seq33)),

    Pairs64 = [{K, {val, K}} || K <- lists:seq(1, 64)],
    Bulk64 = maps:from_list(Pairs64),
    Seq64 = lists:foldl(fun({K, V}, Acc) -> maps:put(K, V, Acc) end, id(#{}), Pairs64),
    Eq64 = (id(Bulk64) =:= id(Seq64)),

    %% Remove a subset and verify equality with sequential rebuild
    ToRemove = [1, 16, 32, 33, 48, 64],
    Removed = lists:foldl(fun(K, Acc) -> maps:remove(K, Acc) end, Bulk64, ToRemove),
    ExpectedRem = maps:from_list([P || {K, _} = P <- Pairs64, not lists:member(K, ToRemove)]),
    EqRem = (id(Removed) =:= id(ExpectedRem)),

    {Eq33, Eq64, EqRem, maps:size(Bulk33), maps:size(Removed), maps:get(id(33), Seq33), maps:find(id(33), Removed)}.

test_numeric_exact_keys() ->
    %% Route small-map keys and maps through `id/1` so `beam_ssa_opt` cannot
    %% constant-fold `map_get`, `==`, or `=:=` at compile time.
    KInt = id(1),
    KFloat = id(1.0),
    M1 = id(#{KInt => int_key, KFloat => float_key}),
    M2 = id(maps:put(KFloat, float_key, maps:put(KInt, int_key, id(#{})))),
    SmallIntKey = id(#{KInt => a}),
    SmallFloatKey = id(#{KFloat => a}),
    SmallIntVal = id(#{KInt => KInt}),
    SmallFloatVal = id(#{KInt => KFloat}),

    %% Large map (>32 keys) also containing 1 and 1.0 exact-key coexistence
    Base = maps:from_list([{K, K} || K <- lists:seq(10, 45)]),
    Big = id(maps:put(KFloat, float_val, maps:put(KInt, int_val, Base))),
    BigNoInt = id(maps:remove(KInt, Big)),
    {
        M1 =:= M2,
        maps:size(M1),
        maps:get(KInt, M1),
        maps:get(KFloat, M1),
        SmallIntKey == SmallFloatKey,
        SmallIntVal == SmallFloatVal,
        SmallIntVal =:= SmallFloatVal,
        maps:size(Big),
        maps:size(BigNoInt),
        maps:get(KFloat, BigNoInt),
        maps:find(KInt, BigNoInt)
    }.

test_hamt_promotion_and_demotion() ->
    M32 = id(maps:from_list([{K, K * 2} || K <- lists:seq(1, 32)])),
    M33 = id(maps:put(id(33), 66, M32)),
    M32Again = id(maps:remove(id(33), M33)),
    {
        maps:size(M32),
        maps:size(M33),
        maps:size(M32Again),
        M32 =:= M32Again,
        maps:get(id(33), M33),
        maps:find(id(33), M32Again)
    }.

test_persistent_overwrite() ->
    M0 = id(maps:from_list([{K, K} || K <- lists:seq(1, 48)])),
    M1 = id(maps:put(id(24), 9999, M0)),
    M2 = id(maps:put(id(49), 4900, M1)),
    {
        maps:get(id(24), M0),
        maps:get(id(24), M1),
        maps:get(id(24), M2),
        maps:find(id(49), M0),
        maps:get(id(49), M2),
        maps:size(M0),
        maps:size(M1),
        maps:size(M2)
    }.
