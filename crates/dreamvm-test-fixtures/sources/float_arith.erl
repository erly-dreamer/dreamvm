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
-module(float_arith).
-export([
    fadd_ok/0,
    fsub_ok/0,
    fmul_ok/0,
    fdiv_ok/0,
    ftrunc/0,
    ftrunc_neg/0,
    fround_half_even_2/0,
    fround_half_even_3/0,
    ffloat_of_7/0,
    neg_zero_exact_eq/0,
    neg_zero_arith_eq/0,
    is_float_true/0,
    is_float_false/0,
    fdiv_by_zero/0
]).

%% 1.5 + 2.5 = 4.0
fadd_ok() -> (1.5 + 2.5) =:= 4.0.

%% 5.0 - 2.5 = 2.5
fsub_ok() -> (5.0 - 2.5) =:= 2.5.

%% 2.0 * 3.5 = 7.0
fmul_ok() -> (2.0 * 3.5) =:= 7.0.

%% 7.0 / 2.0 = 3.5
fdiv_ok() -> (7.0 / 2.0) =:= 3.5.

%% trunc/1 on a float returns an integer.
ftrunc() -> trunc(3.7).

ftrunc_neg() -> trunc(-3.7).

%% round/1 uses round-half-away-from-zero. round(2.5) = 3, round(3.5) = 4.
fround_half_even_2() -> round(2.5).
fround_half_even_3() -> round(3.5).

%% float/1 converts an integer to a float; comparing exact-equal to a float
%% literal proves the conversion ran. 7 -> 7.0.
ffloat_of_7() -> float(7) =:= 7.0.

%% -0.0 =:= +0.0 is false (=:= distinguishes the sign of zero on floats).
neg_zero_exact_eq() -> (-0.0 =:= 0.0).

%% Arithmetic normalises -0.0: (-0.0 + 0.0) =:= 0.0 is true.
neg_zero_arith_eq() -> ((-0.0 + 0.0) =:= 0.0).

is_float_true() -> is_float(1.5).
is_float_false() -> is_float(7).

%% Float division by zero raises error:badarith (no IEEE infinity on the BEAM).
fdiv_by_zero() -> 1.0 / element(1, {0.0}).
