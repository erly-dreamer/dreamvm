%% Differential-oracle corpus for binary-syntax and raise opcodes.
%%
%% Exercises opcodes that beam_disasm reshapes but were absent from the
%% other corpus fixtures:
%%
%%   - bs_get_float2    -> {test,bs_get_float2,Fail,Live,[Ms,Size,Unit,Flags],Dst}
%%                        (beam_disasm.erl:1135-1137)
%%   - bs_get_utf8      -> {test,bs_get_utf8,Lbl,[Ms,Live,Flags,Dst]}
%%   - bs_get_utf16     -> {test,bs_get_utf16,Lbl,[Ms,Live,Flags,Dst]}
%%   - bs_get_utf32     -> {test,bs_get_utf32,Lbl,[Ms,Live,Flags,Dst]}
%%                        (beam_disasm.erl:1215-1229)
%%   - bs_skip_utf8     -> {test,bs_skip_utf8,Lbl,[Ms,Live,Flags]}
%%   - bs_skip_utf16    -> {test,bs_skip_utf16,Lbl,[Ms,Live,Flags]}
%%   - bs_skip_utf32    -> {test,bs_skip_utf32,Lbl,[Ms,Live,Flags]}
%%                        (beam_disasm.erl:1218-1231)
%%   - raise (op 108)   -> {bif,raise,{f,0},[Reg1,Reg2],{x,0}}
%%                        (beam_disasm.erl:1089-1090); emitted by the
%%                        compiler from try-after blocks (v3_core.erl
%%                        after_block/2, cg_instr(resume,...))
%%
%% Compiled with the mise.toml-pinned OTP toolchain and +debug_info:
%%   erlc +debug_info -o tests/fixtures tests/fixtures/disasm_corpus_bs_raise.erl
%% The resulting disasm_corpus_bs_raise.beam is committed.
-module(disasm_corpus_bs_raise).

-export([
    decode_float_and_utf/1,
    skip_utf/1,
    with_cleanup/2
]).

%% Exercises bs_get_float2 (OTP 29 emits it for 32-bit float fields)
%% and bs_get_utf8/16/32 for Unicode code point extraction.
decode_float_and_utf(<<F:32/float, U8/utf8, U16/utf16, U32/utf32, _/binary>>) ->
    {F, U8, U16, U32};
decode_float_and_utf(_) ->
    error.

%% Exercises bs_skip_utf8/16/32: skip Unicode code points without
%% binding them.
skip_utf(<<_/utf8, _/utf16, _/utf32, Rest/binary>>) ->
    Rest;
skip_utf(_) ->
    <<>>.

%% Exercises the raise opcode (op 108 / beam_disasm.erl:1089-1090).
%% try-after blocks generate {bif,raise,{f,0},[Class,Reason],{x,0}}
%% via v3_core after_block/2 -> cg_instr(resume,[A,B],_).
with_cleanup(Fun, CleanupFun) ->
    try
        Fun()
    after
        CleanupFun()
    end.
