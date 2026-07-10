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
use std::sync::{Arc, Mutex};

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
        // In-scheduler slot: spawn the I/O work as a tokio task and hand the
        // scheduler a trap future that resolves off an EXPLICIT result slot the
        // task fills in on completion.
        //
        // ## Why not `JoinHandle::await` (the eval-path stream wedge)
        //
        // The scheduler polls every `pending_trap` future once per slot with a
        // `noop` waker (`resume_completed_traps`). A tokio `JoinHandle` is NOT
        // safe to poll that way: a handle first polled while its task is still
        // running registers the noop waker and then latches `Poll::Pending`
        // FOREVER -- it never re-reports completion even once `is_finished()` is
        // true, because the noop waker it holds is never woken and a re-poll with
        // the same (`will_wake`-identical) noop waker does not force a re-read.
        // The old "the handle is already-ready by poll time" assumption only held
        // when the FIRST poll happened to land after the task finished; a
        // sustained one-directional socket stream reliably loses that race after
        // a few dozen frames (one recv + one send task get first-polled mid-flight
        // and strand), which is the `dream erl -eval/-run/-s` stream wedge
        // (escript dodged it only by a timing accident of its extra process
        // layer). See `docs/perf/runs/eval-path-wedge-fix-2026-07-10.md`.
        //
        // The slot decouples the completion signal from tokio's `JoinHandle`
        // waker machinery: the task writes its result and THEN fires the wake, so
        // any scheduler re-polling on that wake observes a filled slot. The store
        // happens-before the wake (same `Mutex`), so there is no lost result.
        //
        // ## Trap-completion wake (the persistent-acceptor liveness fix)
        //
        // The scheduler only re-polls `pending_trap` futures at the top of a
        // `run_one` slot. When the run queue drains with the only live work
        // parked `TrapWaiting` (and possibly a `receive ... after T` timer
        // pending), the scheduler parks in `park_for_io` / `park_until_next_timer`
        // / the boot driver's `park_idle` -- whose waits select on port-data and
        // socket-delivery notifies. Fire the registry's fan-out waker the instant
        // the I/O future resolves so every parked scheduler wakes and its next
        // `resume_completed_traps` poll sees the filled slot. Captured on-slot
        // (the registry is installed in this slot); the handle is `Send + Sync`
        // and shares the registry's waker list. An empty waker list (bare-unit /
        // off-slot) is a no-op; the `park_idle`/`park_for_io` interval is the
        // backstop.
        let wake = socket_delivery::waker();
        let result_slot: Arc<Mutex<Option<Term>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&result_slot);
        let join_handle = handle.spawn(async move {
            let result = fut.await;
            // Store BEFORE waking: a scheduler re-polling on the wake must see the
            // result. The store and the poll-side take share `result_slot`'s lock,
            // so the write is visible to the reader.
            *store.lock().expect("trap result slot poisoned") = Some(result);
            wake.wake();
        });
        let trap_future: Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>> =
            Box::pin(std::future::poll_fn(move |_cx| {
                if let Some(result) = result_slot
                    .lock()
                    .expect("trap result slot poisoned")
                    .take()
                {
                    return std::task::Poll::Ready(Ok(result));
                }
                // Task ended without filling the slot: it panicked or was aborted.
                // Resume with `{error, closed}` -- the same shape a real socket
                // close yields, so user code on the `{error, _}` clause handles it
                // without a special case (matches the old JoinError arm).
                if join_handle.is_finished() {
                    let atom = |s: &[u8]| {
                        Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom"))
                    };
                    return std::task::Poll::Ready(Ok(Term::tuple(vec![
                        atom(b"error"),
                        atom(b"closed"),
                    ])));
                }
                std::task::Poll::Pending
            }));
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

/// A blocking-I/O trap that SPLITS the async I/O from the result-term BUILD, so
/// the term is not consed on a tokio worker (task #47).
///
/// `io` performs only the async I/O and resolves to a plain data value (e.g. the
/// received `Vec<u8>`); it runs on a spawned tokio task exactly like [`trap_io`].
/// `build` maps that data into the `{ok, _}` / `{error, _}` term -- and it runs
/// in the OUTER future, which the scheduler polls in `resume_completed_traps`
/// with the resuming process's young `Region` installed as the current arena.
/// So a list-mode payload's charlist cons spine is built ON the resuming
/// process's GC-reclaimable heap instead of the off-slot `Box`-RAII (immortal)
/// form a worker-thread build leaves -- the fix for the unbounded list-mode recv
/// leak. Binary payloads are unaffected either way (`Arc`-boxed, freed on drop),
/// but routing them through the same seam keeps the recv path uniform.
///
/// The spawned task carries only the (already-owned) I/O data across the thread
/// hop, never a `Term`, so there is no cross-thread `Term` sharing to reason
/// about. The off-slot fallback (no scheduler slot) drives the I/O synchronously
/// and builds inline, matching [`trap_io`]'s test ergonomics.
pub fn trap_io_build<F, T, B>(io: F, build: B) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => return Err(Exception::badarg_no_interner()),
    };

    if async_bif::owning_pid_attribution().is_some() {
        // Spawn ONLY the I/O; fire the socket-delivery waker the instant it
        // resolves (the persistent-acceptor liveness seam, see `trap_io`).
        //
        // The data slot mirrors `trap_io`'s result slot: a tokio `JoinHandle`
        // first polled while its task is still running latches `Pending` under
        // the scheduler's noop-waker re-poll (the eval-path stream wedge --
        // `docs/perf/runs/eval-path-wedge-fix-2026-07-10.md`). Store the I/O
        // data BEFORE firing the wake and resolve off the slot, never off the
        // `JoinHandle`. The two functions must stay structurally in lock-step.
        let wake = socket_delivery::waker();
        let data_slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&data_slot);
        let join_handle = handle.spawn(async move {
            let data = io.await;
            // Store BEFORE waking: a scheduler re-polling on the wake must see
            // the data (the store and the poll-side take share the lock).
            *store.lock().expect("trap data slot poisoned") = Some(data);
            wake.wake();
        });
        // `poll_fn` wants `FnMut`; `build` is `FnOnce` and runs at most once
        // (the slot yields data exactly once), so carry it in an `Option`.
        let mut build = Some(build);
        let trap_future: Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>> =
            Box::pin(std::future::poll_fn(move |_cx| {
                if let Some(data) = data_slot.lock().expect("trap data slot poisoned").take() {
                    // `build` runs HERE -- on the scheduler thread, during the
                    // resume poll, with the process arena installed.
                    let build = build.take().expect("trap build consumed twice");
                    return std::task::Poll::Ready(Ok(build(data)));
                }
                // Task ended without filling the slot: panicked or aborted.
                // Same `{error, closed}` shape as `trap_io`'s JoinError arm.
                if join_handle.is_finished() {
                    let atom = |s: &[u8]| {
                        Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom"))
                    };
                    return std::task::Poll::Ready(Ok(Term::tuple(vec![
                        atom(b"error"),
                        atom(b"closed"),
                    ])));
                }
                std::task::Poll::Pending
            }));
        tracing::trace!(
            target: "dreamvm_resources::trap",
            "trap_io_build_armed",
        );
        Ok(NativeOutcome::Trap(trap_future))
    } else {
        // Off-slot (unit test / HO-BIF re-entry): drive + build synchronously.
        Ok(NativeOutcome::Return(build(handle.block_on(io))))
    }
}
