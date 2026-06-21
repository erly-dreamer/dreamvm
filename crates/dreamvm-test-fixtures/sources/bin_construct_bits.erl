%% Bit-level binary CONSTRUCT fixture (bit-binary chunk 3): the mirror of the
%% chunk-2 match fixture. Each clause CONSTRUCTS a genuinely non-byte-aligned
%% bitstring (a `BitBinary`) via `bs_create_bin`.
%%
%% Before chunk 3 every sub-byte construction here raised
%% `InterpError::UnsupportedInstruction` ("bitstring Repr deferred") at
%% `BinaryBuilder::finish`, because DREAM's byte-granular `Repr::Binary` could
%% not carry a sub-byte result. Chunk 3 makes `finish` return
%% `Term::bitstring(bytes, 0, bit_len)`, which demotes a byte-aligned result
%% back to `Repr::Binary` and keeps a genuine sub-byte result as a
%% `Repr::BitBinary`. `BuildError::Unaligned` is deleted -- a sub-byte result
%% is now representable.
%%
%% Discipline (same as chunk 2): every exported function returns only
%% oracle-comparable terms (integers, tuples, byte-aligned binaries). It does
%% NOT return a raw sub-byte bitstring nor call `bit_size/1` / `byte_size/1` on
%% one -- the size/type-test BIFs over `BitBinary` are bit-binary chunk 4. The
%% sub-byte RESULT is proven by RE-MATCHING the constructed value back into the
%% integers it was built from: a correct `BitBinary` re-feeds a `bs_start_match`
%% (the chunk-2 BitBinary arm) and yields integers the oracle pins against
%% C BEAM. Construction failing or producing wrong bits surfaces as a mismatched
%% re-match result.
%%
%% This drives, on the CONSTRUCT side only:
%%   * `bs_create_bin` with sub-byte integer segments summing to a non-byte
%%     total (mk3, one_six, three_fields)
%%   * a `binary`/`bitstring` segment whose source is a sub-byte `BitBinary`
%%     (concat: `<<A/bitstring, B/bitstring>>`) -- OTP lowers the first segment
%%     to `append` (unit 1) over a sub-byte accumulator
%%   * appending a sub-byte field to a byte-aligned binary
%%     (append_bit: `<<Bin/binary, Flag:1>>`)
%%   * the canonical-demote control: a construction whose bits sum to a byte
%%     multiple must come back as `Repr::Binary` (pad_to_byte + is_binary).
%%
%% OTP source for the builder bit semantics this fixture exercises:
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.c:1019 (erts_bs_put_integer;
%%     masks to num_bits, lays out MSB-first / byte-reversed for little)
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.c:1271 (erts_bs_put_binary;
%%     accepts any is_bitstring source, copies num_bits from its bit offset)
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.c:1297
%%     (erts_bs_put_binary_all; `size % unit != 0` -> badarg, i.e. a sub-byte
%%     source in a `/binary` (unit 8) segment)
%%   ~/github/erlang/otp/erts/emulator/beam/emu/bs_instrs.tab (bs_create_bin)
%%
%% Each `%% OTP 29.0.1:` comment records the live `erl` result the oracle pins.
-module(bin_construct_bits).

-export([
    mk3/1,
    one_six/2,
    three_fields/3,
    concat/2,
    append_bit/2,
    pad_to_byte/1,
    pad_is_binary/1,
    subbyte_into_binary_seg/2,
    subbyte_into_bitstring_seg/2,
    subbyte_then_byte_into_binary/2
]).

%% A single 3-bit integer field: `<<X:3>>` -- the minimal sub-byte result.
%% Re-matched back into the 3-bit integer to pin the constructed bits.
%% OTP 29.0.1: mk3(5) = 5, mk3(2) = 2
mk3(X) ->
    Bin = <<X:3>>,
    <<V:3>> = Bin,
    V.

%% Two sub-byte fields summing to 7 bits: `<<A:1, B:6>>`. Re-matched into the
%% pair. The total (7) is not a byte multiple, so the result is a BitBinary.
%% OTP 29.0.1: one_six(1, 2) = {1, 2}
one_six(A, B) ->
    Bin = <<A:1, B:6>>,
    <<X:1, Y:6>> = Bin,
    {X, Y}.

%% Three sub-byte fields summing to 10 bits: `<<X:3, Y:5, Z:2>>`. Re-matched
%% into the triple. Exercises packing fields across a byte boundary (the 5-bit
%% Y straddles bit 8) with a non-byte total.
%% OTP 29.0.1: three_fields(5, 17, 3) = {5, 17, 3}
three_fields(X, Y, Z) ->
    Bin = <<X:3, Y:5, Z:2>>,
    <<A:3, B:5, C:2>> = Bin,
    {A, B, C}.

%% Concatenate two sub-byte bitstrings: `<<A/bitstring, B/bitstring>>`. The
%% args are plain integers (the harness term parser has no `<<X:N>>` literal),
%% so the two sub-byte sources are built inside: A = <<P:3>> (3 bits),
%% B = <<Q:6>> (6 bits), the concat result is 9 bits. OTP lowers the first
%% segment to `append` (unit 1) over the sub-byte A and the second to a
%% `binary` (unit 1) segment over the sub-byte B -- both require the builder to
%% accept a `BitBinary` source. Re-matched into the original fields.
%% OTP 29.0.1: concat(5, 2) = {5, 2}
concat(P, Q) ->
    A = <<P:3>>,
    B = <<Q:6>>,
    Bin = <<A/bitstring, B/bitstring>>,
    <<R1:3, R2:6>> = Bin,
    {R1, R2}.

%% Append a single sub-byte field to a WHOLE binary: `<<Bin/binary, Flag:1>>`.
%% With Bin = <<255>> (8 bits) and Flag = 1 the result is 9 bits. Drives the
%% byte-aligned-prefix-then-sub-byte-field path (the destination is byte-aligned
%% when the 1-bit field arrives). Re-matched into {Byte, Bit}.
%% OTP 29.0.1: append_bit(<<255>>, 1) = {255, 1}
append_bit(Bin, Flag) ->
    R = <<Bin/binary, Flag:1>>,
    <<Byte:8, Bit:1>> = R,
    {Byte, Bit}.

%% CANONICAL-DEMOTE CONTROL: a construction whose bits sum to a BYTE multiple
%% must come back as a plain `Repr::Binary`, not a `BitBinary`. The arg is the
%% plain integer N; the 3-bit source S = <<N:3>> is built inside, then padded
%% with 5 zero bits to a whole byte: `<<S/bitstring, 0:5>>` = 8 bits. Re-matched
%% into the single byte. For N = 5 the bits are 101 00000 = 1010_0000 = 160.
%% OTP 29.0.1: pad_to_byte(5) = 160
pad_to_byte(N) ->
    S = <<N:3>>,
    R = <<S/bitstring, 0:5>>,
    <<Byte:8>> = R,
    Byte.

%% The companion to pad_to_byte: the byte-aligned construction is a true binary,
%% so `is_binary/1` is `true` (the canonical-repr invariant: a byte-aligned
%% result is `Repr::Binary`, never `BitBinary`). Proves byte-aligned
%% construction is unchanged by chunk 3.
%% OTP 29.0.1: pad_is_binary(5) = true
pad_is_binary(N) ->
    S = <<N:3>>,
    R = <<S/bitstring, 0:5>>,
    is_binary(R).

%% Build an N-bit sub-byte source from a runtime integer. Lives behind a
%% function boundary so the source reaches the segment as a runtime BitBinary
%% (the compiler cannot constant-fold it and emit a compile-time badarg).
mk(N, V) -> <<V:N>>.

%% A sub-byte source in a `/binary` (unit 8) segment must raise `badarg`, not
%% silently append the partial bits. OTP's `erts_bs_append` rejects a source
%% whose bit length is not a multiple of the segment unit
%% (erl_bits.c:1297 erts_bs_put_binary_all, size % unit != 0 -> badarg). The
%% catch returns the atom `badarg` so the oracle pins the exception as a value.
%% N is the sub-byte width (e.g. 3); a non-multiple-of-8 width must fail.
%% OTP 29.0.1: subbyte_into_binary_seg(3, 5) = badarg
subbyte_into_binary_seg(N, V) ->
    try _ = <<(mk(N, V))/binary>>, ok
    catch error:badarg -> badarg end.

%% The companion contract: a `/bitstring` (unit 1) segment ACCEPTS the same
%% sub-byte source (any bit length is valid). The result's bit_size is the
%% source width, proving the bits landed. This is the boundary that must stay
%% open while the `/binary` path closes.
%% OTP 29.0.1: subbyte_into_bitstring_seg(3, 5) = 3
subbyte_into_bitstring_seg(N, V) ->
    R = <<(mk(N, V))/bitstring>>,
    bit_size(R).

%% A sub-byte source followed by a whole byte in a `/binary` segment is still
%% `badarg`: the unit-8 alignment check applies regardless of later segments.
%% OTP 29.0.1: subbyte_then_byte_into_binary(7, 1) = badarg
subbyte_then_byte_into_binary(N, V) ->
    try _ = <<(mk(N, V))/binary, 9>>, ok
    catch error:badarg -> badarg end.
