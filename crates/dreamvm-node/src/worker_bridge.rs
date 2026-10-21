//! Opt-in worker coordination for distribution activated after scheduler startup.

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use dreamvm_node_substrate::{HostOp, QuiescenceAck, QuiescenceWaitOutcome, ReplyScope};
use dreamvm_sched::{Scheduler, SchedulerId, SchedulerSet};

use crate::DistributionRuntime;
use crate::runtime::{
    DistributionWorkerCoordinatorLease, DistributionWorkerCoordinatorStopped,
    DistributionWorkerSender, DynamicDistributionWorkerRuntime, DynamicWorkerAccessError,
    DynamicWorkerPublishOutcome,
};

/// A checked, monotonically increasing distribution-worker transition generation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DistributionWorkerGeneration(NonZeroU64);

impl DistributionWorkerGeneration {
    /// Return the non-zero generation value.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone)]
struct WorkerCapability {
    coordinator: DistributionWorkerSender,
    coordinator_notify: Arc<tokio::sync::Notify>,
    node_name: erly_symbols::NodeName,
}

impl WorkerCapability {
    fn runtime(&self) -> DynamicDistributionWorkerRuntime {
        DynamicDistributionWorkerRuntime {
            coordinator: self.coordinator.clone(),
            coordinator_notify: Arc::clone(&self.coordinator_notify),
            node_name: self.node_name.clone(),
            identity_installed: false,
            retained: None,
        }
    }
}

pub(crate) struct CoordinatorDistOutboxPublisher {
    pub(crate) coordinator: DistributionWorkerSender,
    pub(crate) coordinator_notify: Option<Arc<tokio::sync::Notify>>,
}

impl dreamvm_sched::DistOutboxPublisher for CoordinatorDistOutboxPublisher {
    fn publish_dist_outbox(&mut self, state: &mut dreamvm_process::ProcessState) -> bool {
        let Ok(coordinator) = self.coordinator.coordinator() else {
            return false;
        };
        let claim = state.take_dist_outbox();
        if claim.is_empty() {
            return true;
        }
        let detached = claim.map_payloads(
            crate::driver::detach_owned_dist_send,
            crate::driver::detach_dist_spawn_link,
        );
        match coordinator.try_send(crate::driver::WorkerDistOp::Outbox(detached)) {
            Ok(()) => {
                if let Some(notify) = &self.coordinator_notify {
                    notify.notify_one();
                }
                true
            }
            Err(_) => false,
        }
    }
}

#[derive(Clone)]
struct ActiveCapability {
    worker: WorkerCapability,
    // The bridge, not any worker, keeps the primary-side receiver alive for
    // the complete active generation and its final quiescence publication.
    _coordinator: DistributionWorkerCoordinatorLease,
    fence: PrimaryFenceCapability,
}

#[derive(Clone)]
struct PrimaryFenceCapability {
    ingress: dreamvm_node_substrate::SelectedBoundedHostOpSender,
    notify: Arc<tokio::sync::Notify>,
}

#[derive(Clone)]
struct EndpointControl {
    index: usize,
    commands: mpsc::Sender<WorkerCommand>,
    notify: Arc<tokio::sync::Notify>,
}

enum WorkerCommand {
    Activate {
        generation: DistributionWorkerGeneration,
        capability: WorkerCapability,
        ack: mpsc::SyncSender<EndpointAck>,
    },
    Quiesce {
        generation: DistributionWorkerGeneration,
        ack: mpsc::SyncSender<EndpointAck>,
    },
    ResetIncarnation {
        generation: DistributionWorkerGeneration,
        ack: mpsc::SyncSender<EndpointAck>,
    },
}

impl WorkerCommand {
    fn generation(&self) -> DistributionWorkerGeneration {
        match self {
            Self::Activate { generation, .. }
            | Self::Quiesce { generation, .. }
            | Self::ResetIncarnation { generation, .. } => *generation,
        }
    }

    fn acknowledge(self, index: usize, disposition: EndpointDisposition) {
        let generation = self.generation();
        let ack = match self {
            Self::Activate { ack, .. }
            | Self::Quiesce { ack, .. }
            | Self::ResetIncarnation { ack, .. } => ack,
        };
        let _ = ack.send(EndpointAck {
            index,
            generation,
            disposition,
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EndpointDisposition {
    Applied,
    Stale,
    CoordinatorStopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EndpointAck {
    index: usize,
    generation: DistributionWorkerGeneration,
    disposition: EndpointDisposition,
}

struct BridgeState {
    next_generation: u64,
    transition_in_flight: bool,
    active: Option<ActiveCapability>,
}

/// The coordinator for optional distribution worker endpoints in one scheduler set.
///
/// This is an internal assembly seam for a VM which may acquire distribution
/// after its scheduler workers have started. It carries no node or peer owner:
/// [`DistributionRuntime`] remains the sole `DreamNode` and connection owner.
/// Every scheduler already shares the VM's `VmIdentityDomain`; the bridge only
/// installs the existing worker-operation capability and confirms that the
/// endpoint observed the activation generation.
///
/// Transitions run on an owned coordinator thread. Dropping the returned
/// [`DistributionWorkerTransition`] therefore abandons only the caller's wait;
/// it cannot cancel an in-flight activation, quiescence, or rollback.
#[doc(hidden)]
#[derive(Clone)]
pub struct DistributionWorkerBridge {
    endpoints: Arc<Vec<EndpointControl>>,
    vm_scope: ReplyScope,
    primary_scheduler: SchedulerId,
    transition_timeout: Duration,
    state: Arc<Mutex<BridgeState>>,
}

impl DistributionWorkerBridge {
    /// Create one endpoint for every non-primary scheduler in `set`.
    ///
    /// Accepting the assembly-time [`SchedulerSet`] rather than an arbitrary
    /// scheduler slice ensures the fence routes, endpoint wakes, scheduler IDs,
    /// and VM identity all came from one wiring factory. Construction installs
    /// no scheduler hook. A runtime composition must explicitly drive each
    /// returned endpoint at scheduler boundaries.
    #[must_use]
    pub fn new(
        set: &SchedulerSet,
        transition_timeout: Duration,
    ) -> (Self, Vec<DistributionWorkerEndpoint>) {
        let primary = set.primary();
        let vm_scope = primary.dynamic_distribution_vm_scope();
        let worker_count = set.len().saturating_sub(1);
        let mut controls = Vec::with_capacity(worker_count);
        let mut endpoints = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let (commands, receiver) = mpsc::channel();
            controls.push(EndpointControl {
                index,
                commands,
                notify: set.notify(index + 1),
            });
            endpoints.push(DistributionWorkerEndpoint {
                index,
                scheduler_id: SchedulerId((index + 2) as u32),
                vm_scope: vm_scope.clone(),
                commands: receiver,
                last_generation: 0,
                active: None,
                delayed_ack: None,
            });
        }
        (
            Self {
                endpoints: Arc::new(controls),
                vm_scope,
                primary_scheduler: primary.scheduler_id(),
                transition_timeout,
                state: Arc::new(Mutex::new(BridgeState {
                    next_generation: 0,
                    transition_in_flight: false,
                    active: None,
                })),
            },
            endpoints,
        )
    }

    /// Install `runtime`'s worker capability on every endpoint.
    ///
    /// The returned transition completes only after every live endpoint has
    /// observed the shared identity generation and installed that capability.
    /// A closed or partial transition is rolled back through a newer
    /// quiescence generation before the failure is reported.
    ///
    /// # Errors
    ///
    /// Returns [`DistributionWorkerTransitionError::ForeignPrimary`] if
    /// `primary` is not this bridge's scheduler-set primary or belongs to a
    /// different VM. Returns [`DistributionWorkerTransitionError::UnboundRuntime`]
    /// or [`DistributionWorkerTransitionError::ForeignRuntime`] when `runtime`
    /// has no dynamic worker binding for this bridge, or is bound to a
    /// different scheduler-set primary. Returns
    /// [`DistributionWorkerTransitionError::AlreadyActive`] if a worker
    /// capability is already installed, [`DistributionWorkerTransitionError::TransitionInFlight`]
    /// if another transition is running, and
    /// [`DistributionWorkerTransitionError::GenerationExhausted`] if the
    /// transition-generation counter has wrapped. These are setup failures
    /// reported synchronously; per-endpoint failures during the transition
    /// itself surface later from [`DistributionWorkerTransition::wait`].
    ///
    /// # Panics
    ///
    /// Panics if the bridge's internal state mutex is poisoned: a previous
    /// holder of the lock (elsewhere in this module) panicked while holding
    /// it. Not reachable through ordinary use of this API.
    pub fn activate(
        &self,
        runtime: &DistributionRuntime,
        primary: &Scheduler,
    ) -> Result<DistributionWorkerTransition, DistributionWorkerTransitionError> {
        let primary_scope = primary.dynamic_distribution_vm_scope();
        if primary.scheduler_id() != self.primary_scheduler
            || !self.vm_scope.same_vm(&primary_scope)
        {
            return Err(DistributionWorkerTransitionError::ForeignPrimary);
        }
        let (coordinator, capability_runtime) = runtime
            .dynamic_worker_runtime(
                &self.vm_scope,
                self.primary_scheduler,
                primary.scheduler_inbox_notify(),
            )
            .map_err(|error| match error {
                DynamicWorkerAccessError::Unbound => {
                    DistributionWorkerTransitionError::UnboundRuntime
                }
                DynamicWorkerAccessError::ForeignRuntime => {
                    DistributionWorkerTransitionError::ForeignRuntime
                }
            })?;
        let generations = self.begin_transition(false)?;
        let capability = ActiveCapability {
            _coordinator: coordinator,
            worker: WorkerCapability {
                coordinator: capability_runtime.coordinator,
                coordinator_notify: capability_runtime.coordinator_notify,
                node_name: capability_runtime.node_name,
            },
            // This is the same FIFO used by the public `Node` handle in
            // `SchedulerRuntime`, so a later fence cannot overtake work
            // already accepted through that boundary. Acquiring it here, after
            // all dormant validation and transition reservation, keeps bridge
            // construction from activating external ingress.
            fence: PrimaryFenceCapability {
                ingress: primary.host_op_bounded_sender(),
                notify: primary.scheduler_inbox_notify(),
            },
        };
        let bridge = self.clone();
        Ok(DistributionWorkerTransition::spawn(move || {
            let outcome = bridge.run_activate(generations, capability.clone());
            let mut state = bridge.state.lock().expect("worker bridge state poisoned");
            match &outcome {
                Ok(_) => state.active = Some(capability),
                Err(DistributionWorkerTransitionError::RollbackFailed { .. }) => {
                    // A worker may still retain capability. Keep the receiver
                    // lease and require an explicit quiescence attempt rather
                    // than pretending the bridge is safely inactive.
                    state.active = Some(capability);
                }
                Err(_) => state.active = None,
            }
            state.transition_in_flight = false;
            outcome
        }))
    }

    /// Reach applied VM-wide quiescence, publish final worker operations, and
    /// remove every endpoint capability.
    ///
    /// Endpoint acknowledgements are sent only after their final operation
    /// batch has entered the primary FIFO. The caller which owns
    /// [`DistributionRuntime`] must drain that FIFO after this transition
    /// succeeds and before releasing peers or visible identity.
    ///
    /// # Errors
    ///
    /// Returns [`DistributionWorkerTransitionError::NotActive`] if no worker
    /// capability is currently active, [`DistributionWorkerTransitionError::TransitionInFlight`]
    /// if another transition is running, and
    /// [`DistributionWorkerTransitionError::GenerationExhausted`] if the
    /// transition-generation counter has wrapped. As with [`Self::activate`],
    /// these are setup failures; per-endpoint failures surface later from
    /// [`DistributionWorkerTransition::wait`].
    ///
    /// # Panics
    ///
    /// Panics if the bridge's internal state mutex is poisoned (see
    /// [`Self::activate`]). The second `expect`, recovering the active
    /// capability, cannot fail in practice: [`Self::begin_transition`]
    /// already confirmed `active` is `Some` under the same lock, and no other
    /// transition can run concurrently to clear it while
    /// `transition_in_flight` stays set.
    pub fn quiesce(
        &self,
    ) -> Result<DistributionWorkerTransition, DistributionWorkerTransitionError> {
        let generations = self.begin_transition(true)?;
        let capability = self
            .state
            .lock()
            .expect("worker bridge state poisoned")
            .active
            .clone()
            .expect("begin_transition checked active capability");
        let bridge = self.clone();
        Ok(DistributionWorkerTransition::spawn(move || {
            let outcome = bridge.run_quiesce(generations, capability.clone());
            let mut state = bridge.state.lock().expect("worker bridge state poisoned");
            match &outcome {
                Ok(_) => state.active = None,
                Err(_) => state.active = Some(capability),
            }
            state.transition_in_flight = false;
            outcome
        }))
    }

    /// Settle old-incarnation scheduler effects and clear every worker alias.
    ///
    /// This transition is valid only after successful quiescence removed the
    /// active worker capability. It keeps command ordering generation-tagged
    /// and leaves the bridge inactive so the same scheduler set may activate a
    /// later distribution incarnation.
    ///
    /// # Errors
    ///
    /// Returns [`DistributionWorkerTransitionError::AlreadyActive`] if a
    /// worker capability is still installed (reset is only valid after
    /// [`Self::quiesce`] removed it), [`DistributionWorkerTransitionError::TransitionInFlight`]
    /// if another transition is running, and
    /// [`DistributionWorkerTransitionError::GenerationExhausted`] if the
    /// transition-generation counter has wrapped.
    ///
    /// # Panics
    ///
    /// Panics if the bridge's internal state mutex is poisoned (see
    /// [`Self::activate`]).
    pub fn reset_incarnation(
        &self,
    ) -> Result<DistributionWorkerTransition, DistributionWorkerTransitionError> {
        let generations = self.begin_transition(false)?;
        let bridge = self.clone();
        Ok(DistributionWorkerTransition::spawn(move || {
            let outcome = bridge
                .apply_reset_incarnation(generations.transition)
                .map(|()| {
                    DistributionWorkerTransitionOutcome::IncarnationReset(generations.transition)
                });
            let mut state = bridge.state.lock().expect("worker bridge state poisoned");
            state.transition_in_flight = false;
            outcome
        }))
    }

    fn begin_transition(
        &self,
        require_active: bool,
    ) -> Result<TransitionGenerations, DistributionWorkerTransitionError> {
        let mut state = self.state.lock().expect("worker bridge state poisoned");
        if state.transition_in_flight {
            return Err(DistributionWorkerTransitionError::TransitionInFlight);
        }
        if require_active && state.active.is_none() {
            return Err(DistributionWorkerTransitionError::NotActive);
        }
        if !require_active && state.active.is_some() {
            return Err(DistributionWorkerTransitionError::AlreadyActive);
        }
        let generations = reserve_generations(&mut state)?;
        state.transition_in_flight = true;
        Ok(generations)
    }

    fn run_activate(
        &self,
        generations: TransitionGenerations,
        capability: ActiveCapability,
    ) -> Result<DistributionWorkerTransitionOutcome, DistributionWorkerTransitionError> {
        let result = self.apply_activate(generations.transition, capability.worker.clone(), false);
        if let Err(error) = result {
            if matches!(
                error,
                DistributionWorkerTransitionError::EndpointClosed { partial: false, .. }
            ) {
                return Err(error);
            }
            self.apply_fence(&capability.fence).map_err(|rollback| {
                DistributionWorkerTransitionError::RollbackFailed {
                    transition: Box::new(error.clone()),
                    rollback: Box::new(rollback),
                }
            })?;
            self.apply_quiesce(generations.rollback, true)
                .map_err(
                    |rollback| DistributionWorkerTransitionError::RollbackFailed {
                        transition: Box::new(error.clone()),
                        rollback: Box::new(rollback),
                    },
                )?;
            return Err(error);
        }
        Ok(DistributionWorkerTransitionOutcome::Activated(
            generations.transition,
        ))
    }

    fn run_quiesce(
        &self,
        generations: TransitionGenerations,
        capability: ActiveCapability,
    ) -> Result<DistributionWorkerTransitionOutcome, DistributionWorkerTransitionError> {
        self.apply_fence(&capability.fence)?;
        if let Err(error) = self.apply_quiesce(generations.transition, false) {
            self.apply_activate(generations.rollback, capability.worker, true)
                .map_err(
                    |rollback| DistributionWorkerTransitionError::RollbackFailed {
                        transition: Box::new(error.clone()),
                        rollback: Box::new(rollback),
                    },
                )?;
            return Err(error);
        }
        Ok(DistributionWorkerTransitionOutcome::Quiesced(
            generations.transition,
        ))
    }

    fn apply_fence(
        &self,
        capability: &PrimaryFenceCapability,
    ) -> Result<(), DistributionWorkerTransitionError> {
        let ack = QuiescenceAck::new();
        capability
            .ingress
            .try_send(HostOp::QuiescenceFence { ack: ack.clone() })
            .map_err(|error| {
                if error.is_full() {
                    DistributionWorkerTransitionError::PrimaryIngressFull
                } else {
                    DistributionWorkerTransitionError::PrimaryClosed
                }
            })?;
        capability.notify.notify_one();
        match ack.wait_timeout(self.transition_timeout) {
            QuiescenceWaitOutcome::Applied => Ok(()),
            QuiescenceWaitOutcome::ParticipantDropped => {
                Err(DistributionWorkerTransitionError::FenceFailed)
            }
            QuiescenceWaitOutcome::TimedOut => Err(DistributionWorkerTransitionError::FenceTimeout),
        }
    }

    fn apply_activate(
        &self,
        generation: DistributionWorkerGeneration,
        capability: WorkerCapability,
        tolerate_closed: bool,
    ) -> Result<(), DistributionWorkerTransitionError> {
        self.apply_command(
            generation,
            |ack| WorkerCommand::Activate {
                generation,
                capability: capability.clone(),
                ack,
            },
            tolerate_closed,
        )
    }

    fn apply_quiesce(
        &self,
        generation: DistributionWorkerGeneration,
        tolerate_closed: bool,
    ) -> Result<(), DistributionWorkerTransitionError> {
        self.apply_command(
            generation,
            |ack| WorkerCommand::Quiesce { generation, ack },
            tolerate_closed,
        )
    }

    fn apply_reset_incarnation(
        &self,
        generation: DistributionWorkerGeneration,
    ) -> Result<(), DistributionWorkerTransitionError> {
        self.apply_command(
            generation,
            |ack| WorkerCommand::ResetIncarnation { generation, ack },
            false,
        )
    }

    fn apply_command(
        &self,
        generation: DistributionWorkerGeneration,
        command: impl Fn(mpsc::SyncSender<EndpointAck>) -> WorkerCommand,
        tolerate_closed: bool,
    ) -> Result<(), DistributionWorkerTransitionError> {
        if self.endpoints.is_empty() {
            return Ok(());
        }
        let (ack_tx, ack_rx) = mpsc::sync_channel(self.endpoints.len());
        let mut sent = 0usize;
        let mut first_closed = None;
        for endpoint in self.endpoints.iter() {
            if endpoint.commands.send(command(ack_tx.clone())).is_ok() {
                sent += 1;
                endpoint.notify.notify_one();
            } else if first_closed.is_none() {
                first_closed = Some(endpoint.index);
            }
        }
        drop(ack_tx);

        let deadline = Instant::now()
            .checked_add(self.transition_timeout)
            .unwrap_or_else(Instant::now);
        let mut arrived = vec![false; self.endpoints.len()];
        for _ in 0..sent {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let ack = ack_rx
                .recv_timeout(remaining)
                .map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => {
                        DistributionWorkerTransitionError::EndpointTimeout
                    }
                    mpsc::RecvTimeoutError::Disconnected => {
                        DistributionWorkerTransitionError::EndpointAckClosed
                    }
                })?;
            if ack.generation != generation
                || ack.index >= arrived.len()
                || std::mem::replace(&mut arrived[ack.index], true)
            {
                return Err(DistributionWorkerTransitionError::InvalidAck);
            }
            match ack.disposition {
                EndpointDisposition::Applied => {}
                EndpointDisposition::Stale => {
                    return Err(DistributionWorkerTransitionError::StaleAck {
                        endpoint: ack.index,
                        generation: ack.generation,
                    });
                }
                EndpointDisposition::CoordinatorStopped => {
                    return Err(
                        DistributionWorkerTransitionError::WorkerCoordinatorStopped {
                            endpoint: ack.index,
                        },
                    );
                }
            }
        }
        if let Some(endpoint) = first_closed.filter(|_| !tolerate_closed) {
            return Err(DistributionWorkerTransitionError::EndpointClosed {
                endpoint,
                partial: sent != 0,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct TransitionGenerations {
    transition: DistributionWorkerGeneration,
    rollback: DistributionWorkerGeneration,
}

fn reserve_generations(
    state: &mut BridgeState,
) -> Result<TransitionGenerations, DistributionWorkerTransitionError> {
    let transition = state
        .next_generation
        .checked_add(1)
        .and_then(NonZeroU64::new)
        .ok_or(DistributionWorkerTransitionError::GenerationExhausted)?;
    let rollback = transition
        .get()
        .checked_add(1)
        .and_then(NonZeroU64::new)
        .ok_or(DistributionWorkerTransitionError::GenerationExhausted)?;
    state.next_generation = rollback.get();
    Ok(TransitionGenerations {
        transition: DistributionWorkerGeneration(transition),
        rollback: DistributionWorkerGeneration(rollback),
    })
}

/// The scheduler-owned endpoint for one non-primary distribution worker.
///
/// Runtime compositions explicitly call [`Self::drive`] at a scheduler
/// boundary. An endpoint with no active capability drains only transition
/// commands and never owns a `DreamNode`, listener, peer, or visible-identity
/// lifecycle.
#[doc(hidden)]
pub struct DistributionWorkerEndpoint {
    index: usize,
    scheduler_id: SchedulerId,
    vm_scope: ReplyScope,
    commands: mpsc::Receiver<WorkerCommand>,
    last_generation: u64,
    active: Option<DynamicDistributionWorkerRuntime>,
    delayed_ack: Option<DelayedEndpointAck>,
}

struct DelayedEndpointAck {
    generation: DistributionWorkerGeneration,
    ack: mpsc::SyncSender<EndpointAck>,
    remove_capability: bool,
}

impl DistributionWorkerEndpoint {
    /// Whether this endpoint currently owns a live worker capability.
    ///
    /// Runtime owners use this after a quiescence command to avoid running an
    /// ordinary BEAM slot after the endpoint has published its final operation
    /// batch and removed the capability.
    #[doc(hidden)]
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Apply pending generation commands and publish current worker operations.
    ///
    /// # Errors
    ///
    /// Returns [`DistributionWorkerEndpointError::ForeignScheduler`] before
    /// consuming a command when `scheduler` is not this endpoint's factory
    /// assignment. Returns
    /// [`DistributionWorkerEndpointError::CoordinatorStopped`] without taking
    /// pending worker operations when the primary-side receiver lease is gone.
    ///
    /// # Panics
    ///
    /// Panics if a delayed acknowledgement is pending but this endpoint has
    /// no installed capability. [`Self::apply`] only ever records a delayed
    /// acknowledgement together with (or after) installing `self.active`, so
    /// this does not happen through ordinary drive calls.
    pub fn drive(
        &mut self,
        scheduler: &mut Scheduler,
    ) -> Result<DistributionWorkerEndpointDrive, DistributionWorkerEndpointError> {
        let vm_scope = scheduler.dynamic_distribution_vm_scope();
        if scheduler.scheduler_id() != self.scheduler_id || !self.vm_scope.same_vm(&vm_scope) {
            return Err(DistributionWorkerEndpointError::ForeignScheduler {
                expected: self.scheduler_id,
                actual: scheduler.scheduler_id(),
            });
        }
        if self.delayed_ack.is_some() {
            let publication = self
                .active
                .as_mut()
                .expect("a delayed transition retains its capability")
                .publish_ops(scheduler)
                .map_err(|DistributionWorkerCoordinatorStopped| {
                    DistributionWorkerEndpointError::CoordinatorStopped
                })?;
            if publication == DynamicWorkerPublishOutcome::Backpressured {
                return Ok(DistributionWorkerEndpointDrive::Backpressured);
            }
            let delayed = self.delayed_ack.take().expect("checked above");
            if delayed.remove_capability {
                self.active = None;
            }
            let _ = delayed.ack.send(EndpointAck {
                index: self.index,
                generation: delayed.generation,
                disposition: EndpointDisposition::Applied,
            });
        }
        while let Ok(command) = self.commands.try_recv() {
            if self.apply(command, scheduler)? == DistributionWorkerEndpointDrive::Backpressured {
                return Ok(DistributionWorkerEndpointDrive::Backpressured);
            }
        }
        if let Some(active) = self.active.as_mut() {
            return active
                .publish_ops(scheduler)
                .map_err(|DistributionWorkerCoordinatorStopped| {
                    DistributionWorkerEndpointError::CoordinatorStopped
                })
                .map(|outcome| match outcome {
                    DynamicWorkerPublishOutcome::Ready => DistributionWorkerEndpointDrive::Ready,
                    DynamicWorkerPublishOutcome::Backpressured => {
                        DistributionWorkerEndpointDrive::Backpressured
                    }
                });
        }
        Ok(DistributionWorkerEndpointDrive::Ready)
    }

    fn apply(
        &mut self,
        command: WorkerCommand,
        scheduler: &mut Scheduler,
    ) -> Result<DistributionWorkerEndpointDrive, DistributionWorkerEndpointError> {
        let generation = command.generation();
        if generation.get() <= self.last_generation {
            command.acknowledge(self.index, EndpointDisposition::Stale);
            return Ok(DistributionWorkerEndpointDrive::Ready);
        }

        let (result, delayed) = match &command {
            WorkerCommand::Activate {
                capability, ack, ..
            } => {
                scheduler.install_dist_outbox_publisher(Box::new(CoordinatorDistOutboxPublisher {
                    coordinator: capability.coordinator.clone(),
                    coordinator_notify: Some(Arc::clone(&capability.coordinator_notify)),
                }));
                let mut runtime = capability.runtime();
                // `publish_ops` confirms the endpoint observes the VM-shared
                // identity generation and installs its operation capability
                // before it considers any operation.
                match runtime.publish_ops(scheduler) {
                    Ok(DynamicWorkerPublishOutcome::Ready) => {
                        self.active = Some(runtime);
                        (Ok(()), None)
                    }
                    Ok(DynamicWorkerPublishOutcome::Backpressured) => {
                        self.active = Some(runtime);
                        (
                            Ok(()),
                            Some(DelayedEndpointAck {
                                generation,
                                ack: ack.clone(),
                                remove_capability: false,
                            }),
                        )
                    }
                    Err(DistributionWorkerCoordinatorStopped) => (
                        Err(DistributionWorkerEndpointError::CoordinatorStopped),
                        None,
                    ),
                }
            }
            WorkerCommand::Quiesce { ack, .. } => {
                let publication = if let Some(active) = self.active.as_mut() {
                    // The coordinator sends Quiesce only after an applied
                    // VM-wide HostOp fence. Publish the final scheduler-owned
                    // operations before removing capability or acknowledging.
                    active
                        .publish_ops(scheduler)
                        .map_err(|DistributionWorkerCoordinatorStopped| {
                            DistributionWorkerEndpointError::CoordinatorStopped
                        })
                } else {
                    Ok(DynamicWorkerPublishOutcome::Ready)
                };
                match publication {
                    Ok(DynamicWorkerPublishOutcome::Ready) => {
                        self.active = None;
                        (Ok(()), None)
                    }
                    Ok(DynamicWorkerPublishOutcome::Backpressured) => (
                        Ok(()),
                        Some(DelayedEndpointAck {
                            generation,
                            ack: ack.clone(),
                            remove_capability: true,
                        }),
                    ),
                    Err(error) => (Err(error), None),
                }
            }
            WorkerCommand::ResetIncarnation { .. } => {
                debug_assert!(
                    self.active.is_none(),
                    "incarnation reset follows successful worker quiescence"
                );
                scheduler.reset_distribution_incarnation();
                (Ok(()), None)
            }
        };
        self.last_generation = generation.get();
        if let Some(delayed) = delayed {
            self.delayed_ack = Some(delayed);
            return Ok(DistributionWorkerEndpointDrive::Backpressured);
        }
        command.acknowledge(
            self.index,
            if result.is_ok() {
                EndpointDisposition::Applied
            } else {
                EndpointDisposition::CoordinatorStopped
            },
        );
        result.map(|()| DistributionWorkerEndpointDrive::Ready)
    }
}

/// Whether an active endpoint published all work or retained one unsent batch.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DistributionWorkerEndpointDrive {
    /// The endpoint has no retained coordinator work.
    Ready,
    /// The bounded primary queue is full; the endpoint retained exactly one
    /// batch and its owner must not run ordinary work before retrying.
    Backpressured,
}

/// Why a worker endpoint rejected a scheduler-boundary drive.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DistributionWorkerEndpointError {
    /// The endpoint was driven by another scheduler ID or another VM.
    #[error("distribution worker endpoint belongs to scheduler {expected:?}, not {actual:?}")]
    ForeignScheduler {
        /// Scheduler ID assigned by the endpoint's factory-owned set.
        expected: SchedulerId,
        /// Scheduler ID presented to this drive call.
        actual: SchedulerId,
    },
    /// The primary-side worker-operation receiver no longer has an owner.
    #[error("distribution worker coordinator is no longer alive")]
    CoordinatorStopped,
}

/// Completion of one activation or quiescence transition.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DistributionWorkerTransitionOutcome {
    /// Every worker observed the generation and installed its capability.
    Activated(DistributionWorkerGeneration),
    /// Every worker published final operations and removed its capability.
    Quiesced(DistributionWorkerGeneration),
    /// Every worker settled old-incarnation distribution effects.
    IncarnationReset(DistributionWorkerGeneration),
}

/// A non-cancelling wait handle for a distribution-worker transition.
#[doc(hidden)]
pub struct DistributionWorkerTransition {
    result: mpsc::Receiver<
        Result<DistributionWorkerTransitionOutcome, DistributionWorkerTransitionError>,
    >,
}

impl DistributionWorkerTransition {
    fn spawn(
        transition: impl FnOnce() -> Result<
            DistributionWorkerTransitionOutcome,
            DistributionWorkerTransitionError,
        > + Send
        + 'static,
    ) -> Self {
        let (result_tx, result) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("dreamvm-dist-worker-transition".into())
            .spawn(move || {
                let _ = result_tx.send(transition());
            })
            .expect("distribution transition coordinator thread must spawn");
        Self { result }
    }

    /// Wait until the transition, including any required rollback, finishes.
    ///
    /// # Errors
    ///
    /// Returns whatever `Err` the transition produced: any
    /// [`DistributionWorkerTransitionError`] variant raised while running
    /// activate, quiesce, or reset-incarnation (a fence, endpoint, or
    /// rollback failure), or [`DistributionWorkerTransitionError::CoordinatorStopped`]
    /// if the transition thread ended without sending a result (for example,
    /// it panicked).
    pub fn wait(
        self,
    ) -> Result<DistributionWorkerTransitionOutcome, DistributionWorkerTransitionError> {
        self.result
            .recv()
            .unwrap_or(Err(DistributionWorkerTransitionError::CoordinatorStopped))
    }

    /// Probe completion without cancelling or blocking the transition.
    pub fn try_wait(
        &self,
    ) -> Option<Result<DistributionWorkerTransitionOutcome, DistributionWorkerTransitionError>>
    {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(DistributionWorkerTransitionError::CoordinatorStopped))
            }
        }
    }
}

/// Why a VM-wide distribution-worker transition did not complete.
#[doc(hidden)]
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DistributionWorkerTransitionError {
    /// The runtime has not opted into this bridge's dynamic worker lane.
    #[error("distribution runtime has no dynamic worker binding")]
    UnboundRuntime,
    /// The runtime is bound to another scheduler set or primary.
    #[error("distribution runtime belongs to another scheduler-set primary")]
    ForeignRuntime,
    /// Activation did not receive the scheduler-set primary used at bridge
    /// construction.
    #[error("distribution-worker activation requires its scheduler-set primary")]
    ForeignPrimary,
    /// Another activate or quiesce transition still owns the bridge.
    #[error("a distribution-worker transition is already in flight")]
    TransitionInFlight,
    /// Activation was requested while a capability was already active.
    #[error("distribution-worker capability is already active")]
    AlreadyActive,
    /// Quiescence was requested before activation completed.
    #[error("distribution-worker capability is not active")]
    NotActive,
    /// The transition and its rollback generation cannot both be reserved.
    #[error("distribution-worker transition generations exhausted")]
    GenerationExhausted,
    /// The primary scheduler no longer accepts the VM-wide fence.
    #[error("primary scheduler closed before distribution-worker quiescence")]
    PrimaryClosed,
    /// The bounded primary ingress had no immediate capacity for the fence.
    #[error("primary scheduler ingress is full before distribution-worker quiescence")]
    PrimaryIngressFull,
    /// A participating scheduler stopped before applied VM-wide quiescence.
    #[error("VM-wide quiescence fence failed")]
    FenceFailed,
    /// Live schedulers did not finish the VM-wide fence before the bound.
    #[error("VM-wide quiescence fence timed out")]
    FenceTimeout,
    /// One endpoint dropped its command receiver.
    #[error("distribution-worker endpoint {endpoint} is closed")]
    EndpointClosed {
        /// Zero-based endpoint index among non-primary workers.
        endpoint: usize,
        /// Whether another endpoint may already have applied the command.
        partial: bool,
    },
    /// A live endpoint did not acknowledge before the transition bound.
    #[error("distribution-worker endpoint acknowledgement timed out")]
    EndpointTimeout,
    /// Every remaining endpoint acknowledgement sender closed.
    #[error("distribution-worker endpoint acknowledgement channel closed")]
    EndpointAckClosed,
    /// An endpoint produced a duplicate, unknown, or wrong-generation ack.
    #[error("distribution-worker endpoint returned an invalid acknowledgement")]
    InvalidAck,
    /// An endpoint rejected a command older than its applied generation.
    #[error("distribution-worker endpoint {endpoint} rejected stale generation {generation:?}")]
    StaleAck {
        /// Zero-based endpoint index among non-primary workers.
        endpoint: usize,
        /// Generation the endpoint rejected.
        generation: DistributionWorkerGeneration,
    },
    /// A worker could not retain the primary-side operation receiver.
    #[error("distribution worker endpoint {endpoint} lost its coordinator")]
    WorkerCoordinatorStopped {
        /// Zero-based endpoint index among non-primary workers.
        endpoint: usize,
    },
    /// The transition failed and its compensating transition also failed.
    #[error("distribution-worker transition failed ({transition}); rollback failed ({rollback})")]
    RollbackFailed {
        /// Original transition failure.
        transition: Box<Self>,
        /// Compensating transition failure.
        rollback: Box<Self>,
    },
    /// The owned transition coordinator ended without publishing a result.
    #[error("distribution-worker transition coordinator stopped")]
    CoordinatorStopped,
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::PendingDistRelationshipNoproc;
    use dreamvm_sched::{Scheduler, SchedulerSet};
    use erly_symbols::{Atom, NodeName};

    use super::*;
    use crate::driver::WorkerDistOp;
    use crate::{DistributionRuntime, DreamNode};

    fn scheduler() -> Scheduler {
        Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
            .expect("qualified test VM clock")
    }

    /// The monitor reference of a worker claim holding exactly one monitor noproc.
    fn monitor_noproc_ref(op: WorkerDistOp) -> dreamvm_term::Ref {
        let WorkerDistOp::Outbox(mut claim) = op;
        let Some(dreamvm_process::DistSignal::RelationshipNoproc(
            PendingDistRelationshipNoproc::Monitor { ref_, .. },
        )) = claim.next_signal()
        else {
            panic!("expected one monitor-noproc entry");
        };
        assert!(claim.is_empty(), "expected a single-signal batch");
        ref_
    }

    fn test_pid(scheduler: &Scheduler, node: &str, id: u32, creation: u32) -> dreamvm_term::Pid {
        scheduler
            .vm_identity_domain()
            .classify_pid(
                erly_symbols::Pid::new(node.parse().unwrap(), id, 0, creation),
                None,
            )
            .expect("valid worker-bridge test pid")
    }

    fn test_ref(scheduler: &Scheduler, node: &str, creation: u32, id: u32) -> dreamvm_term::Ref {
        scheduler
            .vm_identity_domain()
            .classify_ref(
                erly_symbols::Ref::new(node.parse().unwrap(), creation, &[id]).unwrap(),
                None,
            )
            .expect("valid worker-bridge test reference")
    }

    fn runtime(primary: &Scheduler) -> DistributionRuntime {
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("dynamic@host").unwrap(),
            "cookie",
            primary.arc_atom_table(),
            std::net::SocketAddr::from(([127, 0, 0, 1], 4369)),
            primary.vm_identity_domain().clone(),
            primary.port_id_generator(),
        )
        .unwrap();
        node.activate_identity_without_listener()
            .expect("fixture models an identity finalized by transport");
        DistributionRuntime::new(node, None)
    }

    fn two_scheduler_bridge() -> (
        Scheduler,
        Scheduler,
        DistributionWorkerBridge,
        DistributionWorkerEndpoint,
        DistributionRuntime,
    ) {
        let set = SchedulerSet::build(scheduler(), 2);
        let (bridge, mut endpoints) = DistributionWorkerBridge::new(&set, Duration::from_secs(1));
        let mut schedulers = set.into_schedulers();
        let primary = schedulers.remove(0);
        let worker = schedulers.remove(0);
        let endpoint = endpoints.remove(0);
        let mut runtime = runtime(&primary);
        runtime.bind_dynamic_workers(&primary).unwrap();
        (primary, worker, bridge, endpoint, runtime)
    }

    fn drive_transition(
        primary: &mut Scheduler,
        worker: &mut Scheduler,
        endpoint: &mut DistributionWorkerEndpoint,
        transition: &DistributionWorkerTransition,
    ) -> Result<DistributionWorkerTransitionOutcome, DistributionWorkerTransitionError> {
        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            endpoint.drive(worker).unwrap();
            if let Some(result) = transition.try_wait() {
                return result;
            }
            std::thread::yield_now();
        }
        panic!("distribution worker transition did not settle deterministically");
    }

    fn generation(value: u64) -> DistributionWorkerGeneration {
        DistributionWorkerGeneration(NonZeroU64::new(value).unwrap())
    }

    #[test]
    fn quiesced_endpoint_resets_alias_and_can_activate_again() {
        let (mut primary, mut worker, bridge, mut endpoint, runtime) = two_scheduler_bridge();

        let activation = bridge.activate(&runtime, &primary).unwrap();
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &activation),
            Ok(DistributionWorkerTransitionOutcome::Activated(_))
        ));
        assert_eq!(
            worker.vm_identity_domain().wire_identity().node().as_str(),
            "dynamic@host"
        );

        let quiescence = bridge.quiesce().unwrap();
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &quiescence),
            Ok(DistributionWorkerTransitionOutcome::Quiesced(_))
        ));
        let reset = bridge.reset_incarnation().unwrap();
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &reset),
            Ok(DistributionWorkerTransitionOutcome::IncarnationReset(_))
        ));
        assert_eq!(
            worker.vm_identity_domain().wire_identity().node().as_str(),
            "dynamic@host",
            "the endpoint reset drains scheduler state but cannot consume the runtime's identity authority"
        );

        let second_activation = bridge.activate(&runtime, &primary).unwrap();
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &second_activation),
            Ok(DistributionWorkerTransitionOutcome::Activated(_))
        ));
    }

    #[test]
    fn full_fifo_delays_activation_ack_until_retained_batch_is_admitted() {
        let (primary, worker, bridge, mut endpoint, runtime) = two_scheduler_bridge();
        let local = test_pid(&worker, "dynamic@host", 18, 0);
        let watcher = test_pid(&worker, "peer@host", 6, 1);
        let expected = (0..65)
            .map(|value| test_ref(&worker, "peer@host", 1, value))
            .collect::<Vec<_>>();

        let mut worker = worker;
        for ref_ in &expected[..64] {
            worker.test_with_resident_ops(|residents| {
                residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                    local: local.clone(),
                    watcher: watcher.clone(),
                    ref_: ref_.clone(),
                })
            });
            assert!(
                runtime
                    .try_enqueue_worker_op_for_test(WorkerDistOp::Outbox(
                        crate::driver::claim_detached_outbox(&mut worker)
                    ))
                    .is_ok(),
                "the first 64 batches fill the bounded FIFO exactly"
            );
        }
        worker.test_with_resident_ops(|residents| {
            residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                local,
                watcher,
                ref_: expected[64].clone(),
            });
        });

        let transition = bridge.activate(&runtime, &primary).unwrap();
        let mut backpressured = false;
        for _ in 0..10_000 {
            if endpoint.drive(&mut worker).unwrap()
                == DistributionWorkerEndpointDrive::Backpressured
            {
                backpressured = true;
                break;
            }
            assert!(
                transition.try_wait().is_none(),
                "a full FIFO must not acknowledge activation"
            );
            std::thread::yield_now();
        }
        assert!(
            backpressured,
            "the activation command must retain its first worker batch"
        );
        assert!(endpoint.is_active());
        assert!(
            transition.try_wait().is_none(),
            "activation cannot acknowledge while its first batch is retained"
        );

        let mut observed = Vec::new();
        while let Some(op) = runtime.try_take_worker_op_for_test() {
            observed.push(monitor_noproc_ref(op));
        }
        assert_eq!(
            endpoint.drive(&mut worker).unwrap(),
            DistributionWorkerEndpointDrive::Ready,
            "capacity must admit the retained activation batch"
        );
        let op = runtime
            .try_take_worker_op_for_test()
            .expect("retry publishes the retained batch");
        observed.push(monitor_noproc_ref(op));

        assert_eq!(
            observed, expected,
            "activation publication stays FIFO exact"
        );
        assert!(matches!(
            transition.wait(),
            Ok(DistributionWorkerTransitionOutcome::Activated(_))
        ));
        assert_eq!(
            worker.vm_identity_domain().wire_identity().atom(),
            &Atom::known("dynamic@host")
        );
    }

    #[tokio::test]
    async fn s2_activation_bounds_fifo_and_retains_one_unsent_batch() {
        let (mut primary, mut worker, bridge, mut endpoint, mut runtime) = two_scheduler_bridge();
        assert!(
            !primary.dynamic_distribution_external_ingress_is_active(),
            "bridge construction and runtime binding must keep host ingress dormant"
        );
        let transition = bridge.activate(&runtime, &primary).unwrap();
        assert!(
            primary.dynamic_distribution_external_ingress_is_active(),
            "activation acquires the bounded primary fence sender"
        );
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &transition),
            Ok(DistributionWorkerTransitionOutcome::Activated(_))
        ));
        assert_eq!(
            worker.vm_identity_domain().wire_identity().atom(),
            &Atom::known("dynamic@host")
        );
        let expected_node = NodeName::parse("dynamic@host").unwrap();
        assert_eq!(primary.eval_handle().live_node(), expected_node);
        assert_eq!(worker.eval_handle().live_node(), expected_node);

        let local = test_pid(&worker, "dynamic@host", 19, 0);
        let watcher = test_pid(&worker, "peer@host", 7, 1);
        let expected = (0..129)
            .map(|value| test_ref(&worker, "peer@host", 1, value))
            .collect::<Vec<_>>();
        for ref_ in &expected[..65] {
            worker.test_with_resident_ops(|residents| {
                residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                    local: local.clone(),
                    watcher: watcher.clone(),
                    ref_: ref_.clone(),
                });
            });
            let outcome = endpoint.drive(&mut worker).unwrap();
            assert_eq!(
                outcome,
                if ref_ == &expected[64] {
                    DistributionWorkerEndpointDrive::Backpressured
                } else {
                    DistributionWorkerEndpointDrive::Ready
                }
            );
        }
        assert_eq!(runtime.dynamic_worker_queue_high_water_for_test(), 64);

        let mut observed = Vec::new();
        let mut drain_for_test = |runtime: &DistributionRuntime| {
            while let Some(op) = runtime.try_take_worker_op_for_test() {
                observed.push(monitor_noproc_ref(op));
            }
        };
        drain_for_test(&runtime);
        assert_eq!(
            endpoint.drive(&mut worker).unwrap(),
            DistributionWorkerEndpointDrive::Ready,
            "draining capacity must admit the one retained batch"
        );
        for ref_ in &expected[65..] {
            worker.test_with_resident_ops(|residents| {
                residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                    local: local.clone(),
                    watcher: watcher.clone(),
                    ref_: ref_.clone(),
                });
            });
            let _ = endpoint.drive(&mut worker).unwrap();
        }
        drain_for_test(&runtime);
        if endpoint.drive(&mut worker).unwrap() == DistributionWorkerEndpointDrive::Backpressured {
            panic!("the second capacity drain must admit its retained batch");
        }
        drain_for_test(&runtime);

        assert_eq!(observed, expected, "bounded publication must be FIFO exact");
        assert_eq!(runtime.dynamic_worker_queue_high_water_for_test(), 64);
        assert_eq!(runtime.drive_dynamic_worker_ops(&mut primary).await, Ok(0));
    }

    #[tokio::test]
    async fn s2_quiesce_publishes_final_ops_before_ack_and_primary_drain() {
        let (mut primary, mut worker, bridge, mut endpoint, mut runtime) = two_scheduler_bridge();
        let activate = bridge.activate(&runtime, &primary).unwrap();
        drive_transition(&mut primary, &mut worker, &mut endpoint, &activate).unwrap();

        let quiesce = bridge.quiesce().unwrap();
        let mut command = None;
        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            match endpoint.commands.try_recv() {
                Ok(next) => {
                    command = Some(next);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => std::thread::yield_now(),
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("quiescence command channel closed")
                }
            }
        }
        let command = command.expect("quiescence command did not arrive");

        let local = test_pid(&worker, "dynamic@host", 20, 0);
        let watcher = test_pid(&worker, "peer@host", 8, 1);
        let ref_ = test_ref(&worker, "peer@host", 1, 73);
        worker.test_with_resident_ops(|residents| {
            residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                local,
                watcher,
                ref_,
            });
        });
        endpoint.apply(command, &mut worker).unwrap();
        assert!(matches!(
            quiesce.wait(),
            Ok(DistributionWorkerTransitionOutcome::Quiesced(_))
        ));
        assert!(
            endpoint.active.is_none(),
            "worker capability is removed before the primary drain"
        );
        assert_eq!(runtime.drain_quiesced_worker_ops(&mut primary).await, Ok(1));
        assert!(runtime.try_take_worker_op_for_test().is_none());
    }

    #[tokio::test]
    async fn s2_quiesce_waits_for_capacity_before_final_ack() {
        let (mut primary, mut worker, bridge, mut endpoint, mut runtime) = two_scheduler_bridge();
        let activate = bridge.activate(&runtime, &primary).unwrap();
        drive_transition(&mut primary, &mut worker, &mut endpoint, &activate).unwrap();

        let local = test_pid(&worker, "dynamic@host", 20, 0);
        let watcher = test_pid(&worker, "peer@host", 8, 1);
        for value in 0..64 {
            let ref_ = test_ref(&worker, "peer@host", 1, value);
            worker.test_with_resident_ops(|residents| {
                residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                    local: local.clone(),
                    watcher: watcher.clone(),
                    ref_,
                });
            });
            assert_eq!(
                endpoint.drive(&mut worker).unwrap(),
                DistributionWorkerEndpointDrive::Ready
            );
        }
        assert_eq!(runtime.dynamic_worker_queue_high_water_for_test(), 64);

        let ref_ = test_ref(&worker, "peer@host", 1, 64);
        worker.test_with_resident_ops(|residents| {
            residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                local,
                watcher,
                ref_,
            });
        });

        let quiesce = bridge.quiesce().unwrap();
        let mut applied = false;
        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            match endpoint.commands.try_recv() {
                Ok(command) => {
                    assert_eq!(
                        endpoint.apply(command, &mut worker).unwrap(),
                        DistributionWorkerEndpointDrive::Backpressured
                    );
                    applied = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => std::thread::yield_now(),
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("quiescence command channel closed")
                }
            }
        }
        assert!(applied, "quiescence command did not arrive");
        assert!(
            quiesce.try_wait().is_none(),
            "quiescence must not acknowledge while its final batch is retained"
        );
        assert!(endpoint.is_active());

        assert_eq!(runtime.drive_dynamic_worker_ops(&mut primary).await, Ok(64));
        assert_eq!(
            endpoint.drive(&mut worker).unwrap(),
            DistributionWorkerEndpointDrive::Ready
        );
        assert!(matches!(
            quiesce.wait(),
            Ok(DistributionWorkerTransitionOutcome::Quiesced(_))
        ));
        assert!(!endpoint.is_active());
        assert_eq!(runtime.drain_quiesced_worker_ops(&mut primary).await, Ok(1));
        assert!(runtime.try_take_worker_op_for_test().is_none());
    }

    #[test]
    fn stale_generation_is_an_acknowledged_no_op() {
        let set = SchedulerSet::build(scheduler(), 2);
        let (_bridge, mut endpoints) = DistributionWorkerBridge::new(&set, Duration::from_secs(1));
        let mut schedulers = set.into_schedulers();
        let _primary = schedulers.remove(0);
        let mut worker = schedulers.remove(0);
        let coordinator = DistributionWorkerCoordinatorLease::new();
        let capability = WorkerCapability {
            coordinator: coordinator.sender(),
            coordinator_notify: Arc::new(tokio::sync::Notify::new()),
            node_name: NodeName::parse("dynamic@host").unwrap(),
        };
        let mut endpoint = endpoints.remove(0);

        let (ack, applied) = mpsc::sync_channel(1);
        endpoint
            .apply(
                WorkerCommand::Activate {
                    generation: generation(2),
                    capability,
                    ack,
                },
                &mut worker,
            )
            .unwrap();
        assert_eq!(
            applied.recv().unwrap().disposition,
            EndpointDisposition::Applied
        );

        let (ack, stale) = mpsc::sync_channel(1);
        endpoint
            .apply(
                WorkerCommand::Quiesce {
                    generation: generation(1),
                    ack,
                },
                &mut worker,
            )
            .unwrap();
        assert_eq!(
            stale.recv().unwrap().disposition,
            EndpointDisposition::Stale
        );
        assert!(endpoint.active.is_some());
        assert_eq!(endpoint.last_generation, 2);
    }

    #[test]
    fn never_active_endpoint_drive_has_no_identity_or_capability_effect() {
        let set = SchedulerSet::build(scheduler(), 2);
        assert!(
            !set.primary()
                .dynamic_distribution_external_ingress_is_active()
        );
        let (bridge, mut endpoints) = DistributionWorkerBridge::new(&set, Duration::from_secs(1));
        assert!(
            !set.primary()
                .dynamic_distribution_external_ingress_is_active(),
            "bridge construction must not acquire either host ingress sender"
        );
        let mut schedulers = set.into_schedulers();
        let primary = schedulers.remove(0);
        let mut worker = schedulers.remove(0);
        let mut endpoint = endpoints.remove(0);

        assert!(matches!(
            bridge.quiesce(),
            Err(DistributionWorkerTransitionError::NotActive)
        ));
        endpoint.drive(&mut worker).unwrap();
        assert!(endpoint.active.is_none());
        assert_eq!(endpoint.last_generation, 0);
        assert_eq!(
            worker.vm_identity_domain().wire_identity().node().as_str(),
            "nonode@nohost"
        );
        assert!(
            !primary.dynamic_distribution_external_ingress_is_active(),
            "a never-activated bridge remains inert"
        );
    }

    #[test]
    fn dropped_s2_endpoint_fails_activation_without_partial_state() {
        let (primary, worker, bridge, endpoint, runtime) = two_scheduler_bridge();
        drop((worker, endpoint));
        let transition = bridge.activate(&runtime, &primary).unwrap();
        assert!(matches!(
            transition.wait(),
            Err(DistributionWorkerTransitionError::EndpointClosed {
                endpoint: 0,
                partial: false,
            })
        ));
    }

    #[test]
    fn activation_rejects_unbound_and_foreign_runtimes_before_mutation() {
        let set = SchedulerSet::build(scheduler(), 2);
        let (bridge, mut endpoints) = DistributionWorkerBridge::new(&set, Duration::from_secs(1));
        let mut schedulers = set.into_schedulers();
        let primary = schedulers.remove(0);
        let mut worker = schedulers.remove(0);
        let mut endpoint = endpoints.remove(0);

        let unbound = runtime(&primary);
        assert!(matches!(
            bridge.activate(&unbound, &primary),
            Err(DistributionWorkerTransitionError::UnboundRuntime)
        ));

        let foreign_set = SchedulerSet::build(scheduler(), 2);
        let mut foreign_schedulers = foreign_set.into_schedulers();
        let foreign_primary = foreign_schedulers.remove(0);
        let mut foreign = runtime(&foreign_primary);
        foreign.bind_dynamic_workers(&foreign_primary).unwrap();
        assert!(matches!(
            bridge.activate(&foreign, &primary),
            Err(DistributionWorkerTransitionError::ForeignRuntime)
        ));

        let state = bridge.state.lock().expect("worker bridge state poisoned");
        assert_eq!(state.next_generation, 0);
        assert!(!state.transition_in_flight);
        assert!(state.active.is_none());
        drop(state);
        endpoint.drive(&mut worker).unwrap();
        assert_eq!(endpoint.last_generation, 0);
        assert!(endpoint.active.is_none());
        assert_eq!(
            worker.vm_identity_domain().wire_identity().node().as_str(),
            "dynamic@host",
            "constructing the unbound runtime already activated this VM's exact identity"
        );
    }

    #[test]
    fn activation_rejects_a_foreign_primary_before_latching_ingress() {
        let (primary, _worker, bridge, _endpoint, runtime) = two_scheduler_bridge();
        let foreign_set = SchedulerSet::build(scheduler(), 1);
        let foreign_primary = foreign_set.primary();

        assert!(matches!(
            bridge.activate(&runtime, foreign_primary),
            Err(DistributionWorkerTransitionError::ForeignPrimary)
        ));
        assert!(
            !primary.dynamic_distribution_external_ingress_is_active()
                && !foreign_primary.dynamic_distribution_external_ingress_is_active(),
            "validation must precede bounded fence-sender acquisition"
        );
    }

    #[tokio::test]
    async fn active_dynamic_drain_rejects_foreign_primary_without_consuming() {
        let (mut primary, mut worker, bridge, mut endpoint, mut runtime) = two_scheduler_bridge();
        let activate = bridge.activate(&runtime, &primary).unwrap();
        drive_transition(&mut primary, &mut worker, &mut endpoint, &activate).unwrap();

        let local = test_pid(&worker, "dynamic@host", 31, 0);
        let watcher = test_pid(&worker, "peer@host", 11, 1);
        let ref_ = test_ref(&worker, "peer@host", 1, 75);
        worker.test_with_resident_ops(|residents| {
            residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                local,
                watcher,
                ref_,
            });
        });
        endpoint.drive(&mut worker).unwrap();

        assert_eq!(
            runtime.drive_dynamic_worker_ops(&mut worker).await,
            Err(crate::DistributionWorkerDrainError::ForeignPrimary)
        );
        assert_eq!(
            runtime.drive_dynamic_worker_ops(&mut primary).await,
            Ok(1),
            "the rejected drain must leave the dynamic FIFO untouched"
        );
    }

    #[test]
    fn bridge_lease_outlives_runtime_and_dead_lease_preserves_worker_ops() {
        let (mut primary, mut worker, bridge, mut endpoint, runtime) = two_scheduler_bridge();
        let transition = bridge.activate(&runtime, &primary).unwrap();
        drop(runtime);
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &transition),
            Ok(DistributionWorkerTransitionOutcome::Activated(_))
        ));

        drop(bridge);
        let local = test_pid(&worker, "dynamic@host", 21, 0);
        let watcher = test_pid(&worker, "peer@host", 9, 1);
        let ref_ = test_ref(&worker, "peer@host", 1, 74);
        worker.test_with_resident_ops(|residents| {
            residents.queue_dist_relationship_noproc(PendingDistRelationshipNoproc::Monitor {
                local,
                watcher,
                ref_,
            });
        });
        let (ack, result) = mpsc::sync_channel(1);
        assert_eq!(
            endpoint.apply(
                WorkerCommand::Quiesce {
                    generation: generation(3),
                    ack,
                },
                &mut worker,
            ),
            Err(DistributionWorkerEndpointError::CoordinatorStopped)
        );
        assert_eq!(
            result.recv().unwrap().disposition,
            EndpointDisposition::CoordinatorStopped,
            "a dead receiver cannot be acknowledged as applied"
        );
        assert_eq!(
            worker.dist_outbox().take_relationship_noprocs().len(),
            1,
            "a dead coordinator must not destructively consume worker state"
        );
    }

    #[test]
    fn foreign_scheduler_cannot_apply_an_endpoint_command() {
        let (mut primary, mut worker, bridge, mut endpoint, runtime) = two_scheduler_bridge();
        let foreign_set = SchedulerSet::build(scheduler(), 2);
        let mut foreign_schedulers = foreign_set.into_schedulers();
        let _foreign_primary = foreign_schedulers.remove(0);
        let mut foreign_worker = foreign_schedulers.remove(0);
        let transition = bridge.activate(&runtime, &primary).unwrap();

        assert!(matches!(
            endpoint.drive(&mut foreign_worker),
            Err(DistributionWorkerEndpointError::ForeignScheduler {
                expected: SchedulerId(2),
                actual: SchedulerId(2),
            })
        ));
        assert_eq!(
            foreign_worker
                .vm_identity_domain()
                .wire_identity()
                .node()
                .as_str(),
            "nonode@nohost"
        );
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &transition),
            Ok(DistributionWorkerTransitionOutcome::Activated(_))
        ));
    }

    #[test]
    fn dropped_transition_handle_does_not_cancel_activation() {
        let (mut primary, mut worker, bridge, mut endpoint, runtime) = two_scheduler_bridge();
        drop(bridge.activate(&runtime, &primary).unwrap());

        let mut quiesce = None;
        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            endpoint.drive(&mut worker).unwrap();
            match bridge.quiesce() {
                Ok(transition) => {
                    quiesce = Some(transition);
                    break;
                }
                Err(DistributionWorkerTransitionError::TransitionInFlight)
                | Err(DistributionWorkerTransitionError::NotActive) => {
                    std::thread::yield_now();
                }
                Err(error) => panic!("activation completed with unexpected state: {error}"),
            }
        }
        let quiesce = quiesce.expect("dropped activation handle cancelled the transition");
        assert!(matches!(
            drive_transition(&mut primary, &mut worker, &mut endpoint, &quiesce),
            Ok(DistributionWorkerTransitionOutcome::Quiesced(_))
        ));
    }

    #[test]
    fn dropped_transition_handle_does_not_cancel_quiescence() {
        let (mut primary, mut worker, bridge, mut endpoint, runtime) = two_scheduler_bridge();
        let activate = bridge.activate(&runtime, &primary).unwrap();
        drive_transition(&mut primary, &mut worker, &mut endpoint, &activate).unwrap();
        drop(bridge.quiesce().unwrap());

        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            endpoint.drive(&mut worker).unwrap();
            let state = bridge.state.lock().expect("worker bridge state poisoned");
            if !state.transition_in_flight {
                assert!(state.active.is_none());
                assert!(endpoint.active.is_none());
                return;
            }
            drop(state);
            std::thread::yield_now();
        }
        panic!("dropped quiescence handle cancelled the transition");
    }

    #[test]
    fn fence_timeout_retains_active_capability_and_receiver_lease() {
        let set = SchedulerSet::build(scheduler(), 2);
        let (bridge, mut endpoints) =
            DistributionWorkerBridge::new(&set, Duration::from_millis(10));
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut worker = schedulers.remove(0);
        let mut endpoint = endpoints.remove(0);
        let mut runtime = runtime(&primary);
        runtime.bind_dynamic_workers(&primary).unwrap();
        let activate = bridge.activate(&runtime, &primary).unwrap();
        drive_transition(&mut primary, &mut worker, &mut endpoint, &activate).unwrap();
        let active_generation = endpoint.last_generation;

        let quiesce = bridge.quiesce().unwrap();
        assert_eq!(
            quiesce.wait(),
            Err(DistributionWorkerTransitionError::FenceTimeout)
        );
        let state = bridge.state.lock().expect("worker bridge state poisoned");
        assert!(state.active.is_some());
        assert!(!state.transition_in_flight);
        drop(state);
        assert!(endpoint.active.is_some());
        assert_eq!(endpoint.last_generation, active_generation);
    }

    #[test]
    fn near_exhaustion_rejects_before_a_partial_activation() {
        let set = SchedulerSet::build(scheduler(), 3);
        let (bridge, mut endpoints) = DistributionWorkerBridge::new(&set, Duration::from_secs(1));
        let mut schedulers = set.into_schedulers();
        let closed = endpoints.pop().unwrap();
        drop(closed);
        let mut endpoint = endpoints.pop().unwrap();
        let primary = schedulers.remove(0);
        let mut worker = schedulers.remove(0);
        let _endpointless_worker = schedulers.remove(0);
        let mut runtime = runtime(&primary);
        runtime.bind_dynamic_workers(&primary).unwrap();
        bridge
            .state
            .lock()
            .expect("worker bridge state poisoned")
            .next_generation = u64::MAX - 1;

        assert!(matches!(
            bridge.activate(&runtime, &primary),
            Err(DistributionWorkerTransitionError::GenerationExhausted)
        ));
        endpoint.drive(&mut worker).unwrap();
        assert!(endpoint.active.is_none());
        assert_eq!(
            worker.vm_identity_domain().wire_identity().node().as_str(),
            "dynamic@host",
            "generation rejection cannot consume the runtime's identity authority"
        );
        assert_eq!(
            bridge
                .state
                .lock()
                .expect("worker bridge state poisoned")
                .next_generation,
            u64::MAX - 1
        );
    }

    #[test]
    fn partial_activation_rolls_back_the_remaining_live_endpoint() {
        let set = SchedulerSet::build(scheduler(), 3);
        let (bridge, mut endpoints) = DistributionWorkerBridge::new(&set, Duration::from_secs(1));
        let mut schedulers = set.into_schedulers();
        let closed = endpoints.pop().unwrap();
        drop(closed);
        let mut endpoint = endpoints.pop().unwrap();
        let mut primary = schedulers.remove(0);
        let mut worker = schedulers.remove(0);
        let mut endpointless_worker = schedulers.remove(0);
        let mut runtime = runtime(&primary);
        runtime.bind_dynamic_workers(&primary).unwrap();

        let transition = bridge.activate(&runtime, &primary).unwrap();
        let mut result = None;
        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            let _ = endpointless_worker.run_one();
            endpoint.drive(&mut worker).unwrap();
            if let Some(outcome) = transition.try_wait() {
                result = Some(outcome);
                break;
            }
            std::thread::yield_now();
        }
        let result = result.expect("partial activation rollback did not settle");

        assert!(matches!(
            result,
            Err(DistributionWorkerTransitionError::EndpointClosed {
                endpoint: 1,
                partial: true,
            })
        ));
        assert!(
            endpoint.active.is_none(),
            "the newer rollback generation removes the live capability"
        );
        assert_eq!(
            worker.vm_identity_domain().wire_identity().atom(),
            &Atom::known("dynamic@host"),
            "rollback cannot retract a shared identity already published to a process table"
        );
        assert_eq!(
            worker.eval_handle().live_node(),
            NodeName::parse("dynamic@host").unwrap(),
            "rollback cannot retract the scheduler set's shared live identity"
        );
    }

    #[test]
    fn partial_quiescence_reactivates_every_remaining_live_endpoint() {
        let set = SchedulerSet::build(scheduler(), 3);
        let (bridge, mut endpoints) = DistributionWorkerBridge::new(&set, Duration::from_secs(1));
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut worker = schedulers.remove(0);
        let mut other_worker = schedulers.remove(0);
        let mut endpoint = endpoints.remove(0);
        let mut closed_endpoint = endpoints.remove(0);
        let mut runtime = runtime(&primary);
        runtime.bind_dynamic_workers(&primary).unwrap();

        let activate = bridge.activate(&runtime, &primary).unwrap();
        let mut activated = None;
        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            let _ = other_worker.run_one();
            endpoint.drive(&mut worker).unwrap();
            closed_endpoint.drive(&mut other_worker).unwrap();
            if let Some(outcome) = activate.try_wait() {
                activated = Some(outcome);
                break;
            }
            std::thread::yield_now();
        }
        assert!(matches!(
            activated,
            Some(Ok(DistributionWorkerTransitionOutcome::Activated(_)))
        ));
        drop(closed_endpoint);

        let quiesce = bridge.quiesce().unwrap();
        let mut result = None;
        for _ in 0..10_000 {
            let _ = primary.run_one();
            let _ = worker.run_one();
            let _ = other_worker.run_one();
            endpoint.drive(&mut worker).unwrap();
            if let Some(outcome) = quiesce.try_wait() {
                result = Some(outcome);
                break;
            }
            std::thread::yield_now();
        }
        assert!(matches!(
            result,
            Some(Err(DistributionWorkerTransitionError::EndpointClosed {
                endpoint: 1,
                partial: true,
            }))
        ));
        assert!(endpoint.active.is_some());
        assert!(
            bridge
                .state
                .lock()
                .expect("worker bridge state poisoned")
                .active
                .is_some(),
            "failed quiescence keeps the receiver lease and active bridge state"
        );
    }
}
