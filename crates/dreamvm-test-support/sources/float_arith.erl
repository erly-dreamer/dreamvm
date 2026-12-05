%% Exercises the float-arithmetic opcodes, which are an entirely separate
%% instruction family from the integer arithmetic path.
%%
%% OTP source: erts/emulator/beam/emu/float_instrs.tab:62-76 (fadd/fsub/fmul/
%% fdiv and the fconv/fmove float-register moves). Float div-by-zero raises
%% error:badarith -- OTP does NOT produce an IEEE infinity (verified against
%% OTP 28.3: `1.0 / 0.0` -> ** exception error: badarith).
%%
%% The interp oracle's expected-value parser handles integers and atoms but
%% not float literals, so the float results are folded into observable terms:
%%   - arithmetic results are compared against a known float with =:= and the
%%     boolean atom (true/false) is returned;
%%   - ftrunc/fround return integers (the trunc/round BIFs);
%%   - the div-by-zero path raises error:badarith (asserted via the exception
%%     path, reason = badarith).
%% This keeps the fixture self-contained while still driving the real fadd/
%% fsub/fmul/fdiv opcodes.
%%
%% The nullary functions above are constant-folded by the OTP compiler (the
%% operands are literals), so they verify the float-result *value* but do not
%% emit the fadd/fsub/fmul/fdiv/fconv opcodes. The arity-taking functions below
%% (added for v0.5 A3) take integer arguments the compiler cannot fold, forcing
%% the real float-opcode sequence: `fconv` coerces each integer argument into a
%% float register, the arith op runs FR-to-FR, and the boxed result is folded
%% back into an oracle-observable integer/boolean (the interp oracle's
%% expected-value parser handles integers and atoms, not float literals).
%%
%% OTP source: erts/emulator/beam/emu/float_instrs.tab:38-86
%% (fconv / FLOAT_OP / i_fadd..i_fdiv / i_fnegate); the finite-check in
%% FLOAT_OP raises error:badarith on overflow / div-by-zero (no IEEE inf/nan).
-module(float_arith).
-export([
    fadd_ok/0,
    fsub_ok/0,
    fmul_ok/0,
    fdiv_ok/0,
    math_pi/0,
    math_tau/0,
    math_sin_zero/1,
    math_pow_2_8/2,
    math_sqrt_domain/1,
    math_sin_badarg/1,
    math_erf_bits/1,
    math_erfc_bits/1,
    ftrunc/0,
    ftrunc_neg/0,
    fround_half_away_2/0,
    fround_half_away_3/0,
    ffloat_of_7/0,
    neg_zero_exact_eq/0,
    neg_zero_arith_eq/0,
    is_float_true/0,
    is_float_false/0,
    fdiv_by_zero/0,
    %% v0.5 A3: argument-taking variants that defeat constant folding.
    fadd_args/2,
    fadd_repeat/1,
    fsub_args/2,
    fmul_args/2,
    fdiv_args/2,
    fneg_arg/1,
    fconv_int/1,
    fmixed/2,
    fdiv_zero_args/2,
    foverflow/2,
    %% v0.5 Z3 oracle-coverage pass: the carried A3 bignum-fconv entry.
    bignum_fconv_roundtrip/1,
    bignum_fconv_arith/1,
    fconv_bits/1,
    select_float/1,
    select_dense/1,
    select_atom/1
]).

%% 1.5 + 2.5 = 4.0
fadd_ok() -> (1.5 + 2.5) =:= 4.0.

%% 5.0 - 2.5 = 2.5
fsub_ok() -> (5.0 - 2.5) =:= 2.5.

%% 2.0 * 3.5 = 7.0
fmul_ok() -> (2.0 * 3.5) =:= 7.0.

%% 7.0 / 2.0 = 3.5
fdiv_ok() -> (7.0 / 2.0) =:= 3.5.

%% OTP math.erl defines both constants as ordinary BEAM functions.
math_pi() -> math:pi() =:= 3.1415926535897932.
math_tau() -> math:tau() =:= 6.2831853071795864.
math_sin_zero(X) -> math:sin(X) =:= 0.0.
math_pow_2_8(X, Y) -> math:pow(X, Y) =:= 256.0.
math_sqrt_domain(X) -> math:sqrt(X).
math_sin_badarg(X) -> math:sin(X).
math_erf_bits(X) ->
    <<Bits:64/unsigned>> = <<(math:erf(float(X))):64/float>>,
    Bits.
math_erfc_bits(X) ->
    <<Bits:64/unsigned>> = <<(math:erfc(float(X))):64/float>>,
    Bits.

%% trunc/1 on a float returns an integer.
ftrunc() -> trunc(3.7).

ftrunc_neg() -> trunc(-3.7).

%% round/1 uses round-half-away-from-zero. round(2.5) = 3, round(3.5) = 4.
fround_half_away_2() -> round(2.5).
fround_half_away_3() -> round(3.5).

%% float/1 converts an integer to a float, and =:= distinguishes floats from
%% integers, so passing pins the 7 -> 7.0 value contract. Like the other
%% nullary exports this is constant-folded by the compiler: it drives no
%% fconv opcode; fconv_int/1 is the runtime-conversion witness.
ffloat_of_7() -> float(7) =:= 7.0.

%% -0.0 =:= +0.0 is false (=:= distinguishes the sign of zero on floats).
neg_zero_exact_eq() -> (-0.0 =:= 0.0).

%% Arithmetic normalises -0.0: (-0.0 + 0.0) =:= 0.0 is true.
neg_zero_arith_eq() -> ((-0.0 + 0.0) =:= 0.0).

is_float_true() -> is_float(1.5).
is_float_false() -> is_float(7).

%% Float division by zero raises error:badarith (no IEEE infinity on the BEAM).
fdiv_by_zero() -> 1.0 / element(1, {0.0}).

%% ---------------------------------------------------------------------------
%% v0.5 A3 argument-taking variants. Each takes integer args (which the
%% interp oracle's arg parser supports) so the OTP compiler emits the real
%% fconv + float-arith opcode sequence rather than folding a constant.
%%
%% The float result is folded into an oracle-observable BOOLEAN by comparing
%% (`=:=`) the arg-driven LHS against a folded float-literal RHS. This avoids
%% the trunc/round/float number BIFs (out of scope for the float-opcode work;
%% they are separate gc_bif arith BIFs, not float_instrs.tab opcodes) while
%% still driving fconv/fadd/fsub/fmul/fdiv/fnegate on the LHS.
%% ---------------------------------------------------------------------------

%% (A + 0.0) + (B + 0.0) =:= 5.0. Emits fconv A, fconv B, fadd, then `=:=`.
fadd_args(A, B) -> ((A + 0.0) + (B + 0.0)) =:= 5.0.

%% Sustained typed-bytecode workload for generated-release measurement. The
%% positive runtime argument defeats constant folding, while the float-register
%% instructions keep both static and dynamic native admission closed.
fadd_repeat(0) -> true;
fadd_repeat(N) when is_integer(N), N > 0 ->
    true = ((N + 0.0) + 2.0) > 0.0,
    fadd_repeat(N - 1).

%% (A + 0.0) - (B + 0.0) =:= 5.0. fadd_args's sibling for fsub.
fsub_args(A, B) -> ((A + 0.0) - (B + 0.0)) =:= 5.0.

%% (A + 0.0) * (B + 0.0) =:= 6.0. Drives fmul.
fmul_args(A, B) -> ((A + 0.0) * (B + 0.0)) =:= 6.0.

%% (A + 0.0) / (B + 0.0) =:= 3.5. Drives fdiv.
fdiv_args(A, B) -> ((A + 0.0) / (B + 0.0)) =:= 3.5.

%% -(A + 0.0) =:= -5.0. Drives fnegate.
fneg_arg(A) -> (-(A + 0.0)) =:= -5.0.

%% fconv of an integer: (A + 0.0) coerces A into a float register via fconv,
%% then =:= the same value as a literal proves the conversion ran.
fconv_int(A) -> (A + 0.0) =:= 7.0.

%% Mixed integer/float arithmetic: A is converted via fconv, multiplied by a
%% float literal, then a second integer B is converted and added.
%% (3 * 2.0 + 4) =:= 10.0.
fmixed(A, B) -> ((A * 2.0) + (B + 0.0)) =:= 10.0.

%% Float division by zero through arguments raises error:badarith.
%% The compiler cannot fold this because B comes from a register.
fdiv_zero_args(A, B) -> (A + 0.0) / (B + 0.0).

%% Float overflow raises error:badarith (the finite-check, not +inf).
%% 1.0e308 * 1.0e308 = inf -> badarith. Args are integers scaled into the
%% overflow range by multiplication so the compiler cannot fold.
foverflow(A, B) -> (A * 1.0e308) * (B * 1.0e308).

%% ---------------------------------------------------------------------------
%% v0.5 Z3: the carried A3 "bignum-fconv" entry. The `fconv` opcode coerces an
%% INTEGER register operand into a float register. fconv_int/1 above covers the
%% small-int (i64) path; this pair covers the BIGNUM path -- an integer that
%% does not fit i64 must still `fconv` to the nearest double. Both derive the
%% bignum at runtime via X*X (X = 5000000000 -> 2.5e19, > i64::MAX and exactly
%% representable as a double), so the compiler cannot constant-fold it and the
%% loader's inline-literal guard never sees it -- the interp oracle's
%% integer-only arg parser supplies X.
%%
%% These DELIBERATELY avoid float/1 and trunc/1: those are separate gc_bif
%% number BIFs (erlang:float/1, erlang:trunc/1) that A3 did not register, so
%% calling them would test unregistered-BIF surface rather than the fconv
%% opcode. `(B + 0.0)` emits exactly `fconv {x},{fr}` on the bignum operand
%% (verified via `erlc -S`: gc_bif '*' -> fconv -> fadd -> '=:='), which is the
%% A3 surface under test.
%%
%% Verified against OTP 28.3:
%%   B  = 5000000000 * 5000000000 = 25000000000000000000  (> i64::MAX)
%%   B2 = 6000000000 * 6000000000 = 36000000000000000000
%%   (B  + 0.0) =:= 2.5e19  -> true   (fconv of a bignum operand)
%%   (B2 + 0.0) =:= 3.6e19  -> true   (a second magnitude, distinct mantissa)
%% OTP source: float_instrs.tab fconv (coerces the boxed bignum operand into
%% the FR bank via big_to_double, big.c).

%% (X*X + 0.0) =:= 2.5e19, X = 5000000000. Drives fconv on a bignum operand.
bignum_fconv_roundtrip(X) ->
    B = X * X,
    (B + 0.0) =:= 2.5e19.

%% (X*X + 0.0) =:= 3.6e19, X = 6000000000. A second bignum magnitude so the
%% oracle pins fconv precision at more than one point.
bignum_fconv_arith(X) ->
    B = X * X,
    (B + 0.0) =:= 3.6e19.

%% Expose the exact IEEE-754 bits produced by the real fconv path. Returning
%% an integer keeps the differential oracle independent of decimal float
%% formatting and makes one-ULP differences visible.
fconv_bits(N) ->
    F = N + 0.0,
    <<Bits:64/unsigned-big>> = <<F:64/float-big>>,
    Bits.

%% Keep the selector in an argument so the compiler emits a real `select_val`
%% table whose activated literals are boxed floats. This catches dispatch paths
%% that handle only the small-integer index and reject the exact activated
%% owner needed for the linear literal comparison.
select_float(X) ->
    case X of
        1.5 -> one_point_five;
        2.5 -> two_point_five;
        _ -> other
    end.

%% Distinct results retain a dense integer select_val table rather than a
%% merged range guard. Floats with the same numeric value must miss it.
select_dense(X) ->
    case X of
        0 -> zero;
        1 -> one;
        2 -> two;
        3 -> three;
        4 -> four;
        5 -> five;
        6 -> six;
        7 -> seven;
        8 -> eight;
        9 -> nine;
        10 -> ten;
        11 -> eleven;
        12 -> twelve;
        13 -> thirteen;
        14 -> fourteen;
        15 -> fifteen;
        _ -> other
    end.

%% Atom cases have no dense integer index and import only immediate literals.
select_atom(X) ->
    case X of
        first -> first_match;
        second -> second_match;
        _ -> other
    end.
