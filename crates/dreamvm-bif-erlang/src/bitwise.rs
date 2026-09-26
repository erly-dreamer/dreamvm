//! Bitwise integer BIFs: `band/2`, `bor/2`, `bxor/2`, `bsl/2`, `bsr/2`, `bnot/1`.
//!
//! All six raise `error:badarith` on non-integer arguments. The shift BIFs
//! additionally raise `error:system_limit` on shift counts that would
//! produce a bignum exceeding `BIG_ARITY_MAX` (i.e. an absurd memory
//! allocation request; the shift would succeed mathematically but the
//! result would be larger than any user code could reasonably handle).
//!
//! ## Bignum semantics
//!
//! `num_bigint::BigInt`'s bitwise ops use two's-complement-on-paper
//! semantics for negative operands, matching OTP's `big_band` / `big_bor`
//! / `big_bxor`. Results that fit in `i64` are demoted via
//! `Term::bigint_or_int`, mirroring OTP's "normalize-to-small" invariant.
//!
//! ## Shift semantics
//!
//! OTP's `erts_shift` unifies left and right shift: a negative shift count
//! flips direction.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermNumber,
};
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use dreamvm_term::{ReprView, Term};
#[cfg(feature = "term-heap-kernel-migration")]
use num_bigint::BigInt as NumBigInt;
use num_traits::ToPrimitive;

use crate::numeric::{MAX_BIGNUM_BITS, as_bigint};

/// A defensive cap on left-shift counts. OTP raises `system_limit` once the
/// resulting bignum would exceed `BIG_ARITY_MAX` words. We approximate by
/// rejecting absolute shift counts beyond `MAX_SHIFT_BITS`; the constant is
/// generous enough that any legitimate user code stays within it while
/// stopping `1 bsl 10_000_000_000` from allocating gigabytes.
const MAX_SHIFT_BITS: i64 = 1 << 24; // ~16 million bits ~ 2 MiB of bignum.

// ---------------------------------------------------------------------------
// erlang:band/2
// ---------------------------------------------------------------------------

/// `erlang:band/2` -- bitwise AND.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "band", arity = 2, cost = 2)]
pub fn bif_band(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => Ok(Term::from(x & y)),
        _ => match (as_bigint(&a), as_bigint(&b)) {
            (Some(ai), Some(bi)) => Ok(Term::bigint_or_int(ai & bi)),
            _ => Err(Exception::badarith_no_interner()),
        },
    }
}

/// Selected lexical `erlang:band/2` implementation.
///
/// `TermNumber::Integer` preserves the complete arbitrary-precision operand,
/// and `num_bigint` applies the same infinite two's-complement law as OTP's
/// `big_band`. The destination owns normalization back to a small integer when
/// the result permits it.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "band", arity = 2, cost = 2)]
pub fn bif_band_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        let left_class = left.class()?;
        let right_class = right.class()?;
        if left_class != LexicalTermClass::Integer || right_class != LexicalTermClass::Integer {
            return Ok(SelectedBandOperands::Badarith);
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right))) => {
                Ok(SelectedBandOperands::Integers(left, right))
            }
            _ => Ok(SelectedBandOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        Ok(Ok(SelectedBandOperands::Integers(left, right))) => (left, right),
        Ok(Ok(SelectedBandOperands::Badarith)) => {
            return selected_bitwise_exception(call, ExceptionSpec::Badarith);
        }
        Ok(Ok(SelectedBandOperands::InvariantMismatch)) => {
            return selected_bitwise_exception(call, ExceptionSpec::RustPanic);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
    };

    let result = left & right;
    match call.return_built(args, &[], move |builder| {
        let value = builder.bigint(result)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedBandOperands {
    Integers(NumBigInt, NumBigInt),
    Badarith,
    InvariantMismatch,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bitwise_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected bitwise projection leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bitwise_install_exception(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    }
}

// ---------------------------------------------------------------------------
// erlang:bor/2
// ---------------------------------------------------------------------------

/// `erlang:bor/2` -- bitwise OR.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bor", arity = 2, cost = 2)]
pub fn bif_bor(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => Ok(Term::from(x | y)),
        _ => match (as_bigint(&a), as_bigint(&b)) {
            (Some(ai), Some(bi)) => Ok(Term::bigint_or_int(ai | bi)),
            _ => Err(Exception::badarith_no_interner()),
        },
    }
}

/// Selected lexical `erlang:bor/2` implementation.
///
/// Both operands are classified before either arbitrary-precision value is
/// projected. `num_bigint` applies the same infinite two's-complement law as
/// OTP's `big_bor`, and OR cannot produce a value wider than its widest valid
/// operand.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bor", arity = 2, cost = 2)]
pub fn bif_bor_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        let left_class = left.class()?;
        let right_class = right.class()?;
        if left_class != LexicalTermClass::Integer || right_class != LexicalTermClass::Integer {
            return Ok(SelectedBorOperands::Badarith);
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right))) => {
                Ok(SelectedBorOperands::Integers(left, right))
            }
            _ => Ok(SelectedBorOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        Ok(Ok(SelectedBorOperands::Integers(left, right))) => (left, right),
        Ok(Ok(SelectedBorOperands::Badarith)) => {
            return selected_bitwise_exception(call, ExceptionSpec::Badarith);
        }
        Ok(Ok(SelectedBorOperands::InvariantMismatch)) => {
            return selected_bitwise_exception(call, ExceptionSpec::RustPanic);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
    };

    let result = left | right;
    match call.return_built(args, &[], move |builder| {
        let value = builder.bigint(result)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedBorOperands {
    Integers(NumBigInt, NumBigInt),
    Badarith,
    InvariantMismatch,
}

// ---------------------------------------------------------------------------
// erlang:bxor/2
// ---------------------------------------------------------------------------

/// `erlang:bxor/2` -- bitwise XOR.
///
/// Raises `error:system_limit` when the result exceeds the maximum bignum
/// (e.g. `max_integer bxor -1` = `-(max_integer+1)`). Fixed in OTP 29.0.5
/// (`6f14f3bc50`); previously OTP returned the internal `[]` sentinel.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bxor", arity = 2, cost = 2)]
pub fn bif_bxor(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => Ok(Term::from(x ^ y)),
        _ => match (as_bigint(&a), as_bigint(&b)) {
            (Some(ai), Some(bi)) => {
                let result = ai ^ bi;
                if result.bits() > MAX_BIGNUM_BITS {
                    return Err(Exception::system_limit_no_interner());
                }
                Ok(Term::bigint_or_int(result))
            }
            _ => Err(Exception::badarith_no_interner()),
        },
    }
}

/// Selected lexical `erlang:bxor/2` implementation.
///
/// Both operands are classified before either arbitrary-precision value is
/// projected. This preserves OTP's badarith admission order without copying a
/// valid bignum when the other operand is invalid.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bxor", arity = 2, cost = 2)]
pub fn bif_bxor_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        let left_class = left.class()?;
        let right_class = right.class()?;
        if left_class != LexicalTermClass::Integer || right_class != LexicalTermClass::Integer {
            return Ok(SelectedBxorOperands::Badarith);
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right))) => {
                Ok(SelectedBxorOperands::Integers(left, right))
            }
            _ => Ok(SelectedBxorOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        Ok(Ok(SelectedBxorOperands::Integers(left, right))) => (left, right),
        Ok(Ok(SelectedBxorOperands::Badarith)) => {
            return selected_bitwise_exception(call, ExceptionSpec::Badarith);
        }
        Ok(Ok(SelectedBxorOperands::InvariantMismatch)) => {
            return selected_bitwise_exception(call, ExceptionSpec::RustPanic);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
    };

    let result = left ^ right;
    if result.bits() > MAX_BIGNUM_BITS {
        return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
    }
    match call.return_built(args, &[], move |builder| {
        let value = builder.bigint(result)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedBxorOperands {
    Integers(NumBigInt, NumBigInt),
    Badarith,
    InvariantMismatch,
}

// ---------------------------------------------------------------------------
// erlang:bnot/1
// ---------------------------------------------------------------------------

/// `erlang:bnot/1` -- bitwise complement.
///
/// Raises `error:system_limit` when the result exceeds the maximum bignum
/// (e.g. `bnot max_integer` = `-(max_integer+1)`). This follows OTP 29's
/// `erl_arith.c::bnot_1` and `big_bnot` paths.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bnot", arity = 1, cost = 2)]
pub fn bif_bnot(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(x) => Ok(Term::from(!x)),
        ReprView::BigInt(n) => {
            let result = !(*n).clone();
            if result.bits() > MAX_BIGNUM_BITS {
                return Err(Exception::system_limit_no_interner());
            }
            Ok(Term::bigint_or_int(result))
        }
        _ => Err(Exception::badarith_no_interner()),
    }
}

/// Selected lexical `erlang:bnot/1` implementation.
///
/// The operand is classified before its complete arbitrary-precision value is
/// projected. `num_bigint` then applies the same infinite two's-complement law
/// as OTP's `big_bnot`, and the destination owns canonical result construction.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bnot", arity = 1, cost = 2)]
pub fn bif_bnot_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operand = args.with_term_ref(0, |operand| {
        if operand.class()? != LexicalTermClass::Integer {
            return Ok(SelectedBnotOperand::Badarith);
        }
        match operand.as_number()? {
            Some(TermNumber::Integer(value)) => Ok(SelectedBnotOperand::Integer(value)),
            _ => Ok(SelectedBnotOperand::InvariantMismatch),
        }
    });
    let operand = match operand {
        Ok(Ok(SelectedBnotOperand::Integer(value))) => value,
        Ok(Ok(SelectedBnotOperand::Badarith)) => {
            return selected_bitwise_exception(call, ExceptionSpec::Badarith);
        }
        Ok(Ok(SelectedBnotOperand::InvariantMismatch)) => {
            return selected_bitwise_exception(call, ExceptionSpec::RustPanic);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_bitwise_exception(call, ExceptionSpec::RustPanic),
    };

    let result = !operand;
    if result.bits() > MAX_BIGNUM_BITS {
        return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
    }
    match call.return_built(args, &[], move |builder| {
        let value = builder.bigint(result)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedBnotOperand {
    Integer(NumBigInt),
    Badarith,
    InvariantMismatch,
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

    if signed_count == 0 {
        return Ok(Term::bigint_or_int(value));
    }
    let shifts_left = if right_shift {
        signed_count < 0
    } else {
        signed_count > 0
    };
    let amount = signed_count.unsigned_abs();

    if shifts_left {
        // Left shift -- guard against absurd allocations.
        if value.bits() == 0 {
            return Ok(Term::from(0_i64));
        }
        if amount > MAX_SHIFT_BITS as u64 {
            return Err(Exception::system_limit_no_interner());
        }
        Ok(Term::bigint_or_int(value << amount as usize))
    } else {
        // Collapse a shift that removes every value bit before converting the
        // count to usize. In particular, `i64::MIN.unsigned_abs()` represents
        // 2^63 without overflowing a signed negation.
        if amount >= value.bits().saturating_add(1) {
            return Ok(if value.sign() == num_bigint::Sign::Minus {
                Term::from(-1_i64)
            } else {
                Term::from(0_i64)
            });
        }
        Ok(Term::bigint_or_int(value >> amount as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigInt as NumBigInt;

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
    fn minimum_small_shift_count_matches_otp_without_overflowing() {
        assert_eq!(bif_bsl_inner(int(1), int(i64::MIN)).unwrap(), int(0));
        assert_eq!(bif_bsl_inner(int(-1), int(i64::MIN)).unwrap(), int(-1));
        assert_eq!(bif_bsr_inner(int(0), int(i64::MIN)).unwrap(), int(0));
        let err = bif_bsr_inner(int(1), int(i64::MIN)).unwrap_err();
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "system_limit"),
            "expected system_limit, got {:?}",
            err.value,
        );
    }

    #[test]
    fn bsl_promotes_to_bignum() {
        // 1 bsl 100 overflows i64; should produce a BigInt.
        let result = bif_bsl_inner(int(1), int(100)).unwrap();
        assert!(matches!(result.view(), ReprView::BigInt(_)));
    }

    fn reason_atom(exc: &Exception) -> Option<&str> {
        match exc.value.view() {
            ReprView::Atom(a) => Some(a.atom().as_str()),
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

    // OTP's `erlang:system_info(max_integer)` is `2^MAX_BIGNUM_BITS - 1` on
    // 64-bit BEAM. `max_integer bxor -1` = `-(max_integer+1)` overflows the
    // bignum capacity and must raise `system_limit`; `-max_integer bxor -1`
    // = `max_integer-1` is representable. (Fixed in OTP 29.0.5, `6f14f3bc50`.)
    fn max_integer() -> NumBigInt {
        (NumBigInt::from(1i32) << MAX_BIGNUM_BITS) - 1u32
    }

    #[test]
    fn max_bignum_width_matches_the_otp_64_bit_header() {
        assert_eq!(MAX_BIGNUM_BITS, 4_194_240);
        assert_eq!(max_integer().bits(), MAX_BIGNUM_BITS);
    }

    #[test]
    fn bxor_overflowing_max_is_system_limit() {
        let max = Term::bigint(max_integer());
        let err = bif_bxor_inner(max, int(-1)).unwrap_err();
        assert_eq!(reason_atom(&err), Some("system_limit"));
    }

    #[test]
    fn bxor_of_negative_max_minus_one_is_representable() {
        // -Max bxor -1 == Max-1 (representable; must NOT raise).
        let max = max_integer();
        let neg_max = Term::bigint(-max.clone());
        let result = bif_bxor_inner(neg_max, int(-1)).unwrap();
        assert_eq!(crate::numeric::as_bigint(&result).unwrap(), max - 1u32);
    }

    #[test]
    fn bnot_max_is_system_limit() {
        // bnot Max == -(Max+1) -> overflow.
        let max = Term::bigint(max_integer());
        let err = bif_bnot_inner(max).unwrap_err();
        assert_eq!(reason_atom(&err), Some("system_limit"));
    }

    #[test]
    fn bnot_negative_max_is_max_minus_one() {
        // bnot(-Max) == Max-1 (representable).
        let max = max_integer();
        let neg_max = Term::bigint(-max.clone());
        let result = bif_bnot_inner(neg_max).unwrap();
        assert_eq!(crate::numeric::as_bigint(&result).unwrap(), max - 1u32);
    }
}
