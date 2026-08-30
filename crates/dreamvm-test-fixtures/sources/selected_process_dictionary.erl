%% Real-BEAM oracle for the selected process-dictionary transaction.
%%
%% Every dictionary call is routed through apply/3 with a runtime module so
%% the fixture exercises the seven-MFA call intercept rather than a bif opcode.
%% OTP 29.0.5 also pins exact dictionary equality here: integer and float keys
%% are distinct, and get_keys/1 compares values without numeric coercion.
-module(selected_process_dictionary).
-export([run/0, run/1]).

run() ->
    run(erlang).

run(M) ->
    NewNumber = apply(M, put, [1, one]),
    FloatKeyMiss = apply(M, get, [1.0]),
    IntegerKeyHit = apply(M, get, [1]),

    NewValueKey = apply(M, put, [value_key, 1]),
    FloatValueKeys = apply(M, get_keys, [1.0]),
    ExactValueKeys = apply(M, get_keys, [1]),

    NewAtomKey = apply(M, put, [k, v1]),
    OldAtomValue = apply(M, put, [k, v2]),
    All = apply(M, get, []),
    AllOk = three(All)
        andalso contains({1, one}, All)
        andalso contains({value_key, 1}, All)
        andalso contains({k, v2}, All),
    Keys = apply(M, get_keys, []),
    KeysOk = three(Keys)
        andalso contains(1, Keys)
        andalso contains(value_key, Keys)
        andalso contains(k, Keys),

    Erased = apply(M, erase, [k]),
    Missing = apply(M, erase, [k]),
    ErasedAll = apply(M, erase, []),
    ErasedAllOk = two(ErasedAll)
        andalso contains({1, one}, ErasedAll)
        andalso contains({value_key, 1}, ErasedAll),
    AfterEraseAll = apply(M, get, [1]),
    EmptyGet = apply(M, get, []),
    EmptyKeys = apply(M, get_keys, []),

    undefined = NewNumber,
    undefined = FloatKeyMiss,
    one = IntegerKeyHit,
    undefined = NewValueKey,
    [] = FloatValueKeys,
    [value_key] = ExactValueKeys,
    undefined = NewAtomKey,
    v1 = OldAtomValue,
    true = AllOk,
    true = KeysOk,
    v2 = Erased,
    undefined = Missing,
    true = ErasedAllOk,
    undefined = AfterEraseAll,
    [] = EmptyGet,
    [] = EmptyKeys,
    ok.

contains(Item, [Item | _]) -> true;
contains(Item, [_ | Rest]) -> contains(Item, Rest);
contains(_, []) -> false.

two([_, _]) -> true;
two(_) -> false.

three([_, _, _]) -> true;
three(_) -> false.
