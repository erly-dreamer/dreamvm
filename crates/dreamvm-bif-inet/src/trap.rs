//! Host-valued I/O admission for selected inet operations.
//!
//! A worker owns plain host data. The destination process builds the BEAM
//! terminal through a [`ResumeRecipe`] after the result slot is filled and
//! the scheduler is woken. No process-local term crosses a worker boundary.

use std::future::Future;

use dreamvm_error::{ResumeRecipe, TrapFuture};
use dreamvm_resources::CancelToken;
use dreamvm_resources::native_trap::BlockingSubmitError;

pub use dreamvm_resources::native_trap::{
    SelectedTrapAdmission as InetTrapAdmission,
    SelectedTrapAdmissionError as InetTrapAdmissionError,
};

/// Admit asynchronous socket work with one destination-owned result recipe.
///
/// The off-slot branch returns its host result directly. The trap branch
/// retains only host data and a recipe factory until its process resumes.
///
/// # Errors
///
/// Returns `NoRuntime` if no Tokio runtime is current, or `Storage` if the
/// off-slot driver thread cannot be created.
pub fn trap_io<F, T, DeadHost, Build, Dead>(
    future: F,
    off_slot_dead: DeadHost,
    build: Build,
    dead: Dead,
) -> Result<InetTrapAdmission<T>, InetTrapAdmissionError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    DeadHost: FnOnce() -> T,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    dreamvm_resources::native_trap::trap_future_resume_host(future, off_slot_dead, build, dead)
}

/// Admit blocking host work after a yielding BIF has detached every input.
///
/// The caller owns the lexical collection and the final trap terminal. This
/// helper only submits the host operation to the bounded worker pool.
pub fn trap_blocking_build<OP, T, Build, Dead>(
    operation: OP,
    build: Build,
    dead: Dead,
) -> Result<TrapFuture, BlockingSubmitError>
where
    OP: FnOnce(CancelToken) -> T + Send + 'static,
    T: Send + 'static,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_resume_future_with(operation, build, dead)
}

/// Named form for operations whose host output needs a result recipe.
pub use trap_io as trap_io_build;
