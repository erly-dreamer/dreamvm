%% Exercises bignum promotion and bignum-to-bignum arithmetic.
%%
%% OTP source: erts/emulator/beam/emu/arith_instrs.tab (overflow check on the
%% small-integer fast path), erts/emulator/beam/big.c:2573 (big_plus/big_minus/
%% big_times limb-level paths). An integer operation whose result exceeds
%% the engine's small-integer range promotes to a heap bignum, beyond
%% DREAM's signed 61-bit TAG_SMALL range as beyond OTP's, so the
%% observable result must match OTP's arbitrary-precision arithmetic
%% exactly.
%%
%% Every operand is a function ARGUMENT, never a literal. Two reasons:
%%   1. A bignum-valued constant expression is constant-folded by the OTP
%%      compiler into an inline wide-integer operand, which the
%%      bignum_inline fixture already covers (the disassembler decodes wide
%%      inline operands rather than rejecting them; see bignum_literal.erl
%%      for standalone bignum literal coverage).
%%   2. Driving via arguments forces every bignum to be produced at runtime by
%%      the arithmetic opcodes -- which is exactly the path under test. The
%%      bignum lives in a register, never in the literal pool.
%%
%% Two coverage classes:
%%   - small-arg -> bignum-result (overflow promotion): both args fit i64 but
%%     the product crosses the small-integer boundary (mul/2, square/1).
%%   - bignum-operand arithmetic (limb-level): an arg is first squared into a
%%     bignum, then that bignum is an operand to a further op so big_plus/
%%     big_minus/big_times run (big_plus_sq/2, big_minus_sq/2, big_times_sq/2).
%%
%% The interp oracle's arg parser is integer-only and cannot pass operands that
%% exceed i64, so all args here are i64-fitting and the bignums are derived.
-module(bignum_arith).
-export([
    mul/2,
    square/1,
    big_plus_sq/2,
    big_times_sq/2,
    big_minus_sq/2
]).

%% small-arg multiply whose product is a bignum (overflow promotion).
mul(A, B) -> A * B.

%% square an i64 arg into a bignum.
square(A) -> A * A.

%% bignum + bignum (big.c big_plus): (A*A) + (B*B), each square a bignum.
big_plus_sq(A, B) -> (A * A) + (B * B).

%% bignum * small (big.c big_times): (A*A) * B, the square a bignum.
big_times_sq(A, B) -> (A * A) * B.

%% bignum - bignum (big.c big_minus): (A*A) - (B*B), each square a bignum.
big_minus_sq(A, B) -> (A * A) - (B * B).
