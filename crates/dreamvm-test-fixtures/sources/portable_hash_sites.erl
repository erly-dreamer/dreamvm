-module(portable_hash_sites).

-export([
    hash2_default/1,
    hash2_range/2,
    legacy_range/2,
    invalid_hash2_range/1,
    invalid_legacy_range/1,
    nested_hybrid/0,
    large_hybrid/1,
    gc_requester/0
]).

hash2_default(Term) ->
    erlang:phash2(Term).

hash2_range(Term, Range) ->
    erlang:phash2(Term, Range).

legacy_range(Term, Range) ->
    erlang:phash(Term, Range).

invalid_hash2_range(Range) ->
    try erlang:phash2(#{a => 1}, Range) of
        Value -> {unexpected, Value}
    catch
        error:badarg -> badarg
    end.

invalid_legacy_range(Range) ->
    try erlang:phash(#{a => 1}, Range) of
        Value -> {unexpected, Value}
    catch
        error:badarg -> badarg
    end.

nested_hybrid() ->
    Base = #{
        0 => 0, 1 => 3, 2 => 6, 3 => 9, 4 => 12, 5 => 15,
        6 => 18, 7 => 21, 8 => 24, 9 => 27, 10 => 30,
        11 => 33, 12 => 36, 13 => 39, 14 => 42, 15 => 45,
        16 => 48, 17 => 51, 18 => 54, 19 => 57, 20 => 60,
        21 => 63, 22 => 66, 23 => 69, 24 => 72, 25 => 75,
        26 => 78, 27 => 81, 28 => 84, 29 => 87, 30 => 90,
        31 => 93, 32 => 96
    },
    Inserted = maps:put(40, {nested, Base}, Base),
    Hybrid = maps:remove(1, Inserted),
    {
        erlang:phash2(Hybrid),
        erlang:phash2(Hybrid, 97),
        erlang:phash(Hybrid, 97)
    }.

large_hybrid(PairCount) ->
    erlang:phash2(build_hybrid(PairCount, #{})).

gc_requester() ->
    receive
        stop -> ok
    end.

build_hybrid(0, Map) ->
    Map;
build_hybrid(N, Map) when N > 0 ->
    build_hybrid(N - 1, maps:put(N, {value, N}, Map)).
