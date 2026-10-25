%% Real-BEAM oracle for the selected process-dictionary transaction.
%%
%% run/1 routes every dictionary call through apply/3. run_direct/0 uses the
%% seven lexical MFAs, including the Bif1 erlang:get/1 emitted by OTP 29.0.5.
%% Both paths pin exact dictionary equality: integer and float keys are
%% distinct, and get_keys/1 compares values without numeric coercion.
-module(selected_process_dictionary).
-export([run/0, run/1, run_direct/0, run_graph/0, run_graph/1]).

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
    v2 = put(k, {nested, [a, b]}),
    Snapshot = get(),
    {nested, [a, b]} = put(k, {updated, [c, d]}),
    true = has_pair({k, {nested, [a, b]}}, Snapshot),
    [{1, one}, {k, {updated, [c, d]}}, {value_key, 1}] = sort(get()),
    [1, k, value_key] = sort(get_keys()),

    {updated, [c, d]} = erase(k),
    undefined = erase(k),
    [{1, one}, {value_key, 1}] = sort(erase()),
    undefined = get(1),
    [] = get(),
    [] = get_keys(),
    ok.

%% Exercise private tuple ownership across get/0 copying, erase/0 transfer,
%% non-immediate replacement, collision chains, resizing, and heap collection.
run_graph() ->
    run_graph(erlang).

run_graph(M) ->
    Key = {compound, [a, b]},
    Binary = <<0:2048>>,
    undefined = apply(M, put, [Key, Binary]),
    Binary = apply(M, put, [Key, {first, [c, d]}]),
    Snapshot = apply(M, get, []),
    true = has_pair({Key, {first, [c, d]}}, Snapshot),
    {first, [c, d]} = apply(M, put, [Key, {second, [e, f]}]),
    true = has_pair({Key, {first, [c, d]}}, Snapshot),

    %% These builders leave no caller root for either stored value. The
    %% dictionary alone retains the binary lease and reference through GC.
    ok = store_retained_binary(M, 37),
    ok = store_retained_ref(M),
    true = erlang:garbage_collect(),
    <<37:2048>> = apply(M, get, [retained_binary]),
    {ref, RetainedRef} = apply(M, get, [retained_ref]),
    true = is_reference(RetainedRef),
    GcSnapshot = apply(M, get, []),
    true = has_pair({retained_binary, <<37:2048>>}, GcSnapshot),
    true = has_pair({retained_ref, {ref, RetainedRef}}, GcSnapshot),

    ok = fill(M, 40),
    ok = check(M, 40),
    400 = count(churn(400, [])),
    ok = check(M, 40),
    true = has_pair({Key, {first, [c, d]}}, Snapshot),
    {second, [e, f]} = apply(M, get, [Key]),
    ok = drain(M, 40),
    {value, 1, [1, 2]} = apply(M, get, [{bucket, 1}]),
    {value, 2, [2, 3]} = apply(M, get, [{bucket, 2}]),

    Removed = apply(M, erase, []),
    true = has_pair({Key, {second, [e, f]}}, Removed),
    true = has_pair({retained_binary, <<37:2048>>}, Removed),
    true = has_pair({retained_ref, {ref, RetainedRef}}, Removed),
    true = has_pair({{bucket, 1}, {value, 1, [1, 2]}}, Removed),
    [] = apply(M, get_keys, []),
    undefined = apply(M, put, [Key, fresh]),
    true = has_pair({Key, {second, [e, f]}}, Removed),
    true = has_pair({retained_binary, <<37:2048>>}, Removed),
    true = has_pair({retained_ref, {ref, RetainedRef}}, Removed),
    fresh = apply(M, erase, [Key]),
    ok.

store_retained_binary(M, Value) ->
    undefined = apply(M, put, [retained_binary, <<Value:2048>>]),
    ok.

store_retained_ref(M) ->
    undefined = apply(M, put, [retained_ref, {ref, make_ref()}]),
    ok.

fill(_, 0) -> ok;
fill(M, N) ->
    undefined = apply(M, put, [{bucket, N}, {value, N, [N, N + 1]}]),
    fill(M, N - 1).

check(_, 0) -> ok;
check(M, N) ->
    Next = N + 1,
    {value, N, [N, Next]} = apply(M, get, [{bucket, N}]),
    check(M, N - 1).

drain(_, 2) -> ok;
drain(M, N) ->
    Next = N + 1,
    {value, N, [N, Next]} = apply(M, erase, [{bucket, N}]),
    drain(M, N - 1).

churn(0, Acc) -> Acc;
churn(N, Acc) -> churn(N - 1, [{N, [N, N]} | Acc]).

count([]) -> 0;
count([_ | Tail]) -> 1 + count(Tail).

has_pair(Pair, [Head | _]) when Pair =:= Head -> true;
has_pair(Pair, [_ | Tail]) -> has_pair(Pair, Tail);
has_pair(_, []) -> false.

sort(List) ->
    sort(List, []).

sort([], Sorted) -> Sorted;
sort([Head | Tail], Sorted) -> sort(Tail, insert(Head, Sorted)).

insert(Value, [Head | Tail]) when Value > Head ->
    [Head | insert(Value, Tail)];
insert(Value, Tail) ->
    [Value | Tail].
