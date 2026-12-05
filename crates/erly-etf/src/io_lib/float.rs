//! Float rendering matching OTP observable `io_lib` float formatting.
//!
//! Two distinct paths, matching OTP:
//!
//! - **shortest round-trip** (`~w`/`~p`/`~g`-default float): matches OTP's
//!   `float_to_list(F, [short])` shortest representation with Erlang's
//!   fixed-vs-scientific notation-choice logic. The shortest decimal
//!   digit sequence and its power-of-ten exponent come from Rust's
//!   `{:e}` formatter (also a shortest round-trip); Erlang's
//!   fixed-vs-scientific decision and layout are then applied to those
//!   digits.
//!
//! - **fixed precision** (`~e`/`~f`/`~g` with an explicit precision): matches
//!   OTP's `io_lib_format:fwrite_e`/`fwrite_f`/`fwrite_g` over the
//!   `%.20e` full form (`float_to_list(F)`: one leading digit plus 20
//!   fractional digits, 21 significant in total). Rust's
//!   `{:.20e}` produces the identical mantissa digits, so `float_data`
//!   parses that into `(digits, exponent)` and the `float_e`/`float_f`
//!   rounding helpers match `io_lib_format` observable formatting.

use std::fmt::{self, Write as _};

struct StackBuffer<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuffer<N> {
    fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len])
            .expect("fmt::Write receives valid UTF-8 strings")
    }
}

impl<const N: usize> fmt::Write for StackBuffer<N> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let end = self.len.checked_add(value.len()).ok_or(fmt::Error)?;
        let destination = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        destination.copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// `io_lib_format:fwrite_g/1`: the shortest round-trip form
/// (`float_to_list(F, [short])`). Used by `~w` and `~p` term rendering;
/// the `~g` control's no-precision default is the precision-6
/// [`float_g`] path below instead.
///
/// `f` is always finite: every `f64` reaching this path comes from
/// `EtfFloat::value()`, and `EtfFloat` is a validated identity type whose
/// only constructor (`TryFrom<f64>`) rejects NaN/Infinity, while the ETF
/// decoder rejects non-finite float bytes with `DecodeError::NonFiniteFloat`.
/// This mirrors OTP: `binary_to_term` raises `badarg` on non-finite float
/// bytes, so a non-finite float never enters a term graph there either. The
/// finiteness `debug_assert` documents that construction guarantee; the
/// scientific-split helpers below rely on it (`{:e}` always carries an `e`
/// for a finite value).
pub(crate) fn fwrite_g_shortest(f: f64) -> String {
    debug_assert!(
        f.is_finite(),
        "EtfFloat guarantees finite; non-finite float bytes are rejected at ETF decode"
    );
    let sign = f.is_sign_negative();
    let abs = f.abs();

    // Rust `{:e}` gives the shortest scientific form: "<d>[.<digits>]e<exp>".
    let mut sci = StackBuffer::<64>::new();
    write!(&mut sci, "{abs:e}").expect("finite f64 scientific form fits stack buffer");
    let (digits, sci_exp) = split_scientific(sci.as_str());
    // `digits` is the shortest significant-digit string (no dot, no leading
    // zeros beyond a single "0" for zero); olength is its length.
    let olength = digits.len() as i32;
    let output_high_bit = digits.parse::<u64>().ok();
    // Ryu exponent: power of ten multiplying the integer `digits`.
    let ryu_exponent = sci_exp - (olength - 1);
    let scientific_exponent = sci_exp;

    let fmt = choose_format(olength, ryu_exponent, scientific_exponent, output_high_bit);

    let mut out = String::new();
    if sign {
        out.push('-');
    }
    match fmt {
        Fmt::Fixed => render_fixed(&mut out, digits.as_bytes(), olength, ryu_exponent),
        Fmt::Scientific => {
            render_scientific(&mut out, digits.as_bytes(), olength, scientific_exponent)
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Fmt {
    Fixed,
    Scientific,
}

/// Fixed-vs-scientific notation threshold matching OTP's `to_chars` decision.
fn choose_format(
    olength: i32,
    ryu_exponent: i32,
    scientific_exponent: i32,
    output: Option<u64>,
) -> Fmt {
    let (lower, upper) = if olength == 1 {
        (-4, 2)
    } else if scientific_exponent >= 10 {
        (-(olength + 2), 2)
    } else {
        (-(olength + 2), 1)
    };

    if lower <= ryu_exponent && ryu_exponent <= upper {
        // Edge cases around the 2^53 integer boundary (to_chars.h lines 83-86).
        if let Some(o) = output {
            let two53 = 1u64 << 53;
            let hit = (o >= two53 && ryu_exponent == 0)
                || (o > ((1u64 << 52) / 5) && ryu_exponent == 1)
                || (o > ((1u64 << 51) / 25) && ryu_exponent == 2);
            if hit {
                return Fmt::Scientific;
            }
        }
        Fmt::Fixed
    } else {
        Fmt::Scientific
    }
}

/// Render the fixed form. `digits` is the significant-digit ASCII slice.
fn render_fixed(out: &mut String, digits: &[u8], olength: i32, ryu_exponent: i32) {
    let whole_digits = olength + ryu_exponent;
    if ryu_exponent >= 0 {
        // "1729.0" / "172900.0": digits, then ryu_exponent zeros, then ".0".
        out.push_str(std::str::from_utf8(digits).unwrap());
        for _ in 0..ryu_exponent {
            out.push('0');
        }
        out.push_str(".0");
    } else if whole_digits > 0 {
        // "17.29": split at whole_digits.
        let wd = whole_digits as usize;
        out.push_str(std::str::from_utf8(&digits[..wd]).unwrap());
        out.push('.');
        out.push_str(std::str::from_utf8(&digits[wd..]).unwrap());
    } else {
        // "0.001729": "0." then -whole_digits leading zeros, then digits.
        out.push_str("0.");
        for _ in 0..(-whole_digits) {
            out.push('0');
        }
        out.push_str(std::str::from_utf8(digits).unwrap());
    }
}

/// Render the scientific form. Erlang always writes ".0" for a single digit
/// and omits the "+" on a positive exponent.
fn render_scientific(out: &mut String, digits: &[u8], olength: i32, scientific_exponent: i32) {
    out.push(digits[0] as char);
    out.push('.');
    if olength == 1 {
        out.push('0');
    } else {
        out.push_str(std::str::from_utf8(&digits[1..]).unwrap());
    }
    out.push('e');
    write!(out, "{scientific_exponent}").expect("String writes are infallible");
}

/// Split Rust `{:e}` output `"<int>[.<frac>]e<exp>"` into the joined
/// significant digits and the scientific exponent.
fn split_scientific(s: &str) -> (String, i32) {
    // `{:e}` always carries an `e` for a finite f64; EtfFloat guarantees the
    // input is finite (NaN/Inf would render as "nan"/"inf" with no exponent).
    let (mantissa, exp) = s
        .split_once('e')
        .expect("finite EtfFloat: {:e} always has an exponent");
    let exp: i32 = exp.parse().expect("exponent is an integer");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    (digits, exp)
}

// ---------------------------------------------------------------------------
// Fixed-precision path: float_data + float_e / float_f
// ---------------------------------------------------------------------------

/// `io_lib_format:float_data/1`: returns `(digits, exponent)` where `digits`
/// is the `%.20e` full form from `float_to_list(F)` (one leading digit plus
/// 20 fractional digits, point stripped, 21 significant digits in total)
/// and `exponent` is the decimal exponent **plus one** (OTP's
/// `list_to_integer(E) + 1`).
fn float_data(abs: f64) -> (Vec<u8>, i32) {
    // Rust `{:.20e}` matches OTP's `%.20e` mantissa digits exactly.
    let mut formatted = StackBuffer::<64>::new();
    write!(&mut formatted, "{abs:.20e}")
        .expect("finite f64 full scientific form fits stack buffer");
    // Finite by EtfFloat construction, so `{:.20e}` always carries an `e`.
    let (mantissa, exp) = formatted
        .as_str()
        .split_once('e')
        .expect("finite EtfFloat: scientific form has an exponent");
    let digits: Vec<u8> = mantissa.bytes().filter(|b| *b != b'.').collect();
    let exp: i32 = exp.parse().expect("exponent");
    (digits, exp + 1)
}

/// `signbit/1`.
fn signbit(f: f64) -> &'static str {
    if f.is_sign_negative() { "-" } else { "" }
}

/// `io_lib_format:fwrite_e` core (`float_e`): scientific form with `p`
/// significant figures. `p >= 2`.
pub(crate) fn float_e(f: f64, p: i32) -> String {
    let abs = f.abs();
    let (ds, e) = float_data(abs);
    let mut out = String::from(signbit(f));
    out.push_str(&abs_float_e(&ds, e, p));
    out
}

fn abs_float_e(ds: &[u8], e: i32, p: i32) -> String {
    // float_man(Ds, 1, P-1)
    let (mantissa, carry) = float_man_i(ds, 1, p - 1);
    if carry && mantissa.first() == Some(&b'0') {
        // {[$0|Fs], true} -> [[$1|Fs] | float_exp(E)]
        let mut s = String::from("1");
        s.push_str(std::str::from_utf8(&mantissa[1..]).unwrap());
        s.push_str(&float_exp(e));
        s
    } else {
        // {Fs, false} -> [Fs | float_exp(E-1)]
        let mut s = String::from_utf8(mantissa).unwrap();
        s.push_str(&float_exp(e - 1));
        s
    }
}

/// `io_lib_format:fwrite_f` core (`float_f`): fixed-point with `p` decimals.
/// `p >= 1`.
pub(crate) fn float_f(f: f64, p: i32) -> String {
    let abs = f.abs();
    let (ds, e) = float_data(abs);
    let mut out = String::from(signbit(f));
    out.push_str(&abs_float_f(&ds, e, p));
    out
}

fn abs_float_f(ds: &[u8], e: i32, p: i32) -> String {
    if e <= 0 {
        // Prepend (-E + 1) zeros and set E to 1.
        let mut new_ds = vec![b'0'; (-e + 1) as usize];
        new_ds.extend_from_slice(ds);
        return abs_float_f(&new_ds, 1, p);
    }
    let (fs, carry) = float_man_i(ds, e, p);
    if carry {
        let mut s = String::from("1");
        s.push_str(std::str::from_utf8(&fs).unwrap());
        s
    } else {
        String::from_utf8(fs).unwrap()
    }
}

/// `float_man(Ds, I, Dc)`: integer-part form. `I` digits before the dot,
/// `Dc` decimals. Returns `(chars, carry)`.
fn float_man_i(ds: &[u8], i: i32, dc: i32) -> (Vec<u8>, bool) {
    let integer_digits = usize::try_from(i).expect("float mantissa integer count is non-negative");
    let decimal_digits = usize::try_from(dc).expect("float mantissa precision is non-negative");
    let kept_digits = integer_digits
        .checked_add(decimal_digits)
        .expect("float mantissa length fits usize");
    let output_len = kept_digits
        .checked_add(1)
        .expect("float mantissa plus decimal point fits usize");
    let mut out = Vec::with_capacity(output_len);

    for digit_index in 0..kept_digits {
        if digit_index == integer_digits {
            out.push(b'.');
        }
        out.push(ds.get(digit_index).copied().unwrap_or(b'0'));
    }
    if integer_digits == kept_digits {
        out.push(b'.');
    }

    // OTP rounds half-up from the first discarded digit only. Propagate
    // that carry backwards in place, skipping the decimal point. If every
    // retained digit was 9, leave them as zeroes and report the final carry
    // to abs_float_e/abs_float_f, exactly as float_man/3 does.
    let mut carry = ds.get(kept_digits).is_some_and(|digit| *digit >= b'5');
    if carry {
        for byte in out.iter_mut().rev() {
            if *byte == b'.' {
                continue;
            }
            if *byte == b'9' {
                *byte = b'0';
            } else {
                *byte += 1;
                carry = false;
                break;
            }
        }
    }
    (out, carry)
}

/// `float_exp(E)`: `"e+N"` for `E >= 0`, `"eN"` (with embedded minus) for
/// `E < 0`: `integer_to_list(E)` carries the sign for negatives.
fn float_exp(e: i32) -> String {
    if e >= 0 {
        format!("e+{e}")
    } else {
        format!("e{e}")
    }
}

/// `io_lib_format:fwrite_g` with explicit precision `p >= 1`. Chooses the
/// `f` form for `0.1 <= |F| < 1.0e4` (and where it prints correctly), else
/// the `e` form. Returns the unpadded body; field padding is applied by the
/// caller.
pub(crate) fn float_g(f: f64, p: i32) -> String {
    let a = f.abs();
    // E classification per fwrite_g/5.
    let e = if a < 1.0e-1 {
        -2
    } else if a < 1.0e0 {
        -1
    } else if a < 1.0e1 {
        0
    } else if a < 1.0e2 {
        1
    } else if a < 1.0e3 {
        2
    } else if a < 1.0e4 {
        3
    } else {
        i32::MAX // sentinel for the `fwrite_f`-disqualifying branch
    };

    if (p <= 1 && e == -1) || (p - 1 > e && e >= -1) {
        float_f(f, p - 1 - e)
    } else if p <= 1 {
        float_e(f, 2)
    } else {
        float_e(f, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iterative_mantissa_matches_recursive_otp_port() {
        const DIGITS: &[u8] = b"04589";

        for len in 0usize..=6 {
            let cases = DIGITS.len().pow(len as u32);
            for mut encoded in 0..cases {
                let mut ds = vec![b'0'; len];
                for digit in &mut ds {
                    *digit = DIGITS[encoded % DIGITS.len()];
                    encoded /= DIGITS.len();
                }
                for integer_digits in 0..=4 {
                    for decimal_digits in 0..=4 {
                        assert_eq!(
                            float_man_i(&ds, integer_digits, decimal_digits),
                            float_man_i_recursive_reference(&ds, integer_digits, decimal_digits,),
                            "digits={:?}, integer_digits={integer_digits}, \
                             decimal_digits={decimal_digits}",
                            String::from_utf8_lossy(&ds),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn mantissa_rounding_boundaries_match_otp() {
        assert_eq!(float_man_i(b"125", 1, 1), (b"1.3".to_vec(), false));
        assert_eq!(float_man_i(b"124", 1, 1), (b"1.2".to_vec(), false));
        assert_eq!(float_man_i(b"9995", 1, 2), (b"0.00".to_vec(), true));
        assert_eq!(float_man_i(b"1295", 1, 2), (b"1.30".to_vec(), false));
        assert_eq!(float_man_i(b"12", 4, 3), (b"1200.000".to_vec(), false));
    }

    #[test]
    fn fixed_precision_modes_match_otp_carry_and_sign_boundaries() {
        assert_eq!(float_e(9.999, 3), "1.00e+1");
        assert_eq!(float_f(99.995, 2), "100.00");
        assert_eq!(float_f(1.125, 2), "1.13");
        assert_eq!(float_f(-0.0, 2), "-0.00");
        assert_eq!(float_e(-0.0, 3), "-0.00e+0");
        assert_eq!(float_g(-0.0, 1), "-0.0e+0");
    }

    /// Direct recursive reference matching the pinned OTP `float_man/3` behavior,
    /// retained only as an exhaustive small-input equivalence oracle.
    fn float_man_i_recursive_reference(ds: &[u8], i: i32, dc: i32) -> (Vec<u8>, bool) {
        if i == 0 {
            let (cs, carry) = float_man_d_recursive_reference(ds, dc);
            let mut out = vec![b'.'];
            out.extend_from_slice(&cs);
            return (out, carry);
        }
        match ds.split_first() {
            Some((&digit, rest)) => {
                let (suffix, carry) = float_man_i_recursive_reference(rest, i - 1, dc);
                apply_carry_recursive_reference(digit, suffix, carry)
            }
            None => {
                let mut out = vec![b'0'; i as usize];
                out.push(b'.');
                out.extend(std::iter::repeat_n(b'0', dc.max(0) as usize));
                (out, false)
            }
        }
    }

    fn float_man_d_recursive_reference(ds: &[u8], dc: i32) -> (Vec<u8>, bool) {
        if dc == 0 {
            return (Vec::new(), ds.first().is_some_and(|digit| *digit >= b'5'));
        }
        match ds.split_first() {
            Some((&digit, rest)) => {
                let (suffix, carry) = float_man_d_recursive_reference(rest, dc - 1);
                apply_carry_recursive_reference(digit, suffix, carry)
            }
            None => (vec![b'0'; dc.max(0) as usize], false),
        }
    }

    fn apply_carry_recursive_reference(digit: u8, suffix: Vec<u8>, carry: bool) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(suffix.len() + 1);
        if carry && digit == b'9' {
            out.push(b'0');
            out.extend_from_slice(&suffix);
            (out, true)
        } else if carry {
            out.push(digit + 1);
            out.extend_from_slice(&suffix);
            (out, false)
        } else {
            out.push(digit);
            out.extend_from_slice(&suffix);
            (out, false)
        }
    }
}
