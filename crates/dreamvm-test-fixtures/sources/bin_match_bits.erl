%% Bit-level binary match fixture (bit-binary chunk 2): clauses that bind a
%% genuinely non-byte-aligned sub-binary (a `BitBinary`) and re-match it.
%%
%% Before chunk 2 every one of these clauses raised
%% `InterpError::UnsupportedInstruction` ("bitstring deferred") the moment the
%% match bound a sub-byte tail, because DREAM's byte-granular `Repr::Binary`
%% could not carry the result. Chunk 2 makes the match path return a real
%% `Repr::BitBinary` (via `Term::bitstring/3`), so the tail is representable and
%% can be re-matched.
%%
%% Discipline: every exported function returns only oracle-comparable terms
%% (integers, tuples, byte-aligned binaries). It deliberately does NOT return a
%% raw sub-byte bitstring nor call `bit_size/1` / `byte_size/1` on one -- those
%% (the type-test and size BIFs over `BitBinary`) are bit-binary chunk 4, not
%% chunk 2. The sub-byte tail is instead proven by RE-MATCHING it: a tail that
%% comes back as a correct `BitBinary` feeds a second `bs_start_match` (the new
%% `BitBinary` arm) and yields integers the oracle can pin against C BEAM.
%%
%% This drives, on the match/extract side only:
%%   * `bs_match` Binary command + `bs_get_tail` returning a sub-byte tail
%%   * `bs_get_binary2` returning a fixed-size sub-byte sub-binary (`Mid:9/bits`)
%%   * `bs_start_match*` seeding a context FROM a `BitBinary` (re-match)
%%   * the transitively-unblocked codepoint/int/float reads in a clause that
%%     ALSO binds a sub-byte tail: `bs_get_integer2` (unaligned), `bs_get_utf8`,
%%     `bs_get_utf16`, `bs_get_float2`.
%%
%% OTP source for the match-buffer bit semantics this fixture exercises:
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.h:60  (struct erl_sub_bits;
%%     start/end bit offsets over a base -- DREAM's BitBinary)
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.c:81  (erts_bs_start_match_3)
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.c:401 (erts_bs_get_binary_2;
%%     builds a sub-bitstring referencing the same base)
%%   ~/github/erlang/otp/erts/emulator/beam/emu/ops.tab:1102 (bs_match)
%%
%% Each `%% OTP 29.0.1:` comment records the live `erl` result the oracle pins.
-module(bin_match_bits).

-export([
    tag3_remask/1,
    flags_then_tail/1,
    int12_then_tail/1,
    utf8_then_tail/1,
    utf16_then_tail/1,
    float16_then_tail/1,
    fixed_subbyte_binary/1,
    single_bit_flag/1,
    byte_aligned_tail/1
]).

%% A 3-bit tag, then a 21-bit sub-byte tail re-matched into seven 3-bit fields.
%% Drives: bs_match integer (3 bits) + get_tail (21-bit BitBinary), then a
%% second bs_start_match seeded from that BitBinary + seven integer reads.
%% OTP 29.0.1: tag3_remask(<<5,6,7>>) = {0,[1,2,0,3,0,0,7]}
tag3_remask(<<Tag:3, Rest/bitstring>>) ->
    <<A:3, B:3, C:3, D:3, E:3, F:3, G:3>> = Rest,
    {Tag, [A, B, C, D, E, F, G]};
tag3_remask(_) ->
    nomatch.

%% Three sub-byte head fields (1+1+3 = 5 bits), then a 19-bit sub-byte tail
%% re-matched into 8+8+3 bits. The head total (5) is not a byte multiple, so
%% the tail starts at a non-byte-aligned bit offset -- the offset case
%% `slice_bits` now carries.
%% OTP 29.0.1: flags_then_tail(<<170,5,6>>) = {1,0,5,64,160,6}
flags_then_tail(<<X:1, Y:1, Z:3, T/bitstring>>) ->
    <<A:8, B:8, C:3>> = T,
    {X, Y, Z, A, B, C};
flags_then_tail(_) ->
    nomatch.

%% A 12-bit integer (sub-byte, unaligned end) then a 12-bit sub-byte tail.
%% This is the transitive `bs_get_integer2` (unaligned) case: the integer read
%% itself always worked, but the clause was unrepresentable because it also
%% bound a sub-byte tail. Now both halves land.
%% OTP 29.0.1: int12_then_tail(<<16#AB,16#CD,16#EF>>) = {2748,3567}
int12_then_tail(<<N:12, Tail/bitstring>>) ->
    <<Lo:12>> = Tail,
    {N, Lo};
int12_then_tail(_) ->
    nomatch.

%% A UTF-8 codepoint, then a 3-bit field, then a 5-bit sub-byte tail.
%% Transitive `bs_get_utf8`: the codepoint read was always correct; the clause
%% was blocked only by the sub-byte tail it also bound.
%% OTP 29.0.1: utf8_then_tail(<<65,16#A5>>) = {65,5,5}
utf8_then_tail(<<Cp/utf8, Three:3, Tail/bitstring>>) ->
    <<R:5>> = Tail,
    {Cp, Three, R};
utf8_then_tail(_) ->
    nomatch.

%% A UTF-16 codepoint, then a 3-bit field, then a 5-bit sub-byte tail.
%% Transitive `bs_get_utf16`.
%% OTP 29.0.1: utf16_then_tail(<<0,65,16#A5>>) = {65,5,5}
utf16_then_tail(<<Cp/utf16, Three:3, Tail/bitstring>>) ->
    <<R:5>> = Tail,
    {Cp, Three, R};
utf16_then_tail(_) ->
    nomatch.

%% A 16-bit IEEE float, then a 3-bit field, then a 5-bit sub-byte tail.
%% Transitive `bs_get_float2`. The float bytes 16#3C00 encode 1.0.
%% OTP 29.0.1: float16_then_tail(<<16#3C,16#00,16#A5>>) = {1.0,5,5}
float16_then_tail(<<Fl:16/float, Three:3, Tail/bitstring>>) ->
    <<R:5>> = Tail,
    {Fl, Three, R};
float16_then_tail(_) ->
    nomatch.

%% A 4-bit head, then a FIXED-size 9-bit sub-binary (`Mid:9/bits`), then an
%% 11-bit sub-byte tail. Drives `bs_get_binary2` for a fixed sub-byte result
%% (not just get_tail). Both sub-binaries are re-matched into integers.
%% OTP 29.0.1: fixed_subbyte_binary(<<16#AB,16#CD,16#EF>>) = {10,377,1519}
fixed_subbyte_binary(<<H:4, Mid:9/bits, Rest/bits>>) ->
    <<M:9>> = Mid,
    <<R:11>> = Rest,
    {H, M, R};
fixed_subbyte_binary(_) ->
    nomatch.

%% A single 1-bit flag then a 7-bit sub-byte tail re-matched as one integer.
%% The minimal sub-byte-tail shape.
%% OTP 29.0.1: single_bit_flag(<<200>>) = {1,72}
single_bit_flag(<<Flag:1, Rest/bitstring>>) ->
    <<V:7>> = Rest,
    {Flag, V};
single_bit_flag(_) ->
    nomatch.

%% CONTROL: a byte-aligned head (8 bits) and a `/bitstring` tail that is in
%% fact byte-aligned. The canonical-repr invariant (Term::bitstring demotes a
%% byte-aligned view) must bring this back as a plain `Repr::Binary`, so
%% `is_binary/1` is `true` -- unchanged from before chunk 2. Returns the pair
%% so the oracle pins both the bytes and the predicate.
%% OTP 29.0.1: byte_aligned_tail(<<1,2,3>>) = {<<2,3>>,true}
byte_aligned_tail(<<_H:8, T/bitstring>>) ->
    {T, is_binary(T)};
byte_aligned_tail(_) ->
    nomatch.
