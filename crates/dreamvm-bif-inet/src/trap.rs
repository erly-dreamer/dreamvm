//! The blocking-I/O BIF trapping helpers (K1) -- the ONE home for the
//! trap-completion slot+wake discipline shared across the socket / file / pg
//! BIF crates.
//!
//! A blocking BIF (`gen_tcp:accept/recv/send`, `ssl:*`, `prim_file:*`, `pg:*`)
//! must not `block_on` the scheduler thread -- doing so wedges the entire VM
//! (the first scheduled Thousand-Island acceptor looping `gen_tcp:accept` at
//! `infinity` would freeze every other process forever). Instead it *traps*:
//! the BIF spawns the work on the tokio runtime and returns
//! `NativeOutcome::Trap(future)`, so the interpreter installs the future on
//! `Process.pending_trap` and parks the caller. The scheduler polls the
//! per-process future in `resume_completed_traps` and resumes the process when
//! it resolves.
//!
//! ## The store-before-wake slot (why every producer routes through here)
//!
//! `resume_completed_traps` polls each `pending_trap` future once per slot with
//! a `noop` waker, and re-polls only when something wakes the scheduler out of
//! its idle park (`park_for_io` selects on `socket_delivery_notify`, among
//! others, whenever a trap is in flight). Two invariants make a trap resolve
//! promptly and safely, and BOTH live here, once:
//!
//! 1. **Fire a completion wake.** The spawned task fires the socket-delivery
//!    fan-out waker the instant its work resolves, so an idle-parked scheduler
//!    wakes and re-polls within one loop trip instead of waiting out the park
//!    backstop (`park_for_io(10)` = up to 10 ms of latency; the boot-eval
//!    driver's `park_idle(1)` retry loop is ~1 ms). The socket path always did
//!    this; before the consolidation the file/pg producers fired nothing, so
//!    their completions waited out the backstop -- a latency gap, closed here.
//!
//! 2. **Store the result BEFORE firing the wake, and resolve off the store.**
//!    The task writes its result into an `Arc<Mutex<Option<_>>>` slot and THEN
//!    fires the wake; the trap future is a `poll_fn` that resolves off the slot,
//!    never off the tokio `JoinHandle`. Because the store happens-before the
//!    wake (same `Mutex`), any scheduler re-polling on that wake observes a
//!    filled slot. (This also side-steps any `JoinHandle` re-poll subtleties:
//!    the completion signal is decoupled from tokio's waker machinery
//!    entirely.) A task that ends without filling the slot -- panic / abort --
//!    resolves via `dead` (`{error, closed}` for I/O, `badarg` for pg RPC),
//!    matching the old `JoinError` arm.
//!
//! Consolidating both invariants into [`finish_slot_trap`] +
//! [`store_and_wake`] dissolves the lock-step that the socket [`trap_io`] and
//! [`trap_io_build`] pair used to carry independently (a prior lane once
//! reintroduced the pre-fix shape into one of them because they were separate
//! copies). Every trap producer -- socket recv/send/accept/connect, `prim_file`
//! sync/pread/pwrite/sendfile/copy, and `pg` RPC -- now shares this one seam.
//!
//! ## Off-slot path (unit tests)
//!
//! When `owning_pid_attribution()` returns `None` (no scheduler slot active),
//! the future is driven synchronously via `block_on` and
//! `NativeOutcome::Return`/`Err` is returned. This preserves off-slot test
//! ergonomics without spinning up a scheduler. `prim_file`'s cancellable path
//! keeps its own runtime-flavour gate + inline fallback (see
//! `dreamvm-bif-file`); it calls [`trap_blocking_slot`] only on the offload arm.
//!
//! This module is shared by the socket BIF crates (`dreamvm-bif-inet` here,
//! `dreamvm-bif-ssl` via the re-exports), `dreamvm-bif-file`, and
//! `dreamvm-bif-pg`, so the trapping convention is implemented once.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::CancelOnDrop;
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery::{self, SocketDeliveryWaker};
use dreamvm_term::{OffHeapTerm, Term};

/// The type every trap future resolves to.
type TrapResult = Result<Term, Exception>;

/// A boxed, pinned trap future the interpreter installs on `pending_trap`.
type TrapFuture = Pin<Box<dyn Future<Output = TrapResult> + Send + 'static>>;

/// `{error, closed}` -- the shape a closed fd / abandoned trap task yields, so
/// user code matching `{error, _}` handles a died trap without a special case.
///
/// Content-addressed atoms (no interner), so the term is heap-independent and
/// safe to hand to the resuming process. The canonical `dead` for every I/O
/// trap producer (socket / file); `pg` supplies its own `badarg` dead.
pub fn closed_dead() -> TrapResult {
    let atom = |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom"));
    Ok(Term::tuple(vec![atom(b"error"), atom(b"closed")]))
}

/// Store `data` in `slot`, THEN fire the completion wake. The store
/// happens-before the wake (they share the slot's lock), so a scheduler
/// re-polling on the wake sees the filled slot. This ordering is the anti-latch
/// invariant; it lives here, once, for every trap producer.
fn store_and_wake<T>(slot: &Arc<Mutex<Option<T>>>, wake: &SocketDeliveryWaker, data: T) {
    *slot.lock().expect("trap slot poisoned") = Some(data);
    wake.wake();
}

/// The outcome of one trap poll: a filled slot, a genuinely dead producer, or
/// still-in-flight. Factored out of the poll_fn so the intra-poll race between
/// the slot read and the producer-finished check is unit-testable ([`poll_slot`]).
enum SlotPoll<T> {
    Ready(T),
    Dead,
    Pending,
}

/// Decide a trap poll off the slot and the producer's finished-ness.
///
/// The subtlety is the RE-CHECK on the finished branch. The producer stores its
/// result into `slot` and releases the lock BEFORE it returns (see
/// [`store_and_wake`]), so `is_finished() == true` happens-after that store. If
/// the first `slot` read missed (the store landed in the window between it and
/// the `is_finished` call within this same poll), the re-check under the same
/// lock is guaranteed to observe the stored result. Without the re-check that
/// intra-poll window resolves a completed producer via the dead arm and DISCARDS
/// its real result -- a spurious `{error, closed}` that only surfaces under the
/// scheduling contention that can wedge the poll thread between the two checks.
/// The dead arm therefore fires only for a producer that finished WITHOUT ever
/// filling the slot (a genuine panic / abort).
fn poll_slot<T>(slot: &Mutex<Option<T>>, is_finished: impl Fn() -> bool) -> SlotPoll<T> {
    if let Some(data) = slot.lock().expect("trap slot poisoned").take() {
        return SlotPoll::Ready(data);
    }
    if is_finished() {
        if let Some(data) = slot.lock().expect("trap slot poisoned").take() {
            return SlotPoll::Ready(data);
        }
        return SlotPoll::Dead;
    }
    SlotPoll::Pending
}

/// Build the trap future that resolves off `slot` (the anti-latch core).
///
/// `build` maps the slot payload into the resume term and runs HERE -- inside
/// the poll_fn, on the scheduler thread during `resume_completed_traps`, with
/// the resuming process's young `Region` installed as the current arena. So a
/// list-mode payload's cons spine is built GC-reclaimable in-slot rather than
/// off-slot immortal (`#47`). `guard`, if present, is captured by move and
/// dropped when the future drops (a scheduler kill drops `pending_trap`),
/// cancelling the `CancelToken` -- the `prim_file` cancel-on-drop lifecycle,
/// preserved for the dirty-CPU checkpointing closures.
fn finish_slot_trap<T, B>(
    slot: Arc<Mutex<Option<T>>>,
    join_handle: tokio::task::JoinHandle<()>,
    guard: Option<CancelOnDrop>,
    build: B,
    dead: fn() -> TrapResult,
) -> NativeOutcome
where
    T: Send + 'static,
    B: FnOnce(T) -> TrapResult + Send + 'static,
{
    // `build` runs at most once (the slot yields exactly once); carry it in an
    // `Option` so the `FnMut` poll_fn can consume it.
    let mut build = Some(build);
    let trap: TrapFuture = Box::pin(std::future::poll_fn(move |_cx| {
        // Reference `guard` so the `move` closure captures it by value; it then
        // lives for the future's whole life and drops (cancelling the token)
        // when the future drops -- including in a never-polled initial state.
        // This mirrors the pre-consolidation `let _guard = guard;` an async
        // block held across the await point.
        let _keep_guard = &guard;
        match poll_slot(&slot, || join_handle.is_finished()) {
            SlotPoll::Ready(data) => {
                let build = build.take().expect("trap build consumed twice");
                Poll::Ready(build(data))
            }
            SlotPoll::Dead => {
                // A producer that finished without ever filling the slot: it
                // panicked or was aborted. Distinguish this from a real socket
                // close / RPC error only by the loud trace -- `dead()`
                // synthesises the SAME `{error,closed}` (or `badarg`) a genuine
                // peer close yields, so a spawned recv/send task that PANICS
                // mid-stream is otherwise indistinguishable from an orderly
                // close in user code. The trace makes a masked task-death
                // greppable (the TLS-bulk `{error,closed}` intermittent, task
                // #56, is exactly this shape if a reader task dies mid-stream).
                tracing::warn!(
                    target: "dreamvm_resources::trap",
                    "trap task ended without filling its result slot (panic/abort); \
                     resolving via the dead arm -- this masquerades as a close/badarg"
                );
                Poll::Ready(dead())
            }
            SlotPoll::Pending => Poll::Pending,
        }
    }));
    NativeOutcome::Trap(trap)
}

/// Drive an async future as a trap, splitting the async I/O from the
/// result-term BUILD -- the general future-spawn arm.
///
/// `io` performs the async work and resolves to a plain data value `T`; it runs
/// on a spawned tokio task. `build` maps `T` into the `{ok, _}` / `{error, _}`
/// term (or, for `pg`, threads through a `Result<Term, Exception>`); it runs in
/// the OUTER `poll_fn` at resume, with the process arena installed (see
/// the internal slot-finishing path). `dead` supplies the resume value when the spawned task
/// dies without filling the slot.
///
/// Serves `gen_tcp`/`ssl`/`gen_udp` recv/send/accept/connect, `prim_file`
/// sendfile/copy, and `pg` RPC. Requires a tokio runtime; without one returns
/// `Err(badarg)` (the v0.4 `no_runtime` stance). Off-slot (no scheduler slot)
/// drives synchronously and builds inline.
pub fn trap_future_with<F, T, B>(
    io: F,
    build: B,
    dead: fn() -> TrapResult,
) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> TrapResult + Send + 'static,
{
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => return Err(Exception::badarg_no_interner()),
    };

    if async_bif::owning_pid_attribution().is_some() {
        // In-scheduler slot: spawn ONLY the I/O; the task stores its result and
        // then fires the completion wake. The trap future resolves off the slot.
        let wake = socket_delivery::waker();
        let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&slot);
        let join_handle = handle.spawn(async move {
            let data = io.await;
            store_and_wake(&store, &wake, data);
        });
        tracing::trace!(target: "dreamvm_resources::trap", "trap_future_armed");
        Ok(finish_slot_trap(slot, join_handle, None, build, dead))
    } else {
        // Off-slot (unit test / HO-BIF re-entry): drive synchronously + build.
        match build(handle.block_on(io)) {
            Ok(term) => Ok(NativeOutcome::Return(term)),
            Err(exc) => Err(exc),
        }
    }
}

/// Drive a blocking closure as a trap behind the slot+wake seam and a
/// [`CancelOnDrop`] guard -- the `spawn_blocking` arm for `prim_file`.
///
/// The caller (`dreamvm-bif-file`) owns the runtime-flavour gate, the
/// `CancelToken` creation (threaded into `op`), and the inline fallback; it
/// reaches this only on the multi-thread-daemon offload arm, where `handle` is
/// the current runtime. `op` runs on `spawn_blocking`; its result flows through
/// `build` at resume (identity for single-result ops, an in-slot list cons for
/// `pread/2`). `guard` is dropped with the trap future, cancelling the token so
/// a checkpointing closure bails on a process kill.
pub fn trap_blocking_slot<T, OP, B>(
    handle: &tokio::runtime::Handle,
    op: OP,
    guard: CancelOnDrop,
    build: B,
) -> NativeOutcome
where
    T: Send + 'static,
    OP: FnOnce() -> T + Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    let wake = socket_delivery::waker();
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let store = Arc::clone(&slot);
    let blocking_pool = dreamvm_resources::blocking_pool::current();
    let join_handle = handle.spawn_blocking(move || {
        dreamvm_resources::blocking_pool::run_tracked(blocking_pool.as_deref(), move || {
            store_and_wake(&store, &wake, op())
        })
    });
    tracing::trace!(target: "dreamvm_resources::trap", "trap_blocking_armed");
    finish_slot_trap(
        slot,
        join_handle,
        Some(guard),
        move |t| Ok(build(t)),
        closed_dead,
    )
}

/// Drive a blocking-I/O future as an async-BIF trap.
///
/// `fut` resolves to the `{ok, _}` / `{error, _}` term the BIF returns. A thin
/// wrapper over [`trap_future_with`] (build = identity, dead = `{error,
/// closed}`); shared by `dreamvm-bif-inet` and `dreamvm-bif-ssl`.
pub fn trap_io<F>(fut: F) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = Term> + Send + 'static,
{
    // A raw `Term` is scheduler-local. Detach on the worker before placing the
    // result in the shared completion slot, then unwrap only from the
    // scheduler's resume poll.
    trap_future_with(
        async move {
            let term = fut.await;
            OffHeapTerm::detach(&term)
        },
        |term| Ok(term.into_term()),
        closed_dead,
    )
}

/// A blocking-I/O trap that SPLITS the async I/O from the result-term BUILD, so
/// the term is not consed on a tokio worker (task #47).
///
/// `io` performs only the async I/O and resolves to a plain data value; `build`
/// maps it into the term at resume, in-slot (the list-mode charlist fix). A thin
/// wrapper over [`trap_future_with`] (dead = `{error, closed}`).
pub fn trap_io_build<F, T, B>(io: F, build: B) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    trap_future_with(io, move |data| Ok(build(data)), closed_dead)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn test_pid() -> dreamvm_term::Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        dreamvm_term::Pid::new(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    fn ok_atom() -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("atom"))
    }

    fn detached_ok_atom() -> OffHeapTerm {
        OffHeapTerm::detach(&ok_atom())
    }

    fn materialize(term: OffHeapTerm) -> Result<Term, Exception> {
        Ok(term.into_term())
    }

    /// The shared future-spawn arm resolves a trap first-polled mid-flight.
    ///
    /// The socket / sendfile / copy / pg producers all funnel through
    /// [`trap_future_with`], so this one test covers the anti-latch invariant
    /// for the whole future path: arm over a slow future, poll mid-flight
    /// (Pending), then re-poll after completion -- must resolve off the slot.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trap_future_resolves_after_midflight_poll() {
        use std::task::Context;

        async_bif::set_current_pid(test_pid());
        let outcome = trap_future_with(
            async {
                tokio::time::sleep(Duration::from_millis(80)).await;
                detached_ok_atom()
            },
            materialize,
            closed_dead,
        )
        .expect("traps under a slot");
        let mut fut = match outcome {
            NativeOutcome::Trap(f) => f,
            other => panic!("expected Trap, got {other:?}"),
        };

        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(
            matches!(fut.as_mut().poll(&mut cx), Poll::Pending),
            "first poll lands mid-flight"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            matches!(fut.as_mut().poll(&mut cx), Poll::Ready(Ok(_))),
            "resolves off the slot once the task fills it"
        );
        async_bif::clear_current_pid();
    }

    /// A completing future trap pokes the socket-delivery waker so an idle
    /// scheduler resumes it within one loop trip (the prompt-resume seam every
    /// producer now shares).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trap_future_completion_pokes_delivery_waker() {
        let fired = Arc::new(AtomicBool::new(false));
        let observer = Arc::clone(&fired);
        socket_delivery::current_or_fallback()
            .register_waker(Arc::new(move || observer.store(true, Ordering::SeqCst)));

        async_bif::set_current_pid(test_pid());
        let _outcome = trap_future_with(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                detached_ok_atom()
            },
            materialize,
            closed_dead,
        )
        .expect("traps under a slot");

        let start = Instant::now();
        while !fired.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(3) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            fired.load(Ordering::SeqCst),
            "trap completion must poke the socket-delivery waker"
        );
        async_bif::clear_current_pid();
    }

    /// Off a scheduler slot the future is driven synchronously and built inline.
    ///
    /// A plain test thread with an *entered* runtime (not a worker thread) so
    /// `try_current()` yields a handle but `block_on` is legal -- the off-slot
    /// HO-BIF / unit-test shape.
    #[test]
    fn off_slot_drives_synchronously() {
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test rt"));
        let _guard = rt.enter();

        // No `set_current_pid`: attribution is None on this test thread.
        let outcome = trap_future_with(async { detached_ok_atom() }, materialize, closed_dead)
            .expect("off-slot drives synchronously");
        match outcome {
            NativeOutcome::Return(t) => assert_eq!(t, ok_atom()),
            other => panic!("expected synchronous Return off-slot, got {other:?}"),
        }
    }

    /// The intra-poll race: a producer that stores its result and finishes in
    /// the window BETWEEN the slot read and the `is_finished` check of a single
    /// poll must resolve to that result, never the dead arm.
    ///
    /// This is the mnesia-under-load parity bug (dets `change_table_copy_type`
    /// aborting `{aborted, case_clause}` / `{file_error, closed}` under a
    /// saturated sweep): the producer never panicked -- its `{ok, _}` was stored
    /// but discarded because the poll observed `is_finished()` true after a
    /// missed slot read. The `is_finished` closure below reproduces that window
    /// deterministically: it stores the result (exactly as `store_and_wake`
    /// does, before the task returns) and THEN reports finished, modelling a
    /// producer whose store landed after the first read but before this check.
    /// Without the re-check, `poll_slot` returns `Dead`; with it, `Ready`.
    #[test]
    fn intra_poll_store_then_finish_is_not_the_dead_arm() {
        let slot: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&slot);

        // First slot read misses (still None); the finished check then observes
        // the store that the producer performed in the intervening window.
        let decision = poll_slot(&slot, || {
            *store.lock().expect("slot") = Some(42);
            true
        });

        assert!(
            matches!(decision, SlotPoll::Ready(42)),
            "a producer that stored its result before finishing must resolve to \
             that result, not the {{error, closed}} dead arm"
        );
    }

    /// A producer that finishes without ever filling the slot (a genuine
    /// panic / abort) still takes the dead arm.
    #[test]
    fn finished_with_empty_slot_is_the_dead_arm() {
        let slot: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        assert!(
            matches!(poll_slot(&slot, || true), SlotPoll::Dead),
            "an empty slot on a finished producer is a real task death"
        );
    }

    /// An in-flight producer (slot empty, not finished) stays pending.
    #[test]
    fn empty_slot_unfinished_is_pending() {
        let slot: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        assert!(matches!(poll_slot(&slot, || false), SlotPoll::Pending));
    }

    /// The `dead` arm surfaces when the spawned task panics without filling the
    /// slot -- `{error, closed}` for the I/O producers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dead_arm_surfaces_on_task_panic() {
        use std::task::Context;

        async_bif::set_current_pid(test_pid());
        let outcome = trap_future_with(
            async {
                panic!("simulated trap task failure");
                #[allow(unreachable_code)]
                detached_ok_atom()
            },
            materialize,
            closed_dead,
        )
        .expect("traps under a slot");
        let mut fut = match outcome {
            NativeOutcome::Trap(f) => f,
            other => panic!("expected Trap, got {other:?}"),
        };

        // Let the task panic (its JoinHandle finishes without filling the slot).
        tokio::time::sleep(Duration::from_millis(100)).await;
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(Ok(t)) => {
                // `{error, closed}`.
                let dreamvm_term::ReprView::Tuple(elems) = t.view() else {
                    panic!("expected a tuple, got {t:?}");
                };
                assert_eq!(elems.len(), 2);
                assert!(
                    matches!(elems[1].view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "closed")
                );
            }
            other => panic!("expected Ready({{error, closed}}), got {other:?}"),
        }
        async_bif::clear_current_pid();
    }
}
