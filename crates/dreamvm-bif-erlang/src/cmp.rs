//! Comparison BIFs: `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`, `/=/2`, `=/=/2`.
//!
//! BEAM has two equality operators with different type coercion rules:
//!
//! - `=:=` (exact equality): same type AND same value; `1 =:= 1.0` is `false`.
//! - `==` (structural equality): numeric coercion; `1 == 1.0` is `true`.
//!
//! `dreamvm-term`'s `Eq` and `Ord` implement `=:=` and BEAM total term
//! ordering respectively, so the ordering BIFs (`<`, `>`, `=<`, `>=`) and
//! `=:=` delegate directly to `Term`'s `PartialOrd`/`PartialEq`.
//!
//! `==` requires a separate helper that checks numeric coercion; see
//! [`beam_eq`].
//!
//! ## Arithmetic vs total-order comparison
//!
//! OTP's ordering BIFs use arithmetic comparison (`erts_cmp` with
//! `exact == 0`), not the exact total term order. The difference is
//! observable only on numerically-equal integer/float pairs: `1 < 1.0`
//! is `false` because they compare equal arithmetically, whereas the
//! exact order (used by maps, `term_to_binary`, and sort keys) applies an
//! integer-before-float tie-break. DREAM routes these BIFs through
//! `Term::cmp_arith`.

use std::cmp::Ordering;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::OnceLock;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, NativeCall};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
    YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Returns `true` under BEAM's `==` operator (loose equality with numeric
/// coercion).
///
/// BEAM's `==` coerces integers and floats: `1 == 1.0` is `true`.
/// It also coerces `BigInt == Int` numerically: `BigInt(10) == Int(10)` is
/// `true` under `==`, even though `BigInt(10) =:= Int(10)` is `false`.
/// For all other type pairs it delegates to exact equality (`=:=`).
///
/// Delegates to [`Term::cmp_equiv_eq`], the canonical OTP `==` helper in
/// `dreamvm-term`. That helper does EXACT integer-vs-float comparison via
/// `compare_i64_to_float` / `compare_bigint_to_float` -- no `as f64`
/// precision loss. A prior hand-rolled version here used lossy `(*x as f64)`
/// for the `Int`/`Float` arm, which made
/// `9007199254740993 == 9007199254740992.0` return `true` (DREAM) where OTP
/// 28.3 returns `false`. Routing through `cmp_equiv_eq` keeps `erlang:==/2`,
/// `erlang:/=/2`, and the ETS `==` match-spec guard on a single OTP-exact
/// comparator.
///
/// OTP source: `erts/emulator/beam/utils.c`, `eq` -> `cmp_eq` -> `erts_cmp`,
/// which converts the float to a bignum (`double_to_big` / `big_comp`) for
/// the integer-vs-float cases rather than truncating the integer to a double.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn beam_eq(a: &Term, b: &Term) -> bool {
    a.cmp_equiv_eq(b)
}

/// Return the atom `true` or `false` as a `Term`, without an interner.
///
/// Uses OnceLock-cached atoms. The `Term::atom` constructor packs the atom
/// at index 0 (documented foot-gun; see `dreamvm-term` scope doc), which is
/// safe for BIF-internal exception reason atoms that are never indexed.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn bool_term(v: bool) -> Term {
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if v {
        let atom = TRUE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"true").expect("true is a valid ASCII atom")
            })
            .clone();
        Term::atom(atom)
    } else {
        let atom = FALSE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"false").expect("false is a valid ASCII atom")
            })
            .clone();
        Term::atom(atom)
    }
}

// ---------------------------------------------------------------------------
// erlang:==/2
// ---------------------------------------------------------------------------

/// `erlang:==/2` -- structural equality with numeric coercion.
///
/// `1 == 1.0` is `true`; `a == a` is `true` for all same-type equal values.
///
/// OTP source: `erl_bif_op.c` line 113 (`seq_2` calls `eq`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "==", arity = 2, cost = 1)]
pub fn bif_eq(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(beam_eq(&a, &b)))
}

// ---------------------------------------------------------------------------
// erlang:=:=/2
// ---------------------------------------------------------------------------

/// `erlang:=:=/2` -- exact equality, no type coercion.
///
/// `1 =:= 1.0` is `false`; `1 =:= 1` is `true`.
///
/// Delegates to `Term`'s `PartialEq`, which implements `=:=` semantics.
///
/// OTP source: `erl_bif_op.c` line 118 (`seqeq_2` calls `CMP_EQ`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "=:=", arity = 2, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_exact_eq(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a == b))
}

// ---------------------------------------------------------------------------
// erlang:/=/2
// ---------------------------------------------------------------------------

/// `erlang:/=/2` -- structural inequality (inverse of `==`).
///
/// `1 /= 1.0` is `false`; `1 /= 2` is `true`.
///
/// OTP source: `erl_bif_op.c` (snot_2, which calls `eq` and negates).
#[dreamvm_bif_macro::bif(module = "erlang", name = "/=", arity = 2, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_ne(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(!beam_eq(&a, &b)))
}

// ---------------------------------------------------------------------------
// erlang:=/=/2
// ---------------------------------------------------------------------------

/// `erlang:=/=/2` -- exact inequality (inverse of `=:=`).
///
/// `1 =/= 1.0` is `true`; `1 =/= 1` is `false`.
///
/// OTP source: `erl_bif_op.c` (sneqeq_2, which calls `CMP_EQ` and negates).
#[dreamvm_bif_macro::bif(module = "erlang", name = "=/=", arity = 2, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_exact_ne(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a != b))
}

// ---------------------------------------------------------------------------
// erlang:</2
// ---------------------------------------------------------------------------

/// `erlang:</2` -- less-than under arithmetic comparison (`exact == 0`).
///
/// `1 < 1.0` is `false` (numerically equal). OTP source: `erl_bif_op.c`
/// `slt_2` calls `CMP_LT` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "<", arity = 2, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_lt(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) == Ordering::Less))
}

// ---------------------------------------------------------------------------
// erlang:>/2
// ---------------------------------------------------------------------------

/// `erlang:>/2` -- greater-than under arithmetic comparison (`exact == 0`).
///
/// `1 > 1.0` is `false` (numerically equal). OTP source: `erl_bif_op.c`
/// `sgt_2` calls `CMP_GT` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = ">", arity = 2, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_gt(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) == Ordering::Greater))
}

// ---------------------------------------------------------------------------
// erlang:=</2
// ---------------------------------------------------------------------------

/// `erlang:=</2` -- less-than-or-equal under arithmetic comparison
/// (`exact == 0`).
///
/// `1 =< 1.0` and `1.0 =< 1` are both `true` (numerically equal). OTP
/// source: `erl_bif_op.c` `sle_2` calls `CMP_LE` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "=<", arity = 2, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_lte(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) != Ordering::Greater))
}

// ---------------------------------------------------------------------------
// erlang:>=/2
// ---------------------------------------------------------------------------

/// `erlang:>=/2` -- greater-than-or-equal under arithmetic comparison
/// (`exact == 0`).
///
/// `1 >= 1.0` is `true` (numerically equal). OTP source: `erl_bif_op.c`
/// `sge_2` calls `CMP_GE` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = ">=", arity = 2, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_gte(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) != Ordering::Less))
}

// Selected yielding comparison authority.

#[cfg(feature = "term-heap-kernel-migration")]
const COMPARISON_WORK_PER_SLICE: u32 = 64;

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum ComparisonOperator {
    EquivalentEq,
    ExactEq,
    EquivalentNe,
    ExactNe,
    Less,
    Greater,
    LessOrEqual,
    GreaterOrEqual,
    Maximum,
    Minimum,
    ExactOrder,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ComparisonTerminal {
    Boolean(bool),
    Root(YieldingRootId),
    Integer(i64),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ComparisonOperator {
    const fn purpose(self) -> YieldingSemanticPurpose {
        match self {
            Self::EquivalentEq | Self::EquivalentNe => YieldingSemanticPurpose::EquivalentEquality,
            Self::ExactEq | Self::ExactNe => YieldingSemanticPurpose::ExactEquality,
            Self::Less
            | Self::Greater
            | Self::LessOrEqual
            | Self::GreaterOrEqual
            | Self::Maximum
            | Self::Minimum => YieldingSemanticPurpose::ArithmeticOrder,
            Self::ExactOrder => YieldingSemanticPurpose::TotalOrder,
        }
    }

    fn terminal(
        self,
        result: YieldingSemanticResult,
        left: YieldingRootId,
        right: YieldingRootId,
    ) -> Option<ComparisonTerminal> {
        match (self, result) {
            (Self::EquivalentEq | Self::ExactEq, YieldingSemanticResult::Equality(equal)) => {
                Some(ComparisonTerminal::Boolean(equal))
            }
            (Self::EquivalentNe | Self::ExactNe, YieldingSemanticResult::Equality(equal)) => {
                Some(ComparisonTerminal::Boolean(!equal))
            }
            (Self::Less, YieldingSemanticResult::Ordering(order)) => {
                Some(ComparisonTerminal::Boolean(order == Ordering::Less))
            }
            (Self::Greater, YieldingSemanticResult::Ordering(order)) => {
                Some(ComparisonTerminal::Boolean(order == Ordering::Greater))
            }
            (Self::LessOrEqual, YieldingSemanticResult::Ordering(order)) => {
                Some(ComparisonTerminal::Boolean(order != Ordering::Greater))
            }
            (Self::GreaterOrEqual, YieldingSemanticResult::Ordering(order)) => {
                Some(ComparisonTerminal::Boolean(order != Ordering::Less))
            }
            (Self::Maximum, YieldingSemanticResult::Ordering(Ordering::Less))
            | (Self::Minimum, YieldingSemanticResult::Ordering(Ordering::Greater)) => {
                Some(ComparisonTerminal::Root(right))
            }
            (Self::Maximum | Self::Minimum, YieldingSemanticResult::Ordering(_)) => {
                Some(ComparisonTerminal::Root(left))
            }
            (Self::ExactOrder, YieldingSemanticResult::Ordering(order)) => {
                Some(ComparisonTerminal::Integer(match order {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                }))
            }
            _ => None,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ComparisonSeed(ComparisonOperator);

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for ComparisonSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Argument(1)]
            .get(index)
            .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [left, right] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(ComparisonContinuation {
            operator: self.0,
            left: *left,
            right: *right,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ComparisonContinuation {
    operator: ComparisonOperator,
    left: YieldingRootId,
    right: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for ComparisonContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match context.advance_semantic_pair(
            self.left,
            self.right,
            self.operator.purpose(),
            COMPARISON_WORK_PER_SLICE,
        )? {
            YieldingSemanticStep::Pending { reductions } => {
                Ok(YieldingBifStep::Yielded { reductions })
            }
            YieldingSemanticStep::Ready { result, reductions } => {
                let terminal = self
                    .operator
                    .terminal(result, self.left, self.right)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                match terminal {
                    ComparisonTerminal::Boolean(value) => {
                        context.return_term(&[], move |builder, roots| {
                            debug_assert!(roots.is_empty());
                            let value = builder.atom(erly_symbols::Atom::known(if value {
                                "true"
                            } else {
                                "false"
                            }))?;
                            builder.select_result(value)
                        })?;
                    }
                    ComparisonTerminal::Root(root) => context.return_root(root)?,
                    ComparisonTerminal::Integer(value) => {
                        context.return_term(&[], move |builder, roots| {
                            debug_assert!(roots.is_empty());
                            let value = builder.small(value)?;
                            builder.select_result(value)
                        })?;
                    }
                }
                Ok(YieldingBifStep::Complete { reductions })
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_comparison(operator: ComparisonOperator) -> YieldingBifStart {
    YieldingBifStart::new(ComparisonSeed(operator))
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn start_maximum() -> YieldingBifStart {
    start_comparison(ComparisonOperator::Maximum)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn start_minimum() -> YieldingBifStart {
    start_comparison(ComparisonOperator::Minimum)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn start_exact_order() -> YieldingBifStart {
    start_comparison(ComparisonOperator::ExactOrder)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "==",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_eq_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::EquivalentEq,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "=:=",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_exact_eq_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::ExactEq,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "/=",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_ne_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::EquivalentNe,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "=/=",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_exact_ne_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::ExactNe,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "<",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_lt_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(ComparisonOperator::Less))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = ">",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_gt_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::Greater,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "=<",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_lte_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::LessOrEqual,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = ">=",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_gte_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::GreaterOrEqual,
    ))
}
