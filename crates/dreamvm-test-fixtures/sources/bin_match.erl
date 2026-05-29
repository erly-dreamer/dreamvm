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
    signed_byte/1,
    little_word/1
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
