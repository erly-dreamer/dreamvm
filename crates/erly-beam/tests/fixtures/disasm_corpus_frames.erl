%% Differential-oracle corpus (stack frames) for erly-beam.
%%
%% Multi-clause functions with stack frames: accumulate/2 emits allocate
%% + test_heap (z=3 alloc-list) and deep/1 adds init_yregs (z=1 list of
%% Y registers). sum/1 + sum/2 are the frame-free contrast: tail
%% recursion keeps the accumulator in an argument register, so both
%% compile to call_only. Kept separate from the core corpus so each
%% fixture reads for what it exercises.
%%
%% Committed beam was compiled with OTP 28 (compiler 9.0.4) and
%% +debug_info:
%%   erlc +debug_info -o tests/fixtures tests/fixtures/disasm_corpus_frames.erl
%% The resulting disasm_corpus_frames.beam is committed.
-module(disasm_corpus_frames).

-export([sum/1, accumulate/2, deep/1]).

%% A recursive multi-clause function that stays frame-free: the
%% accumulator rides in an argument register across the self-call, so
%% sum/1 and the recursive sum/2 clause tail-call via call_only while the
%% base clause returns directly, with no allocate and no init_yregs.
sum(L) ->
    sum(L, 0).

sum([], Acc) ->
    Acc;
sum([H | T], Acc) ->
    sum(T, Acc + H).

%% Live values held across external calls -> allocate + test_heap
%% (z=3 alloc-list).
accumulate(L, Sep) ->
    Reversed = lists:reverse(L),
    Joined = lists:join(Sep, Reversed),
    {Reversed, Joined, length(Joined)}.

%% Several locals live across calls -> wider stack frame with init_yregs
%% (z=1 list of Y registers) plus test_heap.
deep(X) ->
    A = X + 1,
    B = integer_to_list(A),
    C = list_to_binary(B),
    D = byte_size(C),
    {A, B, C, D}.
