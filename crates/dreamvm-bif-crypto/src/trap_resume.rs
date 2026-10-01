//! Destination-scoped result helpers for selected crypto traps.

#[cfg(test)]
use dreamvm_error::ResumeRecipe;
use dreamvm_error::{
    Class, ExceptionFlags, OwnedException, OwnedExceptionTermLayout, ResumeContext,
    ResumeDisposition, ResumeFailure, ResumeFailureKind, StackTrace,
};
use dreamvm_term::{
    BuiltTerm, OwnedTerm, OwnedTermCohort, RegionSetTermBuildRejection, TermBuilder,
};
use erly_symbols::Atom;

pub(crate) fn raise_atom(
    context: &mut ResumeContext<'_>,
    atom: Atom,
) -> Result<ResumeDisposition, ResumeFailure> {
    let layout = OwnedExceptionTermLayout::new(false, false, false, false, false, false)
        .map_err(|_| build_failure())?;
    let terms =
        OwnedTermCohort::new(vec![OwnedTerm::portable_atom(atom)]).map_err(|_| build_failure())?;
    let exception = OwnedException::from_term_cohort(
        Class::Error,
        ExceptionFlags::generic_error(),
        StackTrace::empty(),
        false,
        layout,
        terms,
    )
    .map_err(|_| build_failure())?;
    context.raise_owned_exception(exception)
}

pub(crate) fn binary_list<'build>(
    builder: &mut TermBuilder<'build>,
    items: &[BuiltTerm<'build>],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for item in items.iter().rev().copied() {
        tail = builder.cons(item, tail)?;
    }
    Ok(tail)
}

fn build_failure() -> ResumeFailure {
    ResumeFailure::new(ResumeFailureKind::Build, false)
}

#[cfg(test)]
pub(crate) fn probe_recipe<R: ResumeRecipe>(
    recipe: R,
) -> (dreamvm_error::ResumeContextTerminal, usize, usize) {
    #[derive(Default)]
    struct Destination {
        returns: usize,
        raises: usize,
    }

    impl dreamvm_error::ResumeDestination for Destination {
        fn install_return_term(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.returns += 1;
            Ok(())
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: OwnedException,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            Ok(())
        }
    }

    let mut destination = Destination::default();
    let mut context = ResumeContext::new(&mut destination);
    let _disposition = Box::new(recipe)
        .resume(&mut context)
        .expect("recipe commits");
    let terminal = context.into_terminal();
    (terminal, destination.returns, destination.raises)
}
