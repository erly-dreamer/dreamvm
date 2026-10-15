%% Real lists:seq/2,3 consumer. Expected lengths are authored per fixed case;
%% the expectation is built independently before the repeated calls.
-module(lists_seq_admission_perf).
-export([run/2]).

run(Case, Count) when Count > 0 ->
    {Kind, First, Last, Step, Length} = spec(Case),
    Expected = expected(Length, First, Step),
    Result = repeat(Count, Kind, First, Last, Step, Expected, []),
    {seq_done, self(), Count, Case, Result}.

spec(seq2_empty) -> {seq2, 1, 0, 1, 0};
spec(seq2_singleton) -> {seq2, 7, 7, 1, 1};
spec(seq2_short) -> {seq2, 1, 32, 1, 32};
spec(seq2_long) -> {seq2, 1, 4096, 1, 4096};
spec(seq3_empty) -> {seq3, 1, 0, 1, 0};
spec(seq3_ascending) -> {seq3, 1, 94, 3, 32};
spec(seq3_descending) -> {seq3, 94, 1, -3, 32};
spec(big_positive) -> {seq2, 1 bsl 60, 1 bsl 60, 1, 1};
spec(big_negative) -> {seq2, -(1 bsl 60)-1, -(1 bsl 60)-1, 1, 1};
spec(big_step) -> {seq3, -(1 bsl 60), 1 bsl 60, 1 bsl 60, 3}.

expected(0, _First, _Step) -> [];
expected(Count, First, Step) ->
    [First | expected(Count-1, First+Step, Step)].

repeat(0, _Kind, _First, _Last, _Step, _Expected, LastResult) -> LastResult;
repeat(Count, seq2, First, Last, Step, Expected, _LastResult) ->
    Result = lists:seq(First, Last),
    true = Result =:= Expected,
    repeat(Count-1, seq2, First, Last, Step, Expected, Result);
repeat(Count, seq3, First, Last, Step, Expected, _LastResult) ->
    Result = lists:seq(First, Last, Step),
    true = Result =:= Expected,
    repeat(Count-1, seq3, First, Last, Step, Expected, Result).
