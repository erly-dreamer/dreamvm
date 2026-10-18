%% Selected persistent-term egress oracle. The first assoc update overlays one
%% activated HAMT, then put/2 must detach the key and value as one shared
%% immutable cohort before publishing either table entry.
-module(selected_persistent_term_hybrid_detach).

-export([run/0, empty_snapshot/0, gc_requester/0]).

empty_snapshot() ->
    erlang:length(persistent_term:get()).

run() ->
    Baseline = persistent_term:get(),
    BaselineCount = erlang:length(Baseline),
    Base = id(#{
        0 => 0, 1 => 1, 2 => 2, 3 => 3, 4 => 4, 5 => 5,
        6 => 6, 7 => 7, 8 => 8, 9 => 9, 10 => 10, 11 => 11,
        12 => 12, 13 => 13, 14 => 14, 15 => 15, 16 => 16,
        17 => 17, 18 => 18, 19 => 19, 20 => 20, 21 => 21,
        22 => 22, 23 => 23, 24 => 24, 25 => 25, 26 => 26,
        27 => 27, 28 => 28, 29 => 29, 30 => 30, 31 => 31,
        32 => 32
    }),
    SharedKey = {shared, [11, 13]},
    Hybrid = Base#{SharedKey => hybrid},
    SharedValue = {Hybrid, Hybrid},
    ExtraA = {selected_persistent_term_hybrid_detach, extra_a},
    ExtraB = {selected_persistent_term_hybrid_detach, extra_b},
    false = contains_key(Hybrid, Baseline),
    false = contains_key(ExtraA, Baseline),
    false = contains_key(ExtraB, Baseline),
    erts_internal:garbage_collect(major),
    ok = persistent_term:put(Hybrid, SharedValue),
    ok = persistent_term:put_new(Hybrid, SharedValue),
    OneEntry = persistent_term:get(),
    true = contains(Hybrid, SharedValue, OneEntry),
    true = contains_all(Baseline, OneEntry),
    true = (erlang:length(OneEntry) =:= BaselineCount + 1),
    ok = persistent_term:put(ExtraA, {extra, one}),
    ok = persistent_term:put(ExtraB, {extra, two}),
    ManyEntries = persistent_term:get(),
    true = contains(Hybrid, SharedValue, ManyEntries),
    true = contains(ExtraA, {extra, one}, ManyEntries),
    true = contains(ExtraB, {extra, two}, ManyEntries),
    true = contains_all(Baseline, ManyEntries),
    true = (erlang:length(ManyEntries) =:= BaselineCount + 3),
    #{count := Count, memory := Memory} = persistent_term:info(),
    true = erlang:is_integer(Count),
    true = erlang:is_integer(Memory),
    true = Count > 0,
    true = Memory > 0,
    {Hybrid, Hybrid} = persistent_term:get(Hybrid),
    ok = apply3(id(persistent_term), id(put), [Hybrid, SharedValue]),
    {Hybrid, Hybrid} = apply2(id(fun persistent_term:get/1), [Hybrid]),
    {Hybrid, Hybrid} = apply3(id(erlang), id(apply),
                             [id(fun persistent_term:get/1), [Hybrid]]),
    true = persistent_term:erase(Hybrid),
    true = persistent_term:erase(ExtraA),
    true = persistent_term:erase(ExtraB),
    missing = persistent_term:get(Hybrid, missing),
    Restored = persistent_term:get(),
    true = contains_all(Baseline, Restored),
    true = (erlang:length(Restored) =:= BaselineCount),
    {hybrid, 34, true, missing}.

gc_requester() ->
    Target = erlang:whereis(selected_persistent_term_gc_target),
    ok = erts_internal:request_system_task(
        Target,
        normal,
        {garbage_collect, 93102, major}
    ),
    receive
        {garbage_collect, 93102, true} -> ok
    end.

contains(Key, Value, [{Key, Value} | _]) -> true;
contains(Key, Value, [_ | Tail]) -> contains(Key, Value, Tail);
contains(_, _, []) -> false.

contains_key(Key, [{Key, _} | _]) -> true;
contains_key(Key, [_ | Tail]) -> contains_key(Key, Tail);
contains_key(_, []) -> false.

contains_all([], _) -> true;
contains_all([{Key, Value} | Tail], Entries) ->
    contains(Key, Value, Entries) andalso contains_all(Tail, Entries).

id(Value) -> Value.

apply2(Fun, Args) -> erlang:apply(Fun, Args).

apply3(Module, Function, Args) -> apply(Module, Function, Args).
