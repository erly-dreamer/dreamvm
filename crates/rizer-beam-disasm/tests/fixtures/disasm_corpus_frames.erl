%% Differential-oracle corpus (stack frames) for rizer-beam-disasm.
%%
%% Multi-clause functions with stack frames so the compiler emits
%% allocate / test_heap (z=3 alloc-list) and init_yregs (z=1 list of
%% Y registers). Kept separate from the core corpus so each fixture
%% reads for what it exercises.
%%
%% Compiled with the mise.toml-pinned OTP 28 toolchain, +debug_info:
%%   erlc +debug_info -o tests/fixtures tests/fixtures/disasm_corpus_frames.erl
%% The resulting disasm_corpus_frames.beam is committed.
-module(disasm_corpus_frames).

-export([sum/1, accumulate/2, deep/1]).

%% A recursive multi-clause function: needs a stack frame to hold the
%% accumulator across the self-call, forcing allocate + init_yregs.
sum(L) ->
    sum(L, 0).

sum([], Acc) ->
    Acc;
sum([H | T], Acc) ->
    sum(T, Acc + H).

%% Two live values held across an external call -> a frame with several
%% Y registers (init_yregs z=1 list with multiple entries).
accumulate(L, Sep) ->
    Reversed = lists:reverse(L),
    Joined = lists:join(Sep, Reversed),
    {Reversed, Joined, length(Joined)}.

%% Several locals live across calls -> a wider stack frame (test_heap /
%% allocate_heap alloc-lists with more than one live value).
deep(X) ->
    A = X + 1,
    B = integer_to_list(A),
    C = list_to_binary(B),
    D = byte_size(C),
    {A, B, C, D}.
