%% Exercises the INLINE wide-integer operand path in the IR lowerer.
%%
%% Distinct from bignum_literal.erl (which forces a compound LitT ETF entry)
%% and bignum_arith.erl (which derives bignums at runtime from i64 args). Here
%% every bignum is a *constant-folded inline integer operand* on the `i` tag.
%%
%% Historically the OTP compiler folds a bare `1 bsl 100` (or a crypto/ns
%% constant) into an inline `{integer, BigValue}` operand of a `move` or a
%% `gc_bif`. erly-beam-disasm used to reject inline integers wider than i64 as
%% IntegerTooWide; ERLY-2 changed it to yield `Operand::BigInteger(BigInt)` for
%% the spill while keeping `Operand::Integer(i64)` for the in-range case. This
%% fixture is the loader/IR side of that fix: each inline operand below must
%% promote to a full-precision Repr::BigInt (with eager demote-when-fits).
%%
%% OTP source: the `i` tag is arbitrary precision -- `beam_asm:encode/2` emits
%% any integer inline via `to_bytes`/`negative_to_bytes`, and
%% `beam_disasm:decode_int` reconstructs it via `build_arg`/`decode_negative`.
%% Disassembly observed on an earlier mise pin, OTP 28.3: `pos/0` decoded to
%% `{move,{integer,1267650600228229401496703205376},{x,0}}` and `add_wide/1`
%% to `{gc_bif,'+',...,[{x,0},{integer,18446744073709551616}],{x,0}}`.
-module(bignum_inline).
-export([pos/0, neg/0, at_max/0, over_max/0, add_wide/1]).

%% Positive inline bignum literal: 2^100, well beyond i64. -> Repr::BigInt.
pos() -> 1 bsl 100.

%% Negative inline bignum literal: -(2^100). -> Repr::BigInt (Minus sign).
neg() -> -(1 bsl 100).

%% i64::MAX exactly: stays an inline Operand::Integer(i64) and an Int term.
%% Guards the lower boundary of the eager-demote invariant.
at_max() -> 9223372036854775807.

%% i64::MAX + 1: first value that spills to Operand::BigInteger; must stay a
%% Repr::BigInt (it does NOT fit i64) -- the upper boundary of eager demote.
over_max() -> 9223372036854775808.

%% Inline bignum (2^64) as a gc_bif '+' operand. With an i64-fitting X the
%% result is a bignum; bignum arithmetic must match C BEAM byte-for-byte.
add_wide(X) -> X + 18446744073709551616.
