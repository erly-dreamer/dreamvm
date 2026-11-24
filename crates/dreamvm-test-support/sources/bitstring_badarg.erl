%% Differential fixture for binary-only consumers and partial-byte bitstrings.
%%
%% Whole-byte-only consumers raise `badarg`; `split_binary/2` and bit-syntax
%% construction accept a partial-byte value where OTP does. The nibble builder
%% also covers the mechanism used by `binary:decode_hex2/2` in OTP stdlib.
%%
%% Sub-byte values are obtained by matching a byte-aligned literal binary (which
%% the loader handles without BIT_BINARY_EXT) and extracting a bitstring tail.
%% The tail crosses a function boundary so the compiler cannot constant-fold the
%% downstream BIF calls. Results are returned as atoms / integers / byte-aligned
%% binaries so the oracle's term-notation can express them (the term-notation
%% parser does not yet carry sub-byte literals; a sub-byte VALUE is verified by
%% its bit_size, not by direct comparison).
%%
%% OTP source citations:
%%   binary_to_list/1 badarg on sub-byte: erts .../binary.c (TAIL_BITS != 0)
%%   binary_to_atom/2 badarg on sub-byte: erts .../bif.c::binary_to_atom_2
%%   binary_part/3    badarg on sub-byte: erts .../erl_bif_binary.c
%%   split_binary/2 accepts a bitstring:  erts .../binary.c::split_binary_2:488
%%   decode_hex2 construct mechanism:     lib/stdlib/src/binary.erl:1093
%%
%% Each OTP comment records the result captured from the pinned toolchain.
-module(bitstring_badarg).

-export([
    binary_to_list_badarg/1,
    binary_to_atom_badarg/1,
    binary_part_badarg/1,
    binary_part_live_match_context/1,
    binary_part_ownership_thresholds/0,
    binary_module_rejections/1,
    split_empty_prefix_tail_bits/1,
    split_byte_prefix_first/1,
    split_byte_prefix_tail_bits/1,
    split_error_edges/1,
    ownership_thresholds/0,
    nibble_pair_builds_byte/2,
    nibble_pair_is_binary/2
]).

%% A three-bit tail from a single-byte binary.
%% Skip 5 bits of <<160>> (0b1010_0000) -> the low 3 bits 0b000 = <<0:3>>.
make_tail3(<<_:5, Tail/bitstring>>) -> Tail.

%% --- Whole-byte-only consumers must badarg on a sub-byte value ---

%% binary_to_list/1 on a 3-bit tail: badarg (TAIL_BITS != 0).
%% OTP 29.0.1: binary_to_list_badarg(<<160>>) = badarg
binary_to_list_badarg(Bin) ->
    try _ = binary_to_list(make_tail3(Bin)), ok
    catch error:badarg -> badarg end.

%% binary_to_atom/2 on a 3-bit tail: badarg.
%% OTP 29.0.1: binary_to_atom_badarg(<<160>>) = badarg
binary_to_atom_badarg(Bin) ->
    try _ = binary_to_atom(make_tail3(Bin), utf8), ok
    catch error:badarg -> badarg end.

%% binary_part/3 on a 3-bit tail: badarg.
%% OTP 29.0.1: binary_part_badarg(<<160>>) = badarg
binary_part_badarg(Bin) ->
    try _ = binary_part(make_tail3(Bin), 0, 1), ok
    catch error:badarg -> badarg end.

%% Keep the eight-bit tail on the live match-context path into the fixed
%% gc_bif3 instruction. Materializing it through a standalone bs_get_tail
%% before the call would hide the matchable operand shape.
%% OTP 29.0.5: binary_part_live_match_context(<<16#1fff:13>>) = <<255>>
binary_part_live_match_context(<<_:5, Tail/binary>>) ->
    erlang:binary_part(Tail, 0, 1).

%% binary_part uses OTP's extracted-bitstring storage boundary independently
%% for each whole-byte result. Through 64 bytes the result owns only its value;
%% at 65 bytes it retains the original refcounted allocation.
%% OTP 29.0.1: binary_part_ownership_thresholds() = {64,1024}
binary_part_ownership_thresholds() ->
    Parent = binary:copy(<<16#A5>>, 1024),
    Part64 = binary_part(Parent, 100, 64),
    Part65 = binary_part(Parent, 100, 65),
    {
        binary:referenced_byte_size(Part64),
        binary:referenced_byte_size(Part65)
    }.

classify_binary_only(Fun) ->
    try _ = Fun(), accepted
    catch error:Reason -> Reason end.

%% Representative binary-module families continue to reject the partial value.
%% This guards against accidentally widening unrelated operations when the
%% bitstring-aware referenced-size primitive is enabled.
%% OTP 29.0.1: binary_module_rejections(<<160>>) =
%%   {badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg}
binary_module_rejections(Bin) ->
    Tail = make_tail3(Bin),
    {
        classify_binary_only(fun() -> binary:copy(Tail) end),
        classify_binary_only(fun() -> binary:first(Tail) end),
        classify_binary_only(fun() -> binary:at(Tail, 0) end),
        classify_binary_only(fun() -> binary:decode_unsigned(Tail) end),
        classify_binary_only(fun() -> binary:match(Tail, <<0>>) end),
        classify_binary_only(fun() -> binary:matches(Tail, <<0>>) end),
        classify_binary_only(fun() -> binary:split(Tail, <<0>>) end),
        classify_binary_only(fun() -> binary:encode_hex(Tail) end),
        classify_binary_only(fun() -> binary:part(Tail, 0, 0) end)
    }.

%% --- split_binary/2 ACCEPTS a sub-byte bitstring (does not badarg) ---

%% split_binary(<<0:3>>, 0) = {<<>>, <<0:3>>}. The first half is the empty
%% binary; the second half is the 3-bit tail (verified by its bit_size, since
%% term-notation cannot express a sub-byte value directly).
%% OTP 29.0.1: split_empty_prefix_tail_bits(<<160>>) = 3
split_empty_prefix_tail_bits(Bin) ->
    {<<>>, Tail} = split_binary(make_tail3(Bin), 0),
    bit_size(Tail).

%% --- split_binary/2 on a 1-byte-plus-tail value: first half is whole bytes ---

%% Build a 11-bit value (1 byte + 3-bit tail) by skipping 5 bits of a 2-byte
%% binary, then split at byte 1: first half is the whole leading byte.
make_tail11(<<_:5, Tail/bitstring>>) -> Tail.

%% split at byte 1 -> {<<First:8>>, <<_:3>>}; the first half is byte-aligned.
%% OTP 29.0.1: split_byte_prefix_first(<<255,224>>) = true
%% (<<255,224>> = 0b1111_1111_1110_0000; skip 5 -> 0b111_1110_0000 (11 bits);
%%  split at byte 1 -> first byte = 0b1111_1000 = 248, is a whole-byte binary.)
split_byte_prefix_first(Bin) ->
    {First, _Tail} = split_binary(make_tail11(Bin), 1),
    is_binary(First).

%% split at byte 1 -> the second half is a 3-bit tail.
%% OTP 29.0.1: split_byte_prefix_tail_bits(<<255,224>>) = 3
split_byte_prefix_tail_bits(Bin) ->
    {_First, Tail} = split_binary(make_tail11(Bin), 1),
    bit_size(Tail).

%% Negative, non-integer, and past-the-complete-byte-bound positions remain
%% badarg. A non-bitstring subject is rejected before any extraction.
%% OTP 29.0.1: split_error_edges(<<255,224>>) =
%%   {badarg,badarg,badarg,badarg}
split_error_edges(Bin) ->
    Tail = make_tail11(Bin),
    {
        classify_binary_only(fun() -> split_binary(Tail, -1) end),
        classify_binary_only(fun() -> split_binary(Tail, invalid) end),
        classify_binary_only(fun() -> split_binary(Tail, 2) end),
        classify_binary_only(fun() -> split_binary(not_a_bitstring, 0) end)
    }.

%% --- OTP's 512-bit heap-bits / retained-root boundary ---

%% Return only ordinary integers so the oracle can compare ownership behavior
%% without needing partial-bitstring term notation. The nested extraction goes
%% through a large whole-byte value beginning five bits into Parent; its
%% canonical bytes differ from the retained 1024-byte root.
%%
%% OTP 29.0.1:
%% ownership_thresholds() =
%%   {63,1024,0,1024,1,505,63,1024,1024,64,1024}
ownership_thresholds() ->
    Parent = binary:copy(<<16#A5>>, 1024),
    <<_:5, Small:511/bitstring, _/bitstring>> = Parent,
    <<_:5, Large:513/bitstring, _/bitstring>> = Parent,
    {Empty, Retained} = split_binary(Large, 0),
    {First, CopiedTail} = split_binary(Large, 1),
    <<_:5, Repacked:1600/bitstring, _/bitstring>> = Parent,
    <<_:3, Nested:513/bitstring, _/bitstring>> = Repacked,
    Part64 = binary_part(Parent, 100, 64),
    Part65 = binary_part(Parent, 100, 65),
    {
        binary:referenced_byte_size(Small),
        binary:referenced_byte_size(Large),
        binary:referenced_byte_size(Empty),
        binary:referenced_byte_size(Retained),
        binary:referenced_byte_size(First),
        bit_size(CopiedTail),
        binary:referenced_byte_size(CopiedTail),
        binary:referenced_byte_size(Repacked),
        binary:referenced_byte_size(Nested),
        binary:referenced_byte_size(Part64),
        binary:referenced_byte_size(Part65)
    }.

%% --- The decode_hex construct mechanism (the headline) ---

%% Append a 4-bit nibble to an accumulator binary, exactly as OTP's
%% binary:decode_hex2/2 does. The intermediate `<<Acc/binary-unit:4, N:4>>` is a
%% sub-byte build (chunk 3); two nibbles land a byte-aligned result (the demote
%% invariant -- the value comes back as a plain Repr::Binary).
nibble(Acc, N) -> <<Acc/binary-unit:4, N:4>>.

%% Build a byte from two hex nibbles: (6,6) -> $f = <<"f">>.
%% OTP 29.0.1: nibble_pair_builds_byte(6, 6) = <<102>>
nibble_pair_builds_byte(A, B) ->
    nibble(nibble(<<>>, A), B).

%% The two-nibble result is a whole-byte binary (sub-byte demoted away).
%% OTP 29.0.1: nibble_pair_is_binary(6, 6) = true
nibble_pair_is_binary(A, B) ->
    is_binary(nibble(nibble(<<>>, A), B)).
