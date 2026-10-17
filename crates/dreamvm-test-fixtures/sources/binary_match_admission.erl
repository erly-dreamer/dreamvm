%% Fixed real-BEAM consumer loops for the private binary-match qualification.
%% Each exported entry makes exactly 65,536 calls to an existing leaf fixture,
%% checks every result in BEAM, and returns {call_count, result-derived digest}.
-module(binary_match_admission).
-export([run_arith/0, run_bin_match/0, run_utf16/0, run_ws_header/0]).

-define(CALLS, 65536).

run_arith() ->
    {?CALLS, arith_loop(?CALLS, 0)}.

arith_loop(0, Digest) ->
    Digest;
arith_loop(Remaining, Digest) ->
    Result = arith:add(3, 4),
    7 = Result,
    arith_loop(Remaining - 1, Digest + Result).

run_bin_match() ->
    {?CALLS, bin_match_loop(?CALLS, 0)}.

bin_match_loop(0, Digest) ->
    Digest;
bin_match_loop(Remaining, Digest) ->
    Result = bin_match:sum_words(<<0, 1, 0, 2>>),
    3 = Result,
    bin_match_loop(Remaining - 1, Digest + Result).

run_utf16() ->
    {?CALLS, utf16_loop(?CALLS, 0)}.

utf16_loop(0, Digest) ->
    Digest;
utf16_loop(Remaining, Digest) ->
    Result = bin_match_bits:utf16_then_tail(<<0, 65, 16#a5>>),
    {65, 5, 5} = Result,
    {Codepoint, ThreeBits, TailBits} = Result,
    Increment = Codepoint + 3 * ThreeBits + 5 * TailBits,
    utf16_loop(Remaining - 1, Digest + Increment).

run_ws_header() ->
    {?CALLS, ws_header_loop(?CALLS, 0)}.

ws_header_loop(0, Digest) ->
    Digest;
ws_header_loop(Remaining, Digest) ->
    Result = bin_match:ws_header(<<0, 1, 2, 3>>),
    {0, 0, 0, 0, 1, <<2, 3>>} = Result,
    {Fin, Rsv, Opcode, Mask, Length, <<A, B>>} = Result,
    Increment = Fin + 3 * Rsv + 5 * Opcode + 7 * Mask + 11 * Length + 13 * A + 17 * B,
    ws_header_loop(Remaining - 1, Digest + Increment).
