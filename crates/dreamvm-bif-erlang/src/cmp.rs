//! Comparison BIFs: `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`, `/=/2`, `=/=/2`.
//!
//! BEAM has two equality operators with different type coercion rules:
//!
//! - `=:=` (exact equality): same type AND same value; `1 =:= 1.0` is `false`.
//! - `==` (structural equality): numeric coercion; `1 == 1.0` is `true`.
//!
//! Equality decides inside the calling immutable borrow. Term order uses
//! the process-owned yielding semantic workspace.

use std::cmp::Ordering;

use dreamvm_bif_traits::{BifArgs, NativeCall, TermRef};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
    YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
};

// Selected yielding comparison authority.

const COMPARISON_WORK_PER_SLICE: u32 = 64;

#[derive(Clone, Copy)]
enum ComparisonOperator {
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

// Equality completes under the argument pair's immutable owner borrow.
fn equality<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    compare: for<'a> fn(
        TermRef<'a>,
        TermRef<'a>,
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection>,
    negate: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let equal = match args.with_term_ref_pair(0, 1, compare) {
        Ok(Ok(equal)) => equal,
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
                .expect("equality stack refusal leaves the exception terminal available");
        }
        _ => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
                .expect("invalid equality operands leave the exception terminal available");
        }
    };
    call.return_bool(args, equal != negate).unwrap_or_else(|_| {
        call.raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
            .expect("equality result refusal leaves the exception terminal available")
    })
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "==", arity = 2, cost = 1)]
pub fn bif_eq_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(
        call,
        args,
        |left, right| left.equivalent_equal(right),
        false,
    )
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "=:=", arity = 2, cost = 1)]
pub fn bif_exact_eq_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(call, args, |left, right| left.exact_equal(right), false)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "/=", arity = 2, cost = 1)]
pub fn bif_ne_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(call, args, |left, right| left.equivalent_equal(right), true)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "=/=", arity = 2, cost = 1)]
pub fn bif_exact_ne_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(call, args, |left, right| left.exact_equal(right), true)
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
