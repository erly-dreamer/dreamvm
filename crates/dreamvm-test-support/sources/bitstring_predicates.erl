%% Differential fixture for type and size BIFs on partial-byte bitstrings.
%%
%% Exercises `bit_size/1`, `byte_size/1`, `size/1`, `is_binary/1`, and
%% `is_bitstring/1` on values produced by the binary-match path.
%%
%% Construction strategy: sub-byte tails are obtained by matching a byte-aligned
%% binary (a safe literal the loader handles without `BIT_BINARY_EXT`), then
%% extracting a bitstring tail. The tail crosses a function boundary so the
%% compiler cannot constant-fold `bit_size` / `byte_size` / `is_binary` away.
%%
%% `is_bitstring` on a known-bitstring value is constant-folded to `true` by
%% OTP 29 erlc (the compiler's type system knows the tail is a bitstring), so
%% the byte-aligned controls below admit their argument through an is_binary
%% guard test and return constant `true`; the opaque tail_is_bitstring_3
%% drives the runtime `erlang:is_bitstring/1` BIF through apply/3, whose
%% results the pinned-oracle rows for this module pin.
%%
%% OTP source citations:
%%   bit_size_1:  erts/emulator/beam/erl_bif_guard.c:354
%%   byte_size_1: erts/emulator/beam/erl_bif_guard.c:376
%%   NBYTES macro: erts/emulator/beam/erl_bits.h:27 ((x+7) >> 3, ceiling)
%%   is_binary_1: erts/emulator/beam/erl_bif_op.c:195
%%   is_bitstring_1: erts/emulator/beam/erl_bif_op.c:209
%%
%% Each OTP comment records the result captured from the pinned toolchain.
-module(bitstring_predicates).

-export([
    tail_bit_size_3/1,
    tail_byte_size_3/1,
    tail_size_3/1,
    tail_is_bitstring_3/1,
    tail_is_binary_3/1,
    tail_bit_size_7/1,
    tail_byte_size_7/1,
    tail_is_binary_7/1,
    tail_size_9/1,
    whole_bit_size/1,
    whole_byte_size/1,
    whole_is_binary/1,
    whole_is_bitstring/1
]).

%% Helper: extract a 3-bit tail from a single-byte binary.
%% The call boundary forces the compiler to treat the tail as an opaque
%% bitstring for downstream BIF calls.
-compile({inline, []}).

make_tail3(<<_:5, Tail/bitstring>>) -> Tail.

%% Helper: extract a 7-bit tail from a two-byte binary.
%% 2 bytes = 16 bits; skip 9 bits -> 7-bit tail.
make_tail7(<<_:9, Tail/bitstring>>) -> Tail.

%% Helper: extract a 9-bit tail from a two-byte binary.
make_tail9(<<_:7, Tail/bitstring>>) -> Tail.

%% Keep both the callee and value opaque to the caller's binary-match type
%% information, forcing runtime dispatch of is_bitstring on the partial value.
opaque_apply(Module, Function, Args) -> apply(Module, Function, Args).

%% --- Sub-byte 3-bit tail tests ---

%% bit_size of a 3-bit tail.
%% OTP 29.0.1: tail_bit_size_3(<<160>>) = 3
tail_bit_size_3(Bin) -> erlang:bit_size(make_tail3(Bin)).

%% byte_size of a 3-bit tail: ceil(3/8) = 1.
%% OTP 29.0.1: tail_byte_size_3(<<160>>) = 1
tail_byte_size_3(Bin) -> erlang:byte_size(make_tail3(Bin)).

%% size/1 uses complete bytes (floor), unlike byte_size/1.
%% OTP 29.0.1: tail_size_3(<<160>>) = 0
tail_size_3(Bin) -> erlang:size(make_tail3(Bin)).

%% is_bitstring remains true for an opaque partial-byte value.
%% OTP 29.0.1: tail_is_bitstring_3(<<160>>) = true
tail_is_bitstring_3(Bin) ->
    opaque_apply(erlang, is_bitstring, [make_tail3(Bin)]).

%% is_binary of a 3-bit tail: false (sub-byte, not a whole-byte binary).
%% OTP 29.0.1: tail_is_binary_3(<<160>>) = false
tail_is_binary_3(Bin) -> erlang:is_binary(make_tail3(Bin)).

%% --- Sub-byte 7-bit tail tests ---

%% bit_size of a 7-bit tail.
%% OTP 29.0.1: tail_bit_size_7(<<200,255>>) = 7
tail_bit_size_7(Bin) -> erlang:bit_size(make_tail7(Bin)).

%% byte_size of a 7-bit tail: ceil(7/8) = 1.
%% OTP 29.0.1: tail_byte_size_7(<<200,255>>) = 1
tail_byte_size_7(Bin) -> erlang:byte_size(make_tail7(Bin)).

%% is_binary of a 7-bit tail: false.
%% OTP 29.0.1: tail_is_binary_7(<<200,255>>) = false
tail_is_binary_7(Bin) -> erlang:is_binary(make_tail7(Bin)).

%% A 9-bit value has one complete byte for size/1.
%% OTP 29.0.1: tail_size_9(<<200,255>>) = 1
tail_size_9(Bin) -> erlang:size(make_tail9(Bin)).

%% --- Whole-byte binary control ---

%% bit_size of a byte-aligned binary: 8 * byte_size.
%% OTP 29.0.1: whole_bit_size(<<255>>) = 8
whole_bit_size(Bin) when is_binary(Bin) -> erlang:bit_size(Bin).

%% byte_size of a byte-aligned binary: exact.
%% OTP 29.0.1: whole_byte_size(<<255>>) = 1
whole_byte_size(Bin) when is_binary(Bin) -> erlang:byte_size(Bin).

%% is_binary of a byte-aligned binary: true (guard test + constant-`true` body).
%% OTP 29.0.1: whole_is_binary(<<255>>) = true
whole_is_binary(Bin) when is_binary(Bin) -> erlang:is_binary(Bin).

%% is_bitstring of a byte-aligned binary: true. The compiler admits Bin
%% through an is_binary guard test and folds the body to constant `true`
%% (Bin's static type is plain binary, so no runtime is_bitstring call
%% survives); the runtime BIF path is driven by tail_is_bitstring_3 above.
%% OTP 29.0.1: whole_is_bitstring(<<255>>) = true
whole_is_bitstring(Bin) when is_binary(Bin) -> erlang:is_bitstring(Bin).
