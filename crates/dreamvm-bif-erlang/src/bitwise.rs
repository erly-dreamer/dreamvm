//! Bitwise integer BIFs: `band/2`, `bor/2`, `bxor/2`, `bsl/2`, `bsr/2`, `bnot/1`.
//!
//! All six raise `error:badarith` on non-integer arguments. The shift BIFs
//! additionally raise `error:system_limit` on shift counts that would
//! produce a bignum exceeding `BIG_ARITY_MAX` (i.e. an absurd memory
//! allocation request -- the shift would succeed mathematically but the
//! result would be larger than any user code could reasonably handle).
//!
//! ## Bignum semantics
//!
//! `num_bigint::BigInt`'s bitwise ops use two's-complement-on-paper
//! semantics for negative operands, matching OTP's `big_band` / `big_bor`
//! / `big_bxor`. Results that fit in `i64` are demoted via
//! `Term::bigint_or_int`, mirroring OTP's "normalize-to-small" invariant
//! (`erl_arith.c` `maybe_shrink`).
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/erl_arith.c`: `erts_band` (line 1302),
//!   `erts_bor` (line 1329), `erts_bxor` (line 1356),
//!   `erts_bnot` (line 1383), `erts_shift` (line 138, factored by
//!   `erts_bsl` / `erts_bsr`).
//! - `erts_shift` left/right unification: a negative shift count flips
//!   direction (`erl_arith.c` line 150-160).
//! - SYSTEM_LIMIT on overly-large left shifts: `erl_arith.c` line 221.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use num_bigint::BigInt as NumBigInt;
use num_traits::ToPrimitive;

/// Reduction cost for bitwise BIFs. Matches the arithmetic family (`cost = 2`).
pub const BITWISE_COST: u32 = 2;

/// A defensive cap on left-shift counts. OTP raises `system_limit` once the
/// resulting bignum would exceed `BIG_ARITY_MAX` words. We approximate by
/// rejecting absolute shift counts beyond `MAX_SHIFT_BITS`; the constant is
/// generous enough that any legitimate user code stays within it while
/// stopping `1 bsl 10_000_000_000` from allocating gigabytes.
const MAX_SHIFT_BITS: i64 = 1 << 24; // ~16 million bits ~ 2 MiB of bignum.

/// Extract an integer term as `NumBigInt`. Accepts both `Int` and `BigInt`.
#[inline]
fn as_bigint(t: &Term) -> Option<NumBigInt> {
    match &t.0 {
        Repr::Int(n) => Some(NumBigInt::from(*n)),
        Repr::BigInt(n) => Some(n.clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// erlang:band/2
// ---------------------------------------------------------------------------

/// `erlang:band/2` -- bitwise AND.
#[dreamvm_bif_macro::bif(module = "erlang", name = "band", arity = 2, cost = 2)]
pub fn bif_band(a: Term, b: Term) -> Result<Term, Exception> {
    match (&a.0, &b.0) {
        (Repr::Int(x), Repr::Int(y)) => Ok(Term::from(x & y)),
        _ => match (as_bigint(&a), as_bigint(&b)) {
            (Some(ai), Some(bi)) => Ok(Term::bigint_or_int(ai & bi)),
            _ => Err(Exception::badarith_no_interner()),
        },
    }
}

// ---------------------------------------------------------------------------
// erlang:bor/2
// ---------------------------------------------------------------------------

/// `erlang:bor/2` -- bitwise OR.
#[dreamvm_bif_macro::bif(module = "erlang", name = "bor", arity = 2, cost = 2)]
pub fn bif_bor(a: Term, b: Term) -> Result<Term, Exception> {
    match (&a.0, &b.0) {
        (Repr::Int(x), Repr::Int(y)) => Ok(Term::from(x | y)),
        _ => match (as_bigint(&a), as_bigint(&b)) {
            (Some(ai), Some(bi)) => Ok(Term::bigint_or_int(ai | bi)),
            _ => Err(Exception::badarith_no_interner()),
        },
    }
}

// ---------------------------------------------------------------------------
// erlang:bxor/2
// ---------------------------------------------------------------------------

/// `erlang:bxor/2` -- bitwise XOR.
#[dreamvm_bif_macro::bif(module = "erlang", name = "bxor", arity = 2, cost = 2)]
pub fn bif_bxor(a: Term, b: Term) -> Result<Term, Exception> {
    match (&a.0, &b.0) {
        (Repr::Int(x), Repr::Int(y)) => Ok(Term::from(x ^ y)),
        _ => match (as_bigint(&a), as_bigint(&b)) {
            (Some(ai), Some(bi)) => Ok(Term::bigint_or_int(ai ^ bi)),
            _ => Err(Exception::badarith_no_interner()),
        },
    }
}

// ---------------------------------------------------------------------------
// erlang:bnot/1
// ---------------------------------------------------------------------------

/// `erlang:bnot/1` -- bitwise complement.
#[dreamvm_bif_macro::bif(module = "erlang", name = "bnot", arity = 1, cost = 2)]
pub fn bif_bnot(a: Term) -> Result<Term, Exception> {
    match &a.0 {
        Repr::Int(x) => Ok(Term::from(!x)),
        Repr::BigInt(n) => Ok(Term::bigint_or_int(!n.clone())),
        _ => Err(Exception::badarith_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:bsl/2
// ---------------------------------------------------------------------------

/// `erlang:bsl/2` -- arithmetic left shift.
///
/// OTP `erts_bsl` is `erts_shift(p, arg1, arg2, 0)`. The shift count may be
/// negative, in which case it flips into a right shift. A non-zero left
/// shift by a bignum count is `system_limit`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "bsl", arity = 2, cost = 2)]
pub fn bif_bsl(a: Term, b: Term) -> Result<Term, Exception> {
    shift(a, b, false)
}

// ---------------------------------------------------------------------------
// erlang:bsr/2
// ---------------------------------------------------------------------------

/// `erlang:bsr/2` -- arithmetic right shift.
#[dreamvm_bif_macro::bif(module = "erlang", name = "bsr", arity = 2, cost = 2)]
pub fn bif_bsr(a: Term, b: Term) -> Result<Term, Exception> {
    shift(a, b, true)
}

/// Shared shift implementation. `right_shift = true` for `bsr`, `false`
/// for `bsl`. OTP unifies these via `erts_shift` (`erl_arith.c:138`); a
/// negative count flips direction.
fn shift(a: Term, b: Term, right_shift: bool) -> Result<Term, Exception> {
    let Some(value) = as_bigint(&a) else {
        return Err(Exception::badarith_no_interner());
    };

    // Resolve the count as an i64. A bignum count is either system_limit
    // (left-shift of non-zero) or 0/-1 (left-shift by huge negative is 0,
    // unless the value is negative in which case it's -1 -- OTP collapses
    // this case by reusing the same code path with `MIN_SMALL`).
    let count_bigint = match as_bigint(&b) {
        Some(c) => c,
        None => return Err(Exception::badarith_no_interner()),
    };
    let signed_count: i64 = match count_bigint.to_i64() {
        Some(c) => c,
        None => {
            // bignum count -- approximate OTP's collapse: a left-shift by
            // a huge positive count is system_limit (unless value is 0);
            // a right-shift by a huge positive count is 0 (or -1 if
            // value is negative); a huge negative count flips direction.
            if value.bits() == 0 {
                return Ok(Term::from(0_i64));
            }
            if count_bigint.sign() == num_bigint::Sign::Plus {
                if right_shift {
                    // Effectively shift everything out.
                    return Ok(if value.sign() == num_bigint::Sign::Minus {
                        Term::from(-1_i64)
                    } else {
                        Term::from(0_i64)
                    });
                }
                return Err(Exception::system_limit_no_interner());
            }
            // Huge negative count: flip direction.
            if right_shift {
                return Err(Exception::system_limit_no_interner());
            }
            return Ok(if value.sign() == num_bigint::Sign::Minus {
                Term::from(-1_i64)
            } else {
                Term::from(0_i64)
            });
        }
    };

    let effective_left = if right_shift {
        -signed_count
    } else {
        signed_count
    };

    if effective_left == 0 {
        return Ok(Term::bigint_or_int(value));
    }
    if effective_left > 0 {
        // Left shift -- guard against absurd allocations.
        if value.bits() == 0 {
            return Ok(Term::from(0_i64));
        }
        if effective_left > MAX_SHIFT_BITS {
            return Err(Exception::system_limit_no_interner());
        }
        Ok(Term::bigint_or_int(value << effective_left as usize))
    } else {
        // Right shift -- magnitude bound only matters when shifting all
        // bits away; `num_bigint` handles that naturally (returns 0 / -1
        // for arithmetic shift on negatives).
        let amount = (-effective_left) as usize;
        Ok(Term::bigint_or_int(value >> amount))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    fn bigint(n: i128) -> Term {
        Term::bigint_or_int(NumBigInt::from(n))
    }

    #[test]
    fn band_small_integers() {
        assert_eq!(
            bif_band_inner(int(0b1100), int(0b1010)).unwrap(),
            int(0b1000)
        );
        assert_eq!(bif_band_inner(int(-1), int(0xff)).unwrap(), int(0xff));
    }

    #[test]
    fn bor_small_integers() {
        assert_eq!(
            bif_bor_inner(int(0b1100), int(0b1010)).unwrap(),
            int(0b1110)
        );
    }

    #[test]
    fn bxor_small_integers() {
        assert_eq!(
            bif_bxor_inner(int(0b1100), int(0b1010)).unwrap(),
            int(0b0110)
        );
    }

    #[test]
    fn bnot_small() {
        assert_eq!(bif_bnot_inner(int(0)).unwrap(), int(-1));
        assert_eq!(bif_bnot_inner(int(-1)).unwrap(), int(0));
    }

    #[test]
    fn bsl_small() {
        assert_eq!(bif_bsl_inner(int(1), int(8)).unwrap(), int(256));
        // Negative count flips to bsr.
        assert_eq!(bif_bsl_inner(int(256), int(-4)).unwrap(), int(16));
    }

    #[test]
    fn bsr_small() {
        assert_eq!(bif_bsr_inner(int(256), int(4)).unwrap(), int(16));
        // bsr of a negative integer is an arithmetic shift (sign-preserving).
        assert_eq!(bif_bsr_inner(int(-8), int(2)).unwrap(), int(-2));
    }

    #[test]
    fn bsl_promotes_to_bignum() {
        // 1 bsl 100 overflows i64; should produce a BigInt.
        let result = bif_bsl_inner(int(1), int(100)).unwrap();
        assert!(matches!(result.0, Repr::BigInt(_)));
    }

    fn reason_atom(exc: &Exception) -> Option<&str> {
        match &exc.value.0 {
            Repr::Atom(a) => Some(a.atom().as_str()),
            _ => None,
        }
    }

    #[test]
    fn band_non_integer_is_badarith() {
        let atom = Term::atom(erly_symbols::Atom::from_utf8(b"oops").unwrap());
        let err = bif_band_inner(int(1), atom).unwrap_err();
        assert_eq!(reason_atom(&err), Some("badarith"));
    }

    #[test]
    fn bsl_huge_count_is_system_limit() {
        // 1 bsl very_large -> system_limit (overflows MAX_SHIFT_BITS).
        let err = bif_bsl_inner(int(1), int(MAX_SHIFT_BITS + 1)).unwrap_err();
        assert_eq!(reason_atom(&err), Some("system_limit"));
    }

    #[test]
    fn bsl_zero_count_is_identity() {
        assert_eq!(bif_bsl_inner(int(42), int(0)).unwrap(), int(42));
        assert_eq!(
            bif_bsr_inner(bigint(1_i128 << 80), int(0)).unwrap(),
            bigint(1_i128 << 80)
        );
    }
}
