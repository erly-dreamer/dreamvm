//! Comparison BIFs: `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`, `/=/2`, `=/=/2`.
//!
//! BEAM has two equality operators with different type coercion rules:
//!
//! - `=:=` (exact equality): same type AND same value; `1 =:= 1.0` is `false`.
//! - `==` (structural equality): numeric coercion; `1 == 1.0` is `true`.
//!
//! Selected comparisons use the process-owned semantic workspace. It compares
//! complete BEAM graphs under exact equality, numeric-coercing equality, or
//! arithmetic term order and yields without detaching either argument.

use std::cmp::Ordering;

use dreamvm_bif_traits::{BifArgs, NativeCall, TermRef};
use dreamvm_term::LexicalTermClass;

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
    YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
};

// Selected yielding comparison authority.

const COMPARISON_WORK_PER_SLICE: u32 = 64;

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

enum ComparisonTerminal {
    Boolean(bool),
    Root(YieldingRootId),
    Integer(i64),
}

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

struct ComparisonSeed(ComparisonOperator);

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

struct ComparisonContinuation {
    operator: ComparisonOperator,
    left: YieldingRootId,
    right: YieldingRootId,
}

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

fn start_comparison(operator: ComparisonOperator) -> YieldingBifStart {
    YieldingBifStart::new(ComparisonSeed(operator))
}

pub(crate) fn start_maximum() -> YieldingBifStart {
    start_comparison(ComparisonOperator::Maximum)
}

pub(crate) fn start_minimum() -> YieldingBifStart {
    start_comparison(ComparisonOperator::Minimum)
}

pub(crate) fn start_exact_order() -> YieldingBifStart {
    start_comparison(ComparisonOperator::ExactOrder)
}

// A validated scalar pair completes one semantic step. Compound values use
// the rooted, reduction-bounded continuation, including shared-word inputs.
fn is_scalar(value: TermRef<'_>) -> bool {
    value.as_small().is_some()
        || matches!(
            value.class(),
            Ok(LexicalTermClass::Float | LexicalTermClass::Atom | LexicalTermClass::Nil)
        )
}

fn bounded_equality(args: BifArgs<'_>, operator: ComparisonOperator) -> Option<bool> {
    args.with_term_ref_pair(0, 1, |left, right| {
        if !is_scalar(left) || !is_scalar(right) {
            return Ok(None);
        }
        match operator {
            ComparisonOperator::EquivalentEq => left.equivalent_equal(right).map(Some),
            ComparisonOperator::ExactEq => left.exact_equal(right).map(Some),
            _ => Ok(None),
        }
    })
    .ok()?
    .ok()?
}

/// Compound exact equality that fits the term crate's work bound settles in
/// this call, as OTP's `eq` does: it charges no extra reduction and exits no
/// slot. `None` leaves the pair to the rooted continuation untouched.
fn bounded_compound_exact_equality(args: BifArgs<'_>) -> Option<bool> {
    args.with_term_ref_pair(0, 1, |left, right| {
        // A scalar pair was already decided above; a refused terminal for it
        // keeps the original single attempt and takes the rooted path.
        if is_scalar(left) && is_scalar(right) {
            return Ok(None);
        }
        left.exact_equal_bounded(right)
    })
    .ok()?
    .ok()?
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "==",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_eq_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(equal) = bounded_equality(args, ComparisonOperator::EquivalentEq) {
        call.charge_extra_reductions(1);
        return call
            .return_bool(args, equal)
            .expect("one bounded semantic pair installs its boolean");
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::EquivalentEq,
    ))
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "=:=",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_exact_eq_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(equal) = bounded_equality(args, ComparisonOperator::ExactEq) {
        call.charge_extra_reductions(1);
        return call
            .return_bool(args, equal)
            .expect("one bounded semantic pair installs its boolean");
    }
    if let Some(equal) = bounded_compound_exact_equality(args)
        && let Ok(outcome) = call.return_bool(args, equal)
    {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::ExactEq,
    ))
}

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
    if let Some(equal) = bounded_equality(_args, ComparisonOperator::EquivalentEq) {
        // A refused speculative terminal leaves this call's terminal and
        // original argument/pin cohorts unchanged. Keep the original rooted
        // comparison and its result-install failure policy in that case.
        if let Ok(outcome) = _call.return_bool(_args, !equal) {
            _call.charge_extra_reductions(1);
            return outcome;
        }
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::EquivalentNe,
    ))
}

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
    if let Some(equal) = bounded_equality(_args, ComparisonOperator::ExactEq) {
        // A refused speculative terminal leaves this call's terminal and
        // original argument/pin cohorts unchanged. Keep the original rooted
        // comparison and its result-install failure policy in that case.
        if let Ok(outcome) = _call.return_bool(_args, !equal) {
            _call.charge_extra_reductions(1);
            return outcome;
        }
    }
    if let Some(equal) = bounded_compound_exact_equality(_args)
        && let Ok(outcome) = _call.return_bool(_args, !equal)
    {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_comparison(
        ComparisonOperator::ExactNe,
    ))
}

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
