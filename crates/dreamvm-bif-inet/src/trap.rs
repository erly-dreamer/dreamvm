//! I/O-shaped adapters over the shared native trap machinery.
//!
//! Scheduling, cancellation, completion ordering, and resume ownership live in
//! [`dreamvm_resources::native_trap`]. This networking adapter owns the
//! operation-specific `{error, closed}` result used by sockets, files, and
//! ports, plus the detached-term conversion for I/O futures.

use std::future::Future;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{OffHeapTerm, Term};

type TrapResult = Result<Term, Exception>;

/// `{error, closed}` for an abandoned I/O producer.
fn closed_dead() -> TrapResult {
    let atom = |name: &[u8]| {
        Term::atom(erly_symbols::Atom::from_utf8(name).expect("static atom is valid UTF-8"))
    };
    Ok(Term::tuple(vec![atom(b"error"), atom(b"closed")]))
}

/// Drive an I/O future as a native trap.
///
/// A raw [`Term`] is scheduler-local, so the producer detaches it before
/// crossing into the shared completion slot and the resumed process
/// materializes it in its own arena.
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
pub fn trap_io_build<F, T, B>(future: F, build: B) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    dreamvm_resources::native_trap::trap_future_with(
        future,
        move |data| Ok(build(data)),
        closed_dead,
    )
}
