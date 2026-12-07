//! Bounded off-scheduler [`StorageExecutor`] for blocking grain storage I/O and synchronous
//! `SyncGrainSpec` turns.
//!
//! Pure in-memory adapters (`!store.is_blocking_io()`) execute inline with zero thread hops.
//! Blocking adapters (`FsWalGrainStore` and custom external stores) and synchronous Rust
//! handlers called from BEAM schedulers or Tokio async tasks offload onto either the active
//! Tokio blocking pool (`tokio::task::spawn_blocking`) or a lazy bounded std thread pool
//! when compiled Tokio-free (`--no-default-features --features beam-core,grains`).

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(feature = "tokio")]
use std::sync::Arc;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

#[cfg(feature = "tokio")]
use dreamvm_core_actor::grain::{GrainError, GrainStorageAdapter};

type BlockingJob = Box<dyn FnOnce() + Send + 'static>;

static FALLBACK_IO_POOL: FallbackIoPool = FallbackIoPool::new(4);

/// Runs jobs on up to `max_workers` threads, started with the first job. They never exit.
struct FallbackIoPool {
    state: Mutex<FallbackIoState>,
    job_ready: Condvar,
    max_workers: usize,
}

struct FallbackIoState {
    jobs: VecDeque<BlockingJob>,
    workers: usize,
}

impl FallbackIoPool {
    const fn new(max_workers: usize) -> Self {
        Self {
            state: Mutex::new(FallbackIoState {
                jobs: VecDeque::new(),
                workers: 0,
            }),
            job_ready: Condvar::new(),
            max_workers,
        }
    }

    fn lock(&self) -> MutexGuard<'_, FallbackIoState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `job`, or drop it if the pool has no thread and none can start. Dropping a job
    /// tells whoever waits for it; the next one tries to start the threads again.
    fn spawn(&'static self, job: BlockingJob) {
        let mut state = self.lock();
        if state.workers == 0 {
            state.workers = (0..self.max_workers)
                .filter(|idx| {
                    std::thread::Builder::new()
                        .name(format!("dreamvm-grain-io-{idx}"))
                        .spawn(|| self.work())
                        .is_ok()
                })
                .count();
        }
        if state.workers == 0 {
            // Unlocked: what the job drops may submit another.
            drop(state);
            drop(job);
            return;
        }
        state.jobs.push_back(job);
        drop(state);
        self.job_ready.notify_one();
    }

    fn work(&self) -> ! {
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
    use std::sync::mpsc;
    use std::time::Duration;

    use super::FallbackIoPool;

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
}
