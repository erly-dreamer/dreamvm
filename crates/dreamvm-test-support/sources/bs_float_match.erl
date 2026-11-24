%% Bit-syntax differential-sweep fixture: float SEGMENT MATCHING, with a
%% focus on the non-finite (NaN / +/-inf) edge that OTP rejects.
%%
%% The headline behaviour this fixture pins:
%%
%%   Matching a float segment `<<F:N/float>>` against bytes that decode to
%%   NaN or +/-infinity FAILS THE MATCH (function_clause / no match), at every
%%   IEEE width (16/32/64). OTP does this in `erts_bs_get_float_2`
%%   (erts/emulator/beam/erl_bits.c:574-592): after copying the bits and
%%   decoding the double, `ERTS_FP_ERROR_THOROUGH(p, f.fd, return
%%   THE_NON_VALUE)` returns THE_NON_VALUE for a non-finite result, which the
%%   call site observes as a branch to the fail label. A finite value matches
%%   and binds normally.
%%
%% This is a silent BEAM-compat hazard: a VM that decodes the bits and binds
%% the NaN/inf would take the WRONG clause. Each clause here returns a
%% plain oracle-comparable term (a float or an atom), and the inputs are
%% byte-aligned literal binaries the loader handles without BIT_BINARY_EXT.
%%
%% The non-finite f32 bytes are obtained by CONSTRUCTING an f32 segment from a
%% finite f64 that overflows the f32 range (`<<1.0e40:32/float>>` =
%% <<127,128,0,0>> = +inf) -- construction stores non-finite floats fine; only
%% the match side rejects them. The f64 NaN/inf bytes are literal.
%%
%% Each `%% OTP 29.0.1:` comment records the live result the oracle pins.
-module(bs_float_match).

-export([
    match_f64/1,
    match_f32/1,
    match_f16/1,
    finite_or_nonfinite_64/1,
    finite_or_nonfinite_32/1,
    finite_or_nonfinite_16/1,
    roundtrip_f32_overflow/1
]).

%% Bare float match: a finite value binds; a non-finite one is function_clause.
%% OTP 29.0.1: match_f64(<<63,240,0,0,0,0,0,0>>) = 1.0
%% OTP 29.0.1: match_f64(<<127,248,0,0,0,0,0,0>>) = function_clause (NaN)
%% OTP 29.0.1: match_f64(<<127,240,0,0,0,0,0,0>>) = function_clause (+inf)
match_f64(<<F:64/float>>) -> F.

%% OTP 29.0.1: match_f32(<<63,128,0,0>>) = 1.0
%% OTP 29.0.1: match_f32(<<127,192,0,0>>) = function_clause (NaN)
%% OTP 29.0.1: match_f32(<<127,128,0,0>>) = function_clause (+inf)
match_f32(<<F:32/float>>) -> F.

%% OTP 29.0.1: match_f16(<<60,0>>) = 1.0
%% OTP 29.0.1: match_f16(<<126,0>>) = function_clause (NaN 0x7E00)
%% OTP 29.0.1: match_f16(<<124,0>>) = function_clause (+inf 0x7C00)
match_f16(<<F:16/float>>) -> F.

%% The same as a guarded fallthrough so the result is always a value (no
%% exception): the first clause matches only a FINITE float; a non-finite one
%% falls through to `nonfinite`. This pins the branch direction directly.
%% OTP 29.0.1: finite_or_nonfinite_64(<<63,240,0,0,0,0,0,0>>) = {finite, 1.0}
%% OTP 29.0.1: finite_or_nonfinite_64(<<127,248,0,0,0,0,0,0>>) = nonfinite
%% OTP 29.0.1: finite_or_nonfinite_64(<<127,240,0,0,0,0,0,0>>) = nonfinite
%% OTP 29.0.1: finite_or_nonfinite_64(<<255,240,0,0,0,0,0,0>>) = nonfinite
finite_or_nonfinite_64(<<F:64/float, _/binary>>) -> {finite, F};
finite_or_nonfinite_64(_) -> nonfinite.

%% OTP 29.0.1: finite_or_nonfinite_32(<<63,128,0,0>>) = {finite, 1.0}
%% OTP 29.0.1: finite_or_nonfinite_32(<<127,192,0,0>>) = nonfinite
%% OTP 29.0.1: finite_or_nonfinite_32(<<127,128,0,0>>) = nonfinite
%% OTP 29.0.1: finite_or_nonfinite_32(<<255,128,0,0>>) = nonfinite
finite_or_nonfinite_32(<<F:32/float, _/binary>>) -> {finite, F};
finite_or_nonfinite_32(_) -> nonfinite.

%% OTP 29.0.1: finite_or_nonfinite_16(<<60,0>>) = {finite, 1.0}
%% OTP 29.0.1: finite_or_nonfinite_16(<<126,0>>) = nonfinite (NaN)
%% OTP 29.0.1: finite_or_nonfinite_16(<<124,0>>) = nonfinite (+inf)
%% OTP 29.0.1: finite_or_nonfinite_16(<<252,0>>) = nonfinite (-inf)
finite_or_nonfinite_16(<<F:16/float, _/binary>>) -> {finite, F};
finite_or_nonfinite_16(_) -> nonfinite.

%% End-to-end: CONSTRUCT an f32 from a finite f64 that overflows f32 (-> +inf
%% bytes), then try to MATCH it back as an f32. Construction succeeds (the +inf
%% bytes are stored), but the match rejects the non-finite value, so this
%% returns `nonfinite`. With a finite input it returns the bound float.
%% OTP 29.0.1: roundtrip_f32_overflow(1.0e40) = nonfinite
%% OTP 29.0.1: roundtrip_f32_overflow(1.5) = {finite, 1.5}
roundtrip_f32_overflow(X) ->
    Bin = <<X:32/float>>,
    case Bin of
        <<F:32/float>> -> {finite, F};
        _ -> nonfinite
    end.
