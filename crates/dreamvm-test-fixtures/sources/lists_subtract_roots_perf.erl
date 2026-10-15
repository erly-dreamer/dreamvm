%% Exact multiset expectations are authored independently of subtraction.
-module(lists_subtract_roots_perf).
-export([run/2]).

run(Case, Count) when Count > 0 ->
    {Lhs, Rhs, Expected} = spec(Case),
    Result = repeat(Count, Lhs, Rhs, Expected, []),
    {subtract_done, self(), Count, Case, Result}.

spec(rhs0) ->
    Lhs = lists:seq(1, 32), {Lhs, [], Lhs};
spec(rhs1_hit) ->
    {lists:seq(1, 32), [16], lists:seq(1, 15) ++ lists:seq(17, 32)};
spec(rhs1_miss) ->
    Lhs = lists:seq(1, 32), {Lhs, [33], Lhs};
spec(duplicate32_full) -> {copies(32, 1), copies(32, 1), []};
spec(duplicate32_partial) -> {pairs(16, 1, 3), copies(32, 1), copies(16, 3)};
spec(unique32) -> {lists:seq(1, 64), lists:seq(1, 32), lists:seq(33, 64)};
spec(duplicate4096_full) -> {copies(4096, 1), copies(4096, 1), []};
spec(duplicate4096_disjoint) ->
    Lhs = copies(4096, 1), {Lhs, copies(4096, 2), Lhs};
spec(duplicate4096_partial) ->
    {pairs(2048, 1, 3), copies(4096, 1), copies(2048, 3)};
spec(unique4096) ->
    {lists:seq(1, 8192), lists:seq(1, 4096), lists:seq(4097, 8192)};
spec(exact_numeric32) ->
    {triples(16, 1, 1.0, 1), pairs(16, 1, 1.0), copies(16, 1)};
spec(compound32) ->
    A = {a, [1, 2, 3], <<4, 5, 6>>},
    B = {b, [7, 8, 9], <<10, 11, 12>>},
    {pairs(32, A, B), copies(32, A), copies(32, B)}.

copies(0, _Value) -> [];
copies(N, Value) -> [Value | copies(N-1, Value)].
pairs(0, _A, _B) -> [];
pairs(N, A, B) -> [A, B | pairs(N-1, A, B)].
triples(0, _A, _B, _C) -> [];
triples(N, A, B, C) -> [A, B, C | triples(N-1, A, B, C)].

repeat(0, _Lhs, _Rhs, _Expected, Last) -> Last;
repeat(Count, Lhs, Rhs, Expected, _Last) ->
    Result = lists:subtract(Lhs, Rhs),
    true = Result =:= Expected,
    repeat(Count-1, Lhs, Rhs, Expected, Result).
