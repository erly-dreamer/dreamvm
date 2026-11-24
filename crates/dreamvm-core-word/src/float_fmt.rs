//! Float-to-string formatting matching OTP's `io_lib:format("~w"/"~p", [F])`
//! and `erlang:float_to_list/1,2` byte for byte.
//!
//! Matches OTP 29 observable `erts/emulator/ryu/to_chars.h` (`to_chars`)
//! scientific-vs-fixed formatting and `erts/emulator/ryu/d2s.c`
//! round-half-to-even midpoint tie behavior using Rust `std`'s `{:e}` digits
//! and an allocation-free 2-adic / 5-adic midpoint check.

/// Formats an `f64` identically to OTP's `io_lib:format("~w", [F])` /
/// `float_to_list(F, [short])` (verified against pinned OTP 29.0.5).
///
/// Non-finite IEEE-754 values (`NaN`, `inf`, `-inf`) cannot arise from BEAM
/// float operations, and render deterministically without panicking.
#[must_use]
pub fn format_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_string();
    }
    if f.is_infinite() {
        return if f < 0.0 { "-inf" } else { "inf" }.to_string();
    }

    let sci = format!("{f:e}");
    let (sign, rest) = match sci.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, sci.as_str()),
    };
    let (mantissa, exp_str) = rest.split_once('e').expect("{:e} always has an 'e'");
    let sci_exp: i32 = exp_str.parse().expect("{:e} exponent is an integer");

    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let olength = digits.len() as i32;

    let ryu_exponent = sci_exp - (olength - 1);
    let output: u64 = digits.parse().expect("digits are decimal");

    let (digits, output) = round_tie_to_even(digits, output, ryu_exponent, f);
    to_chars(&digits, olength, ryu_exponent, output, sign)
}

/// At an exact halfway tie between `(output - 1) * 10^ryu_exponent` and
/// `output * 10^ryu_exponent`, decrement an odd final digit to match OTP's
/// round-half-to-even rule (`erts/emulator/ryu/d2s.c`).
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

/// Exact rational midpoint check without heap allocation:
/// tests `2 * f == (2 * output - 1) * 10^exp`.
///
/// Decomposing `f = mantissa * 2^e2` (`1 <= mantissa < 2^53`), write
/// `mantissa = odd_m * 2^tz` where `odd_m` is odd (`tz = mantissa.trailing_zeros()`).
/// Since `2 * output - 1` (`< 2 * 10^17 < 2^58`) and `5^|exp|` are both odd,
/// unique prime factorization requires `tz + e2 + 1 == exp` for the 2-adic
/// valuation and `odd_m == (2 * output - 1) * 5^exp` (for `exp >= 0`) or
/// `odd_m * 5^(-exp) == 2 * output - 1` (for `exp < 0`) for the odd parts.
/// Both `odd_m` and `2 * output - 1` fit in `u64`, so any `u64` overflow of
/// `5^|exp|` or the product proves inequality immediately.
fn is_exact_midpoint(f: f64, output: u64, exp: i32) -> bool {
    let bits = f.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let raw_frac = bits & 0x000f_ffff_ffff_ffff;
    let (mantissa, e2): (u64, i32) = if raw_exp == 0 {
        (raw_frac, -1074)
    } else {
        (raw_frac | 0x0010_0000_0000_0000, raw_exp - 1075)
    };
    if mantissa == 0 {
        return false;
    }
    let tz = mantissa.trailing_zeros();
    let e2p1 = e2 + 1;
    if (tz as i32) + e2p1 != exp {
        return false;
    }
    let odd_m = mantissa >> tz;
    let odd_rhs = 2 * output - 1;
    if exp >= 0 {
        5u64.checked_pow(exp as u32)
            .and_then(|pow5| odd_rhs.checked_mul(pow5))
            == Some(odd_m)
    } else {
        5u64.checked_pow((-exp) as u32)
            .and_then(|pow5| odd_m.checked_mul(pow5))
            == Some(odd_rhs)
    }
}

fn to_chars(digits: &str, olength: i32, ryu_exponent: i32, output: u64, sign: bool) -> String {
    let scientific_exponent = ryu_exponent + olength - 1;

    let (lower, upper): (i32, i32) = if olength == 1 {
        (-4, 2)
    } else if scientific_exponent >= 10 {
        (-(olength + 2), 2)
    } else {
        (-(olength + 2), 1)
    };

    let use_fixed = if lower <= ryu_exponent && ryu_exponent <= upper {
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

fn format_fixed(out: &mut String, digits: &str, olength: i32, ryu_exponent: i32) {
    let whole_digits = olength + ryu_exponent;

    if ryu_exponent > 0 {
        out.push_str(digits);
        for _ in 0..ryu_exponent {
            out.push('0');
        }
        out.push_str(".0");
    } else if ryu_exponent == 0 {
        out.push_str(digits);
        out.push_str(".0");
    } else if whole_digits > 0 {
        out.push_str(&digits[..whole_digits as usize]);
        out.push('.');
        out.push_str(&digits[whole_digits as usize..]);
    } else {
        out.push_str("0.");
        for _ in 0..(-whole_digits) {
            out.push('0');
        }
        out.push_str(digits);
    }
}

fn format_scientific(out: &mut String, digits: &str, olength: i32, scientific_exponent: i32) {
    let mut chars = digits.chars();
    let first = chars.next().expect("at least one digit");
    out.push(first);
    out.push('.');
    if olength > 1 {
        out.extend(chars);
    } else {
        out.push('0');
    }

    out.push('e');
    if scientific_exponent < 0 {
        out.push('-');
        out.push_str(&(-scientific_exponent).to_string());
    } else {
        out.push_str(&scientific_exponent.to_string());
    }
}

/// Render a finite `f64` identically to OTP's `sys_double_to_chars_ext`
/// (`printf("%.*e", decimals, f)`), padding positive/negative exponents to at
/// least two digits (`e+00`, `e-05`, `e+100`).
///
/// # Panics
///
/// Panics if `f` is `NaN` or infinite.
#[must_use]
pub fn format_float_scientific(f: f64, decimals: usize) -> String {
    assert!(
        f.is_finite(),
        "format_float_scientific: NaN/inf is not a valid BEAM float"
    );
    let rust = format!("{f:.decimals$e}", decimals = decimals);
    let (mantissa, exp_str) = rust
        .split_once('e')
        .expect("Rust {:e} formatter always emits an 'e'");
    let exp: i32 = exp_str
        .parse()
        .expect("Rust emits a signed integer exponent");
    let (sign_char, abs_exp) = if exp < 0 {
        ('-', (-exp) as u32)
    } else {
        ('+', exp as u32)
    };
    format!("{mantissa}e{sign_char}{abs_exp:02}")
}

#[cfg(test)]
mod tests {
    use super::{format_float, format_float_scientific};

    const OTP_GOLDEN: &[(f64, &str)] = &[
        (1.0, "1.0"),
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (0.1, "0.1"),
        (123.456, "123.456"),
        (1.0e10, "1.0e10"),
        (1.0e-10, "1.0e-10"),
        (2.0e23, "2.0e23"),
        (1.0e23, "1.0e23"),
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
        (1.0e16, "1.0e16"),
        (1.0e17, "1.0e17"),
        (1.0e21, "1.0e21"),
        (1.0e6, "1.0e6"),
        (1.0e7, "1.0e7"),
        (1.0e14, "1.0e14"),
        (4.5035996273704955e15, "4503599627370495.5"),
        (9007199254740993.0, "9.007199254740992e15"),
        (1.8014398509481984e16, "1.8014398509481984e16"),
        (1.0e308, "1.0e308"),
        (1.0e-308, "1.0e-308"),
        (2.2250738585072014e-308, "2.2250738585072014e-308"),
        (5.0e-324, "5.0e-324"),
        (1.0e-323, "1.0e-323"),
        (1.7976931348623157e308, "1.7976931348623157e308"),
        (-1.0, "-1.0"),
        (-1.5, "-1.5"),
        (-123.456, "-123.456"),
        (-1.0e-10, "-1.0e-10"),
        (1.234567890123456, "1.234567890123456"),
    ];

    #[test]
    fn matches_otp_golden_values_and_round_trips() {
        for (input, expected) in OTP_GOLDEN {
            let got = format_float(*input);
            assert_eq!(&got, expected, "format_float({input:?}) = {got:?}");
            let reparsed: f64 = got.parse().expect("valid Rust f64 syntax");
            assert_eq!(reparsed.to_bits(), input.to_bits());
        }
        assert_eq!(format_float(f64::NAN), "nan");
        assert_eq!(format_float(f64::INFINITY), "inf");
        assert_eq!(format_float(f64::NEG_INFINITY), "-inf");
    }

    #[test]
    fn round_half_to_even_ties_and_non_ties_match_otp() {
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
            assert_eq!(&format_float(f64::from_bits(*bits)), otp);
        }

        const NON_TIES: &[(u64, &str)] = &[
            (0x432fffffffffffff, "4503599627370495.5"),
            (0xa2736396959139ce, "-9.937516066142791e-143"),
            (0xc3a0b2c44af2b3c0, "-6.01619938319917e17"),
            (0xb632858b2938c104, "-1.267303039941148e-47"),
        ];
        for (bits, otp) in NON_TIES {
            assert_eq!(&format_float(f64::from_bits(*bits)), otp);
        }

        assert_eq!(
            format_float_scientific(1.0e-5, 20),
            "1.00000000000000008180e-05"
        );
        assert_eq!(format_float_scientific(1.5e9, 4), "1.5000e+09");
        assert_eq!(format_float_scientific(-1.5, 0), "-2e+00");
    }
}
