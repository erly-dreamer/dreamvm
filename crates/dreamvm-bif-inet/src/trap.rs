//! I/O-shaped adapters over the shared native trap machinery.
//!
//! Scheduling, cancellation, completion ordering, and resume ownership live in
//! [`dreamvm_resources::native_trap`]. This networking adapter owns the
//! operation-specific `{error, closed}` result used by sockets, files, and
//! ports, plus the detached-term conversion for I/O futures.

use std::future::Future;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::CancelToken;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, TermBuilder};

type TrapResult = Result<Term, Exception>;

#[doc(hidden)]
pub trait IntoTrapResult {
    /// Materialize the default-ABI result after its host DTO crosses the trap.
    fn into_trap_term(self) -> Term;
}

impl IntoTrapResult for Term {
    fn into_trap_term(self) -> Term {
        self
    }
}

/// `{error, closed}` for an abandoned I/O producer.
fn closed_dead() -> TrapResult {
    let atom = |name: &[u8]| {
        Term::atom(erly_symbols::Atom::from_utf8(name).expect("static atom is valid UTF-8"))
    };
    Ok(Term::tuple(vec![atom(b"error"), atom(b"closed")]))
}

/// Raise `system_limit` if a blocking worker ends without publishing a result.
///
/// Unlike socket I/O, a local host operation has no meaningful `{error,
/// closed}` result. Worker loss and admission failure are runtime resource
/// failures, so they share the same exception shape.
fn blocking_worker_dead() -> TrapResult {
    Err(Exception::system_limit())
}

/// Drive an I/O future as a native trap.
///
/// A raw [`Term`] is scheduler-local, so the producer detaches it before
/// crossing into the shared completion slot and the resumed process
/// materializes it in its own arena.
///
/// # Errors
///
/// Returns `error:badarg` when no Tokio runtime handle is current (there is
/// no runtime to drive the future on). Off a scheduler slot, if the
/// dedicated driver thread cannot be spawned, returns
/// [`Exception::system_limit`]. The future's own result cannot fail: this
/// adapter only detaches and re-attaches the completed [`Term`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn trap_io<F, T>(future: F) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: IntoTrapResult + Send + 'static,
{
    dreamvm_resources::native_trap::trap_future_with(
        async move {
            let term = future.await.into_trap_term();
            OffHeapTerm::detach(&term)
        },
        |term| Ok(term.into_term()),
        closed_dead,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
struct InetResumeRecipe<T, B> {
    data: T,
    build: B,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<T, B> ResumeRecipe for InetResumeRecipe<T, B>
where
    T: Send + 'static,
    B: Send
        + 'static
        + for<'build> FnOnce(T, &mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self { data, build } = *self;
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            build(data, builder)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum InetDeadRecipe {
    Closed,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for InetDeadRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match *self {
            Self::Closed => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let closed = builder.atom(erly_symbols::Atom::known("closed"))?;
                let result = builder.tuple(&[error, closed])?;
                builder.select_result(result)
            }),
            Self::SystemLimit => context.raise_term(Class::Error, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                builder.select_result(reason)
            }),
        }
    }
}

/// Drive selected I/O with plain host data and a destination-scoped builder.
///
/// `future` may retain only `Send + 'static` host data. `off_slot` preserves
/// the synchronous native-call path, while `build` runs only after the exact
/// destination process is reinstalled.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn trap_io<F, T, OffSlot, OffOutput, Build>(
    future: F,
    off_slot: OffSlot,
    build: Build,
) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    OffSlot: FnOnce(T) -> OffOutput,
    OffOutput: IntoTrapResult,
    Build: Send
        + 'static
        + for<'build> FnOnce(T, &mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    dreamvm_resources::native_trap::trap_future_resume_with(
        future,
        move |data| Ok(off_slot(data).into_trap_term()),
        closed_dead,
        move |data| Box::new(InetResumeRecipe { data, build }),
        || Box::new(InetDeadRecipe::Closed),
    )
}

/// Drive an I/O future while deferring BEAM term construction until resume.
///
/// # Errors
///
/// Returns `error:badarg` when no Tokio runtime handle is current (there is
/// no runtime to drive the future on). Off a scheduler slot, if the
/// dedicated driver thread cannot be spawned, returns
/// [`Exception::system_limit`]. `build` itself cannot fail: it returns a
/// bare [`Term`], not a `Result`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn trap_io_build<F, T, B>(future: F, build: B) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    dreamvm_resources::native_trap::trap_future_with_process_local_build(
        future,
        move |data| Ok(build(data)),
        closed_dead,
    )
}

/// Drive selected I/O and build its result only under the destination.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn trap_io_build<F, T, OffSlot, OffOutput, Build>(
    future: F,
    off_slot: OffSlot,
    build: Build,
) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    OffSlot: FnOnce(T) -> OffOutput,
    OffOutput: IntoTrapResult,
    Build: Send
        + 'static
        + for<'build> FnOnce(T, &mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    trap_io(future, off_slot, build)
}

/// Drive blocking host work while deferring BEAM term construction until
/// resume.
///
/// Scheduler-attributed calls use the shared bounded blocking pool and return
/// a trap. Off-slot native calls run synchronously. `op` receives a
/// cancellation token for operations that can check between bounded units of
/// work.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn trap_blocking_build<OP, T, B>(op: OP, build: B) -> Result<NativeOutcome, Exception>
where
    OP: FnOnce(CancelToken) -> T + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_with(
        op,
        move |data| Ok(build(data)),
        blocking_worker_dead,
    )
}

/// Drive selected blocking work with a destination-scoped result builder.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn trap_blocking_build<OP, T, OffSlot, OffOutput, Build>(
    op: OP,
    off_slot: OffSlot,
    build: Build,
) -> Result<NativeOutcome, Exception>
where
    OP: FnOnce(CancelToken) -> T + Send + 'static,
    T: Send + 'static,
    OffSlot: FnOnce(T) -> OffOutput,
    OffOutput: IntoTrapResult,
    Build: Send
        + 'static
        + for<'build> FnOnce(T, &mut TermBuilder<'build>) -> Result<(), RegionSetTermBuildRejection>,
{
    dreamvm_resources::native_trap::trap_blocking_resume_with(
        op,
        move |data| Ok(off_slot(data).into_trap_term()),
        move |data| Box::new(InetResumeRecipe { data, build }),
        || Box::new(InetDeadRecipe::SystemLimit),
    )
}
