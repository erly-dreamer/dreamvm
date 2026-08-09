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
//! the scheduler's mutable process table. Each start therefore sends a
//! [`SpawnChildRequest`] to the scheduler and waits off the scheduler thread for
//! the pid and initialization acknowledgement. The scheduler remains free to
//! run and answer the request.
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
use std::sync::mpsc::Sender as StdSender;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{
    DreamSubstrateTx, HostExitControl, HostMailbox, HostOp, HostOpSender, SubstrateError,
};
use dreamvm_process::{ExitReason, PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_rust_process::{RustProcess, spawn_rust_process};
use dreamvm_sched::{ChildSpawnError, Scheduler, SpawnChildLease, SpawnChildRequest};
use dreamvm_term::{Pid as DreamPid, Term as DreamTerm};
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

use crate::node::{SpawnError, map_spawn_error};
use crate::process_tier::InitAck;
use crate::supervisor_spec::{
    Child, SupervisorChildStartError, SupervisorOperationError, SupervisorStartError,
};

pub(crate) type DynamicChildLowerer =
    Arc<dyn Fn(Child) -> Result<SupervisedChildSpec, SupervisorOperationError> + Send + Sync>;

const SUPERVISOR_COMMAND_CAPACITY: usize = 32;

enum SupervisorCommand {
    Start {
        child: SupervisedChildSpec,
        reply: tokio::sync::oneshot::Sender<Result<DreamPid, SupervisorOperationError>>,
    },
    Terminate {
        id: Atom,
        reply: tokio::sync::oneshot::Sender<Result<(), SupervisorOperationError>>,
    },
    Restart {
        id: Atom,
        reply: tokio::sync::oneshot::Sender<Result<DreamPid, SupervisorOperationError>>,
    },
    Delete {
        id: Atom,
        reply: tokio::sync::oneshot::Sender<Result<(), SupervisorOperationError>>,
    },
    Children {
        reply: tokio::sync::oneshot::Sender<Vec<WhichChild>>,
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
    ) -> Result<DreamPid, SupervisorOperationError> {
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
    ) -> Result<DreamPid, SupervisorOperationError> {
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
    ) -> Result<DreamPid, SupervisorOperationError> {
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
    ) -> Result<DreamPid, SupervisorOperationError> {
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

    pub(crate) async fn children(&self) -> Result<Vec<WhichChild>, SupervisorOperationError> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx
            .send(SupervisorCommand::Children { reply })
            .await
            .map_err(|_| SupervisorOperationError::Stopped)?;
        result.await.map_err(|_| SupervisorOperationError::Stopped)
    }

    pub(crate) fn children_blocking(&self) -> Result<Vec<WhichChild>, SupervisorOperationError> {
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
    pub(crate) fn pid(&self) -> &DreamPid {
        &self.pid
    }

    pub(crate) fn into_pid(self) -> DreamPid {
        self.pid
    }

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
    lease: Option<SpawnChildLease>,
}

impl SpawnedChild {
    fn claim(&mut self) {
        if let Some(lease) = self.lease.take() {
            debug_assert_eq!(lease.pid(), &self.pid);
            let _ = lease.claim();
        }
    }
}

/// A factory that spawns one instance of a supervised child on the scheduler
/// thread, returning its pid, optional init acknowledgement, or a typed start
/// failure.
///
/// Called once per (re)start -- for a gen_server child the body is
/// `spawn_gen_server::<ChildG>(sched, name, args, &runtime)`. `Fn` (not
/// `FnOnce`) so the supervisor can call it again on every restart; `Send + Sync`
/// so it can ride the [`SpawnChildRequest`] to the scheduler thread. The error is
/// [`ChildSpawnError`] (erly's `StartError` shape) so a child `init` failure
/// flows back as a typed start error rather than a crash or a lossy string.
pub type ChildFactory =
    Arc<dyn Fn(&mut Scheduler) -> Result<StartedChild, ChildSpawnError> + Send + Sync>;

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
/// Its `ProcessTable` pid is the supervisor's `self_pid`, so the `{'DOWN', ...}`
/// signals from monitored children (the monitors are established FROM this pid)
/// land in this process's mailbox; the scheduler drives them through
/// [`Self::handle_message`], which forwards each to the drive task. On exit
/// `Drop` closes the inbound channel and the drive loop ends.
pub struct SupervisedSupervisor {
    inbound_tx: UnboundedSender<PendingMessage<dreamvm_term::OffHeapTerm>>,
    pending: PendingMessageTracker,
    _cancel_tx: tokio::sync::watch::Sender<()>,
}

/// The receiver half of the inbound bridge, handed to the drive task.
struct SupervisorInbound {
    rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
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

    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self
            .inbound_tx
            .send(self.pending.track(dreamvm_term::OffHeapTerm::detach(&msg)));
        Vec::new()
    }
}

/// Spawn a supervised `one_for_one` tree over DREAM's substrate and return the
/// supervisor's pid.
///
/// `max_restarts` / `max_seconds` are the OTP restart-intensity bounds.
/// `auto_shutdown` is the OTP-24 `auto_shutdown` flag (`never` for the
/// classic behaviour). `children` are the initial children, started in order at
/// spawn. `name`, if `Some`, registers the supervisor under that name.
///
/// The children are started asynchronously by the drive task (each through the
/// scheduler spawn seam), so this returns as soon as the supervisor process is
/// installed; a caller polling the scheduler drives the initial child spawns.
/// Application code uses [`SupervisorSpec`](crate::SupervisorSpec), whose
/// strategy builder also reaches the group-restart driver.
///
/// A `name` collision fails the start with the OTP `{already_started, Pid}`
/// reason (the minted pid is torn down) -- a silently unregistered supervisor
/// would let callers-by-name reach the OLD process.
///
/// # Errors
///
/// Returns `Err(GenServerError::Substrate(SubstrateError::ProcessLimitReached))`
/// when the scheduler's process table has no slot left to mint the
/// supervisor's own pid. Returns `Err(GenServerError::InitFailed { reason })`
/// when `name` is `Some` and that name is already registered; `reason` is
/// the OTP `{already_started, Pid | undefined}` tuple, and the pid minted for
/// this call is torn down before the error returns.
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
    spawn_supervisor_initializing(
        sched,
        name,
        RestartStrategy::OneForOne,
        max_restarts,
        max_seconds,
        auto_shutdown,
        children,
        runtime,
        dreamvm_process::PendingWorkLimits::new(),
        None,
    )
    .map(StartedSupervisor::into_pid)
}

/// Install a supervisor process and return its initial-children handshake.
///
/// Application-facing starts wait on the returned acknowledgement off the
/// scheduler thread. The raw [`spawn_supervisor`] wrapper retains its historical
/// scheduler-level behavior for focused runtime integrations.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_supervisor_initializing(
    sched: &mut Scheduler,
    name: Option<Atom>,
    strategy: RestartStrategy,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    runtime: &Handle,
    pending_work_limits: dreamvm_process::PendingWorkLimits,
    dynamic_lowerer: Option<DynamicChildLowerer>,
) -> Result<StartedSupervisor, GenServerError<SubstrateError>> {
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
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let (supervisor_pid, host) = spawn_rust_process(supervised, opts, sched.process_table_mut())
        .map_err(|_| GenServerError::Substrate(SubstrateError::ProcessLimitReached))?;

    // OTP supervisors set process_flag(trap_exit, true): a linked child's exit
    // arrives as a signal the supervisor decides on, not a kill.
    if let Some(proc) = sched.process_table_mut().get_mut(&supervisor_pid) {
        proc.flags.trap_exit = true;
    }

    if let Some(name) = name {
        let name_idx = dreamvm_term::AtomIndex::pack(name, 0, 0);
        if sched
            .process_table_mut()
            .register_name(name_idx.clone(), supervisor_pid.clone())
            .is_err()
        {
            let holder = match sched.process_table().whereis_name(&name_idx) {
                Some(dreamvm_process::RegName::Pid(p)) => erly_etf::Term::Pid(p.to_erly()),
                _ => erly_etf::Term::Atom(Atom::known("undefined")),
            };
            sched.terminate_process(&supervisor_pid, dreamvm_process::ExitReason::Normal);
            return Err(GenServerError::InitFailed {
                reason: erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("already_started")),
                    holder,
                ]),
            });
        }
    }

    sched.install_rust_host(Box::new(host), "supervisor");

    let host_op_tx = sched.host_op_sender();
    let spawn_child_tx = sched.spawn_child_sender();
    let pid_gen = sched.arc_pid_gen();
    let atom_table = sched.arc_atom_table();

    // A panic in the supervisor drive exits its pid abnormally.
    let exit_route = Some(crate::supervise::HostExitRoute::new(
        supervisor_pid.clone(),
        host_op_tx.clone(),
    ));
    crate::supervise::spawn_supervised(
        runtime,
        "supervisor",
        exit_route,
        drive(
            inbound.rx,
            inbound.cancel_rx,
            host_op_tx,
            spawn_child_tx,
            pid_gen,
            atom_table,
            supervisor_pid.clone(),
            Arc::clone(&parent),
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

    Ok(StartedSupervisor {
        pid: supervisor_pid,
        init: startup_rx,
        parent,
        nested_exit,
        control,
    })
}

/// Spawn one child on the scheduler thread via the [`SpawnChildRequest`]
/// round-trip.
///
/// The request and both initialization handshakes are awaitable. The returned
/// lease stays armed until initialization succeeds, so cancelling the
/// supervisor drive task reaps a child that has not joined the tree.
async fn spawn_child_via_scheduler(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    factory: &ChildFactory,
    supervisor_pid: &DreamPid,
    mut cancel_rx: tokio::sync::watch::Receiver<()>,
) -> Result<SpawnedChild, SupervisorChildStartError> {
    let factory = Arc::clone(factory);
    let supervisor_pid = supervisor_pid.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (request, reply) = SpawnChildRequest::new_async(Box::new(move |sched| {
        let started = factory(sched)?;
        started.set_nested_parent(supervisor_pid.clone());
        let pid = started.pid.clone();
        // Returning the pid is what gives the request an armed cleanup lease.
        // If the drive task vanished, the failed handoff must not turn a
        // successfully created process into a bare factory error.
        let _ = started_tx.send(started);
        Ok(pid)
    }));
    if spawn_child_tx.send(request).is_err() {
        return Err(SupervisorChildStartError::Spawn {
            source: SpawnError::VmStopped,
        });
    }
    let lease = tokio::select! {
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
    let pid = lease.pid().clone();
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
    let mut spawned = SpawnedChild {
        pid: pid.clone(),
        nested_exit: started.nested_exit,
        lease: Some(lease),
    };
    let Some(init) = started.init else {
        spawned.claim();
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
                Ok(InitAck::Failed(reason)) => Err(SupervisorChildStartError::Spawn {
                    source: SpawnError::InitFailed { reason },
                }),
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
    spawned.claim();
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

fn terminate_child_via_scheduler_blocking(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    pid: DreamPid,
) -> Result<(), ChildSpawnError> {
    terminate_process_via_scheduler_blocking(spawn_child_tx, pid, ExitReason::Kill)
}

async fn terminate_child_via_scheduler(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    pid: DreamPid,
) -> Result<(), ChildSpawnError> {
    let spawn_child_tx = spawn_child_tx.clone();
    tokio::task::spawn_blocking(move || {
        terminate_child_via_scheduler_blocking(&spawn_child_tx, pid)
    })
    .await
    .map_err(|source| -> ChildSpawnError { Box::new(source) })?
}

async fn terminate_initial_supervisor_via_scheduler(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    pid: DreamPid,
) -> Result<(), ChildSpawnError> {
    let spawn_child_tx = spawn_child_tx.clone();
    tokio::task::spawn_blocking(move || {
        terminate_process_via_scheduler_blocking(
            &spawn_child_tx,
            pid,
            ExitReason::Abnormal(exit_atom("shutdown")),
        )
    })
    .await
    .map_err(|source| -> ChildSpawnError { Box::new(source) })?
}

fn terminate_process_via_scheduler_blocking(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    pid: DreamPid,
    reason: ExitReason,
) -> Result<(), ChildSpawnError> {
    let reason = match reason {
        ExitReason::Normal => None,
        ExitReason::Kill => Some((true, None)),
        ExitReason::Abnormal(term) => Some((false, Some(dreamvm_term::OffHeapTerm::detach(&term)))),
    };
    let request_pid = pid.clone();
    let (request, reply_rx) = SpawnChildRequest::new_blocking(Box::new(move |sched| {
        let reason = match reason {
            None => ExitReason::Normal,
            Some((true, _)) => ExitReason::Kill,
            Some((false, Some(term))) => ExitReason::Abnormal(term.into_term()),
            Some((false, None)) => unreachable!("abnormal exit carries a reason"),
        };
        sched.terminate_process(&request_pid, reason);
        Ok(request_pid)
    }));
    spawn_child_tx
        .send(request)
        .map_err(|_| -> ChildSpawnError { "scheduler closed while stopping child".into() })?;
    let lease = reply_rx
        .recv()
        .map_err(|_| -> ChildSpawnError { "scheduler dropped child-stop reply".into() })??;
    let _ = lease.claim();
    Ok(())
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
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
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
                        if let Some(control) = spawned.nested_exit {
                            tx.register_controlled_exit(spawned.pid.to_erly(), control);
                        }
                        Ok(spawned.pid.to_erly())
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
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    supervisor_pid: &DreamPid,
    starters: &mut HashMap<Atom, ChildFactory>,
    spec: ChildSpec,
    factory: ChildFactory,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) -> Result<DreamPid, SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    sup.validate_for_start(&spec)?;
    let spawned =
        spawn_child_via_scheduler(spawn_child_tx, &factory, supervisor_pid, cancel_rx.clone())
            .await
            .map_err(|reason| start_failed(spec.id.clone(), boxed_child_start_error(reason)))?;
    let pid = spawned.pid;
    if let Some(control) = spawned.nested_exit {
        tx.register_controlled_exit(pid.to_erly(), control);
    }
    starters.insert(spec.id.clone(), factory);
    if let Err(error) = sup.register_started_child(tx, spec.clone(), pid.to_erly()) {
        tx.unregister_controlled_exit(&pid.to_erly());
        starters.remove(&spec.id);
        let _ = terminate_child_via_scheduler(spawn_child_tx, pid).await;
        return Err(error);
    }
    drain_pending_starts(sup, tx, spawn_child_tx, supervisor_pid, starters, cancel_rx).await;
    Ok(pid)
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

async fn restart_stopped_child(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
    id: &Atom,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) -> Result<DreamPid, SupervisorOperationError> {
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
    let pid = spawned.pid;
    if let Some(control) = spawned.nested_exit {
        tx.register_controlled_exit(pid.to_erly(), control);
    }
    if let Err(error) = sup.register_restarted_child(tx, id, pid.to_erly()) {
        tx.unregister_controlled_exit(&pid.to_erly());
        let _ = terminate_child_via_scheduler(spawn_child_tx, pid).await;
        return Err(operation_error(error));
    }
    Ok(pid)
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
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
    cancel_rx: &tokio::sync::watch::Receiver<()>,
) -> Result<(), SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    while sup.has_pending_retries() {
        sup.drive_retries(tx)?;
        drain_pending_starts(sup, tx, spawn_child_tx, supervisor_pid, starters, cancel_rx).await;
    }
    Ok(())
}

/// Apply one mailbox event and drive every synchronous consequence until the
/// core needs another child DOWN (or becomes idle again).
///
/// OTP's shutdown loop uses a selective receive. The core preserves unrelated
/// events while that loop is in flight; once the group restart settles, this
/// bridge must replay them before waiting on the mailbox again.
async fn apply_event_until_blocked(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    supervisor_pid: &DreamPid,
    starters: &HashMap<Atom, ChildFactory>,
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
        }
        sup.handle_event(tx, event)?;
        if sup.has_pending_termination() {
            return Ok(());
        }

        drain_pending_starts(sup, tx, spawn_child_tx, supervisor_pid, starters, cancel_rx).await;
        drive_retries_until_settled(sup, tx, spawn_child_tx, supervisor_pid, starters, cancel_rx)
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
fn stop_supervisor(host_op_tx: &HostOpSender, supervisor_pid: &DreamPid, mode: TreeExitMode) {
    let _ = host_op_tx.send(HostOp::TerminateLocal {
        pid: supervisor_pid.clone(),
        reason: Some(dreamvm_term::OffHeapTerm::detach(&mode.final_reason())),
    });
}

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
    inbound_rx: &mut UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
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
                Mailbox(Option<dreamvm_term::OffHeapTerm>),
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
            let Ok(etf) = dream_to_etf(dream_term.as_term()) else {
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
    mut inbound_rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
    cancel_rx: tokio::sync::watch::Receiver<()>,
    host_op_tx: HostOpSender,
    spawn_child_tx: StdSender<SpawnChildRequest>,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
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
    // Keep the raw HostOp sender + a pid copy for the supervisor's own
    // stop-exit (the drive task can't hold &mut Scheduler); `tx` consumes the
    // sender, so clone before building it.
    let stop_host_op_tx = host_op_tx.clone();
    let sup_pid_for_stop = supervisor_pid.clone();

    let mut tx = DreamSubstrateTx::with_self_pid(
        host_op_tx,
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
        let _ = terminate_initial_supervisor_via_scheduler(&spawn_child_tx, sup_pid_for_stop).await;
        let _ = startup_tx.send(Err(error));
        return;
    }
    let mut starters: HashMap<Atom, ChildFactory> = HashMap::new();

    // Initial starts, in order (through the scheduler spawn seam).
    for child in children {
        if let Err(error) = start_initial_child(
            &mut sup,
            &mut tx,
            &spawn_child_tx,
            &sup_pid_for_stop,
            &mut starters,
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
            let _ =
                terminate_initial_supervisor_via_scheduler(&spawn_child_tx, sup_pid_for_stop).await;
            let _ = startup_tx.send(Err(error));
            return;
        }
    }
    let _ = sup.take_events();
    let _ = startup_tx.send(Ok(()));

    let mut shutdown_deadline = None;
    let mut termination_reply: Option<
        tokio::sync::oneshot::Sender<Result<(), SupervisorOperationError>>,
    > = None;
    loop {
        enum DriveInput {
            Mailbox(Option<dreamvm_term::OffHeapTerm>),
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
                        let _ = reply.send(sup.which_children());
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
        let Ok(etf) = dream_to_etf(dream_term.as_term()) else {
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
