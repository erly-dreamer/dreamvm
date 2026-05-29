%% Fixture for inline integer operands that exceed i64.
%%
%% The compact-term `i` tag is arbitrary precision. The compiler routes
%% large *literal* terms through LitT (a `{literal, BigInt}` operand),
%% but arithmetic-BIF operands are emitted *inline* as `i`. So a
%% `gc_bif` with a bignum argument carries an inline integer wider than
%% i64 -- the case this fixture pins. Both a positive (2^64) and a
%% negative (-2^64) inline bignum appear, plus a small inline integer to
%% keep the common (<= i64) path in the same module.
-module(disasm_corpus_bignum).
-export([add_big_pos/1, add_big_neg/1, add_small/1]).

%% 2^64 = 18446744073709551616 -> inline {integer, 2^64} in gc_bif '+'.
add_big_pos(X) -> X + 18446744073709551616.

%% -2^64 -> inline negative {integer, -2^64} in gc_bif '+'.
add_big_neg(X) -> X + (-18446744073709551616).

%% Small operand: stays a 4-bit / multi-byte i64 inline {integer, 7}.
add_small(X) -> X + 7.
