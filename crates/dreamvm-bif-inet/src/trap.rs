//! The blocking-I/O BIF trapping helper (K1).
//!
//! A blocking socket BIF (`gen_tcp:accept/recv/send`, `ssl:*`) must not
//! `block_on` the single scheduler thread -- doing so wedges the entire VM (the
//! first scheduled Thousand-Island acceptor looping `gen_tcp:accept` at
//! `infinity` would freeze every other process forever). Instead it *traps*:
//! [`trap_io`] spawns a tokio task to drive the operation's future, wraps the
//! `JoinHandle` in a `Box<dyn Future>`, and returns `NativeOutcome::Trap(future)`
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
//! `NativeOutcome::Return(result)` is returned. This preserves the off-slot test
//! ergonomics without requiring tests to spin up a full scheduler.
//!
//! This is shared by both socket BIF crates: `dreamvm-bif-inet` (this crate)
//! and `dreamvm-bif-ssl` (which re-uses it through the
//! `dreamvm_bif_inet::trap_io` re-export), so the trapping convention is
//! implemented once.

use std::future::Future;
use std::pin::Pin;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery;
use dreamvm_term::Term;

/// Drive a blocking-I/O future as an async-BIF trap.
///
/// `fut` resolves to `Term` (the `{ok, _}` / `{error, _}` term the BIF
/// returns). On the normal in-scheduler path:
///
/// 1. Spawns `fut` as a tokio task (so the reactor drives the I/O work).
/// 2. Wraps the `JoinHandle` in a pinned `Box<dyn Future<Output =
///    Result<Term, Exception>>>` (a join error maps to `{error, closed}`).
/// 3. Returns `Ok(NativeOutcome::Trap(future))` so the interpreter installs the
///    future on `Process.pending_trap` and parks the caller. The scheduler's
///    `resume_completed_traps` polls the future with a noop waker on each
///    iteration; the handle is already-ready by then because tokio runs the
///    task between scheduler slots (Q1 from the trap design doc).
///
/// When no scheduler slot is active (`owning_pid_attribution()` returns
/// `None`), drives the future synchronously and returns
/// `Ok(NativeOutcome::Return(result))`. This path is only taken in unit tests or
/// off-slot HO-BIF re-entries; production execution always has a slot.
///
/// Requires a tokio runtime; without one returns `Err(badarg)`.
pub fn trap_io<F>(fut: F) -> Result<NativeOutcome, Exception>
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
        //
        // Trap-completion wake (the persistent-acceptor liveness fix): the
        // scheduler only re-polls `pending_trap` futures at the top of a
        // `run_one` slot. When the run queue drains with the only live work
        // parked `TrapWaiting` AND a `receive ... after T` timer is pending, the
        // scheduler parks in `park_until_next_timer` / `do_park_until_next_timer`
        // -- whose select (and `thread::sleep` fallback) waits on port-data and
        // socket-delivery notifies but NOT on trap completion. A trap that
        // resolves mid-park would then go unnoticed until the timer deadline
        // fires (multi-second `transport_accept`/`recv` timeouts), so a
        // persistent TLS acceptor whose handshake just failed never re-runs its
        // next `transport_accept` -- the listener goes deaf. Reuse the socket-
        // delivery wakeup seam (the same `socket_delivery_notify` those parks
        // already select on): fire the registry's fan-out waker the instant the
        // I/O future resolves, BEFORE the JoinHandle becomes ready, so every
        // parked scheduler wakes and its next `resume_completed_traps` poll sees
        // the now-ready handle. Captured on-slot (the registry is installed in
        // this slot); the handle is `Send + Sync` and shares the registry's
        // waker list, so a scheduler that installs its notify later is still
        // woken. An empty waker list (bare-unit / off-slot) is a no-op.
        let wake = socket_delivery::waker();
        let join_handle = handle.spawn(async move {
            let result = fut.await;
            wake.wake();
            result
        });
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
                        Ok(Term::tuple(vec![atom(b"error"), atom(b"closed")]))
                    }
                }
            });
        tracing::trace!(
            target: "dreamvm_resources::trap",
            "trap_io_armed",
        );
        Ok(NativeOutcome::Trap(trap_future))
    } else {
        // Off-slot (unit test / HO-BIF re-entry): drive synchronously.
        // This path never runs in production execution.
        Ok(NativeOutcome::Return(handle.block_on(fut)))
    }
}
