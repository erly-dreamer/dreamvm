%% v0.6 opcode-coverage fixture: bs_skip_utf16 (opcode 141) and
%% bs_skip_utf32 (opcode 143) -- skip (discard without binding) one
%% UTF-16 or UTF-32 codepoint in a binary match context.
%%
%% Each exported function returns the REMAINDER of the binary after the
%% skipped codepoint, or the atom `nomatch` when the input fails to
%% match (truncated, invalid codepoint, or empty).
%%
%% The compiler emits `bs_skip_utf16` for patterns of the form
%% `<<_/utf16, Rest/binary>>` and `bs_skip_utf32` for
%% `<<_/utf32, Rest/binary>>`. The endianness suffix selects between
%% big-endian (default) and little-endian variants -- confirmed via
%% `erlc -S` against OTP 29.0.1.
%%
%% OTP source citations:
%%   erts/emulator/beam/emu/ops.tab:1292 (bs_skip_utf16 rewrite)
%%   erts/emulator/beam/emu/ops.tab:1305 (bs_skip_utf32 rewrite)
%%   erts/emulator/beam/erl_bits.c:2210  (erts_bs_get_utf16 body)
%%   lib/compiler/src/beam_ssa_codegen.erl:2467-2468 (emit site)
-module(bs_skip_utf_test).

-export([
    skip_utf16/1,
    skip_utf16_little/1,
    skip_utf32/1,
    skip_utf32_little/1
]).

%% Skip one big-endian UTF-16 codepoint; return the rest.
%% BMP codepoint: 2 bytes consumed.
%% Supplementary (surrogate pair): 4 bytes consumed.
skip_utf16(<<_/utf16, Rest/binary>>) -> Rest;
skip_utf16(_) -> nomatch.

%% Skip one little-endian UTF-16 codepoint; return the rest.
skip_utf16_little(<<_/utf16-little, Rest/binary>>) -> Rest;
skip_utf16_little(_) -> nomatch.

%% Skip one big-endian UTF-32 codepoint; return the rest.
%% Always consumes exactly 4 bytes; branches to nomatch if the
%% 32-bit value is outside the Unicode range or in the surrogate block.
skip_utf32(<<_/utf32, Rest/binary>>) -> Rest;
skip_utf32(_) -> nomatch.

%% Skip one little-endian UTF-32 codepoint; return the rest.
skip_utf32_little(<<_/utf32-little, Rest/binary>>) -> Rest;
skip_utf32_little(_) -> nomatch.
