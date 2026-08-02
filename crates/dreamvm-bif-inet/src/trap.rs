//! I/O-shaped adapters over the shared native trap machinery.
//!
//! Scheduling, cancellation, completion ordering, and resume ownership live in
//! [`dreamvm_resources::native_trap`]. This networking adapter owns the
//! operation-specific `{error, closed}` result used by sockets, files, and
//! ports, plus the detached-term conversion for I/O futures.

use std::future::Future;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::CancelToken;
use dreamvm_term::{OffHeapTerm, Term};

type TrapResult = Result<Term, Exception>;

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
pub fn trap_io<F>(future: F) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = Term> + Send + 'static,
{
    dreamvm_resources::native_trap::trap_future_with(
        async move { OffHeapTerm::detach(&future.await) },
        |term| Ok(term.into_term()),
        closed_dead,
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

/// Drive blocking host work while deferring BEAM term construction until
/// resume.
///
/// Scheduler-attributed calls use the shared bounded blocking pool and return
/// a trap. Off-slot native calls run synchronously. `op` receives a
/// cancellation token for operations that can check between bounded units of
/// work.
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
