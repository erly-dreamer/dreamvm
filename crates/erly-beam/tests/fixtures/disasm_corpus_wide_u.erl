%% Differential-oracle corpus for `u`-tag operands beyond a machine word.
%%
%% The compact-term `u` tag is arbitrary precision, exactly like `i`, and
%% the OTP compiler does emit `u` values past 64 bits: a bit size in a
%% `bs_match` command list is copied straight from the source pattern, so
%% a tail size of 2^64 becomes `{ensure_exactly, 2^64 + 8}`. This is the
%% shape `erts/emulator/test/bs_match_tail_SUITE:huge_tail_3/1` carries;
%% a decoder that caps `u` at 64 bits rejects a `.beam` that C BEAM loads
%% and runs.
%%
%% C BEAM does not reject it: `beam_file.c`'s `beamreader_read_tagged`
%% retags an out-of-word non-`i` operand `TAG_o` ("overflow") and carries
%% it valueless to the opcode transformation, where
%% `bs_test_tail2 Fail=f _Ms=xy o => jump Fail` (`emu/ops.tab`,
%% `jit/x86/ops.tab`) turns the unsatisfiable tail size into a branch to
%% the fail label. `beam_disasm.erl` keeps the number instead and prints
%% `{ensure_exactly, 18446744073709551624}`, which is what this oracle
%% entry pins us against.
%%
%% The four clauses walk the encoding widths that matter:
%%   exact_small/1 -- 16#1001 + 8 bits, a multi-byte `u` inside a word
%%   exact_word/1  -- 2^31 + 8 bits, still inside a word
%%   exact_high/1  -- 2^63 + 8 bits, inside u64 but past i64
%%   exact_wide/1  -- 2^64 + 8 bits, the `u` that needs 9 value bytes
%%
%% The committed beam was compiled with OTP 29 (compiler 10.0.3) and
%% +debug_info:
%%   erlc +debug_info -o tests/fixtures tests/fixtures/disasm_corpus_wide_u.erl
%% The resulting disasm_corpus_wide_u.beam is committed.
-module(disasm_corpus_wide_u).
-export([exact_small/1, exact_word/1, exact_high/1, exact_wide/1]).

%% {ensure_exactly, 4105} -- multi-byte `u`, comfortably inside u64.
exact_small(<<B:8, _:16#1001>>) -> B.

%% {ensure_exactly, 2147483656} -- wider `u`, still inside u64.
exact_word(<<B:8, _:16#8000_0000>>) -> B.

%% {ensure_exactly, 9223372036854775816} -- 2^63 + 8: fits u64, not i64.
exact_high(<<B:8, _:16#8000_0000_0000_0000>>) -> B.

%% {ensure_exactly, 18446744073709551624} -- 2^64 + 8, past u64.
exact_wide(<<B:8, _:16#1_0000_0000_0000_0000>>) -> B.
