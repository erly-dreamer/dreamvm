//! Trap-completion helpers shared by networking, file, and process-group BIFs.
//!
//! A wait-bearing native operation must not block a scheduler thread. It runs
//! on a runtime or blocking worker and returns `NativeOutcome::Trap`; the
//! interpreter parks the calling process and resumes it when the trap resolves.
//!
//! Every producer follows one completion rule: store the result, then wake the
//! scheduler. The trap future resolves from the shared result slot rather than
//! from the producer handle, so a scheduler awakened for that completion always
//! observes the stored value. A task or thread that ends without filling the
//! slot resolves through the caller-supplied `dead` result.
//!
//! [`trap_io_build`] also separates host work from BEAM term construction.
//! The worker returns owned Rust data; the resumed process builds the final
//! term while its region is installed.
//!
//! ## Off-slot path (unit tests)
//!
//! When no scheduler slot is active, the helpers may drive the future
//! synchronously. This path supports unit tests and native re-entry where no
//! BEAM process exists to park; it is not used by an on-slot BIF call.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery::{self, SocketDeliveryWaker};
use dreamvm_resources::{CancelOnDrop, CancelToken};
use dreamvm_term::{OffHeapTerm, Term};

/// Result produced when a parked native operation resumes.
#[doc(hidden)]
pub type TrapResult = Result<Term, Exception>;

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

enum TrapProducer {
    Tokio(tokio::task::JoinHandle<()>),
    Fallback(dreamvm_resources::blocking_pool::FallbackTask<()>),
}

impl TrapProducer {
    fn is_finished(&self) -> bool {
        match self {
            Self::Tokio(handle) => handle.is_finished(),
            Self::Fallback(handle) => handle.is_finished(),
        }
    }
}

/// Build the trap future that resolves off `slot` (the anti-latch core).
///
/// `build` maps the slot payload into the resume term and runs HERE -- inside
/// the poll_fn, on the scheduler thread during `resume_completed_traps`, with
/// the resuming process's young `Region` installed as the current arena. So a
/// list-mode payload's cons spine is built in the process region rather than
/// in off-slot storage. `guard`, if present, is captured by move and
/// dropped when the future drops (a scheduler kill drops `pending_trap`),
/// cancelling the `CancelToken` -- the `prim_file` cancel-on-drop lifecycle,
/// preserved for the dirty-CPU checkpointing closures.
fn finish_slot_trap<T, B>(
    slot: Arc<Mutex<Option<T>>>,
    producer: TrapProducer,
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
        match poll_slot(&slot, || producer.is_finished()) {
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
                // visible when a reader task dies mid-stream.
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
/// `Err(badarg)`. Off-slot (no scheduler slot)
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
        Ok(finish_slot_trap(
            slot,
            TrapProducer::Tokio(join_handle),
            None,
            build,
            dead,
        ))
    } else {
        // Off-slot (unit test / HO-BIF re-entry): drive synchronously + build.
        match build(handle.block_on(io)) {
            Ok(term) => Ok(NativeOutcome::Return(term)),
            Err(exc) => Err(exc),
        }
    }
}

/// Drive a blocking closure as a trap behind the slot+wake seam and a
/// [`CancelOnDrop`] guard -- the worker arm for `prim_file`.
///
/// `op` runs on Tokio's blocking pool when a runtime handle is present,
/// including a current-thread runtime. Without a Tokio handle it runs on the
/// VM's bounded standard-worker fallback. Both producers use the same result
/// slot, completion wake, per-VM blocking-pool accounting, and dead-producer
/// `{error, closed}` result. Saturated or unavailable fallback admission raises
/// `error:system_limit` without running `op`.
///
/// `build` runs at resume (identity for single-result ops, an in-slot list cons
/// for `pread/2`). `guard` is dropped with the trap future, cancelling the token
/// so a checkpointing closure bails on a process kill.
pub fn trap_blocking_slot<T, OP, B>(
    op: OP,
    cancel: CancelToken,
    guard: CancelOnDrop,
    build: B,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    OP: FnOnce() -> T + Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    trap_blocking_slot_with(op, cancel, guard, move |data| Ok(build(data)), closed_dead)
}

/// Drive blocking work as a trap with operation-specific resume and task-death
/// handling.
///
/// This is the general form of [`trap_blocking_slot`]. It is useful when the
/// resumed operation may raise rather than only return a term, or when a dead
/// worker must not masquerade as a closed file or socket. Work admission,
/// cancellation, store-before-wake ordering, and resume-time construction are
/// otherwise identical.
pub fn trap_blocking_slot_with<T, OP, B>(
    op: OP,
    cancel: CancelToken,
    guard: CancelOnDrop,
    build: B,
    dead: fn() -> TrapResult,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    OP: FnOnce() -> T + Send + 'static,
    B: FnOnce(T) -> TrapResult + Send + 'static,
{
    let wake = socket_delivery::waker();
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let blocking_pool = dreamvm_resources::blocking_pool::current();
    let producer = match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            let store = Arc::clone(&slot);
            let worker_wake = wake.clone();
            let worker_cancel = cancel.clone();
            let work = move || {
                if worker_cancel.is_cancelled() {
                    worker_wake.wake();
                    return;
                }
                dreamvm_resources::blocking_pool::run_tracked(blocking_pool.as_deref(), move || {
                    store_and_wake(&store, &worker_wake, op())
                })
            };
            TrapProducer::Tokio(handle.spawn_blocking(work))
        }
        Err(_) => {
            let store = Arc::clone(&slot);
            let worker_wake = wake.clone();
            let task = dreamvm_resources::blocking_pool::spawn_fallback(
                blocking_pool.as_deref(),
                cancel,
                move || store_and_wake(&store, &worker_wake, op()),
            )
            .map_err(|error| {
                tracing::warn!(
                    target: "dreamvm_resources::trap",
                    ?error,
                    "could not admit blocking trap to the fallback worker pool"
                );
                Exception::system_limit()
            })?;
            TrapProducer::Fallback(task)
        }
    };
    tracing::trace!(target: "dreamvm_resources::trap", "trap_blocking_armed");
    Ok(finish_slot_trap(slot, producer, Some(guard), build, dead))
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

/// A blocking-I/O trap that separates async I/O from result-term construction.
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

    fn custom_dead() -> TrapResult {
        Err(Exception::error(Term::atom(
            erly_symbols::Atom::from_utf8(b"worker_dead").expect("atom"),
        )))
    }

    async fn await_trap(mut trap: TrapFuture) -> TrapResult {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            match trap.as_mut().poll(&mut cx) {
                Poll::Ready(result) => return result,
                Poll::Pending if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Poll::Pending => panic!("blocking trap did not complete"),
            }
        }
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_trap_with_surfaces_resume_error() {
        async_bif::set_current_pid(test_pid());
        let token = CancelToken::new();
        let outcome = trap_blocking_slot_with(
            || 42_u32,
            token.clone(),
            CancelOnDrop::new(token),
            |_value| {
                Err(Exception::error(Term::atom(
                    erly_symbols::Atom::from_utf8(b"resume_error").expect("atom"),
                )))
            },
            custom_dead,
        )
        .expect("blocking work is admitted");
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("expected blocking trap, got {outcome:?}");
        };

        let error = await_trap(trap)
            .await
            .expect_err("resume builder error must surface");
        assert_eq!(
            error.value.as_atom().map(|atom| atom.atom().as_str()),
            Some("resume_error")
        );
        async_bif::clear_current_pid();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_trap_with_uses_operation_specific_dead_error() {
        async_bif::set_current_pid(test_pid());
        let token = CancelToken::new();
        let outcome = trap_blocking_slot_with(
            || -> u32 { panic!("simulated blocking-worker panic") },
            token.clone(),
            CancelOnDrop::new(token),
            |_value| Ok(ok_atom()),
            custom_dead,
        )
        .expect("blocking work is admitted");
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("expected blocking trap, got {outcome:?}");
        };

        let error = await_trap(trap)
            .await
            .expect_err("dead worker must use the caller's failure shape");
        assert_eq!(
            error.value.as_atom().map(|atom| atom.atom().as_str()),
            Some("worker_dead")
        );
        async_bif::clear_current_pid();
    }
}
