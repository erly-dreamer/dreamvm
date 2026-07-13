//! Native-process-only embedding.

use std::time::Duration;

use crate::node::Node;
use crate::process_tier::DEFAULT_THREAD_CEILING;
use crate::scheduler_runtime::SchedulerRuntime;
pub use crate::scheduler_runtime::ShutdownOutcome;

/// Why a native DREAM runtime could not start.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// Native panic isolation requires unwinding at process boundaries.
    #[error("DREAM native processes require panic=unwind")]
    PanicAbort,
    /// Runtime construction panicked before the scheduler thread started.
    #[error("DREAM boot panicked before the process kernel started")]
    BootPanicked,
}

/// Configuration for a native-process-only DREAM runtime.
#[derive(Clone)]
pub struct DreamConfig {
    pub(crate) tokio_handle: Option<tokio::runtime::Handle>,
    pub(crate) thread_ceiling: usize,
    pub(crate) shutdown_timeout: Option<Duration>,
}

impl DreamConfig {
    /// Start from the native process defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tokio_handle: None,
            thread_ceiling: DEFAULT_THREAD_CEILING,
            shutdown_timeout: None,
        }
    }

    /// Borrow an existing Tokio runtime. It must outlive the returned [`Dream`].
    #[must_use]
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Set the maximum number of concurrent thread-home processes.
    #[must_use]
    pub fn thread_ceiling(mut self, ceiling: usize) -> Self {
        self.thread_ceiling = ceiling;
        self
    }

    /// Set the overall graceful-shutdown deadline.
    #[must_use]
    pub fn shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = Some(timeout);
        self
    }
}

impl Default for DreamConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// A running native DREAM process system.
pub struct Dream {
    runtime: SchedulerRuntime,
    shutdown_timeout: Option<Duration>,
}

impl Dream {
    /// Start a native process system.
    pub fn start(config: DreamConfig) -> Result<Self, BootError> {
        if cfg!(panic = "abort") {
            return Err(BootError::PanicAbort);
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let scheduler = dreamvm_sched::ProcessKernel::new();
            match config.tokio_handle {
                Some(handle) => SchedulerRuntime::spawn_with_handle_and_thread_ceiling(
                    scheduler,
                    handle,
                    config.thread_ceiling,
                ),
                None => {
                    SchedulerRuntime::spawn_with_thread_ceiling(scheduler, config.thread_ceiling)
                }
            }
        }));
        result
            .map(|runtime| Self {
                runtime,
                shutdown_timeout: config.shutdown_timeout,
            })
            .map_err(|_| BootError::BootPanicked)
    }

    /// Borrow the cloneable off-VM process handle.
    #[must_use]
    pub fn node(&self) -> &Node {
        self.runtime.node()
    }

    /// Drain the process system and join its scheduler thread.
    pub fn stop(mut self) -> ShutdownOutcome {
        self.runtime.shutdown_with_timeout(self.shutdown_timeout)
    }
}
