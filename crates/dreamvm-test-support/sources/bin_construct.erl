%% A2 (v0.5) acceptance fixture: real binary construction.
%%
%% Exercises the construct/produce side of the bit syntax -- the OTP 25+
%% combined bs_create_bin opcode -- across the segment types the acceptance
%% path hits: fixed integers (big/little/signed), a binary tail, a UTF-8
%% codepoint, a float, a string literal, an append (<<Acc/binary, ...>>),
%% and a WebSocket-frame-header-style sub-byte build whose fields sum to a
%% byte boundary.
%%
%% OTP 28.3 emits ONLY bs_create_bin for construction (verified via
%% `erlc -S`); the legacy bs_init/bs_put family does not appear, so this
%% fixture drives the single modern opcode end to end.
%%
%% OTP source citation for the opcode + segment semantics:
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.c:1019
%%     (erts_bs_put_integer -- sign/endianness/size/truncation)
%%   ~/github/erlang/otp/lib/compiler/src/beam_ssa_codegen.erl:1908
%%     (bs_args -- segment-list shape)
%%   ~/github/erlang/otp/lib/compiler/src/beam_disasm.erl:1444
%%     (resolve_bs_create_bin_list -- segment decode)
%%
%% Each exported function returns a binary the differential oracle compares
%% byte-for-byte against C BEAM on the same input.
-module(bin_construct).

-export([
    len_prefixed/2,
    little_word/1,
    signed_byte/1,
    utf8_char/1,
    float64/1,
    greeting/1,
    append_byte/2,
    ws_header/2,
    %% v0.5 Z3 oracle-coverage pass: 16-bit float (RNE), LE floats, utf16/32.
    float16/1,
    float16_little/1,
    %% v0.5 H1 review: f16 single-rounding edges (subnormal/overflow/double-round).
    float16_edge/1,
    float64_little/1,
    utf16_char/1,
    utf16_char_little/1,
    utf32_char/1
]).

%% <<Len:16, Payload/binary>> -- the canonical length-tagged frame.
%% Drives a 16-bit big-endian integer segment + a binary/all segment.
len_prefixed(Len, Payload) ->
    <<Len:16, Payload/binary>>.

%% <<W:16/little>> -- little-endian 16-bit integer segment.
little_word(W) ->
    <<W:16/little>>.

%% <<V:8>> built from a possibly-negative integer: two's-complement byte.
signed_byte(V) ->
    <<V:8>>.

%% <<C/utf8>> -- a UTF-8 codepoint segment.
utf8_char(C) ->
    <<C/utf8>>.

%% <<F:64/float>> -- a 64-bit IEEE-754 float segment.
float64(F) ->
    <<F:64/float>>.

%% <<"hello, ", Name/binary>> -- a string-literal segment + a binary tail.
greeting(Name) ->
    <<"hello, ", Name/binary>>.

%% <<Acc/binary, B:8>> -- the append shape (extend an existing binary).
append_byte(Acc, B) ->
    <<Acc/binary, B:8>>.

%% A WebSocket frame header's first two bytes:
%%   <<Fin:1, 0:3, Opcode:4, 0:1, Len:7>>
%% 1 + 3 + 4 + 1 + 7 = 16 bits = exactly 2 bytes (byte-aligned result). This
%% is the sub-byte CONSTRUCTION case the builder must pack across byte
%% boundaries; the result lands on a byte boundary, so it is a normal binary.
ws_header(Fin, Opcode) ->
    <<Fin:1, 0:3, Opcode:4, 0:1, 5:7>>.

%% --------------------------------------------------------------------------
%% v0.5 Z3 oracle-coverage additions (the carried A2 entries).
%% --------------------------------------------------------------------------

%% <<F:16/float>> -- a 16-bit IEEE-754 half-precision float segment. This is
%% the carried A2 "f16 RNE-fix" entry: the half-precision mantissa is 10 bits,
%% so converting a wider double MUST round-to-nearest-even (the IEEE default),
%% NOT round-toward-zero (truncate) and NOT round-half-up.
%%
%% The value is computed FROM the integer arg `N` as `1.0 + N * (0.5/1024)`,
%% which the OTP compiler CANNOT constant-fold (N is a register) -- verified via
%% `erlc -S`: it emits fconv N + fmul + fadd + a real bs_create_bin float
%% segment. This matters: if the value were a literal the compiler would fold
%% the whole `<<...:16/float>>` to a precomputed binary literal and the runtime
%% f64->f16 path would never run. With N driving it, DREAM's own f16 conversion
%% executes, so this entry actually tests it.
%%
%% N selects half-step offsets from 1.0 (step = 0.5/1024 of the mantissa LSB):
%%   N=0 -> 1.0                    -> <<60,0>>  (exact, mantissa 0)
%%   N=1 -> 1.0 + 0.5/1024 (TIE)   -> <<60,0>>  (RNE -> even mantissa 0)
%%   N=2 -> 1.0 + 1.0/1024 (exact) -> <<60,1>>  (mantissa 1)
%%   N=3 -> 1.0 + 1.5/1024 (TIE)   -> <<60,2>>  (RNE -> even mantissa 2)
%%   N=4 -> 1.0 + 2.0/1024 (exact) -> <<60,2>>  (mantissa 2)
%% The two TIE cases (N=1, N=3) are the RNE proof: a truncating implementation
%% gets N=3 wrong (<<60,1>> instead of <<60,2>>).
%% OTP source: erts/emulator/beam/erl_bits.c (erts_bs_put_float; the 16-bit
%% case routes through the C runtime's IEEE half conversion which uses RNE).
float16(N) ->
    <<(1.0 + N * (0.5 / 1024)):16/float>>.

%% <<F:16/float-little>> -- the little-endian half. Arg-driven (same as
%% float16/1) so the runtime float path runs; the two bytes are byte-swapped
%% relative to float16/1. Drives the little-flag on the 16-bit float segment.
float16_little(N) ->
    <<(1.0 + N * (0.5 / 1024)):16/float-little>>.

%% <<F:16/float>> for the f64->f16 EDGE cases the v0.5 H1 review caught: the
%% conversion must be SINGLE-rounding (OTP's `(_Float16) x` path,
%% erl_bits.c:45-53), not the f64->f32->f16 double-rounding software fallback.
%% `N` selects the f64 via a `case` on the runtime arg, so the compiler cannot
%% constant-fold the `<<F:16/float>>` (verified via `erlc -S`: a real
%% bs_create_bin float segment remains) and DREAM's runtime f16 conversion
%% actually runs. The float literals are exact:
%%   N=0 -> 3.0517578125e-05      (subnormal)            -> <<2,0>>    0x0200
%%   N=1 -> 100000.0              (overflow -> +inf)     -> <<124,0>>  0x7c00
%%   N=2 -> 12.238281437831244    (f64 0x40287A00064D7546,
%%          double-rounding-sensitive)                   -> <<74,31>>  0x4a1f
%% The f32-hop fallback gets all three wrong (0x0001, 0x7e1a=NaN, 0x4a1e).
float16_edge(N) ->
    F = case N of
        0 -> 3.0517578125e-05;
        1 -> 100000.0;
        _ -> 12.238281437831244
    end,
    <<F:16/float>>.

%% <<F:64/float-little>> -- a little-endian 64-bit float. Arg-driven so the
%% runtime float path runs. N=0 -> 1.0 -> the IEEE bytes reversed
%% (<<0,0,0,0,0,0,240,63>>). Drives little-endian on the 64-bit float segment
%% (float64/1 only covers big-endian).
float64_little(N) ->
    <<(1.0 + N * 0.0):64/float-little>>.

%% <<C/utf16>> -- a UTF-16 (big-endian) codepoint segment. The Euro sign
%% (U+20AC) encodes to <<32,172>>. Drives the utf16 bs_create_bin command.
utf16_char(C) ->
    <<C/utf16>>.

%% <<C/utf16-little>> -- little-endian UTF-16. U+20AC -> <<172,32>>.
utf16_char_little(C) ->
    <<C/utf16-little>>.

%% <<C/utf32>> -- a UTF-32 (big-endian) codepoint segment. U+20AC -> the
%% four-byte big-endian encoding <<0,0,32,172>>. Drives the utf32 command.
utf32_char(C) ->
    <<C/utf32>>.
