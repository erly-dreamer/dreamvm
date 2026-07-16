//! Embed DREAM's Rust process system without the BEAM engine.
//!
//! Start a [`Vm`], clone its [`Node`] handle into application tasks, and use
//! [`Vm::stop`] for bounded graceful shutdown. This build supports async,
//! thread, and fiber process homes but does not load or execute BEAM code.
//!
//! The blocking lifecycle methods run directly on ordinary OS threads and in
//! `tokio::task::spawn_blocking`. A direct call from a multi-thread Tokio task
//! hands its worker off. A direct call on a current-thread runtime, DREAM
//! scheduler slot, or fiber panics. Prefer the async methods in async code.

use std::time::Duration;

use crate::node::Node;
use crate::process_tier::DEFAULT_THREAD_CEILING;
pub use crate::scheduler_runtime::ShutdownOutcome;
use crate::scheduler_runtime::{SchedulerRuntime, SchedulerRuntimeError};

/// Why a native DREAM runtime could not start.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// Native panic isolation requires unwinding at process boundaries.
    #[error("DREAM native processes require panic=unwind")]
    PanicAbort,
    /// Runtime construction panicked before the scheduler thread started.
    #[error("DREAM boot panicked before the process kernel started")]
    BootPanicked,
    /// Tokio cancelled the blocking task which was constructing the runtime.
    #[error("Tokio cancelled DREAM's startup task")]
    HostTaskCancelled {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The blocking startup task panicked outside DREAM's boot boundary.
    #[error("DREAM's startup task panicked")]
    HostTaskPanicked {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The scheduler's Tokio runtime or owning thread could not start.
    #[error("DREAM could not start its scheduler runtime: {source}")]
    Runtime {
        /// The runtime infrastructure failure.
        #[source]
        source: SchedulerRuntimeError,
    },
}

/// Configuration for a native-process-only DREAM runtime.
///
/// The default owns its Tokio runtime, admits up to 128 concurrent thread-home
/// processes, and uses a five-second shutdown deadline. Use
/// [`VmConfig::thread_ceiling`] or [`VmConfig::shutdown_timeout`] to
/// change those limits.
#[derive(Clone)]
pub struct VmConfig {
    pub(crate) tokio_handle: Option<tokio::runtime::Handle>,
    pub(crate) thread_ceiling: usize,
    pub(crate) pending_work_limits: dreamvm_process::PendingWorkLimits,
    pub(crate) shutdown_timeout: Option<Duration>,
}

impl VmConfig {
    /// Start from the native process defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tokio_handle: None,
            thread_ceiling: DEFAULT_THREAD_CEILING,
            pending_work_limits: dreamvm_process::PendingWorkLimits::new(),
            shutdown_timeout: None,
        }
    }

    /// Run DREAM's async work on an existing Tokio runtime.
    ///
    /// The runtime must outlive the returned [`Vm`]. [`Vm::stop`] joins
    /// DREAM's scheduler thread but does not shut down the borrowed runtime.
    #[must_use]
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Set the maximum number of concurrent thread-home processes.
    ///
    /// Spawning at the limit returns
    /// [`SpawnError::ThreadPoolSaturated`](crate::SpawnError). A ceiling
    /// of zero disables thread homes while leaving async and fiber homes
    /// available.
    #[must_use]
    pub fn thread_ceiling(mut self, ceiling: usize) -> Self {
        self.thread_ceiling = ceiling;
        self
    }

    /// Set VM-wide pending-message and pending-signal defaults.
    #[must_use]
    pub fn pending_work_limits(mut self, limits: dreamvm_process::PendingWorkLimits) -> Self {
        self.pending_work_limits = limits;
        self
    }

    /// Set the cooperative graceful-shutdown deadline.
    ///
    /// Without an explicit value, shutdown uses five seconds. A zero duration
    /// requests immediate teardown and returns [`ShutdownOutcome::TimedOut`].
    /// The deadline cannot preempt Rust code which blocks the scheduler thread;
    /// shutdown still waits for that thread to join.
    #[must_use]
    pub fn shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = Some(timeout);
        self
    }
}

impl Default for VmConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// A running native DREAM process system.
///
/// Obtained from [`Vm::start`]. The runtime owns one scheduler thread; its
/// [`Node`] is cheap to clone into host threads and Tokio tasks. Calling
/// [`Vm::stop`] performs a bounded drain. Dropping `Vm` stops and joins
/// immediately without that graceful drain.
pub struct Vm {
    runtime: SchedulerRuntime,
    shutdown_timeout: Option<Duration>,
}

impl Vm {
    /// Start a native process system and wait for its scheduler to become ready.
    ///
    /// # Errors
    ///
    /// Returns [`BootError::PanicAbort`] when the binary uses `panic = "abort"`,
    /// [`BootError::Runtime`] when Tokio or the scheduler thread cannot start,
    /// or [`BootError::BootPanicked`] when unexpected runtime construction
    /// panics before the scheduler starts. Tokio task cancellation and panic
    /// remain distinct in [`BootError::HostTaskCancelled`] and
    /// [`BootError::HostTaskPanicked`].
    ///
    /// # Cancellation
    ///
    /// Cancelling startup does not leak a VM. Construction finishes on the
    /// runtime's blocking pool and the unobserved `Vm` is then dropped.
    pub async fn start(config: VmConfig) -> Result<Self, BootError> {
        tokio::task::spawn_blocking(move || Self::start_blocking(config))
            .await
            .map_err(classify_start_task_error)?
    }

    /// Start a native process system and block until its scheduler is ready.
    ///
    /// This is the blocking form of [`Self::start`] for callers outside an
    /// async runtime.
    ///
    /// # Errors
    ///
    /// Returns [`BootError::PanicAbort`] when the binary uses `panic = "abort"`,
    /// [`BootError::Runtime`] when Tokio or the scheduler thread cannot start,
    /// or [`BootError::BootPanicked`] when unexpected runtime construction
    /// panics before the scheduler starts.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while boot runs.
    pub fn start_blocking(config: VmConfig) -> Result<Self, BootError> {
        crate::blocking::run(|| {
            if cfg!(panic = "abort") {
                return Err(BootError::PanicAbort);
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let scheduler = dreamvm_sched::ProcessKernel::new();
                scheduler
                    .process_table()
                    .pending_work_defaults()
                    .set(config.pending_work_limits);
                match config.tokio_handle {
                    Some(handle) => SchedulerRuntime::spawn_with_handle_and_thread_ceiling(
                        scheduler,
                        handle,
                        config.thread_ceiling,
                    ),
                    None => SchedulerRuntime::spawn_with_thread_ceiling(
                        scheduler,
                        config.thread_ceiling,
                    ),
                }
            }));
            result
                .map_err(|_| BootError::BootPanicked)?
                .map(|runtime| Self {
                    runtime,
                    shutdown_timeout: config.shutdown_timeout,
                })
                .map_err(|source| BootError::Runtime { source })
        })
    }

    /// Borrow the cloneable off-VM process handle.
    #[must_use]
    pub fn node(&self) -> &Node {
        self.runtime.node()
    }

    /// Settle already-runnable work, drain the process system, and join its
    /// scheduler thread.
    ///
    /// [`ShutdownOutcome::TimedOut`] means remaining work was abandoned at the
    /// configured cooperative deadline. The deadline cannot preempt Rust code
    /// which blocks the scheduler thread, and shutdown still waits for that
    /// thread to join. [`ShutdownOutcome::SchedulerStopped`] means the scheduler
    /// ended before it acknowledged shutdown.
    ///
    /// Consuming `self` makes the graceful shutdown point explicit. Dropping
    /// `Vm` instead performs immediate teardown.
    ///
    /// # Cancellation
    ///
    /// Once polled, shutdown continues to own and stop the VM even if the
    /// awaiting task is cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ShutdownError`] if Tokio cancels the blocking shutdown
    /// task or that task panics before returning a scheduler outcome.
    pub async fn stop(self) -> Result<ShutdownOutcome, crate::ShutdownError> {
        crate::scheduler_runtime::finish_async_shutdown(
            tokio::task::spawn_blocking(move || self.stop_blocking()).await,
        )
    }

    /// Perform the same bounded drain as [`Self::stop`] and block until the
    /// scheduler thread has joined.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while shutdown runs.
    pub fn stop_blocking(mut self) -> ShutdownOutcome {
        crate::blocking::run(|| self.runtime.shutdown_with_timeout(self.shutdown_timeout))
    }
}

fn classify_start_task_error(source: tokio::task::JoinError) -> BootError {
    if source.is_cancelled() {
        BootError::HostTaskCancelled { source }
    } else {
        BootError::HostTaskPanicked { source }
    }
}

#[cfg(test)]
mod tests {
    use super::{BootError, classify_start_task_error};

    #[tokio::test]
    async fn async_start_distinguishes_cancelled_and_panicked_host_tasks() {
        let cancelled = tokio::spawn(std::future::pending::<()>());
        cancelled.abort();
        assert!(matches!(
            classify_start_task_error(cancelled.await.unwrap_err()),
            BootError::HostTaskCancelled { source } if source.is_cancelled()
        ));

        let panicked = tokio::spawn(async { panic!("injected startup task panic") });
        assert!(matches!(
            classify_start_task_error(panicked.await.unwrap_err()),
            BootError::HostTaskPanicked { source } if source.is_panic()
        ));
    }
}
