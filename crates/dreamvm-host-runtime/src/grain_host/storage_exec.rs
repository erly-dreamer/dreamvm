//! Bounded off-scheduler [`StorageExecutor`] for blocking grain storage I/O and synchronous
//! `SyncGrainSpec` turns.
//!
//! Pure in-memory adapters (`!store.is_blocking_io()`) execute inline with zero thread hops.
//! Blocking adapters (`FsWalGrainStore` and custom external stores) and synchronous Rust
//! handlers called from BEAM schedulers or Tokio async tasks offload onto either the active
//! Tokio blocking pool (`tokio::task::spawn_blocking`) or a lazy bounded std thread pool
//! when compiled Tokio-free (`--no-default-features --features beam-core,grains`).

use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(feature = "tokio")]
use std::sync::Arc;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

#[cfg(feature = "tokio")]
use dreamvm_core_actor::grain::{GrainError, GrainStorageAdapter};

type BlockingJob = Box<dyn FnOnce() + Send + 'static>;

const MAX_FALLBACK_TOTAL_WORKERS: usize = 64;

static FALLBACK_IO_POOL: FallbackIoPool = FallbackIoPool::new(4);

thread_local! {
    /// The pool whose job this thread runs.
    static WORKER_OF: Cell<Option<&'static FallbackIoPool>> = const { Cell::new(None) };
}

/// Run `wait`, which ends only once other work finishes, which may be a job queued for the
/// pool this thread works for. A pool thread that waits does not count against its pool's
/// size: another starts in its place, so jobs waiting for each other cannot fill the pool
/// and starve the one they all wait for.
pub(crate) fn blocking<R>(wait: impl FnOnce() -> R) -> R {
    match WORKER_OF.get() {
        Some(pool) => pool.blocking(wait),
        None => wait(),
    }
}

/// Runs jobs on up to `max_workers` threads that are not waiting in [`blocking`]. They start
/// with the first job.
struct FallbackIoPool {
    state: Mutex<FallbackIoState>,
    job_ready: Condvar,
    max_workers: usize,
    max_total_workers: usize,
}

struct FallbackIoState {
    jobs: VecDeque<BlockingJob>,
    workers: usize,
    /// How many of the `workers` wait in [`blocking`].
    blocked: usize,
}

impl FallbackIoState {
    const fn running(&self) -> usize {
        self.workers - self.blocked
    }
}

impl FallbackIoPool {
    const fn new(max_workers: usize) -> Self {
        Self::new_with_cap(max_workers, MAX_FALLBACK_TOTAL_WORKERS)
    }

    const fn new_with_cap(max_workers: usize, max_total_workers: usize) -> Self {
        Self {
            state: Mutex::new(FallbackIoState {
                jobs: VecDeque::new(),
                workers: 0,
                blocked: 0,
            }),
            job_ready: Condvar::new(),
            max_workers,
            max_total_workers,
        }
    }

    fn lock(&self) -> MutexGuard<'_, FallbackIoState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start threads until `max_workers` run, the total worker cap is reached,
    /// or a thread cannot start.
    fn top_up(&'static self, state: &mut FallbackIoState) {
        while state.running() < self.max_workers && state.workers < self.max_total_workers {
            let started = std::thread::Builder::new()
                .name(format!("dreamvm-grain-io-{}", state.workers))
                .spawn(|| self.work())
                .is_ok();
            if !started {
                return;
            }
            state.workers += 1;
        }
    }

    /// Queue `job`, or drop it if no pool thread runs and none can start. Dropping a job
    /// tells whoever waits for it; the next one tries to start the threads again.
    fn spawn(&'static self, job: BlockingJob) {
        let mut state = self.lock();
        self.top_up(&mut state);
        if state.running() == 0 {
            // Unlocked: what the job drops may submit another.
            drop(state);
            drop(job);
            return;
        }
        state.jobs.push_back(job);
        drop(state);
        self.job_ready.notify_one();
    }

    fn blocking<R>(&'static self, wait: impl FnOnce() -> R) -> R {
        // Counted again and restored as a pool worker when the wait ends, whatever way.
        struct Resume(&'static FallbackIoPool);
        impl Drop for Resume {
            fn drop(&mut self) {
                self.0.lock().blocked -= 1;
                WORKER_OF.set(Some(self.0));
            }
        }
        // Clear `WORKER_OF` across `wait()` so a nested `blocking()` call is a safe no-op
        // and `blocked <= workers` holds unconditionally.
        WORKER_OF.set(None);
        {
            let mut state = self.lock();
            state.blocked += 1;
            if !state.jobs.is_empty() {
                self.top_up(&mut state);
            }
        }
        let _resume = Resume(self);
        wait()
    }

    fn work(&'static self) {
        WORKER_OF.set(Some(self));
        loop {
            let job = {
                let state = self
                    .job_ready
                    .wait_while(self.lock(), |state| state.jobs.is_empty());
                state
                    .unwrap_or_else(PoisonError::into_inner)
                    .jobs
                    .pop_front()
            };
            let Some(job) = job else { continue };
            if let Err(payload) = catch_unwind(AssertUnwindSafe(job))
                && let Err(nested) = catch_unwind(AssertUnwindSafe(|| drop(payload)))
            {
                core::mem::forget(nested);
            }
            // Threads started for waiting ones end when those resume.
            let mut state = self.lock();
            if state.running() > self.max_workers {
                state.workers -= 1;
                return;
            }
        }
    }
}

/// Offloads blocking storage I/O and synchronous handlers off Tokio async workers and BEAM
/// scheduler OS threads.
#[derive(Default)]
pub(crate) struct StorageExecutor;

impl StorageExecutor {
    pub(crate) const fn new() -> Self {
        Self
    }

    /// Execute a storage operation asynchronously on Tokio: inline when `!store.is_blocking_io()`,
    /// or offloaded to `tokio::task::spawn_blocking` when `store.is_blocking_io()` is `true`.
    #[cfg(feature = "tokio")]
    pub(crate) async fn run_async<T, F>(
        &self,
        store: &Arc<dyn GrainStorageAdapter>,
        op: F,
    ) -> Result<T, GrainError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<dyn GrainStorageAdapter>) -> Result<T, GrainError> + Send + 'static,
    {
        if !store.is_blocking_io() {
            return op(Arc::clone(store));
        }
        let store = Arc::clone(store);
        match tokio::task::spawn_blocking(move || op(store)).await {
            Ok(res) => res,
            Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
            Err(_) => Err(GrainError::HandoffFailed(
                "blocking grain storage task was cancelled".into(),
            )),
        }
    }

    /// Spawn blocking work off a BEAM scheduler or async thread, using `tokio_handle` when
    /// available and falling back to the bounded grain I/O thread pool in Tokio-free builds.
    pub(crate) fn spawn_blocking(
        &self,
        #[cfg(feature = "tokio")] tokio_handle: Option<&tokio::runtime::Handle>,
        job: impl FnOnce() + Send + 'static,
    ) {
        #[cfg(feature = "tokio")]
        if let Some(th) = tokio_handle {
            th.spawn_blocking(job);
            return;
        }
        FALLBACK_IO_POOL.spawn(Box::new(job));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    use super::{FallbackIoPool, blocking};

    /// A pool that cannot start a thread drops its job, so whoever waits for it hears at once.
    #[test]
    fn a_pool_without_threads_refuses_its_jobs() {
        static POOL: FallbackIoPool = FallbackIoPool::new(0);
        let (done, waits) = mpsc::channel::<()>();
        POOL.spawn(Box::new(move || done.send(()).expect("waiting")));
        assert_eq!(waits.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert!(POOL.lock().jobs.is_empty());
    }

    /// A job that panics takes no thread with it.
    #[test]
    fn a_panicking_job_leaves_its_thread_working() {
        static POOL: FallbackIoPool = FallbackIoPool::new(1);
        POOL.spawn(Box::new(|| panic!("a job that fails")));
        let (done, waits) = mpsc::channel();
        POOL.spawn(Box::new(move || done.send(()).expect("waiting")));
        assert_eq!(waits.recv_timeout(Duration::from_secs(10)), Ok(()));
    }

    /// Jobs that wait for a job queued behind them do not fill the pool and starve it.
    #[test]
    fn waiting_jobs_leave_the_pool_a_thread_for_the_job_they_wait_for() {
        static POOL: FallbackIoPool = FallbackIoPool::new(2);
        let (release, released) = mpsc::channel::<()>();
        let released = std::sync::Arc::new(Mutex::new(released));
        let (done, finished) = mpsc::channel();
        for n in 0..5 {
            let released = std::sync::Arc::clone(&released);
            let done = done.clone();
            POOL.spawn(Box::new(move || {
                blocking(|| released.lock().expect("lock").recv().expect("released"));
                done.send(n).expect("waiting");
            }));
        }
        POOL.spawn(Box::new(move || {
            for _ in 0..5 {
                release.send(()).expect("waiting");
            }
        }));
        let mut finished_jobs: Vec<_> = (0..5)
            .map(|_| {
                finished
                    .recv_timeout(Duration::from_secs(10))
                    .expect("a waiter finished")
            })
            .collect();
        finished_jobs.sort_unstable();
        assert_eq!(finished_jobs, [0, 1, 2, 3, 4]);
        // The threads started for the waiters end once they resume.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while POOL.lock().workers > 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "the extra threads ended"
            );
            std::thread::yield_now();
        }
    }

    /// The fallback pool never exceeds `max_total_workers` under a burst of waiters,
    /// and a nested `blocking()` call is a safe no-op.
    #[test]
    fn fallback_pool_respects_total_worker_cap_and_nested_blocking() {
        static CAPPED: FallbackIoPool = FallbackIoPool::new_with_cap(2, 4);
        let (release, released) = mpsc::channel::<()>();
        let released = std::sync::Arc::new(Mutex::new(released));
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        for n in 0..6 {
            let released = std::sync::Arc::clone(&released);
            let started_tx = started_tx.clone();
            let done_tx = done_tx.clone();
            CAPPED.spawn(Box::new(move || {
                blocking(|| {
                    // Nested blocking must not double-count `blocked`.
                    blocking(|| {
                        let _ = started_tx.send(n);
                        released.lock().expect("lock").recv().expect("released");
                    });
                });
                let _ = done_tx.send(n);
            }));
        }
        // Wait until all 4 capped workers are inside blocking().
        for _ in 0..4 {
            started_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("capped worker started");
        }
        {
            let state = CAPPED.lock();
            assert!(
                state.workers <= 4,
                "workers {} exceeded cap 4",
                state.workers
            );
            assert!(
                state.blocked <= state.workers,
                "blocked {} exceeded workers {}",
                state.blocked,
                state.workers
            );
        }
        for _ in 0..6 {
            release.send(()).expect("release");
        }
        let mut finished: Vec<_> = (0..6)
            .map(|_| {
                done_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("waiter finished")
            })
            .collect();
        finished.sort_unstable();
        assert_eq!(finished, [0, 1, 2, 3, 4, 5]);
    }
}
