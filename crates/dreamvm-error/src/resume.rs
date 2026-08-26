//! Selected owned-completion recipe adapters.

use crate::{OwnedException, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_term::OwnedTerm;

enum OwnedCompletionRecipe {
    Return(OwnedTerm),
    Raise(OwnedException),
}

impl ResumeRecipe for OwnedCompletionRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match *self {
            Self::Return(value) => context.return_owned_term(value),
            Self::Raise(exception) => context.raise_owned_exception(exception),
        }
    }
}

/// Consume one process-independent term at the selected resume destination.
#[must_use]
pub fn return_owned(value: OwnedTerm) -> Box<dyn ResumeRecipe + Send> {
    Box::new(OwnedCompletionRecipe::Return(value))
}

/// Consume one process-independent exception at the selected resume destination.
#[must_use]
pub fn raise_owned(exception: OwnedException) -> Box<dyn ResumeRecipe + Send> {
    Box::new(OwnedCompletionRecipe::Raise(exception))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Class, ExceptionFlags, OwnedExceptionTermLayout, ResumeContextTerminal, ResumeDestination,
        ResumeFailureKind, StackTrace,
    };
    use dreamvm_term::{OwnedTerm, OwnedTermCohort, PreparedTermBuildPlan};

    #[derive(Default)]
    struct Destination {
        returns: usize,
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
            unreachable!("owned completion recipes do not build return terms")
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            unreachable!("owned completion recipes do not build exception terms")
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
            OwnedExceptionTermLayout::new(false, false, false, false, false, false).unwrap(),
            OwnedTermCohort::new(vec![OwnedTerm::portable_nil()]).unwrap(),
        )
        .unwrap()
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
}
