//! Per-VM accounting and no-runtime fallback for blocking DREAM work.
//!
//! Tokio exposes the pool's current worker population, not its configured
//! ceiling. [`BlockingPoolAccounting::pool_size`] is therefore known only when
//! DREAM's composition root configured the runtime and supplied that exact
//! value. A host-lent or shared runtime reports `None`; guessing from Tokio's
//! live metrics would turn a changing population into a fictitious cap.
//!
//! The in-flight gauge counts DREAM closures, not every job on a shared Tokio
//! runtime. An offload site clones its VM's accounting handle before crossing
//! the async or blocking boundary and calls
//! [`BlockingPoolAccounting::run_tracked`] inside the closure, so the charge
//! stays with the submitting VM even though scheduler thread-local state is
//! absent on the pool worker. No in-tree scheduler installs this accounting
//! today; the selected `dreamvm:blocking_pool_info/0` diagnostic reports the
//! `Thread` thread-home permits and ceiling instead.
//!
//! Tokio bounds its worker population but not its submission queue. A caller
//! that admits offload work through this module gets a per-VM bound before
//! `spawn_blocking`: one reservation per known worker plus a short queue. A
//! host-lent runtime with an unknown ceiling gets only the queue allowance.
//!
//! When a caller drives the fallback utility and no Tokio runtime is entered,
//! the same VM handle lazily owns four reusable standard workers and a
//! bounded waiting queue. Saturation is an admission error; it never creates
//! another thread. Dropping the VM handle closes the queue and lets idle
//! workers exit without making VM shutdown wait for an uninterruptible
//! syscall already in progress.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock, RwLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
};
use std::task::{Context, Poll, Waker};

use crate::cancel::CancelToken;

// Four workers let unrelated file operations make progress without turning a
// no-runtime drive into an unbounded source of host threads. This is an
// internal safety default, not a public resource-policy knob; Tokio runtimes
// continue to use their own configured blocking-pool ceiling.
const FALLBACK_WORKER_COUNT: usize = 4;

// Sixteen waiting jobs per worker absorbs short bursts while keeping retained
// closures and abandoned work strictly bounded. Admission beyond this point is
// explicit overload rather than hidden thread growth.
const FALLBACK_QUEUE_CAPACITY: usize = 64;

// Tokio bounds its blocking worker population but not the submission queue.
// DREAM admits at most one job per configured worker plus this short burst.
// Host-lent runtimes do not expose their ceiling, so they receive the burst
// allowance alone rather than an invented worker count.
const TOKIO_QUEUE_CAPACITY: usize = 64;

type FallbackJob = Box<dyn FnOnce() + Send + 'static>;

struct FallbackBlockingPool {
    sender: Option<SyncSender<FallbackJob>>,
    workers: Vec<std::thread::JoinHandle<()>>,
    live_workers: Arc<AtomicUsize>,
}

impl std::fmt::Debug for FallbackBlockingPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FallbackBlockingPool")
            .field("workers", &self.workers.len())
            .field("live_workers", &self.live_workers.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl FallbackBlockingPool {
    fn new(worker_count: usize, queue_capacity: usize) -> std::io::Result<Self> {
        Self::new_with_spawn(
            worker_count,
            queue_capacity,
            |index, receiver, live_workers| {
                std::thread::Builder::new()
                    .name(format!("dreamvm-blocking-{index}"))
                    .spawn(move || run_fallback_worker(receiver, live_workers))
            },
        )
    }

    fn new_with_spawn<S>(
        worker_count: usize,
        queue_capacity: usize,
        mut spawn: S,
    ) -> std::io::Result<Self>
    where
        S: FnMut(
            usize,
            Arc<Mutex<Receiver<FallbackJob>>>,
            Arc<AtomicUsize>,
        ) -> std::io::Result<std::thread::JoinHandle<()>>,
    {
        if worker_count == 0 || queue_capacity == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "fallback blocking pool limits must be non-zero",
            ));
        }

        let (sender, receiver) = sync_channel::<FallbackJob>(queue_capacity);
        let receiver = Arc::new(Mutex::new(receiver));
        let live_workers = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            // If a later spawn fails, returning drops the sole sender and the
            // already-started workers observe disconnection and exit. Their
            // handles may detach, but no worker or receiver remains stranded.
            let worker = spawn(index, Arc::clone(&receiver), Arc::clone(&live_workers))?;
            workers.push(worker);
        }
        Ok(Self {
            sender: Some(sender),
            workers,
            live_workers,
        })
    }

    fn submit<T, F>(
        &self,
        cancel: CancelToken,
        work: F,
    ) -> Result<FallbackTask<T>, FallbackSubmitError>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let state = Arc::new(FallbackTaskState::new());
        let complete = Arc::clone(&state);
        // The job runs on behalf of the submitting VM, so its settings,
        // accounting, and environment follow it onto the worker.
        let context = crate::vm_settings::current_context();
        let job: FallbackJob = Box::new(move || {
            let previous = crate::vm_settings::install(context);
            let result = if cancel.is_cancelled() {
                Err(FallbackTaskError::Cancelled)
            } else {
                // The panic is contained here; the daemon hook must not
                // report it as a VM crash.
                let _caught = crate::native_panic::CaughtDispatch::new();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                    .map_err(|_| FallbackTaskError::Panicked)
            };
            crate::vm_settings::install(previous);
            complete.complete(result);
        });
        let sender = self.sender.as_ref().ok_or(FallbackSubmitError::Closed)?;
        match sender.try_send(job) {
            Ok(()) => Ok(FallbackTask { state }),
            Err(TrySendError::Full(_)) => Err(FallbackSubmitError::Saturated),
            Err(TrySendError::Disconnected(_)) => Err(FallbackSubmitError::Closed),
        }
    }
}

impl Drop for FallbackBlockingPool {
    fn drop(&mut self) {
        // Closing the sender wakes idle workers and prevents new admission.
        // Do not join here: a file syscall already running on one worker may be
        // uninterruptible, and VM teardown must not block on it. The bounded
        // worker set drains or skips already-admitted jobs, then exits.
        self.sender.take();
        self.workers.clear();
    }
}

fn run_fallback_worker(
    receiver: Arc<Mutex<Receiver<FallbackJob>>>,
    live_workers: Arc<AtomicUsize>,
) {
    struct LiveWorker(Arc<AtomicUsize>);

    impl Drop for LiveWorker {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Release);
        }
    }

    live_workers.fetch_add(1, Ordering::Release);
    let _live = LiveWorker(live_workers);
    loop {
        let received = receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recv();
        let Ok(job) = received else {
            break;
        };
        job();
    }
}

/// Failure to admit work to the bounded no-runtime fallback.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackSubmitError {
    /// Every queue slot is occupied.
    Saturated,
    /// The worker set is unavailable or shutting down.
    Closed,
}

/// Terminal state of one admitted fallback job.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackTaskError {
    /// The owning trap was cancelled before the job began.
    Cancelled,
    /// The job panicked; the worker remained alive.
    Panicked,
}

struct FallbackTaskInner<T> {
    result: Option<Result<T, FallbackTaskError>>,
    waker: Option<Waker>,
}

struct FallbackTaskState<T> {
    finished: AtomicBool,
    inner: Mutex<FallbackTaskInner<T>>,
}

impl<T> FallbackTaskState<T> {
    fn new() -> Self {
        Self {
            finished: AtomicBool::new(false),
            inner: Mutex::new(FallbackTaskInner {
                result: None,
                waker: None,
            }),
        }
    }

    fn lock_inner(&self) -> MutexGuard<'_, FallbackTaskInner<T>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn complete(&self, result: Result<T, FallbackTaskError>) {
        let wake = {
            let mut inner = self.lock_inner();
            inner.result = Some(result);
            self.finished.store(true, Ordering::Release);
            inner.waker.take()
        };
        if let Some(waker) = wake {
            waker.wake();
        }
    }

    /// Takes the result, or registers `caller` to be woken when it arrives.
    ///
    /// Cloning or dropping a waker runs executor code that may take this
    /// state's lock, so both happen with the lock released. `clone_waker` is
    /// `Waker::clone`; a test substitutes its own to observe that.
    fn poll_result(
        &self,
        caller: &Waker,
        clone_waker: impl FnOnce(&Waker) -> Waker,
    ) -> Poll<Result<T, FallbackTaskError>> {
        let wakes_caller = |registered: &Option<Waker>| {
            registered
                .as_ref()
                .is_some_and(|waker| waker.will_wake(caller))
        };
        {
            let mut inner = self.lock_inner();
            if let Some(result) = inner.result.take() {
                return Poll::Ready(result);
            }
            // Re-polls from the same task keep the registered waker.
            if wakes_caller(&inner.waker) {
                return Poll::Pending;
            }
        }
        let waker = clone_waker(caller);
        let mut inner = self.lock_inner();
        // The job may have completed meanwhile, with this waker not yet there.
        let result = inner.result.take();
        let unused = if result.is_some() || wakes_caller(&inner.waker) {
            Some(waker)
        } else {
            inner.waker.replace(waker)
        };
        drop(inner);
        drop(unused);
        result.map_or(Poll::Pending, Poll::Ready)
    }
}

/// A reactor-independent completion handle for one fallback job.
#[doc(hidden)]
pub struct FallbackTask<T> {
    state: Arc<FallbackTaskState<T>>,
}

impl<T> FallbackTask<T> {
    /// Whether the worker has published this job's terminal state.
    pub fn is_finished(&self) -> bool {
        self.state.finished.load(Ordering::Acquire)
    }
}

impl<T> Drop for FallbackTask<T> {
    /// An abandoned waiter releases its registered waker now; the job keeps
    /// running and only its result is discarded.
    fn drop(&mut self) {
        let abandoned = self.state.lock_inner().waker.take();
        drop(abandoned);
    }
}

impl<T> Future for FallbackTask<T> {
    type Output = Result<T, FallbackTaskError>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        self.state.poll_result(context.waker(), Waker::clone)
    }
}

/// Blocking-pool observability owned by one VM/runtime composition.
#[derive(Debug)]
pub struct BlockingPoolAccounting {
    pool_size: RwLock<Option<usize>>,
    in_flight: Arc<AtomicUsize>,
    admitted: AtomicUsize,
    fallback: Mutex<Option<Arc<FallbackBlockingPool>>>,
}

impl BlockingPoolAccounting {
    /// Create accounting for a host-supplied runtime whose ceiling is unknown.
    pub fn with_unknown_pool_size() -> Self {
        Self {
            pool_size: RwLock::new(None),
            in_flight: Arc::new(AtomicUsize::new(0)),
            admitted: AtomicUsize::new(0),
            fallback: Mutex::new(None),
        }
    }

    /// Configured ceiling, when the runtime composition supplied one.
    pub fn pool_size(&self) -> Option<usize> {
        *self
            .pool_size
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Apply the ceiling selected by this VM's runtime composition.
    ///
    /// Runtime assembly calls this before driving scheduler work. `None` is an
    /// explicit declaration that a host-lent runtime did not provide its cap.
    pub fn configure_pool_size(&self, pool_size: Option<usize>) {
        *self
            .pool_size
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = pool_size;
    }

    /// Number of this VM's DREAM offload closures currently executing.
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    /// Reserve one bounded Tokio blocking-pool submission for this VM.
    #[doc(hidden)]
    pub fn try_admit_tokio(self: &Arc<Self>) -> Result<BlockingAdmission, BlockingAdmissionError> {
        let limit = self
            .pool_size()
            .unwrap_or(0)
            .saturating_add(TOKIO_QUEUE_CAPACITY);
        let admitted = self
            .admitted
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < limit).then_some(current + 1)
            });
        match admitted {
            Ok(_) => Ok(BlockingAdmission {
                accounting: Arc::clone(self),
            }),
            Err(_) => Err(BlockingAdmissionError::Saturated),
        }
    }

    /// Run one closure while charging it to this VM's in-flight gauge.
    pub fn run_tracked<T>(&self, work: impl FnOnce() -> T) -> T {
        run_tracked_counter(&self.in_flight, work)
    }

    /// Admit work to this VM's bounded standard-worker fallback.
    ///
    /// Higher layers call this only when no Tokio runtime is entered. Jobs
    /// share a lazily created worker set; queue saturation is explicit rather
    /// than creating another host thread.
    #[doc(hidden)]
    pub fn spawn_fallback<T, F>(
        &self,
        cancel: CancelToken,
        work: F,
    ) -> Result<FallbackTask<T>, FallbackSubmitError>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let pool = {
            let mut fallback = self
                .fallback
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if fallback.is_none() {
                let pool =
                    FallbackBlockingPool::new(FALLBACK_WORKER_COUNT, FALLBACK_QUEUE_CAPACITY)
                        .map_err(|_| FallbackSubmitError::Closed)?;
                *fallback = Some(Arc::new(pool));
            }
            Arc::clone(fallback.as_ref().expect("fallback initialized"))
        };
        let in_flight = Arc::clone(&self.in_flight);
        pool.submit(cancel, move || run_tracked_counter(&in_flight, work))
    }
}

/// Failure to admit a Tokio blocking job without exceeding the per-VM bound.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockingAdmissionError {
    /// The configured worker allowance and bounded queue are both occupied.
    Saturated,
}

/// Reservation released when a submitted blocking closure runs or is dropped.
#[doc(hidden)]
pub struct BlockingAdmission {
    accounting: Arc<BlockingPoolAccounting>,
}

impl BlockingAdmission {
    #[must_use]
    pub fn owner(&self) -> &Arc<BlockingPoolAccounting> {
        &self.accounting
    }
}

impl Drop for BlockingAdmission {
    fn drop(&mut self) {
        let previous = self.accounting.admitted.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "blocking admission counter underflow");
    }
}

fn run_tracked_counter<T>(in_flight: &AtomicUsize, work: impl FnOnce() -> T) -> T {
    struct InFlightGuard<'a>(&'a AtomicUsize);

    impl Drop for InFlightGuard<'_> {
        fn drop(&mut self) {
            let previous = self.0.fetch_sub(1, Ordering::Relaxed);
            debug_assert!(previous > 0, "blocking-pool in-flight counter underflow");
        }
    }

    in_flight.fetch_add(1, Ordering::Relaxed);
    let _guard = InFlightGuard(in_flight);
    work()
}

impl Default for BlockingPoolAccounting {
    fn default() -> Self {
        Self::with_unknown_pool_size()
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<BlockingPoolAccounting>>> = const { RefCell::new(None) };
}

/// Install the current scheduler's VM accounting on this thread.
pub fn set_current(accounting: Arc<BlockingPoolAccounting>) {
    CURRENT.with(|slot| *slot.borrow_mut() = Some(accounting));
}

/// Clear the scheduler-thread accounting installation.
pub fn clear_current() {
    CURRENT.with(|slot| *slot.borrow_mut() = None);
}

/// Clone the current VM's accounting handle, if a scheduler installed one.
///
/// Call this before constructing an async future or `spawn_blocking` closure.
pub fn current() -> Option<Arc<BlockingPoolAccounting>> {
    CURRENT.with(|slot| slot.borrow().clone())
}

/// The one process-wide bounded owner for callers that pass no VM accounting
/// handle. Focused attributed tests do this; a caller that owns a VM handle
/// passes that handle instead.
fn unattributed_accounting() -> &'static Arc<BlockingPoolAccounting> {
    static UNATTRIBUTED: OnceLock<Arc<BlockingPoolAccounting>> = OnceLock::new();
    UNATTRIBUTED.get_or_init(|| Arc::new(BlockingPoolAccounting::default()))
}

/// Reserve a bounded Tokio submission against the caller-supplied VM
/// accounting handle.
///
/// A caller that installed a VM accounting handle passes it here; a caller
/// that passes `None` (focused attributed tests do) admits against a
/// process-wide bounded owner instead. No in-tree scheduler installs a
/// handle today.
#[doc(hidden)]
pub fn admit_tokio(
    accounting: Option<Arc<BlockingPoolAccounting>>,
) -> Result<BlockingAdmission, BlockingAdmissionError> {
    accounting
        .unwrap_or_else(|| Arc::clone(unattributed_accounting()))
        .try_admit_tokio()
}

/// Run work against a previously captured VM handle, or untracked when no VM
/// was installed (for example a direct off-slot unit-test call).
pub fn run_tracked<T>(accounting: Option<&BlockingPoolAccounting>, work: impl FnOnce() -> T) -> T {
    match accounting {
        Some(accounting) => accounting.run_tracked(work),
        None => work(),
    }
}

/// Submit to the caller-supplied VM's bounded fallback, or to a process-wide
/// owner for callers that pass no VM accounting handle (focused attributed
/// tests do).
#[doc(hidden)]
pub fn spawn_fallback<T, F>(
    accounting: Option<&BlockingPoolAccounting>,
    cancel: CancelToken,
    work: F,
) -> Result<FallbackTask<T>, FallbackSubmitError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    accounting
        .unwrap_or_else(|| unattributed_accounting())
        .spawn_fallback(cancel, work)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelOnDrop;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::task::{Wake, Waker};
    use std::time::{Duration, Instant};

    fn accounting_with_pool_size(pool_size: usize) -> BlockingPoolAccounting {
        let accounting = BlockingPoolAccounting::default();
        accounting.configure_pool_size(Some(pool_size));
        accounting
    }

    fn wait_for<T>(mut task: FallbackTask<T>) -> Result<T, FallbackTaskError> {
        struct ThreadWake(std::thread::Thread);

        impl Wake for ThreadWake {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }

            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
        let mut context = Context::from_waker(&waker);
        loop {
            match Pin::new(&mut task).poll(&mut context) {
                Poll::Ready(result) => return result,
                Poll::Pending => std::thread::park(),
            }
        }
    }

    fn accounting_with_pool(worker_count: usize, queue_capacity: usize) -> BlockingPoolAccounting {
        let accounting = BlockingPoolAccounting::with_unknown_pool_size();
        *accounting.fallback.lock().expect("fallback lock") = Some(Arc::new(
            FallbackBlockingPool::new(worker_count, queue_capacity).expect("fallback pool"),
        ));
        accounting
    }

    /// A waker that, when its last clone drops, probes the task-state lock and
    /// records whether it was free. A waker dropped under the lock reports
    /// held (the probe never blocks), so a regression fails instead of
    /// deadlocking or passing silently.
    struct LockProbe {
        state: Arc<FallbackTaskState<u32>>,
        free_at_drop: Arc<Mutex<Vec<bool>>>,
    }

    impl LockProbe {
        fn waker(state: &Arc<FallbackTaskState<u32>>) -> (Waker, Arc<Mutex<Vec<bool>>>) {
            let free_at_drop = Arc::new(Mutex::new(Vec::new()));
            let probe = Arc::new(Self {
                state: Arc::clone(state),
                free_at_drop: Arc::clone(&free_at_drop),
            });
            (Waker::from(probe), free_at_drop)
        }
    }

    impl Wake for LockProbe {
        fn wake(self: Arc<Self>) {
            self.state.complete(Ok(0));
        }
    }

    impl Drop for LockProbe {
        fn drop(&mut self) {
            let free = !matches!(
                self.state.inner.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            );
            self.free_at_drop.lock().expect("verdicts").push(free);
        }
    }

    #[test]
    fn repoll_drops_the_displaced_waker_outside_the_task_state_lock() {
        use std::future::Future;

        let state = Arc::new(FallbackTaskState::new());
        let mut task = FallbackTask {
            state: Arc::clone(&state),
        };

        // Register the probing waker, then drop the test's clone so the
        // registered waker holds the last one.
        let (registered, verdicts) = LockProbe::waker(&state);
        let mut context = Context::from_waker(&registered);
        assert!(matches!(
            Pin::new(&mut task).poll(&mut context),
            Poll::Pending
        ));
        drop(registered);
        assert!(
            verdicts.lock().expect("verdicts").is_empty(),
            "still registered"
        );

        // A repoll from a different task displaces the registered waker; the
        // displaced waker's final clone must drop after the lock releases.
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(
            Pin::new(&mut task).poll(&mut context),
            Poll::Pending
        ));
        assert_eq!(
            *verdicts.lock().expect("verdicts"),
            [true],
            "the displaced waker dropped once, with the lock free"
        );
    }

    /// A waker's clone runs executor code, so `poll` clones with the task-state
    /// lock free, and a job that completes during the clone is not missed even
    /// though it found no waker to wake.
    #[test]
    fn poll_clones_the_waker_unlocked_and_rechecks_the_result() {
        let state = FallbackTaskState::new();
        let polled = state.poll_result(Waker::noop(), |waker| {
            assert!(
                state.inner.try_lock().is_ok(),
                "the task-state lock is free during the clone"
            );
            state.complete(Ok(7_u32));
            waker.clone()
        });
        assert_eq!(polled, Poll::Ready(Ok(7)));
    }

    #[test]
    fn dropping_the_task_releases_its_registered_waker_before_the_job_finishes() {
        struct Idle(AtomicBool);
        impl Wake for Idle {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Release);
            }
        }

        let state = Arc::new(FallbackTaskState::<u32>::new());
        let mut task = FallbackTask {
            state: Arc::clone(&state),
        };
        let probe = Arc::new(Idle(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&probe));
        assert!(matches!(
            Pin::new(&mut task).poll(&mut Context::from_waker(&waker)),
            Poll::Pending
        ));
        drop(waker);
        assert_eq!(Arc::strong_count(&probe), 2, "the task state holds one");

        drop(task);

        assert_eq!(
            Arc::strong_count(&probe),
            1,
            "an unfinished job must not keep the abandoned waiter's waker"
        );
        state.complete(Ok(1));
    }

    /// An abandoned waiter's registered waker drops after the task-state lock
    /// releases: waker destructors run executor code that may re-enter it.
    #[test]
    fn dropping_the_task_drops_its_waker_outside_the_task_state_lock() {
        use std::future::Future;

        let state = Arc::new(FallbackTaskState::<u32>::new());
        let mut task = FallbackTask {
            state: Arc::clone(&state),
        };
        let (waker, verdicts) = LockProbe::waker(&state);
        assert!(matches!(
            Pin::new(&mut task).poll(&mut Context::from_waker(&waker)),
            Poll::Pending
        ));
        drop(waker);

        drop(task);

        assert_eq!(*verdicts.lock().expect("verdicts"), [true]);
    }

    #[test]
    fn repoll_from_the_same_task_does_not_clone_again() {
        let state = FallbackTaskState::<u32>::new();
        assert!(state.poll_result(Waker::noop(), Waker::clone).is_pending());
        let repolled = state.poll_result(Waker::noop(), |_| panic!("cloned a registered waker"));
        assert!(repolled.is_pending());
    }

    #[test]
    fn known_and_unknown_ceilings_are_explicit() {
        assert_eq!(accounting_with_pool_size(17).pool_size(), Some(17));
        assert_eq!(
            BlockingPoolAccounting::with_unknown_pool_size().pool_size(),
            None
        );
    }

    #[test]
    fn tokio_submission_admission_is_bounded_and_reusable() {
        let accounting = Arc::new(accounting_with_pool_size(1));
        let mut reservations = Vec::new();
        for _ in 0..=TOKIO_QUEUE_CAPACITY {
            reservations.push(
                accounting
                    .try_admit_tokio()
                    .expect("worker and queue allowance admit"),
            );
        }
        assert!(matches!(
            accounting.try_admit_tokio(),
            Err(BlockingAdmissionError::Saturated)
        ));

        reservations.pop();
        assert!(accounting.try_admit_tokio().is_ok());
    }

    #[test]
    fn tracked_work_is_isolated_and_releases_on_unwind() {
        let a = accounting_with_pool_size(3);
        let b = BlockingPoolAccounting::with_unknown_pool_size();

        let result = std::panic::catch_unwind(|| {
            a.run_tracked(|| {
                assert_eq!(a.in_flight(), 1);
                assert_eq!(b.in_flight(), 0);
                panic!("simulated blocking worker panic");
            });
        });

        assert!(result.is_err());
        assert_eq!(a.in_flight(), 0);
        assert_eq!(b.in_flight(), 0);
    }

    #[test]
    fn captured_handle_survives_cleared_context_and_recreation_is_empty() {
        let old = Arc::new(accounting_with_pool_size(5));
        set_current(Arc::clone(&old));
        let captured = current().expect("installed accounting");
        clear_current();

        let worker_accounting = Arc::clone(&captured);
        std::thread::spawn(move || {
            worker_accounting.run_tracked(|| {
                assert!(current().is_none());
                assert_eq!(worker_accounting.in_flight(), 1);
            });
        })
        .join()
        .unwrap();
        drop(old);
        drop(captured);

        let recreated = accounting_with_pool_size(5);
        assert_eq!(recreated.in_flight(), 0);
    }

    #[test]
    fn concurrent_vms_count_only_their_own_work() {
        let a = Arc::new(accounting_with_pool_size(2));
        let b = Arc::new(BlockingPoolAccounting::with_unknown_pool_size());
        let entered = Arc::new(std::sync::Barrier::new(3));
        let release = Arc::new(std::sync::Barrier::new(3));

        let worker = |accounting: Arc<BlockingPoolAccounting>| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                accounting.run_tracked(|| {
                    entered.wait();
                    release.wait();
                });
            })
        };
        let a_worker = worker(Arc::clone(&a));
        let b_worker = worker(Arc::clone(&b));

        entered.wait();
        assert_eq!(a.in_flight(), 1);
        assert_eq!(b.in_flight(), 1);
        release.wait();
        a_worker.join().unwrap();
        b_worker.join().unwrap();
        assert_eq!(a.in_flight(), 0);
        assert_eq!(b.in_flight(), 0);
    }

    #[test]
    fn fallback_burst_is_bounded_and_reports_saturation() {
        let accounting = accounting_with_pool(1, 1);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first = accounting
            .spawn_fallback(CancelToken::never(), move || {
                entered_tx.send(()).expect("report entry");
                release_rx.recv().expect("release first worker");
                1
            })
            .expect("first job admitted");
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first job entered");

        let second = accounting
            .spawn_fallback(CancelToken::never(), || 2)
            .expect("one queued job admitted");
        assert!(
            matches!(
                accounting.spawn_fallback(CancelToken::never(), || 3),
                Err(FallbackSubmitError::Saturated)
            ),
            "the bounded queue must reject a burst instead of creating a thread"
        );

        release_tx.send(()).expect("release first job");
        assert_eq!(wait_for(first), Ok(1));
        assert_eq!(wait_for(second), Ok(2));
        assert_eq!(accounting.in_flight(), 0);
    }

    #[test]
    fn partial_worker_creation_failure_releases_started_workers() {
        let mut observed_live_workers = None;
        let error = FallbackBlockingPool::new_with_spawn(2, 1, |index, receiver, live_workers| {
            observed_live_workers = Some(Arc::clone(&live_workers));
            if index == 1 {
                return Err(std::io::Error::other("injected worker-start failure"));
            }

            let observed = Arc::clone(&live_workers);
            let worker = std::thread::spawn(move || run_fallback_worker(receiver, live_workers));
            let deadline = Instant::now() + Duration::from_secs(1);
            while observed.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
                std::thread::yield_now();
            }
            assert_eq!(observed.load(Ordering::Acquire), 1);
            Ok(worker)
        })
        .expect_err("the injected second worker start must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::Other);

        let live_workers = observed_live_workers.expect("worker gauge captured");
        let deadline = Instant::now() + Duration::from_secs(1);
        while live_workers.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(
            live_workers.load(Ordering::Acquire),
            0,
            "dropping the sender on partial construction must release started workers"
        );
    }

    #[test]
    fn queued_cancellation_skips_the_body_and_accounting_charge() {
        let accounting = accounting_with_pool(1, 2);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first = accounting
            .spawn_fallback(CancelToken::never(), move || {
                entered_tx.send(()).expect("report entry");
                release_rx.recv().expect("release first worker");
            })
            .expect("first job admitted");
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first job entered");
        assert_eq!(accounting.in_flight(), 1);

        let ran = Arc::new(AtomicBool::new(false));
        let ran_on_worker = Arc::clone(&ran);
        let token = CancelToken::new();
        let guard = CancelOnDrop::new(token.clone());
        let queued = accounting
            .spawn_fallback(token, move || ran_on_worker.store(true, Ordering::Release))
            .expect("queued job admitted");
        drop(guard);
        release_tx.send(()).expect("release first job");

        assert_eq!(wait_for(first), Ok(()));
        assert_eq!(wait_for(queued), Err(FallbackTaskError::Cancelled));
        assert!(!ran.load(Ordering::Acquire));
        assert_eq!(accounting.in_flight(), 0);
    }

    #[test]
    fn fallback_panic_releases_accounting_and_keeps_the_worker_alive() {
        let accounting = accounting_with_pool(1, 1);
        let panicked = accounting
            .spawn_fallback(CancelToken::never(), || -> usize {
                panic!("injected fallback panic")
            })
            .expect("panicking job admitted");
        assert_eq!(wait_for(panicked), Err(FallbackTaskError::Panicked));
        assert_eq!(accounting.in_flight(), 0);

        let healthy = accounting
            .spawn_fallback(CancelToken::never(), || 42)
            .expect("worker accepts work after a panic");
        assert_eq!(wait_for(healthy), Ok(42));
        assert_eq!(accounting.in_flight(), 0);
    }

    #[test]
    fn dropping_the_vm_owner_releases_idle_fallback_workers() {
        let accounting = accounting_with_pool(2, 1);
        let live_workers = Arc::clone(
            &accounting
                .fallback
                .lock()
                .expect("fallback lock")
                .as_ref()
                .expect("fallback installed")
                .live_workers,
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while live_workers.load(Ordering::Acquire) < 2 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(live_workers.load(Ordering::Acquire), 2);

        drop(accounting);
        let deadline = Instant::now() + Duration::from_secs(1);
        while live_workers.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(
            live_workers.load(Ordering::Acquire),
            0,
            "closing the VM-owned sender must let idle fallback workers exit"
        );
    }

    // -- Lock poisoning -----------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_ceiling_lock_does_not_disable_pool_sizing() {
        let accounting = std::sync::Arc::new(accounting_with_pool_size(8));

        let owner = std::sync::Arc::clone(&accounting);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.pool_size.write().expect("ceiling lock");
                panic!("poison the ceiling lock");
            })
            .join()
            .is_err()
        );

        assert_eq!(accounting.pool_size(), Some(8));
        accounting.configure_pool_size(None);
        assert_eq!(accounting.pool_size(), None);
    }
}
