//! Run an OTP-style supervisor over Rust children.
//!
//! This module connects `erly-supervisor-host-core`'s substrate-generic
//! [`SupervisorHost`] to DREAM's [`DreamSubstrateTx`]. The bridge supports the
//! named-child `one_for_one`, `one_for_all`, and `rest_for_one` strategies,
//! restart types, shutdown escalation, `auto_shutdown`, and restart intensity.
//!
//! # The runtime child-spawn seam
//!
//! The Tokio supervisor task owns the restart state, but spawning a child needs
//! the scheduler's mutable resident authority. Each start therefore sends a
//! [`SpawnChildRequest`] to the scheduler and waits off the scheduler thread
//! for the pid and initialization acknowledgement. The scheduler remains free
//! to run and answer the request.
//!
//! # Lifecycle
//!
//! - [`spawn_supervisor`] spawns the supervisor as a trap-exit [`RustProcess`]
//!   so child exit signals land in its mailbox, optionally registers a name,
//!   and launches the Tokio drive task.
//! - The [`SupervisedSupervisor`] [`RustProcess`] forwards each inbound mailbox
//!   exit signal to the drive task.
//! - The drive task owns the substrate and supervisor state, starts the initial
//!   children, applies subsequent exits and restarts through the same spawn
//!   seam, and serializes dynamic child commands.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::dream_to_etf;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_etf::owned_to_etf;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_node_substrate::HostOp;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::SelectedNativeExitSource;
use dreamvm_node_substrate::{DreamSubstrateTx, HostExitControl, HostMailbox, SubstrateError};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    ActiveChildReceipt, ChildAdmission, ChildPlan, ChildSeat, ChildSpawnError, ProcessLinkWitness,
    ResidentChildSpawner, ResidentRuntimeReceiver, Scheduler, SpawnChildRequest,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term as DreamTerm;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::GenServerError;
use erly_node_substrate::{NodeSubstrate, SubstrateEvent, try_from_down_object};
use erly_supervisor_host_core::{
    AutoShutdown, ChildCounts, ChildSpec, ChildStatus, RestartStrategy, Shutdown, SupervisorHost,
    SupervisorHostError, WhichChild,
};
use erly_symbols::Atom;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::RuntimeHostEffects;
use crate::node::{SpawnError, map_spawn_error};
use crate::process_tier::InitAck;
use crate::supervisor_spec::{
    Child, SupervisorChildStartError, SupervisorOperationError, SupervisorStartError,
};

pub(crate) type DynamicChildLowerer =
    Arc<dyn Fn(Child) -> Result<SupervisedChildSpec, SupervisorOperationError> + Send + Sync>;

const SUPERVISOR_COMMAND_CAPACITY: usize = 32;

#[cfg(not(feature = "term-heap-kernel-migration"))]
type SupervisorMailboxTerm = dreamvm_term::OffHeapTerm;

#[cfg(feature = "term-heap-kernel-migration")]
type SupervisorMailboxTerm = OwnedTerm;

pub(crate) struct ReadyProcess {
    pub(crate) pid: DreamPid,
    pub(crate) link_witness: ProcessLinkWitness,
}

pub(crate) struct SupervisorChildren {
    pub(crate) children: Vec<WhichChild>,
    pub(crate) link_witnesses: HashMap<erly_symbols::Pid, ProcessLinkWitness>,
}

enum SupervisorCommand {
    Start {
        child: SupervisedChildSpec,
        reply: tokio::sync::oneshot::Sender<Result<ReadyProcess, SupervisorOperationError>>,
    },
    Terminate {
        id: Atom,
        reply: tokio::sync::oneshot::Sender<Result<(), SupervisorOperationError>>,
    },
    Restart {
        id: Atom,
        reply: tokio::sync::oneshot::Sender<Result<ReadyProcess, SupervisorOperationError>>,
    },
    Delete {
        id: Atom,
        reply: tokio::sync::oneshot::Sender<Result<(), SupervisorOperationError>>,
    },
    Children {
        reply: tokio::sync::oneshot::Sender<SupervisorChildren>,
    },
    ChildCounts {
        reply: tokio::sync::oneshot::Sender<ChildCounts>,
    },
}

#[derive(Clone)]
pub(crate) struct SupervisorControl {
    tx: tokio::sync::mpsc::Sender<SupervisorCommand>,
    lower_child: DynamicChildLowerer,
}

impl SupervisorControl {
    pub(crate) async fn start_child(
        &self,
        child: Child,
    ) -> Result<ReadyProcess, SupervisorOperationError> {
        let child = (self.lower_child)(child)?;
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .send(SupervisorCommand::Start { child, reply })
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) fn start_child_blocking(
        &self,
        child: Child,
    ) -> Result<ReadyProcess, SupervisorOperationError> {
        let child = (self.lower_child)(child)?;
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .blocking_send(SupervisorCommand::Start { child, reply })
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .blocking_recv()
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) async fn terminate_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .send(SupervisorCommand::Terminate { id, reply })
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) fn terminate_child_blocking(
        &self,
        id: Atom,
    ) -> Result<(), SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .blocking_send(SupervisorCommand::Terminate { id, reply })
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .blocking_recv()
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) async fn restart_child(
        &self,
        id: Atom,
    ) -> Result<ReadyProcess, SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .send(SupervisorCommand::Restart { id, reply })
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) fn restart_child_blocking(
        &self,
        id: Atom,
    ) -> Result<ReadyProcess, SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .blocking_send(SupervisorCommand::Restart { id, reply })
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .blocking_recv()
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) async fn delete_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .send(SupervisorCommand::Delete { id, reply })
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) fn delete_child_blocking(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .blocking_send(SupervisorCommand::Delete { id, reply })
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .blocking_recv()
            .map_err(|_| SupervisorOperationError::Stopped)?
    }

    pub(crate) async fn children(&self) -> Result<SupervisorChildren, SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .send(SupervisorCommand::Children { reply })
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result.await.map_err(|_| SupervisorOperationError::Stopped)
    }

    pub(crate) fn children_blocking(&self) -> Result<SupervisorChildren, SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .blocking_send(SupervisorCommand::Children { reply })
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .blocking_recv()
            .map_err(|_| SupervisorOperationError::Stopped)
    }

    pub(crate) async fn child_counts(&self) -> Result<ChildCounts, SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .send(SupervisorCommand::ChildCounts { reply })
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result.await.map_err(|_| SupervisorOperationError::Stopped)
    }

    pub(crate) fn child_counts_blocking(&self) -> Result<ChildCounts, SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .blocking_send(SupervisorCommand::ChildCounts { reply })
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result
            .blocking_recv()
            .map_err(|_| SupervisorOperationError::Stopped)
    }
}

/// One child instance created by a [`ChildFactory`].
///
/// Most host children finish initialization inside their scheduler-side start
/// function and use [`Self::ready`]. Process-home children start their body on
/// a fiber, Tokio task, or OS thread, so they carry an init acknowledgement for
/// the supervisor drive task to await off the scheduler thread.
pub struct StartedChild {
    pid: DreamPid,
    init: Option<ChildInitialization>,
    nested_parent: Option<Arc<OnceLock<DreamPid>>>,
    nested_exit: Option<Arc<dyn HostExitControl>>,
}

enum ChildInitialization {
    Process(tokio::sync::oneshot::Receiver<InitAck>, Option<Duration>),
    Supervisor(tokio::sync::oneshot::Receiver<Result<(), SupervisorStartError>>),
}

impl StartedChild {
    /// A child whose start function has already completed initialization.
    pub fn ready(pid: DreamPid) -> Self {
        Self {
            pid,
            init: None,
            nested_parent: None,
            nested_exit: None,
        }
    }

    pub(crate) fn initializing(
        pid: DreamPid,
        init: tokio::sync::oneshot::Receiver<InitAck>,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            pid,
            init: Some(ChildInitialization::Process(init, timeout)),
            nested_parent: None,
            nested_exit: None,
        }
    }

    pub(crate) fn pid(&self) -> &DreamPid {
        &self.pid
    }

    pub(crate) fn into_process_initialization(
        self,
    ) -> Option<(tokio::sync::oneshot::Receiver<InitAck>, Option<Duration>)> {
        match self.init {
            None => None,
            Some(ChildInitialization::Process(init, timeout)) => Some((init, timeout)),
            Some(ChildInitialization::Supervisor(_)) => {
                unreachable!("a service start cannot contain supervisor initialization")
            }
        }
    }

    fn set_nested_parent(&self, parent: DreamPid) {
        if let Some(slot) = &self.nested_parent {
            // A started child belongs to exactly one supervisor. Treat a
            // repeated assignment as harmless so a failed acknowledgement
            // cannot turn cleanup into a panic.
            let _ = slot.set(parent);
        }
    }
}

/// A supervisor process plus the drive task's initial-children acknowledgement.
///
/// The scheduler-side spawn returns this immediately so the scheduler can keep
/// running. The off-scheduler caller then waits for `init`, while the drive task
/// uses the scheduler child-spawn seam to start each child in order.
pub(crate) struct StartedSupervisor {
    pid: DreamPid,
    init: tokio::sync::oneshot::Receiver<Result<(), SupervisorStartError>>,
    parent: Arc<OnceLock<DreamPid>>,
    nested_exit: Arc<dyn HostExitControl>,
    control: Option<SupervisorControl>,
}

impl StartedSupervisor {
    pub(crate) fn into_child(self) -> StartedChild {
        StartedChild {
            pid: self.pid,
            init: Some(ChildInitialization::Supervisor(self.init)),
            nested_parent: Some(self.parent),
            nested_exit: Some(self.nested_exit),
        }
    }

    pub(crate) fn wait(
        self,
    ) -> Result<(DreamPid, Option<SupervisorControl>), SupervisorStartError> {
        match self.init.blocking_recv() {
            Ok(Ok(())) => Ok((self.pid, self.control)),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(SupervisorStartError::Process {
                source: SpawnError::InitInterrupted,
            }),
        }
    }

    pub(crate) async fn wait_async(
        self,
    ) -> Result<(DreamPid, Option<SupervisorControl>), SupervisorStartError> {
        match self.init.await {
            Ok(Ok(())) => Ok((self.pid, self.control)),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(SupervisorStartError::Process {
                source: SpawnError::InitInterrupted,
            }),
        }
    }
}

struct NestedExitSender(UnboundedSender<EtfTerm>);

impl HostExitControl for NestedExitSender {
    fn request_exit(&self, reason: EtfTerm) -> bool {
        self.0.send(reason).is_ok()
    }
}

struct SpawnedChild {
    pid: DreamPid,
    nested_exit: Option<Arc<dyn HostExitControl>>,
    receipt: Option<ActiveChildReceipt>,
    link_witness: Option<ProcessLinkWitness>,
}

impl SpawnedChild {
    async fn finish_ready(&mut self) -> Result<(), SupervisorChildStartError> {
        if let Some(receipt) = self.receipt.take() {
            debug_assert_eq!(receipt.pid(), &self.pid);
            let claim = receipt.finish_ready_claim().await.map_err(|source| {
                SupervisorChildStartError::Spawn {
                    source: map_spawn_error(Box::new(source)),
                }
            })?;
            let (pid, witness) = claim.consume_with_link_witness().map_err(|source| {
                SupervisorChildStartError::Spawn {
                    source: map_spawn_error(Box::new(source)),
                }
            })?;
            debug_assert_eq!(pid, self.pid);
            self.link_witness = Some(witness);
        }
        Ok(())
    }
}

/// One child admission plan paired with its scheduler-side start metadata.
///
/// This is the move-only product accepted by [`ChildFactory`]. It exposes only
/// typed single-child construction; the scheduler and its resident authority never
/// cross the factory boundary.
#[doc(hidden)]
pub struct PlannedChild {
    plan: ChildPlan,
    started: tokio::sync::oneshot::Receiver<StartedChild>,
}

pub(crate) struct PlannedSupervisor {
    plan: ChildPlan,
    started: tokio::sync::oneshot::Receiver<StartedSupervisor>,
}

impl PlannedSupervisor {
    pub(crate) fn build(
        opts: SpawnOpts,
        builder: impl FnOnce(
            &mut ChildAdmission<'_>,
            ResidentRuntimeReceiver,
        ) -> Result<(ChildSeat, StartedSupervisor), ChildSpawnError>
        + Send
        + 'static,
    ) -> Self {
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let plan = ChildPlan::new(
            opts,
            Box::new(move |admission, runtime_receiver| {
                let (seat, supervisor) = builder(admission, runtime_receiver)?;
                let _ = started_tx.send(supervisor);
                Ok(seat)
            }),
        );
        Self { plan, started }
    }

    pub(crate) fn into_parts(
        self,
    ) -> (ChildPlan, tokio::sync::oneshot::Receiver<StartedSupervisor>) {
        (self.plan, self.started)
    }
}

impl PlannedChild {
    pub(crate) fn new(
        plan: ChildPlan,
        make_started: impl FnOnce(DreamPid) -> StartedChild + Send + 'static,
    ) -> Self {
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let plan = plan.observe_seat(move |seat| {
            let _ = started_tx.send(make_started(seat.pid().clone()));
        });
        Self { plan, started }
    }

    #[doc(hidden)]
    pub fn build(
        opts: SpawnOpts,
        builder: impl FnOnce(
            &mut ChildAdmission<'_>,
            ResidentRuntimeReceiver,
        ) -> Result<(ChildSeat, StartedChild), ChildSpawnError>
        + Send
        + 'static,
    ) -> Self {
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let plan = ChildPlan::new(
            opts,
            Box::new(move |admission, runtime_receiver| {
                let (seat, child) = builder(admission, runtime_receiver)?;
                let _ = started_tx.send(child);
                Ok(seat)
            }),
        );
        Self { plan, started }
    }

    pub(crate) fn into_parts(self) -> (ChildPlan, tokio::sync::oneshot::Receiver<StartedChild>) {
        (self.plan, self.started)
    }
}

/// A factory that prepares one typed admission plan for a supervised child.
///
/// Called once per restart. `Fn` permits repeated planning, while the returned
/// [`PlannedChild`] and its builder are each move-only and can seat only their
/// one reserved child. The factory never receives a scheduler or resident authority.
/// The error is [`ChildSpawnError`] so an init failure remains typed.
pub type ChildFactory = Arc<dyn Fn() -> Result<PlannedChild, ChildSpawnError> + Send + Sync>;

/// A child of a [`spawn_supervisor`] tree: its OTP [`ChildSpec`] metadata plus
/// the [`ChildFactory`] that (re)starts it.
pub struct SupervisedChildSpec {
    /// The OTP child-spec metadata (restart type, shutdown, significance, ...).
    pub spec: ChildSpec,
    /// The factory that spawns a fresh instance of this child.
    pub factory: ChildFactory,
}

/// The `RustProcess` that supervises a supervisor's drive task.
///
/// Its resident pid is the supervisor's `self_pid`, so the `{'DOWN', ...}`
/// signals from monitored children (the monitors are established FROM this pid)
/// land in this process's mailbox; the scheduler drives them through
/// the active [`RustProcess`] mailbox callback, which forwards each to the
/// drive task. On exit `Drop` closes the inbound channel and the drive loop
/// ends.
pub struct SupervisedSupervisor {
    inbound_tx: UnboundedSender<PendingMessage<SupervisorMailboxTerm>>,
    pending: PendingMessageTracker,
    _cancel_tx: tokio::sync::watch::Sender<()>,
}

/// The receiver half of the inbound bridge, handed to the drive task.
struct SupervisorInbound {
    rx: UnboundedReceiver<PendingMessage<SupervisorMailboxTerm>>,
    cancel_rx: tokio::sync::watch::Receiver<()>,
}

impl SupervisedSupervisor {
    fn new() -> (Self, SupervisorInbound) {
        let (inbound_tx, rx) = unbounded_channel();
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(());
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
                _cancel_tx: cancel_tx,
            },
            SupervisorInbound { rx, cancel_rx },
        )
    }
}

impl Drop for SupervisedSupervisor {
    fn drop(&mut self) {
        // Dropping both senders wakes the drive task whether it is waiting on
        // the mailbox or on a child initialization handshake.
    }
}

impl RustProcess for SupervisedSupervisor {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self
            .inbound_tx
            .send(self.pending.track(dreamvm_term::OffHeapTerm::detach(&msg)));
        Vec::new()
    }

    /// Move one selected mailbox owner into the supervisor task. Every
    /// channel-close, cancellation, and tree-stop path retires queued owners
    /// when the receiver drops.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
        let _ = self.inbound_tx.send(self.pending.track(msg));
        Vec::new()
    }
}

/// Drive the typed supervisor admission protocol from one focused scheduler
/// harness.
///
/// Application code uses [`Node::spawn_supervisor`](crate::Node::spawn_supervisor).
/// This hidden helper exists for scheduler integration tests that deliberately
/// own and poll one slot. It uses the same Pending, activation, initialization,
/// and ready transaction as the public API and has no direct resident-authority
/// construction path.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn spawn_supervisor(
    sched: &mut Scheduler,
    name: Option<Atom>,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    runtime: &Handle,
) -> Result<DreamPid, GenServerError<SubstrateError>> {
    let opts = SpawnOpts {
        pending_work_limits: dreamvm_process::PendingWorkLimits::new(),
        ..SpawnOpts::default()
    };
    let runtime = runtime.clone();
    let planned = PlannedSupervisor::build(opts, move |admission, receiver| {
        seat_supervisor_initializing(
            admission,
            receiver,
            name,
            RestartStrategy::OneForOne,
            max_restarts,
            max_seconds,
            auto_shutdown,
            children,
            &runtime,
            None,
        )
    });
    let (plan, started_rx) = planned.into_parts();
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    sched
        .spawn_child_sender()
        .send(request)
        .map_err(|_| GenServerError::Substrate(SubstrateError::ChannelClosed))?;
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    let waiter = std::thread::spawn(move || {
        let result = (|| {
            let pending = reply
                .recv()
                .map_err(|_| SpawnError::VmStopped)?
                .map_err(map_spawn_error)?;
            let active = pending
                .activate_blocking()
                .map_err(|error| map_spawn_error(Box::new(error)))?;
            let started = started_rx
                .blocking_recv()
                .map_err(|_| SpawnError::InitInterrupted)?;
            let (pid, _) = started.wait().map_err(|source| SpawnError::Other {
                source: Box::new(source),
            })?;
            debug_assert_eq!(&pid, active.pid());
            let claim = active
                .finish_ready_claim_blocking()
                .map_err(|error| map_spawn_error(Box::new(error)))?;
            claim
                .consume()
                .map_err(|error| map_spawn_error(Box::new(error)))
        })();
        let _ = done_tx.send(result);
    });
    let result = loop {
        match done_rx.try_recv() {
            Ok(result) => break result,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let _ = sched.run_one();
                std::thread::yield_now();
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                break Err(SpawnError::VmStopped);
            }
        }
    };
    let _ = waiter.join();
    result.map_err(legacy_supervisor_error)
}

fn legacy_supervisor_error(error: SpawnError) -> GenServerError<SubstrateError> {
    match error {
        SpawnError::ProcessLimitReached => {
            GenServerError::Substrate(SubstrateError::ProcessLimitReached)
        }
        SpawnError::AlreadyStarted { existing, .. } => {
            let owner = match existing {
                dreamvm_process::RegName::Pid(pid) => erly_etf::Term::Pid(pid.to_erly()),
                dreamvm_process::RegName::Port(_) => erly_etf::Term::Atom(Atom::known("undefined")),
            };
            GenServerError::InitFailed {
                reason: erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("already_started")),
                    owner,
                ]),
            }
        }
        _ => GenServerError::Substrate(SubstrateError::ChannelClosed),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn seat_supervisor_initializing(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    name: Option<Atom>,
    strategy: RestartStrategy,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    runtime: &Handle,
    dynamic_lowerer: Option<DynamicChildLowerer>,
) -> Result<(ChildSeat, StartedSupervisor), ChildSpawnError> {
    let (supervised, inbound) = SupervisedSupervisor::new();
    let (startup_tx, startup_rx) = tokio::sync::oneshot::channel();
    let parent = Arc::new(OnceLock::new());
    let (nested_exit_tx, nested_exit_rx) = unbounded_channel();
    let (command_tx, command_rx) =
        tokio::sync::mpsc::channel::<SupervisorCommand>(SUPERVISOR_COMMAND_CAPACITY);
    let control = dynamic_lowerer.map(|lower_child| SupervisorControl {
        tx: command_tx.clone(),
        lower_child,
    });
    let nested_exit: Arc<dyn HostExitControl> = Arc::new(NestedExitSender(nested_exit_tx.clone()));
    let mut config = dreamvm_sched::ChildConfig::new("supervisor").trap_exit(true);
    if let Some(name) = name {
        config = config.registered(name);
    }
    let seat = admission.seat_rust_process(supervised, config)?;
    let supervisor_pid = seat.pid().clone();
    let drive_pid = supervisor_pid.clone();
    let drive_parent = Arc::clone(&parent);
    let runtime = runtime.clone();
    runtime.clone().spawn(async move {
        let Ok(runtime_authority) = runtime_receiver.wait_active().await else {
            return;
        };
        let host_op_tx = RuntimeHostEffects::resident(runtime_authority.resident_effects());
        let spawn_child_tx = runtime_authority.child_spawner();
        let pid_gen = runtime_authority.pid_generator();
        let atom_table = runtime_authority.atom_table();
        let exit_route = Some(host_op_tx.terminal_producer_exit_route(&drive_pid));
        crate::supervise::spawn_supervised(
            &runtime,
            "supervisor",
            exit_route,
            drive(
                inbound.rx,
                inbound.cancel_rx,
                host_op_tx,
                spawn_child_tx,
                pid_gen,
                atom_table,
                runtime_authority,
                drive_pid,
                drive_parent,
                nested_exit_rx,
                nested_exit_tx,
                command_rx,
                command_tx,
                strategy,
                max_restarts,
                max_seconds,
                auto_shutdown,
                children,
                startup_tx,
            ),
        );
    });
    Ok((
        seat,
        StartedSupervisor {
            pid: supervisor_pid,
            init: startup_rx,
            parent,
            nested_exit,
            control,
        },
    ))
}

/// Spawn one child on the scheduler thread via the [`SpawnChildRequest`]
/// round-trip.
///
/// The request and both initialization handshakes are awaitable. The returned
/// lease stays armed until initialization succeeds, so cancelling the
/// supervisor drive task reaps a child that has not joined the tree.
async fn spawn_child_via_scheduler(
    spawn_child_tx: &ResidentChildSpawner,
    factory: &ChildFactory,
    supervisor_pid: &DreamPid,
    mut cancel_rx: tokio::sync::watch::Receiver<()>,
) -> Result<SpawnedChild, SupervisorChildStartError> {
    let planned = {
        let factory = Arc::clone(factory);
        let _caught = dreamvm_resources::CaughtDispatch::new();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || factory()))
            .map_err(|payload| SupervisorChildStartError::Spawn {
                source: SpawnError::FactoryPanicked {
                    message: dreamvm_resources::truncate_panic_message(
                        &crate::process_tier::payload_string(payload),
                    )
                    .to_owned(),
                },
            })?
            .map_err(|source| SupervisorChildStartError::Spawn {
                source: map_spawn_error(source),
            })?
    };
    let (plan, started_rx) = planned.into_parts();
    let (request, reply) = SpawnChildRequest::new_async(plan);
    if spawn_child_tx.send(request).is_err() {
        return Err(SupervisorChildStartError::Spawn {
            source: SpawnError::VmStopped,
        });
    }
    let pending_receipt = tokio::select! {
        reply = reply => reply
            .map_err(|_| SupervisorChildStartError::Spawn {
                source: SpawnError::VmStopped,
            })?
            .map_err(|source| SupervisorChildStartError::Spawn {
                source: map_spawn_error(source),
            })?,
        _ = cancel_rx.changed() => {
            return Err(SupervisorChildStartError::Spawn {
                source: SpawnError::InitInterrupted,
            });
        }
    };
    let receipt = tokio::select! {
        result = pending_receipt.activate() => result.map_err(|source| {
            SupervisorChildStartError::Spawn {
                source: map_spawn_error(Box::new(source)),
            }
        })?,
        _ = cancel_rx.changed() => {
            return Err(SupervisorChildStartError::Spawn {
                source: SpawnError::InitInterrupted,
            });
        }
    };
    let pid = receipt.pid().clone();
    let started = tokio::select! {
        started = started_rx => started
            .map_err(|_| SupervisorChildStartError::Spawn {
                source: SpawnError::InitInterrupted,
            })?,
        _ = cancel_rx.changed() => {
            return Err(SupervisorChildStartError::Spawn {
                source: SpawnError::InitInterrupted,
            });
        }
    };
    started.set_nested_parent(supervisor_pid.clone());
    let mut spawned = SpawnedChild {
        pid: pid.clone(),
        nested_exit: started.nested_exit,
        receipt: Some(receipt),
        link_witness: None,
    };
    let Some(init) = started.init else {
        spawned.finish_ready().await?;
        return Ok(spawned);
    };

    let initialized = match init {
        ChildInitialization::Process(init, timeout) => {
            let ack = match timeout {
                Some(timeout) => tokio::select! {
                    result = tokio::time::timeout(timeout, init) => match result {
                        Ok(Ok(ack)) => Ok(ack),
                        Ok(Err(_)) => Err(SupervisorChildStartError::Spawn {
                            source: SpawnError::InitInterrupted,
                        }),
                        Err(_) => Err(SupervisorChildStartError::Spawn {
                            source: SpawnError::InitTimeout { timeout },
                        }),
                    },
                    _ = cancel_rx.changed() => {
                        Err(SupervisorChildStartError::Spawn {
                            source: SpawnError::InitInterrupted,
                        })
                    }
                },
                None => tokio::select! {
                    result = init => result
                        .map_err(|_| SupervisorChildStartError::Spawn {
                            source: SpawnError::InitInterrupted,
                        }),
                    _ = cancel_rx.changed() => {
                        Err(SupervisorChildStartError::Spawn {
                            source: SpawnError::InitInterrupted,
                        })
                    }
                },
            };
            match ack {
                Ok(InitAck::Ready) => Ok(()),
                Ok(InitAck::Failed {
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    reason,
                    cleanup,
                }) => {
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        if let Some(cleanup) = cleanup {
                            cleanup.wait().await;
                        }
                        Err(SupervisorChildStartError::Spawn {
                            source: SpawnError::InitFailed { reason },
                        })
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let cleanup = cleanup.ok_or(SupervisorChildStartError::Spawn {
                            source: SpawnError::InitInterrupted,
                        })?;
                        let reason = cleanup.wait_reason().await.map_err(|_| {
                            SupervisorChildStartError::Spawn {
                                source: SpawnError::InitInterrupted,
                            }
                        })?;
                        Err(SupervisorChildStartError::Spawn {
                            source: SpawnError::InitFailed { reason },
                        })
                    }
                }
                Ok(InitAck::FactoryPanicked { message, cleanup }) => {
                    if let Some(cleanup) = cleanup {
                        cleanup.wait().await;
                    }
                    Err(SupervisorChildStartError::Spawn {
                        source: SpawnError::FactoryPanicked { message },
                    })
                }
                Err(error) => Err(error),
            }
        }
        ChildInitialization::Supervisor(init) => tokio::select! {
            result = init => match result {
                Ok(Ok(())) => Ok(()),
                Ok(Err(source)) => Err(SupervisorChildStartError::NestedSupervisor {
                    source: Box::new(source),
                }),
                Err(_) => Err(SupervisorChildStartError::Spawn {
                    source: SpawnError::InitInterrupted,
                }),
            },
            _ = cancel_rx.changed() => {
                Err(SupervisorChildStartError::Spawn {
                    source: SpawnError::InitInterrupted,
                })
            }
        },
    };
    initialized?;
    spawned.finish_ready().await?;
    Ok(spawned)
}

fn boxed_child_start_error(error: SupervisorChildStartError) -> ChildSpawnError {
    Box::new(error)
}

fn initial_start_error(
    error: SupervisorHostError<dreamvm_node_substrate::SubstrateError>,
) -> SupervisorStartError {
    match error {
        SupervisorHostError::ChildStartFailed { id, source } => {
            let source = match source.downcast::<SupervisorChildStartError>() {
                Ok(source) => *source,
                Err(source) => SupervisorChildStartError::Spawn {
                    source: map_spawn_error(source),
                },
            };
            SupervisorStartError::InitialChild { id, source }
        }
        other => SupervisorStartError::Process {
            source: map_spawn_error(Box::new(other)),
        },
    }
}

/// Map a typed spawn-seam failure to the core's `ChildStartFailed` (which
/// schedules a deferred retry counted against restart intensity). The
/// [`ChildSpawnError`] IS `StartError`'s `Box<dyn Error>` shape, so it carries as
/// the `source` verbatim (a child `init` failure, a name collision, or a caught
/// factory panic).
fn start_failed(
    id: Atom,
    reason: ChildSpawnError,
) -> SupervisorHostError<dreamvm_node_substrate::SubstrateError> {
    SupervisorHostError::ChildStartFailed { id, source: reason }
}

/// Drain every queued (re)start the core requested, spawning each child through
/// the scheduler seam and feeding the result back via `apply_start_result`.
async fn drain_pending_starts(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &ResidentChildSpawner,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
    link_witnesses: &mut HashMap<erly_symbols::Pid, ProcessLinkWitness>,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) {
    while let Some(idx) = sup.next_pending_start() {
        let id = sup.spec_at(idx).id.clone();
        let result = match starters.get(&id) {
            Some(factory) => {
                match spawn_child_via_scheduler(
                    spawn_child_tx,
                    factory,
                    supervisor_pid,
                    cancel_rx.clone(),
                )
                .await
                {
                    Ok(spawned) => {
                        let SpawnedChild {
                            pid,
                            nested_exit,
                            receipt: _,
                            link_witness,
                        } = spawned;
                        let erly_pid = pid.to_erly();
                        if let Some(control) = nested_exit {
                            tx.register_controlled_exit(erly_pid.clone(), control);
                        }
                        link_witnesses.insert(
                            erly_pid.clone(),
                            link_witness.expect("a started retry passed its ready terminal"),
                        );
                        Ok(erly_pid)
                    }
                    Err(reason) => Err(start_failed(id.clone(), boxed_child_start_error(reason))),
                }
            }
            None => Err(start_failed(id.clone(), "no starter registered".into())),
        };
        // apply_start_result installs the monitor on success or schedules a
        // retry on failure; a Substrate error only fires on scheduler shutdown.
        let _ = sup.apply_start_result(tx, idx, result);
    }
}

/// Start one initial named child: validate, spawn through the seam, register
/// (installs the monitor), then drain any follow-on starts.
#[allow(clippy::too_many_arguments)]
async fn start_initial_child(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &ResidentChildSpawner,
    supervisor_pid: &DreamPid,
    starters: &mut HashMap<Atom, ChildFactory>,
    link_witnesses: &mut HashMap<erly_symbols::Pid, ProcessLinkWitness>,
    spec: ChildSpec,
    factory: ChildFactory,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) -> Result<ReadyProcess, SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    sup.validate_for_start(&spec)?;
    let spawned =
        spawn_child_via_scheduler(spawn_child_tx, &factory, supervisor_pid, cancel_rx.clone())
            .await
            .map_err(|reason| start_failed(spec.id.clone(), boxed_child_start_error(reason)))?;
    let SpawnedChild {
        pid,
        nested_exit,
        receipt: _,
        link_witness,
    } = spawned;
    let link_witness = link_witness.expect("a started child passed its ready terminal");
    if let Some(control) = nested_exit {
        tx.register_controlled_exit(pid.to_erly(), control);
    }
    starters.insert(spec.id.clone(), factory);
    if let Err(error) = sup.register_started_child(tx, spec.clone(), pid.to_erly()) {
        tx.unregister_controlled_exit(&pid.to_erly());
        starters.remove(&spec.id);
        tx.terminate_local(&pid.to_erly());
        return Err(error);
    }
    link_witnesses.insert(pid.to_erly(), link_witness.clone());
    drain_pending_starts(
        sup,
        tx,
        spawn_child_tx,
        supervisor_pid,
        starters,
        link_witnesses,
        cancel_rx,
    )
    .await;
    Ok(ReadyProcess { pid, link_witness })
}

fn operation_error(
    error: SupervisorHostError<dreamvm_node_substrate::SubstrateError>,
) -> SupervisorOperationError {
    match error {
        SupervisorHostError::ChildAlreadyRegistered { id } => {
            SupervisorOperationError::AlreadyPresent { id }
        }
        SupervisorHostError::ChildNotFound { id } => SupervisorOperationError::NotFound { id },
        SupervisorHostError::ChildRunning { id } => SupervisorOperationError::Running { id },
        SupervisorHostError::ChildRestarting { id } => SupervisorOperationError::Restarting { id },
        SupervisorHostError::TerminationInProgress => {
            SupervisorOperationError::TerminationInProgress
        }
        SupervisorHostError::ChildStartFailed { id, source } => {
            let source = match source.downcast::<SupervisorChildStartError>() {
                Ok(source) => *source,
                Err(source) => SupervisorChildStartError::Spawn {
                    source: map_spawn_error(source),
                },
            };
            SupervisorOperationError::StartFailed { id, source }
        }
        other => SupervisorOperationError::Runtime {
            source: Box::new(other),
        },
    }
}

fn discard_removed_starters(
    sup: &SupervisorHost<HostMailbox>,
    starters: &mut HashMap<Atom, ChildFactory>,
) {
    if starters.len() == sup.count_children().specs {
        return;
    }
    let retained: HashSet<_> = sup
        .which_children()
        .into_iter()
        .map(|child| child.id)
        .collect();
    starters.retain(|id, _| retained.contains(id));
}

// These explicit authority references must remain independently borrowed:
// combining them into a cloneable context would obscure which operation may
// spawn, mutate the supervisor, or consume a generation witness.
#[allow(clippy::too_many_arguments)]
async fn restart_stopped_child(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &ResidentChildSpawner,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
    link_witnesses: &mut HashMap<erly_symbols::Pid, ProcessLinkWitness>,
    id: &Atom,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) -> Result<ReadyProcess, SupervisorOperationError> {
    let idx = sup.validate_for_restart(id).map_err(operation_error)?;
    debug_assert_eq!(&sup.spec_at(idx).id, id);
    let factory = starters
        .get(id)
        .ok_or_else(|| SupervisorOperationError::Runtime {
            source: "supervisor lost the retained child factory".into(),
        })?;
    let spawned =
        spawn_child_via_scheduler(spawn_child_tx, factory, supervisor_pid, cancel_rx.clone())
            .await
            .map_err(|source| SupervisorOperationError::StartFailed {
                id: id.clone(),
                source,
            })?;
    let SpawnedChild {
        pid,
        nested_exit,
        receipt: _,
        link_witness,
    } = spawned;
    let link_witness = link_witness.expect("a restarted child passed its ready terminal");
    if let Some(control) = nested_exit {
        tx.register_controlled_exit(pid.to_erly(), control);
    }
    if let Err(error) = sup.register_restarted_child(tx, id, pid.to_erly()) {
        tx.unregister_controlled_exit(&pid.to_erly());
        tx.terminate_local(&pid.to_erly());
        return Err(operation_error(error));
    }
    link_witnesses.insert(pid.to_erly(), link_witness.clone());
    Ok(ReadyProcess { pid, link_witness })
}

/// Drive retries of children whose start failed until they
/// settle or the supervisor exceeds its restart intensity.
///
/// A failed start ([`start_failed`] -> `apply_start_result` Err) marks the child
/// as `restarting`. Each `drive_retries` pass records a restart against the
/// configured intensity and re-queues the child. The loop ends when all starts
/// settle or `drive_retries` reports `MaxRestartIntensityExceeded`, so the
/// configured intensity also bounds the loop.
async fn drive_retries_until_settled(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &ResidentChildSpawner,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
    link_witnesses: &mut HashMap<erly_symbols::Pid, ProcessLinkWitness>,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) -> Result<(), SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    while sup.has_pending_retries() {
        sup.drive_retries(tx)?;
        drain_pending_starts(
            sup,
            tx,
            spawn_child_tx,
            supervisor_pid,
            starters,
            link_witnesses,
            cancel_rx,
        )
        .await;
    }
    Ok(())
}

/// Apply one mailbox event and drive every synchronous consequence until the
/// core needs another child DOWN (or becomes idle again).
///
/// OTP's shutdown loop uses a selective receive. The core preserves unrelated
/// events while that loop is in flight; once the group restart settles, this
/// bridge must replay them before waiting on the mailbox again.
// Keep the core, spawn lane, identity, retained factories, and exact link
// witnesses as distinct authority inputs to this cold orchestration path.
#[allow(clippy::too_many_arguments)]
async fn apply_event_until_blocked(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &ResidentChildSpawner,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
    link_witnesses: &mut HashMap<erly_symbols::Pid, ProcessLinkWitness>,
    event: SubstrateEvent,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) -> Result<(), SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    let mut next = Some(event);
    while let Some(event) = next {
        if let SubstrateEvent::MonitorDown {
            target: erly_node_substrate::MonitorDownTarget::Pid(pid),
            ..
        } = &event
        {
            tx.unregister_controlled_exit(pid);
            link_witnesses.remove(pid);
        }
        sup.handle_event(tx, event)?;
        if sup.has_pending_termination() {
            return Ok(());
        }

        drain_pending_starts(
            sup,
            tx,
            spawn_child_tx,
            supervisor_pid,
            starters,
            link_witnesses,
            cancel_rx,
        )
        .await;
        drive_retries_until_settled(
            sup,
            tx,
            spawn_child_tx,
            supervisor_pid,
            starters,
            link_witnesses,
            cancel_rx,
        )
        .await?;
        if sup.has_pending_termination() {
            return Ok(());
        }
        next = sup.next_buffered();
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TreeExitMode {
    Shutdown,
    Killed,
}

impl TreeExitMode {
    fn from_request(reason: &EtfTerm) -> Self {
        if matches!(reason, EtfTerm::Atom(atom) if atom.as_str() == "kill") {
            Self::Killed
        } else {
            Self::Shutdown
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn final_reason(self) -> DreamTerm {
        match self {
            Self::Shutdown => exit_atom("shutdown"),
            Self::Killed => exit_atom("killed"),
        }
    }
}

/// Exit the supervisor after its owned tree has settled.
///
/// Restart-intensity exhaustion and ordinary parent shutdown expose
/// `shutdown`. A controlled `kill` request exposes `killed`, matching the
/// direct `exit(Pid, kill)` result after the bridge has recursively released
/// the non-linked Rust subtree.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn stop_supervisor(host_op_tx: &RuntimeHostEffects, supervisor_pid: &DreamPid, mode: TreeExitMode) {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let reason = dreamvm_term::OffHeapTerm::detach(&mode.final_reason());
    let _ = host_op_tx.send(HostOp::TerminateLocal {
        pid: supervisor_pid.clone(),
        reason: Some(reason),
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
fn stop_supervisor(host_op_tx: &RuntimeHostEffects, supervisor_pid: &DreamPid, mode: TreeExitMode) {
    let source = match mode {
        TreeExitMode::Shutdown => SelectedNativeExitSource::stop(Atom::known("shutdown")),
        TreeExitMode::Killed => SelectedNativeExitSource::kill(),
    };
    if let Err(source) = host_op_tx.send_selected_native_exit_source(supervisor_pid.clone(), source)
    {
        crate::retire_selected_native_exit_source(source);
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn exit_atom(name: &'static str) -> DreamTerm {
    DreamTerm::atom_indexed(dreamvm_term::AtomIndex::pack(Atom::known(name), 0, 0))
}

/// Terminate the supervisor-owned Rust children in reverse start order.
///
/// Ordinary shutdown applies each child spec's `shutdown` policy, including
/// timeout escalation. A `kill` of a nested supervisor switches the whole
/// remaining subtree to `kill`; the bridge waits for descendants before
/// publishing the nested supervisor's `killed` DOWN. OTP gets that ownership
/// cascade from links. DREAM's Rust trees are monitor-owned, so the private
/// controlled-exit route provides the same no-orphan boundary explicitly.
async fn terminate_surviving_children(
    sup: &SupervisorHost<HostMailbox>,
    inbound_rx: &mut UnboundedReceiver<PendingMessage<SupervisorMailboxTerm>>,
    nested_exit_rx: &mut UnboundedReceiver<EtfTerm>,
    tx: &mut DreamSubstrateTx,
    _atom_table: &AtomTable,
    mut mode: TreeExitMode,
) -> TreeExitMode {
    let children: Vec<(DreamPid, Shutdown)> = sup
        .which_children()
        .into_iter()
        .enumerate()
        .rev()
        .filter_map(|(idx, child)| match child.status {
            ChildStatus::Running(pid) => tx
                .identity_domain()
                .classify_pid(pid, None)
                .ok()
                .map(|pid| (pid, sup.spec_at(idx).shutdown)),
            ChildStatus::Restarting | ChildStatus::NotRunning => None,
        })
        .collect();

    for (pid, shutdown) in children {
        let initial_kill = mode == TreeExitMode::Killed || matches!(shutdown, Shutdown::BrutalKill);
        let initial = if initial_kill {
            EtfTerm::Atom(Atom::known("kill"))
        } else {
            EtfTerm::Atom(Atom::known("shutdown"))
        };
        if tx.exit(pid.to_erly(), initial).is_err() {
            return mode;
        }
        let mut escalated = initial_kill;
        let mut deadline = match (mode, shutdown) {
            (TreeExitMode::Shutdown, Shutdown::Timeout(timeout_ms)) if !escalated => {
                Some(tokio::time::Instant::now() + Duration::from_millis(timeout_ms))
            }
            _ => None,
        };

        // The supervisor installed a pid monitor when it registered the child.
        // Wait for that exact DOWN before terminating the next child. A parent
        // kill can interrupt an in-progress graceful nested shutdown.
        loop {
            enum WaitInput {
                Mailbox(Option<SupervisorMailboxTerm>),
                NestedExit(EtfTerm),
                Timeout,
            }
            let input = match deadline {
                Some(deadline) => tokio::select! {
                    term = inbound_rx.recv() => WaitInput::Mailbox(term.map(PendingMessage::into_inner)),
                    request = nested_exit_rx.recv() => match request {
                        Some(reason) => WaitInput::NestedExit(reason),
                        None => continue,
                    },
                    _ = tokio::time::sleep_until(deadline) => WaitInput::Timeout,
                },
                None => tokio::select! {
                    term = inbound_rx.recv() => WaitInput::Mailbox(term.map(PendingMessage::into_inner)),
                    request = nested_exit_rx.recv() => match request {
                        Some(reason) => WaitInput::NestedExit(reason),
                        None => continue,
                    },
                },
            };
            let dream_term = match input {
                WaitInput::NestedExit(reason)
                    if TreeExitMode::from_request(&reason) == TreeExitMode::Killed =>
                {
                    mode = TreeExitMode::Killed;
                    deadline = None;
                    if !escalated {
                        let _ = tx.exit(pid.to_erly(), EtfTerm::Atom(Atom::known("kill")));
                        escalated = true;
                    }
                    continue;
                }
                WaitInput::NestedExit(_) => continue,
                WaitInput::Timeout => {
                    deadline = None;
                    if !escalated {
                        let _ = tx.exit(pid.to_erly(), EtfTerm::Atom(Atom::known("kill")));
                        escalated = true;
                    }
                    continue;
                }
                WaitInput::Mailbox(Some(term)) => term,
                WaitInput::Mailbox(None) => return mode,
            };
            let Ok(etf) = supervisor_mailbox_to_etf(dream_term) else {
                continue;
            };
            let Some(SubstrateEvent::MonitorDown { target, .. }) = decode_supervisor_event(&etf)
            else {
                continue;
            };
            if matches!(target, erly_node_substrate::MonitorDownTarget::Pid(ref down_pid) if down_pid == &pid.to_erly())
            {
                break;
            }
        }
    }
    mode
}

/// Consume one supervisor mailbox owner into the substrate-neutral event
/// representation. The default runtime preserves its detached-term bridge;
/// selected runtime never reconstructs a raw DREAM term.
fn supervisor_mailbox_to_etf(
    term: SupervisorMailboxTerm,
) -> Result<EtfTerm, dreamvm_etf::EtfError> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        dream_to_etf(term.as_term())
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        owned_to_etf(term)
    }
}

/// Decode one inbound mailbox term into the [`SubstrateEvent`] the supervisor
/// dispatches on: a `{'DOWN', Ref, process, Object, Reason}` child-exit signal
/// (the monitor the supervisor installed on each child) -> `MonitorDown`, or a
/// trapped `{'EXIT', From, Reason}` -> `Exit`. Anything else is ignored.
fn decode_supervisor_event(etf: &EtfTerm) -> Option<SubstrateEvent> {
    let EtfTerm::Tuple(els) = etf else {
        return None;
    };
    match (els.first(), els.len()) {
        (Some(EtfTerm::Atom(tag)), 5) if tag.as_str() == "DOWN" => {
            let EtfTerm::Reference(ref_) = &els[1] else {
                return None;
            };
            let target = try_from_down_object(&els[3])?;
            Some(SubstrateEvent::MonitorDown {
                ref_: ref_.clone(),
                target,
                reason: els[4].clone(),
            })
        }
        (Some(EtfTerm::Atom(tag)), 3) if tag.as_str() == "EXIT" => {
            let EtfTerm::Pid(from) = &els[1] else {
                return None;
            };
            Some(SubstrateEvent::Exit {
                from: from.clone(),
                reason: els[2].clone(),
            })
        }
        _ => None,
    }
}

/// The tokio drive loop: own the substrate + the `SupervisorHost`, start the
/// initial children, then thread each inbound child-exit signal through the
/// core's `handle_event` + the spawn-seam (re)start drain.
#[allow(clippy::too_many_arguments)]
async fn drive(
    mut inbound_rx: UnboundedReceiver<PendingMessage<SupervisorMailboxTerm>>,
    cancel_rx: tokio::sync::watch::Receiver<()>,
    host_op_tx: RuntimeHostEffects,
    spawn_child_tx: ResidentChildSpawner,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    runtime_authority: Arc<dreamvm_sched::ResidentRuntime>,
    supervisor_pid: DreamPid,
    parent: Arc<OnceLock<DreamPid>>,
    mut nested_exit_rx: UnboundedReceiver<EtfTerm>,
    _nested_exit_keepalive: UnboundedSender<EtfTerm>,
    mut command_rx: tokio::sync::mpsc::Receiver<SupervisorCommand>,
    _command_keepalive: tokio::sync::mpsc::Sender<SupervisorCommand>,
    strategy: RestartStrategy,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    startup_tx: tokio::sync::oneshot::Sender<Result<(), SupervisorStartError>>,
) {
    // Keep the host-effect authority + a pid copy for the supervisor's own
    // stop-exit (the drive task can't hold &mut Scheduler); `tx` consumes the
    // authority, so clone before building it.
    let stop_host_op_tx = host_op_tx.clone();
    let sup_pid_for_stop = supervisor_pid.clone();

    let mut tx = host_op_tx.into_substrate(
        Arc::clone(&pid_gen),
        Arc::clone(&atom_table),
        supervisor_pid.clone(),
    );
    let mut sup = SupervisorHost::<HostMailbox>::with_pid(
        supervisor_pid.to_erly(),
        HostMailbox::resident(),
        strategy,
        max_restarts,
        max_seconds,
    );
    // Every named-child strategy accepts auto_shutdown. Keep the error path
    // because the lower core owns validation and may add another constraint
    // later.
    if let Err(error) =
        sup.set_auto_shutdown::<dreamvm_node_substrate::SubstrateError>(auto_shutdown)
    {
        let error = SupervisorStartError::Process {
            source: map_spawn_error(Box::new(error)),
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let cleanup = runtime_authority.fail_initialization_claim(
            dreamvm_process::ExitReason::Abnormal(exit_atom("shutdown")),
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let cleanup = match runtime_authority
            .fail_initialization_claim(SelectedNativeExitSource::stop(Atom::known("shutdown")))
        {
            Ok(cleanup) => Some(cleanup),
            Err(source) => {
                crate::retire_selected_native_exit_source(source);
                None
            }
        };
        if let Some(cleanup) = cleanup {
            cleanup.wait().await;
        }
        let _ = startup_tx.send(Err(error));
        return;
    }
    let mut starters: HashMap<Atom, ChildFactory> = HashMap::new();
    let mut link_witnesses: HashMap<erly_symbols::Pid, ProcessLinkWitness> = HashMap::new();

    // Initial starts, in order (through the scheduler spawn seam).
    for child in children {
        if let Err(error) = start_initial_child(
            &mut sup,
            &mut tx,
            &spawn_child_tx,
            &sup_pid_for_stop,
            &mut starters,
            &mut link_witnesses,
            child.spec,
            child.factory,
            &cancel_rx,
        )
        .await
        {
            let error = initial_start_error(error);
            terminate_surviving_children(
                &sup,
                &mut inbound_rx,
                &mut nested_exit_rx,
                &mut tx,
                &atom_table,
                TreeExitMode::Shutdown,
            )
            .await;
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let cleanup = runtime_authority.fail_initialization_claim(
                dreamvm_process::ExitReason::Abnormal(exit_atom("shutdown")),
            );
            #[cfg(feature = "term-heap-kernel-migration")]
            let cleanup = match runtime_authority
                .fail_initialization_claim(SelectedNativeExitSource::stop(Atom::known("shutdown")))
            {
                Ok(cleanup) => Some(cleanup),
                Err(source) => {
                    crate::retire_selected_native_exit_source(source);
                    None
                }
            };
            if let Some(cleanup) = cleanup {
                cleanup.wait().await;
            }
            let _ = startup_tx.send(Err(error));
            return;
        }
    }
    let _ = sup.take_events();
    if startup_tx.send(Ok(())).is_err() {
        return;
    }
    if !runtime_authority.wait_startup_ready().await {
        return;
    }

    let mut shutdown_deadline = None;
    let mut termination_reply: Option<
        tokio::sync::oneshot::Sender<Result<(), SupervisorOperationError>>,
    > = None;
    loop {
        enum DriveInput {
            Mailbox(Option<SupervisorMailboxTerm>),
            NestedExit(EtfTerm),
            Command(SupervisorCommand),
            Timeout,
        }
        let input = match sup.pending_await() {
            Some(pending)
                if !pending.escalated && matches!(pending.shutdown, Shutdown::Timeout(_)) =>
            {
                let Shutdown::Timeout(timeout_ms) = pending.shutdown else {
                    unreachable!("guard matched timeout shutdown")
                };
                let deadline = match &shutdown_deadline {
                    Some((ref_, deadline)) if ref_ == &pending.mon_ref => *deadline,
                    _ => {
                        let deadline =
                            tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
                        shutdown_deadline = Some((pending.mon_ref.clone(), deadline));
                        deadline
                    }
                };
                tokio::select! {
                    term = inbound_rx.recv() => DriveInput::Mailbox(term.map(PendingMessage::into_inner)),
                    request = nested_exit_rx.recv() => DriveInput::NestedExit(
                        request.expect("supervisor keeps its nested-exit sender alive")
                    ),
                    _ = tokio::time::sleep_until(deadline) => DriveInput::Timeout,
                }
            }
            _ => {
                shutdown_deadline = None;
                tokio::select! {
                    term = inbound_rx.recv() => DriveInput::Mailbox(term.map(PendingMessage::into_inner)),
                    request = nested_exit_rx.recv() => DriveInput::NestedExit(
                        request.expect("supervisor keeps its nested-exit sender alive")
                    ),
                    command = command_rx.recv(), if !sup.has_pending_termination() => {
                        DriveInput::Command(
                            command.expect("supervisor keeps its command sender alive")
                        )
                    },
                }
            }
        };
        let dream_term = match input {
            DriveInput::Timeout => {
                let _ = sup.escalate_in_flight(&mut tx);
                shutdown_deadline = None;
                continue;
            }
            DriveInput::NestedExit(reason) => {
                let mode = TreeExitMode::from_request(&reason);
                let mode = terminate_surviving_children(
                    &sup,
                    &mut inbound_rx,
                    &mut nested_exit_rx,
                    &mut tx,
                    &atom_table,
                    mode,
                )
                .await;
                stop_supervisor(&stop_host_op_tx, &sup_pid_for_stop, mode);
                return;
            }
            DriveInput::Command(command) => {
                match command {
                    SupervisorCommand::Start { child, reply } => {
                        let result = start_initial_child(
                            &mut sup,
                            &mut tx,
                            &spawn_child_tx,
                            &sup_pid_for_stop,
                            &mut starters,
                            &mut link_witnesses,
                            child.spec,
                            child.factory,
                            &cancel_rx,
                        )
                        .await
                        .map_err(operation_error);
                        let _ = reply.send(result);
                    }
                    SupervisorCommand::Terminate { id, reply } => {
                        match sup
                            .request_terminate_child(&mut tx, &id)
                            .map_err(operation_error)
                        {
                            Ok(()) if sup.has_pending_termination() => {
                                termination_reply = Some(reply);
                            }
                            result => {
                                discard_removed_starters(&sup, &mut starters);
                                let _ = reply.send(result);
                            }
                        }
                    }
                    SupervisorCommand::Restart { id, reply } => {
                        let result = restart_stopped_child(
                            &mut sup,
                            &mut tx,
                            &spawn_child_tx,
                            &sup_pid_for_stop,
                            &starters,
                            &mut link_witnesses,
                            &id,
                            &cancel_rx,
                        )
                        .await;
                        let _ = reply.send(result);
                    }
                    SupervisorCommand::Delete { id, reply } => {
                        let result = sup.delete_child(&mut tx, &id).map_err(operation_error);
                        if result.is_ok() {
                            starters.remove(&id);
                        }
                        let _ = reply.send(result);
                    }
                    SupervisorCommand::Children { reply } => {
                        let _ = reply.send(SupervisorChildren {
                            children: sup.which_children(),
                            link_witnesses: link_witnesses.clone(),
                        });
                    }
                    SupervisorCommand::ChildCounts { reply } => {
                        let _ = reply.send(sup.count_children());
                    }
                }
                continue;
            }
            DriveInput::Mailbox(Some(term)) => term,
            DriveInput::Mailbox(None) => return,
        };
        let Ok(etf) = supervisor_mailbox_to_etf(dream_term) else {
            continue;
        };
        let Some(event) = decode_supervisor_event(&etf) else {
            continue;
        };

        // A nested supervisor receives its exact parent's shutdown as a
        // trapped EXIT. Unknown EXIT senders remain ordinary supervisor events
        // and are ignored by the core, matching supervisor.erl.
        if let SubstrateEvent::Exit { from, .. } = &event
            && parent.get().is_some_and(|parent| parent.to_erly() == *from)
        {
            let mode = terminate_surviving_children(
                &sup,
                &mut inbound_rx,
                &mut nested_exit_rx,
                &mut tx,
                &atom_table,
                TreeExitMode::Shutdown,
            )
            .await;
            stop_supervisor(&stop_host_op_tx, &sup_pid_for_stop, mode);
            return;
        }

        // A child DOWN either restarts or, if starts keep failing and exhaust
        // restart intensity, stops the supervisor. `handle_event` reports an
        // immediate intensity or auto_shutdown stop; the retry drive reports a
        // deferred start-failure stop.
        let result = apply_event_until_blocked(
            &mut sup,
            &mut tx,
            &spawn_child_tx,
            &sup_pid_for_stop,
            &starters,
            &mut link_witnesses,
            event,
            &cancel_rx,
        )
        .await;
        let _ = sup.take_events();
        discard_removed_starters(&sup, &mut starters);
        let stop = match result {
            Ok(()) => false,
            Err(error) => {
                if let Some(reply) = termination_reply.take() {
                    let _ = reply.send(Err(operation_error(error)));
                }
                true
            }
        };
        if !sup.has_pending_termination()
            && let Some(reply) = termination_reply.take()
        {
            let _ = reply.send(Ok(()));
        }
        if stop {
            tracing::warn!("supervisor: stopping (restart intensity / auto_shutdown)");
            let mode = terminate_surviving_children(
                &sup,
                &mut inbound_rx,
                &mut nested_exit_rx,
                &mut tx,
                &atom_table,
                TreeExitMode::Shutdown,
            )
            .await;
            stop_supervisor(&stop_host_op_tx, &sup_pid_for_stop, mode);
            return;
        }
    }
}
