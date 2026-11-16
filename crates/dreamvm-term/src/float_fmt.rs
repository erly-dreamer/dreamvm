//! Float-to-string formatting that matches OTP byte for byte.
//!
//! # What this is
//!
//! [`format_float`] renders an `f64` the way OTP's `io_lib:format("~w"/"~p", [F])`
//! does -- i.e. the shortest decimal string that round-trips back to the same
//! `f64`, laid out with OTP's specific decimal-vs-scientific switch and exponent
//! formatting. This closes a BEAM-compat gap: Rust's default `{}` formatter prints
//! integer-valued floats as bare integers (`1` instead of `1.0`) and uses a
//! different exponent style (`1e10` instead of `1.0e10`).
//!
//! # How OTP does it
//!
//! `~w`/`~p` on a float routes through `io_lib_format:fwrite_g/1`, which calls
//! `float_to_list(Float, [short])`. The `short` option uses the **Ryu** algorithm
//! (`erts/emulator/ryu/`) to produce the shortest round-tripping digit sequence,
//! and `erts/emulator/ryu/to_chars.h`'s `to_chars()` function decides the layout
//! (fixed vs scientific) and emits the characters. This module ports
//! that `to_chars()` logic decision for decision (OTP-28, `to_chars.h` commit referencing MS-STL
//! `e745bad3`).
//!
//! # Where the digits come from
//!
//! Rust's standard library uses a Ryu-derived shortest-digits algorithm for `{}`
//! and `{:e}` on `f64`, producing the same digit sequence as OTP's Ryu in nearly
//! every case. We therefore lean on `{:e}` to obtain
//! `(sign, digits, scientific_exponent)` and then apply OTP's `to_chars()` layout
//! rules verbatim. We do not re-implement Ryu's digit generation -- only OTP's
//! layout decision on top of it, plus one tie-break correction below.
//!
//! ## The one disagreement: round-half-to-even ties
//!
//! When the exact `f64` lies *exactly* halfway between two N-digit decimals, OTP's
//! Ryu rounds the last kept digit to even (`erts/emulator/ryu/d2s.c:245`), whereas
//! Rust's `{:e}` rounds half away from zero, yielding the odd neighbour. Both
//! strings round-trip to the same `f64`, so the divergence is purely the final
//! digit's parity (e.g. `33634736149693.3125` -> OTP `...312`, Rust `...313`).
//! [`round_tie_to_even`] detects these exact midpoints (via `BigInt` rational
//! arithmetic, not an f64 round-trip) and corrects the digit to match OTP. This
//! was found empirically: 15 of a 40k-value adversarial corpus diverged before
//! the fix. See the `round_half_to_even_ties_match_otp` golden test.
//!
//! # OTP's `to_chars` model
//!
//! Ryu hands `to_chars` an integer mantissa `output` with `olength` significant
//! digits and a base-10 exponent `ryu_exponent`, such that the value equals
//! `output * 10^ryu_exponent`. The "scientific exponent" is
//! `ryu_exponent + olength - 1` (the power of ten of the leading digit).
//!
//! From `{:e}` form `d[.ddd]e<sci_exp>`:
//! - `digits` = the mantissa digits with the dot removed; `olength = digits.len()`.
//! - `sci_exp` (the `{:e}` exponent) equals OTP's `scientific_exponent`.
//! - hence `ryu_exponent = sci_exp - (olength - 1)`.

/// Formats an `f64` exactly as OTP's `io_lib:format("~w", [F])` would
/// (verified against the mise-pinned OTP 29.0.5; see the golden tests).
///
/// NaN and the infinities are not representable as Erlang floats and cannot occur
/// in a `Repr::Float` carrying a value produced by BEAM bytecode. We still format
/// them deterministically (`"nan"`, `"inf"`, `"-inf"`) rather than panic, so a
/// stray value never crashes a `Display`. OTP would raise `badarg` on
/// `float_to_list/2` for these; matching that is out of scope for a `Display` impl.
///
/// # Panics
///
/// Does not panic for any `f64` input. NaN and the infinities are handled by
/// the early-return branches above; every finite value takes the shortest-
/// digits path below, whose internal `.expect()` calls (the `{:e}` formatter
/// always emitting an `'e'` and a parseable exponent, and Rust's shortest
/// round-trip digit count for `f64` always fitting `u64`) encode invariants
/// of Rust's own formatter and IEEE-754 `f64`, not conditions a caller's
/// input can violate.
pub fn format_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_string();
    }
    if f.is_infinite() {
        return if f < 0.0 { "-inf" } else { "inf" }.to_string();
    }

    // Decompose via Rust's shortest-digits exponential form. `{:e}` yields
    // `[-]d[.ddd]e<exp>` with no leading zeros and no trailing zeros in the
    // fraction -- i.e. the Ryu shortest digits.
    let sci = format!("{f:e}");
    let (sign, rest) = match sci.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, sci.as_str()),
    };
    let (mantissa, exp_str) = rest.split_once('e').expect("{:e} always has an 'e'");
    let sci_exp: i32 = exp_str.parse().expect("{:e} exponent is an integer");

    // Digit string with the decimal dot removed: these are the significant digits.
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let olength = digits.len() as i32;

    // Ryu's exponent: value == output * 10^ryu_exponent.
    let ryu_exponent = sci_exp - (olength - 1);
    // Integer mantissa. At most 17 significant digits, which fits in u64.
    let output: u64 = digits.parse().expect("digits are decimal");

    // Round-half-to-even tie correction (BEAM-compat).
    //
    // Rust's shortest-`{:e}` formatter and OTP's Ryu (`erts/emulator/ryu/d2s.c`)
    // agree on the digits EXCEPT when the exact `f64` lies exactly halfway
    // between two N-digit decimals. At that tie, OTP rounds the last kept digit
    // to even (`d2s.c:245`: `if (vrIsTrailingZeros && lastRemovedDigit == 5 &&
    // vr % 2 == 0) lastRemovedDigit = 4;`), whereas Rust rounds half away,
    // producing the odd neighbour. Both round-trip to the same `f64`, so the
    // only observable difference is the final digit's parity -- e.g.
    // `33634736149693.3125` formats as `...312` in OTP but `...313` in Rust.
    //
    // Detect and correct: if the last digit is odd and decrementing it by one
    // still round-trips to `f`, we are at such a tie and OTP would have chosen
    // the even (decremented) digit. The decrement never collapses a trailing
    // zero here -- that would yield a *shorter* representation, which Rust's
    // shortest formatter would already have selected.
    let (digits, output) = round_tie_to_even(digits, output, ryu_exponent, f);

    to_chars(&digits, olength, ryu_exponent, output, sign)
}

/// At an exactly-halfway tie, choose the even last digit to match OTP's Ryu.
///
/// `digits` are Rust's shortest significant digits, `output` their integer
/// value, and the represented magnitude is `output * 10^ryu_exponent` (which
/// equals `|f|`). When the last digit is odd, this checks whether `|f|` lies
/// *exactly* halfway between `(output - 1) * 10^ryu_exponent` (even neighbour)
/// and `output * 10^ryu_exponent`. If so, the value is a shortest-
/// representation tie and OTP rounds to the even neighbour, so the last digit
/// is decremented; otherwise the digits are unchanged.
///
/// The midpoint test is exact (no f64 round-trip): at large magnitudes the ULP
/// exceeds the decimal step, so a mere "the candidate also round-trips" check
/// over-fires (e.g. `4503599627370495.5`, whose exact value is *not* a
/// midpoint). We compare exact rationals via `BigInt`: `|f| = m * 2^e` is a
/// tie iff `2*|f| == (2*output - 1) * 10^ryu_exponent`, i.e.
/// `m * 2^(e+1) == (2*output - 1) * 10^ryu_exponent`.
///
/// Only the last significant digit can differ at a tie, so a single-digit
/// decrement suffices (an odd last digit is `1,3,5,7,9`; the decrement never
/// underflows).
fn round_tie_to_even(digits: String, output: u64, ryu_exponent: i32, f: f64) -> (String, u64) {
    if (digits.as_bytes()[digits.len() - 1] - b'0').is_multiple_of(2) {
        return (digits, output);
    }
    if is_exact_midpoint(f.abs(), output, ryu_exponent) {
        let mut bytes = digits.into_bytes();
        let n = bytes.len();
        bytes[n - 1] -= 1;
        (String::from_utf8(bytes).expect("ascii digits"), output - 1)
    } else {
        (digits, output)
    }
}

/// Exact rational test: does the finite positive `f` equal the midpoint
/// `(2*output - 1) / 2 * 10^exp`? Equivalent to `f * 2 == (2*output - 1) * 10^exp`.
///
/// `f` decomposes exactly as `m * 2^e2` (integer `m`, integer power `e2`) from
/// its IEEE-754 bits. Multiply both sides up to integers by absorbing the
/// negative powers of two and ten, then compare `BigInt`s.
fn is_exact_midpoint(f: f64, output: u64, exp: i32) -> bool {
    use num_bigint::BigInt;
    // Exact f = mantissa * 2^e2 (mantissa includes the implicit leading bit).
    let bits = f.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let raw_frac = bits & 0x000f_ffff_ffff_ffff;
    let (mantissa, e2): (u64, i32) = if raw_exp == 0 {
        // Subnormal: no implicit bit, exponent is the minimum.
        (raw_frac, -1074)
    } else {
        (raw_frac | 0x0010_0000_0000_0000, raw_exp - 1075)
    };

    // LHS = 2*f = mantissa * 2^(e2 + 1). RHS = (2*output - 1) * 10^exp.
    // Because (2*output - 1) and 5^exp are odd, LHS and RHS can only be equal
    // if their two-adic valuations match: v_2(mantissa) + e2 + 1 == exp.
    if mantissa == 0 {
        return false;
    }
    let e2p1 = e2 + 1;
    if (mantissa.trailing_zeros() as i32) + e2p1 != exp {
        return false;
    }
    let mut lhs = BigInt::from(mantissa);
    let mut rhs = BigInt::from(2 * output - 1);

    if e2p1 >= 0 {
        lhs <<= e2p1 as u32; // * 2^(e2+1)
    } else {
        rhs <<= (-e2p1) as u32; // move 2^(e2+1) denominator to RHS
    }
    if exp >= 0 {
        rhs *= BigInt::from(10u32).pow(exp as u32);
    } else {
        lhs *= BigInt::from(10u32).pow((-exp) as u32);
    }
    lhs == rhs
}

/// Port of OTP-28 `erts/emulator/ryu/to_chars.h` `to_chars()`, branch for
/// branch.
///
/// `digits` is the significant-digit string (length `olength`), `ryu_exponent` is
/// the base-10 exponent of the least-significant digit, `output` is the integer
/// mantissa, and `sign` is true for negative values (including `-0.0`).
fn to_chars(digits: &str, olength: i32, ryu_exponent: i32, output: u64, sign: bool) -> String {
    let scientific_exponent = ryu_exponent + olength - 1;

    // Decide the fixed-vs-scientific switch band. Mirrors to_chars.h lines 46-93.
    let (lower, upper): (i32, i32) = if olength == 1 {
        (-4, 2)
    } else if scientific_exponent >= 10 {
        (-(olength + 2), 2)
    } else {
        (-(olength + 2), 1)
    };

    let use_fixed = if lower <= ryu_exponent && ryu_exponent <= upper {
        // Edge cases around the 2^53 integer-exactness boundary (to_chars.h 83-85):
        // these large integer-valued mantissas fall in the fixed band by the
        // lower/upper test but OTP forces scientific form.
        let force_scientific = (output >= (1u64 << 53) && ryu_exponent == 0)
            || (output > ((1u64 << 52) / 5) && ryu_exponent == 1)
            || (output > ((1u64 << 51) / 25) && ryu_exponent == 2);
        !force_scientific
    } else {
        false
    };

    let mut out = String::with_capacity(28);
    if sign {
        out.push('-');
    }

    if use_fixed {
        format_fixed(&mut out, digits, olength, ryu_exponent);
    } else {
        format_scientific(&mut out, digits, olength, scientific_exponent);
    }
    out
}

/// Fixed-notation emission. Mirrors to_chars.h lines 105-226.
///
/// `whole_digits = olength + ryu_exponent` is the count of digits left of the
/// decimal point (may be <= 0, in which case leading `0.00...` zeros appear).
fn format_fixed(out: &mut String, digits: &str, olength: i32, ryu_exponent: i32) {
    let whole_digits = olength + ryu_exponent;

    if ryu_exponent > 0 {
        // e.g. "172900.0": all significant digits, then `ryu_exponent` zeros, then ".0".
        out.push_str(digits);
        for _ in 0..ryu_exponent {
            out.push('0');
        }
        out.push_str(".0");
    } else if ryu_exponent == 0 {
        // e.g. "1729.0": all digits then ".0".
        out.push_str(digits);
        out.push_str(".0");
    } else if whole_digits > 0 {
        // e.g. "17.29": split digits at the decimal point.
        out.push_str(&digits[..whole_digits as usize]);
        out.push('.');
        out.push_str(&digits[whole_digits as usize..]);
    } else {
        // e.g. "0.001729": "0." then `-whole_digits` leading zeros then digits.
        out.push_str("0.");
        for _ in 0..(-whole_digits) {
            out.push('0');
        }
        out.push_str(digits);
    }
}

/// Scientific-notation emission. Mirrors to_chars.h lines 229-341.
///
/// OTP always prints a fractional part (single-digit mantissas get ".0"), uses a
/// lowercase `e`, prints a `-` sign on negative exponents only (no `+`), and emits
/// the exponent with no leading zeros.
fn format_scientific(out: &mut String, digits: &str, olength: i32, scientific_exponent: i32) {
    let mut chars = digits.chars();
    let first = chars.next().expect("at least one digit");
    out.push(first);
    out.push('.');
    if olength > 1 {
        out.extend(chars);
    } else {
        // Single-digit mantissa: OTP forces a ".0" fraction.
        out.push('0');
    }

    out.push('e');
    if scientific_exponent < 0 {
        out.push('-');
        // Exponent magnitude, no leading zeros (matches the table-based emission).
        out.push_str(&(-scientific_exponent).to_string());
    } else {
        out.push_str(&scientific_exponent.to_string());
    }
}

/// Render an `f64` as OTP's C `printf("%.<decimals>e", f)` would.
///
/// This is the shared implementation behind `erlang:float_to_list/1,2` (the
/// `{scientific, N}` and legacy `[]` paths) and `lists:concat/1` (which uses
/// the fixed `decimals = 20` form). C's `%e` always emits a signed,
/// two-or-more-digit exponent (`e+00`, `e+09`, `e+123`) and always emits the
/// decimal point; Rust's `{:.Ne}` omits the `+` sign and the two-digit
/// minimum exponent width, so this function applies the same fix-up.
///
/// Examples (OTP 29.0.5 verified):
/// - `format_float_scientific(1.0, 20)` -> `"1.00000000000000000000e+00"`
/// - `format_float_scientific(-0.25, 20)` -> `"-2.50000000000000000000e-01"`
/// - `format_float_scientific(1.5, 4)` -> `"1.5000e+00"`
/// - `format_float_scientific(1.5e99, 4)` -> `"1.5000e+99"`
/// - `format_float_scientific(0.0, 0)` -> `"0e+00"`
///
/// OTP source: `sys_double_to_chars_ext`
/// (`erts_snprintf(buffer, ..., "%.*e", decimals, fp)`).
///
/// # Panics
///
/// Panics if `f` is NaN or infinite: the BIF entrypoints check `Repr::Float`
/// which only holds finite values produced by BEAM bytecode. A NaN/inf in a
/// `Repr::Float` is a VM invariant violation; panic is the correct response.
pub fn format_float_scientific(f: f64, decimals: usize) -> String {
    assert!(
        f.is_finite(),
        "format_float_scientific: NaN/inf is not a valid BEAM float"
    );
    let rust = format!("{f:.decimals$e}", decimals = decimals);
    // Rust gives e.g. "1.000e0" or "-3e0" or "1.5e-5".
    let (mantissa, exp_str) = rust
        .split_once('e')
        .expect("Rust's {:e} formatter always emits an 'e'");
    let exp: i32 = exp_str
        .parse()
        .expect("Rust emits a signed integer exponent");
    // Rust's `{:.Ne}` collapses the mantissa when decimals == 0 (e.g. "1e0").
    // Keep mantissa as-is; fix up the exponent shape only.
    let (sign_char, abs_exp) = if exp < 0 {
        ('-', (-exp) as u32)
    } else {
        ('+', exp as u32)
    };
    // OTP / C printf min exponent width = 2 digits (e+00, e+09, e+123).
    format!("{mantissa}e{sign_char}{abs_exp:02}")
}

#[cfg(test)]
mod tests {
    use super::{format_float, format_float_scientific};

    /// Golden values captured from the mise-pinned OTP 29.0.5 via
    /// `erl -noshell -eval 'io:format("~w~n",[F]), halt().'`.
    ///
    /// Each pair is `(input f64, exact OTP string)`. These pin the
    /// `io_lib:format("~w"/"~p", [F])` output shape against the reference VM.
    const OTP_GOLDEN: &[(f64, &str)] = &[
        // --- task-specified key cases ---
        (1.0, "1.0"),
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (0.1, "0.1"),
        (123.456, "123.456"),
        (1.0e10, "1.0e10"),
        (1.0e-10, "1.0e-10"),
        (2.0e23, "2.0e23"),
        (1.0e23, "1.0e23"),
        // --- decimal-vs-scientific switch band ---
        (0.0001, "0.0001"),
        (1.0e-5, "1.0e-5"),
        (100000.0, "1.0e5"),
        (10000.0, "1.0e4"),
        (99999.0, "99999.0"),
        (999999.0, "999999.0"),
        (9999999.0, "9999999.0"),
        (1.0e15, "1.0e15"),
        (99999999999999.0, "99999999999999.0"),
        (999999999999999.0, "999999999999999.0"),
        (9999999999999998.0, "9.999999999999998e15"),
        (0.001, "0.001"),
        (0.001234, "0.001234"),
        (0.00012345, "1.2345e-4"),
        (12345.678, "12345.678"),
        (1.5e-5, "1.5e-5"),
        (1234567890.0, "1234567890.0"),
        (12345678901234.0, "12345678901234.0"),
        (123456789012345.6, "123456789012345.6"),
        // --- exponent boundaries / format ---
        (1.0e16, "1.0e16"),
        (1.0e17, "1.0e17"),
        (1.0e21, "1.0e21"),
        (1.0e6, "1.0e6"),
        (1.0e7, "1.0e7"),
        (1.0e14, "1.0e14"),
        // --- 2^53 integer-exactness band edge cases ---
        (4.5035996273704955e15, "4503599627370495.5"),
        (9007199254740993.0, "9.007199254740992e15"),
        (1.8014398509481984e16, "1.8014398509481984e16"),
        // --- denormals / extremes ---
        (1.0e308, "1.0e308"),
        (1.0e-308, "1.0e-308"),
        (2.2250738585072014e-308, "2.2250738585072014e-308"),
        (5.0e-324, "5.0e-324"),
        (1.0e-323, "1.0e-323"),
        (1.7976931348623157e308, "1.7976931348623157e308"),
        // --- signs ---
        (-1.0, "-1.0"),
        (-1.5, "-1.5"),
        (-123.456, "-123.456"),
        (-1.0e-10, "-1.0e-10"),
        // --- max significant digits ---
        (1.234567890123456, "1.234567890123456"),
    ];

    #[test]
    fn matches_otp_golden_values() {
        for (input, expected) in OTP_GOLDEN {
            let got = format_float(*input);
            assert_eq!(
                &got, expected,
                "format_float({input:?}) = {got:?}, OTP 29.0.5 expects {expected:?}"
            );
        }
    }

    #[test]
    fn integer_valued_floats_keep_trailing_dot_zero() {
        // The core gap over Rust's `{}`: a float never prints as a bare integer.
        for (input, _) in OTP_GOLDEN {
            let s = format_float(*input);
            assert!(
                s.contains('.') || s.contains('e'),
                "format_float({input:?}) = {s:?} has neither '.' nor 'e' -- looks like a bare integer"
            );
        }
    }

    #[test]
    fn negative_zero_is_distinct() {
        assert_eq!(format_float(-0.0), "-0.0");
        assert_eq!(format_float(0.0), "0.0");
    }

    #[test]
    fn every_output_round_trips_to_the_same_bits() {
        // The whole point of the shortest-round-trip algorithm: parsing the string
        // back yields the identical f64. (Erlang's lexer accepts this float syntax.)
        for (input, _) in OTP_GOLDEN {
            let s = format_float(*input);
            let reparsed: f64 = s.parse().expect("OTP float syntax parses as Rust f64");
            assert_eq!(
                reparsed.to_bits(),
                input.to_bits(),
                "format_float({input:?}) = {s:?} did not round-trip"
            );
        }
    }

    #[test]
    fn non_finite_is_deterministic_not_panicking() {
        // Can't occur in a BEAM-produced float, but Display must not crash on one.
        assert_eq!(format_float(f64::NAN), "nan");
        assert_eq!(format_float(f64::INFINITY), "inf");
        assert_eq!(format_float(f64::NEG_INFINITY), "-inf");
    }

    // Characterisation tests for `format_float_scientific`.
    //
    // All expected values captured from the mise-pinned OTP 29.0.5 via
    // `erl -noshell -eval 'io:format("~s~n",[float_to_list(F,[{scientific,N}])]),halt().'`.
    //
    // OTP source: `erts/emulator/sys/unix/sys_float.c::sys_double_to_chars_ext`
    // (`erts_snprintf(buffer, ..., "%.*e", decimals, fp)`).
    //
    // These tests guard the hoist: they pass on both the pre-hoist duplicates
    // and the shared helper, so a divergence between the two copies would have
    // been caught here.

    /// `decimals = 20` -- the legacy `float_to_list/1` path and
    /// `lists:concat/1` float element path. All from OTP 29.0.5.
    const SCIENTIFIC_20: &[(f64, &str)] = &[
        (1.0, "1.00000000000000000000e+00"),
        (-0.25, "-2.50000000000000000000e-01"),
        (1.5, "1.50000000000000000000e+00"),
        // Single-digit OTP exponent is padded to two: e-05, not e-5.
        (1.0e-5, "1.00000000000000008180e-05"),
        (1.0e10, "1.00000000000000000000e+10"),
        // Three-digit exponents work.
        (1.0e100, "1.00000000000000001590e+100"),
        (1.0e-100, "1.00000000000000001999e-100"),
        // Positive single-digit exponent padded to two: Rust emits e9, fixed to e+09.
        (9.9e9, "9.90000000000000000000e+09"),
        (0.0, "0.00000000000000000000e+00"),
    ];

    /// `decimals = 4` -- spot-checks OTP exponent boundary cases.
    const SCIENTIFIC_4: &[(f64, &str)] = &[
        (1.0, "1.0000e+00"),
        (1.5, "1.5000e+00"),
        // Single-digit exponent padded to two digits.
        (1.5e9, "1.5000e+09"),
        (1.5e-9, "1.5000e-09"),
        // Double-digit exponent unchanged.
        (1.5e99, "1.5000e+99"),
        (1.5e-99, "1.5000e-99"),
        (0.0, "0.0000e+00"),
        (-2.718e5, "-2.7180e+05"),
    ];

    /// `decimals = 0` -- OTP omits the decimal point when no fractional digits.
    const SCIENTIFIC_0: &[(f64, &str)] = &[
        (1.0, "1e+00"),
        (0.0, "0e+00"),
        (-1.5, "-2e+00"),
        (1.0e10, "1e+10"),
    ];

    #[test]
    fn format_float_scientific_20_matches_otp() {
        for (input, expected) in SCIENTIFIC_20 {
            let got = format_float_scientific(*input, 20);
            assert_eq!(
                &got, expected,
                "format_float_scientific({input:?}, 20) = {got:?}, OTP 29.0.5 expects {expected:?}"
            );
        }
    }

    #[test]
    fn format_float_scientific_4_matches_otp() {
        for (input, expected) in SCIENTIFIC_4 {
            let got = format_float_scientific(*input, 4);
            assert_eq!(
                &got, expected,
                "format_float_scientific({input:?}, 4) = {got:?}, OTP 29.0.5 expects {expected:?}"
            );
        }
    }

    #[test]
    fn format_float_scientific_0_matches_otp() {
        for (input, expected) in SCIENTIFIC_0 {
            let got = format_float_scientific(*input, 0);
            assert_eq!(
                &got, expected,
                "format_float_scientific({input:?}, 0) = {got:?}, OTP 29.0.5 expects {expected:?}"
            );
        }
    }

    /// Guard test: single-digit exponent (raw Rust `e5`, `e-5`) is padded to two
    /// digits (`e+05`, `e-05`). This value would have caught a divergence between
    /// the `construction.rs` copy (hardcoded decimals=20) and any variant that
    /// accidentally dropped the `:02` padding.
    #[test]
    fn single_digit_exponent_is_padded_to_two_digits() {
        // OTP: "1.00000000000000008180e-05" -- exponent is "-05", not "-5".
        let got = format_float_scientific(1.0e-5, 20);
        assert!(
            got.contains("e-05"),
            "expected two-digit exponent 'e-05' in {got:?}"
        );
        // Positive single-digit exponent: "1.5000e+09".
        let got2 = format_float_scientific(1.5e9, 4);
        assert!(
            got2.contains("e+09"),
            "expected two-digit exponent 'e+09' in {got2:?}"
        );
    }

    /// Round-half-to-even tie cases where Rust's shortest-`{:e}` formatter
    /// diverges from OTP's Ryu (`erts/emulator/ryu/d2s.c:245`). The exact `f64`
    /// sits exactly halfway between two N-digit decimals; OTP keeps the even
    /// last digit, Rust rounds half-away to the odd neighbour. Each `(bits, otp)`
    /// is keyed by raw IEEE-754 bits so the exact value is unambiguous; the
    /// strings are golden output from OTP 29.0.5 `float_to_list(F, [short])`.
    /// Pre-fix, `format_float` emitted the odd-last-digit form for all of these.
    #[test]
    fn round_half_to_even_ties_match_otp() {
        const TIES: &[(u64, &str)] = &[
            (0xbfcd44fcc30c2aad, "-0.22866782687954892"),
            (0xc33939d2ed168ae1, "-7100452501359329.0"),
            (0xbf910dccbde1b189, "-0.016654204453901342"),
            (0xc31468de8d559669, "-1436201149359514.2"),
            (0xc33683a976e853c9, "-6337213355283401.0"),
            (0xc13e6ded823216b2, "-1994221.5085767922"),
            (0x42c229d18a58b695, "39941636927853.164"),
            (0x430f720870a5d04a, "1106388106656265.2"),
            (0xc1afffe22739b611, "-268431635.61271718"),
            (0xbf6cdc6d9677eebf, "-0.0035230770479282854"),
            (0xc1b6a284162fe686, "-379749398.18711126"),
            (0xc215b1d9ba04ec1c, "-23294537345.230576"),
            (0x42be97328014bd50, "33634736149693.312"),
        ];
        for (bits, otp) in TIES {
            let got = format_float(f64::from_bits(*bits));
            assert_eq!(
                &got,
                otp,
                "tie round-to-even: format_float({:?}) = {got:?}, OTP expects {otp:?}",
                f64::from_bits(*bits)
            );
        }
    }

    /// Over-fire guard: values whose shortest representation legitimately ends
    /// in an odd digit and is NOT a halfway tie. The exact value is closer to
    /// the odd decimal than to the even neighbour, so the tie correction must
    /// leave them unchanged. `4503599627370495.5` is the canonical trap: its
    /// exact value IS `...495.5` (it sits at a 2^-1 ULP boundary), so a naive
    /// "the even neighbour also round-trips" check would wrongly emit `...495.4`.
    #[test]
    fn round_to_even_does_not_overfire_on_non_ties() {
        const NON_TIES: &[(u64, &str)] = &[
            // Exactly representable .5 value -- not a midpoint tie.
            (0x432fffffffffffff, "4503599627370495.5"),
            // Odd-last-digit shortest forms that must stay odd.
            (0xa2736396959139ce, "-9.937516066142791e-143"),
            (0xc3a0b2c44af2b3c0, "-6.01619938319917e17"),
            (0xb632858b2938c104, "-1.267303039941148e-47"),
        ];
        for (bits, otp) in NON_TIES {
            let got = format_float(f64::from_bits(*bits));
            assert_eq!(
                &got,
                otp,
                "non-tie unchanged: format_float({:?}) = {got:?}, OTP expects {otp:?}",
                f64::from_bits(*bits)
            );
        }
    }
}
