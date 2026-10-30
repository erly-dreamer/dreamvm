%% A1 (v0.5) acceptance fixture: real binary pattern matching.
%%
%% Exercises the consume/match side of the bit syntax -- the bs_match
%% combined opcode (OTP 25+), bs_start_match*, and bs_get_tail -- against
%% byte-aligned binaries, which is the shape HTTP/header/proc_lib/logger
%% parsing hits.
%%
%% OTP source citation for the opcode set this fixture drives:
%%   ~/github/erlang/otp/erts/emulator/beam/emu/ops.tab:1102 (bs_match)
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bits.c:170 (get_integer_2)
%%   ~/github/erlang/otp/lib/compiler/src/beam_disasm.erl:1462
%%     (resolve_bs_match_commands)
%%
%% Each exported function returns a term the differential oracle can compare
%% against C BEAM run on the same input.
-module(bin_match).

-export([
    parse_header/1,
    fixed_prefix/1,
    sum_words/1,
    call_sum_words/1,
    signed_byte/1,
    little_word/1,
    scalar_external/2,
    scalar_external_entry/2,
    %% v0.5 Z3 oracle-coverage pass: sub-byte field extraction + a skip command.
    %% (utf8/float SEGMENT MATCHING is deliberately NOT covered here: OTP emits
    %% those as standalone bs_get_utf8 / bs_get_float2 opcodes, which A1 did not
    %% model -- see dreamvm-ir/src/lib.rs and lower.rs. Adding them would be new
    %% opcode support, an A-tier feature, not a Z3 oracle-coverage entry.)
    ws_header/1,
    skip_first/1
]).

%% <<Len:16, Type:8, Rest/binary>> -- the canonical length-tagged frame.
%% Returns {Len, Type, Rest}. Drives a 16-bit integer extraction, an 8-bit
%% integer extraction, and a get_tail.
parse_header(<<Len:16, Type:8, Rest/binary>>) ->
    {Len, Type, Rest};
parse_header(_) ->
    nomatch.

%% Match a fixed literal prefix then bind the remainder. Drives the
%% `=:=` bs_match command (literal compare) plus get_tail.
fixed_prefix(<<"GET ", Path/binary>>) ->
    {get, Path};
fixed_prefix(<<"POST ", Body/binary>>) ->
    {post, Body};
fixed_prefix(_) ->
    other.

%% Sum two 16-bit big-endian words. Drives two integer extractions in one
%% match context.
sum_words(<<A:16, B:16>>) ->
    A + B;
sum_words(_) ->
    error.

%% Bytecode wrapper for generated-release AOT certification. The wrapper stays
%% interpreted and reaches the retained sum_words/1 entry through a local call.
call_sum_words(Binary) ->
    sum_words(Binary).

%% A non-tail external call whose scalar result is used by the caller.
scalar_external(Binary, N) ->
    binary_match_admission:scalar_words(Binary, 0) * N.

scalar_external_entry(Binary, N) ->
    scalar_external(Binary, N).

%% Extract a single signed 8-bit value. Drives the signed flag.
signed_byte(<<V:8/signed>>) ->
    V;
signed_byte(_) ->
    error.

%% Extract a 16-bit little-endian word. Drives the little flag.
little_word(<<W:16/little>>) ->
    W;
little_word(_) ->
    error.

%% --------------------------------------------------------------------------
%% v0.5 Z3 oracle-coverage additions (the carried A1 entries + gap fill).
%% --------------------------------------------------------------------------

%% A WebSocket frame header's first two bytes, the carried A1 entry. This is
%% the SUB-BYTE field-extraction shape: five fields packed across two bytes
%%   <<Fin:1, Rsv:3, Opcode:4, Mask:1, Len:7, Rest/binary>>
%% 1 + 3 + 4 + 1 + 7 = 16 bits = 2 bytes, then a byte-aligned binary tail.
%% Returns {Fin, Rsv, Opcode, Mask, Len, Rest}. This drives the sub-byte
%% integer-extraction commands of bs_match (segment sizes that are not byte
%% multiples) -- the case parse_header/1 (all byte-aligned) never reaches.
ws_header(<<Fin:1, Rsv:3, Opcode:4, Mask:1, Len:7, Rest/binary>>) ->
    {Fin, Rsv, Opcode, Mask, Len, Rest};
ws_header(_) ->
    nomatch.

%% Skip the first byte, bind the rest. Drives a `skip` bs_match command
%% (`_:8`) followed by get_tail -- the "drop a tag byte, keep the payload"
%% shape. The original A1 fixture never drove a `skip` command.
skip_first(<<_:8, Rest/binary>>) ->
    Rest;
skip_first(_) ->
    error.
