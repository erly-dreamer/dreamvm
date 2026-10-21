//! Destination-scoped result helpers for selected crypto traps.

use dreamvm_bif_traits::ExceptionSpec;
use dreamvm_error::ResumeRecipe;
use dreamvm_error::{
    Class, ExceptionFlags, OwnedException, OwnedExceptionTermLayout, ResumeContext,
    ResumeDisposition, ResumeFailure, ResumeFailureKind, StackTrace,
};
use dreamvm_term::{
    BuiltTerm, OwnedBinaryBytes, OwnedTerm, OwnedTermCohort, RegionSetTermBuildRejection,
    TermBuilder,
};
use erly_symbols::Atom;

pub(crate) fn raise_atom(
    context: &mut ResumeContext<'_>,
    atom: Atom,
) -> Result<ResumeDisposition, ResumeFailure> {
    let layout = OwnedExceptionTermLayout::default();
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

fn charlist<'build>(
    builder: &mut TermBuilder<'build>,
    text: &'static str,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for byte in text.bytes().rev() {
        let byte = builder.small(i64::from(byte))?;
        list = builder.cons(byte, list)?;
    }
    Ok(list)
}

pub(crate) fn raise_exception_spec_on_resume(
    context: &mut ResumeContext<'_>,
    spec: ExceptionSpec,
) -> Result<ResumeDisposition, ResumeFailure> {
    match spec {
        ExceptionSpec::Badarg => raise_atom(context, Atom::known("badarg")),
        ExceptionSpec::SystemLimit => raise_atom(context, Atom::known("system_limit")),
        ExceptionSpec::RustPanic => raise_atom(context, Atom::known("rust_panic")),
        ExceptionSpec::ErrorName(name) => raise_atom(context, Atom::known(name)),
        ExceptionSpec::CryptoNifError {
            file,
            kind,
            line,
            argument,
            message,
        } => context.raise_term(Class::Error, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let kind = builder.atom(Atom::known(kind))?;
            let file = charlist(builder, file)?;
            let line = builder.small(line)?;
            let argument = builder.small(argument)?;
            let details = builder.ordered_atom_map(&[
                (Atom::known("c_file_line_num"), line),
                (Atom::known("c_file_name"), file),
                (Atom::known("c_function_arg_num"), argument),
            ])?;
            let message = charlist(builder, message)?;
            let reason = builder.tuple(&[kind, details, message])?;
            builder.select_result(reason)
        }),
        _ => raise_atom(context, Atom::known("error")),
    }
}

pub(crate) struct CryptoWorkerResumeRecipe<T, B> {
    result: Result<T, ExceptionSpec>,
    build: B,
}

impl<
    T: Send + 'static,
    B: (for<'build> FnOnce(
            &mut TermBuilder<'build>,
            T,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>)
        + Send
        + 'static,
> ResumeRecipe for CryptoWorkerResumeRecipe<T, B>
{
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.result {
            Ok(value) => {
                let build = self.build;
                context.return_term(|builder, roots| {
                    debug_assert!(roots.is_empty());
                    let term = build(builder, value)?;
                    builder.select_result(term)
                })
            }
            Err(spec) => raise_exception_spec_on_resume(context, spec),
        }
    }
}

pub(crate) fn binary_worker_resume_recipe(
    result: Result<Vec<u8>, ExceptionSpec>,
) -> Box<dyn ResumeRecipe + Send> {
    custom_worker_resume_recipe(result, |builder, bytes| {
        builder.binary(OwnedBinaryBytes::from_vec(bytes))
    })
}

pub(crate) fn custom_worker_resume_recipe<T: Send + 'static, B>(
    result: Result<T, ExceptionSpec>,
    build: B,
) -> Box<dyn ResumeRecipe + Send>
where
    B: (for<'build> FnOnce(
            &mut TermBuilder<'build>,
            T,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>)
        + Send
        + 'static,
{
    Box::new(CryptoWorkerResumeRecipe { result, build })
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
pub(crate) fn probe_recipe(
    recipe: Box<dyn ResumeRecipe + Send>,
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
    let _disposition = recipe.resume(&mut context).expect("recipe commits");
    let terminal = context.into_terminal();
    (terminal, destination.returns, destination.raises)
}
