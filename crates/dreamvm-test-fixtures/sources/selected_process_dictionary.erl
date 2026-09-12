%% Real-BEAM oracle for the selected process-dictionary transaction.
%%
%% run/1 routes every dictionary call through apply/3. run_direct/0 uses the
%% seven lexical MFAs, including the Bif1 erlang:get/1 emitted by OTP 29.0.5.
%% Both paths pin exact dictionary equality: integer and float keys are
%% distinct, and get_keys/1 compares values without numeric coercion.
-module(selected_process_dictionary).
-export([run/0, run/1, run_direct/0]).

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
    All = sort(apply(M, get, [])),
    Keys = sort(apply(M, get_keys, [])),

    Erased = apply(M, erase, [k]),
    Missing = apply(M, erase, [k]),
    ErasedAll = sort(apply(M, erase, [])),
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
    [{1, one}, {k, v2}, {value_key, 1}] = All,
    [1, k, value_key] = Keys,
    v2 = Erased,
    undefined = Missing,
    [{1, one}, {value_key, 1}] = ErasedAll,
    undefined = AfterEraseAll,
    [] = EmptyGet,
    [] = EmptyKeys,
    ok.

run_direct() ->
    undefined = put(1, one),
    undefined = get(1.0),
    one = get(1),

    undefined = put(value_key, 1),
    [] = get_keys(1.0),
    [value_key] = get_keys(1),

    undefined = put(k, v1),
    v1 = put(k, v2),
    [{1, one}, {k, v2}, {value_key, 1}] = sort(get()),
    [1, k, value_key] = sort(get_keys()),

    v2 = erase(k),
    undefined = erase(k),
    [{1, one}, {value_key, 1}] = sort(erase()),
    undefined = get(1),
    [] = get(),
    [] = get_keys(),
    ok.

sort(List) ->
    sort(List, []).

sort([], Sorted) -> Sorted;
sort([Head | Tail], Sorted) -> sort(Tail, insert(Head, Sorted)).

insert(Value, [Head | Tail]) when Value > Head ->
    [Head | insert(Value, Tail)];
insert(Value, Tail) ->
    [Value | Tail].
