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

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermIntegerSignMagnitude, TermNumber,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term, bigint_to_f64};
use num_bigint::BigInt as NumBigInt;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::numeric::as_bigint;

/// Convert a selected integer with OTP's word-at-a-time `big_to_double`
/// rounding order. `num_traits::ToPrimitive` rounds the complete integer and
/// can differ at a limb boundary.
#[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
    let converted = selected_bigint_to_f64(n);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let converted = bigint_to_f64(n);
    converted.unwrap_or_else(|| {
        if *n < NumBigInt::ZERO {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }
    })
}

/// Wrap a float arithmetic result, raising `badarith` if it is non-finite.
///
/// OTP runs `ERTS_FP_ERROR` after every float `+`/`-`/`*` in `erts_mixed_*`
/// (`erl_arith.c` `do_float` label, e.g. line 442) and jumps to `badarith`
/// when the IEEE result is `inf`/`-inf`/`NaN`. DREAM matches: a non-finite
/// product never becomes an observable float term -- the operation exits with
/// `error:badarith` instead, so `term_to_binary` and friends never see one.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn finite_float(v: f64) -> Result<Term, Exception> {
    if v.is_finite() {
        Ok(Term::from(v))
    } else {
        Err(Exception::badarith_no_interner())
    }
}

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn finite_number_to_f64(t: &Term) -> Result<f64, Exception> {
    let value = match t.view() {
        ReprView::Float(f) => f,
        ReprView::Int(i) => i as f64,
        ReprView::BigInt(n) => int_to_f64(n),
        _ => return Err(Exception::badarith_no_interner()),
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err(Exception::badarith_no_interner())
    }
}

// ---------------------------------------------------------------------------
// erlang:+/2
// ---------------------------------------------------------------------------

/// `erlang:+/2` -- addition.
///
/// - Both integers: `i64` fast path with overflow -> BigInt promotion.
/// - Mixed float + integer: convert integer to `f64`, return Float.
/// - Any Float operand: Float result.
/// - Non-number operand: `error:badarith`.
///
/// OTP source: `erl_arith.c` line 70 (`splus_2` calls `erts_mixed_plus`).
/// SMALL+SMALL path (line 336): `IS_SSMALL(ires)` gates demotion.
/// BigInt+anything path: `big_plus` (line 394); result demoted if small.
/// Float path (line 439): `do_float` label, `f1.fd + f2.fd`.
/// `erlang:+/1` -- unary plus. Identity on numbers; `badarith` otherwise.
///
/// OTP source: `bif.c::erts_unary_plus` -- numeric identity.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 1, cost = 1)]
pub fn bif_unary_plus(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) | ReprView::Float(_) => Ok(a),
        _ => Err(Exception::badarith_no_interner()),
    }
}

/// Selected `erlang:+/1` keeps the exact numeric argument and its identity.
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 2, cost = 2)]
pub fn bif_add(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            // i64 fast path: return Int if no overflow.
            // OTP: IS_SSMALL(ires) check in erts_mixed_plus line 336.
            if let Some(result) = x.checked_add(y) {
                return Ok(Term::from(result));
            }
            // Overflow: promote to BigInt, then maybe demote.
            let result = NumBigInt::from(x) + NumBigInt::from(y);
            Ok(Term::bigint_or_int(result))
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => finite_float(fa + fb),
        (ReprView::Float(fa), _) => {
            // Float + Int/BigInt: convert integer side to f64.
            // OTP: erts_mixed_plus do_float path (line ~420).
            if let Some(bi) = as_bigint(&b) {
                finite_float(fa + int_to_f64(&bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        (_, ReprView::Float(fb)) => {
            if let Some(ai) = as_bigint(&a) {
                finite_float(int_to_f64(&ai) + fb)
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        _ => {
            // BigInt + Int, Int + BigInt, BigInt + BigInt.
            if let (Some(ai), Some(bi)) = (as_bigint(&a), as_bigint(&b)) {
                Ok(Term::bigint_or_int(ai + bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 1, cost = 2)]
pub fn bif_neg(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(x) => {
            if let Some(result) = x.checked_neg() {
                Ok(Term::from(result))
            } else {
                // -i64::MIN overflows: promote to BigInt.
                Ok(Term::bigint_or_int(-NumBigInt::from(x)))
            }
        }
        ReprView::BigInt(n) => Ok(Term::bigint_or_int(-(*n).clone())),
        ReprView::Float(f) => Ok(Term::from(-f)),
        _ => Err(Exception::badarith_no_interner()),
    }
}

/// Selected lexical `erlang:-/1` implementation.
///
/// The operand is projected as one complete finite number. Integer negation
/// uses arbitrary precision so every small-width boundary promotes exactly,
/// while Rust's unary float negation preserves OTP's signed-zero flip. The
/// destination owns canonical result construction and small-integer demotion.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 1, cost = 2)]
pub fn bif_neg_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let number = match args.with_term_ref(0, |value| value.as_number()) {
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
        TermNumber::Integer(value) => TermNumber::Integer(-value),
        TermNumber::Float(value) => TermNumber::Float(-value),
    };
    match call.return_built(args, &[], move |builder| {
        let value = match result {
            TermNumber::Integer(value) => builder.bigint(value)?,
            TermNumber::Float(value) => builder.float(value)?,
        };
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(selected_install_exception(rejection))
            .expect("a rejected negation build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:-/2
// ---------------------------------------------------------------------------

/// `erlang:-/2` -- subtraction.
///
/// OTP source: `erl_arith.c` line 80 (`sminus_2` calls `erts_mixed_minus`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 2, cost = 2)]
pub fn bif_sub(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(result) = x.checked_sub(y) {
                return Ok(Term::from(result));
            }
            let result = NumBigInt::from(x) - NumBigInt::from(y);
            Ok(Term::bigint_or_int(result))
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => finite_float(fa - fb),
        (ReprView::Float(fa), _) => {
            if let Some(bi) = as_bigint(&b) {
                finite_float(fa - int_to_f64(&bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        (_, ReprView::Float(fb)) => {
            if let Some(ai) = as_bigint(&a) {
                finite_float(int_to_f64(&ai) - fb)
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        _ => {
            if let (Some(ai), Some(bi)) = (as_bigint(&a), as_bigint(&b)) {
                Ok(Term::bigint_or_int(ai - bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedBinaryArithmetic {
    Add,
    Subtract,
    Multiply,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => selected_projection_exception(rejection),
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_arithmetic<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    operation: SelectedBinaryArithmetic,
) -> NativeOutcome<'call> {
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
    match call.return_built(args, &[], move |builder| {
        let value = match result {
            TermNumber::Integer(value) => builder.bigint(value)?,
            TermNumber::Float(value) => builder.float(value)?,
        };
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(selected_install_exception(rejection))
            .expect("a rejected arithmetic build leaves the exception terminal available"),
    }
}

/// Selected lexical `erlang:+/2` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 2, cost = 2)]
pub fn bif_add_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_binary_arithmetic(call, args, SelectedBinaryArithmetic::Add)
}

/// Selected lexical `erlang:-/2` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 2, cost = 2)]
pub fn bif_sub_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_binary_arithmetic(call, args, SelectedBinaryArithmetic::Subtract)
}

/// Selected lexical `erlang:*/2` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "*", arity = 2, cost = 2)]
pub fn bif_mul_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_binary_arithmetic(call, args, SelectedBinaryArithmetic::Multiply)
}

/// Exercise selected arithmetic semantics and typed terminal-failure mapping.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[doc(hidden)]
pub fn test_selected_arithmetic_boundary() {
    selected_test_support::exercise_selected_arithmetic_boundary();
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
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

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: &[usize],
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
        let brand = NativeCallBrand::new();
        let scope = TermScope::from_backend(&brand, arguments);
        let args = BifArgs::from_scope(scope);
        let mut backend = RecordingCall {
            build_disposition,
            build_attempts: 0,
            exception: None,
        };
        let mut call = NativeCall::from_backend(&brand, &mut backend);
        let returned = matches!(
            bif_add_selected_inner(&mut call, args),
            NativeOutcome::Return(_)
        );
        drop(call);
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

// ---------------------------------------------------------------------------
// erlang:*/2
// ---------------------------------------------------------------------------

/// `erlang:*/2` -- multiplication.
///
/// OTP source: `erl_arith.c` line 85 (`stimes_2` calls `erts_mixed_times`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "*", arity = 2, cost = 2)]
pub fn bif_mul(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(result) = x.checked_mul(y) {
                return Ok(Term::from(result));
            }
            let result = NumBigInt::from(x) * NumBigInt::from(y);
            Ok(Term::bigint_or_int(result))
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => finite_float(fa * fb),
        (ReprView::Float(fa), _) => {
            if let Some(bi) = as_bigint(&b) {
                finite_float(fa * int_to_f64(&bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        (_, ReprView::Float(fb)) => {
            if let Some(ai) = as_bigint(&a) {
                finite_float(int_to_f64(&ai) * fb)
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        _ => {
            if let (Some(ai), Some(bi)) = (as_bigint(&a), as_bigint(&b)) {
                Ok(Term::bigint_or_int(ai * bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
    }
}

/// `erlang:'/2` as exported under the atom `'/'`.
///
/// Floating division always returns a Float. Integer operands are converted to
/// finite `f64` values before the operation, matching OTP's `big_to_double`
/// failure path for out-of-range bignums. Division by zero and non-finite
/// results raise `badarith`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "/", arity = 2, cost = 2)]
pub fn bif_float_div(a: Term, b: Term) -> Result<Term, Exception> {
    let av = finite_number_to_f64(&a)?;
    let bv = finite_number_to_f64(&b)?;
    finite_float(av / bv)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_division_operand(number: Option<TermNumber>) -> Result<f64, ExceptionSpec> {
    match number {
        Some(TermNumber::Integer(value)) => {
            selected_bigint_to_f64(&value).ok_or(ExceptionSpec::Badarith)
        }
        Some(TermNumber::Float(value)) => Ok(value),
        None => Err(ExceptionSpec::Badarith),
    }
}

/// Selected `erlang:'/2` uses the same finite OTP integer conversion as
/// mixed arithmetic, then installs one floating-point result.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "/", arity = 2, cost = 2)]
pub fn bif_float_div_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        Ok::<_, RegionSetTermProjectionRejection>((left.as_number()?, right.as_number()?))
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "div", arity = 2, cost = 2)]
pub fn bif_div(a: Term, b: Term) -> Result<Term, Exception> {
    // div is integer-only; Float operands raise badarith.
    if !a.is_integer() || !b.is_integer() {
        return Err(Exception::badarith_no_interner());
    }
    // Division by zero check.
    let b_is_zero = matches!(b.view(), ReprView::Int(0))
        || matches!(b.view(), ReprView::BigInt(n) if *n == NumBigInt::ZERO);
    if b_is_zero {
        return Err(Exception::badarith_no_interner());
    }
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => match x.checked_div(y) {
            Some(q) => Ok(Term::from(q)),
            // i64::MIN / -1 overflows the i64 range; promote to BigInt.
            // BEAM does the same (erl_arith.c intdiv_2 promotes via mixed_div).
            None => Ok(Term::bigint(NumBigInt::from(x) / NumBigInt::from(y))),
        },
        _ => {
            let ai = as_bigint(&a).expect("is_integer checked above");
            let bi = as_bigint(&b).expect("is_integer checked above");
            Ok(Term::bigint(ai / bi))
        }
    }
}

/// Selected lexical `erlang:div/2` implementation.
///
/// The divisor is classified before either arbitrary-precision operand is
/// copied, preserving OTP's up-front zero check. Both operands must then be
/// integers before their complete values are projected. The destination owns
/// canonical quotient construction and demotion back to a small integer.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "div", arity = 2, cost = 2)]
pub fn bif_div_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        let right_classification = right.integer_sign_magnitude()?;
        if right_classification == TermIntegerSignMagnitude::Nonnegative(0) {
            return Ok(SelectedDivOperands::Badarith);
        }
        if matches!(
            right_classification,
            TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedDivOperands::Badarith);
        }

        let left_classification = left.integer_sign_magnitude()?;
        if matches!(
            left_classification,
            TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedDivOperands::Badarith);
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

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDivOperands {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "rem", arity = 2, cost = 2)]
pub fn bif_rem(a: Term, b: Term) -> Result<Term, Exception> {
    if !a.is_integer() || !b.is_integer() {
        return Err(Exception::badarith_no_interner());
    }
    let b_is_zero = matches!(b.view(), ReprView::Int(0))
        || matches!(b.view(), ReprView::BigInt(n) if *n == NumBigInt::ZERO);
    if b_is_zero {
        return Err(Exception::badarith_no_interner());
    }
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => match x.checked_rem(y) {
            Some(r) => Ok(Term::from(r)),
            // i64::MIN % -1 overflows i64 internally even though the
            // mathematical result is 0. Promote to BigInt for the safe op.
            None => Ok(Term::bigint(NumBigInt::from(x) % NumBigInt::from(y))),
        },
        _ => {
            let ai = as_bigint(&a).expect("is_integer checked above");
            let bi = as_bigint(&b).expect("is_integer checked above");
            Ok(Term::bigint(ai % bi))
        }
    }
}

/// Selected lexical `erlang:rem/2` implementation.
///
/// The divisor is classified before either arbitrary-precision operand is
/// copied, preserving OTP's up-front integer-zero rejection. Both operands
/// must then be integers before their complete values are projected. The
/// destination owns canonical remainder construction and small demotion.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "rem", arity = 2, cost = 2)]
pub fn bif_rem_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operands = args.with_term_ref_pair(0, 1, |left, right| {
        let right_classification = right.integer_sign_magnitude()?;
        if right_classification == TermIntegerSignMagnitude::Nonnegative(0) {
            return Ok(SelectedRemOperands::Badarith);
        }
        if matches!(
            right_classification,
            TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedRemOperands::Badarith);
        }

        let left_classification = left.integer_sign_magnitude()?;
        if matches!(
            left_classification,
            TermIntegerSignMagnitude::Float | TermIntegerSignMagnitude::NotInteger
        ) {
            return Ok(SelectedRemOperands::Badarith);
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

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedRemOperands {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "abs", arity = 1, cost = 1)]
pub fn bif_abs(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(n) => {
            // Promote to BigInt on i64::MIN so `-i64::MIN` doesn't overflow.
            if n == i64::MIN {
                let big = num_bigint::BigInt::from(n);
                Ok(Term::bigint_or_int(-big))
            } else {
                Ok(Term::from(n.abs()))
            }
        }
        ReprView::BigInt(n) => {
            use num_traits::Signed;
            Ok(Term::bigint_or_int(n.abs()))
        }
        ReprView::Float(f) => Ok(Term::float(f.abs())),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:abs/1` implementation.
///
/// Nonnegative integers and positive-sign floats retain argument identity.
/// Negative integers are rebuilt from their complete arbitrary-precision
/// magnitude, while negative floats and negative zero are rebuilt as their
/// positive IEEE value. Non-numbers raise `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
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
        TermIntegerSignMagnitude::Nonnegative(_) | TermIntegerSignMagnitude::PositiveOverflow => {
            selected_abs_return_argument(call, args)
        }
        TermIntegerSignMagnitude::Negative(_) | TermIntegerSignMagnitude::NegativeOverflow => {
            let number = selected_abs_number(call, args);
            let TermNumber::Integer(value) = (match number {
                Ok(number) => number,
                Err(outcome) => return outcome,
            }) else {
                return selected_abs_exception(call, ExceptionSpec::RustPanic);
            };
            selected_abs_return_built(call, args, TermNumber::Integer(-value))
        }
        TermIntegerSignMagnitude::Float => {
            let number = selected_abs_number(call, args);
            let TermNumber::Float(value) = (match number {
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
        TermIntegerSignMagnitude::NotInteger => selected_abs_exception(call, ExceptionSpec::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_abs_number<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Result<TermNumber, NativeOutcome<'call>> {
    match args.with_term_ref(0, |value| value.as_number()) {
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_abs_return_argument<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match call.return_argument(args, 0) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_abs_exception(call, selected_install_exception(rejection)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
/// Convert an already-rounded finite float to an integer `Term`, promoting to
/// a bignum when the value does not fit in an `i64`.
///
/// The upper-bound test is STRICT against 2^63: `i64::MAX` (2^63 - 1) is not
/// representable as `f64`, so `i64::MAX as f64` rounds UP to 2^63. A `v <=
/// i64::MAX as f64` check therefore wrongly accepts the float 2^63 and then
/// saturates `2^63 as i64` back to i64::MAX (2^63 - 1) -- the exact value
/// `round(9223372036854775807.0)` returned before this helper. `i64::MIN`
/// (-2^63) IS exactly representable, so the lower bound is a non-strict `>=`.
/// Within `[i64::MIN as f64, 2^63)` the `v as i64` cast is exact.
///
/// Shared by `ceil/1`, `floor/1`, `trunc/1`, and `round/1`; callers compute
/// the rounded value and must rule out non-finite floats first.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn float_to_integer_term(v: f64) -> Result<Term, Exception> {
    // 2^63, exactly representable as f64; equals -(i64::MIN as f64).
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    if v >= i64::MIN as f64 && v < TWO_POW_63 {
        Ok(Term::from(v as i64))
    } else {
        let big = <num_bigint::BigInt as num_traits::FromPrimitive>::from_f64(v)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(Term::bigint_or_int(big))
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "ceil", arity = 1, cost = 2)]
pub fn bif_ceil(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return Err(Exception::badarg_no_interner());
            }
            float_to_integer_term(f.ceil())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:ceil/1` implementation.
///
/// Integer arguments pass through without copying, including bignums. Finite
/// floats round toward positive infinity and build an exact integer in the
/// destination, promoting to a bignum when needed. Non-numbers raise
/// `badarg` as in OTP's `ceil_1`.
#[cfg(feature = "term-heap-kernel-migration")]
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
            let Some(result) = <NumBigInt as num_traits::FromPrimitive>::from_f64(number.ceil())
            else {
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
        _ => selected_float_integer_exception(call, ExceptionSpec::Badarg),
    }
}

/// `erlang:floor/1` -- round toward -infinity.
///
/// Integers pass through; floats use `f64::floor`; non-finite floats and
/// non-numbers raise badarg.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::floor_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "floor", arity = 1, cost = 2)]
pub fn bif_floor(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return Err(Exception::badarg_no_interner());
            }
            float_to_integer_term(f.floor())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:floor/1` implementation.
///
/// Integer arguments retain their original identity without projecting or
/// copying an arbitrary-precision value. Float arguments are rounded toward
/// negative infinity and rebuilt as an exact canonical integer in the
/// destination. Non-numbers raise `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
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
            let Some(result) = <NumBigInt as num_traits::FromPrimitive>::from_f64(number.floor())
            else {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "float", arity = 1, cost = 1)]
pub fn bif_float(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Float(_) => Ok(a),
        ReprView::Int(n) => Ok(Term::from(n as f64)),
        ReprView::BigInt(b) => {
            let f = bigint_to_f64(b).ok_or_else(Exception::badarg_no_interner)?;
            Ok(Term::from(f))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:float/1` implementation.
///
/// Float arguments retain their exact resident identity and IEEE-754 bits.
/// Integer arguments use OTP's native-word limb conversion order before the
/// destination builds one finite float. Non-numbers and integers outside the
/// finite float range raise `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "float", arity = 1, cost = 1)]
pub fn bif_float_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let number = match args.with_term_ref(0, |value| value.as_number()) {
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
        TermNumber::Float(_) => match call.return_argument(args, 0) {
            Ok(outcome) => outcome,
            Err(rejection) => selected_float_exception(call, selected_install_exception(rejection)),
        },
        TermNumber::Integer(value) => {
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "trunc", arity = 1, cost = 2)]
pub fn bif_trunc(a: Term) -> Result<Term, Exception> {
    match a.view() {
        // Integers (small and big) pass through.
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                // OTP's double_to_integer asserts finite; the caller must
                // never reach here with a non-finite float because the
                // float-arith family raises badarith first. Mirror that
                // contract: a non-finite arg is a badarg, not a silent
                // overflow.
                return Err(Exception::badarg_no_interner());
            }
            // Stay in i64 if it fits; otherwise promote via BigInt so we
            // never silently saturate on an `as i64` cast of an out-of-range
            // float. See `float_to_integer_term` for the strict 2^63 bound.
            float_to_integer_term(f.trunc())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:trunc/1` implementation.
///
/// Integer arguments retain their original identity without projecting or
/// copying an arbitrary-precision value. Float arguments truncate toward zero
/// and are rebuilt as an exact canonical integer in the destination.
/// Non-numbers raise `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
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
            let Some(result) = <NumBigInt as num_traits::FromPrimitive>::from_f64(number.trunc())
            else {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "round", arity = 1, cost = 2)]
pub fn bif_round(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return Err(Exception::badarg_no_interner());
            }
            float_to_integer_term(f.round())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:round/1` implementation.
///
/// Integer arguments retain their original identity without projecting or
/// copying an arbitrary-precision value. Float arguments use Rust's C-compatible
/// half-away-from-zero rounding and are rebuilt as an exact canonical integer
/// in the destination. Non-numbers raise `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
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
            let Some(result) = <NumBigInt as num_traits::FromPrimitive>::from_f64(number.round())
            else {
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
        _ => selected_float_integer_exception(call, ExceptionSpec::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_integer_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected float-to-integer projection leaves the exception terminal available")
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    fn float_value(term: Term) -> f64 {
        match term.view() {
            ReprView::Float(value) => value,
            other => panic!("expected float, got {other:?}"),
        }
    }

    fn assert_badarith(result: Result<Term, Exception>) {
        let err = result.expect_err("operation must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarith"),
            "expected badarith, got {:?}",
            err.value
        );
    }

    #[test]
    fn round_at_two_pow_63_promotes_to_bignum() {
        // 9223372036854775807.0 parses to the f64 2^63 (i64::MAX is not
        // representable as f64; nearest is 2^63). round/trunc/ceil/floor must
        // promote to the bignum 9223372036854775808, NOT saturate to i64::MAX.
        // OTP 29.0.5: round(9223372036854775807.0) -> 9223372036854775808.
        let two_pow_63 = Term::from(9_223_372_036_854_775_808.0_f64);
        let expected = "9223372036854775808";
        for f in [
            bif_round_inner(two_pow_63.clone()),
            bif_trunc_inner(two_pow_63.clone()),
            bif_ceil_inner(two_pow_63.clone()),
            bif_floor_inner(two_pow_63.clone()),
        ] {
            let got = f.expect("must not raise");
            assert!(
                matches!(got.view(), ReprView::BigInt(b) if b.to_string() == expected),
                "expected bignum {expected}, got {:?}",
                got.view()
            );
        }
    }

    #[test]
    fn round_within_i64_range_stays_small() {
        // A mid-range value rounds half-away-from-zero and stays a small int.
        let got = bif_round_inner(Term::from(2.5_f64)).expect("must not raise");
        assert!(matches!(got.view(), ReprView::Int(3)));
        // A large-but-in-range value (< 2^63) is exact via the i64 path -- no
        // saturation. (Representation may be Int or BigInt depending on the
        // immediate-int width; assert the VALUE, not the repr.)
        let big_in_range = 9_000_000_000_000_000_000.0_f64; // < 2^63
        let got = bif_round_inner(Term::from(big_in_range)).expect("must not raise");
        assert_eq!(got, Term::from(9_000_000_000_000_000_000_i64));
    }

    #[test]
    fn float_division_returns_float_for_integer_inputs() {
        let result = bif_float_div_inner(Term::from(7i64), Term::from(2i64)).unwrap();
        assert_eq!(float_value(result), 3.5);

        let result = bif_float_div_inner(Term::from(6i64), Term::from(3i64)).unwrap();
        assert_eq!(float_value(result), 2.0);
    }

    #[test]
    fn float_division_raises_badarith_on_zero_and_non_numbers() {
        assert_badarith(bif_float_div_inner(Term::from(1i64), Term::from(0i64)));
        assert_badarith(bif_float_div_inner(Term::from(1.0f64), Term::from(0.0f64)));
        assert_badarith(bif_float_div_inner(Term::nil(), Term::from(1i64)));
    }

    #[test]
    fn float_division_rejects_out_of_range_bignums_before_dividing() {
        let huge = Term::bigint(num_bigint::BigInt::from(1u64) << 2000u32);
        assert_badarith(bif_float_div_inner(huge.clone(), Term::from(2i64)));
        assert_badarith(bif_float_div_inner(Term::from(1i64), huge));
    }

    #[test]
    fn float_rejects_bignums_outside_the_finite_range() {
        let huge = num_bigint::BigInt::from(1u64) << 2000u32;
        for value in [huge.clone(), -huge] {
            let err = bif_float_inner(Term::bigint(value)).expect_err("overflow must raise badarg");
            assert!(
                matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "expected badarg, got {:?}",
                err.value,
            );
        }
    }

    #[test]
    fn float_bignum_matches_otp_limb_rounding_bits() {
        // OTP 29's target-word limb walk rounds this one ULP below a direct,
        // correctly-rounded conversion of the complete mathematical integer.
        let one = num_bigint::BigInt::from(1u8);
        let value = (&one << 116) + (&one << 63) + &one;
        let converted = bif_float_inner(Term::bigint(value)).expect("value is finite");
        assert_eq!(float_value(converted).to_bits(), 0x4730_0000_0000_0000);
    }
}
