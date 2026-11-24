//! `Pass` trait and `run_passes` runner.

use crate::erl_ast::Module;

use crate::erl_rewrite::error::RewriteError;

/// A single AST-rewrite pass: `Module -> Result<Module, RewriteError>`.
///
/// Passes are stateless transformations; they do not share state with
/// each other. The canonical composition primitive is [`run_passes`],
/// which threads a `Module` through a slice of passes in order.
///
/// Callers implementing custom passes (e.g. a mutation-testing fault
/// injector) implement this trait without forking the crate.
pub trait Pass {
    /// A short, stable name for the pass used in diagnostics and error
    /// messages.
    fn name(&self) -> &'static str;

    /// Run this pass over `module` and return the rewritten module.
    ///
    /// Returning `Err` aborts the pipeline; [`run_passes`] short-circuits
    /// on the first error.
    fn run(&self, module: Module) -> Result<Module, RewriteError>;
}

/// Thread `module` through each pass in `passes` in order.
///
/// Short-circuits on the first `Err`. Passes share no state.
///
/// ```rust
/// # use erly_syntax::erl_rewrite::{Pass, RewriteError, run_passes};
/// # use erly_syntax::erl_ast::Module;
/// struct Noop;
/// impl Pass for Noop {
///     fn name(&self) -> &'static str { "noop" }
///     fn run(&self, m: Module) -> Result<Module, RewriteError> { Ok(m) }
/// }
/// ```
pub fn run_passes(module: Module, passes: &[&dyn Pass]) -> Result<Module, RewriteError> {
    passes.iter().try_fold(module, |m, p| p.run(m))
}
