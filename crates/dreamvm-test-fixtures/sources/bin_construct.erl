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
    ws_header/2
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
