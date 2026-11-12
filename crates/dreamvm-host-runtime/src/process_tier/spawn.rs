//! Terminal recipes, `ProcessSpec`, spawn factories and the thread-tier pool.

use super::*;

pub(super) enum TaskFault {
    Exit(NativeBodyExitSource),

    AlreadyPublished,
    Panic(String),
}

/// Private unwind payload that makes a fatal async or thread self-exit a
/// terminal body boundary. The supported catch points translate it to an
/// ordinary process exit instead of `{rust_panic, _}`.
#[derive(Debug)]
pub(super) struct SelectedNativeSelfExit;

pub(super) fn raise_process_home_self_exit() -> ! {
    std::panic::resume_unwind(Box::new(SelectedNativeSelfExit))
}

pub(super) fn task_fault_from_panic(payload: Box<dyn std::any::Any + Send>) -> TaskFault {
    {
        return match payload.downcast::<SelectedNativeSelfExit>() {
            Ok(_) => TaskFault::AlreadyPublished,
            Err(payload) => TaskFault::Panic(bounded_payload_string(payload)),
        };
    }
}

/// Select one rootless selected terminal or consume it into the sole
/// pre-ready startup close transaction.
pub(super) fn select_terminal_reason(
    outcome: Result<(), TaskFault>,
    latch: &AckLatch,
    service: &str,
) -> Option<SelectedNativeExitSource> {
    let source = match outcome {
        Ok(()) => {
            let _ = latch.fire(InitAck::Ready);
            return Some(SelectedNativeExitSource::normal());
        }
        Err(TaskFault::AlreadyPublished) => return None,
        Err(TaskFault::Exit(source)) => source,
        Err(TaskFault::Panic(message)) => {
            tracing::error!(
                service,
                payload = %message,
                "native tier process panicked; exiting {{rust_panic, Msg}}"
            );
            SelectedNativeExitSource::rust_panic(&message)
        }
    };
    latch.fail_initialization(source).err()
}

/// Publish one selected rootless terminal after ready becomes authoritative.
pub(super) async fn publish_terminal(
    source: SelectedNativeExitSource,
    latch: &AckLatch,
    host_op_tx: &RuntimeHostEffects,
    pid: &DreamPid,
) {
    if !latch.wait_startup_ready().await {
        crate::retire_selected_native_exit_source(source);
        return;
    }
    if let Err(source) = host_op_tx.send_selected_native_exit_source(pid.clone(), source) {
        crate::retire_selected_native_exit_source(source);
    }
}

/// Drive an async-tier body to completion, catching a panic so it becomes the
/// `{rust_panic, Msg}` exit rather than aborting a runtime worker.
pub(super) async fn drive_async(
    fut: Pin<Box<dyn Future<Output = Result<(), NativeBodyExitSource>> + Send>>,
    latch: AckLatch,
    host_op_tx: RuntimeHostEffects,
    pid: DreamPid,
    service: String,
    mailbox: Arc<NativeMailbox>,
) {
    use futures_util::FutureExt as _;
    let outcome = match AssertUnwindSafe(fut).catch_unwind().await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(TaskFault::Exit(reason)),
        Err(payload) => Err(task_fault_from_panic(payload)),
    };
    // A dropped receive or request still owns cleanup at the resident. Do not
    // publish init readiness or a terminal until that exact owner is idle.
    let _ = mailbox.wait_owner_idle(&host_op_tx).await;
    let Some(reason) = select_terminal_reason(outcome, &latch, &service) else {
        return;
    };
    publish_terminal(reason, &latch, &host_op_tx, &pid).await;
}

/// A local spawn spec for a native process home.
///
/// The home type is inferred from [`ProcessSpec::async_task`],
/// [`ProcessSpec::thread`], or [`ProcessSpec::fiber`]. It makes home-specific
/// options compile-time facts: only a fiber spec has [`stack_size`](Self::stack_size),
/// and every spec is started through [`Node::spawn_process`](crate::Node::spawn_process)
/// without repeating the home at the call site.
#[must_use = "a process specification does nothing until it is spawned or added to a supervisor"]
pub struct ProcessSpec<H> {
    pub(crate) registration: Option<Atom>,
    pub(crate) home: H,
    pub(crate) link_to_parent: Option<ProcessHandle>,
    pub(crate) trap_exit: bool,
    pub(crate) init_timeout: Option<Duration>,
    pub(crate) pending_work_limits: PendingWorkLimits,
}

impl ProcessSpec<crate::home::AsyncTask> {
    /// Create a selected process whose Tokio body returns one rootless native
    /// exit source. The scheduler constructs the exact terminal reason under
    /// the process's resident heap authority.
    ///
    /// # Compiler recursion budget
    ///
    /// Some async bodies retain the runtime's concrete term and effect graph
    /// across an await. If rustc reports `E0275` while evaluating `Send` or
    /// `Sync` for that graph, add this attribute at your consumer crate's root:
    ///
    /// ```ignore
    /// #![recursion_limit = "256"]
    /// ```
    ///
    /// Dependency crate attributes do not set the consumer's recursion budget.
    /// This adjustment is needed only for compositions that exceed rustc's
    /// default budget; it does not change the body's `Send` requirement.
    pub fn async_task<F, Fut>(body: F) -> Self
    where
        F: FnOnce(AsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), SelectedNativeExitSource>> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::AsyncTask {
                body: Box::new(move |ctx| Box::pin(body(ctx))),
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }
}

impl ProcessSpec<crate::home::Thread> {
    /// Create a selected process whose OS-thread body returns one rootless
    /// native exit source. The scheduler constructs the exact terminal reason
    /// under resident authority.
    pub fn thread<F>(body: F) -> Self
    where
        F: FnOnce(ThreadCtx) -> Result<(), SelectedNativeExitSource> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::Thread {
                body: Box::new(body),
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }
}

impl ProcessSpec<crate::home::Fiber> {
    /// Create a selected process whose VM-owned fiber returns one rootless
    /// native exit source.
    ///
    /// The source remains outside resident words while the startup arbiter
    /// selects initialization failure or ordinary completion. On ordinary
    /// completion the scheduler prepares it once under the exact parked
    /// process and builds the exit exception with the complete root inventory.
    pub fn fiber<F>(body: F) -> Self
    where
        F: for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), SelectedNativeExitSource> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::Fiber {
                body: Box::new(body),
                stack_bytes: None,
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }

    /// Set the fiber coroutine stack size in bytes (default
    /// [`dreamvm_fiber::DEFAULT_STACK_BYTES`], 1 MiB).
    pub fn stack_size(mut self, bytes: usize) -> Self {
        self.home.stack_bytes = Some(bytes);
        self
    }
}

impl<H> ProcessSpec<H> {
    /// Register the process under `name` when it starts.
    ///
    /// Registration is explicit because most Rust callers already hold the
    /// returned [`ProcessHandle`](crate::ProcessHandle). A name is useful when
    /// BEAM code or independently started processes need a stable destination.
    /// Starting a second process with the same name fails with an
    /// `already_started` error.
    pub fn registered(mut self, name: Atom) -> Self {
        self.registration = Some(name);
        self
    }

    /// Link the spawned process to `parent` at spawn time, atomically.
    ///
    /// A handle returned by a successful DREAM spawn retains the exact live
    /// generation needed to authorize this relationship. A handle imported
    /// from a raw PID returns [`SpawnError::UnverifiedProcessHandle`]. Starting
    /// through another VM returns [`SpawnError::ForeignProcessHandle`]. Both
    /// failures happen before a child is reserved. After initialization, the
    /// exact link commits before a successful spawn result is observable. If
    /// that exact parent stops first, startup returns
    /// [`SpawnError::LinkParentGone`].
    pub fn link_to_parent(mut self, parent: ProcessHandle) -> Self {
        self.link_to_parent = Some(parent);
        self
    }

    /// Set `trap_exit` (default `false`, the OTP process default). A trapping
    /// process reads [`Delivery::Exit`](dreamvm_messaging::Delivery::Exit) from
    /// its mailbox instead of dying on a linked peer's exit.
    pub fn trap_exit(mut self, trap: bool) -> Self {
        self.trap_exit = trap;
        self
    }

    /// Bound the init handshake: the spawner waits at most `timeout` for the
    /// body to ack init. Default: infinity (matching `proc_lib:start_link`). On
    /// a finite timeout expiring the process is killed and the spawn returns a
    /// typed init timeout.
    pub fn init_timeout(mut self, timeout: Duration) -> Self {
        self.init_timeout = Some(timeout);
        self
    }

    /// Apply process-local pending-message and pending-signal limits.
    pub fn pending_work_limits(mut self, limits: PendingWorkLimits) -> Self {
        self.pending_work_limits = limits;
        self
    }
}

pub(crate) fn async_supervised_factory(
    make_spec: Arc<dyn Fn() -> ProcessSpec<crate::home::AsyncTask> + Send + Sync>,
    _thread_pool: Arc<ThreadTierPool>,
    scope: VmScopeId,
) -> ChildFactory {
    Arc::new(move || {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = make_spec();
        let link_to_parent = resolve_link_parent(&scope, link_to_parent)?;
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let plan = async_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            AckLatch::new_async(ack_tx),
            pending_work_limits,
        );
        Ok(PlannedChild::new(plan, move |pid| {
            StartedChild::initializing(pid, ack_rx, init_timeout)
        }))
    })
}

pub(crate) fn thread_supervised_factory(
    make_spec: Arc<dyn Fn() -> ProcessSpec<crate::home::Thread> + Send + Sync>,
    thread_pool: Arc<ThreadTierPool>,
    scope: VmScopeId,
) -> ChildFactory {
    Arc::new(move || {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = make_spec();
        let link_to_parent = resolve_link_parent(&scope, link_to_parent)?;
        let permit = thread_pool
            .try_acquire()
            .ok_or_else(|| -> ChildSpawnError {
                Box::new(SpawnError::ThreadPoolSaturated {
                    ceiling: thread_pool.ceiling(),
                })
            })?;
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let plan = thread_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            AckLatch::new_async(ack_tx),
            permit,
            pending_work_limits,
        );
        Ok(PlannedChild::new(plan, move |pid| {
            StartedChild::initializing(pid, ack_rx, init_timeout)
        }))
    })
}

pub(crate) fn fiber_supervised_factory(
    make_spec: Arc<dyn Fn() -> ProcessSpec<crate::home::Fiber> + Send + Sync>,
    _thread_pool: Arc<ThreadTierPool>,
    scope: VmScopeId,
) -> ChildFactory {
    Arc::new(move || {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = make_spec();
        let link_to_parent = resolve_link_parent(&scope, link_to_parent)?;
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let plan = sync_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            home.stack_bytes
                .unwrap_or(dreamvm_fiber::DEFAULT_STACK_BYTES),
            AckLatch::new_async(ack_tx),
            pending_work_limits,
        )
        .map_err(|error| -> ChildSpawnError { Box::new(error) })?;
        Ok(PlannedChild::new(plan, move |pid| {
            StartedChild::initializing(pid, ack_rx, init_timeout)
        }))
    })
}

pub(crate) fn resolve_link_parent(
    scope: &VmScopeId,
    parent: Option<ProcessHandle>,
) -> Result<Option<ProcessLinkWitness>, SpawnError> {
    parent
        .map(|parent| parent.into_link_witness(scope))
        .transpose()
}

// ---------------------------------------------------------------------------
// The spawn factory (runs on the scheduler thread)
// ---------------------------------------------------------------------------

/// Seat one task or thread bridge in an exact child admission.
pub(super) fn seat_tier_bridge(
    admission: &mut ChildAdmission<'_>,
    bridge: TaskBridge,
    registration: &Option<Atom>,
    trap_exit: bool,
    native_type: &'static str,
) -> Result<ChildSeat, ChildSpawnError> {
    let mut config = ChildConfig::new(native_type).trap_exit(trap_exit);
    if let Some(name) = registration {
        config = config.registered(name.clone());
    }
    admission.seat_rust_process(bridge, config)
}

/// Build the [`ChildPlan`] for an async-tier spawn: it admits the child,
/// sets flags + links, installs the bridge host, spawns the drive task on the
/// VM's runtime, and returns the pid immediately. The scheduler-thread factory
/// never blocks on initialization. The `latch` (built caller-side) carries the
/// init ack back to the spawner.
pub(crate) fn async_spawn_factory(
    body: AsyncBody,
    registration: Option<Atom>,
    link_to_parent: Option<ProcessLinkWitness>,
    trap_exit: bool,
    latch: AckLatch,
    pending_work_limits: PendingWorkLimits,
) -> ChildPlan {
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let plan = ChildPlan::new(
        opts,
        Box::new(move |admission, runtime_receiver| {
            let mailbox = Arc::new(NativeMailbox::default());
            let seat = seat_tier_bridge(
                admission,
                TaskBridge {
                    mailbox: Arc::clone(&mailbox),
                    selected: None,
                    preparing: None,
                },
                &registration,
                trap_exit,
                "async",
            )?;
            let task_pid = seat.pid().clone();
            let task_latch = latch;
            let service = registration.as_ref().map_or_else(
                || "async process".to_owned(),
                |name| name.as_str().to_owned(),
            );
            // The drive task rides the VM's own runtime (Handle::current() resolves
            // on the entered scheduler thread, exactly as spawn_gen_server relies on).
            tokio::runtime::Handle::current().spawn(async move {
                let Ok(runtime) = runtime_receiver.wait_active().await else {
                    return;
                };
                let accounting = runtime.allocation_context().map(|context| {
                    context.with_category(dreamvm_alloc::AllocationCategory::Processes)
                });
                let drive = async move {
                    task_latch.bind_runtime(Arc::clone(&runtime));
                    let host_op_tx = RuntimeHostEffects::resident(runtime.resident_effects());
                    let resource_owner = runtime
                        .take_resource_owner()
                        .expect("an activated async process retains its resource owner");
                    let ctx = AsyncCtx {
                        pid: task_pid.clone(),
                        mailbox: Arc::clone(&mailbox),
                        ack: task_latch.clone(),
                        host_op_tx: host_op_tx.clone(),
                        kernel_mask: KernelMask::EMPTY,
                        resource_owner,
                    };
                    let fut = match std::panic::catch_unwind(AssertUnwindSafe(|| body(ctx))) {
                        Ok(fut) => fut,
                        Err(payload) => {
                            let message = bounded_payload_string(payload);
                            tracing::error!(
                                service,
                                payload = %message,
                                "native tier process factory panicked"
                            );
                            if task_latch.fail_factory(message.clone()) {
                                return;
                            }

                            let reason = SelectedNativeExitSource::rust_panic(&message);
                            publish_terminal(reason, &task_latch, &host_op_tx, &task_pid).await;
                            return;
                        }
                    };
                    drive_async(fut, task_latch, host_op_tx, task_pid, service, mailbox).await;
                };
                let drive = crate::supervise::AccountedFuture::new(drive, accounting);
                drive.await;
            });
            Ok(seat)
        }),
    );
    match link_to_parent {
        Some(witness) => plan.linked_to_exact(witness),
        None => plan,
    }
}

// ---------------------------------------------------------------------------
// The thread tier: a bounded OS-thread pool
// ---------------------------------------------------------------------------

/// Admission control for thread-home processes.
///
/// Each process owns one named OS thread while it runs. A hard permit ceiling
/// prevents unbounded thread creation, and a permit returns to the pool when
/// its process exits. Spawning at capacity returns
/// [`SpawnError::ThreadPoolSaturated`](crate::SpawnError).
pub struct ThreadTierPool {
    permits: Arc<Semaphore>,
    ceiling: usize,
}

/// The default thread-tier ceiling when the embedder names none.
pub const DEFAULT_THREAD_CEILING: usize = 128;

impl ThreadTierPool {
    /// A pool with `ceiling` concurrent thread-tier processes.
    pub fn new(ceiling: usize) -> Arc<Self> {
        Arc::new(Self {
            permits: Arc::new(Semaphore::new(ceiling)),
            ceiling,
        })
    }

    /// Take one permit without blocking, or `None` if the pool is at its
    /// ceiling. The permit is held for the OS thread's whole life and dropped
    /// (returned) when it exits.
    pub(crate) fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.permits).try_acquire_owned().ok()
    }

    pub(crate) fn ceiling(&self) -> usize {
        self.ceiling
    }
}

/// Build the [`ChildPlan`] for a thread-tier spawn: it admits the child,
/// sets flags + links, installs the bridge host, spawns the named OS thread
/// carrying the pool `permit`, and returns the pid immediately. The thread
/// blocks on its mailbox; on exit it returns the permit (drops it) and pushes
/// the terminating host-op.
pub(crate) fn thread_spawn_factory(
    body: ThreadBody,
    registration: Option<Atom>,
    link_to_parent: Option<ProcessLinkWitness>,
    trap_exit: bool,
    latch: AckLatch,
    permit: OwnedSemaphorePermit,
    pending_work_limits: PendingWorkLimits,
) -> ChildPlan {
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let plan = ChildPlan::new(
        opts,
        Box::new(move |admission, runtime_receiver| {
            let mailbox = Arc::new(NativeMailbox::default());
            let seat = seat_tier_bridge(
                admission,
                TaskBridge {
                    mailbox: Arc::clone(&mailbox),
                    selected: None,
                    preparing: None,
                },
                &registration,
                trap_exit,
                "thread",
            )?;
            let thread_pid = seat.pid().clone();
            let service = registration.as_ref().map_or_else(
                || "dreamvm-native-thread".to_owned(),
                |name| name.as_str().to_owned(),
            );
            if service.as_bytes().contains(&0) {
                return Err(Box::new(SpawnError::ThreadCreation {
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "thread name contains a NUL byte",
                    ),
                }));
            }
            let thread_latch = latch;
            let spawned = std::thread::Builder::new()
                .name(service.clone())
                .spawn(move || {
                    let Ok(runtime) = runtime_receiver.wait_active_blocking() else {
                        drop(permit);
                        return;
                    };
                    let accounting = runtime.allocation_context().map(|context| {
                        context.with_category(dreamvm_alloc::AllocationCategory::Processes)
                    });
                    let _allocation_scope = accounting
                        .as_ref()
                        .map(dreamvm_alloc::AccountingContext::enter);
                    thread_latch.bind_runtime(Arc::clone(&runtime));
                    let host_op_tx = RuntimeHostEffects::resident(runtime.resident_effects());
                    let resource_owner = runtime
                        .take_resource_owner()
                        .expect("an activated thread process retains its resource owner");
                    let ctx = ThreadCtx {
                        pid: thread_pid.clone(),
                        mailbox: Arc::clone(&mailbox),
                        ack: thread_latch.clone(),
                        host_op_tx: host_op_tx.clone(),
                        kernel_mask: KernelMask::EMPTY,
                        resource_owner,
                    };
                    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| body(ctx)));
                    // Keep this process's OS thread and pool permit until any
                    // canceled resident receive has completed owner cleanup.
                    let _ = mailbox.wait_owner_idle_blocking(&host_op_tx);
                    // Publish termination only after replacement capacity is
                    // available. Otherwise a supervisor can observe this
                    // process's exit while its thread still holds the permit
                    // and count a spurious saturation as a failed restart.
                    drop(permit);
                    finalize_thread(outcome, &thread_latch, &host_op_tx, &thread_pid, &service);
                });
            if let Err(error) = spawned {
                return Err(Box::new(SpawnError::ThreadCreation { source: error }));
            }
            Ok(seat)
        }),
    );
    match link_to_parent {
        Some(witness) => plan.linked_to_exact(witness),
        None => plan,
    }
}

/// Apply a thread body's outcome (its `catch_unwind` result), mapping a caught
/// panic to the `{rust_panic, Msg}` fault, then applying the same startup
/// terminal fence as [`publish_terminal`].
/// the same init-ack + terminating-host-op contract as the async tier.
pub(super) fn finalize_thread(
    outcome: std::thread::Result<Result<(), NativeBodyExitSource>>,
    latch: &AckLatch,
    host_op_tx: &RuntimeHostEffects,
    pid: &DreamPid,
    service: &str,
) {
    let mapped = match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(TaskFault::Exit(reason)),
        Err(payload) => Err(task_fault_from_panic(payload)),
    };
    let Some(reason) = select_terminal_reason(mapped, latch, service) else {
        return;
    };
    if !latch.wait_startup_ready_blocking() {
        crate::retire_selected_native_exit_source(reason);
        return;
    }

    if let Err(source) = host_op_tx.send_selected_native_exit_source(pid.clone(), reason) {
        crate::retire_selected_native_exit_source(source);
    }
}

// ---------------------------------------------------------------------------
// The fiber tier: a VM-owned coroutine stack represented by a pid
// ---------------------------------------------------------------------------

pub(super) fn contain_selected_fiber_terminal_incident(
    incident: dreamvm_messaging::SelectedNodeReplyPanic,
) {
    if let Err(replacement) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

/// Destination-scoped continuation for one selected fiber exit.
///
/// Body completion constructs this local recipe before
/// [`AckLatch::wait_startup_ready_fiber`]. The coroutine returns it to the
/// scheduler only after `Ready` wins the startup arbiter. If `Closing` wins,
/// the scheduler's contained pending-future retirement drops the recipe and
/// its exact source instead. Preparation therefore happens once, only after
/// return, while the scheduler holds the exact parked process and its complete
/// root inventory.
pub(super) struct SelectedFiberExitResumeRecipe {
    source: SelectedHostSendSource,
    identity_domain: dreamvm_term::VmIdentityDomain,
}

impl dreamvm_error::ResumeRecipe for SelectedFiberExitResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let Self {
            mut source,
            identity_domain,
        } = *self;
        let (owned, plan, mut incident) = match source.prepare_in(&identity_domain) {
            SelectedHostSendPreparation::Ready {
                owned,
                plan,
                retirement_incident,
            } => (owned, plan, retirement_incident),
            SelectedHostSendPreparation::Owned { message } => {
                // This exception consumer needs one owned input role. Sends
                // themselves forward the existing owner without this adapter.
                let mut message = Some(message);
                let prepared = (|| -> Result<_, ()> {
                    let mut owned = Vec::new();
                    owned.try_reserve_exact(1).map_err(|_| ())?;
                    let plan = dreamvm_term::PreparedTermBuildPlan::build(1, |builder, roots| {
                        let value =
                            builder.existing(roots.first().expect("one owned exception role"))?;
                        builder.select_result(value)
                    })
                    .map_err(|_| ())?;
                    owned.push(
                        message
                            .take()
                            .expect("successful planning consumes its owner"),
                    );
                    Ok((owned, plan))
                })();
                match prepared {
                    Ok((owned, plan)) => (owned, plan, false),
                    Err(()) => {
                        let owner = SelectedHostSendSource::from_owned(
                            message.take().expect("planning refusal retains its owner"),
                        );
                        let mut incident = false;
                        for source in [source, owner] {
                            if let Some(payload) = source.retire_with_incident() {
                                contain_selected_fiber_terminal_incident(payload);
                                incident = true;
                            }
                        }
                        return Err(dreamvm_error::ResumeFailure::new(
                            dreamvm_error::ResumeFailureKind::Build,
                            incident,
                        ));
                    }
                }
            }
            SelectedHostSendPreparation::Retry => {
                let incident = source.retire_with_incident().is_some_and(|payload| {
                    contain_selected_fiber_terminal_incident(payload);
                    true
                });
                return Err(dreamvm_error::ResumeFailure::new(
                    dreamvm_error::ResumeFailureKind::Build,
                    incident,
                ));
            }
            SelectedHostSendPreparation::Fatal { incident } => {
                let mut retirement_incident = incident.is_some();
                if let Some(payload) = incident {
                    contain_selected_fiber_terminal_incident(payload);
                }
                if let Some(payload) = source.retire_with_incident() {
                    contain_selected_fiber_terminal_incident(payload);
                    retirement_incident = true;
                }
                return Err(dreamvm_error::ResumeFailure::new(
                    dreamvm_error::ResumeFailureKind::Build,
                    retirement_incident,
                ));
            }
        };
        if let Some(payload) = source.retire_with_incident() {
            contain_selected_fiber_terminal_incident(payload);
            incident = true;
        }
        let settled = context.raise_owned_terms_build(dreamvm_error::Class::Exit, owned, plan);
        match settled {
            Ok(disposition) if !incident => Ok(disposition),
            Ok(_) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::Panicked,
                true,
            )),
            Err(failure) => Err(dreamvm_error::ResumeFailure::new(
                failure.kind(),
                incident || failure.retirement_incident(),
            )),
        }
    }
}

pub(super) fn selected_fiber_exit_completion(
    source: SelectedNativeExitSource,
    latch: &AckLatch,
) -> dreamvm_error::TrapCompletion {
    dreamvm_error::TrapCompletion::Resume(Box::new(SelectedFiberExitResumeRecipe {
        source: source.into_host_send_source(),
        identity_domain: latch
            .inner
            .runtime
            .get()
            .expect("a completing fiber retains its activated runtime")
            .resident_effects()
            .identity_domain()
            .clone(),
    }))
}

/// Build the [`ChildPlan`] for a fiber (`sync`) spawn.
///
/// The `FiberFuture` is built on the caller thread (wrapping the body's result
/// into the configured fiber terminal and firing the [`AckLatch`] at the right
/// moments), then moved into the `Send` factory. It is first polled and dropped
/// on the scheduler thread, where the pinned-future and `unsafe impl Send`
/// invariants hold. The init handshake mirrors the async tier exactly:
///
/// - the first receive verb fires `InitAck::Ready` (the body reached its
///   receive loop -- `on_init_ack`);
/// - a loop-less body's completion fires `Ready` (the wrapper's `Ok` arm);
/// - a pre-ack `Err` fires `InitFailed` (the wrapper's `Err` arm; idempotent,
///   so a post-ack `Err` is a no-op and reaches links/monitors via the exit);
/// - a pre-ack caught panic fires `InitFailed` before its terminal can resume.
///
/// Fails only if the coroutine stack allocation fails.
pub(crate) fn sync_spawn_factory(
    body: FiberBody,
    registration: Option<Atom>,
    link_to_parent: Option<ProcessLinkWitness>,
    trap_exit: bool,
    stack_bytes: usize,
    latch: AckLatch,
    pending_work_limits: PendingWorkLimits,
) -> Result<ChildPlan, SpawnError> {
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let plan = ChildPlan::new(
        opts,
        Box::new(move |admission, mut runtime_receiver| {
            let mut config = ChildConfig::new("fiber").trap_exit(trap_exit);
            if let Some(name) = registration {
                config = config.registered(name);
            }
            let runtime_latch = latch.clone();
            let gated_body: FiberBody = Box::new(move |fiber| {
                let runtime = runtime_receiver
                    .take_if_active()
                    .expect("a fiber body runs only after exact activation");
                runtime_latch.bind_runtime(runtime);
                body(fiber)
            });
            let fiber = prepare_fiber(gated_body, None, stack_bytes, latch)?;
            admission.seat_fiber(fiber, config)
        }),
    );
    Ok(match link_to_parent {
        Some(witness) => plan.linked_to_exact(witness),
        None => plan,
    })
}

pub(crate) fn prepare_fiber(
    body: FiberBody,
    registration: Option<&Atom>,
    stack_bytes: usize,
    latch: AckLatch,
) -> Result<FiberFuture, SpawnError> {
    if stack_bytes > isize::MAX as usize {
        return Err(SpawnError::FiberStackAllocation {
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "fiber stack size exceeds the platform address range",
            ),
        });
    }
    let service = registration.map_or_else(
        || "fiber process".to_owned(),
        |name| name.as_str().to_owned(),
    );
    let ack_hook = latch.clone();
    let done_latch = latch;
    let build = FiberBuild {
        label: service,
        stack_bytes,
        on_init_ack: Some(Box::new(move || {
            let _ = ack_hook.fire(InitAck::Ready);
        })),
        // User body panics are caught below so their exact startup source can
        // pass through the same arbiter as an explicit `Err`.
        on_pre_ack_fault: None,
    };
    let fiber = FiberFuture::from_body(build, move |fib: &mut Fiber| {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| body(fib)));
        let completion = match outcome {
            Ok(Ok(())) => {
                let _ = done_latch.fire(InitAck::Ready);
                dreamvm_fiber::selected_normal_completion()
            }
            Ok(Err(source)) => match done_latch.fail_initialization(source) {
                Ok(()) => dreamvm_fiber::selected_normal_completion(),
                Err(source) => selected_fiber_exit_completion(source, &done_latch),
            },
            Err(payload) => {
                // Dropping a parked coroutine resumes it once with no channel
                // installed, to unwind its stack. That is cancellation, not a
                // panic: let it finish.
                if !dreamvm_fiber::channel::is_installed() {
                    std::panic::resume_unwind(payload);
                }
                let message = bounded_payload_string(payload);
                tracing::error!(
                    payload = %message,
                    "native fiber panicked; exiting {{rust_panic, Msg}}"
                );
                let source = SelectedNativeExitSource::rust_panic(&message);
                match done_latch.fail_initialization(source) {
                    Ok(()) => dreamvm_fiber::selected_normal_completion(),
                    Err(source) => selected_fiber_exit_completion(source, &done_latch),
                }
            }
        };
        // A false return happens only on the one destructor resume after exact
        // owner cleanup selected Closing. Its placeholder is never published.
        let _ = done_latch.wait_startup_ready_fiber(fib);
        completion
    })
    .map_err(|source| SpawnError::FiberStackAllocation { source })?;
    Ok(fiber)
}
