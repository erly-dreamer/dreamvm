//! The blocking-I/O BIF trapping helper (K1).
//!
//! A blocking socket BIF (`gen_tcp:accept/recv/send`, `ssl:*`) must not
//! `block_on` the single scheduler thread -- doing so wedges the entire VM (the
//! first scheduled Thousand-Island acceptor looping `gen_tcp:accept` at
//! `infinity` would freeze every other process forever). Instead it *traps*:
//! [`trap_io`] spawns a tokio task to drive the operation's future, wraps the
//! `JoinHandle` in a `Box<dyn Future>`, and returns `BifReturn::Trap(future)`
//! so the interpreter installs it on `Process.pending_trap` and parks the
//! caller. The scheduler polls the per-process future and resumes the process
//! when it resolves.
//!
//! ## Why JoinHandle wrapping works (Q1 resolution)
//!
//! Raw tokio I/O futures need a real waker to make progress; polled with a
//! noop waker they return `Pending` indefinitely. `trap_io` avoids this by
//! spawning the actual I/O work as a tokio task (so the tokio reactor drives
//! it) and wrapping only the resulting `JoinHandle`. A `JoinHandle` completes
//! atomically when the spawned task finishes -- by the time the scheduler's
//! `resume_completed_traps` polls it, the handle is already-ready and the
//! noop-waker poll succeeds immediately.
//!
//! ## Off-slot path (unit tests)
//!
//! When `owning_pid_attribution()` returns `None` (no scheduler slot is
//! active), the future is driven synchronously via `block_on` and
//! `BifReturn::Term(result)` is returned. This preserves the off-slot test
//! ergonomics without requiring tests to spin up a full scheduler.
//!
//! This is shared by both socket BIF crates: `dreamvm-bif-inet` (this crate)
//! and `dreamvm-bif-ssl` (which re-uses it through the
//! `dreamvm_bif_inet::trap_io` re-export), so the trapping convention is
//! implemented once.

use std::future::Future;
use std::pin::Pin;

use dreamvm_error::{BifReturn, Exception};
use dreamvm_resources::async_bif;
use dreamvm_term::Term;

/// Drive a blocking-I/O future as an async-BIF trap.
///
/// `fut` resolves to `Term` (the `{ok, _}` / `{error, _}` term the BIF
/// returns). On the normal in-scheduler path:
///
/// 1. Spawns `fut` as a tokio task (so the reactor drives the I/O work).
/// 2. Wraps the `JoinHandle` in a pinned `Box<dyn Future<Output =
///    Result<Term, Exception>>>` (a join error maps to `{error, closed}`).
/// 3. Returns `Ok(BifReturn::Trap(future))` so the interpreter installs the
///    future on `Process.pending_trap` and parks the caller. The scheduler's
///    `resume_completed_traps` polls the future with a noop waker on each
///    iteration; the handle is already-ready by then because tokio runs the
///    task between scheduler slots (Q1 from the trap design doc).
///
/// When no scheduler slot is active (`owning_pid_attribution()` returns
/// `None`), drives the future synchronously and returns
/// `Ok(BifReturn::Term(result))`. This path is only taken in unit tests or
/// off-slot HO-BIF re-entries; production execution always has a slot.
///
/// Requires a tokio runtime; without one returns `Err(badarg)`.
pub fn trap_io<F>(fut: F) -> Result<BifReturn, Exception>
where
    F: Future<Output = Term> + Send + 'static,
{
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => {
            // No tokio runtime active. Cannot trap (nothing to drive the
            // future) and cannot block. Surface badarg, matching the v0.4
            // `no_runtime` stance.
            return Err(Exception::badarg_no_interner());
        }
    };

    if async_bif::owning_pid_attribution().is_some() {
        // In-scheduler slot: spawn the I/O work as a tokio task and wrap the
        // JoinHandle. The JoinHandle is already-ready by the time the
        // scheduler polls the trap future with a noop waker (Q1 closure).
        let join_handle = handle.spawn(fut);
        let trap_future: Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>> =
            Box::pin(async move {
                match join_handle.await {
                    Ok(result) => Ok(result),
                    Err(_join_err) => {
                        // Spawned task panicked or was cancelled. Resume the
                        // process with `{error, closed}` -- the same shape a
                        // real socket close yields, so user code on the
                        // `{error, _}` clause handles it without a special case.
                        let atom = |s: &[u8]| {
                            Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom"))
                        };
                        Ok(Term(dreamvm_term::Repr::Tuple(Box::new(vec![
                            atom(b"error"),
                            atom(b"closed"),
                        ]))))
                    }
                }
            });
        tracing::trace!(
            target: "dreamvm_resources::trap",
            "trap_io_armed",
        );
        Ok(BifReturn::Trap(trap_future))
    } else {
        // Off-slot (unit test / HO-BIF re-entry): drive synchronously.
        // This path never runs in production execution.
        Ok(BifReturn::Term(handle.block_on(fut)))
    }
}
