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

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, NativeCall};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
    YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
};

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
