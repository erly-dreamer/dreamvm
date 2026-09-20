//! Trap completion for caller-supplied async and blocking native work.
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
//! The default `trap_future_with` and `trap_blocking_with` helpers separate host
//! work from BEAM term construction. The selected `trap_future_resume_with` and
//! `trap_blocking_resume_with` helpers additionally defer the terminal through
//! a destination-scoped recipe. Callers own their operation-specific success
//! and failure shapes.
//!
//! ## Off-slot path
//!
//! When no scheduler slot is active, the helpers may drive the future
//! synchronously. This supports tests and native re-entry from an external
//! thread where no BEAM process exists to park. The future is driven on a
//! short-lived external thread so callers already inside a Tokio task do not
//! attempt a nested `Handle::block_on`. Synchronous work must never run on a
//! scheduler thread.
//!
//! This module is workspace infrastructure for DREAM's native-operation
//! adapters. It is public only because those adapters live in sibling crates;
//! it is not part of the supported Rust SDK.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeRecipe, TrapCompletion};
use dreamvm_term::Term;

use crate::async_bif;
use crate::cancel::{CancelOnDrop, CancelToken};
use crate::socket_delivery::{self, SocketDeliveryWaker};

/// Selected admission of one host-valued asynchronous operation.
///
/// Off a scheduler slot the host result remains a plain value. On a slot the
/// future owns only host state and rejoins the process through one
/// destination-scoped [`ResumeRecipe`]. No process-local term crosses either
/// branch.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "an admitted host operation must complete or install its trap"]
pub enum SelectedTrapAdmission<T> {
    /// The off-slot driver completed synchronously with host data.
    Immediate(T),
    /// The attributed call parked with one destination-scoped completion.
    Trap(dreamvm_error::TrapFuture),
}

/// Rootless rejection before a selected host trap owns a process wait.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedTrapAdmissionError {
    /// The caller has no current Tokio runtime to drive the operation.
    NoRuntime,
    /// The off-slot driver thread could not be allocated.
    Storage,
}

/// A process-attributed send staged while a trap builds its completion.
///
/// The scheduler drains these sends immediately after polling the trap, while
/// it owns ProcessState and the resident Store. This keeps resume-only effects such as
/// `prim_file:list_dir/1` filename warnings out of blocking workers without
/// widening a trap future's public result protocol.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct TrapResumeSend {
    /// Original process which owns the trapped call.
    pub from: dreamvm_term::Pid,
    /// Ordinary BEAM send destination.
    pub to: Term,
    /// Message built in the resuming process's arena.
    pub message: Term,
}

/// Provenance of a completed trap result relative to the process being resumed.
///
/// Generic traps default to [`NeedsHomeCopy`](Self::NeedsHomeCopy). Only a trap
/// adapter whose final term builder runs inside the scheduler-installed
/// resuming arena may certify [`BuiltInResumingYoung`](Self::BuiltInResumingYoung).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum TrapResultResidency {
    /// The result may contain pointers owned by another process or by detached
    /// storage and must cross the ordinary `copy_into` ownership boundary.
    #[default]
    NeedsHomeCopy,
    /// The complete result graph was built while the resuming process's young
    /// arena was installed and can be adopted directly into its register bank.
    BuiltInResumingYoung,
}

#[derive(Default)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct TrapResumeEffects {
    sends: Vec<TrapResumeSend>,
    result_residency: TrapResultResidency,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
thread_local! {
    static TRAP_RESUME_EFFECTS: RefCell<Option<TrapResumeEffects>> =
        const { RefCell::new(None) };
}

/// Poll one trap while collecting process effects and result provenance staged
/// by its completion builder.
///
/// The scheduler is the sole production caller. Keeping collection scoped to
/// the poll means a worker cannot acquire resident authority, and a
/// pending trap cannot leak effects into a later process's resume.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn collect_resume_effects<R>(
    poll: impl FnOnce() -> R,
) -> (R, Vec<TrapResumeSend>, TrapResultResidency) {
    TRAP_RESUME_EFFECTS.with(|slot| {
        assert!(
            slot.borrow().is_none(),
            "trap resume effect collector installed recursively"
        );
        *slot.borrow_mut() = Some(TrapResumeEffects::default());
    });
    let result = poll();
    let effects = TRAP_RESUME_EFFECTS.with(|slot| {
        slot.borrow_mut()
            .take()
            .expect("trap resume effect collector disappeared")
    });
    (result, effects.sends, effects.result_residency)
}

/// Poll one selected destination-scoped trap.
///
/// Selected trap futures carry their complete terminal as a typed
/// [`ResumeRecipe`]. They neither stage raw sends nor certify a raw term's
/// residency through the legacy thread-local side channel.
#[doc(hidden)]
#[cfg(feature = "term-heap-kernel-migration")]
pub fn collect_resume_effects<R>(poll: impl FnOnce() -> R) -> R {
    poll()
}

/// Stage an ordinary process send from a trap completion builder.
///
/// Returns `false` outside a scheduler-owned trap poll. Direct off-slot BIF
/// adapters can then perform their effect synchronously through their existing
/// process environment.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn stage_resume_send(from: dreamvm_term::Pid, to: Term, message: Term) -> bool {
    TRAP_RESUME_EFFECTS.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(effects) = slot.as_mut() else {
            return false;
        };
        effects.sends.push(TrapResumeSend { from, to, message });
        true
    })
}

/// Certify that the current ready trap result was built in the resuming
/// process's installed young arena.
///
/// The marker is ignored off-slot, where there is no process ownership transfer
/// and the trap adapter returns synchronously. Production callers are restricted
/// to the process-local builder constructor below.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn certify_result_built_in_resuming_young() {
    TRAP_RESUME_EFFECTS.with(|slot| {
        if let Some(effects) = slot.borrow_mut().as_mut() {
            effects.result_residency = TrapResultResidency::BuiltInResumingYoung;
        }
    });
}

/// Result produced when a parked native operation resumes.
#[doc(hidden)]
pub type TrapResult = Result<Term, Exception>;

/// A boxed, pinned trap future the interpreter installs on `pending_trap`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
type TrapFuture = Pin<Box<dyn Future<Output = TrapResult> + Send + 'static>>;

/// Store `data` in `slot`, then fire the completion wake. The store
/// happens-before the wake (they share the slot's lock), so a scheduler
/// re-polling on the wake sees the filled slot. This ordering is the anti-latch
/// invariant; it lives here, once, for every trap producer.
fn store_and_wake<T>(slot: &Arc<Mutex<Option<T>>>, wake: &SocketDeliveryWaker, data: T) {
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(data);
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
/// The producer stores its result before it finishes. The second slot read is
/// required because the store can land between the first read and the finished
/// check. Once `is_finished()` is true, that second read must observe the prior
/// store. An empty slot after both checks means the producer ended without
/// publishing a result.
fn poll_slot<T>(slot: &Mutex<Option<T>>, is_finished: impl Fn() -> bool) -> SlotPoll<T> {
    if let Some(data) = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        return SlotPoll::Ready(data);
    }
    if is_finished() {
        if let Some(data) = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            return SlotPoll::Ready(data);
        }
        return SlotPoll::Dead;
    }
    SlotPoll::Pending
}

enum TrapProducer {
    Tokio(tokio::task::JoinHandle<()>),
    Fallback(crate::blocking_pool::FallbackTask<()>),
}

impl TrapProducer {
    fn is_finished(&self) -> bool {
        match self {
            Self::Tokio(handle) => handle.is_finished(),
            Self::Fallback(handle) => handle.is_finished(),
        }
    }

    fn poll_finished(&mut self, context: &mut Context<'_>) -> Poll<()> {
        match self {
            Self::Tokio(handle) => Pin::new(handle).poll(context).map(|_| ()),
            Self::Fallback(handle) => Pin::new(handle).poll(context).map(|_| ()),
        }
    }
}

/// Failure to admit a cancellable blocking job.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockingSubmitError {
    /// The VM's blocking workers and bounded queue are full.
    Saturated,
    /// The bounded fallback worker set is unavailable.
    Closed,
}

/// A bounded blocking job whose result contains no process-owned terms.
///
/// This is the producer layer beneath `trap_blocking_with`. Runtime hosts
/// use it when their own callback protocol, rather than a BIF trap, owns
/// parking and completion. The caller owns the matching [`CancelOnDrop`]
/// guard and must keep it for exactly as long as the operation's owner lives.
#[doc(hidden)]
pub struct BlockingTask<T> {
    slot: Arc<Mutex<Option<T>>>,
    producer: TrapProducer,
}

impl<T> Future for BlockingTask<T> {
    type Output = Option<T>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        match poll_slot(&self.slot, || self.producer.is_finished()) {
            SlotPoll::Ready(data) => Poll::Ready(Some(data)),
            SlotPoll::Dead => Poll::Ready(None),
            SlotPoll::Pending => {
                if self.producer.poll_finished(context).is_pending() {
                    return Poll::Pending;
                }
                match poll_slot(&self.slot, || true) {
                    SlotPoll::Ready(data) => Poll::Ready(Some(data)),
                    SlotPoll::Dead => Poll::Ready(None),
                    SlotPoll::Pending => unreachable!("a completed producer is not pending"),
                }
            }
        }
    }
}

impl<T> BlockingTask<T> {
    fn into_parts(self) -> (Arc<Mutex<Option<T>>>, TrapProducer) {
        (self.slot, self.producer)
    }
}

/// Submit plain blocking work through DREAM's bounded, cancellable worker path.
///
/// `accounting` identifies the owning VM even when the caller runs on a Tokio
/// worker where scheduler thread-local attribution is unavailable. Pass
/// [`crate::blocking_pool::current`] from scheduler-owned call sites. The
/// operation receives a cooperative cancellation token and must check it
/// between bounded units of work.
#[doc(hidden)]
pub fn submit_blocking_with<T, OP>(
    accounting: Option<Arc<crate::blocking_pool::BlockingPoolAccounting>>,
    cancel: CancelToken,
    op: OP,
) -> Result<BlockingTask<T>, BlockingSubmitError>
where
    T: Send + 'static,
    OP: FnOnce(CancelToken) -> T + Send + 'static,
{
    let wake = socket_delivery::waker();
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let producer = match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            let admission = crate::blocking_pool::admit_tokio(accounting.clone())
                .map_err(|_| BlockingSubmitError::Saturated)?;
            let store = Arc::clone(&slot);
            let worker_wake = wake.clone();
            let worker_cancel = cancel.clone();
            let work = move || {
                let _admission = admission;
                if worker_cancel.is_cancelled() {
                    worker_wake.wake();
                    return;
                }
                crate::blocking_pool::run_tracked(accounting.as_deref(), move || {
                    let result = op(worker_cancel);
                    store_and_wake(&store, &worker_wake, result)
                })
            };
            TrapProducer::Tokio(handle.spawn_blocking(work))
        }
        Err(_) => {
            let store = Arc::clone(&slot);
            let worker_wake = wake.clone();
            let op_cancel = cancel.clone();
            let task =
                crate::blocking_pool::spawn_fallback(accounting.as_deref(), cancel, move || {
                    let result = op(op_cancel);
                    store_and_wake(&store, &worker_wake, result)
                })
                .map_err(|error| match error {
                    crate::blocking_pool::FallbackSubmitError::Saturated => {
                        BlockingSubmitError::Saturated
                    }
                    crate::blocking_pool::FallbackSubmitError::Closed => {
                        BlockingSubmitError::Closed
                    }
                })?;
            TrapProducer::Fallback(task)
        }
    };
    Ok(BlockingTask { slot, producer })
}

/// Build the trap future that resolves off `slot` (the anti-latch core).
///
/// `build` runs from this future's poll with the resuming process's region
/// installed, so it can safely construct the final term. Dropping the future
/// also drops `guard`, cancelling work after the caller exits.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn finish_slot_trap<T, B>(
    slot: Arc<Mutex<Option<T>>>,
    producer: TrapProducer,
    guard: Option<CancelOnDrop>,
    build: B,
    dead: fn() -> TrapResult,
    result_residency: TrapResultResidency,
) -> NativeOutcome
where
    T: Send + 'static,
    B: FnOnce(T) -> TrapResult + Send + 'static,
{
    // `build` runs at most once (the slot yields exactly once); carry it in an
    // `Option` so the `FnMut` poll_fn can consume it.
    let mut build = Some(build);
    let trap: TrapFuture = Box::pin(std::future::poll_fn(move |_cx| {
        // Capture the guard for the future's full lifetime, including when the
        // future is dropped before its first poll.
        let _keep_guard = &guard;
        match poll_slot(&slot, || producer.is_finished()) {
            SlotPoll::Ready(data) => {
                let build = build.take().expect("trap build consumed twice");
                let result = build(data);
                if result_residency == TrapResultResidency::BuiltInResumingYoung {
                    certify_result_built_in_resuming_young();
                }
                Poll::Ready(result)
            }
            SlotPoll::Dead => {
                tracing::warn!(
                    target: "dreamvm_resources::trap",
                    "trap task ended without publishing a result; using the caller's dead-task result"
                );
                let result = dead();
                if result_residency == TrapResultResidency::BuiltInResumingYoung {
                    certify_result_built_in_resuming_young();
                }
                Poll::Ready(result)
            }
            SlotPoll::Pending => Poll::Pending,
        }
    }));
    NativeOutcome::Trap(trap)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn finish_slot_resume_trap<T, B, D>(
    slot: Arc<Mutex<Option<T>>>,
    producer: TrapProducer,
    guard: Option<CancelOnDrop>,
    build: B,
    dead: D,
) -> NativeOutcome
where
    T: Send + 'static,
    B: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    D: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    NativeOutcome::Trap(finish_slot_resume_future(
        slot, producer, guard, build, dead,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn finish_slot_resume_future<T, B, D>(
    slot: Arc<Mutex<Option<T>>>,
    producer: TrapProducer,
    guard: Option<CancelOnDrop>,
    build: B,
    dead: D,
) -> dreamvm_error::TrapFuture
where
    T: Send + 'static,
    B: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    D: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    let mut build = Some(build);
    let mut dead = Some(dead);
    let trap: dreamvm_error::TrapFuture = Box::pin(std::future::poll_fn(move |_cx| {
        let _keep_guard = &guard;
        match poll_slot(&slot, || producer.is_finished()) {
            SlotPoll::Ready(data) => {
                let build = build.take().expect("trap resume builder consumed twice");
                Poll::Ready(TrapCompletion::Resume(build(data)))
            }
            SlotPoll::Dead => {
                tracing::warn!(
                    target: "dreamvm_resources::trap",
                    "trap task ended without publishing a result; using the caller's dead-task recipe"
                );
                let dead = dead.take().expect("trap dead recipe consumed twice");
                Poll::Ready(TrapCompletion::Resume(dead()))
            }
            SlotPoll::Pending => Poll::Pending,
        }
    }));
    trap
}

/// Drive one selected async operation without constructing an off-slot term.
///
/// The scheduler-attributed branch owns a destination-scoped trap. The
/// off-slot branch returns the exact plain host result, including the
/// caller-provided dead-driver fallback, so a lexical adapter can choose its
/// terminal without creating a compatibility [`Term`] first.
///
/// # Errors
///
/// Returns [`SelectedTrapAdmissionError::NoRuntime`] when no Tokio runtime is
/// current, or [`SelectedTrapAdmissionError::Storage`] when the off-slot
/// driver thread cannot be created.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn trap_future_resume_host<F, T, DeadHost, Build, Dead>(
    io: F,
    off_slot_dead: DeadHost,
    build: Build,
    dead: Dead,
) -> Result<SelectedTrapAdmission<T>, SelectedTrapAdmissionError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    DeadHost: FnOnce() -> T,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    let handle =
        tokio::runtime::Handle::try_current().map_err(|_| SelectedTrapAdmissionError::NoRuntime)?;

    if async_bif::owning_pid_attribution().is_some() {
        let wake = socket_delivery::waker();
        let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&slot);
        let join_handle = handle.spawn(async move {
            let data = io.await;
            store_and_wake(&store, &wake, data);
        });
        tracing::trace!(target: "dreamvm_resources::trap", "host_trap_future_resume_armed");
        return Ok(SelectedTrapAdmission::Trap(finish_slot_resume_future(
            slot,
            TrapProducer::Tokio(join_handle),
            None,
            build,
            dead,
        )));
    }

    assert_off_scheduler_slot();
    let driver = std::thread::Builder::new()
        .name("dream-native-trap".to_owned())
        .spawn(move || handle.block_on(io))
        .map_err(|error| {
            tracing::warn!(
                target: "dreamvm_resources::trap",
                ?error,
                "could not start the selected host-valued off-slot future driver"
            );
            SelectedTrapAdmissionError::Storage
        })?;
    match driver.join() {
        Ok(data) => Ok(SelectedTrapAdmission::Immediate(data)),
        Err(_) => {
            tracing::warn!(
                target: "dreamvm_resources::trap",
                "selected host-valued off-slot driver ended without a result"
            );
            Ok(SelectedTrapAdmission::Immediate(off_slot_dead()))
        }
    }
}

/// Drive an async future as a trap, keeping host work separate from term
/// construction.
///
/// `io` performs the async work and resolves to a plain data value `T`; it runs
/// on a spawned Tokio task. `build` maps `T` into the final term at resume with
/// the process arena installed. `dead` supplies the resume value when the task
/// ends without filling the slot.
///
/// A Tokio runtime is required. On a scheduler slot this always returns a trap.
/// Off-slot it returns synchronously after a short-lived external thread drives
/// `Handle::block_on`; final term construction still runs on the caller.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    trap_future_with_residency(io, build, dead, TrapResultResidency::NeedsHomeCopy)
}

/// Drive an async future whose final term is built in the resuming process.
///
/// This is the narrow ownership-transfer counterpart to [`trap_future_with`].
/// The worker still carries only plain Rust data. When the operation traps, the
/// scheduler polls its completion with the target process's young arena
/// installed, so the final builder result can be adopted without a second deep
/// copy. Off-slot calls remain synchronous and do not publish a residency
/// marker.
///
/// The builder must construct the complete process-local result during this
/// call. Its plain input and captured state must not import terms borrowed from
/// another process arena. Immutable off-heap values may still be shared through
/// their ordinary term representation.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn trap_future_with_process_local_build<F, T, B>(
    io: F,
    build: B,
    dead: fn() -> TrapResult,
) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> TrapResult + Send + 'static,
{
    trap_future_with_residency(io, build, dead, TrapResultResidency::BuiltInResumingYoung)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trap_future_with_residency<F, T, B>(
    io: F,
    build: B,
    dead: fn() -> TrapResult,
    result_residency: TrapResultResidency,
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
        let wake = socket_delivery::waker();
        let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&slot);
        let join_handle = handle.spawn(async move {
            let data = io.await;
            store_and_wake(&store, &wake, data);
        });
        match result_residency {
            TrapResultResidency::NeedsHomeCopy => {
                tracing::trace!(target: "dreamvm_resources::trap", "trap_future_armed");
            }
            TrapResultResidency::BuiltInResumingYoung => {
                tracing::trace!(target: "dreamvm_resources::trap", "process_local_trap_future_armed");
            }
        }
        Ok(finish_slot_trap(
            slot,
            TrapProducer::Tokio(join_handle),
            None,
            build,
            dead,
            result_residency,
        ))
    } else {
        assert_off_scheduler_slot();
        let driver = std::thread::Builder::new()
            .name("dream-native-trap".to_owned())
            .spawn(move || handle.block_on(io))
            .map_err(|error| {
                tracing::warn!(
                    target: "dreamvm_resources::trap",
                    ?error,
                    "could not start the off-slot future driver"
                );
                Exception::system_limit()
            })?;
        match driver.join() {
            Ok(data) => match build(data) {
                Ok(term) => Ok(NativeOutcome::Return(term)),
                Err(exc) => Err(exc),
            },
            Err(_) => {
                // Match the ordinary trap path: a producer that panics before
                // publishing a value resolves through the caller's dead arm.
                tracing::warn!(
                    target: "dreamvm_resources::trap",
                    "off-slot future driver ended without a result"
                );
                match dead() {
                    Ok(term) => Ok(NativeOutcome::Return(term)),
                    Err(exc) => Err(exc),
                }
            }
        }
    }
}

/// Drive one selected async operation into a destination-scoped recipe.
///
/// An attributed call spawns `io` on the current Tokio runtime and parks with
/// only plain `T`, producer state, and the success and dead-worker recipe
/// constructors. An off-slot call retains the default synchronous contract:
/// a short-lived external thread drives the future, then `off_slot` constructs
/// the ordinary result. `off_slot_dead` owns the synchronous driver-panic
/// result because no destination context exists there.
///
/// # Errors
///
/// Returns `badarg` when no Tokio runtime is current, `system_limit` when the
/// off-slot driver thread cannot be created, or the caller's synchronous
/// result error.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn trap_future_resume_with<F, T, OffSlot, OffSlotDead, Build, Dead>(
    io: F,
    off_slot: OffSlot,
    off_slot_dead: OffSlotDead,
    build: Build,
    dead: Dead,
) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    OffSlot: FnOnce(T) -> TrapResult,
    OffSlotDead: FnOnce() -> TrapResult,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    let handle =
        tokio::runtime::Handle::try_current().map_err(|_| Exception::badarg_no_interner())?;

    if async_bif::owning_pid_attribution().is_some() {
        let wake = socket_delivery::waker();
        let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&slot);
        let join_handle = handle.spawn(async move {
            let data = io.await;
            store_and_wake(&store, &wake, data);
        });
        tracing::trace!(target: "dreamvm_resources::trap", "trap_future_resume_armed");
        return Ok(finish_slot_resume_trap(
            slot,
            TrapProducer::Tokio(join_handle),
            None,
            build,
            dead,
        ));
    }

    assert_off_scheduler_slot();
    let driver = std::thread::Builder::new()
        .name("dream-native-trap".to_owned())
        .spawn(move || handle.block_on(io))
        .map_err(|error| {
            tracing::warn!(
                target: "dreamvm_resources::trap",
                ?error,
                "could not start the selected off-slot future driver"
            );
            Exception::system_limit()
        })?;
    match driver.join() {
        Ok(data) => match off_slot(data) {
            Ok(term) => Ok(NativeOutcome::Return(term)),
            Err(error) => Err(error),
        },
        Err(_) => {
            tracing::warn!(
                target: "dreamvm_resources::trap",
                "selected off-slot future driver ended without a result"
            );
            match off_slot_dead() {
                Ok(term) => Ok(NativeOutcome::Return(term)),
                Err(error) => Err(error),
            }
        }
    }
}

/// Drive blocking work as a cancellable native trap.
///
/// `op` runs on Tokio's blocking pool when a runtime handle is present,
/// including a current-thread runtime. Without a Tokio handle it runs on the
/// VM's bounded standard-worker fallback. Both producers use the same result
/// slot, completion wake, and per-VM blocking-pool accounting. Tokio submission
/// and fallback queues are bounded; saturated or unavailable admission raises
/// `error:system_limit` without running `op`. Off-slot work runs synchronously
/// with a never-cancelled token.
///
/// The helper creates the cancellation token and keeps its cancel-on-drop guard
/// in the parked future. `op` receives a clone and should check it between
/// bounded units of work. `build` runs at resume with the process arena
/// installed. `dead` owns the caller's failure shape for a worker that ends
/// without publishing a result.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn trap_blocking_with<T, OP, B>(
    op: OP,
    build: B,
    dead: fn() -> TrapResult,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    OP: FnOnce(CancelToken) -> T + Send + 'static,
    B: FnOnce(T) -> TrapResult + Send + 'static,
{
    if async_bif::owning_pid_attribution().is_none() {
        assert_off_scheduler_slot();
        return match build(op(CancelToken::never())) {
            Ok(term) => Ok(NativeOutcome::Return(term)),
            Err(error) => Err(error),
        };
    }

    let cancel = CancelToken::new();
    let guard = CancelOnDrop::new(cancel.clone());
    let blocking_pool = crate::blocking_pool::current();
    let task = submit_blocking_with(blocking_pool, cancel, op).map_err(|error| {
        tracing::warn!(
            target: "dreamvm_resources::trap",
            ?error,
            "could not admit blocking trap to the worker pool"
        );
        Exception::system_limit()
    })?;
    let (slot, producer) = task.into_parts();
    tracing::trace!(target: "dreamvm_resources::trap", "trap_blocking_armed");
    Ok(finish_slot_trap(
        slot,
        producer,
        Some(guard),
        build,
        dead,
        TrapResultResidency::NeedsHomeCopy,
    ))
}

/// Drive one selected blocking operation into a destination-scoped recipe.
///
/// The off-slot builder is invoked only on the synchronous path and is never
/// captured by attributed future state. A parked future owns plain worker data,
/// cancellation, and the recipe constructor only. Worker death selects a
/// caller-supplied recipe instead of fabricating a process-local term.
///
/// # Errors
///
/// Returns the synchronous off-slot exception or a typed blocking-pool
/// admission exception before a future is published.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn trap_blocking_resume_with<T, OP, OffSlot, Build, Dead>(
    op: OP,
    off_slot: OffSlot,
    build: Build,
    dead: Dead,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    OP: FnOnce(CancelToken) -> T + Send + 'static,
    OffSlot: FnOnce(T) -> TrapResult,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    if async_bif::owning_pid_attribution().is_none() {
        assert_off_scheduler_slot();
        return match off_slot(op(CancelToken::never())) {
            Ok(term) => Ok(NativeOutcome::Return(term)),
            Err(error) => Err(error),
        };
    }

    let cancel = CancelToken::new();
    let guard = CancelOnDrop::new(cancel.clone());
    let blocking_pool = crate::blocking_pool::current();
    let task = submit_blocking_with(blocking_pool, cancel, op).map_err(|error| {
        tracing::warn!(
            target: "dreamvm_resources::trap",
            ?error,
            "could not admit destination-scoped blocking trap to the worker pool"
        );
        Exception::system_limit()
    })?;
    let (slot, producer) = task.into_parts();
    tracing::trace!(target: "dreamvm_resources::trap", "trap_blocking_resume_armed");
    Ok(finish_slot_resume_trap(
        slot,
        producer,
        Some(guard),
        build,
        dead,
    ))
}

/// Admit one selected blocking operation from an already-running yielding
/// continuation.
///
/// This is the narrow bridge from process-owned lexical collection to the
/// existing bounded blocking substrate. The continuation has already copied
/// every byte and projected every resource into host-owned identity before it
/// calls this function. Only plain `Send` data and the semantic resume-recipe
/// constructor enter the worker future.
///
/// # Errors
///
/// Returns [`BlockingSubmitError`] when the VM's bounded blocking workers
/// cannot admit the operation. Rejection publishes no future and runs no
/// operation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn trap_blocking_resume_future_with<T, OP, Build, Dead>(
    op: OP,
    build: Build,
    dead: Dead,
) -> Result<dreamvm_error::TrapFuture, BlockingSubmitError>
where
    T: Send + 'static,
    OP: FnOnce(CancelToken) -> T + Send + 'static,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    assert!(
        async_bif::owning_pid_attribution().is_some(),
        "yielding-to-trap admission requires one attributed scheduler process"
    );
    let cancel = CancelToken::new();
    let guard = CancelOnDrop::new(cancel.clone());
    let task = submit_blocking_with(crate::blocking_pool::current(), cancel, op)?;
    let (slot, producer) = task.into_parts();
    tracing::trace!(target: "dreamvm_resources::trap", "yielding_trap_blocking_armed");
    Ok(finish_slot_resume_future(
        slot,
        producer,
        Some(guard),
        build,
        dead,
    ))
}

/// Assert that a synchronous fallback cannot be running inside DREAM's scheduler.
///
/// The scheduler installs its VM state for the outer run loop, then publishes a
/// pid before dispatching every process or Rust-host slot. Missing pid
/// attribution while that state is installed is a framework bug, not permission
/// to block the scheduler thread.
fn assert_off_scheduler_slot() {
    assert!(
        async_bif::current_vm_state().is_none(),
        "native trap dispatch reached a live scheduler without pid attribution"
    );
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::OffHeapTerm;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn test_pid() -> dreamvm_term::Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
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

    fn closed_dead() -> TrapResult {
        let atom =
            |name: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(name).expect("static atom"));
        Ok(Term::tuple(vec![atom(b"error"), atom(b"closed")]))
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

    async fn await_trap_with_residency(mut trap: TrapFuture) -> (TrapResult, TrapResultResidency) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let (poll, sends, residency) = collect_resume_effects(|| trap.as_mut().poll(&mut cx));
            assert!(sends.is_empty(), "test trap does not stage sends");
            match poll {
                Poll::Ready(result) => return (result, residency),
                Poll::Pending if Instant::now() < deadline => {
                    assert_eq!(
                        residency,
                        TrapResultResidency::NeedsHomeCopy,
                        "a pending poll must not certify a result"
                    );
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Poll::Pending => panic!("trap did not complete"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn process_local_builder_certifies_only_its_ready_compound_result() {
        async_bif::set_current_pid(test_pid());
        let outcome = trap_future_with_process_local_build(
            async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                vec![1_i64, 2, 3]
            },
            |values| {
                Ok(values.into_iter().rev().fold(Term::nil(), |tail, value| {
                    Term::cons(Term::int(value), tail)
                }))
            },
            closed_dead,
        )
        .expect("process-local work traps under a slot");
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("expected process-local Trap, got {outcome:?}");
        };

        let (result, residency) = await_trap_with_residency(trap).await;
        assert_eq!(
            residency,
            TrapResultResidency::BuiltInResumingYoung,
            "the ready process-local builder result carries its ownership proof"
        );
        let result = result.expect("builder succeeds");
        let (_, tail) = result.as_cons().expect("first list cell");
        let (_, tail) = tail.as_cons().expect("second list cell");
        let (_, tail) = tail.as_cons().expect("third list cell");
        assert!(tail.is_nil(), "builder returns a proper three-cell list");

        // A later ordinary trap starts with a fresh effect collector. The
        // process-local certification cannot leak through thread-local state.
        let outcome = trap_future_with(async { detached_ok_atom() }, materialize, closed_dead)
            .expect("ordinary work traps under a slot");
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("expected ordinary Trap, got {outcome:?}");
        };
        let (result, residency) = await_trap_with_residency(trap).await;
        assert_eq!(result.expect("ordinary trap succeeds"), ok_atom());
        assert_eq!(
            residency,
            TrapResultResidency::NeedsHomeCopy,
            "generic trap results retain the copy-by-default contract"
        );
        async_bif::clear_current_pid();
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
    /// A plain test thread enters a runtime so `try_current()` yields a handle;
    /// the helper's external driver waits for the result and term construction
    /// returns to this caller.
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn off_slot_future_from_tokio_task_avoids_nested_block_on() {
        // No scheduler attribution: this exercises accidental use from a
        // Tokio task rather than DREAM's ordinary trap path.
        let outcome = trap_future_with(async { detached_ok_atom() }, materialize, closed_dead)
            .expect("the external driver avoids nested block_on");
        match outcome {
            NativeOutcome::Return(t) => assert_eq!(t, ok_atom()),
            other => panic!("expected synchronous Return off-slot, got {other:?}"),
        }
    }

    #[test]
    fn missing_pid_attribution_cannot_enable_sync_fallback_on_a_scheduler() {
        let state = Arc::new(async_bif::AsyncBifVmState::new());
        async_bif::set_current_vm_state(state);

        let panic = std::panic::catch_unwind(|| {
            trap_blocking_with(|_cancel| 42_u32, |_value| Ok(ok_atom()), custom_dead)
        });
        async_bif::clear_current_vm_state();

        assert!(
            panic.is_err(),
            "missing slot attribution must fail instead of blocking a live scheduler"
        );
    }

    /// A result stored between the first slot read and the producer-finished
    /// check must win over the dead-task arm.
    #[test]
    fn intra_poll_store_then_finish_is_not_the_dead_arm() {
        let slot: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&slot);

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
        let outcome = trap_blocking_with(
            |_cancel| 42_u32,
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
        let outcome = trap_blocking_with(
            |_cancel| -> u32 { panic!("simulated blocking-worker panic") },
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plain_blocking_job_leaves_scheduler_attribution_on_the_owner() {
        async_bif::set_current_pid(test_pid());
        let cancel = CancelToken::new();
        let _guard = CancelOnDrop::new(cancel.clone());
        let task =
            submit_blocking_with(None, cancel, |_cancel| async_bif::owning_pid_attribution())
                .expect("blocking work is admitted");

        assert!(
            task.await.expect("worker published its result").is_none(),
            "blocking workers must not inherit scheduler pid attribution"
        );
        async_bif::clear_current_pid();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plain_blocking_job_observes_owner_cancellation() {
        let cancel = CancelToken::new();
        let guard = CancelOnDrop::new(cancel.clone());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let task = submit_blocking_with(None, cancel, move |cancel| {
            started_tx.send(()).expect("announce worker start");
            while !cancel.is_cancelled() {
                std::thread::yield_now();
            }
            true
        })
        .expect("blocking work is admitted");

        tokio::task::spawn_blocking(move || {
            started_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker starts");
        })
        .await
        .expect("start observer");
        drop(guard);

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .expect("cancelled worker finishes"),
            Some(true)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saturated_tokio_admission_raises_system_limit_without_running_work() {
        let accounting = Arc::new(crate::blocking_pool::BlockingPoolAccounting::default());
        let mut reservations = Vec::new();
        while let Ok(reservation) = accounting.try_admit_tokio() {
            reservations.push(reservation);
        }
        crate::blocking_pool::set_current(Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());

        let ran = Arc::new(AtomicBool::new(false));
        let worker_ran = Arc::clone(&ran);
        let error = trap_blocking_with(
            move |_cancel| {
                worker_ran.store(true, Ordering::SeqCst);
                42_u32
            },
            |_value| Ok(ok_atom()),
            custom_dead,
        )
        .expect_err("saturated admission must be a typed error");

        assert_eq!(
            error.value.as_atom().map(|atom| atom.atom().as_str()),
            Some("system_limit")
        );
        assert!(!ran.load(Ordering::SeqCst));
        async_bif::clear_current_pid();
        crate::blocking_pool::clear_current();
        drop(reservations);
    }

    // -- Mutex poisoning ----------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_trap_slot_still_publishes_its_result() {
        let slot: std::sync::Arc<std::sync::Mutex<Option<u32>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));

        let owner = std::sync::Arc::clone(&slot);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.lock().expect("slot lock");
                panic!("poison the trap slot");
            })
            .join()
            .is_err()
        );

        *slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(9);
        assert!(matches!(poll_slot(&slot, || true), SlotPoll::Ready(9)));
        assert!(matches!(poll_slot(&slot, || true), SlotPoll::Dead));
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod resume_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn return_ok() -> Box<dyn ResumeRecipe + Send> {
        dreamvm_error::resume::return_build(|builder| {
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(ok)
        })
    }

    fn test_pid() -> dreamvm_term::Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    #[test]
    fn selected_host_admission_returns_plain_off_slot_data() {
        use std::sync::OnceLock;
        static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let runtime = RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("test runtime"));
        let _guard = runtime.enter();

        let admitted =
            trap_future_resume_host(async { 42_u32 }, || 7_u32, |_| return_ok(), return_ok)
                .expect("off-slot host operation");
        assert!(matches!(admitted, SelectedTrapAdmission::Immediate(42)));
    }

    async fn await_completion(outcome: NativeOutcome) -> TrapCompletion {
        let NativeOutcome::Trap(mut completion) = outcome else {
            panic!("an attributed blocking call must park")
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let waker = std::task::Waker::noop();
            let mut context = Context::from_waker(waker);
            match completion.as_mut().poll(&mut context) {
                Poll::Ready(result) => return result,
                Poll::Pending if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Poll::Pending => panic!("destination-scoped blocking trap did not complete"),
            }
        }
    }

    #[tokio::test]
    async fn selected_blocking_trap_carries_only_a_resume_recipe() {
        let builds = Arc::new(AtomicUsize::new(0));
        let ready_builds = Arc::clone(&builds);
        async_bif::set_current_pid(test_pid());
        let outcome = trap_blocking_resume_with(
            |_cancel| 42_u32,
            |_value| unreachable!("an attributed trap never uses the off-slot builder"),
            move |_value| {
                ready_builds.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
            return_ok,
        )
        .unwrap();
        async_bif::clear_current_pid();
        assert!(matches!(
            await_completion(outcome).await,
            TrapCompletion::Resume(_)
        ));
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn yielding_blocking_future_carries_only_a_resume_recipe() {
        let builds = Arc::new(AtomicUsize::new(0));
        let ready_builds = Arc::clone(&builds);
        async_bif::set_current_pid(test_pid());
        let future = trap_blocking_resume_future_with(
            |_cancel| 42_u32,
            move |_value| {
                ready_builds.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
            return_ok,
        )
        .expect("yielding worker is admitted");
        async_bif::clear_current_pid();

        assert!(matches!(
            await_completion(NativeOutcome::Trap(future)).await,
            TrapCompletion::Resume(_)
        ));
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_yielding_blocking_future_cancels_its_worker() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
        async_bif::set_current_pid(test_pid());
        let future = trap_blocking_resume_future_with(
            move |cancel| {
                started_tx.send(()).expect("observe worker start");
                while !cancel.is_cancelled() {
                    std::thread::yield_now();
                }
                cancelled_tx.send(()).expect("observe cancellation");
            },
            |()| return_ok(),
            return_ok,
        )
        .expect("yielding worker is admitted");
        async_bif::clear_current_pid();

        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocking worker must start");
        drop(future);
        cancelled_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("dropping the future must request cancellation");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saturated_yielding_blocking_admission_runs_no_operation() {
        let accounting = Arc::new(crate::blocking_pool::BlockingPoolAccounting::default());
        let mut reservations = Vec::new();
        while let Ok(reservation) = accounting.try_admit_tokio() {
            reservations.push(reservation);
        }
        crate::blocking_pool::set_current(Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());

        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_ran = Arc::clone(&ran);
        let failure = match trap_blocking_resume_future_with(
            move |_cancel| {
                worker_ran.store(true, Ordering::SeqCst);
            },
            |()| return_ok(),
            return_ok,
        ) {
            Ok(_) => panic!("saturated yielding admission must reject"),
            Err(failure) => failure,
        };

        assert_eq!(failure, BlockingSubmitError::Saturated);
        assert!(!ran.load(Ordering::SeqCst));
        async_bif::clear_current_pid();
        crate::blocking_pool::clear_current();
        drop(reservations);
    }

    #[tokio::test]
    async fn selected_async_trap_carries_only_a_resume_recipe() {
        let builds = Arc::new(AtomicUsize::new(0));
        let ready_builds = Arc::clone(&builds);
        async_bif::set_current_pid(test_pid());
        let outcome = trap_future_resume_with(
            async { 42_u32 },
            |_value| unreachable!("an attributed trap never uses the off-slot builder"),
            || unreachable!("an attributed trap never uses the off-slot dead builder"),
            move |_value| {
                ready_builds.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
            return_ok,
        )
        .unwrap();
        async_bif::clear_current_pid();

        assert!(matches!(
            await_completion(outcome).await,
            TrapCompletion::Resume(_)
        ));
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn selected_async_task_death_chooses_the_dead_recipe() {
        let ready_builds = Arc::new(AtomicUsize::new(0));
        let dead_builds = Arc::new(AtomicUsize::new(0));
        let ready_witness = Arc::clone(&ready_builds);
        let dead_witness = Arc::clone(&dead_builds);
        async_bif::set_current_pid(test_pid());
        let outcome = trap_future_resume_with(
            async {
                panic!("async producer dies before publishing");
                #[allow(unreachable_code)]
                42_u32
            },
            |_value| unreachable!("an attributed trap never uses the off-slot builder"),
            || unreachable!("an attributed trap never uses the off-slot dead builder"),
            move |_value| {
                ready_witness.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
            move || {
                dead_witness.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
        )
        .unwrap();
        async_bif::clear_current_pid();

        assert!(matches!(
            await_completion(outcome).await,
            TrapCompletion::Resume(_)
        ));
        assert_eq!(ready_builds.load(Ordering::SeqCst), 0);
        assert_eq!(dead_builds.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn selected_worker_death_chooses_the_dead_recipe() {
        let ready_builds = Arc::new(AtomicUsize::new(0));
        let dead_builds = Arc::new(AtomicUsize::new(0));
        let ready_witness = Arc::clone(&ready_builds);
        let dead_witness = Arc::clone(&dead_builds);
        async_bif::set_current_pid(test_pid());
        let outcome = trap_blocking_resume_with(
            |_cancel| -> u32 { panic!("worker dies before publishing") },
            |_value| unreachable!("an attributed trap never uses the off-slot builder"),
            move |_value| {
                ready_witness.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
            move || {
                dead_witness.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
        )
        .unwrap();
        async_bif::clear_current_pid();

        assert!(matches!(
            await_completion(outcome).await,
            TrapCompletion::Resume(_)
        ));
        assert_eq!(ready_builds.load(Ordering::SeqCst), 0);
        assert_eq!(dead_builds.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_selected_trap_cancels_its_blocking_worker() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
        async_bif::set_current_pid(test_pid());
        let outcome = trap_blocking_resume_with(
            move |cancel| {
                started_tx.send(()).expect("observe worker start");
                while !cancel.is_cancelled() {
                    std::thread::yield_now();
                }
                cancelled_tx.send(()).expect("observe cancellation");
            },
            |()| unreachable!("an attributed trap never uses the off-slot builder"),
            |()| return_ok(),
            return_ok,
        )
        .unwrap();
        async_bif::clear_current_pid();
        let NativeOutcome::Trap(completion) = outcome else {
            panic!("an attributed blocking call must park")
        };

        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocking worker must start");
        drop(completion);
        cancelled_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("dropping the holder must request cancellation");
    }

    #[test]
    fn selected_completion_holder_has_no_legacy_payload_escape_hatch() {
        let source = include_str!("native_trap.rs");
        assert!(source.contains("dreamvm_error::resume::return_build"));
        assert!(!source.contains(&["struct ", "ReturnOk"].concat()));
        let selected = source
            .split("fn finish_slot_resume_trap")
            .nth(1)
            .expect("selected completion holder")
            .split("/// Drive one selected async operation")
            .next()
            .expect("selected completion holder end");

        assert!(selected.contains("TrapCompletion::Resume"));
        assert!(selected.contains("Box<dyn ResumeRecipe + Send>"));
        assert!(selected.contains("CancelOnDrop"));
        for forbidden in [
            "TrapResult",
            "Result<Term",
            "OffHeapTerm",
            "ExecutionWord",
            "block_on",
        ] {
            assert!(
                !selected.contains(forbidden),
                "selected completion holder must not contain {forbidden}"
            );
        }
    }
}
