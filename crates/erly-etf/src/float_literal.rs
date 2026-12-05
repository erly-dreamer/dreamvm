//! Rendering an [`EtfFloat`] as Erlang source text.
//!
//! ETF is a binary format, so a float leaves this crate either as wire
//! bytes or as Erlang source text; this module owns the shared
//! source-syntax rendering rule. It lives here because the rendering
//! rule leans on an invariant that only [`EtfFloat`] carries: the value
//! is finite, so the renderer never has to decide what `inf` or `NaN`
//! would look like as an Erlang literal (nothing does; Erlang has no
//! syntax for either).
//!
//! The workspace's Erlang-source printers that emit a float literal
//! call [`push_float_literal`]: `erly-release` (`.appup`, `.relup`,
//! `.app` source) and `erly-syntax` (`erl_ast`). Dialect renderers that
//! reproduce other tools' float text keep their own formats
//! (`consult`'s round-trip-exact `{:.17e}` and `ei_print`'s C printf
//! `%f`). This mirrors how atom quoting lives once in
//! `erly_symbols::push_atom_name` per ADR 0004.

use alloc::string::String;

use core::fmt::Write as _;

use crate::term::EtfFloat;

/// Append `value` to `out` as an Erlang float literal.
///
/// The rendering is `Display` plus a `.0` suffix when `Display` emitted
/// no decimal point. Both halves matter, and the obvious alternatives
/// are both wrong:
///
/// - **`Display` alone** drops the fractional part of an integer-valued
///   float: `1.0` renders as `1`, `-2.0` as `-2`. Erlang's scanner reads
///   those back as integers, not floats --
///   `erl_scan:string("1.")` is `{ok, [{integer, 1, 1}, {dot, 1}], 1}`
///   (verified on OTP 29). A printed `Term::Float(1.0)` would re-parse as
///   `Term::SmallInteger(1)`, silently changing the variant.
/// - **`Debug` alone** keeps the decimal point but switches to exponent
///   notation at the extremes: `1e16`, `5e-324`. Erlang's scanner rejects
///   a mantissa with no decimal point --
///   `erl_scan:string("1e16.")` is `{error, {1, erl_scan, {illegal, integer}}}`
///   (verified on OTP 29). Those renderings do not re-parse at all.
///
/// `Display` for `f64` never emits exponent notation: it expands to a
/// full decimal string at every magnitude (`f64::MAX` renders as 309
/// digits, `5e-324` as 326 characters), and it always picks the shortest
/// digit string that round-trips. So the only gap it leaves is the
/// missing decimal point, and testing for `'.'` alone is sufficient --
/// there is no `'e'` case to guard.
///
/// Sign of zero survives. `-0.0` renders as `-0.0`, which Erlang scans as
/// a `'-'` token applied to `{float, _, 0.0}`; both `erl_eval` and this
/// crate's consult parser fold the prefix minus into the float and
/// preserve the sign bit. Note that a *syntax-tree* consumer sees the
/// unary operator
/// rather than a float literal, because Erlang has no negative literals;
/// that asymmetry is inherent to the language, not to this rendering.
///
/// # Examples
///
/// ```
/// use erly_etf::{EtfFloat, push_float_literal};
///
/// let mut out = String::new();
/// push_float_literal(&mut out, EtfFloat::try_from(1.0).unwrap());
/// assert_eq!(out, "1.0");
///
/// let mut out = String::new();
/// push_float_literal(&mut out, EtfFloat::try_from(1.5).unwrap());
/// assert_eq!(out, "1.5");
///
/// let mut out = String::new();
/// push_float_literal(&mut out, EtfFloat::try_from(1e16).unwrap());
/// assert_eq!(out, "10000000000000000.0");
/// ```
pub fn push_float_literal(out: &mut String, value: EtfFloat) {
    let start = out.len();
    let _ = write!(out, "{}", value.value());
    if !out[start..].contains('.') {
        out.push_str(".0");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(v: f64) -> String {
        let mut out = String::new();
        push_float_literal(&mut out, EtfFloat::try_from(v).unwrap());
        out
    }

    #[test]
    fn integer_valued_floats_keep_a_decimal_point() {
        assert_eq!(render(1.0), "1.0");
        assert_eq!(render(-2.0), "-2.0");
        assert_eq!(render(0.0), "0.0");
    }

    #[test]
    fn negative_zero_keeps_its_sign() {
        assert_eq!(render(-0.0), "-0.0");
    }

    #[test]
    fn fractional_floats_render_unchanged() {
        assert_eq!(render(1.5), "1.5");
        assert_eq!(render(-0.25), "-0.25");
    }

    #[test]
    fn exponent_range_floats_expand_to_full_decimals() {
        assert_eq!(render(1e16), "10000000000000000.0");
        assert_eq!(render(1e-10), "0.0000000001");
    }

    /// Sampled guard for the doc comment's claim that `Display` never
    /// reaches exponent notation: the extremes a finite `f64` can hold
    /// (`MAX`, `MIN`, smallest positive, smallest subnormal) plus round
    /// magnitudes. If `Display` ever changes, the `'.'`-only check
    /// silently starts emitting literals Erlang's scanner rejects.
    #[test]
    fn display_never_emits_exponent_notation() {
        for v in [
            f64::MAX,
            f64::MIN,
            f64::MIN_POSITIVE,
            5e-324,
            -5e-324,
            1e16,
            1e-10,
            1e300,
        ] {
            let s = render(v);
            assert!(
                !s.contains(['e', 'E']),
                "Display emitted exponent notation for {v:e}: {s}"
            );
            assert!(s.contains('.'), "no decimal point for {v:e}: {s}");
        }
    }

    /// Every rendering must parse back to the identical bit pattern.
    /// `Display` picks the shortest round-tripping digit string, and the
    /// `.0` suffix does not perturb the value.
    #[test]
    fn renderings_round_trip_bit_exactly() {
        for v in [
            1.0,
            -2.0,
            0.0,
            -0.0,
            1.5,
            -0.25,
            f64::MAX,
            f64::MIN,
            f64::MIN_POSITIVE,
            5e-324,
            1e16,
            1e-10,
            std::f64::consts::PI,
        ] {
            let s = render(v);
            let back: f64 = s.parse().expect("rendering parses as f64");
            assert_eq!(
                back.to_bits(),
                v.to_bits(),
                "round trip changed bits for {v:e} (rendered {s})"
            );
        }
    }
}
