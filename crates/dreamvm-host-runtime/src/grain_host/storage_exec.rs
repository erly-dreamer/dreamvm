//! Bounded off-scheduler [`StorageExecutor`] for blocking grain storage I/O and synchronous
//! `SyncGrainSpec` turns.
//!
//! Pure in-memory adapters (`!store.is_blocking_io()`) execute inline with zero thread hops.
//! Blocking adapters (`FsWalGrainStore` and custom external stores) and synchronous Rust
//! handlers called from BEAM schedulers or Tokio async tasks offload onto either the active
//! Tokio blocking pool (`tokio::task::spawn_blocking`) or a lazy bounded std thread pool
//! when compiled Tokio-free (`--no-default-features --features beam-core,grains`).

use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

use dreamvm_core_actor::grain::{GrainError, GrainStorageAdapter};

type BlockingJob = Box<dyn FnOnce() + Send + 'static>;

const FALLBACK_IO_WORKERS: usize = 4;

struct FallbackIoPool {
    queue: Arc<(Mutex<std::collections::VecDeque<BlockingJob>>, Condvar)>,
}

impl FallbackIoPool {
    fn global() -> &'static Self {
        static POOL: OnceLock<FallbackIoPool> = OnceLock::new();
        POOL.get_or_init(|| {
            let queue: Arc<(Mutex<std::collections::VecDeque<BlockingJob>>, Condvar)> =
                Arc::new((Mutex::new(std::collections::VecDeque::new()), Condvar::new()));
            for idx in 0..FALLBACK_IO_WORKERS {
                let q = Arc::clone(&queue);
                let _ = std::thread::Builder::new()
                    .name(format!("dreamvm-grain-io-{idx}"))
                    .spawn(move || {
                        loop {
                            let job = {
                                let mut guard =
                                    q.0.lock().unwrap_or_else(PoisonError::into_inner);
                                while guard.is_empty() {
                                    guard =
                                        q.1.wait(guard).unwrap_or_else(PoisonError::into_inner);
                                }
                                guard.pop_front()
                            };
                            if let Some(run) = job {
                                run();
                            }
                        }
                    });
            }
            Self { queue }
        })
    }

    fn spawn(&self, job: BlockingJob) {
        let mut guard = self
            .queue
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push_back(job);
        self.queue.1.notify_one();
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
        FallbackIoPool::global().spawn(Box::new(job));
    }
}
