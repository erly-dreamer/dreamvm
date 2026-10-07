//! Per-VM accounting and no-runtime fallback for blocking DREAM work.
//!
//! Tokio exposes the pool's current worker population, not its configured
//! ceiling. [`BlockingPoolAccounting::pool_size`] is therefore known only when
//! DREAM's composition root configured the runtime and supplied that exact
//! value. A host-lent or shared runtime reports `None`; guessing from Tokio's
//! live metrics would turn a changing population into a fictitious cap.
//!
//! The in-flight gauge counts DREAM closures, not every job on a shared Tokio
//! runtime. Submission sites clone the current VM's accounting handle before
//! crossing the async or blocking boundary, then call
//! [`BlockingPoolAccounting::run_tracked`] inside the closure. The charge stays
//! with the submitting VM even though scheduler thread-local state is absent on
//! the pool worker.
//!
//! Tokio bounds its worker population but not its submission queue. DREAM adds
//! a per-VM admission bound before `spawn_blocking`: one reservation per known
//! worker plus a short queue. A host-lent runtime with an unknown ceiling gets
//! only the queue allowance.
//!
//! When no Tokio runtime is entered, the same VM handle lazily owns four
//! reusable standard workers and a bounded waiting queue. Saturation is an
//! admission error; it never creates another thread. Dropping the VM handle
//! closes the queue and lets idle workers exit without making VM shutdown wait
//! for an uninterruptible syscall already in progress.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex, OnceLock, RwLock,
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
        let job: FallbackJob = Box::new(move || {
            let result = if cancel.is_cancelled() {
                Err(FallbackTaskError::Cancelled)
            } else {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                    .map_err(|_| FallbackTaskError::Panicked)
            };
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

    fn complete(&self, result: Result<T, FallbackTaskError>) {
        let wake = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.result = Some(result);
            self.finished.store(true, Ordering::Release);
            inner.waker.take()
        };
        if let Some(waker) = wake {
            waker.wake();
        }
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

impl<T> Future for FallbackTask<T> {
    type Output = Result<T, FallbackTaskError>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = inner.result.take() {
            Poll::Ready(result)
        } else {
            inner.waker = Some(context.waker().clone());
            Poll::Pending
        }
    }
}

#[derive(Clone, Debug)]
struct WorkerCpuObserver {
    metrics: Arc<crate::runtime_metrics::RuntimeMetrics>,
    sample: fn() -> Option<u64>,
}

/// Blocking-pool observability owned by one VM/runtime composition.
#[derive(Debug)]
pub struct BlockingPoolAccounting {
    pool_size: RwLock<Option<usize>>,
    cpu_observer: OnceLock<WorkerCpuObserver>,
    in_flight: Arc<AtomicUsize>,
    admitted: AtomicUsize,
    fallback: Mutex<Option<Arc<FallbackBlockingPool>>>,
}

impl BlockingPoolAccounting {
    /// Create accounting for a runtime whose configured ceiling is known.
    pub fn with_known_pool_size(pool_size: usize) -> Self {
        Self {
            pool_size: RwLock::new(Some(pool_size)),
            cpu_observer: OnceLock::new(),
            in_flight: Arc::new(AtomicUsize::new(0)),
            admitted: AtomicUsize::new(0),
            fallback: Mutex::new(None),
        }
    }

    /// Create accounting for a host-supplied runtime whose ceiling is unknown.
    pub fn with_unknown_pool_size() -> Self {
        Self {
            pool_size: RwLock::new(None),
            cpu_observer: OnceLock::new(),
            in_flight: Arc::new(AtomicUsize::new(0)),
            admitted: AtomicUsize::new(0),
            fallback: Mutex::new(None),
        }
    }

    /// Bind completed worker CPU to this VM's existing metrics owner.
    ///
    /// The runtime supplies user-mode thread sampling; this coordination crate
    /// performs no operating-system sampling itself. Reinstalling the same
    /// owner and sampler is idempotent.
    ///
    /// # Panics
    ///
    /// Panics if the accounting handle is rebound to another owner or sampler.
    #[doc(hidden)]
    pub fn install_cpu_observer(
        &self,
        metrics: Arc<crate::runtime_metrics::RuntimeMetrics>,
        sample: fn() -> Option<u64>,
    ) {
        let installed = self.cpu_observer.get_or_init(|| WorkerCpuObserver {
            metrics: Arc::clone(&metrics),
            sample,
        });
        assert!(
            Arc::ptr_eq(&installed.metrics, &metrics)
                && std::ptr::fn_addr_eq(installed.sample, sample),
            "blocking accounting keeps one VM metrics owner and sampler",
        );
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

    #[cfg(test)]
    pub(crate) fn with_test_fallback_limits(workers: usize, queue: usize) -> Self {
        let accounting = Self::with_unknown_pool_size();
        *accounting.fallback.lock().unwrap() = Some(Arc::new(
            FallbackBlockingPool::new(workers, queue).expect("test fallback worker set"),
        ));
        accounting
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
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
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
        run_tracked_counter(&self.in_flight, self.cpu_observer.get(), work)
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
        let cpu_observer = self.cpu_observer.get().cloned();
        pool.submit(cancel, move || {
            run_tracked_counter(&in_flight, cpu_observer.as_ref(), work)
        })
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
    pub(crate) fn belongs_to(&self, accounting: &Arc<BlockingPoolAccounting>) -> bool {
        Arc::ptr_eq(&self.accounting, accounting)
    }
}

impl Drop for BlockingAdmission {
    fn drop(&mut self) {
        let previous = self.accounting.admitted.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "blocking admission counter underflow");
    }
}

fn run_tracked_counter<T>(
    in_flight: &AtomicUsize,
    cpu_observer: Option<&WorkerCpuObserver>,
    work: impl FnOnce() -> T,
) -> T {
    struct InFlightGuard<'a>(&'a AtomicUsize);

    impl Drop for InFlightGuard<'_> {
        fn drop(&mut self) {
            let previous = self.0.fetch_sub(1, Ordering::Relaxed);
            debug_assert!(previous > 0, "blocking-pool in-flight counter underflow");
        }
    }

    in_flight.fetch_add(1, Ordering::Relaxed);
    let _guard = InFlightGuard(in_flight);
    let _cpu_guard = cpu_observer.map(|observer| {
        crate::runtime_metrics::UserCpuScope::enter(Arc::clone(&observer.metrics), observer.sample)
    });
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

/// Reserve a bounded Tokio submission against the installed VM.
///
/// Focused attributed tests which do not install a VM accounting handle share
/// a process-wide bounded owner; production scheduler paths install their VM's
/// handle before dispatch.
#[doc(hidden)]
pub fn admit_tokio(
    accounting: Option<Arc<BlockingPoolAccounting>>,
) -> Result<BlockingAdmission, BlockingAdmissionError> {
    static UNATTRIBUTED: OnceLock<Arc<BlockingPoolAccounting>> = OnceLock::new();
    accounting
        .unwrap_or_else(|| {
            Arc::clone(
                UNATTRIBUTED
                    .get_or_init(|| Arc::new(BlockingPoolAccounting::with_unknown_pool_size())),
            )
        })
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

/// Submit to the installed VM's bounded fallback, or to a process-wide owner
/// used by focused attributed tests that did not install VM accounting.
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
    static UNATTRIBUTED: OnceLock<BlockingPoolAccounting> = OnceLock::new();
    accounting
        .unwrap_or_else(|| UNATTRIBUTED.get_or_init(BlockingPoolAccounting::default))
        .spawn_fallback(cancel, work)
}

/// Reserve one worker credit together with its exact existing accounting owner.
///
/// Deferred operations retain this pair across readiness waits and return the
/// same credit from each bounded worker turn. Focused standalone callers use
/// the existing unattributed accounting owner, never a new pool.
///
/// # Errors
/// Returns the existing saturation refusal before any operation runs.
#[doc(hidden)]
pub fn admit_tokio_with_owner(
    accounting: Option<Arc<BlockingPoolAccounting>>,
) -> Result<(Arc<BlockingPoolAccounting>, BlockingAdmission), BlockingAdmissionError> {
    let admission = admit_tokio(accounting)?;
    let owner = Arc::clone(&admission.accounting);
    Ok((owner, admission))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelOnDrop;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::task::{Wake, Waker};
    use std::time::{Duration, Instant};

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

    #[test]
    fn known_and_unknown_ceilings_are_explicit() {
        assert_eq!(
            BlockingPoolAccounting::with_known_pool_size(17).pool_size(),
            Some(17)
        );
        assert_eq!(
            BlockingPoolAccounting::with_unknown_pool_size().pool_size(),
            None
        );
    }

    #[test]
    fn tokio_submission_admission_is_bounded_and_reusable() {
        let accounting = Arc::new(BlockingPoolAccounting::with_known_pool_size(1));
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
        let a = BlockingPoolAccounting::with_known_pool_size(3);
        let b = BlockingPoolAccounting::with_unknown_pool_size();
        let metrics = Arc::new(crate::runtime_metrics::RuntimeMetrics::new());
        let other_metrics = Arc::new(crate::runtime_metrics::RuntimeMetrics::new());
        a.install_cpu_observer(Arc::clone(&metrics), || None);
        b.install_cpu_observer(Arc::clone(&other_metrics), || None);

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
        assert!(!metrics.user_cpu_available());
        assert!(other_metrics.user_cpu_available());
    }

    #[test]
    fn captured_handle_survives_cleared_context_and_recreation_is_empty() {
        let old = Arc::new(BlockingPoolAccounting::with_known_pool_size(5));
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

        let recreated = BlockingPoolAccounting::with_known_pool_size(5);
        assert_eq!(recreated.in_flight(), 0);
    }

    #[test]
    fn concurrent_vms_count_only_their_own_work() {
        let a = Arc::new(BlockingPoolAccounting::with_known_pool_size(2));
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

        // The running job captured no observer. The cancelled queued job must
        // not even sample this newly installed unavailable provider.
        let metrics = Arc::new(crate::runtime_metrics::RuntimeMetrics::new());
        accounting.install_cpu_observer(Arc::clone(&metrics), || None);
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
        assert!(metrics.user_cpu_available());
        assert_eq!(accounting.in_flight(), 0);
    }

    #[test]
    fn fallback_panic_releases_accounting_and_keeps_the_worker_alive() {
        let accounting = accounting_with_pool(1, 1);
        let metrics = Arc::new(crate::runtime_metrics::RuntimeMetrics::new());
        accounting.install_cpu_observer(Arc::clone(&metrics), || None);
        let panicked = accounting
            .spawn_fallback(CancelToken::never(), || -> usize {
                panic!("injected fallback panic")
            })
            .expect("panicking job admitted");
        assert_eq!(wait_for(panicked), Err(FallbackTaskError::Panicked));
        assert!(!metrics.user_cpu_available());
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
    fn poisoned_ceiling_lock_does_not_disable_pool_sizing() {
        let accounting = std::sync::Arc::new(BlockingPoolAccounting::with_known_pool_size(8));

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
