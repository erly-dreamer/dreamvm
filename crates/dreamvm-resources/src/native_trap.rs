//! Trap completion for caller-supplied async and blocking native work.
//!
//! A wait-bearing native operation must not block a scheduler thread. It runs
//! on a runtime or blocking worker and returns a destination-scoped trap;
//! the interpreter parks the calling process and resumes it on completion.
//!
//! Every producer follows one completion rule: store the result, then wake the
//! scheduler. The trap future resolves from the shared result slot rather than
//! from the producer handle, so a scheduler awakened for that completion always
//! observes the stored value. A task or thread that ends without filling the
//! slot resolves through the caller-supplied `dead` result.
//!
//! The selected host future and blocking helpers defer terminals through a
//! destination-scoped recipe. Callers own their operation-specific success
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

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use dreamvm_error::{ResumeRecipe, TrapCompletion};

use crate::async_bif;
use crate::cancel::{CancelOnDrop, CancelToken};
use crate::native_panic::CaughtDispatch;
use crate::socket_delivery::{self, SocketDeliveryWaker};

// Keep the original future's cancellation destructor in its admission context.
// The pinned allocation permits safe projection without a new unsafe kernel.
struct AccountedFuture<F> {
    future: Option<Pin<Box<F>>>,
    context: Option<dreamvm_alloc::AccountingContext>,
}

impl<F: Future> Future for AccountedFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        // A panic in the host future is contained by its Tokio task, so the
        // daemon panic hook must not treat it as a VM crash.
        let _caught = CaughtDispatch::new();
        let _scope = this
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        this.future
            .as_mut()
            .expect("original future remains until retirement")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedFuture<F> {
    fn drop(&mut self) {
        let _scope = self
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        drop(self.future.take());
    }
}

/// Whether a committed operation should outlive the process that admitted it.
///
/// A host trap aborts its producer when the parked process dies. That is right
/// for a wait with no effect yet (accept, recv, a command parked on a busy
/// port), but wrong for a write that has been admitted: OTP hands such bytes to
/// the driver queue before the caller waits, so a dying caller cannot truncate
/// them. [`DetachPolicy::start`] runs the committed part on its own task, which
/// the abort does not reach.
///
/// Decide at admission, on the scheduler thread: a call with no attributed
/// process is driven to completion by `block_on` on the caller's own thread,
/// nothing can retire it, and spawning there could deadlock a current-thread
/// runtime whose only thread is blocked on that drive. Such a call runs inline.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct DetachPolicy {
    detach: bool,
}

impl DetachPolicy {
    /// Capture whether the current call is a process-owned trap admission.
    #[must_use]
    pub fn at_admission() -> Self {
        Self {
            detach: async_bif::owning_pid_attribution().is_some(),
        }
    }

    /// Run `future` to completion even if the returned future is dropped.
    ///
    /// The task starts immediately, on the current Tokio runtime, so a caller
    /// retired before its producer is first polled still completes the work.
    /// The result is `None` only if the task panicked or its runtime shut down.
    /// Without a detaching policy or a current runtime the work runs inline.
    pub fn start<F>(
        self,
        future: F,
    ) -> Pin<Box<dyn Future<Output = Option<F::Output>> + Send + 'static>>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if self.detach => {
                let task = handle.spawn(AccountedFuture {
                    future: Some(Box::pin(future)),
                    context: dreamvm_alloc::capture_context(),
                });
                Box::pin(async move { task.await.ok() })
            }
            _ => Box::pin(async move { Some(future.await) }),
        }
    }
}

/// Selected admission of one host-valued asynchronous operation.
///
/// Off a scheduler slot the host result remains a plain value. On a slot the
/// future owns only host state and rejoins the process through one
/// destination-scoped [`ResumeRecipe`]. No process-local term crosses either
/// branch.
#[doc(hidden)]
#[must_use = "an admitted host operation must complete or install its trap"]
pub enum SelectedTrapAdmission<T> {
    /// The off-slot driver completed synchronously with host data.
    Immediate(T),
    /// The attributed call parked with one destination-scoped completion.
    Trap(dreamvm_error::TrapFuture),
}

/// Rootless rejection before a selected host trap owns a process wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedTrapAdmissionError {
    /// The caller has no current Tokio runtime to drive the operation.
    NoRuntime,
    /// The off-slot driver thread could not be allocated.
    Storage,
}

/// Publish `data` in `slot`. The producer's [`ProducerExit`] then wakes the
/// scheduler when its body ends, so a re-polling scheduler sees the filled slot.
fn publish<T>(slot: &Arc<Mutex<Option<T>>>, data: T) {
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(data);
}

/// Held by a producer body. However the body ends (result stored, cancelled,
/// or a panic unwinding past the store), it marks the producer ended and then
/// wakes the scheduler, so a parked caller learns of a dead task promptly.
///
/// The flag, not the task handle, is what the trap polls: the wake can arrive
/// before the runtime marks the handle finished.
struct ProducerExit {
    ended: Arc<AtomicBool>,
    wake: SocketDeliveryWaker,
}

impl ProducerExit {
    fn new(wake: SocketDeliveryWaker) -> (Self, Arc<AtomicBool>) {
        let ended = Arc::new(AtomicBool::new(false));
        (
            Self {
                ended: Arc::clone(&ended),
                wake,
            },
            ended,
        )
    }
}

impl Drop for ProducerExit {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Release);
        if std::thread::panicking() {
            // A wake callback that panics inside an unwind would abort the
            // process. Contain it: the flag above is what the trap polls.
            let wake = &self.wake;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake.wake()));
        } else {
            self.wake.wake();
        }
    }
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

enum TrapTask {
    Tokio(tokio::task::JoinHandle<()>),
    Fallback(crate::blocking_pool::FallbackTask<()>),
}

struct TrapProducer {
    task: TrapTask,
    ended: Arc<AtomicBool>,
    /// Whether retiring the trap cancels the task. A committed write turns
    /// this off: it must finish whatever becomes of the process that sent it.
    abort_on_retire: bool,
}

impl TrapProducer {
    fn is_finished(&self) -> bool {
        self.ended.load(Ordering::Acquire)
            || match &self.task {
                TrapTask::Tokio(handle) => handle.is_finished(),
                TrapTask::Fallback(handle) => handle.is_finished(),
            }
    }

    fn poll_finished(&mut self, context: &mut Context<'_>) -> Poll<()> {
        match &mut self.task {
            TrapTask::Tokio(handle) => Pin::new(handle).poll(context).map(|_| ()),
            TrapTask::Fallback(handle) => Pin::new(handle).poll(context).map(|_| ()),
        }
    }
}

impl Drop for TrapProducer {
    fn drop(&mut self) {
        if let (true, TrapTask::Tokio(handle)) = (self.abort_on_retire, &self.task) {
            // Dropping a JoinHandle otherwise detaches the operation. The
            // original trap owner must cancel its pending async source.
            // Started blocking jobs retain their cooperative cancellation law.
            handle.abort();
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
    submit_blocking_inner(accounting, None, cancel, move |cancel, admission| {
        let _admission = admission;
        op(cancel)
    })
}

/// Submit work with the exact bounded credit reserved before an asynchronous wait.
///
/// The callback receives that move-only credit so a deferred invocation can
/// retain it while awaiting another execution seat.
///
/// # Errors
///
/// Returns the existing backend saturation or closure refusal.
///
/// # Panics
///
/// Panics if the credit belongs to another blocking accounting owner.
#[doc(hidden)]
pub fn submit_pre_admitted_blocking_with<T, OP>(
    accounting: Arc<crate::blocking_pool::BlockingPoolAccounting>,
    admission: crate::blocking_pool::BlockingAdmission,
    cancel: CancelToken,
    op: OP,
) -> Result<BlockingTask<T>, BlockingSubmitError>
where
    T: Send + 'static,
    OP: FnOnce(CancelToken, crate::blocking_pool::BlockingAdmission) -> T + Send + 'static,
{
    assert!(
        admission.belongs_to(&accounting),
        "blocking credit belongs to its VM owner"
    );
    submit_blocking_inner(
        Some(accounting),
        Some(admission),
        cancel,
        move |cancel, admission| {
            op(
                cancel,
                admission.expect("pre-admitted work retains its exact credit"),
            )
        },
    )
}

fn submit_blocking_inner<T, OP>(
    accounting: Option<Arc<crate::blocking_pool::BlockingPoolAccounting>>,
    admission: Option<crate::blocking_pool::BlockingAdmission>,
    cancel: CancelToken,
    op: OP,
) -> Result<BlockingTask<T>, BlockingSubmitError>
where
    T: Send + 'static,
    OP: FnOnce(CancelToken, Option<crate::blocking_pool::BlockingAdmission>) -> T + Send + 'static,
{
    let allocation_context = dreamvm_alloc::capture_context();
    let wake = socket_delivery::waker_for_current_owner();
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let producer = match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            let admission = match admission {
                Some(admission) => admission,
                None => crate::blocking_pool::admit_tokio(accounting.clone())
                    .map_err(|_| BlockingSubmitError::Saturated)?,
            };
            let store = Arc::clone(&slot);
            let (exit, ended) = ProducerExit::new(wake.clone());
            let worker_cancel = cancel.clone();
            let work = move || {
                let _exit = exit;
                // Tokio contains a worker panic; the daemon hook must not
                // report it as a VM crash.
                let _caught = CaughtDispatch::new();
                let _allocation_scope = allocation_context
                    .as_ref()
                    .map(dreamvm_alloc::AccountingContext::enter);
                if worker_cancel.is_cancelled() {
                    return;
                }
                crate::blocking_pool::run_tracked(accounting.as_deref(), move || {
                    let result = op(worker_cancel, Some(admission));
                    publish(&store, result)
                })
            };
            TrapProducer {
                task: TrapTask::Tokio(handle.spawn_blocking(work)),
                ended,
                abort_on_retire: true,
            }
        }
        Err(_) => {
            let store = Arc::clone(&slot);
            let (exit, ended) = ProducerExit::new(wake.clone());
            let op_cancel = cancel.clone();
            let task =
                crate::blocking_pool::spawn_fallback(accounting.as_deref(), cancel, move || {
                    let _exit = exit;
                    let _allocation_scope = allocation_context
                        .as_ref()
                        .map(dreamvm_alloc::AccountingContext::enter);
                    let result = op(op_cancel, admission);
                    publish(&store, result)
                })
                .map_err(|error| match error {
                    crate::blocking_pool::FallbackSubmitError::Saturated => {
                        BlockingSubmitError::Saturated
                    }
                    crate::blocking_pool::FallbackSubmitError::Closed => {
                        BlockingSubmitError::Closed
                    }
                })?;
            TrapProducer {
                task: TrapTask::Fallback(task),
                ended,
                abort_on_retire: true,
            }
        }
    };
    Ok(BlockingTask { slot, producer })
}

/// Box a trap body whose leaves are Tokio receivers or join handles.
///
/// The scheduler polls trap futures by hand, and nothing refills the Tokio
/// task budget while it does, so a ready receiver would report `Pending` once
/// the surrounding task's budget is spent and strand the parked caller.
/// Opting out of the budget keeps every leaf awaitable.
#[doc(hidden)]
pub fn unconstrained_trap_future(
    body: impl Future<Output = TrapCompletion> + Send + 'static,
) -> dreamvm_error::TrapFuture {
    Box::pin(tokio::task::unconstrained(body))
}

/// The completion holder is `TrapCompletion::Resume` over a
/// `Box<dyn ResumeRecipe + Send>` with cancel-on-drop: the producer thread
/// never builds a term, touches a process word, or blocks on a runtime.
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
/// terminal without creating a compatibility term first.
///
/// # Errors
///
/// Returns [`SelectedTrapAdmissionError::NoRuntime`] when no Tokio runtime is
/// current, or [`SelectedTrapAdmissionError::Storage`] when the off-slot
/// driver thread cannot be created.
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
    admit_host_trap(io, off_slot_dead, build, dead, true)
}

/// Like [`trap_future_resume_host`] for an operation already committed to its
/// driver, such as a port command accepted into the output queue. The caller's
/// death retires the trap but lets `io` run to completion, so no second task
/// is needed to keep the committed work whole.
///
/// # Errors
///
/// As [`trap_future_resume_host`].
#[doc(hidden)]
pub fn trap_committed_future_resume_host<F, T, DeadHost, Build, Dead>(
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
    admit_host_trap(io, off_slot_dead, build, dead, false)
}

fn admit_host_trap<F, T, DeadHost, Build, Dead>(
    io: F,
    off_slot_dead: DeadHost,
    build: Build,
    dead: Dead,
    abort_on_retire: bool,
) -> Result<SelectedTrapAdmission<T>, SelectedTrapAdmissionError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    DeadHost: FnOnce() -> T,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    let allocation_context = dreamvm_alloc::capture_context();
    let handle =
        tokio::runtime::Handle::try_current().map_err(|_| SelectedTrapAdmissionError::NoRuntime)?;
    let io = {
        let _scope = allocation_context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        AccountedFuture {
            future: Some(Box::pin(io)),
            context: allocation_context.clone(),
        }
    };

    if let Some(owner) = async_bif::owning_pid_attribution() {
        let wake = socket_delivery::waker_for_pid(owner);
        let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
        let store = Arc::clone(&slot);
        let (exit, ended) = ProducerExit::new(wake);
        let join_handle = handle.spawn(async move {
            let _exit = exit;
            let data = io.await;
            let _allocation_scope = allocation_context
                .as_ref()
                .map(dreamvm_alloc::AccountingContext::enter);
            publish(&store, data);
        });
        tracing::trace!(target: "dreamvm_resources::trap", "host_trap_future_resume_armed");
        return Ok(SelectedTrapAdmission::Trap(finish_slot_resume_future(
            slot,
            TrapProducer {
                task: TrapTask::Tokio(join_handle),
                ended,
                abort_on_retire,
            },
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

/// Submit source-bearing work without losing the original input on refusal.
///
/// The original operation slot owns the source before submission, during
/// effect-free refusal, and after the worker stores its result. Only the
/// worker takes the source temporarily; neither polling nor host work holds
/// the slot mutex across a syscall. Host panic retains the source for the
/// original failure recipe. No additional queue or source holder is created.
///
/// # Errors
/// Returns the exact original source on saturation. Permanent worker closure
/// completes the original failure recipe with that source instead of retrying.
///
/// # Panics
/// Panics without scheduler process attribution or if an accepted worker
/// violates its original source/result publication contract.
#[doc(hidden)]
pub fn trap_blocking_resume_future_with_source<S, T, OP, Build>(
    source: S,
    op: OP,
    build: Build,
) -> Result<dreamvm_error::TrapFuture, (BlockingSubmitError, S)>
where
    S: Send + 'static,
    T: Send + 'static,
    OP: FnOnce(&S, CancelToken) -> T + Send + 'static,
    Build: FnOnce(Option<T>, S) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    let Some(owner) = async_bif::owning_pid_attribution() else {
        panic!("yielding-to-trap admission requires one attributed scheduler process");
    };
    let allocation_context = dreamvm_alloc::capture_context();
    let accounting = crate::blocking_pool::current();
    let cancel = CancelToken::new();
    let guard = CancelOnDrop::new(cancel.clone());
    let wake = socket_delivery::waker_for_pid(owner);
    let slot = Arc::new(Mutex::new((Some(source), None)));
    let store = Arc::clone(&slot);
    let worker_cancel = cancel.clone();
    let work = move || {
        // The worker contains its own panic below, so the daemon hook must not
        // report it as a VM crash.
        let _caught = CaughtDispatch::new();
        let _allocation_scope = allocation_context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        if worker_cancel.is_cancelled() {
            return;
        }
        let source = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
            .take()
            .expect("one worker takes its original source");
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op(&source, worker_cancel)));
        let (reply, incident) = match outcome {
            Ok(reply) => (Some(reply), None),
            Err(incident) => (None, Some(incident)),
        };
        {
            let mut slot = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.0 = Some(source);
            slot.1 = Some(reply);
        }
        // The original source/result is durable before any external wake or
        // caught-payload destructor can panic.
        if let Some(incident) = incident
            && let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(secondary);
        }
        wake.wake();
    };
    let producer = match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            let admission = match crate::blocking_pool::admit_tokio(accounting.clone()) {
                Ok(admission) => admission,
                Err(_) => {
                    drop(work);
                    let source = slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0
                        .take()
                        .expect("refusal preserves original source");
                    return Err((BlockingSubmitError::Saturated, source));
                }
            };
            TrapProducer {
                task: TrapTask::Tokio(handle.spawn_blocking(move || {
                    let _admission = admission;
                    crate::blocking_pool::run_tracked(accounting.as_deref(), work)
                })),
                ended: Arc::new(AtomicBool::new(false)),
                abort_on_retire: true,
            }
        }
        Err(_) => match crate::blocking_pool::spawn_fallback(accounting.as_deref(), cancel, work) {
            Ok(task) => TrapProducer {
                task: TrapTask::Fallback(task),
                ended: Arc::new(AtomicBool::new(false)),
                abort_on_retire: true,
            },
            Err(error) => {
                let source = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0
                    .take()
                    .expect("refused queue never takes original source");
                match error {
                    crate::blocking_pool::FallbackSubmitError::Saturated => {
                        return Err((BlockingSubmitError::Saturated, source));
                    }
                    crate::blocking_pool::FallbackSubmitError::Closed => {
                        // A live VM can fail to create its worker set. Do not
                        // spin its continuation forever on a permanent refusal.
                        // Keep the exact source until its original dead recipe.
                        return Ok(Box::pin(async move {
                            TrapCompletion::Resume(build(None, source))
                        }));
                    }
                }
            }
        },
    };
    let mut build = Some(build);
    Ok(Box::pin(std::future::poll_fn(move |_cx| {
        let _keep_guard = &guard;
        let mut state = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reply = match state.1.take() {
            Some(reply) => reply,
            None if !producer.is_finished() => return Poll::Pending,
            None => None,
        };
        let source = state
            .0
            .take()
            .expect("finished worker retains its original source");
        drop(state);
        Poll::Ready(TrapCompletion::Resume(build
            .take()
            .expect("source recipe consumes once")(
            reply, source
        )))
    })))
}

#[cfg(test)]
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

    #[tokio::test]
    async fn source_bearing_refusal_preserves_exact_input_for_retry() {
        let accounting =
            Arc::new(crate::blocking_pool::BlockingPoolAccounting::with_unknown_pool_size());
        let mut credits = Vec::new();
        while let Ok(credit) = accounting.try_admit_tokio() {
            credits.push(credit);
        }
        crate::blocking_pool::set_current(accounting);
        async_bif::set_current_pid(test_pid());
        let input = vec![7_u8, 8, 9];
        let original = input.as_ptr() as usize;
        let runs = Arc::new(AtomicUsize::new(0));
        let attempted = Arc::clone(&runs);
        let refused = trap_blocking_resume_future_with_source(
            input,
            move |input, _| {
                attempted.fetch_add(1, Ordering::SeqCst);
                input.len()
            },
            |_reply, _input| return_ok(),
        );
        let input = match refused {
            Err((BlockingSubmitError::Saturated, input)) => input,
            _ => panic!("bounded admission must refuse before running the host effect"),
        };
        assert_eq!(input.as_ptr() as usize, original);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        drop(credits);
        let attempted = Arc::clone(&runs);
        let future = trap_blocking_resume_future_with_source(
            input,
            move |input, _| {
                attempted.fetch_add(1, Ordering::SeqCst);
                input.len()
            },
            move |reply, input| {
                assert_eq!(reply, Some(3));
                assert_eq!(input.as_ptr() as usize, original);
                return_ok()
            },
        )
        .expect("returned exact source can be resubmitted");
        async_bif::clear_current_pid();
        crate::blocking_pool::clear_current();
        assert!(matches!(
            await_completion(future).await,
            TrapCompletion::Resume(_)
        ));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn source_bearing_fallback_refusal_preserves_exact_input_for_retry() {
        assert!(tokio::runtime::Handle::try_current().is_err());
        let accounting =
            Arc::new(crate::blocking_pool::BlockingPoolAccounting::with_test_fallback_limits(1, 1));
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (started, ready) = std::sync::mpsc::channel();
        let worker_release = Arc::clone(&release);
        let first = accounting
            .spawn_fallback(CancelToken::new(), move || {
                started.send(()).unwrap();
                let (lock, condition) = &*worker_release;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = condition.wait(released).unwrap();
                }
            })
            .unwrap();
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let second = accounting
            .spawn_fallback(CancelToken::new(), || ())
            .unwrap();
        crate::blocking_pool::set_current(accounting);
        async_bif::set_current_pid(test_pid());
        let input = vec![7_u8, 8, 9];
        let original = input.as_ptr() as usize;
        let runs = Arc::new(AtomicUsize::new(0));
        let attempted = Arc::clone(&runs);
        let refusal = trap_blocking_resume_future_with_source(
            input,
            move |input, _| {
                attempted.fetch_add(1, Ordering::SeqCst);
                input.len()
            },
            |_reply, _input| return_ok(),
        );
        // Release the blocked original worker before any assertion can unwind.
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        let input = match refusal {
            Err((BlockingSubmitError::Saturated, input)) => input,
            _ => panic!("one busy worker and one queued job must refuse the next input"),
        };
        assert_eq!(input.as_ptr() as usize, original);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !first.is_finished() || !second.is_finished() {
            assert!(
                Instant::now() < deadline,
                "original fallback jobs did not finish"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let attempted = Arc::clone(&runs);
        let mut future = trap_blocking_resume_future_with_source(
            input,
            move |input, _| {
                attempted.fetch_add(1, Ordering::SeqCst);
                input.len()
            },
            move |reply, input| {
                assert_eq!(reply, Some(3));
                assert_eq!(input.as_ptr() as usize, original);
                return_ok()
            },
        )
        .expect("same no-runtime source can be resubmitted");
        async_bif::clear_current_pid();
        crate::blocking_pool::clear_current();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut context = Context::from_waker(std::task::Waker::noop());
        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(TrapCompletion::Resume(_)) => break,
                Poll::Pending => {
                    assert!(Instant::now() < deadline, "no-runtime retry did not finish");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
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

    #[tokio::test]
    async fn dropping_async_host_trap_retires_its_pending_source() {
        let (started, started_wait) = tokio::sync::oneshot::channel();
        let (source, source_wait) = tokio::sync::oneshot::channel::<()>();
        async_bif::set_current_pid(test_pid());
        let admitted = trap_future_resume_host(
            async move {
                // Receiver observes destruction of this original future-owned source.
                let _source = source;
                started.send(()).expect("observe original async admission");
                std::future::pending::<u32>().await
            },
            || 0,
            |_| panic!("cancelled source cannot build a reply"),
            || panic!("retired trap cannot build a dead reply"),
        )
        .expect("original async trap admission");
        async_bif::clear_current_pid();
        let SelectedTrapAdmission::Trap(trap) = admitted else {
            panic!("attributed caller owns the original trap");
        };
        tokio::time::timeout(Duration::from_secs(2), started_wait)
            .await
            .expect("original host operation starts")
            .expect("start signal");
        drop(trap);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), source_wait)
                .await
                .expect("cancelled async source retires")
                .is_err()
        );
    }

    async fn await_completion(mut completion: dreamvm_error::TrapFuture) -> TrapCompletion {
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

    /// A ready oneshot receiver reports `Pending` once the surrounding Tokio
    /// task spends its cooperative budget; a trap polled by hand never gets the
    /// budget refilled, so its body must opt out.
    #[tokio::test]
    async fn unconstrained_trap_future_completes_after_the_tokio_budget_is_spent() {
        std::future::poll_fn(|_| {
            let mut context = Context::from_waker(std::task::Waker::noop());
            let mut spent = false;
            for _ in 0..1024 {
                let (sender, mut receiver) = tokio::sync::oneshot::channel::<()>();
                sender.send(()).expect("receiver is alive");
                if Pin::new(&mut receiver).poll(&mut context).is_pending() {
                    spent = true;
                    break;
                }
            }
            assert!(spent, "the task budget must run out within one poll");

            let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
            sender.send(()).expect("receiver is alive");
            let mut trap = unconstrained_trap_future(async move {
                receiver.await.expect("sender sent");
                TrapCompletion::Resume(return_ok())
            });
            assert!(trap.as_mut().poll(&mut context).is_ready());
            Poll::Ready(())
        })
        .await;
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
            await_completion(future).await,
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn panicking_blocking_producer_wakes_the_scheduler_for_its_dead_recipe() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&wakes);
        socket_delivery::current_or_fallback().register_waker(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        async_bif::set_current_pid(test_pid());
        let dead_built = Arc::new(AtomicUsize::new(0));
        let built = Arc::clone(&dead_built);
        let mut future = trap_blocking_resume_future_with(
            |_cancel| -> u32 { panic!("deliberate native worker panic") },
            |_| panic!("a panicked worker publishes no result"),
            move || {
                built.fetch_add(1, Ordering::SeqCst);
                return_ok()
            },
        )
        .expect("yielding worker is admitted");
        async_bif::clear_current_pid();

        let deadline = Instant::now() + Duration::from_secs(2);
        while wakes.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "a panicking producer never woke the scheduler"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // The wake alone must be enough: no second event arrives to re-poll.
        let mut context = Context::from_waker(std::task::Waker::noop());
        assert!(matches!(
            future.as_mut().poll(&mut context),
            Poll::Ready(TrapCompletion::Resume(_))
        ));
        assert_eq!(dead_built.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn contained_worker_panics_are_marked_as_caught_dispatch() {
        async_bif::set_current_pid(test_pid());
        let tokio_worker = trap_blocking_resume_future_with(
            |_cancel| crate::native_panic::in_caught_dispatch(),
            |caught| {
                assert!(caught, "tokio blocking worker runs under CaughtDispatch");
                return_ok()
            },
            return_ok,
        )
        .expect("yielding worker is admitted");
        let sourced = trap_blocking_resume_future_with_source(
            (),
            |(), _cancel| crate::native_panic::in_caught_dispatch(),
            |caught, ()| {
                assert_eq!(
                    caught,
                    Some(true),
                    "source-bearing worker runs under CaughtDispatch"
                );
                return_ok()
            },
        )
        .unwrap_or_else(|_| panic!("source-bearing worker is admitted"));
        async_bif::clear_current_pid();
        assert!(matches!(
            await_completion(tokio_worker).await,
            TrapCompletion::Resume(_)
        ));
        assert!(matches!(
            await_completion(sourced).await,
            TrapCompletion::Resume(_)
        ));
    }

    #[test]
    fn fallback_worker_panics_are_marked_as_caught_dispatch() {
        let (seen, observed) = std::sync::mpsc::channel();
        let task = crate::blocking_pool::spawn_fallback(None, CancelToken::new(), move || {
            seen.send(crate::native_panic::in_caught_dispatch())
                .expect("observe fallback worker");
            panic!("deliberate fallback worker panic")
        })
        .unwrap_or_else(|_| panic!("fallback worker is admitted"));
        assert!(
            observed
                .recv_timeout(Duration::from_secs(2))
                .expect("fallback worker runs"),
            "the fallback worker contains its panic under CaughtDispatch"
        );
        drop(task);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn detached_work_survives_the_death_of_its_trap_owner() {
        let (finished_tx, finished) = tokio::sync::oneshot::channel();
        async_bif::set_current_pid(test_pid());
        let work = DetachPolicy::at_admission().start(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            finished_tx.send(()).expect("observe committed write");
        });
        let admitted = trap_future_resume_host(work, || None, |_| return_ok(), return_ok)
            .expect("host trap admission");
        async_bif::clear_current_pid();
        let SelectedTrapAdmission::Trap(trap) = admitted else {
            panic!("attributed caller owns the trap");
        };
        // The caller dies before its producer has polled even once.
        drop(trap);
        tokio::time::timeout(Duration::from_secs(2), finished)
            .await
            .expect("committed work runs to completion")
            .expect("detached task reports");
    }
}
