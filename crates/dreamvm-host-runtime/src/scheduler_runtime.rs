//! Drives seeded DREAM scheduler workers on dedicated threads.
//!
//! [`SchedulerRuntime`] pairs the scheduler set with the [`Node`] handle used by
//! off-VM callers. It can own a Tokio runtime or borrow one supplied by the host.
//! Higher layers can attach [`SchedulerRuntimeService`] implementations without
//! making host-runtime depend on those services' crates.
//! Application authors normally use `Vm`; this module is the lower-level
//! bridge used by runtime assembly and `dreamvm-test`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dreamvm_node_substrate::{HostOp, QuiescenceAck};
#[cfg(feature = "beam")]
use dreamvm_sched::SchedulerSet;
use dreamvm_sched::{RunResult, Scheduler};

use crate::Node;
use crate::process_tier::{DEFAULT_THREAD_CEILING, ThreadTierPool};

type RuntimeIngressSender = dreamvm_node_substrate::SelectedBoundedHostOpSender;

/// Blocking-pool ceiling configured on DREAM-owned embedded runtimes.
const OWNED_BLOCKING_POOL_SIZE: usize = 512;

/// Default cooperative deadline for an explicit embedded shutdown drain.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// How an explicit embedded shutdown finished.
#[must_use = "inspect how shutdown completed"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownOutcome {
    /// Cooperative teardown and remaining hosted state and capture retirement
    /// completed. Remaining services are cancelled without orderly callbacks.
    Drained,
    /// The configured deadline elapsed before teardown or retirement completed.
    /// A blocked Rust destructor can outlive the joined scheduler thread.
    TimedOut,
    /// The scheduler thread stopped before it could acknowledge the request.
    SchedulerStopped,
    /// The scheduler thread panicked before shutdown completed.
    SchedulerPanicked,
}

/// Failure of the Tokio task which runs an asynchronous VM shutdown.
#[derive(Debug, thiserror::Error)]
pub enum ShutdownError {
    /// Tokio cancelled the blocking task before it returned a shutdown outcome.
    #[error("Tokio cancelled DREAM's shutdown task")]
    HostTaskCancelled {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The blocking shutdown task panicked.
    #[error("DREAM's shutdown task panicked")]
    HostTaskPanicked {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
}

pub(crate) fn finish_async_shutdown(
    result: Result<ShutdownOutcome, tokio::task::JoinError>,
) -> Result<ShutdownOutcome, ShutdownError> {
    match result {
        Ok(outcome) => Ok(outcome),
        Err(source) if source.is_cancelled() => Err(ShutdownError::HostTaskCancelled { source }),
        Err(source) => Err(ShutdownError::HostTaskPanicked { source }),
    }
}

/// Infrastructure failure while starting a scheduler runtime.
#[derive(Debug, thiserror::Error)]
pub enum SchedulerRuntimeError {
    /// DREAM could not create the thread which constructs the embedded VM.
    #[error("DREAM could not start its VM construction thread: {source}")]
    StartupThread {
        /// The thread builder's operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// DREAM could not build the Tokio runtime used by scheduler services.
    #[error("DREAM could not build its scheduler Tokio runtime: {source}")]
    TokioRuntime {
        /// The runtime builder's operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// DREAM could not create the scheduler's owning thread.
    #[error("DREAM could not start scheduler worker {scheduler_id}: {source}")]
    SchedulerThread {
        /// One-based scheduler worker identity.
        scheduler_id: usize,
        /// The thread builder's operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// The scheduler thread panicked while running its boot callback.
    #[error("DREAM's scheduler thread panicked during boot")]
    SchedulerBootPanicked,
    /// The scheduler thread ended without reporting whether boot succeeded.
    #[error("DREAM's scheduler thread stopped before reporting its boot outcome")]
    SchedulerBootStopped,
}

/// Failure while starting a scheduler runtime with a higher-layer service.
#[derive(Debug, thiserror::Error)]
pub enum SchedulerRuntimeStartError<E>
where
    E: std::error::Error + 'static,
{
    /// Runtime infrastructure could not start.
    #[error(transparent)]
    Runtime(#[from] SchedulerRuntimeError),
    /// The service factory rejected startup.
    #[error("DREAM's scheduler service could not start: {source}")]
    Service {
        /// The factory's original error.
        #[source]
        source: E,
    },
}

fn runtime_error_from_infallible(
    error: SchedulerRuntimeStartError<std::convert::Infallible>,
) -> SchedulerRuntimeError {
    match error {
        SchedulerRuntimeStartError::Runtime(error) => error,
        SchedulerRuntimeStartError::Service { source } => match source {},
    }
}

/// A VM-local service driven on the scheduler's owning thread.
///
/// Higher runtime layers use this seam to compose facilities which need both
/// the live [`Scheduler`] and its Tokio runtime without adding an upward
/// dependency to host-runtime. The scheduler runtime owns the service after
/// boot and invokes its lifecycle in this order:
///
/// 1. [`drive`](Self::drive) after each scheduler slot, including while the
///    runtime settles already-runnable work at the start of shutdown;
/// 2. [`begin_shutdown`](Self::begin_shutdown) before kernel hooks and the
///    application teardown drain;
/// 3. [`finish_shutdown`](Self::finish_shutdown) after that drain; or
/// 4. [`abort`](Self::abort) when the runtime is dropped without a graceful
///    shutdown.
///
/// Implementations must keep each call bounded. They run between scheduler
/// slots and may use `runtime.block_on(...)` only to complete one bounded,
/// VM-owned service cycle on the supplied multi-thread runtime. An operation
/// whose completion depends on a VM callback must continue pumping `scheduler`
/// while it waits. This hook is not permission to block inside a BIF body.
/// Implementations must not move or retain `scheduler`.
pub trait SchedulerRuntimeService: Send + 'static {
    /// Create the service instance driven by one sibling scheduler worker.
    ///
    /// The runtime calls this once per sibling after the primary service has
    /// booted and before the worker service receives its first drive call.
    /// Sibling scheduler slots already run during primary boot to serve ordinary
    /// boot descendants. Returning `None` keeps the service primary-only,
    /// which is the default. A service
    /// that coordinates scheduler-owned work across a topology can return a
    /// lightweight worker instance sharing only the state that coordinator
    /// needs.
    ///
    /// Worker instances receive the same drive and shutdown lifecycle as the
    /// primary instance. On graceful shutdown, the primary service stops
    /// admission first, every worker service then begins shutdown, drains, and
    /// finishes on its owning thread, and only then does the primary service
    /// finish. This ordering lets a coordinator keep shared resources alive
    /// while workers flush their final scheduler-owned work.
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        None
    }

    /// Drive one bounded service cycle after a scheduler slot.
    fn drive(&mut self, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle);

    /// Stop admitting new work before the scheduler's graceful drain.
    fn begin_shutdown(&mut self, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle);

    /// Release retained resources after the scheduler drain.
    fn finish_shutdown(
        self: Box<Self>,
        scheduler: &mut Scheduler,
        runtime: &tokio::runtime::Handle,
    );

    /// Release resources when the runtime skips its graceful drain.
    ///
    /// The default uses the orderly finish path. Services with an admission
    /// task should cancel it first, then release the remaining resources.
    fn abort(self: Box<Self>, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        self.finish_shutdown(scheduler, runtime);
    }
}

pub(crate) type RuntimeService = Box<dyn SchedulerRuntimeService>;

/// Several VM-local services composed behind the runtime's single drive hook.
///
/// Services start and drive in attachment order. Shutdown begins and resources
/// are released in reverse order, so a later service can depend on an earlier
/// one for its complete lifetime.
#[cfg(feature = "beam")]
pub(crate) struct RuntimeServiceSet {
    services: Vec<RuntimeService>,
}

#[cfg(feature = "beam")]
impl RuntimeServiceSet {
    pub(crate) fn boxed(services: Vec<RuntimeService>) -> Option<RuntimeService> {
        (!services.is_empty()).then(|| Box::new(Self { services }) as RuntimeService)
    }
}

#[cfg(feature = "beam")]
impl SchedulerRuntimeService for RuntimeServiceSet {
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        let services = self
            .services
            .iter_mut()
            .filter_map(|service| service.worker_service())
            .collect();
        Self::boxed(services)
    }

    fn drive(&mut self, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        for service in &mut self.services {
            service.drive(scheduler, runtime);
        }
    }

    fn begin_shutdown(&mut self, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        for service in self.services.iter_mut().rev() {
            service.begin_shutdown(scheduler, runtime);
        }
    }

    fn finish_shutdown(
        mut self: Box<Self>,
        scheduler: &mut Scheduler,
        runtime: &tokio::runtime::Handle,
    ) {
        while let Some(service) = self.services.pop() {
            service.finish_shutdown(scheduler, runtime);
        }
    }

    fn abort(mut self: Box<Self>, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        while let Some(service) = self.services.pop() {
            service.abort(scheduler, runtime);
        }
    }
}

struct ShutdownRequest {
    started: Instant,
    timeout: Option<Duration>,
    reply: std::sync::mpsc::SyncSender<ShutdownOutcome>,
}

#[cfg(feature = "beam")]
struct SiblingShutdownRequest {
    deadline: Option<Instant>,
    reply: std::sync::mpsc::SyncSender<ShutdownOutcome>,
}

#[cfg(feature = "beam")]
#[derive(Clone)]
struct SiblingShutdownHandle {
    request: Sender<SiblingShutdownRequest>,
    notify: Arc<tokio::sync::Notify>,
}

#[cfg(not(feature = "beam"))]
struct SiblingShutdownHandle;

struct QuiescenceRequest {
    reply: std::sync::mpsc::SyncSender<RuntimeCancellationState>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RuntimeCancellationState {
    eval_pending: usize,
    channel_aliases: usize,
    eval_runners: usize,
}

#[cfg(not(test))]
type RuntimeCancellationState = ();

/// VM scheduler workers running on dedicated threads, with a [`Node`] handle for
/// off-VM callers.
///
/// Dropping it stops and joins every scheduler thread. [`Self::shutdown`] first
/// attempts the bounded application drain.
///
/// This is an inter-crate runtime seam, not the supported application facade.
/// Use `Vm` from `dreamvm-native`. Multiple instances own independent
/// schedulers and VM services; a runtime handle supplied by the host may be
/// shared deliberately.
pub struct SchedulerRuntime {
    node: Node,
    stop: Arc<AtomicBool>,
    primary_wake: Arc<tokio::sync::Notify>,
    shutdown_tx: Sender<ShutdownRequest>,
    quiescence_tx: Sender<QuiescenceRequest>,
    ingress_tx: RuntimeIngressSender,
    thread: Option<JoinHandle<()>>,
    sibling_threads: Vec<JoinHandle<()>>,
    sibling_notifies: Vec<Arc<tokio::sync::Notify>>,
    /// The owned runtime used for async BIFs and native drive tasks. It is
    /// released after the scheduler joins. `shutdown_background` keeps that
    /// release safe when an async host drops the VM.
    runtime: Option<tokio::runtime::Runtime>,
}

impl SchedulerRuntime {
    /// Run a seeded scheduler on a dedicated thread with a DREAM-owned Tokio
    /// runtime.
    ///
    /// The `Node` senders are cloned before the scheduler moves onto its owning
    /// thread.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerRuntimeError`] when the Tokio runtime or scheduler
    /// thread cannot start, or the scheduler ends during boot.
    pub fn spawn(scheduler: Scheduler) -> Result<Self, SchedulerRuntimeError> {
        Self::spawn_with_thread_ceiling(scheduler, DEFAULT_THREAD_CEILING)
    }

    /// [`spawn`](Self::spawn) with an explicit thread-tier pool ceiling.
    ///
    /// The ceiling is the maximum number of concurrent
    /// [`Node::spawn_process`](crate::Node::spawn_process) OS-thread
    /// processes. Further spawns return `ThreadPoolSaturated`.
    /// [`spawn`](Self::spawn) uses `128`.
    ///
    /// # Errors
    ///
    /// Returns the same infrastructure errors as [`Self::spawn`].
    pub fn spawn_with_thread_ceiling(
        scheduler: Scheduler,
        thread_ceiling: usize,
    ) -> Result<Self, SchedulerRuntimeError> {
        Self::try_spawn_with_thread_ceiling_and_service(scheduler, thread_ceiling, |_, _| {
            Ok::<_, std::convert::Infallible>(None)
        })
        .map_err(runtime_error_from_infallible)
    }

    pub(crate) fn try_spawn_with_thread_ceiling_and_service<E, F>(
        scheduler: Scheduler,
        thread_ceiling: usize,
        boot: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<Option<RuntimeService>, E>
            + Send
            + 'static,
    {
        // A multi-thread runtime the scheduler thread enters: async BIFs offload
        // onto it, and a spawned gen_server's drive task rides it.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(OWNED_BLOCKING_POOL_SIZE)
            .enable_all()
            .build()
            .map_err(|source| SchedulerRuntimeError::TokioRuntime { source })?;
        let handle = runtime.handle().clone();
        scheduler.configure_blocking_pool_size(Some(OWNED_BLOCKING_POOL_SIZE));
        Self::try_spawn_inner(scheduler, handle, Some(runtime), thread_ceiling, boot)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn try_spawn_with_topology_and_service<E, F>(
        scheduler: Scheduler,
        topology: crate::SchedulerTopology,
        thread_ceiling: usize,
        boot: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<Option<RuntimeService>, E>
            + Send
            + 'static,
    {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(OWNED_BLOCKING_POOL_SIZE)
            .enable_all()
            .build()
            .map_err(|source| SchedulerRuntimeError::TokioRuntime { source })?;
        let handle = runtime.handle().clone();
        scheduler.configure_blocking_pool_size(Some(OWNED_BLOCKING_POOL_SIZE));
        let schedulers =
            SchedulerSet::build_with_online(scheduler, topology.total(), topology.online())
                .into_schedulers();
        Self::try_spawn_schedulers_inner(schedulers, handle, Some(runtime), thread_ceiling, boot)
    }

    /// Spawn with one higher-layer VM-local service on a DREAM-owned runtime.
    ///
    /// `factory` runs on the scheduler thread after the Tokio runtime is
    /// entered, so it can construct VM-scoped async resources without borrowing
    /// the caller's ambient runtime. The returned service is driven and torn
    /// down with this scheduler instance only.
    ///
    /// # Errors
    ///
    /// Distinguishes runtime infrastructure failure from the factory's original
    /// error. Either path joins a started scheduler thread and releases the
    /// newly-created Tokio runtime before returning.
    pub fn spawn_with_service<E, F, S>(
        scheduler: Scheduler,
        factory: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<S, E> + Send + 'static,
        S: SchedulerRuntimeService,
    {
        Self::try_spawn_with_thread_ceiling_and_service(
            scheduler,
            DEFAULT_THREAD_CEILING,
            move |scheduler, runtime| {
                factory(scheduler, runtime).map(|service| Some(Box::new(service) as RuntimeService))
            },
        )
    }

    /// Run a seeded scheduler on a dedicated thread using the host's Tokio
    /// runtime. The host runtime must outlive this value.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerRuntimeError`] when the scheduler thread cannot start
    /// or ends during boot.
    pub fn spawn_with_handle(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
    ) -> Result<Self, SchedulerRuntimeError> {
        Self::spawn_with_handle_and_thread_ceiling(scheduler, handle, DEFAULT_THREAD_CEILING)
    }

    pub(crate) fn spawn_with_handle_and_thread_ceiling(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        thread_ceiling: usize,
    ) -> Result<Self, SchedulerRuntimeError> {
        Self::try_spawn_with_handle_and_thread_ceiling_and_service(
            scheduler,
            handle,
            thread_ceiling,
            |_, _| Ok::<_, std::convert::Infallible>(None),
        )
        .map_err(runtime_error_from_infallible)
    }

    pub(crate) fn try_spawn_with_handle_and_thread_ceiling_and_service<E, F>(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        thread_ceiling: usize,
        boot: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<Option<RuntimeService>, E>
            + Send
            + 'static,
    {
        scheduler.configure_blocking_pool_size(None);
        Self::try_spawn_inner(scheduler, handle, None, thread_ceiling, boot)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn try_spawn_with_handle_topology_and_service<E, F>(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        topology: crate::SchedulerTopology,
        thread_ceiling: usize,
        boot: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<Option<RuntimeService>, E>
            + Send
            + 'static,
    {
        scheduler.configure_blocking_pool_size(None);
        let schedulers =
            SchedulerSet::build_with_online(scheduler, topology.total(), topology.online())
                .into_schedulers();
        Self::try_spawn_schedulers_inner(schedulers, handle, None, thread_ceiling, boot)
    }

    /// [`spawn_with_service`](Self::spawn_with_service) using a
    /// host-owned Tokio runtime.
    ///
    /// The host runtime must outlive the returned scheduler runtime.
    ///
    /// # Errors
    ///
    /// Distinguishes scheduler-thread startup failure from the factory's
    /// original error.
    pub fn spawn_with_handle_and_service<E, F, S>(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        factory: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<S, E> + Send + 'static,
        S: SchedulerRuntimeService,
    {
        Self::try_spawn_with_handle_and_thread_ceiling_and_service(
            scheduler,
            handle,
            DEFAULT_THREAD_CEILING,
            move |scheduler, runtime| {
                factory(scheduler, runtime).map(|service| Some(Box::new(service) as RuntimeService))
            },
        )
    }

    /// Shared spine: clone the `Node`'s senders, then drive the scheduler on a
    /// dedicated thread entered into `handle`. `owned_runtime` is `Some` only when
    /// DREAM built the runtime (torn down at shutdown); `None` for a lent handle.
    fn try_spawn_inner<E, F>(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        owned_runtime: Option<tokio::runtime::Runtime>,
        thread_ceiling: usize,
        boot: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<Option<RuntimeService>, E>
            + Send
            + 'static,
    {
        Self::try_spawn_schedulers_inner(
            vec![scheduler],
            handle,
            owned_runtime,
            thread_ceiling,
            boot,
        )
    }

    fn try_spawn_schedulers_inner<E, F>(
        schedulers: Vec<Scheduler>,
        handle: tokio::runtime::Handle,
        owned_runtime: Option<tokio::runtime::Runtime>,
        thread_ceiling: usize,
        boot: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<Option<RuntimeService>, E>
            + Send
            + 'static,
    {
        Self::try_spawn_inner_with_idle_park(
            schedulers,
            handle,
            owned_runtime,
            thread_ceiling,
            1,
            None,
            boot,
        )
    }

    #[cfg(test)]
    fn spawn_inner_with_idle_park(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        owned_runtime: Option<tokio::runtime::Runtime>,
        thread_ceiling: usize,
        idle_park_ms: u64,
        idle_park_tx: Option<std::sync::mpsc::Sender<()>>,
    ) -> Self {
        Self::try_spawn_inner_with_idle_park(
            vec![scheduler],
            handle,
            owned_runtime,
            thread_ceiling,
            idle_park_ms,
            idle_park_tx,
            |_, _| Ok::<_, std::convert::Infallible>(None),
        )
        .map_err(runtime_error_from_infallible)
        .expect("injected scheduler runtime starts")
    }

    pub(crate) fn try_spawn_inner_with_idle_park<E, F>(
        schedulers: Vec<Scheduler>,
        handle: tokio::runtime::Handle,
        mut owned_runtime: Option<tokio::runtime::Runtime>,
        thread_ceiling: usize,
        idle_park_ms: u64,
        idle_park_tx: Option<std::sync::mpsc::Sender<()>>,
        boot: F,
    ) -> Result<Self, SchedulerRuntimeStartError<E>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(&mut Scheduler, &tokio::runtime::Handle) -> Result<Option<RuntimeService>, E>
            + Send
            + 'static,
    {
        let mut schedulers = schedulers.into_iter();
        let mut scheduler = schedulers
            .next()
            .expect("a scheduler runtime must own a primary worker");
        let primary_wake = scheduler.host_runtime_wake_notify();
        let siblings: Vec<_> = schedulers.collect();
        let ingress_tx = scheduler.host_op_bounded_sender();
        let node = Node::assemble(
            scheduler.eval_handle(),
            dreamvm_node_substrate::QueryHandle::new(scheduler.substrate_query_sender()),
            scheduler.spawn_child_sender(),
            scheduler.arc_atom_table(),
            ThreadTierPool::new(thread_ceiling),
            Some(handle.clone()),
        );

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<ShutdownRequest>();
        let (quiescence_tx, quiescence_rx) = std::sync::mpsc::channel::<QuiescenceRequest>();
        let (boot_tx, boot_rx) = std::sync::mpsc::sync_channel(1);

        #[cfg(feature = "beam")]
        let sibling_notifies: Vec<_> = siblings
            .iter()
            .map(Scheduler::scheduler_inbox_notify)
            .collect();
        #[cfg(not(feature = "beam"))]
        let sibling_notifies: Vec<Arc<tokio::sync::Notify>> = Vec::new();

        let mut sibling_threads: Vec<JoinHandle<()>> = Vec::with_capacity(siblings.len());
        let mut sibling_start_txs = Vec::with_capacity(siblings.len());
        #[cfg(feature = "beam")]
        let mut sibling_shutdown_handles: Vec<SiblingShutdownHandle> =
            Vec::with_capacity(siblings.len());
        #[cfg(not(feature = "beam"))]
        let sibling_shutdown_handles: Vec<SiblingShutdownHandle> = Vec::new();
        for (index, mut sibling) in siblings.into_iter().enumerate() {
            let scheduler_id = index + 2;
            let stop_sibling = Arc::clone(&stop);
            let sibling_handle = handle.clone();
            #[cfg(feature = "beam")]
            let (sibling_shutdown_tx, sibling_shutdown_rx) =
                std::sync::mpsc::channel::<SiblingShutdownRequest>();
            #[cfg(feature = "beam")]
            let sibling_notify = Arc::clone(&sibling_notifies[index]);
            let (sibling_start_tx, sibling_start_rx) =
                std::sync::mpsc::sync_channel::<Option<RuntimeService>>(1);
            let (sibling_ready_tx, sibling_ready_rx) = std::sync::mpsc::sync_channel(1);
            let thread = std::thread::Builder::new()
                .name(format!("dreamvm-scheduler-{scheduler_id}"))
                .stack_size(scheduler_stack_size())
                .spawn(move || {
                    let _guard = sibling_handle.enter();
                    #[cfg(feature = "beam")]
                    let mut sibling = sibling.drive_context();
                    let _ = sibling_ready_tx.send(());
                    // Physical homes must serve ordinary boot descendants before
                    // the primary's application boot can finish. The same channel
                    // installs its worker service only after successful boot.
                    let mut service: Option<RuntimeService> = None;
                    let mut service_pending = true;
                    while !stop_sibling.load(Ordering::Relaxed) {
                        if service_pending {
                            match sibling_start_rx.try_recv() {
                                Ok(worker) => {
                                    service = worker;
                                    service_pending = false;
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                            }
                        }
                        #[cfg(feature = "beam")]
                        if let Ok(request) = sibling_shutdown_rx.try_recv() {
                            let outcome = drain_sibling_for_shutdown(
                                &mut sibling,
                                service.as_deref_mut(),
                                &sibling_handle,
                                request.deadline,
                            );
                            if let Some(service) = service.take() {
                                service.finish_shutdown(&mut sibling, &sibling_handle);
                            }
                            let _ = request.reply.send(outcome);
                            return;
                        }
                        let result = run_scheduler_once(&mut sibling);
                        if let Some(service) = service.as_mut() {
                            service.drive(&mut sibling, &sibling_handle);
                        }
                        // A selected init stop is owned by the primary's
                        // cooperative transaction. Keep this worker and its
                        // service available until the existing shutdown request.
                        #[cfg(feature = "beam")]
                        if matches!(result, RunResult::HaltRequested(_))
                            && sibling.has_pending_init_stop()
                        {
                            sibling.begin_cooperative_shutdown();
                            continue;
                        }
                        if sibling_run_is_terminal(&result) {
                            // A terminal home can already own boot descendants,
                            // even before its worker service is installed.
                            #[cfg(feature = "beam")]
                            sibling.begin_vm_shutdown();
                            if let Some(service) = service.take() {
                                service.abort(&mut sibling, &sibling_handle);
                            }
                            return;
                        }
                        if park_for_process_capacity_if_needed(&result, &mut sibling) {
                            continue;
                        }
                        if park_for_resident_action_if_needed(&result, &mut sibling) {
                            continue;
                        }
                        // Retained HostOp build and callback holders own another turn
                        // even when no resident is on a compute lane.
                        if matches!(result, RunResult::Drained)
                            && scheduler_has_retained_work(&sibling)
                        {
                            sibling.park_for_io_public(1);
                            continue;
                        }
                        if matches!(result, RunResult::Drained)
                            && !scheduler_has_pollable_traps(&sibling)
                        {
                            sibling.park_for_io_public(idle_park_ms);
                        }
                    }
                    // `SchedulerRuntime::stop_and_join` is also used by Drop,
                    // where there is no explicit graceful-drain request. The
                    // shared stop flag is authoritative for the whole VM, so
                    // seal publication before the worker aborts its service.
                    #[cfg(feature = "beam")]
                    sibling.begin_vm_shutdown();
                    if let Some(service) = service.take() {
                        service.abort(&mut sibling, &sibling_handle);
                    }
                });
            match thread {
                Ok(thread) => {
                    if sibling_ready_rx.recv().is_err() {
                        stop.store(true, Ordering::Relaxed);
                        drop(sibling_start_txs);
                        let _ = thread.join();
                        for notify in &sibling_notifies {
                            notify.notify_one();
                        }
                        for thread in sibling_threads {
                            let _ = thread.join();
                        }
                        if let Some(runtime) = owned_runtime.take() {
                            runtime.shutdown_background();
                        }
                        return Err(SchedulerRuntimeError::SchedulerBootStopped.into());
                    }
                    sibling_start_txs.push(sibling_start_tx);
                    sibling_threads.push(thread);
                    #[cfg(feature = "beam")]
                    sibling_shutdown_handles.push(SiblingShutdownHandle {
                        request: sibling_shutdown_tx,
                        notify: sibling_notify,
                    });
                }
                Err(source) => {
                    stop.store(true, Ordering::Relaxed);
                    drop(sibling_start_txs);
                    for notify in &sibling_notifies {
                        notify.notify_one();
                    }
                    for thread in sibling_threads {
                        let _ = thread.join();
                    }
                    if let Some(runtime) = owned_runtime.take() {
                        runtime.shutdown_background();
                    }
                    return Err(SchedulerRuntimeError::SchedulerThread {
                        scheduler_id,
                        source,
                    }
                    .into());
                }
            }
        }

        let drive_handle = handle.clone();
        let thread = std::thread::Builder::new()
            .name("dreamvm-scheduler".into())
            .stack_size(scheduler_stack_size())
            .spawn(move || {
                // Enter the runtime so `Handle::current()` resolves on this
                // thread (async-BIF offload; gen_server drive-task spawn).
                let _guard = drive_handle.enter();
                #[cfg(feature = "beam")]
                let mut scheduler = scheduler.drive_context();
                let boot = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    boot(&mut scheduler, &drive_handle)
                }));
                let mut service = match boot {
                    Ok(Ok(service)) => service,
                    Ok(Err(source)) => {
                        #[cfg(feature = "beam")]
                        scheduler.begin_vm_shutdown();
                        let _ = boot_tx.send(Err(SchedulerRuntimeStartError::Service { source }));
                        return;
                    }
                    Err(_) => {
                        #[cfg(feature = "beam")]
                        scheduler.begin_vm_shutdown();
                        let _ = boot_tx.send(Err(SchedulerRuntimeStartError::Runtime(
                            SchedulerRuntimeError::SchedulerBootPanicked,
                        )));
                        return;
                    }
                };
                for start in sibling_start_txs {
                    let worker = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        service
                            .as_mut()
                            .and_then(|service| service.worker_service())
                    }));
                    let worker = match worker {
                        Ok(worker) => worker,
                        Err(_) => {
                            #[cfg(feature = "beam")]
                            scheduler.begin_vm_shutdown();
                            if let Some(service) = service.take() {
                                service.abort(&mut scheduler, &drive_handle);
                            }
                            let _ = boot_tx.send(Err(SchedulerRuntimeStartError::Runtime(
                                SchedulerRuntimeError::SchedulerBootPanicked,
                            )));
                            return;
                        }
                    };
                    if start.send(worker).is_err() {
                        #[cfg(feature = "beam")]
                        scheduler.begin_vm_shutdown();
                        if let Some(service) = service.take() {
                            service.abort(&mut scheduler, &drive_handle);
                        }
                        let _ = boot_tx.send(Err(SchedulerRuntimeStartError::Runtime(
                            SchedulerRuntimeError::SchedulerBootStopped,
                        )));
                        return;
                    }
                }
                let _ = boot_tx.send(Ok(()));
                while !stop_thread.load(Ordering::Relaxed) {
                    if let Ok(request) = shutdown_rx.try_recv() {
                        let outcome = drain_for_shutdown(
                            &mut scheduler,
                            service.as_deref_mut(),
                            &drive_handle,
                            request.started,
                            request.timeout,
                            &sibling_shutdown_handles,
                        );
                        if let Some(service) = service.take() {
                            service.finish_shutdown(&mut scheduler, &drive_handle);
                        }
                        // All sibling services have acknowledged their drain.
                        // Seal publication after the primary service releases
                        // its final cooperative work, including timeout paths.
                        #[cfg(feature = "beam")]
                        scheduler.begin_vm_shutdown();
                        let _ = request.reply.send(outcome);
                        return;
                    }
                    if let Ok(request) = quiescence_rx.try_recv() {
                        drain_to_quiescence(&mut scheduler);
                        #[cfg(test)]
                        let channel_aliases =
                            scheduler.channel_alias_count_for_runtime_observation();
                        #[cfg(test)]
                        let cancellation_state = RuntimeCancellationState {
                            eval_pending: scheduler.off_vm_eval_pending_count(),
                            channel_aliases,
                            eval_runners: scheduler.off_vm_eval_runner_count(),
                        };
                        #[cfg(not(test))]
                        let cancellation_state = ();
                        let _ = request.reply.send(cancellation_state);
                        continue;
                    }
                    // Idle: park briefly so an arriving eval op wakes us within the
                    // backstop rather than busy-spinning a core.
                    let result = run_scheduler_once(&mut scheduler);
                    if let Some(service) = service.as_mut() {
                        service.drive(&mut scheduler, &drive_handle);
                    }
                    // The initial notice is not final: applications and the
                    // exact boot heart retain normal publication authority until
                    // the accepted stop's cooperative completion finishes.
                    #[cfg(feature = "beam")]
                    if scheduler.has_pending_init_stop() {
                        let _outcome = drain_for_shutdown(
                            &mut scheduler,
                            service.as_deref_mut(),
                            &drive_handle,
                            Instant::now(),
                            None,
                            &sibling_shutdown_handles,
                        );
                        if let Some(service) = service.take() {
                            service.finish_shutdown(&mut scheduler, &drive_handle);
                        }
                        // Completion already seals, while a bounded timeout
                        // still uses the existing final-owner shutdown law.
                        scheduler.begin_vm_shutdown();
                        return;
                    }
                    if sibling_run_is_terminal(&result) {
                        // Actual Immediate halt or node death follows the same
                        // terminal service law as a sibling, not the paused
                        // cooperative stop transaction above.
                        if let Some(service) = service.take() {
                            service.abort(&mut scheduler, &drive_handle);
                        }
                        return;
                    }
                    if park_for_process_capacity_if_needed(&result, &mut scheduler) {
                        continue;
                    }
                    if park_for_resident_action_if_needed(&result, &mut scheduler) {
                        continue;
                    }
                    // Retained HostOp build and callback holders own another turn
                    // even when no resident is on a compute lane.
                    if matches!(result, RunResult::Drained)
                        && scheduler_has_retained_work(&scheduler)
                    {
                        scheduler.park_for_io_public(1);
                        continue;
                    }
                    if matches!(result, RunResult::Drained)
                        && !scheduler_has_pollable_traps(&scheduler)
                    {
                        if let Some(tx) = &idle_park_tx {
                            let _ = tx.send(());
                        }
                        scheduler.park_for_io_public(idle_park_ms);
                    }
                }
                // Cover the ungraceful `stop_and_join` and Drop path. An
                // explicit shutdown request seals after cooperative services and
                // returns above; reaching here means the VM-wide stop flag is
                // the authority transition instead.
                #[cfg(feature = "beam")]
                scheduler.begin_vm_shutdown();
                if let Some(service) = service.take() {
                    service.abort(&mut scheduler, &drive_handle);
                }
            });
        let thread = match thread {
            Ok(thread) => thread,
            Err(source) => {
                stop.store(true, Ordering::Relaxed);
                for notify in &sibling_notifies {
                    notify.notify_one();
                }
                for thread in sibling_threads {
                    let _ = thread.join();
                }
                if let Some(runtime) = owned_runtime.take() {
                    runtime.shutdown_background();
                }
                return Err(SchedulerRuntimeError::SchedulerThread {
                    scheduler_id: 1,
                    source,
                }
                .into());
            }
        };

        match boot_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                let _ = thread.join();
                stop.store(true, Ordering::Relaxed);
                for notify in &sibling_notifies {
                    notify.notify_one();
                }
                for sibling in sibling_threads {
                    let _ = sibling.join();
                }
                if let Some(runtime) = owned_runtime.take() {
                    runtime.shutdown_background();
                }
                return Err(error);
            }
            Err(_) => {
                let error = if thread.join().is_err() {
                    SchedulerRuntimeError::SchedulerBootPanicked
                } else {
                    SchedulerRuntimeError::SchedulerBootStopped
                };
                stop.store(true, Ordering::Relaxed);
                for notify in &sibling_notifies {
                    notify.notify_one();
                }
                for sibling in sibling_threads {
                    let _ = sibling.join();
                }
                if let Some(runtime) = owned_runtime.take() {
                    runtime.shutdown_background();
                }
                return Err(error.into());
            }
        }

        Ok(Self {
            node,
            stop,
            primary_wake,
            shutdown_tx,
            quiescence_tx,
            ingress_tx,
            thread: Some(thread),
            sibling_threads,
            sibling_notifies,
            runtime: owned_runtime,
        })
    }

    /// The [`Node`] handle into this running VM. Cheap to clone; hand clones to
    /// as many tokio tasks / OS threads as need to reach the VM.
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Consume work accepted on this runtime's ingress lane before the call and
    /// drive finite runnable scheduler work until the run queue drains.
    ///
    /// This is a runtime boundary barrier, not a VM shutdown: parked processes,
    /// future timers, and long-lived idle native hosts remain alive and do not
    /// hold it open. A wired scheduler set repeats its applied-quiescence round
    /// when draining earlier work produces more cross-scheduler work, so a query
    /// issued after this returns cannot overtake that causal delivery. Effects
    /// submitted concurrently through another ingress source are outside the
    /// ordering guarantee. Returns `false` if a participating scheduler stops
    /// before it can complete the marker.
    pub fn quiesce(&self) -> bool {
        self.quiesce_state().is_some()
    }

    fn quiesce_state(&self) -> Option<RuntimeCancellationState> {
        // The marker rides the SAME FIFO lane as Node::send/eval/call. A
        // separate control channel cannot establish accepted-before-call
        // ordering: the scheduler may observe that channel before it observes
        // an already-accepted HostOp. The scheduler acknowledges this marker
        // only after causally-admitted scheduler work reaches applied
        // quiescence, then the control request below records cancellation state
        // at that boundary.
        let ack = QuiescenceAck::new();
        let mut marker = HostOp::QuiescenceFence { ack: ack.clone() };
        loop {
            match self.ingress_tx.try_send(marker) {
                Ok(()) => {
                    self.primary_wake.notify_one();
                    break;
                }
                Err(error) if error.is_full() => {
                    marker = error.into_op();
                    std::thread::yield_now();
                }
                Err(_) => return None,
            }
        }
        if !ack.wait() {
            return None;
        }

        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        if self
            .quiescence_tx
            .send(QuiescenceRequest { reply: reply_tx })
            .is_err()
        {
            return None;
        }
        self.primary_wake.notify_one();
        reply_rx.recv().ok()
    }

    /// Settle already-runnable work, run the bounded embedded shutdown drain,
    /// then join the scheduler thread.
    pub fn shutdown(mut self) -> ShutdownOutcome {
        self.shutdown_with_timeout(None)
    }

    pub(crate) fn shutdown_with_timeout(&mut self, timeout: Option<Duration>) -> ShutdownOutcome {
        let Some(thread) = self.thread.take() else {
            return ShutdownOutcome::SchedulerStopped;
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        let sent = self.shutdown_tx.send(ShutdownRequest {
            started: Instant::now(),
            timeout,
            reply: reply_tx,
        });
        self.primary_wake.notify_one();
        if sent.is_err() {
            let joined = thread.join();
            let sibling_panicked = self.stop_siblings_and_join();
            self.release_runtime();
            return if joined.is_err() || sibling_panicked {
                ShutdownOutcome::SchedulerPanicked
            } else {
                ShutdownOutcome::SchedulerStopped
            };
        }
        let outcome = reply_rx.recv().unwrap_or(ShutdownOutcome::SchedulerStopped);
        let joined = thread.join();
        let sibling_panicked = self.stop_siblings_and_join();
        self.release_runtime();
        if joined.is_err() || sibling_panicked {
            ShutdownOutcome::SchedulerPanicked
        } else {
            outcome
        }
    }

    pub(crate) fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.primary_wake.notify_one();
        for notify in &self.sibling_notifies {
            notify.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        for thread in self.sibling_threads.drain(..) {
            let _ = thread.join();
        }
        self.release_runtime();
    }

    fn stop_siblings_and_join(&mut self) -> bool {
        self.stop.store(true, Ordering::Relaxed);
        for notify in &self.sibling_notifies {
            notify.notify_one();
        }
        // Join every sibling thread (do not short-circuit on the first
        // panic; leaving a thread unjoined would orphan it).
        let mut panicked = false;
        for thread in self.sibling_threads.drain(..) {
            if thread.join().is_err() {
                panicked = true;
            }
        }
        panicked
    }

    fn release_runtime(&mut self) {
        // A blocking `Runtime` drop can panic in an async host. The scheduler is
        // already joined, so background shutdown can release the owned runtime.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(feature = "beam")]
fn run_scheduler_once(scheduler: &mut dreamvm_sched::SchedulerDriveContext<'_>) -> RunResult {
    scheduler.run_one()
}

#[cfg(not(feature = "beam"))]
fn run_scheduler_once(scheduler: &mut Scheduler) -> RunResult {
    scheduler.run_one()
}

#[cfg(feature = "beam")]
fn sibling_run_is_terminal(result: &RunResult) -> bool {
    matches!(
        result,
        RunResult::NodeTerminated(_) | RunResult::HaltRequested(_)
    )
}

#[cfg(not(feature = "beam"))]
fn sibling_run_is_terminal(_result: &RunResult) -> bool {
    false
}

fn drain_for_shutdown(
    scheduler: &mut Scheduler,
    mut service: Option<&mut dyn SchedulerRuntimeService>,
    runtime: &tokio::runtime::Handle,
    started: Instant,
    requested: Option<Duration>,
    sibling_shutdown_handles: &[SiblingShutdownHandle],
) -> ShutdownOutcome {
    // Reject new external work while preserving term/code authority for the
    // accepted work, kernel hook, and application shutdown callbacks. The
    // coordinator seals those owners after all cooperative services finish.
    scheduler.begin_cooperative_shutdown();
    let mut timeout_ms = requested.map(|timeout| {
        let millis = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        if timeout.is_zero() { 0 } else { millis.max(1) }
    });
    let fallback_ms = u64::try_from(DEFAULT_SHUTDOWN_TIMEOUT.as_millis()).unwrap_or(u64::MAX);
    scheduler.apply_kernel_shutdown_timeout(&mut timeout_ms);
    let timeout = timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_SHUTDOWN_TIMEOUT);
    let deadline = started.checked_add(timeout);

    // Shutdown arrives on a control channel separate from ordinary VM work.
    // Let work which was already runnable finish first so that the control
    // message cannot overtake, for example, a logger handler event queued by a
    // host eval which just returned. This settling pass shares the graceful
    // shutdown deadline and therefore cannot turn a bounded stop into an
    // unbounded wait for a busy process.
    let settled = drive_until_terminal(
        scheduler,
        service.as_deref_mut(),
        runtime,
        deadline,
        ShutdownPhase::Settling,
    );
    if let Some(service) = service.as_deref_mut() {
        service.begin_shutdown(scheduler, runtime);
    }
    let hooks_completed = settled
        && scheduler.apply_kernel_shutdown_hooks_bounded(&mut timeout_ms, started, fallback_ms);
    let sibling_replies = request_sibling_shutdown(sibling_shutdown_handles, deadline);
    scheduler.begin_shutdown_drain();
    let drain_service = service.as_deref_mut();
    let primary_drained = hooks_completed
        && drive_until_terminal(
            scheduler,
            drain_service,
            runtime,
            deadline,
            ShutdownPhase::Applications,
        );
    // Siblings are already in their ordinary shutdown service loop. Complete
    // the exact heart notification while they still drive; waiting for their
    // acknowledgements first would strand a heart owned by a sibling.
    #[cfg(feature = "beam")]
    let stop_completed =
        primary_drained && complete_init_stop(scheduler, service.as_deref_mut(), runtime, deadline);
    #[cfg(not(feature = "beam"))]
    let stop_completed = primary_drained;
    // Remaining detached services do not receive orderly shutdown callbacks.
    // Their original cancellation/completion owner must nevertheless retire
    // state and captures before this runtime can truthfully report Drained.
    scheduler.begin_hosted_shutdown();
    let hosted_retired = drive_until_terminal(
        scheduler,
        service,
        runtime,
        deadline,
        ShutdownPhase::HostedRetirement,
    );
    let mut sibling_stopped = false;
    let mut sibling_timed_out = false;
    // Each sibling applies `deadline` inside its own drain and therefore
    // reports `TimedOut` promptly once cooperative work can observe it. Still
    // wait for the acknowledgement after that point: the worker service must
    // finish before the primary service releases coordinator-owned resources.
    // As with the final thread join, a callback which blocks its owning worker
    // cannot be preempted safely inside this process.
    for (admitted, reply) in sibling_replies {
        let outcome = if !admitted {
            ShutdownOutcome::SchedulerStopped
        } else {
            reply.recv().unwrap_or(ShutdownOutcome::SchedulerStopped)
        };
        sibling_stopped |= matches!(outcome, ShutdownOutcome::SchedulerStopped);
        sibling_timed_out |= matches!(outcome, ShutdownOutcome::TimedOut);
    }

    if !settled || !primary_drained || !stop_completed || !hosted_retired || sibling_timed_out {
        ShutdownOutcome::TimedOut
    } else if sibling_stopped {
        ShutdownOutcome::SchedulerStopped
    } else {
        ShutdownOutcome::Drained
    }
}

#[cfg(feature = "beam")]
fn request_sibling_shutdown(
    sibling_shutdown_handles: &[SiblingShutdownHandle],
    deadline: Option<Instant>,
) -> Vec<(bool, std::sync::mpsc::Receiver<ShutdownOutcome>)> {
    sibling_shutdown_handles
        .iter()
        .map(|sibling| {
            let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
            let admitted = sibling
                .request
                .send(SiblingShutdownRequest {
                    deadline,
                    reply: reply_tx,
                })
                .is_ok();
            if admitted {
                sibling.notify.notify_one();
            }
            (admitted, reply_rx)
        })
        .collect()
}

#[cfg(not(feature = "beam"))]
fn request_sibling_shutdown(
    _sibling_shutdown_handles: &[SiblingShutdownHandle],
    _deadline: Option<Instant>,
) -> Vec<(bool, std::sync::mpsc::Receiver<ShutdownOutcome>)> {
    Vec::new()
}

#[cfg(feature = "beam")]
fn drain_sibling_for_shutdown(
    scheduler: &mut Scheduler,
    mut service: Option<&mut dyn SchedulerRuntimeService>,
    runtime: &tokio::runtime::Handle,
    deadline: Option<Instant>,
) -> ShutdownOutcome {
    scheduler.begin_cooperative_shutdown();
    // Every physical owner participates in shutdown. A worker reported above
    // `schedulers_online` can still own parked processes, so it must apply
    // teardown signals and empty that local table before the VM joins it.
    if let Some(service) = service.as_deref_mut() {
        service.begin_shutdown(scheduler, runtime);
    }
    scheduler.begin_shutdown_drain();
    loop {
        if !drive_until_terminal(
            scheduler,
            service.as_deref_mut(),
            runtime,
            deadline,
            ShutdownPhase::Applications,
        ) {
            return ShutdownOutcome::TimedOut;
        }
        if !scheduler.has_pending_init_stop() {
            scheduler.begin_hosted_shutdown();
            return if drive_until_terminal(
                scheduler,
                service,
                runtime,
                deadline,
                ShutdownPhase::HostedRetirement,
            ) {
                ShutdownOutcome::Drained
            } else {
                ShutdownOutcome::TimedOut
            };
        }
        // Local quiescence is not the shared stop's heart acknowledgement.
        // Keep service and resident owner alive until the primary completes
        // it, or the existing host shutdown deadline forces typed teardown.
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return ShutdownOutcome::TimedOut;
        }
        scheduler.park_for_io_public(1);
    }
}

#[cfg(feature = "beam")]
fn complete_init_stop(
    scheduler: &mut Scheduler,
    mut service: Option<&mut dyn SchedulerRuntimeService>,
    runtime: &tokio::runtime::Handle,
    deadline: Option<Instant>,
) -> bool {
    use dreamvm_sched::InitStopCompletion;
    while scheduler.has_pending_init_stop() {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            // A timeout never masquerades as heart completion or consumes the
            // retained original action. The caller applies existing teardown.
            return false;
        }
        match scheduler.advance_init_stop_completion() {
            InitStopCompletion::Complete(_) => return true,
            InitStopCompletion::Waiting => {}
        }
        let result = scheduler.run_one();
        if let Some(service) = service.as_deref_mut() {
            service.drive(scheduler, runtime);
        }
        if park_for_process_capacity_if_needed(&result, scheduler)
            || park_for_resident_action_if_needed(&result, scheduler)
        {
            continue;
        }
        if matches!(result, RunResult::Drained) && !scheduler_has_pollable_traps(scheduler) {
            scheduler.park_for_io_public(1);
        }
    }
    // A real Immediate halt can supersede and consume the selected stop.
    true
}

#[derive(Clone, Copy)]
enum ShutdownPhase {
    Settling,
    Applications,
    HostedRetirement,
}

fn drive_until_terminal(
    scheduler: &mut Scheduler,
    mut service: Option<&mut dyn SchedulerRuntimeService>,
    runtime: &tokio::runtime::Handle,
    deadline: Option<Instant>,
    phase: ShutdownPhase,
) -> bool {
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }
        if matches!(phase, ShutdownPhase::HostedRetirement) {
            // A refused terminal reservation leaves the original resident
            // intact. Retry that owner under the same shutdown deadline.
            scheduler.begin_hosted_shutdown();
        }
        let result = scheduler.run_one();
        if let Some(service) = service.as_deref_mut() {
            service.drive(scheduler, runtime);
        }
        if park_for_process_capacity_if_needed(&result, scheduler) {
            continue;
        }
        if park_for_resident_action_if_needed(&result, scheduler) {
            continue;
        }
        if shutdown_run_is_terminal(&result, scheduler, phase) {
            // The service cycle may have admitted scheduler work after the
            // slot reported `Drained`. Recheck once before declaring the whole
            // VM quiescent; a non-terminal result returns to the ordinary loop.
            if service.is_none() {
                return true;
            }
            let recheck = scheduler.run_one();
            if park_for_resident_action_if_needed(&recheck, scheduler) {
                continue;
            }
            if shutdown_run_is_terminal(&recheck, scheduler, phase) {
                return true;
            }
        } else if matches!(result, RunResult::Drained) && !scheduler_has_pollable_traps(scheduler) {
            // A managed application can be alive but temporarily have no
            // runnable process, for example while its stop callback waits on a
            // receive timeout. Let timers and I/O advance without spinning.
            scheduler.park_for_io_public(1);
        }
    }
}

#[cfg(feature = "beam")]
fn shutdown_run_is_terminal(
    result: &RunResult,
    scheduler: &mut Scheduler,
    phase: ShutdownPhase,
) -> bool {
    match result {
        RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
            !matches!(phase, ShutdownPhase::HostedRetirement)
                || !scheduler.hosted_shutdown_pending()
        }
        RunResult::Drained => {
            !scheduler_has_pollable_traps(scheduler)
                && match phase {
                    ShutdownPhase::Settling => true,
                    ShutdownPhase::Applications => !scheduler.graceful_shutdown_pending(),
                    ShutdownPhase::HostedRetirement => !scheduler.hosted_shutdown_pending(),
                }
        }
        _ => false,
    }
}

#[cfg(not(feature = "beam"))]
fn shutdown_run_is_terminal(
    result: &RunResult,
    scheduler: &mut Scheduler,
    phase: ShutdownPhase,
) -> bool {
    matches!(result, RunResult::Drained)
        && (!matches!(phase, ShutdownPhase::HostedRetirement)
            || !scheduler.hosted_shutdown_pending())
}

fn drain_to_quiescence(scheduler: &mut Scheduler) {
    loop {
        let result = scheduler.run_one();
        if park_for_process_capacity_if_needed(&result, scheduler) {
            continue;
        }
        if park_for_resident_action_if_needed(&result, scheduler) {
            continue;
        }
        if run_is_terminal(result) && !scheduler_has_pollable_traps(scheduler) {
            return;
        }
    }
}

#[cfg(feature = "beam")]
fn park_for_process_capacity_if_needed(result: &RunResult, scheduler: &mut Scheduler) -> bool {
    let RunResult::ProcessCapacityWait(wait) = result else {
        return false;
    };
    scheduler.park_for_process_capacity(*wait);
    true
}

#[cfg(not(feature = "beam"))]
fn park_for_process_capacity_if_needed(_result: &RunResult, _scheduler: &mut Scheduler) -> bool {
    false
}

#[cfg(feature = "beam")]
fn park_for_resident_action_if_needed(result: &RunResult, scheduler: &mut Scheduler) -> bool {
    if !matches!(
        result,
        RunResult::ResidentActionWait(_)
            | RunResult::ProfileDeliveryWait
            | RunResult::TraceLifecycleWait
    ) {
        return false;
    }
    scheduler.park_for_io_public(10);
    true
}

#[cfg(not(feature = "beam"))]
fn park_for_resident_action_if_needed(_result: &RunResult, _scheduler: &mut Scheduler) -> bool {
    false
}

#[cfg(feature = "beam")]
fn scheduler_has_retained_work(scheduler: &Scheduler) -> bool {
    scheduler.has_runnable_work()
}

#[cfg(not(feature = "beam"))]
fn scheduler_has_retained_work(scheduler: &Scheduler) -> bool {
    scheduler.has_retained_native_work()
}

#[cfg(feature = "beam")]
fn scheduler_has_pollable_traps(scheduler: &Scheduler) -> bool {
    scheduler.has_pollable_traps()
}

#[cfg(not(feature = "beam"))]
fn scheduler_has_pollable_traps(_scheduler: &Scheduler) -> bool {
    // The native process kernel reports `Progress` whenever a fiber leaves an
    // immediate continuation ready for the next pass. It has no separately
    // published interpreter-trap set to consult after `Drained`.
    false
}

#[cfg(feature = "beam")]
fn scheduler_stack_size() -> usize {
    dreamvm_sched::BEAM_INTERP_STACK_SIZE
}

#[cfg(not(feature = "beam"))]
fn scheduler_stack_size() -> usize {
    dreamvm_sched::NATIVE_SCHEDULER_STACK_SIZE
}

#[cfg(feature = "beam")]
fn run_is_terminal(result: RunResult) -> bool {
    matches!(
        result,
        RunResult::Drained | RunResult::NodeTerminated(_) | RunResult::HaltRequested(_)
    )
}

#[cfg(not(feature = "beam"))]
fn run_is_terminal(result: RunResult) -> bool {
    matches!(result, RunResult::Drained)
}

impl Drop for SchedulerRuntime {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

/// Build a test scheduler, optionally giving it a distribution identity.
///
/// `node_prefix` is a prefix rather than the finished name. The registry behind
/// [`dreamvm_term::NodeIdentityReservation::exact`] is process-global, and
/// `cargo test` runs `#[tokio::test]` functions as threads of one process, so
/// two tests that name the same node race and the loser panics with
/// `NodeIdentityCollision`. Each call therefore reserves
/// `<prefix>-<n>@127.0.0.1` with a counter unique within the process; no test
/// asserts on the name, only on having a live identity to address.
#[cfg(all(test, feature = "beam"))]
fn scheduler_on_node(
    atom_table: dreamvm_atom_table::AtomTable,
    bif_table: dreamvm_bif_erlang::BifTable,
    node_prefix: Option<&str>,
) -> Scheduler {
    static NEXT_TEST_NODE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let scheduler = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let Some(prefix) = node_prefix else {
        return scheduler;
    };
    let node = format!(
        "{prefix}-{}@127.0.0.1",
        NEXT_TEST_NODE.fetch_add(1, Ordering::Relaxed)
    );
    let domain = scheduler.vm_identity_domain();
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("test scheduler reserves its distribution incarnation");
    let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
        erly_symbols::NodeName::parse(&node).expect("test node name is valid"),
        0,
    )
    .expect("test node identity is not already live");
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("test scheduler activates its named identity");
    scheduler
}

#[cfg(test)]
mod lifecycle_error_tests {
    use super::{ShutdownError, ShutdownOutcome, finish_async_shutdown};

    #[tokio::test]
    async fn async_shutdown_distinguishes_cancelled_and_panicked_host_tasks() {
        let cancelled = tokio::spawn(std::future::pending::<ShutdownOutcome>());
        cancelled.abort();
        assert!(matches!(
            finish_async_shutdown(cancelled.await),
            Err(ShutdownError::HostTaskCancelled { .. })
        ));

        let panicked = tokio::spawn(async { panic!("injected shutdown task panic") });
        assert!(matches!(
            finish_async_shutdown(panicked.await),
            Err(ShutdownError::HostTaskPanicked { .. })
        ));
    }
}

#[cfg(test)]
mod cancellation_tests;
#[cfg(test)]
mod idle_wake_tests;
#[cfg(all(test, feature = "beam"))]
mod shutdown_order_tests;

#[cfg(all(test, not(feature = "beam")))]
mod shutdown_retirement_tests;
