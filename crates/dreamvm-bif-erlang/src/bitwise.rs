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
//! the destination builder, mirroring OTP's normalize-to-small invariant.
//!
//! ## Shift semantics
//!
//! OTP's `erts_shift` unifies left and right shift: a negative shift count
//! flips direction.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermIntegerSignMagnitude, TermNumber,
};

use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use num_bigint::BigInt as NumBigInt;

use crate::numeric::MAX_BIGNUM_BITS;

/// OTP's signed-small bounds on a 64-bit emulator.
///
/// DREAM's immediate integer representation is wider, so shift counts must be
/// classified by these numeric bounds rather than by DREAM's storage class.
const OTP_SMALL_MIN: i64 = -(1_i64 << 59);
const OTP_SMALL_MAX: i64 = (1_i64 << 59) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OtpShiftCount {
    Small(i64),
    PositiveBig,
    NegativeBig,
}

fn left_shift_width_fits(value: &NumBigInt, amount: u64) -> bool {
    value.bits() == 0
        || value
            .bits()
            .checked_add(amount)
            .is_some_and(|bits| bits <= MAX_BIGNUM_BITS)
}

// ---------------------------------------------------------------------------
// erlang:band/2
// ---------------------------------------------------------------------------

/// `erlang:band/2` -- bitwise AND.
///
/// Selected lexical `erlang:band/2` implementation.
///
/// `TermNumber::Integer` preserves the complete arbitrary-precision operand,
/// and `num_bigint` applies the same infinite two's-complement law as OTP's
/// `big_band`. The destination owns normalization back to a small integer when
/// the result permits it.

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
        if let (Some(left), Some(right)) = (left.as_small(), right.as_small()) {
            return Ok(SelectedBandOperands::Small(left & right));
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right))) => {
                Ok(SelectedBandOperands::Integers(left, right))
            }
            _ => Ok(SelectedBandOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        Ok(Ok(SelectedBandOperands::Small(result))) => {
            return match call.return_small(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => {
                    selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
                }
            };
        }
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

enum SelectedBandOperands {
    Small(i64),
    Integers(NumBigInt, NumBigInt),
    Badarith,
    InvariantMismatch,
}

fn selected_bitwise_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected bitwise projection leaves the exception terminal available")
}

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
///
/// Selected lexical `erlang:bor/2` implementation.
///
/// Both operands are classified before either arbitrary-precision value is
/// projected. `num_bigint` applies the same infinite two's-complement law as
/// OTP's `big_bor`, and OR cannot produce a value wider than its widest valid
/// operand.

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
        #[cfg(feature = "small-integer-providers")]
        if let (Some(left), Some(right)) = (left.as_small(), right.as_small()) {
            return Ok(SelectedBorOperands::Small(left | right));
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right))) => {
                Ok(SelectedBorOperands::Integers(left, right))
            }
            _ => Ok(SelectedBorOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        #[cfg(feature = "small-integer-providers")]
        Ok(Ok(SelectedBorOperands::Small(result))) => {
            return match call.return_small(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => {
                    selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
                }
            };
        }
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

enum SelectedBorOperands {
    #[cfg(feature = "small-integer-providers")]
    Small(i64),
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
///
/// Selected lexical `erlang:bxor/2` implementation.
///
/// Both operands are classified before either arbitrary-precision value is
/// projected. This preserves OTP's badarith admission order without copying a
/// valid bignum when the other operand is invalid.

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
        #[cfg(feature = "small-integer-providers")]
        if let (Some(left), Some(right)) = (left.as_small(), right.as_small()) {
            return Ok(SelectedBxorOperands::Small(left ^ right));
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right))) => {
                Ok(SelectedBxorOperands::Integers(left, right))
            }
            _ => Ok(SelectedBxorOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        #[cfg(feature = "small-integer-providers")]
        Ok(Ok(SelectedBxorOperands::Small(result))) => {
            return match call.return_small(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => {
                    selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
                }
            };
        }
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

enum SelectedBxorOperands {
    #[cfg(feature = "small-integer-providers")]
    Small(i64),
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
///
/// Selected lexical `erlang:bnot/1` implementation.
///
/// The operand is classified before its complete arbitrary-precision value is
/// projected. `num_bigint` then applies the same infinite two's-complement law
/// as OTP's `big_bnot`, and the destination owns canonical result construction.

#[dreamvm_bif_macro::bif(module = "erlang", name = "bnot", arity = 1, cost = 2)]
pub fn bif_bnot_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operand = args.with_term_ref(0, |operand| {
        if operand.class()? != LexicalTermClass::Integer {
            return Ok(SelectedBnotOperand::Badarith);
        }
        #[cfg(feature = "small-integer-providers")]
        if let Some(value) = operand.as_small() {
            return Ok(SelectedBnotOperand::Small(!value));
        }
        match operand.as_number()? {
            Some(TermNumber::Integer(value)) => Ok(SelectedBnotOperand::Integer(value)),
            _ => Ok(SelectedBnotOperand::InvariantMismatch),
        }
    });
    let operand = match operand {
        #[cfg(feature = "small-integer-providers")]
        Ok(Ok(SelectedBnotOperand::Small(result))) => {
            return match call.return_small(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => {
                    selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
                }
            };
        }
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

enum SelectedBnotOperand {
    #[cfg(feature = "small-integer-providers")]
    Small(i64),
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
///
/// Selected lexical `erlang:bsl/2` implementation.
///
/// Both operands are classified as integers before boxed-count behavior is
/// selected. Counts outside OTP's signed-small range retain OTP's bignum-count
/// rules even when DREAM stores the numeric value inline. A nonzero effective
/// left shift is checked against `BIG_ARITY_MAX` before the result is built.

#[dreamvm_bif_macro::bif(module = "erlang", name = "bsl", arity = 2, cost = 2)]
pub fn bif_bsl_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_shift(call, args, false)
}

fn selected_shift<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    right_shift: bool,
) -> NativeOutcome<'call> {
    let plan = args.with_term_ref_pair(0, 1, |left, right| {
        let left_class = left.integer_sign_magnitude()?;
        let right_class = right.integer_sign_magnitude()?;
        if matches!(
            left_class,
            TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger
        ) || matches!(
            right_class,
            TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedShiftPlan::Badarith);
        }

        let left_is_zero = left_class == TermIntegerSignMagnitude::Nonnegative(0);
        let left_is_negative = matches!(
            left_class,
            TermIntegerSignMagnitude::Negative(_) | TermIntegerSignMagnitude::NegativeOverflow
        );
        let count = selected_otp_shift_count(right_class);
        if matches!(
            count,
            OtpShiftCount::PositiveBig | OtpShiftCount::NegativeBig
        ) {
            if left_is_zero {
                return Ok(SelectedShiftPlan::ReturnArgument);
            }
            let shifts_left = matches!(count, OtpShiftCount::PositiveBig) ^ right_shift;
            return Ok(if shifts_left {
                SelectedShiftPlan::SystemLimit
            } else {
                SelectedShiftPlan::ReturnSmall(if left_is_negative { -1 } else { 0 })
            });
        }
        let OtpShiftCount::Small(count) = count else {
            unreachable!("boxed selected shift counts return above")
        };
        if count == 0 || left_is_zero {
            return Ok(SelectedShiftPlan::ReturnArgument);
        }
        let shifts_left = if right_shift { count < 0 } else { count > 0 };
        let amount = count.unsigned_abs();
        if shifts_left {
            if amount > MAX_BIGNUM_BITS {
                return Ok(SelectedShiftPlan::SystemLimit);
            }
            match left.as_number()? {
                Some(TermNumber::Integer(value)) if left_shift_width_fits(&value, amount) => {
                    Ok(SelectedShiftPlan::Shift {
                        value,
                        amount: amount as usize,
                        left: true,
                    })
                }
                Some(TermNumber::Integer(_)) => Ok(SelectedShiftPlan::SystemLimit),
                _ => Ok(SelectedShiftPlan::InvariantMismatch),
            }
        } else {
            if amount > MAX_BIGNUM_BITS {
                return Ok(SelectedShiftPlan::ReturnSmall(if left_is_negative {
                    -1
                } else {
                    0
                }));
            }
            match left.as_number()? {
                Some(TermNumber::Integer(value)) if amount >= value.bits().saturating_add(1) => {
                    Ok(SelectedShiftPlan::ReturnSmall(if left_is_negative {
                        -1
                    } else {
                        0
                    }))
                }
                Some(TermNumber::Integer(value)) => Ok(SelectedShiftPlan::Shift {
                    value,
                    amount: amount as usize,
                    left: false,
                }),
                _ => Ok(SelectedShiftPlan::InvariantMismatch),
            }
        }
    });
    let plan = match plan {
        Ok(Ok(plan)) => plan,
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

    let terminal = match plan {
        SelectedShiftPlan::ReturnArgument => call.return_argument(args, 0),
        SelectedShiftPlan::ReturnSmall(value) => call.return_small(args, value),
        SelectedShiftPlan::Shift {
            value,
            amount,
            left,
        } => {
            let result = if left {
                value << amount
            } else {
                value >> amount
            };
            call.return_built(args, &[], move |builder| {
                let value = builder.bigint(result)?;
                builder.select(value)
            })
        }
        SelectedShiftPlan::Badarith => {
            return selected_bitwise_exception(call, ExceptionSpec::Badarith);
        }
        SelectedShiftPlan::SystemLimit => {
            return selected_bitwise_exception(call, ExceptionSpec::SystemLimit);
        }
        SelectedShiftPlan::InvariantMismatch => {
            return selected_bitwise_exception(call, ExceptionSpec::RustPanic);
        }
    };
    match terminal {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_bitwise_exception(call, selected_bitwise_install_exception(rejection))
        }
    }
}

fn selected_otp_shift_count(class: TermIntegerSignMagnitude) -> OtpShiftCount {
    match class {
        TermIntegerSignMagnitude::Nonnegative(value) if value <= OTP_SMALL_MAX as u64 => {
            OtpShiftCount::Small(value as i64)
        }
        TermIntegerSignMagnitude::Negative(value) if value <= OTP_SMALL_MIN.unsigned_abs() => {
            OtpShiftCount::Small(-(value as i64))
        }
        TermIntegerSignMagnitude::Nonnegative(_) | TermIntegerSignMagnitude::PositiveOverflow => {
            OtpShiftCount::PositiveBig
        }
        TermIntegerSignMagnitude::Negative(_) | TermIntegerSignMagnitude::NegativeOverflow => {
            OtpShiftCount::NegativeBig
        }
        TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger => {
            unreachable!("the selected shift caller validates both integer operands")
        }
    }
}

enum SelectedShiftPlan {
    ReturnArgument,
    ReturnSmall(i64),
    Shift {
        value: NumBigInt,
        amount: usize,
        left: bool,
    },
    Badarith,
    SystemLimit,
    InvariantMismatch,
}

// ---------------------------------------------------------------------------
// erlang:bsr/2
// ---------------------------------------------------------------------------

/// `erlang:bsr/2` - arithmetic right shift.
///
/// OTP `erl_arith.c::bsr_2` delegates to `erts_shift` with the right-shift
/// flag set. A negative count therefore flips into a left shift.
///
/// Selected lexical `erlang:bsr/2` implementation.
///
/// Both operands are classified as integers before boxed-count behavior is
/// selected. Counts outside OTP's signed-small range retain OTP's bignum-count
/// rules even when DREAM stores the numeric value inline. A nonzero effective
/// left shift is checked against `BIG_ARITY_MAX` before the result is built.

#[dreamvm_bif_macro::bif(module = "erlang", name = "bsr", arity = 2, cost = 2)]
pub fn bif_bsr_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_shift(call, args, true)
}
