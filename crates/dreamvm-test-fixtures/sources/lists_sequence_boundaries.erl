%% Actual external seq/2,3 calls across DREAM's physical immediate boundary.
%% Pinned OTP 29.0.5 is the complete-result differential authority.
-module(lists_sequence_boundaries).
-export([run/0, seq2/2, seq3/3]).

run() ->
    High = 1 bsl 60,
    Low = -High - 1,
    MaxI64 = (1 bsl 63) - 1,
    MinI64 = -(1 bsl 63),
    {
        seq2(High, High),
        seq3(High, High, 0),
        seq3(High - 1, High + 1, 1),
        seq2(Low, Low),
        seq3(Low, Low, 0),
        seq3(Low + 2, Low, -1),
        seq2(MaxI64, MaxI64),
        seq3(MinI64, MinI64, 0),
        seq3(-1, 1, 1 bsl 61)
    }.

seq2(First, Last) -> lists:seq(First, Last).
seq3(First, Last, Step) -> lists:seq(First, Last, Step).
