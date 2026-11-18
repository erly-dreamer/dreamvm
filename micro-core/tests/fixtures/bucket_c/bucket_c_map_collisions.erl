-module(bucket_c_map_collisions).
-export([run_all/0, test_bulk_vs_sequential/0, test_numeric_exact_keys/0, test_hamt_promotion_and_demotion/0, test_persistent_overwrite/0]).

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
    Seq33 = lists:foldl(fun({K, V}, Acc) -> maps:put(K, V, Acc) end, #{}, Pairs33),
    Eq33 = (Bulk33 =:= Seq33),

    Pairs64 = [{K, {val, K}} || K <- lists:seq(1, 64)],
    Bulk64 = maps:from_list(Pairs64),
    Seq64 = lists:foldl(fun({K, V}, Acc) -> maps:put(K, V, Acc) end, #{}, Pairs64),
    Eq64 = (Bulk64 =:= Seq64),

    %% Remove a subset and verify equality with sequential rebuild
    ToRemove = [1, 16, 32, 33, 48, 64],
    Removed = lists:foldl(fun(K, Acc) -> maps:remove(K, Acc) end, Bulk64, ToRemove),
    ExpectedRem = maps:from_list([P || {K, _} = P <- Pairs64, not lists:member(K, ToRemove)]),
    EqRem = (Removed =:= ExpectedRem),

    {Eq33, Eq64, EqRem, maps:size(Bulk33), maps:size(Removed), maps:get(33, Seq33), maps:find(33, Removed)}.

test_numeric_exact_keys() ->
    M1 = #{1 => int_key, 1.0 => float_key},
    M2 = maps:put(1.0, float_key, maps:put(1, int_key, #{})),
    %% Large map (>32 keys) also containing 1 and 1.0 exact-key coexistence
    Base = maps:from_list([{K, K} || K <- lists:seq(10, 45)]),
    Big = maps:put(1.0, float_val, maps:put(1, int_val, Base)),
    BigNoInt = maps:remove(1, Big),
    {
        M1 =:= M2,
        maps:size(M1),
        maps:get(1, M1),
        maps:get(1.0, M1),
        #{1 => a} == #{1.0 => a},
        #{1 => 1} == #{1 => 1.0},
        #{1 => 1} =:= #{1 => 1.0},
        maps:size(Big),
        maps:size(BigNoInt),
        maps:get(1.0, BigNoInt),
        maps:find(1, BigNoInt)
    }.

test_hamt_promotion_and_demotion() ->
    M32 = maps:from_list([{K, K * 2} || K <- lists:seq(1, 32)]),
    M33 = maps:put(33, 66, M32),
    M32Again = maps:remove(33, M33),
    {
        maps:size(M32),
        maps:size(M33),
        maps:size(M32Again),
        M32 =:= M32Again,
        maps:get(33, M33),
        maps:find(33, M32Again)
    }.

test_persistent_overwrite() ->
    M0 = maps:from_list([{K, K} || K <- lists:seq(1, 48)]),
    M1 = maps:put(24, 9999, M0),
    M2 = maps:put(49, 4900, M1),
    {
        maps:get(24, M0),
        maps:get(24, M1),
        maps:get(24, M2),
        maps:find(49, M0),
        maps:get(49, M2),
        maps:size(M0),
        maps:size(M1),
        maps:size(M2)
    }.
