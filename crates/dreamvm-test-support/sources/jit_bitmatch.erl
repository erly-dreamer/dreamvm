%% jit_bitmatch: JIT bit-syntax admission differential fixtures.
%%
%% Each function is a self-recursive bit-syntax field walk that threads a match
%% context linearly (the shape the JIT admits): `bs_start_match3` resumes the
%% context in place, `bs_match` extracts one field per step, and the tail call
%% carries the context itself. They cover the extraction shapes the JIT admits
%% for the same `bs_match` command lists the interpreter runs (both engines
%% decode fields through the shared `dreamvm-core-heap` `bs_match` helpers):
%% aligned 32-bit integers, unaligned sub-byte integers, a register-sized
%% sub-binary, and a tail bind, plus the fail-branch (the non-matching
%% fall-through clause) and, over a large binary, a mid-loop GC. The summed
%% values and lengths are the projections the committed oracle rows pin.
-module(jit_bitmatch).
-export([
    sum32/2,
    sum_bits/2,
    tail_lens/2,
    sum32_bits/2,
    partial_tail_case/0,
    rollback_commands/3
]).

%% Aligned 32-bit big-endian field walk (the binary_parse hot shape), summed
%% mod 2^32. The tail clause returns the accumulator when fewer than 32 bits
%% remain (the bs_match fail branch).
sum32(<<F:32, Rest/binary>>, Acc) ->
    sum32(Rest, (Acc + F) band 16#FFFFFFFF);
sum32(_Tail, Acc) ->
    Acc.

%% Unaligned sub-byte integer fields (3 + 5 bits = one byte, so the remaining
%% tail stays byte-aligned). Exercises non-byte-aligned integer extraction.
sum_bits(<<A:3, B:5, Rest/binary>>, Acc) ->
    sum_bits(Rest, Acc + A + B);
sum_bits(_Tail, Acc) ->
    Acc.

%% Length-prefixed sub-binary extraction plus a tail bind: <<Len:8,
%% Chunk:Len/binary, Rest/binary>>. Sums the chunk byte sizes. Exercises a
%% register-sized binary extract and a tail (get_tail) command.
tail_lens(<<Len:8, Chunk:Len/binary, Rest/binary>>, Acc) ->
    tail_lens(Rest, Acc + byte_size(Chunk));
tail_lens(_Tail, Acc) ->
    Acc.

%% The bitstring-tail sibling of sum32/2 accepts a final partial byte. It is a
%% semantic fixture, not the byte-aligned performance subject.
sum32_bits(<<F:32, Rest/bitstring>>, Acc) ->
    sum32_bits(Rest, Acc + F);
sum32_bits(_Tail, Acc) ->
    Acc.

%% The 34-bit subject yields one aligned 32-bit field followed by a two-bit
%% tail. This pins the final native bs_match failure on a real partial-byte
%% match context rather than the whole-byte short tails used by sum32/2's
%% ordinary test inputs.
partial_tail_case() ->
    sum32_bits(<<0, 0, 0, 5, 2:2>>, 0).

%% The case fuses two integer extractions and a later literal comparison into
%% one bs_match command list. On <<1, 2, 0>> both extractions succeed before
%% the literal fails. Original and MatchBin receive the same subject. Keeping
%% Original in the success value makes OTP retain that copy while MatchBin
%% becomes the context that the native tier test inspects after failure.
rollback_commands(Original, Sentinel, MatchBin) ->
    case MatchBin of
        <<First:8, Second:8, 2#111:3, _/bitstring>> ->
            {matched, First, Second, Original};
        _ ->
            {failed, Sentinel}
    end.
