-module(bucket_c_jit_i61_and_effects).
-export([run_all/0, id/1, test_i61_promotion/0, test_pdict_and_self_send/0, test_call_ext_effect_once/0, ext_double_and_record/1]).
-compile({no_inline, [id/1, add_dyn/2, sub_dyn/2, mul_dyn/2]}).

id(X) -> X.

run_all() ->
    #{
        i61_promo => test_i61_promotion(),
        pdict_send => test_pdict_and_self_send(),
        call_ext_once => test_call_ext_effect_once()
    }.

add_dyn(A, B) -> A + B.
sub_dyn(A, B) -> A - B.
mul_dyn(A, B) -> A * B.

test_i61_promotion() ->
    One = id(1),
    SmallMax = (One bsl 60) - 1,
    SmallMin = -(One bsl 60),
    I64Max = (One bsl 63) - 1,
    I64Min = -(One bsl 63),

    %% Overflowing i61 boundaries without wrap, then returning into i61
    Plus1 = add_dyn(SmallMax, id(1)),
    Plus2 = add_dyn(SmallMax, id(2)),
    BackToMax = sub_dyn(Plus1, id(1)),

    Minus1 = sub_dyn(SmallMin, id(1)),
    Minus2 = sub_dyn(SmallMin, id(2)),
    BackToMin = add_dyn(Minus1, id(1)),

    MulPos = mul_dyn(id(1 bsl 30), id(1 bsl 30)),
    MulNeg = mul_dyn(id(-(1 bsl 30)), id(1 bsl 30)),
    MulOverflow = mul_dyn(SmallMax, id(2)),

    I64Sum = add_dyn(I64Max, id(1)),
    I64Diff = sub_dyn(I64Min, id(1)),

    {
        Plus1 =:= (One bsl 60),
        Plus2 =:= (One bsl 60) + 1,
        BackToMax =:= SmallMax,
        Minus1 =:= -(One bsl 60) - 1,
        Minus2 =:= -(One bsl 60) - 2,
        BackToMin =:= SmallMin,
        MulPos =:= (One bsl 60),
        MulNeg =:= SmallMin,
        MulOverflow =:= (One bsl 61) - 2,
        I64Sum =:= (One bsl 63),
        I64Diff =:= -(One bsl 63) - 1
    }.

test_pdict_and_self_send() ->
    erase(),
    Old1 = put(k1, 100),
    Old2 = put(k1, 200),
    Got = get(k1),
    self() ! {pdict_val, Got},
    self() ! second_msg,
    M1 = receive A -> A after 500 -> timeout end,
    M2 = receive B -> B after 500 -> timeout end,
    Erased = erase(k1),
    AfterErase = get(k1),
    {Old1, Old2, Got, M1, M2, Erased, AfterErase}.

test_call_ext_effect_once() ->
    put(ext_calls, 0),
    R1 = ?MODULE:ext_double_and_record(21),
    R2 = ?MODULE:ext_double_and_record(10),
    Count = get(ext_calls),
    erase(ext_calls),
    {R1, R2, Count}.

ext_double_and_record(N) ->
    C = case get(ext_calls) of
        undefined -> 0;
        V -> V
    end,
    put(ext_calls, C + 1),
    lists:reverse([N, N * 2]).
