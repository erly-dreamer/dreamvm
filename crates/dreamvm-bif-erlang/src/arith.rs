//! Arithmetic BIFs: `+/2`, `-/2`, `*/2`, `/2`, `div/2`, `rem/2`.
//!
//! All six raise `error:badarith` on non-number arguments (float args are
//! accepted for the floating arithmetic operators but not for `div/2` and
//! `rem/2`, which are integer-only). `/2`, `div/2`, and `rem/2` additionally
//! raise `error:badarith` on division by zero.
//!
//! ## Overflow and BigInt promotion
//!
//! When two `Int(i64)` operands overflow, the BIF promotes both to `BigInt`
//! and re-does the operation, matching OTP's transparent bignum promotion.
//! After any BigInt operation the result is demoted back to `Int` when it
//! fits in `i64` (OTP's "normalize-to-small" behaviour).
//!
//! Mixed-arity rules:
//! - `Int + BigInt`, `BigInt + Int`, `BigInt + BigInt`: operate in BigInt space.
//! - `Float + Int/BigInt` or `Int/BigInt + Float`: convert integer to `f64`,
//!   return Float.
//!
//! `intdiv/2` truncates toward zero (same as Rust `i64 /` and `BigInt /`).
//! `rem/2`'s result sign follows the dividend (same as Rust `i64 %` and
//! `BigInt %`).

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetIntegerSignMagnitude, TermNumber,
};

use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use num_bigint::BigInt as NumBigInt;

enum SelectedFloatNumber {
    Small(i64),
    Integer(NumBigInt),
    Float(f64),
}

fn selected_float_number(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<SelectedFloatNumber>, RegionSetTermProjectionRejection> {
    if let Some(small) = value.as_small() {
        return Ok(Some(SelectedFloatNumber::Small(small)));
    }
    value.as_number().map(|number| {
        number.map(|number| match number {
            TermNumber::Integer(value) => SelectedFloatNumber::Integer(value),
            TermNumber::Float(value) => SelectedFloatNumber::Float(value),
        })
    })
}

enum SelectedUnaryNumber {
    Small(i64),
    Integer(NumBigInt),
    Float(f64),
}

fn selected_unary_number(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<SelectedUnaryNumber>, RegionSetTermProjectionRejection> {
    // Negation of the canonical minimum must retain boxed promotion even
    // though its positive magnitude fits in Rust's wider i64 range.
    if let Some(small) = value.as_small()
        && small != dreamvm_term::fixnum::FIXNUM_MIN
    {
        return Ok(Some(SelectedUnaryNumber::Small(small)));
    }
    value.as_number().map(|number| {
        number.map(|number| match number {
            TermNumber::Integer(value) => SelectedUnaryNumber::Integer(value),
            TermNumber::Float(value) => SelectedUnaryNumber::Float(value),
        })
    })
}

/// Convert a selected integer with OTP's word-at-a-time `big_to_double`
/// rounding order. `num_traits::ToPrimitive` rounds the complete integer and
/// can differ at a limb boundary.
pub(crate) fn selected_bigint_to_f64(value: &NumBigInt) -> Option<f64> {
    let mut converted = 0.0;
    #[cfg(target_pointer_width = "64")]
    for digit in value.magnitude().iter_u64_digits().rev() {
        converted *= 18_446_744_073_709_551_616.0;
        converted += digit as f64;
        if !converted.is_finite() {
            return None;
        }
    }
    #[cfg(target_pointer_width = "32")]
    for digit in value.magnitude().iter_u32_digits().rev() {
        converted *= 4_294_967_296.0;
        converted += f64::from(digit);
        if !converted.is_finite() {
            return None;
        }
    }
    Some(if value.sign() == num_bigint::Sign::Minus {
        -converted
    } else {
        converted
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Integer to f64 for mixed Float+Integer arithmetic.
///
/// Returns `f64::INFINITY` / `f64::NEG_INFINITY` for BigInts that exceed
/// the `f64` range. Matches OTP's `big_to_double` behaviour.
#[inline]
fn int_to_f64(n: &NumBigInt) -> f64 {
    let converted = selected_bigint_to_f64(n);
    converted.unwrap_or_else(|| {
        if *n < NumBigInt::ZERO {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }
    })
}

/// `erlang:+/1` -- unary plus. Identity on numbers; `badarith` otherwise.
///
/// OTP source: `bif.c::erts_unary_plus` -- numeric identity.
///
/// Selected `erlang:+/1` keeps the exact numeric argument and its identity.
#[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 1, cost = 1)]
pub fn bif_unary_plus_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let class = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class,
        Ok(Err(rejection)) => {
            return call
                .raise(selected_projection_exception(rejection))
                .expect("a rejected unary plus projection leaves the terminal available");
        }
        Err(rejection) => {
            return call
                .raise(selected_access_exception(rejection))
                .expect("a rejected unary plus access leaves the terminal available");
        }
    };
    if !matches!(class, LexicalTermClass::Integer | LexicalTermClass::Float) {
        return call
            .raise(ExceptionSpec::Badarith)
            .expect("a non-number unary plus leaves the terminal available");
    }
    match call.return_argument(args, 0) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(selected_install_exception(rejection))
            .expect("a failed unary plus return leaves the terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:-/1
// ---------------------------------------------------------------------------

/// `erlang:-/1` -- numeric negation.
///
/// Integers stay integers (small/big), floats stay floats, anything else
/// raises `error:badarith`. `i64::MIN` negation overflows the i64 range
/// and promotes to BigInt -- same shape as `bif_sub`'s `0 - i64::MIN`
/// path, just one operand.
///
/// OTP source: `erts/emulator/beam/erl_arith.c::sminus_1` routes to
/// `erts_unary_minus`. Integers are negated with small-to-big promotion,
/// floats have their IEEE sign flipped, and non-numbers raise `badarith`.
///
/// Selected lexical `erlang:-/1` implementation.
///
/// The operand is projected as one complete finite number. Integer negation
/// uses arbitrary precision so every small-width boundary promotes exactly,
/// while Rust's unary float negation preserves OTP's signed-zero flip. The
/// destination owns canonical result construction and small-integer demotion.

#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 1, cost = 2)]
pub fn bif_neg_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let projected = args.with_term_ref(0, selected_unary_number);
    let number = match projected {
        Ok(Ok(Some(number))) => number,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarith)
                .expect("a non-number leaves the negation exception terminal available");
        }
        Ok(Err(rejection)) => {
            return call
                .raise(selected_projection_exception(rejection))
                .expect("a rejected negation projection leaves the exception terminal available");
        }
        Err(rejection) => {
            return call
                .raise(selected_access_exception(rejection))
                .expect("a rejected negation access leaves the exception terminal available");
        }
    };

    let result = match number {
        SelectedUnaryNumber::Small(value) => {
            return match call.return_small(args, -value) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected negation build leaves the exception terminal available"),
            };
        }
        SelectedUnaryNumber::Integer(value) => TermNumber::Integer(-value),
        SelectedUnaryNumber::Float(value) => TermNumber::Float(-value),
    };
    return_selected_term_number(call, args, result)
}

fn return_selected_term_number<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    result: TermNumber,
) -> NativeOutcome<'call> {
    match result {
        TermNumber::Float(value) => match call.return_float(args, value) {
            Ok(outcome) => outcome,
            Err(rejection) => call
                .raise(selected_install_exception(rejection))
                .expect("a rejected arithmetic build leaves the exception terminal available"),
        },
        TermNumber::Integer(value) => {
            if call.supports_young_cursor() {
                let negative = value.sign() == num_bigint::Sign::Minus;
                let digits = value.magnitude().iter_u64_digits();
                let mut limbs = Vec::new();
                if limbs.try_reserve_exact(digits.len()).is_err() {
                    return call
                        .raise(ExceptionSpec::SystemLimit)
                        .expect("allocation refusal leaves the exception terminal available");
                }
                limbs.extend(digits);
                return match call.return_integer_owned(args, negative, limbs) {
                    Ok(outcome) => outcome,
                    Err(rejection) => call.raise(selected_install_exception(rejection)).expect(
                        "a rejected arithmetic build leaves the exception terminal available",
                    ),
                };
            }
            match call.return_built(args, &[], move |builder| {
                let value = builder.bigint(value)?;
                builder.select(value)
            }) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected arithmetic build leaves the exception terminal available"),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:-/2
// ---------------------------------------------------------------------------

/// `erlang:-/2` -- subtraction.
///
/// OTP source: `erl_arith.c` line 80 (`sminus_2` calls `erts_mixed_minus`).

#[derive(Clone, Copy)]
enum SelectedBinaryArithmetic {
    Add,
    Subtract,
    Multiply,
}

fn apply_selected_binary_arithmetic(
    left: Option<TermNumber>,
    right: Option<TermNumber>,
    operation: SelectedBinaryArithmetic,
) -> Result<TermNumber, ExceptionSpec> {
    let (Some(left), Some(right)) = (left, right) else {
        return Err(ExceptionSpec::Badarith);
    };
    let result = match (left, right) {
        (TermNumber::Integer(left), TermNumber::Integer(right)) => {
            TermNumber::Integer(match operation {
                SelectedBinaryArithmetic::Add => left + right,
                SelectedBinaryArithmetic::Subtract => left - right,
                SelectedBinaryArithmetic::Multiply => left * right,
            })
        }
        (left, right) => {
            let left = match left {
                TermNumber::Integer(value) => int_to_f64(&value),
                TermNumber::Float(value) => value,
            };
            let right = match right {
                TermNumber::Integer(value) => int_to_f64(&value),
                TermNumber::Float(value) => value,
            };
            TermNumber::Float(match operation {
                SelectedBinaryArithmetic::Add => left + right,
                SelectedBinaryArithmetic::Subtract => left - right,
                SelectedBinaryArithmetic::Multiply => left * right,
            })
        }
    };
    if matches!(result, TermNumber::Float(value) if !value.is_finite()) {
        Err(ExceptionSpec::Badarith)
    } else {
        Ok(result)
    }
}

pub(crate) fn selected_projection_exception(
    rejection: RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        RegionSetTermProjectionRejection::OwnerStorageMalformed
        | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
        | RegionSetTermProjectionRejection::TraversalControlMismatch => ExceptionSpec::RustPanic,
    }
}

pub(crate) fn selected_access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => selected_projection_exception(rejection),
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

pub(crate) fn selected_install_exception(rejection: NativeCallInstallRejection) -> ExceptionSpec {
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

fn selected_binary_arithmetic<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    operation: SelectedBinaryArithmetic,
) -> NativeOutcome<'call> {
    let direct_op = match operation {
        SelectedBinaryArithmetic::Add => dreamvm_term::DirectBinaryArithOp::Add,
        SelectedBinaryArithmetic::Subtract => dreamvm_term::DirectBinaryArithOp::Sub,
        SelectedBinaryArithmetic::Multiply => dreamvm_term::DirectBinaryArithOp::Mul,
    };
    let fast = args.with_term_ref_pair(0, 1, |left, right| {
        if let (Some(left), Some(right)) = (left.as_small(), right.as_small()) {
            let result = match operation {
                SelectedBinaryArithmetic::Add => left.checked_add(right),
                SelectedBinaryArithmetic::Subtract => left.checked_sub(right),
                SelectedBinaryArithmetic::Multiply => left.checked_mul(right),
            };
            if let Some(result) = result.filter(|result| {
                (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX)
                    .contains(result)
            }) {
                return Ok(dreamvm_term::FastBinaryArithResult::Small(result));
            }
        }
        left.eval_binary_arithmetic(right, direct_op)
    });
    match fast {
        Ok(Ok(dreamvm_term::FastBinaryArithResult::Small(result))) => {
            return match call.return_small(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected arithmetic return leaves the exception terminal available"),
            };
        }
        Ok(Ok(dreamvm_term::FastBinaryArithResult::Float(result))) => {
            return match call.return_float(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected arithmetic build leaves the exception terminal available"),
            };
        }
        Ok(Ok(dreamvm_term::FastBinaryArithResult::BigIntStack {
            negative,
            len,
            limbs,
        })) => {
            return match call.return_integer_stack(args, negative, len, limbs) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected arithmetic build leaves the exception terminal available"),
            };
        }
        Ok(Ok(dreamvm_term::FastBinaryArithResult::BigIntOwned { negative, limbs })) => {
            return match call.return_integer_owned(args, negative, limbs) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected arithmetic build leaves the exception terminal available"),
            };
        }
        Ok(Ok(dreamvm_term::FastBinaryArithResult::Badarith)) => {
            return call.raise(ExceptionSpec::Badarith).expect(
                "a rejected arithmetic projection leaves the exception terminal available",
            );
        }
        Ok(Ok(dreamvm_term::FastBinaryArithResult::FallbackNumBigInt)) => {}
        Ok(Err(rejection)) => {
            return call.raise(selected_projection_exception(rejection)).expect(
                "a rejected arithmetic projection leaves the exception terminal available",
            );
        }
        Err(rejection) => {
            return call
                .raise(selected_access_exception(rejection))
                .expect("a rejected arithmetic access leaves the exception terminal available");
        }
    }

    // Fallback for huge (`> 128`-limb) `BigInt * BigInt` Karatsuba multiplication.
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        Ok::<_, RegionSetTermProjectionRejection>((left.as_number()?, right.as_number()?))
    });
    let result = match operands {
        Ok(Ok((left, right))) => apply_selected_binary_arithmetic(left, right, operation),
        Ok(Err(rejection)) => Err(selected_projection_exception(rejection)),
        Err(rejection) => Err(selected_access_exception(rejection)),
    };
    let result = match result {
        Ok(result) => result,
        Err(exception) => {
            return call.raise(exception).expect(
                "a rejected arithmetic projection leaves the exception terminal available",
            );
        }
    };
    return_selected_term_number(call, args, result)
}

/// Selected lexical `erlang:+/2` implementation.

#[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 2, cost = 2)]
pub fn bif_add_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_binary_arithmetic(call, args, SelectedBinaryArithmetic::Add)
}

/// Selected lexical `erlang:-/2` implementation.

#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 2, cost = 2)]
pub fn bif_sub_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_binary_arithmetic(call, args, SelectedBinaryArithmetic::Subtract)
}

/// Selected lexical `erlang:*/2` implementation.

#[dreamvm_bif_macro::bif(module = "erlang", name = "*", arity = 2, cost = 2)]
pub fn bif_mul_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_binary_arithmetic(call, args, SelectedBinaryArithmetic::Multiply)
}

/// Exercise selected arithmetic semantics and typed terminal-failure mapping.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_selected_arithmetic_boundary() {
    selected_test_support::exercise_selected_arithmetic_boundary();
}

#[cfg(feature = "test-observability")]
mod selected_test_support {
    use super::*;
    use dreamvm_bif_traits::{
        NativeCallBackend, NativeCallBackendRejection, NativeCallBrand, RegionTermRefPairVisitor,
        RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_term::{
        ExecutionWord, PreparedTermBuildPlan, RegionSetOwner, RegionSetPinnedTerm,
        SchedulerTermLease, VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof,
    };

    struct RejectingArgs(BifArgAccessRejection);

    impl TermScopeBackend for RejectingArgs {
        fn argument_count(&self) -> usize {
            2
        }

        fn with_argument(
            &self,
            _index: usize,
            _visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(self.0.clone())
        }

        fn with_argument_pair(
            &self,
            _left: usize,
            _right: usize,
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(self.0.clone())
        }

        fn argument_structural_len(&self, _index: usize) -> Result<u32, BifArgAccessRejection> {
            Err(self.0.clone())
        }
    }

    struct ResidentArgs {
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        words: [ExecutionWord; 2],
    }

    impl TermScopeBackend for ResidentArgs {
        fn argument_count(&self) -> usize {
            self.words.len()
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let left_word = *self
                .words
                .get(left)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: left,
                    len: self.words.len(),
                })?;
            let right_word = *self
                .words
                .get(right)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: right,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, left_word, |left_value| {
                    self.owner
                        .with_term_ref(&self.lease, right_word, |right_value| {
                            visitor.visit(left_value, right_value)
                        })
                        .expect("the paired right arithmetic argument remains resident")
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            if index < self.words.len() {
                Ok(1)
            } else {
                Err(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })
            }
        }
    }

    #[derive(Clone, Copy)]
    enum BuildDisposition {
        Accept,
        Allocation,
        Invariant,
    }

    struct RecordingCall {
        build_disposition: BuildDisposition,
        build_attempts: usize,
        exception: Option<ExceptionSpec>,
        accept_small: bool,
        small: Option<i64>,
    }

    impl NativeCallBackend for RecordingCall {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_return_small(&mut self, value: i64) -> bool {
            if self.accept_small {
                self.small = Some(value);
                true
            } else {
                false
            }
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: Vec<usize>,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            self.build_attempts += 1;
            match self.build_disposition {
                BuildDisposition::Accept => Ok(()),
                BuildDisposition::Allocation => Err(NativeCallBackendRejection::Allocation),
                BuildDisposition::Invariant => Err(NativeCallBackendRejection::Invariant),
            }
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            _value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            true
        }
    }

    fn resident_small_args(left: i64, right: i64) -> ResidentArgs {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let owner = RegionSetOwner::new_empty(&lease).unwrap();
        let proof = execution_word_proof();
        ResidentArgs {
            owner,
            lease,
            words: [proof.small(left).unwrap(), proof.small(right).unwrap()],
        }
    }

    fn run_selected_add(
        arguments: &dyn TermScopeBackend,
        build_disposition: BuildDisposition,
    ) -> (bool, RecordingCall) {
        run_selected_binary(
            arguments,
            build_disposition,
            SelectedBinaryArithmetic::Add,
            false,
        )
    }

    fn run_selected_binary(
        arguments: &dyn TermScopeBackend,
        build_disposition: BuildDisposition,
        operation: SelectedBinaryArithmetic,
        accept_small: bool,
    ) -> (bool, RecordingCall) {
        let brand = NativeCallBrand::new();
        let scope = TermScope::from_backend(&brand, arguments);
        let args = BifArgs::from_scope(scope);
        let mut backend = RecordingCall {
            build_disposition,
            build_attempts: 0,
            exception: None,
            accept_small,
            small: None,
        };
        let returned = {
            let mut call = NativeCall::from_backend(&brand, &mut backend);
            matches!(
                match operation {
                    SelectedBinaryArithmetic::Add => bif_add_selected_inner(&mut call, args),
                    SelectedBinaryArithmetic::Subtract => bif_sub_selected_inner(&mut call, args),
                    SelectedBinaryArithmetic::Multiply => bif_mul_selected_inner(&mut call, args),
                },
                NativeOutcome::Return(_)
            )
        };
        (returned, backend)
    }

    pub(super) fn exercise_selected_arithmetic_boundary() {
        let max = NumBigInt::from(i64::MAX);
        assert_eq!(
            apply_selected_binary_arithmetic(
                Some(TermNumber::Integer(max.clone())),
                Some(TermNumber::Integer(NumBigInt::from(1))),
                SelectedBinaryArithmetic::Add,
            ),
            Ok(TermNumber::Integer(max.clone() + 1)),
        );
        assert_eq!(
            apply_selected_binary_arithmetic(
                Some(TermNumber::Integer(NumBigInt::from(i64::MIN))),
                Some(TermNumber::Integer(NumBigInt::from(1))),
                SelectedBinaryArithmetic::Subtract,
            ),
            Ok(TermNumber::Integer(NumBigInt::from(i64::MIN) - 1)),
        );
        assert_eq!(
            apply_selected_binary_arithmetic(
                Some(TermNumber::Integer(max.clone())),
                Some(TermNumber::Integer(NumBigInt::from(2))),
                SelectedBinaryArithmetic::Multiply,
            ),
            Ok(TermNumber::Integer(max * 2)),
        );
        assert_eq!(
            apply_selected_binary_arithmetic(
                Some(TermNumber::Float(1.5)),
                Some(TermNumber::Integer(NumBigInt::from(2))),
                SelectedBinaryArithmetic::Add,
            ),
            Ok(TermNumber::Float(3.5)),
        );
        assert_eq!(
            apply_selected_binary_arithmetic(
                None,
                Some(TermNumber::Integer(NumBigInt::from(1))),
                SelectedBinaryArithmetic::Add,
            ),
            Err(ExceptionSpec::Badarith),
        );
        assert_eq!(
            apply_selected_binary_arithmetic(
                Some(TermNumber::Float(f64::MAX)),
                Some(TermNumber::Float(2.0)),
                SelectedBinaryArithmetic::Multiply,
            ),
            Err(ExceptionSpec::Badarith),
        );

        for (left, right, operation, expected) in [
            (40, 2, SelectedBinaryArithmetic::Add, 42),
            (40, 2, SelectedBinaryArithmetic::Subtract, 38),
            (-7, 6, SelectedBinaryArithmetic::Multiply, -42),
            (
                dreamvm_term::fixnum::FIXNUM_MIN,
                1,
                SelectedBinaryArithmetic::Add,
                dreamvm_term::fixnum::FIXNUM_MIN + 1,
            ),
            (
                dreamvm_term::fixnum::FIXNUM_MAX,
                0,
                SelectedBinaryArithmetic::Multiply,
                0,
            ),
        ] {
            let arguments = resident_small_args(left, right);
            let (returned, backend) =
                run_selected_binary(&arguments, BuildDisposition::Allocation, operation, true);
            assert!(returned);
            assert_eq!(backend.small, Some(expected));
            assert_eq!(backend.build_attempts, 0);
            assert_eq!(backend.exception, None);
        }
        for (left, right, operation) in [
            (
                dreamvm_term::fixnum::FIXNUM_MAX,
                1,
                SelectedBinaryArithmetic::Add,
            ),
            (
                dreamvm_term::fixnum::FIXNUM_MIN,
                1,
                SelectedBinaryArithmetic::Subtract,
            ),
            (
                dreamvm_term::fixnum::FIXNUM_MAX,
                dreamvm_term::fixnum::FIXNUM_MAX,
                SelectedBinaryArithmetic::Multiply,
            ),
        ] {
            let arguments = resident_small_args(left, right);
            let (returned, backend) =
                run_selected_binary(&arguments, BuildDisposition::Accept, operation, true);
            assert!(returned);
            assert_eq!(backend.small, None);
            assert_eq!(backend.build_attempts, 1);
            assert_eq!(backend.exception, None);
        }

        let allocation = RejectingArgs(BifArgAccessRejection::Projection(
            RegionSetTermProjectionRejection::Allocation,
        ));
        let (_, backend) = run_selected_add(&allocation, BuildDisposition::Accept);
        assert_eq!(backend.exception, Some(ExceptionSpec::SystemLimit));
        assert_eq!(backend.build_attempts, 0);

        let malformed = RejectingArgs(BifArgAccessRejection::Projection(
            RegionSetTermProjectionRejection::OwnerStorageMalformed,
        ));
        let (_, backend) = run_selected_add(&malformed, BuildDisposition::Accept);
        assert_eq!(backend.exception, Some(ExceptionSpec::RustPanic));
        assert_eq!(backend.build_attempts, 0);

        let arguments = resident_small_args(40, 2);
        let (_, refused) = run_selected_add(&arguments, BuildDisposition::Allocation);
        assert_eq!(refused.build_attempts, 1);
        assert_eq!(refused.exception, Some(ExceptionSpec::SystemLimit));

        let (returned, accepted) = run_selected_add(&arguments, BuildDisposition::Accept);
        assert!(returned);
        assert_eq!(accepted.build_attempts, 1);
        assert_eq!(accepted.exception, None);

        let (_, invalid) = run_selected_add(&arguments, BuildDisposition::Invariant);
        assert_eq!(invalid.build_attempts, 1);
        assert_eq!(invalid.exception, Some(ExceptionSpec::RustPanic));

        assert_eq!(
            selected_install_exception(NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Capacity,
            )),
            ExceptionSpec::SystemLimit,
        );
        assert_eq!(
            selected_install_exception(NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm,
            )),
            ExceptionSpec::RustPanic,
        );
    }
}

/// `erlang:'/2` as exported under the atom `'/'`.
///
/// Floating division always returns a Float. Integer operands are converted to
/// finite `f64` values before the operation, matching OTP's `big_to_double`
/// failure path for out-of-range bignums. Division by zero and non-finite
/// results raise `badarith`.
fn selected_division_operand(number: Option<SelectedFloatNumber>) -> Result<f64, ExceptionSpec> {
    match number {
        Some(SelectedFloatNumber::Small(value)) => Ok(value as f64),
        Some(SelectedFloatNumber::Integer(value)) => {
            selected_bigint_to_f64(&value).ok_or(ExceptionSpec::Badarith)
        }
        Some(SelectedFloatNumber::Float(value)) => Ok(value),
        None => Err(ExceptionSpec::Badarith),
    }
}

/// Selected `erlang:'/2` uses the same finite OTP integer conversion as
/// mixed arithmetic, then installs one floating-point result.

#[dreamvm_bif_macro::bif(module = "erlang", name = "/", arity = 2, cost = 2)]
pub fn bif_float_div_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        Ok::<_, RegionSetTermProjectionRejection>((
            selected_float_number(left)?,
            selected_float_number(right)?,
        ))
    });
    let result = match operands {
        Ok(Ok((left, right))) => selected_division_operand(left)
            .and_then(|left| selected_division_operand(right).map(|right| left / right)),
        Ok(Err(rejection)) => Err(selected_projection_exception(rejection)),
        Err(rejection) => Err(selected_access_exception(rejection)),
    };
    let value = match result {
        Ok(value) if value.is_finite() => value,
        Ok(_) | Err(ExceptionSpec::Badarith) => {
            return call
                .raise(ExceptionSpec::Badarith)
                .expect("invalid division leaves the exception terminal available");
        }
        Err(exception) => {
            return call
                .raise(exception)
                .expect("rejected division leaves the exception terminal available");
        }
    };
    match call.return_built(args, &[], move |builder| {
        let result = builder.float(value)?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(selected_install_exception(rejection))
            .expect("rejected division build leaves the exception terminal available"),
    }
}

/// `erlang:div/2` -- integer division, truncates toward zero.
///
/// Raises `error:badarith` on: non-integer arguments, or division by zero.
/// Float operands also raise `error:badarith` (div is integer-only in OTP).
///
/// Truncation-toward-zero: Rust's `/` on `i64` matches OTP's
/// `signed_val(a) / signed_val(b)` in `intdiv_2`, and num_bigint's `/`
/// also truncates toward zero (matches `quotient` semantics).
///
/// OTP source: `erl_arith.c` lines 95-106 (`intdiv_2`):
/// - Line 97: `if (BIF_ARG_2 == SMALL_ZERO) BIF_ERROR(BIF_P, BADARITH);`
/// - Line 100: `Sint ires = signed_val(BIF_ARG_1) / signed_val(BIF_ARG_2);`
///
/// Selected lexical `erlang:div/2` implementation.
///
/// The divisor is classified before either arbitrary-precision operand is
/// copied, preserving OTP's up-front zero check. Both operands must then be
/// integers before their complete values are projected. The destination owns
/// canonical quotient construction and demotion back to a small integer.

#[dreamvm_bif_macro::bif(module = "erlang", name = "div", arity = 2, cost = 2)]
pub fn bif_div_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        let right_classification = right.integer_sign_magnitude()?;
        if right_classification == RegionSetIntegerSignMagnitude::Nonnegative(0) {
            return Ok(SelectedDivOperands::Badarith);
        }
        if matches!(
            right_classification,
            RegionSetIntegerSignMagnitude::Float | RegionSetIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedDivOperands::Badarith);
        }

        let left_classification = left.integer_sign_magnitude()?;
        if matches!(
            left_classification,
            RegionSetIntegerSignMagnitude::Float | RegionSetIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedDivOperands::Badarith);
        }

        if let (Some(left), Some(right)) = (left.as_small(), right.as_small()) {
            let result = left / right;
            if (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX)
                .contains(&result)
            {
                return Ok(SelectedDivOperands::Small(result));
            }
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right)))
                if right != NumBigInt::ZERO =>
            {
                Ok(SelectedDivOperands::Integers(left, right))
            }
            _ => Ok(SelectedDivOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        Ok(Ok(SelectedDivOperands::Small(result))) => {
            return match call.return_small(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected integer build leaves the exception terminal available"),
            };
        }
        Ok(Ok(SelectedDivOperands::Integers(left, right))) => (left, right),
        Ok(Ok(SelectedDivOperands::Badarith)) => {
            return call
                .raise(ExceptionSpec::Badarith)
                .expect("a rejected div argument leaves the exception terminal available");
        }
        Ok(Ok(SelectedDivOperands::InvariantMismatch)) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an inconsistent div projection leaves the exception terminal available");
        }
        Ok(Err(rejection)) => {
            return call
                .raise(selected_projection_exception(rejection))
                .expect("a rejected div projection leaves the exception terminal available");
        }
        Err(rejection) => {
            return call
                .raise(selected_access_exception(rejection))
                .expect("a rejected div access leaves the exception terminal available");
        }
    };

    let quotient = left / right;
    match call.return_built(args, &[], move |builder| {
        let value = builder.bigint(quotient)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(selected_install_exception(rejection))
            .expect("a rejected div build leaves the exception terminal available"),
    }
}

enum SelectedDivOperands {
    Small(i64),
    Integers(NumBigInt, NumBigInt),
    Badarith,
    InvariantMismatch,
}

// ---------------------------------------------------------------------------
// erlang:rem/2
// ---------------------------------------------------------------------------

/// `erlang:rem/2` -- integer remainder; sign follows the dividend.
///
/// Raises `error:badarith` on: non-integer arguments, or B = 0.
/// Float operands raise `error:badarith` (rem is integer-only in OTP).
///
/// Sign-follows-dividend matches C's `%` operator (OTP's `signed_val(a) %
/// signed_val(b)` in `rem_2`) and Rust's `i64 %` and num_bigint `%`.
///
/// OTP source: `erl_arith.c` lines 108-120 (`rem_2`):
/// - Line 110: `if (BIF_ARG_2 == SMALL_ZERO) BIF_ERROR(BIF_P, BADARITH);`
/// - Line 117: `BIF_RET(make_small(signed_val(BIF_ARG_1) % signed_val(BIF_ARG_2)));`
///
/// Selected lexical `erlang:rem/2` implementation.
///
/// The divisor is classified before either arbitrary-precision operand is
/// copied, preserving OTP's up-front integer-zero rejection. Both operands
/// must then be integers before their complete values are projected. The
/// destination owns canonical remainder construction and small demotion.

#[dreamvm_bif_macro::bif(module = "erlang", name = "rem", arity = 2, cost = 2)]
pub fn bif_rem_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        let right_classification = right.integer_sign_magnitude()?;
        if right_classification == RegionSetIntegerSignMagnitude::Nonnegative(0) {
            return Ok(SelectedRemOperands::Badarith);
        }
        if matches!(
            right_classification,
            RegionSetIntegerSignMagnitude::Float | RegionSetIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedRemOperands::Badarith);
        }

        let left_classification = left.integer_sign_magnitude()?;
        if matches!(
            left_classification,
            RegionSetIntegerSignMagnitude::Float | RegionSetIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedRemOperands::Badarith);
        }

        if let (Some(left), Some(right)) = (left.as_small(), right.as_small()) {
            let result = left % right;
            return Ok(SelectedRemOperands::Small(result));
        }
        match (left.as_number()?, right.as_number()?) {
            (Some(TermNumber::Integer(left)), Some(TermNumber::Integer(right)))
                if right != NumBigInt::ZERO =>
            {
                Ok(SelectedRemOperands::Integers(left, right))
            }
            _ => Ok(SelectedRemOperands::InvariantMismatch),
        }
    });
    let (left, right) = match operands {
        Ok(Ok(SelectedRemOperands::Small(result))) => {
            return match call.return_small(args, result) {
                Ok(outcome) => outcome,
                Err(rejection) => call
                    .raise(selected_install_exception(rejection))
                    .expect("a rejected integer build leaves the exception terminal available"),
            };
        }
        Ok(Ok(SelectedRemOperands::Integers(left, right))) => (left, right),
        Ok(Ok(SelectedRemOperands::Badarith)) => {
            return call
                .raise(ExceptionSpec::Badarith)
                .expect("a rejected rem argument leaves the exception terminal available");
        }
        Ok(Ok(SelectedRemOperands::InvariantMismatch)) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an inconsistent rem projection leaves the exception terminal available");
        }
        Ok(Err(rejection)) => {
            return call
                .raise(selected_projection_exception(rejection))
                .expect("a rejected rem projection leaves the exception terminal available");
        }
        Err(rejection) => {
            return call
                .raise(selected_access_exception(rejection))
                .expect("a rejected rem access leaves the exception terminal available");
        }
    };

    let remainder = left % right;
    match call.return_built(args, &[], move |builder| {
        let value = builder.bigint(remainder)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(selected_install_exception(rejection))
            .expect("a rejected rem build leaves the exception terminal available"),
    }
}

enum SelectedRemOperands {
    Small(i64),
    Integers(NumBigInt, NumBigInt),
    Badarith,
    InvariantMismatch,
}

// ---------------------------------------------------------------------------
// erlang:abs/1
// ---------------------------------------------------------------------------

/// `erlang:abs/1` -- absolute value.
///
/// Accepts integer (small or big) and float. Negative integers flip sign
/// (with bignum promotion so `abs(i64::MIN)` doesn't overflow); positive
/// integers pass through. Floats use `f64::abs`. Any other type is badarg.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::abs_1`.
///
/// Selected lexical `erlang:abs/1` implementation.
///
/// Nonnegative integers and positive-sign floats retain argument identity.
/// Negative integers are rebuilt from their complete arbitrary-precision
/// magnitude, while negative floats and negative zero are rebuilt as their
/// positive IEEE value. Non-numbers raise `badarg`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "abs", arity = 1, cost = 1)]
pub fn bif_abs_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let classification = args.with_term_ref(0, |value| value.integer_sign_magnitude());
    let classification = match classification {
        Ok(Ok(classification)) => classification,
        Ok(Err(rejection)) => {
            return selected_abs_exception(call, selected_projection_exception(rejection));
        }
        Err(rejection) => {
            return selected_abs_exception(call, selected_access_exception(rejection));
        }
    };

    match classification {
        RegionSetIntegerSignMagnitude::Nonnegative(_)
        | RegionSetIntegerSignMagnitude::PositiveOverflow => {
            selected_abs_return_argument(call, args)
        }
        RegionSetIntegerSignMagnitude::Negative(_)
        | RegionSetIntegerSignMagnitude::NegativeOverflow => {
            let number = selected_abs_number(call, args);
            let number = match number {
                Ok(number) => number,
                Err(outcome) => return outcome,
            };
            if let SelectedUnaryNumber::Small(value) = number {
                return match call.return_small(args, -value) {
                    Ok(outcome) => outcome,
                    Err(rejection) => {
                        selected_abs_exception(call, selected_install_exception(rejection))
                    }
                };
            }
            let SelectedUnaryNumber::Integer(value) = number else {
                return selected_abs_exception(call, ExceptionSpec::RustPanic);
            };
            selected_abs_return_built(call, args, TermNumber::Integer(-value))
        }
        RegionSetIntegerSignMagnitude::Float => {
            let number = selected_abs_number(call, args);
            let SelectedUnaryNumber::Float(value) = (match number {
                Ok(number) => number,
                Err(outcome) => return outcome,
            }) else {
                return selected_abs_exception(call, ExceptionSpec::RustPanic);
            };
            if value.is_sign_positive() {
                selected_abs_return_argument(call, args)
            } else {
                selected_abs_return_built(call, args, TermNumber::Float(value.abs()))
            }
        }
        RegionSetIntegerSignMagnitude::NotInteger => {
            selected_abs_exception(call, ExceptionSpec::Badarg)
        }
    }
}

fn selected_abs_number<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Result<SelectedUnaryNumber, NativeOutcome<'call>> {
    let projected = args.with_term_ref(0, selected_unary_number);
    match projected {
        Ok(Ok(Some(number))) => Ok(number),
        Ok(Ok(None)) => Err(selected_abs_exception(call, ExceptionSpec::RustPanic)),
        Ok(Err(rejection)) => Err(selected_abs_exception(
            call,
            selected_projection_exception(rejection),
        )),
        Err(rejection) => Err(selected_abs_exception(
            call,
            selected_access_exception(rejection),
        )),
    }
}

fn selected_abs_return_argument<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match call.return_argument(args, 0) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_abs_exception(call, selected_install_exception(rejection)),
    }
}

fn selected_abs_return_built<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    number: TermNumber,
) -> NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let value = match number {
            TermNumber::Integer(value) => builder.bigint(value)?,
            TermNumber::Float(value) => builder.float(value)?,
        };
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_abs_exception(call, selected_install_exception(rejection)),
    }
}

fn selected_abs_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected abs projection leaves the exception terminal available")
}

/// `erlang:ceil/1` -- round toward +infinity.
///
/// Integers pass through; floats use `f64::ceil` with the same
/// overflow-to-bignum promotion `trunc` uses; non-finite floats and
/// non-numbers raise badarg.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::ceil_1` returns an
/// integer argument unchanged and applies `double_to_integer(ceil(Float))`
/// for a float argument.
/// Selected lexical `erlang:ceil/1` implementation.
///
/// Integer arguments pass through without copying, including bignums. Finite
/// floats round toward positive infinity and build an exact integer in the
/// destination, promoting to a bignum when needed. Non-numbers raise
/// `badarg` as in OTP's `ceil_1`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "ceil", arity = 1, cost = 2)]
pub fn bif_ceil_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let class = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class,
        Ok(Err(rejection)) => {
            return selected_float_integer_exception(
                call,
                selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_float_integer_exception(call, selected_access_exception(rejection));
        }
    };

    match class {
        LexicalTermClass::Integer => match call.return_argument(args, 0) {
            Ok(outcome) => outcome,
            Err(rejection) => {
                selected_float_integer_exception(call, selected_install_exception(rejection))
            }
        },
        LexicalTermClass::Float => {
            let number = match args.with_term_ref(0, |value| value.as_number()) {
                Ok(Ok(Some(TermNumber::Float(value)))) if value.is_finite() => value,
                Ok(Ok(Some(TermNumber::Float(_)))) => {
                    return selected_float_integer_exception(call, ExceptionSpec::Badarg);
                }
                Ok(Ok(Some(TermNumber::Integer(_)) | None)) => {
                    return selected_float_integer_exception(call, ExceptionSpec::RustPanic);
                }
                Ok(Err(rejection)) => {
                    return selected_float_integer_exception(
                        call,
                        selected_projection_exception(rejection),
                    );
                }
                Err(rejection) => {
                    return selected_float_integer_exception(
                        call,
                        selected_access_exception(rejection),
                    );
                }
            };
            selected_float_integer_return_f64(call, args, number.ceil())
        }
        _ => selected_float_integer_exception(call, ExceptionSpec::Badarg),
    }
}

/// `erlang:floor/1` -- round toward -infinity.
///
/// Integers pass through; floats use `f64::floor`; non-finite floats and
/// non-numbers raise badarg.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::floor_1`.
///
/// Selected lexical `erlang:floor/1` implementation.
///
/// Integer arguments retain their original identity without projecting or
/// copying an arbitrary-precision value. Float arguments are rounded toward
/// negative infinity and rebuilt as an exact canonical integer in the
/// destination. Non-numbers raise `badarg`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "floor", arity = 1, cost = 2)]
pub fn bif_floor_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let class = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class,
        Ok(Err(rejection)) => {
            return selected_float_integer_exception(
                call,
                selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_float_integer_exception(call, selected_access_exception(rejection));
        }
    };

    match class {
        LexicalTermClass::Integer => match call.return_argument(args, 0) {
            Ok(outcome) => outcome,
            Err(rejection) => {
                selected_float_integer_exception(call, selected_install_exception(rejection))
            }
        },
        LexicalTermClass::Float => {
            let number = match args.with_term_ref(0, |value| value.as_number()) {
                Ok(Ok(Some(TermNumber::Float(value)))) if value.is_finite() => value,
                Ok(Ok(Some(TermNumber::Float(_)) | Some(TermNumber::Integer(_)) | None)) => {
                    return selected_float_integer_exception(call, ExceptionSpec::RustPanic);
                }
                Ok(Err(rejection)) => {
                    return selected_float_integer_exception(
                        call,
                        selected_projection_exception(rejection),
                    );
                }
                Err(rejection) => {
                    return selected_float_integer_exception(
                        call,
                        selected_access_exception(rejection),
                    );
                }
            };
            selected_float_integer_return_f64(call, args, number.floor())
        }
        _ => selected_float_integer_exception(call, ExceptionSpec::Badarg),
    }
}

/// `erlang:float/1` -- numeric coercion to float.
///
/// Integers (small and big) promote to `f64`; floats pass through; anything
/// else raises `badarg`. A bignum that exceeds the finite `f64` range also
/// raises `badarg`; non-finite values never become observable terms.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::float_1`.
///
/// Selected lexical `erlang:float/1` implementation.
///
/// Float arguments retain their exact resident identity and IEEE-754 bits.
/// Integer arguments use OTP's native-word limb conversion order before the
/// destination builds one finite float. Non-numbers and integers outside the
/// finite float range raise `badarg`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "float", arity = 1, cost = 1)]
pub fn bif_float_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let projected = args.with_term_ref(0, selected_float_number);
    let number = match projected {
        Ok(Ok(Some(number))) => number,
        Ok(Ok(None)) => return selected_float_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_float_exception(call, selected_projection_exception(rejection));
        }
        Err(rejection) => {
            return selected_float_exception(call, selected_access_exception(rejection));
        }
    };

    match number {
        SelectedFloatNumber::Small(value) => {
            let result = value as f64;
            match call.return_built(args, &[], move |builder| {
                let value = builder.float(result)?;
                builder.select(value)
            }) {
                Ok(outcome) => outcome,
                Err(rejection) => {
                    selected_float_exception(call, selected_install_exception(rejection))
                }
            }
        }
        SelectedFloatNumber::Float(_) => match call.return_argument(args, 0) {
            Ok(outcome) => outcome,
            Err(rejection) => selected_float_exception(call, selected_install_exception(rejection)),
        },
        SelectedFloatNumber::Integer(value) => {
            let Some(result) = selected_bigint_to_f64(&value) else {
                return selected_float_exception(call, ExceptionSpec::Badarg);
            };
            match call.return_built(args, &[], move |builder| {
                let value = builder.float(result)?;
                builder.select(value)
            }) {
                Ok(outcome) => outcome,
                Err(rejection) => {
                    selected_float_exception(call, selected_install_exception(rejection))
                }
            }
        }
    }
}

fn selected_float_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected float coercion leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:trunc/1
// ---------------------------------------------------------------------------

/// `erlang:trunc/1` truncates a number toward zero.
///
/// Integer arguments retain their original identity. Finite floats discard
/// their fractional part and return the exact canonical integer. Non-numbers
/// raise `badarg`.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::trunc_1` applies
/// `floor()` to nonnegative floats and `ceil()` to negative floats before
/// calling `double_to_integer()`.
///
/// Selected lexical `erlang:trunc/1` implementation.
///
/// Integer arguments retain their original identity without projecting or
/// copying an arbitrary-precision value. Float arguments truncate toward zero
/// and are rebuilt as an exact canonical integer in the destination.
/// Non-numbers raise `badarg`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "trunc", arity = 1, cost = 2)]
pub fn bif_trunc_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let class = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class,
        Ok(Err(rejection)) => {
            return selected_float_integer_exception(
                call,
                selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_float_integer_exception(call, selected_access_exception(rejection));
        }
    };

    match class {
        LexicalTermClass::Integer => match call.return_argument(args, 0) {
            Ok(outcome) => outcome,
            Err(rejection) => {
                selected_float_integer_exception(call, selected_install_exception(rejection))
            }
        },
        LexicalTermClass::Float => {
            let number = match args.with_term_ref(0, |value| value.as_number()) {
                Ok(Ok(Some(TermNumber::Float(value)))) if value.is_finite() => value,
                Ok(Ok(Some(TermNumber::Float(_)) | Some(TermNumber::Integer(_)) | None)) => {
                    return selected_float_integer_exception(call, ExceptionSpec::RustPanic);
                }
                Ok(Err(rejection)) => {
                    return selected_float_integer_exception(
                        call,
                        selected_projection_exception(rejection),
                    );
                }
                Err(rejection) => {
                    return selected_float_integer_exception(
                        call,
                        selected_access_exception(rejection),
                    );
                }
            };
            selected_float_integer_return_f64(call, args, number.trunc())
        }
        _ => selected_float_integer_exception(call, ExceptionSpec::Badarg),
    }
}

// ---------------------------------------------------------------------------
// erlang:round/1
// ---------------------------------------------------------------------------

/// `erlang:round/1`: round to the nearest integer, ties away from zero.
///
/// Same surface as `bif_trunc` but with rounding instead of truncation.
/// Integers pass through; floats round via `f64::round` (which is
/// round-half-away-from-zero), then convert through the arbitrary-precision
/// integer path. Non-finite floats and non-numbers raise `badarg`.
///
/// Tie-breaking: `round(0.5) = 1`, `round(-0.5) = -1`, `round(1.5) = 2`
/// (away from zero, NOT banker's rounding which would give 0/0/2).
/// Rust's `f64::round` matches this convention (verified against
/// `f64::round` IEEE 754 specification and the OTP test suite).
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::round_1` uses C
/// `round()` and then `double_to_integer()`.
///
/// Selected lexical `erlang:round/1` implementation.
///
/// Integer arguments retain their original identity without projecting or
/// copying an arbitrary-precision value. Float arguments use Rust's C-compatible
/// half-away-from-zero rounding and are rebuilt as an exact canonical integer
/// in the destination. Non-numbers raise `badarg`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "round", arity = 1, cost = 2)]
pub fn bif_round_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let class = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class,
        Ok(Err(rejection)) => {
            return selected_float_integer_exception(
                call,
                selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_float_integer_exception(call, selected_access_exception(rejection));
        }
    };

    match class {
        LexicalTermClass::Integer => match call.return_argument(args, 0) {
            Ok(outcome) => outcome,
            Err(rejection) => {
                selected_float_integer_exception(call, selected_install_exception(rejection))
            }
        },
        LexicalTermClass::Float => {
            let number = match args.with_term_ref(0, |value| value.as_number()) {
                Ok(Ok(Some(TermNumber::Float(value)))) if value.is_finite() => value,
                Ok(Ok(Some(TermNumber::Float(_)) | Some(TermNumber::Integer(_)) | None)) => {
                    return selected_float_integer_exception(call, ExceptionSpec::RustPanic);
                }
                Ok(Err(rejection)) => {
                    return selected_float_integer_exception(
                        call,
                        selected_projection_exception(rejection),
                    );
                }
                Err(rejection) => {
                    return selected_float_integer_exception(
                        call,
                        selected_access_exception(rejection),
                    );
                }
            };
            selected_float_integer_return_f64(call, args, number.round())
        }
        _ => selected_float_integer_exception(call, ExceptionSpec::Badarg),
    }
}

fn selected_float_integer_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected float-to-integer projection leaves the exception terminal available")
}

fn selected_float_integer_return_f64<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    rounded: f64,
) -> NativeOutcome<'call> {
    const I64_MIN_F64: f64 = -9_223_372_036_854_775_808.0;
    const I64_MAX_EXCLUSIVE_F64: f64 = 9_223_372_036_854_775_808.0;
    if (I64_MIN_F64..I64_MAX_EXCLUSIVE_F64).contains(&rounded) {
        let int_val = rounded as i64;
        match call.return_built(args, &[], move |builder| {
            let value = builder.signed_integer(int_val)?;
            builder.select(value)
        }) {
            Ok(outcome) => outcome,
            Err(rejection) => {
                selected_float_integer_exception(call, selected_install_exception(rejection))
            }
        }
    } else {
        let Some(result) = <NumBigInt as num_traits::FromPrimitive>::from_f64(rounded) else {
            return selected_float_integer_exception(call, ExceptionSpec::RustPanic);
        };
        match call.return_built(args, &[], move |builder| {
            let value = builder.bigint(result)?;
            builder.select(value)
        }) {
            Ok(outcome) => outcome,
            Err(rejection) => {
                selected_float_integer_exception(call, selected_install_exception(rejection))
            }
        }
    }
}
