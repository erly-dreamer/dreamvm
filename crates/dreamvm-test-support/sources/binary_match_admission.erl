%% Fixed real-BEAM consumer loops for the private binary-match qualification.
%% The admission runs call existing leaf fixtures and check their results.
%% The scalar probe exercises recursive match contexts and fallback cases.
-module(binary_match_admission).
-export([run_arith/0, run_bin_match/0, run_utf16/0, run_ws_header/0,
         scalar_match_probe/0, scalar_words/2]).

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

%% Exercise the same recursive match-context consumer with both byte-aligned
%% and unaligned sources. Retain incomplete tails and the original value so a
%% failed command cannot silently advance another alias.
scalar_match_probe() ->
    Aligned = <<1:32, 2:32, 3:2>>,
    <<_:3, Unaligned:34/bitstring, _:3>> =
        <<7:3, 16#11223344:32, 2:2, 0:3>>,
    FieldBytes = binary:copy(<<16#a1, 16#b2, 16#c3, 16#d4>>, 1500),
    FieldBits = bit_size(FieldBytes),
    <<_:3, UnalignedBytes:FieldBits/bitstring, _:5>> =
        <<7:3, FieldBytes/binary, 0:5>>,
    Long = binary:copy(<<1>>, 6000),
    {walk32(<<>>, 0), walk32(<<1:31>>, 0),
     walk32(Aligned, 0), walk32(Unaligned, 0),
     late_failure(<<1>>), late_failure(<<1, 2, 3>>),
     late_failure(<<1, 16#e2, 3>>),
     fallback(<<255, 1, 2, 255, 255, 255, 255, 255, 255, 255, 255>>),
     unsigned60(<<17:60>>), unsigned60(<<16#800000000000000:60>>),
     scalar_words(binary:copy(<<0, 0, 0, 1>>, 3000), 0),
     scalar_fields(UnalignedBytes, 0),
     scalar_wide(binary:copy(<<17:60, 16#800000000000000:60>>, 1000), 0),
     scalar_pair(binary:copy(<<1:8, 17:60, 2:8, 16#800000000000000:60>>, 1000), 0),
     scalar_tag(<<1:8, 7:3, 2:8, 3:3>>, 0),
     walk_bytes(Long, 0), gc_walk(8, Aligned, [])}.

%% The parser-shaped loops return only a scalar. Their fallback ignores the
%% remaining binary, permitting the compiler to reuse the match context.
scalar_words(<<Word:32, Rest/binary>>, Acc) ->
    scalar_words(Rest, (Acc + Word) band 16#FFFFFFFF);
scalar_words(_Tail, Acc) ->
    Acc.

scalar_fields(<<A:3, B:5, Rest/binary>>, Acc) ->
    scalar_fields(Rest, Acc + A * 32 + B);
scalar_fields(_Tail, Acc) ->
    Acc.

%% Weight bits shared with the previous result twice.
scalar_wide(<<Word:60, Rest/bitstring>>, Acc) ->
    scalar_wide(Rest, Word + (Acc band Word));
scalar_wide(_Tail, Acc) ->
    Acc.

%% A Small output precedes a possible non-Small output in the same match.
scalar_pair(<<A:8, B:60, Rest/bitstring>>, Acc) ->
    scalar_pair(Rest, (Acc + A + B) band 16#FFFFFFFF);
scalar_pair(_Tail, Acc) ->
    Acc.

%% The second iteration fails after the first field has been extracted.
scalar_tag(<<A:8, 7:3, Rest/bitstring>>, Acc) ->
    scalar_tag(Rest, Acc + A);
scalar_tag(_Tail, Acc) ->
    Acc.

walk32(<<Word:32, Rest/bitstring>>, Acc) ->
    walk32(Rest, Acc + Word);
walk32(Tail, Acc) ->
    {Acc, Tail}.

walk_bytes(<<Byte:8, Rest/binary>>, Acc) ->
    walk_bytes(Rest, Acc + Byte);
walk_bytes(Tail, Acc) ->
    {Acc, Tail}.

late_failure(Original = <<A:8, 7:3, B:5, Tail/binary>>) ->
    {first, A, B, Tail, Original};
late_failure(Original = <<A:8, B:8, Tail/binary>>) ->
    {second, A, B, Tail, Original};
late_failure(Original) ->
    {short, Original}.

%% Signed, little-endian, and an unsigned 64-bit result larger than Small
%% must retain the ordinary interpreter fallback.
fallback(<<Signed:8/signed, Little:16/little, Large:64>>) ->
    {Signed, Little, Large}.

%% The width is eligible, but the second result does not fit a Small.
unsigned60(<<Value:60>>) ->
    Value.

gc_walk(0, _Binary, Acc) ->
    lists:reverse(Acc);
gc_walk(N, Binary, Acc) ->
    Result = walk32(Binary, 0),
    true = erlang:garbage_collect(),
    gc_walk(N - 1, Binary, [Result | Acc]).
