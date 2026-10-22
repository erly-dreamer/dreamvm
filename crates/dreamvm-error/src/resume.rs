//! Selected destination-completion recipe adapters.

use crate::{Class, OwnedException, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_term::{BuiltTerm, DetachedTerm, OwnedTerm, RegionSetTermBuildRejection, TermBuilder};

struct ChargedRecipe {
    recipe: Box<dyn ResumeRecipe + Send>,
    reductions: u32,
}

impl ResumeRecipe for ChargedRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self { recipe, reductions } = *self;
        context.charge_reductions(reductions);
        recipe.resume(context)
    }
}

/// Carry completed asynchronous work to its exact destination process.
///
/// The charge belongs to the existing resume context, including failed or
/// unwinding publication. Polling the future never charges a scheduler thread.
#[inline]
#[must_use]
pub fn with_reductions(
    recipe: Box<dyn ResumeRecipe + Send>,
    reductions: u32,
) -> Box<dyn ResumeRecipe + Send> {
    if reductions == 0 {
        return recipe;
    }
    Box::new(ChargedRecipe { recipe, reductions })
}

struct ReturnedCharge<'charge, 'resume> {
    context: &'charge mut ResumeContext<'resume>,
    reductions: u32,
}

impl Drop for ReturnedCharge<'_, '_> {
    fn drop(&mut self) {
        if self.context.terminal == crate::ResumeContextTerminal::Returned {
            self.context.charge_reductions(self.reductions);
        }
    }
}

struct ReturnedChargedRecipe {
    recipe: Option<Box<dyn ResumeRecipe + Send>>,
    reductions: u32,
}

impl ResumeRecipe for ReturnedChargedRecipe {
    fn resume(
        mut self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let recipe = self.recipe.take().expect("one original recipe per attempt");
        let charge = ReturnedCharge {
            context,
            reductions: self.reductions,
        };
        match recipe.resume(&mut *charge.context) {
            Ok(ResumeDisposition {
                kind: crate::ResumeDispositionKind::Retry(recipe),
            }) => {
                // Keep the exact retry and the original unspent receipt in
                // this same allocation. No failed attempt pays for Return.
                self.recipe = Some(recipe);
                Ok(ResumeDisposition::retry(self))
            }
            outcome => outcome,
        }
    }
}

/// Carry an original operation's normal-return receipt through its recipe.
///
/// Only a committed return pays this receipt, including an unwind after
/// publication. Resource refusal retains the actual retry recipe and unspent
/// receipt; a raise or cancellation adds no normal-return charge. Attach this
/// adapter to the genuine operation, before a synthetic close can replace it.
/// Zero returns the original box without another allocation.
#[inline]
#[must_use]
pub fn with_return_reductions(
    recipe: Box<dyn ResumeRecipe + Send>,
    reductions: u32,
) -> Box<dyn ResumeRecipe + Send> {
    if reductions == 0 {
        return recipe;
    }
    Box::new(ReturnedChargedRecipe {
        recipe: Some(recipe),
        reductions,
    })
}

struct DestinationBuildRecipe<Build>(Build);

impl<Build> ResumeRecipe for DestinationBuildRecipe<Build>
where
    Build: Send
        + 'static
        + for<'build> FnOnce(&mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self(build) = *self;
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            build(builder)
        })
    }
}

struct DestinationRaiseRecipe<Build> {
    class: Class,
    build: Build,
}

impl<Build> ResumeRecipe for DestinationRaiseRecipe<Build>
where
    Build: Send
        + 'static
        + for<'build> FnOnce(&mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self { class, build } = *self;
        context.raise_term(class, |builder, roots| {
            debug_assert!(roots.is_empty());
            build(builder)
        })
    }
}

struct ReturnDetachedRecipe(DetachedTerm);
struct ReturnOwnedRecipe(OwnedTerm);
struct RaiseOwnedRecipe(OwnedException);

impl ResumeRecipe for ReturnDetachedRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_detached_term(self.0)
    }
}

impl ResumeRecipe for ReturnOwnedRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_owned_term(self.0)
    }
}

impl ResumeRecipe for RaiseOwnedRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.raise_owned_exception(self.0)
    }
}

/// Consume one move-only same-VM detached result at the selected destination.
#[must_use]
pub fn return_detached(value: DetachedTerm) -> Box<dyn ResumeRecipe + Send> {
    Box::new(ReturnDetachedRecipe(value))
}

/// Consume one process-independent term at the selected resume destination.
#[must_use]
pub fn return_owned(value: OwnedTerm) -> Box<dyn ResumeRecipe + Send> {
    Box::new(ReturnOwnedRecipe(value))
}

/// Consume one process-independent exception at the selected resume destination.
#[must_use]
pub fn raise_owned(exception: OwnedException) -> Box<dyn ResumeRecipe + Send> {
    Box::new(RaiseOwnedRecipe(exception))
}

/// Build and return one rootless term at the selected resume destination.
///
/// The callback and every DTO it captures are consumed once. Branded build
/// handles remain inside this invocation and cannot escape the destination
/// transaction.
#[must_use]
pub fn return_build<Build>(build: Build) -> Box<dyn ResumeRecipe + Send>
where
    Build: Send
        + 'static
        + for<'build> FnOnce(&mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    Box::new(DestinationBuildRecipe(build))
}

/// Build and raise one rootless reason at the selected resume destination.
///
/// The callback and every DTO it captures are consumed once. Branded build
/// handles remain inside this invocation and cannot escape the destination
/// transaction.
#[must_use]
pub fn raise_build<Build>(class: Class, build: Build) -> Box<dyn ResumeRecipe + Send>
where
    Build: Send
        + 'static
        + for<'build> FnOnce(&mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    Box::new(DestinationRaiseRecipe { class, build })
}

/// Build and return one fixed-arity tuple at the selected destination.
///
/// The callback produces fields branded by this invocation. This adapter
/// consumes those fields immediately to select the tuple result.
#[must_use]
pub fn return_tuple<const N: usize, Build>(build: Build) -> Box<dyn ResumeRecipe + Send>
where
    Build: Send
        + 'static
        + for<'build> FnOnce(
            &mut TermBuilder<'build>,
        ) -> Result<[BuiltTerm<'build>; N], RegionSetTermBuildRejection>,
{
    return_build(move |builder| {
        let fields = build(builder)?;
        let tuple = builder.tuple(&fields)?;
        builder.select_result(tuple)
    })
}

/// Build and return one proper list from a homogeneous DTO sequence.
///
/// `build_element` consumes each DTO at the destination. The input sequence
/// stays flat and host-owned; this helper does not introduce a recursive term
/// description or another root authority.
#[must_use]
pub fn return_list<T, Build>(
    values: Vec<T>,
    mut build_element: Build,
) -> Box<dyn ResumeRecipe + Send>
where
    T: Send + 'static,
    Build: Send
        + 'static
        + for<'build> FnMut(
            T,
            &mut TermBuilder<'build>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>,
{
    return_build(move |builder| {
        let mut tail = builder.nil()?;
        for value in values.into_iter().rev() {
            let head = build_element(value, builder)?;
            tail = builder.cons(head, tail)?;
        }
        builder.select_result(tail)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Class, ExceptionFlags, OwnedExceptionTermLayout, ResumeContextTerminal, ResumeDestination,
        ResumeFailureKind, StackTrace,
    };
    use dreamvm_term::{OwnedTerm, OwnedTermCohort, PreparedTermBuildPlan};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn owned_return_recipe_allocates_only_its_source() {
        let recipe = return_owned(OwnedTerm::portable_nil());
        let recipe_bytes = std::mem::size_of_val(&*recipe);
        let source_bytes = std::mem::size_of::<OwnedTerm>();
        assert_eq!(recipe_bytes, source_bytes);
    }

    #[derive(Default)]
    struct Destination {
        returns: usize,
        builds: usize,
        raises: usize,
        reject: bool,
    }

    impl ResumeDestination for Destination {
        fn install_return_owned_term(&mut self, _value: OwnedTerm) -> Result<(), ResumeFailure> {
            self.returns += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_return_term(
            &mut self,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.builds += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: OwnedException,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }
    }

    fn exception() -> OwnedException {
        OwnedException::from_term_cohort(
            Class::Error,
            ExceptionFlags::new(),
            StackTrace::empty(),
            false,
            OwnedExceptionTermLayout::default(),
            OwnedTermCohort::new(vec![OwnedTerm::portable_nil()]).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn completed_work_charge_survives_refusal_and_is_consumed_once() {
        let mut destination = Destination {
            reject: true,
            ..Destination::default()
        };
        let mut context = ResumeContext::new(&mut destination);
        let recipe = with_reductions(
            with_reductions(return_owned(OwnedTerm::portable_nil()), u32::MAX),
            17,
        );
        assert!(recipe.resume(&mut context).is_err());
        assert_eq!(context.take_reductions(), u32::MAX);
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);

        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let recipe = with_reductions(return_build(|_| panic!("resume invariant")), 23);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recipe.resume(&mut context)
            }))
            .is_err()
        );
        assert_eq!(context.take_reductions(), 23);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
    }

    #[test]
    fn return_and_raise_adapters_commit_the_exact_owned_terminal() {
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let disposition = return_owned(OwnedTerm::portable_small(17).unwrap())
            .resume(&mut context)
            .unwrap();
        assert!(disposition.returned());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.returns, 1);

        let mut context = ResumeContext::new(&mut destination);
        let disposition = raise_owned(exception()).resume(&mut context).unwrap();
        assert!(disposition.raised());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.raises, 1);

        let mut context = ResumeContext::new(&mut destination);
        let disposition = raise_build(Class::Error, |builder| {
            let badarg = builder.atom(erly_symbols::Atom::known("badarg"))?;
            builder.select_result(badarg)
        })
        .resume(&mut context)
        .unwrap();
        assert!(disposition.raised());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.raises, 2);
    }

    #[test]
    fn rejected_destination_executes_and_retires_each_recipe_once() {
        let mut destination = Destination {
            reject: true,
            ..Destination::default()
        };
        let mut context = ResumeContext::new(&mut destination);
        let failure = match return_owned(OwnedTerm::portable_nil()).resume(&mut context) {
            Ok(_) => panic!("rejected owned return unexpectedly committed"),
            Err(failure) => failure,
        };
        assert_eq!(failure.kind(), ResumeFailureKind::Install);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
        assert_eq!(destination.returns, 1);

        let mut context = ResumeContext::new(&mut destination);
        let failure = match raise_owned(exception()).resume(&mut context) {
            Ok(_) => panic!("rejected owned exception unexpectedly committed"),
            Err(failure) => failure,
        };
        assert_eq!(failure.kind(), ResumeFailureKind::Install);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
        assert_eq!(destination.raises, 1);
    }

    #[test]
    fn build_tuple_and_list_adapters_commit_one_destination_plan() {
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let disposition = return_tuple::<2, _>(|builder| {
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            let value = builder.small(17)?;
            Ok([ok, value])
        })
        .resume(&mut context)
        .unwrap();
        assert!(disposition.returned());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.builds, 1);

        let visit_order = Arc::new(Mutex::new(Vec::new()));
        let visit_witness = Arc::clone(&visit_order);
        let mut context = ResumeContext::new(&mut destination);
        let disposition = return_list(vec![1_i64, 2, 3], move |value, builder| {
            visit_witness.lock().unwrap().push(value);
            builder.small(value)
        })
        .resume(&mut context)
        .unwrap();
        assert!(disposition.returned());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(*visit_order.lock().unwrap(), vec![3, 2, 1]);
        assert_eq!(destination.builds, 2);
    }

    #[test]
    fn build_failure_latches_without_calling_the_destination() {
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let failure = match return_tuple::<2, _>(|_| Err(RegionSetTermBuildRejection::Allocation))
            .resume(&mut context)
        {
            Ok(_) => panic!("rejected tuple build unexpectedly committed"),
            Err(failure) => failure,
        };
        assert_eq!(failure.kind(), ResumeFailureKind::Build);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
        assert_eq!(destination.builds, 0);
    }

    struct DropWitness(Arc<AtomicUsize>);

    impl Drop for DropWitness {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn rejected_build_recipe_executes_and_retires_its_dto_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let executions = Arc::new(AtomicUsize::new(0));
        let witness = DropWitness(Arc::clone(&drops));
        let execution_witness = Arc::clone(&executions);
        let mut destination = Destination {
            reject: true,
            ..Destination::default()
        };
        let mut context = ResumeContext::new(&mut destination);
        let failure = match return_build(move |builder| {
            execution_witness.fetch_add(1, Ordering::SeqCst);
            let _witness = witness;
            let value = builder.nil()?;
            builder.select_result(value)
        })
        .resume(&mut context)
        {
            Ok(_) => panic!("rejected destination unexpectedly committed"),
            Err(failure) => failure,
        };
        assert_eq!(failure.kind(), ResumeFailureKind::Install);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
        assert_eq!(destination.builds, 1);
        assert_eq!(executions.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn with_reductions_zero_returns_original_recipe_box_without_wrapping() {
        let original: Box<dyn ResumeRecipe + Send> = return_owned(OwnedTerm::portable_nil());
        let before = (&*original as *const dyn ResumeRecipe) as *const ();
        let after_box = with_reductions(original, 0);
        let after = (&*after_box as *const dyn ResumeRecipe) as *const ();
        assert_eq!(before, after);
    }

    #[test]
    fn with_reductions_mixed_zero_and_nonzero_saturates_and_preserves_charge_before_refusal() {
        let mut destination = Destination {
            reject: true,
            ..Destination::default()
        };
        let mut context = ResumeContext::new(&mut destination);
        let recipe = with_reductions(
            with_reductions(
                with_reductions(return_owned(OwnedTerm::portable_nil()), 0),
                u32::MAX,
            ),
            17,
        );
        assert!(recipe.resume(&mut context).is_err());
        assert_eq!(context.take_reductions(), u32::MAX);
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
    }

    struct RetryingReturn {
        attempts: Arc<AtomicUsize>,
        _source: DropWitness,
    }

    impl ResumeRecipe for RetryingReturn {
        fn resume(
            self: Box<Self>,
            context: &mut ResumeContext<'_>,
        ) -> Result<ResumeDisposition, ResumeFailure> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            context.return_term_or_retry(self, |builder, roots| {
                assert!(roots.is_empty());
                let value = builder.nil()?;
                builder.select_result(value)
            })
        }
    }

    struct RetryingClosed;

    impl ResumeRecipe for RetryingClosed {
        fn resume(
            self: Box<Self>,
            context: &mut ResumeContext<'_>,
        ) -> Result<ResumeDisposition, ResumeFailure> {
            context.return_term_or_retry(self, |builder, roots| {
                assert!(roots.is_empty());
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let closed = builder.atom(erly_symbols::Atom::known("closed"))?;
                let value = builder.tuple(&[error, closed])?;
                builder.select_result(value)
            })
        }
    }

    #[test]
    fn return_receipt_retries_original_recipe_without_spending_or_reallocating() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let mut recipe = with_return_reductions(
            Box::new(RetryingReturn {
                attempts: Arc::clone(&attempts),
                _source: DropWitness(Arc::clone(&drops)),
            }),
            23,
        );
        let allocation = (&*recipe as *const dyn ResumeRecipe) as *const ();
        let mut destination = Destination {
            reject: true,
            ..Destination::default()
        };
        for _ in 0..2 {
            let mut context = ResumeContext::new(&mut destination);
            let retry = recipe.resume(&mut context).unwrap();
            assert!(retry.retrying());
            assert_eq!(context.take_reductions(), 0);
            assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
            recipe = retry.into_retry().unwrap();
            assert_eq!(
                (&*recipe as *const dyn ResumeRecipe) as *const (),
                allocation
            );
            assert_eq!(drops.load(Ordering::SeqCst), 0);
        }
        destination.reject = false;
        let mut context = ResumeContext::new(&mut destination);
        assert!(recipe.resume(&mut context).unwrap().returned());
        assert_eq!(context.take_reductions(), 23);
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancelled_original_receipt_cannot_transfer_to_synthetic_close_retry() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let original = with_return_reductions(
            Box::new(RetryingReturn {
                attempts: Arc::clone(&attempts),
                _source: DropWitness(Arc::clone(&drops)),
            }),
            23,
        );
        let mut destination = Destination {
            reject: true,
            ..Destination::default()
        };
        let mut context = ResumeContext::new(&mut destination);
        let original_retry = original.resume(&mut context).unwrap().into_retry().unwrap();
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
        drop(original_retry);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        let mut context = ResumeContext::new(&mut destination);
        let synthetic_retry = Box::new(RetryingClosed)
            .resume(&mut context)
            .unwrap()
            .into_retry()
            .unwrap();
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
        destination.reject = false;
        let mut context = ResumeContext::new(&mut destination);
        assert!(synthetic_retry.resume(&mut context).unwrap().returned());
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    struct PanicAfterReturn;

    impl ResumeRecipe for PanicAfterReturn {
        fn resume(
            self: Box<Self>,
            context: &mut ResumeContext<'_>,
        ) -> Result<ResumeDisposition, ResumeFailure> {
            let _returned = context.return_owned_term(OwnedTerm::portable_nil())?;
            panic!("after publication")
        }
    }

    #[test]
    fn return_receipt_uses_committed_latch_during_unwind_and_excludes_raise() {
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let raised = with_return_reductions(raise_owned(exception()), 23);
        assert!(raised.resume(&mut context).unwrap().raised());
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        let mut context = ResumeContext::new(&mut destination);
        let failed = with_return_reductions(return_build(|_| panic!("before publication")), 23);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                failed.resume(&mut context)
            }))
            .is_err()
        );
        assert_eq!(context.take_reductions(), 0);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
        let mut context = ResumeContext::new(&mut destination);
        let returned = with_return_reductions(Box::new(PanicAfterReturn), 23);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                returned.resume(&mut context)
            }))
            .is_err()
        );
        assert_eq!(context.take_reductions(), 23);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
    }

    #[test]
    fn return_receipt_zero_preserves_box_and_combines_with_completed_work() {
        let recipe = return_owned(OwnedTerm::portable_nil());
        let allocation = (&*recipe as *const dyn ResumeRecipe) as *const ();
        let recipe = with_return_reductions(recipe, 0);
        assert_eq!(
            (&*recipe as *const dyn ResumeRecipe) as *const (),
            allocation
        );
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        assert!(
            with_return_reductions(with_reductions(recipe, u32::MAX), 23)
                .resume(&mut context)
                .unwrap()
                .returned()
        );
        assert_eq!(context.take_reductions(), u32::MAX);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
    }
}
