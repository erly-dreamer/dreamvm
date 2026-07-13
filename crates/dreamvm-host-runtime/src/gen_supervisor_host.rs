//! Run an OTP-style supervisor over Rust children.
//!
//! This module connects `erly-supervisor-host-core`'s substrate-generic
//! [`SupervisorHost`] to DREAM's [`DreamSubstrateTx`]. The bridge supports
//! `one_for_one` trees, restart types, shutdown escalation, `auto_shutdown`,
//! and restart intensity.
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
//!   children, and applies subsequent exits and restarts through the same spawn
//!   seam.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver as StdReceiver, Sender as StdSender};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostMailbox, HostOp, HostOpSender, SubstrateError};
use dreamvm_process::{ExitReason, PidGenerator, SpawnOpts};
use dreamvm_rust_process::{RustProcess, spawn_rust_process};
use dreamvm_sched::{ChildSpawnError, Scheduler, SpawnChildRequest};
use dreamvm_term::Term as DreamTerm;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::GenServerError;
use erly_node_substrate::{SubstrateEvent, try_from_down_object};
use erly_supervisor_host_core::{
    AutoShutdown, ChildSpec, ChildStatus, RestartStrategy, Shutdown, SupervisorHost,
    SupervisorHostError,
};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::process_tier::InitAck;
use crate::supervisor_spec::{SupervisorChildStartError, SupervisorStartError};

/// One child instance created by a [`ChildFactory`].
///
/// Most host children finish initialization inside their scheduler-side start
/// function and use [`Self::ready`]. Process-home children start their body on
/// a fiber, Tokio task, or OS thread, so they carry an init acknowledgement for
/// the supervisor drive task to await off the scheduler thread.
pub struct StartedChild {
    pid: ErlPid,
    init: Option<ChildInitialization>,
}

enum ChildInitialization {
    Process(StdReceiver<InitAck>, Option<Duration>),
    Supervisor(StdReceiver<Result<(), SupervisorStartError>>),
}

impl StartedChild {
    /// A child whose start function has already completed initialization.
    pub fn ready(pid: ErlPid) -> Self {
        Self { pid, init: None }
    }

    pub(crate) fn initializing(
        pid: ErlPid,
        init: StdReceiver<InitAck>,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            pid,
            init: Some(ChildInitialization::Process(init, timeout)),
        }
    }
}

/// A supervisor process plus the drive task's initial-children acknowledgement.
///
/// The scheduler-side spawn returns this immediately so the scheduler can keep
/// running. The off-scheduler caller then waits for `init`, while the drive task
/// uses the scheduler child-spawn seam to start each child in order.
pub(crate) struct StartedSupervisor {
    pid: ErlPid,
    init: StdReceiver<Result<(), SupervisorStartError>>,
}

impl StartedSupervisor {
    pub(crate) fn pid(&self) -> &ErlPid {
        &self.pid
    }

    pub(crate) fn into_pid(self) -> ErlPid {
        self.pid
    }

    pub(crate) fn into_child(self) -> StartedChild {
        StartedChild {
            pid: self.pid,
            init: Some(ChildInitialization::Supervisor(self.init)),
        }
    }

    pub(crate) fn wait(self) -> Result<ErlPid, SupervisorStartError> {
        match self.init.recv() {
            Ok(Ok(())) => Ok(self.pid),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(SupervisorStartError::AcknowledgementLost),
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
    inbound_tx: UnboundedSender<DreamTerm>,
}

/// The receiver half of the inbound bridge, handed to the drive task.
struct SupervisorInbound {
    rx: UnboundedReceiver<DreamTerm>,
}

impl SupervisedSupervisor {
    fn new() -> (Self, SupervisorInbound) {
        let (inbound_tx, rx) = unbounded_channel::<DreamTerm>();
        (Self { inbound_tx }, SupervisorInbound { rx })
    }
}

impl Drop for SupervisedSupervisor {
    fn drop(&mut self) {
        // Dropping the only sender ends the drive task's `recv().await`.
    }
}

impl RustProcess for SupervisedSupervisor {
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self.inbound_tx.send(msg);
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
///
/// A `name` collision fails the start with the OTP `{already_started, Pid}`
/// reason (the minted pid is torn down) -- a silently unregistered supervisor
/// would let callers-by-name reach the OLD process.
#[allow(clippy::too_many_arguments)]
pub fn spawn_supervisor(
    sched: &mut Scheduler,
    name: Option<Atom>,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    runtime: &Handle,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    spawn_supervisor_initializing(
        sched,
        name,
        max_restarts,
        max_seconds,
        auto_shutdown,
        children,
        runtime,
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
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    runtime: &Handle,
) -> Result<StartedSupervisor, GenServerError<SubstrateError>> {
    let (supervised, inbound) = SupervisedSupervisor::new();
    let (startup_tx, startup_rx) = std::sync::mpsc::channel();
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut());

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
                Some(dreamvm_process::RegName::Pid(p)) => erly_etf::Term::Pid(p.clone()),
                _ => erly_etf::Term::Atom(Atom::known("undefined")),
            };
            sched
                .process_table_mut()
                .exit_process(&supervisor_pid, dreamvm_process::ExitReason::Normal);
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
    let exit_route = Some(crate::supervise::HostExitRoute {
        pid: supervisor_pid.clone(),
        host_op_tx: host_op_tx.clone(),
    });
    crate::supervise::spawn_supervised(
        runtime,
        "supervisor",
        exit_route,
        drive(
            inbound.rx,
            host_op_tx,
            spawn_child_tx,
            pid_gen,
            atom_table,
            supervisor_pid.clone(),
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
    })
}

/// Spawn one child on the scheduler thread via the [`SpawnChildRequest`]
/// round-trip.
///
/// The standard-channel waits run on Tokio's blocking pool. This matters for a
/// nested supervisor: its parent waits for the nested tree's acknowledgement,
/// while that nested tree needs an ordinary Tokio worker to drive its own
/// starts. Blocking an ordinary worker here can deadlock a single-worker
/// runtime and can exhaust a larger pool with sufficiently deep nesting.
async fn spawn_child_via_scheduler(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    factory: &ChildFactory,
) -> Result<ErlPid, SupervisorChildStartError> {
    let factory = Arc::clone(factory);
    let spawn_child_tx = spawn_child_tx.clone();
    tokio::task::spawn_blocking(move || {
        spawn_child_via_scheduler_blocking(&spawn_child_tx, &factory)
    })
    .await
    .map_err(|source| SupervisorChildStartError::Spawn {
        source: Box::new(source),
    })?
}

fn spawn_child_via_scheduler_blocking(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    factory: &ChildFactory,
) -> Result<ErlPid, SupervisorChildStartError> {
    let factory = Arc::clone(factory);
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let request = SpawnChildRequest {
        factory: Box::new(move |sched| {
            let started = factory(sched)?;
            let pid = started.pid.clone();
            started_tx.send(started).map_err(|_| -> ChildSpawnError {
                "supervisor stopped during child start".into()
            })?;
            Ok(pid)
        }),
        reply: reply_tx,
    };
    if spawn_child_tx.send(request).is_err() {
        return Err(SupervisorChildStartError::Spawn {
            source: "scheduler spawn-child channel closed".into(),
        });
    }
    let pid = reply_rx
        .recv()
        .unwrap_or_else(|_| Err("scheduler dropped the spawn-child reply".into()))
        .map_err(|source| SupervisorChildStartError::Spawn { source })?;
    let started = started_rx
        .recv()
        .map_err(|_| SupervisorChildStartError::AcknowledgementLost)?;
    let Some(init) = started.init else {
        return Ok(pid);
    };

    match init {
        ChildInitialization::Process(init, timeout) => {
            let ack = match timeout {
                Some(timeout) => init.recv_timeout(timeout).map_err(|error| match error {
                    std::sync::mpsc::RecvTimeoutError::Timeout => {
                        SupervisorChildStartError::InitTimeout { timeout }
                    }
                    std::sync::mpsc::RecvTimeoutError::Disconnected => {
                        SupervisorChildStartError::AcknowledgementLost
                    }
                }),
                None => init
                    .recv()
                    .map_err(|_| SupervisorChildStartError::AcknowledgementLost),
            };
            match ack {
                Ok(InitAck::Ready) => Ok(pid),
                Ok(InitAck::Failed(reason)) => {
                    let _ = terminate_child_via_scheduler_blocking(spawn_child_tx, pid);
                    Err(SupervisorChildStartError::InitFailed { reason })
                }
                Err(error) => {
                    let _ = terminate_child_via_scheduler_blocking(spawn_child_tx, pid);
                    Err(error)
                }
            }
        }
        ChildInitialization::Supervisor(init) => match init.recv() {
            Ok(Ok(())) => Ok(pid),
            Ok(Err(source)) => Err(SupervisorChildStartError::NestedSupervisor {
                source: Box::new(source),
            }),
            Err(_) => {
                let _ = terminate_child_via_scheduler_blocking(spawn_child_tx, pid);
                Err(SupervisorChildStartError::AcknowledgementLost)
            }
        },
    }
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
                Err(source) => SupervisorChildStartError::Spawn { source },
            };
            SupervisorStartError::InitialChild { id, source }
        }
        other => SupervisorStartError::Process {
            source: Box::new(other),
        },
    }
}

fn terminate_child_via_scheduler_blocking(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    pid: ErlPid,
) -> Result<(), ChildSpawnError> {
    terminate_process_via_scheduler_blocking(spawn_child_tx, pid, ExitReason::Kill)
}

async fn terminate_child_via_scheduler(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    pid: ErlPid,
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
    pid: ErlPid,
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
    pid: ErlPid,
    reason: ExitReason,
) -> Result<(), ChildSpawnError> {
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let request_pid = pid.clone();
    spawn_child_tx
        .send(SpawnChildRequest {
            factory: Box::new(move |sched| {
                sched.process_table_mut().exit_process(&request_pid, reason);
                Ok(request_pid)
            }),
            reply: reply_tx,
        })
        .map_err(|_| -> ChildSpawnError { "scheduler closed while stopping child".into() })?;
    reply_rx
        .recv()
        .map_err(|_| -> ChildSpawnError { "scheduler dropped child-stop reply".into() })??;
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
    starters: &HashMap<Atom, ChildFactory>,
) {
    while let Some(idx) = sup.next_pending_start() {
        let id = sup.spec_at(idx).id.clone();
        let result = match starters.get(&id) {
            Some(factory) => spawn_child_via_scheduler(spawn_child_tx, factory)
                .await
                .map_err(|reason| start_failed(id.clone(), boxed_child_start_error(reason))),
            None => Err(start_failed(id.clone(), "no starter registered".into())),
        };
        // apply_start_result installs the monitor on success or schedules a
        // retry on failure; a Substrate error only fires on scheduler shutdown.
        let _ = sup.apply_start_result(tx, idx, result);
    }
}

/// Start one initial named child: validate, spawn through the seam, register
/// (installs the monitor), then drain any follow-on starts.
async fn start_initial_child(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    starters: &mut HashMap<Atom, ChildFactory>,
    spec: ChildSpec,
    factory: ChildFactory,
) -> Result<(), SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    sup.validate_for_start(&spec)?;
    let pid = spawn_child_via_scheduler(spawn_child_tx, &factory)
        .await
        .map_err(|reason| start_failed(spec.id.clone(), boxed_child_start_error(reason)))?;
    starters.insert(spec.id.clone(), factory);
    if let Err(error) = sup.register_started_child(tx, spec.clone(), pid.clone()) {
        starters.remove(&spec.id);
        let _ = terminate_child_via_scheduler(spawn_child_tx, pid).await;
        return Err(error);
    }
    drain_pending_starts(sup, tx, spawn_child_tx, starters).await;
    Ok(())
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
    starters: &HashMap<Atom, ChildFactory>,
) -> Result<(), SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    while sup.has_pending_retries() {
        sup.drive_retries(tx)?;
        drain_pending_starts(sup, tx, spawn_child_tx, starters).await;
    }
    Ok(())
}

/// Exit the supervisor with OTP's externally observable `shutdown` reason.
///
/// Restart-intensity exhaustion is reported as `reached_max_restart_intensity`
/// by OTP's supervisor report, but `supervisor.erl` returns `{stop, shutdown,
/// State}` to `gen_server`; linked and monitoring peers therefore observe bare
/// `shutdown`. `auto_shutdown` uses the same stop reason.
fn stop_supervisor(host_op_tx: &HostOpSender, supervisor_pid: &ErlPid) {
    let reason = exit_atom("shutdown");
    let _ = host_op_tx.send(HostOp::TerminateLocal {
        pid: supervisor_pid.clone(),
        reason: Some(reason),
    });
}

fn exit_atom(name: &'static str) -> DreamTerm {
    DreamTerm::atom_indexed(dreamvm_term::AtomIndex::pack(Atom::known(name), 0, 0))
}

/// Terminate the supervisor-owned Rust children in reverse start order.
///
/// OTP's `supervisor:terminate/2` walks the child list in reverse and waits for
/// each child before moving to the previous one. A DREAM Rust host needs a
/// scheduler-owned table teardown rather than a trappable mailbox EXIT: the
/// teardown forwards the exact reason through `RustProcess::handle_exit`, then
/// fires the monitor DOWN which releases this off-scheduler loop. This keeps
/// child callbacks off the scheduler while preserving the externally visible
/// `shutdown` / `killed` reasons.
async fn terminate_surviving_children(
    sup: &SupervisorHost<HostMailbox>,
    inbound_rx: &mut UnboundedReceiver<DreamTerm>,
    host_op_tx: &HostOpSender,
    atom_table: &AtomTable,
) {
    let children: Vec<(ErlPid, Shutdown)> = sup
        .which_children()
        .into_iter()
        .enumerate()
        .rev()
        .filter_map(|(idx, child)| match child.status {
            ChildStatus::Running(pid) => Some((pid, sup.spec_at(idx).shutdown)),
            ChildStatus::Restarting | ChildStatus::NotRunning => None,
        })
        .collect();

    for (pid, shutdown) in children {
        let reason = match shutdown {
            Shutdown::BrutalKill => exit_atom("kill"),
            Shutdown::Timeout(_) | Shutdown::Infinity => exit_atom("shutdown"),
        };
        if host_op_tx
            .send(HostOp::TerminateLocal {
                pid: pid.clone(),
                reason: Some(reason),
            })
            .is_err()
        {
            return;
        }

        // The supervisor installed a pid monitor when it registered the child.
        // Wait for that exact DOWN before terminating the next child. Other
        // traffic is irrelevant because the supervisor is committed to stop.
        while let Some(dream_term) = inbound_rx.recv().await {
            let Ok(etf) = dream_to_etf(&dream_term, atom_table) else {
                continue;
            };
            let Some(SubstrateEvent::MonitorDown { target, .. }) = decode_supervisor_event(&etf)
            else {
                continue;
            };
            if matches!(target, erly_node_substrate::MonitorDownTarget::Pid(ref down_pid) if down_pid == &pid)
            {
                break;
            }
        }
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
    mut inbound_rx: UnboundedReceiver<DreamTerm>,
    host_op_tx: HostOpSender,
    spawn_child_tx: StdSender<SpawnChildRequest>,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    supervisor_pid: ErlPid,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    startup_tx: StdSender<Result<(), SupervisorStartError>>,
) {
    // Keep the raw HostOp sender + a pid copy for the supervisor's own
    // stop-exit (the drive task can't hold &mut Scheduler); `tx` consumes the
    // sender, so clone before building it.
    let stop_host_op_tx = host_op_tx.clone();
    let sup_pid_for_stop = supervisor_pid.clone();

    let mut tx = DreamSubstrateTx::new(host_op_tx, Arc::clone(&pid_gen), Arc::clone(&atom_table));
    let mut sup = SupervisorHost::<HostMailbox>::with_pid(
        supervisor_pid,
        HostMailbox,
        RestartStrategy::OneForOne,
        max_restarts,
        max_seconds,
    );
    // one_for_one accepts auto_shutdown. Keep the error path because the lower
    // core owns validation and may add another constraint later.
    if let Err(error) =
        sup.set_auto_shutdown::<dreamvm_node_substrate::SubstrateError>(auto_shutdown)
    {
        let error = SupervisorStartError::Process {
            source: Box::new(error),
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
            &mut starters,
            child.spec,
            child.factory,
        )
        .await
        {
            let error = initial_start_error(error);
            terminate_surviving_children(&sup, &mut inbound_rx, &stop_host_op_tx, &atom_table)
                .await;
            let _ =
                terminate_initial_supervisor_via_scheduler(&spawn_child_tx, sup_pid_for_stop).await;
            let _ = startup_tx.send(Err(error));
            return;
        }
    }
    let _ = sup.take_events();
    let _ = startup_tx.send(Ok(()));

    while let Some(dream_term) = inbound_rx.recv().await {
        let Ok(etf) = dream_to_etf(&dream_term, &atom_table) else {
            continue;
        };
        let Some(event) = decode_supervisor_event(&etf) else {
            continue;
        };
        // A child DOWN either restarts or, if starts keep failing and exhaust
        // restart intensity, stops the supervisor. `handle_event` reports an
        // immediate intensity or auto_shutdown stop; the retry drive reports a
        // deferred start-failure stop.
        let stop = match sup.handle_event(&mut tx, event) {
            Ok(()) => {
                drain_pending_starts(&mut sup, &mut tx, &spawn_child_tx, &starters).await;
                drive_retries_until_settled(&mut sup, &mut tx, &spawn_child_tx, &starters)
                    .await
                    .is_err()
            }
            Err(_) => true,
        };
        let _ = sup.take_events();
        if stop {
            tracing::warn!("supervisor: stopping (restart intensity / auto_shutdown)");
            terminate_surviving_children(&sup, &mut inbound_rx, &stop_host_op_tx, &atom_table)
                .await;
            stop_supervisor(&stop_host_op_tx, &sup_pid_for_stop);
            return;
        }
    }
}
