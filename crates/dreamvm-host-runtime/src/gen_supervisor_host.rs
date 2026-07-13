//! A supervised OTP supervisor tree over DREAM's substrate (v0.8 C1, the
//! supervisor half of the two-home rule's Home 1).
//!
//! This wires `erly-supervisor-host-core`'s substrate-generic [`SupervisorHost`]
//! -- the OTP supervisor (all four restart strategies, restart types, shutdown
//! escalation, `auto_shutdown`, restart intensity) -- onto DREAM's
//! [`DreamSubstrateTx`], so a Rust developer can run a real supervision tree
//! over Rust gen_server services (the [`crate::gen_server_host`] home).
//!
//! # The runtime child-spawn seam
//!
//! The supervisor's restart LOGIC is pure wiring (drive [`SupervisorHost`]:
//! initial starts, `MonitorDown` -> `handle_event` -> restart, shutdown
//! sequence). But the child-SPAWN it calls is not free: the start / restart
//! closure runs on the tokio supervisor task with only the push-only
//! [`DreamSubstrateTx`], and spawning / restarting a real gen_server child needs
//! `&mut Scheduler` (`spawn_rust_process` + `install_rust_host` + `register`),
//! which the tokio task cannot hold (ADR 0014). So a (re)start round-trips a
//! [`SpawnChildRequest`] to the scheduler -- the exact sibling of the ADR-0015
//! `with_query` `is_process_alive` handshake -- which runs the child factory
//! under `&mut Scheduler` and returns the pid. Blocking the drive-task thread on
//! the reply is sound (a different thread than the scheduler; a supervisor
//! (re)start is a low-frequency lifecycle event, not a hot path).
//!
//! # The shape (mirrors [`crate::gen_server_host`])
//!
//! - [`spawn_supervisor`] spawns the supervisor as a trap-exit [`RustProcess`]
//!   (so the child `MonitorDown` signals land in a real, driven mailbox -- the
//!   supervisor's `self_pid` MUST be this pid, hence the erly
//!   `SupervisorHost::with_pid` constructor rather than `with_substrate`, whose
//!   `spawn_local` would mint a placeholder pid with no mailbox), optionally
//!   registers a name, and launches the tokio drive task.
//! - The [`SupervisedSupervisor`] [`RustProcess`] forwards each inbound mailbox
//!   term (a `{'DOWN', ...}` child-exit signal) to the drive task.
//! - The drive task ([`drive`], private) owns a [`DreamSubstrateTx`] + a
//!   [`SupervisorHost`], starts the initial children through the spawn seam,
//!   then loops: decode each inbound `{'DOWN', ...}` into a
//!   [`SubstrateEvent::MonitorDown`], feed it to `handle_event`, and drain the
//!   resulting (re)starts back through the spawn seam.
//!
//! Restart strategies: the named entry points (`one_for_one` / `one_for_all` /
//! `rest_for_one`) are wired here. `simple_one_for_one` dynamic children are
//! added at runtime rather than at spawn, a bounded follow-up
//! (`register_dynamic_started_child` is a distinct erly entry point).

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
    AutoShutdown, ChildSpec, RestartStrategy, SupervisorHost, SupervisorHostError,
};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::process_tier::InitAck;

/// One child instance created by a [`ChildFactory`].
///
/// Most host children finish initialization inside their scheduler-side start
/// function and use [`Self::ready`]. Process-home children start their body on
/// a fiber, Tokio task, or OS thread, so they carry an init acknowledgement for
/// the supervisor drive task to await off the scheduler thread.
pub struct StartedChild {
    pid: ErlPid,
    init: Option<(StdReceiver<InitAck>, Option<Duration>)>,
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
            init: Some((init, timeout)),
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
/// [`ChildSpawnError`] (erly's `StartError` shape) so a child `init` failure --
/// OTP's `{error, _}`, which counts against restart intensity and is NOT a crash
/// -- flows back typed, not as a lossy string.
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

/// Spawn a supervised OTP supervisor tree over DREAM's substrate and return the
/// supervisor's pid (v0.8 C1).
///
/// `strategy` is `one_for_one` / `one_for_all` / `rest_for_one` (the named
/// strategies; `simple_one_for_one` dynamic children are a follow-up).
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
    strategy: RestartStrategy,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
    runtime: &Handle,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    let (supervised, inbound) = SupervisedSupervisor::new();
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

    // P2 exit-to-peers: a panic in the supervisor drive exits its pid abnormally.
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
            strategy,
            max_restarts,
            max_seconds,
            auto_shutdown,
            children,
        ),
    );

    Ok(supervisor_pid)
}

/// Spawn one child on the scheduler thread via the [`SpawnChildRequest`]
/// round-trip, blocking the drive-task thread on the reply.
///
/// Safe to block here: this thread is a tokio worker, NOT the scheduler thread
/// that answers -- the scheduler keeps running and drains the request at its
/// slot boundary. A (re)start is a low-frequency lifecycle event.
fn spawn_child_via_scheduler(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    factory: &ChildFactory,
) -> Result<ErlPid, ChildSpawnError> {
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
        return Err("scheduler spawn-child channel closed".into());
    }
    let pid = reply_rx
        .recv()
        .unwrap_or_else(|_| Err("scheduler dropped the spawn-child reply".into()))?;
    let started = started_rx
        .recv()
        .map_err(|_| -> ChildSpawnError { "child start details were dropped".into() })?;
    let Some((init, timeout)) = started.init else {
        return Ok(pid);
    };

    let ack = match timeout {
        Some(timeout) => init.recv_timeout(timeout).map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => {
                format!("child init timed out after {timeout:?}")
            }
            std::sync::mpsc::RecvTimeoutError::Disconnected => {
                "child init acknowledgement channel closed".to_owned()
            }
        }),
        None => init
            .recv()
            .map_err(|_| "child init acknowledgement channel closed".to_owned()),
    };
    match ack {
        Ok(InitAck::Ready) => Ok(pid),
        Ok(InitAck::Failed(reason)) => {
            terminate_child_via_scheduler(spawn_child_tx, pid)?;
            Err(format!("child init failed: {reason:?}").into())
        }
        Err(reason) => {
            terminate_child_via_scheduler(spawn_child_tx, pid)?;
            Err(reason.into())
        }
    }
}

fn terminate_child_via_scheduler(
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    pid: ErlPid,
) -> Result<(), ChildSpawnError> {
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let request_pid = pid.clone();
    spawn_child_tx
        .send(SpawnChildRequest {
            factory: Box::new(move |sched| {
                sched
                    .process_table_mut()
                    .exit_process(&request_pid, ExitReason::Kill);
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
fn drain_pending_starts(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    starters: &HashMap<Atom, ChildFactory>,
) {
    while let Some(idx) = sup.next_pending_start() {
        let id = sup.spec_at(idx).id.clone();
        let result = match starters.get(&id) {
            Some(factory) => spawn_child_via_scheduler(spawn_child_tx, factory)
                .map_err(|reason| start_failed(id.clone(), reason)),
            None => Err(start_failed(id.clone(), "no starter registered".into())),
        };
        // apply_start_result installs the monitor on success or schedules a
        // retry on failure; a Substrate error only fires on scheduler shutdown.
        let _ = sup.apply_start_result(tx, idx, result);
    }
}

/// Start one initial named child: validate, spawn through the seam, register
/// (installs the monitor), then drain any follow-on starts.
fn start_initial_child(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    starters: &mut HashMap<Atom, ChildFactory>,
    spec: ChildSpec,
    factory: ChildFactory,
) -> Result<(), SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    sup.validate_for_start(&spec)?;
    let pid = spawn_child_via_scheduler(spawn_child_tx, &factory)
        .map_err(|reason| start_failed(spec.id.clone(), reason))?;
    starters.insert(spec.id.clone(), factory);
    sup.register_started_child(tx, spec, pid)?;
    drain_pending_starts(sup, tx, spawn_child_tx, starters);
    Ok(())
}

/// Drive the deferred retries of children whose (re)start FAILED, until they
/// settle or the supervisor exceeds its restart intensity.
///
/// A failed start ([`start_failed`] -> `apply_start_result` Err) marks the child
/// `restarting` and schedules a retry -- OTP's `{error, _}`-from-a-start is NOT a
/// crash but a start failure that counts against restart intensity
/// (`supervisor.erl` `try_again_restart` / `add_restart`). Each `drive_retries`
/// pass records ONE restart against intensity and re-queues the restarting
/// children; this loop re-attempts them until none remain OR `drive_retries`
/// returns `Err(MaxRestartIntensityExceeded)`, at which point the supervisor must
/// stop. The loop is bounded by intensity (it cannot spin forever). A real
/// inter-retry delay (OTP arms a 0-or-more-ms timer) is a bounded follow-up; the
/// intensity COUNT + the eventual stop are the load-bearing semantics.
fn drive_retries_until_settled(
    sup: &mut SupervisorHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    spawn_child_tx: &StdSender<SpawnChildRequest>,
    starters: &HashMap<Atom, ChildFactory>,
) -> Result<(), SupervisorHostError<dreamvm_node_substrate::SubstrateError>> {
    while sup.has_pending_retries() {
        sup.drive_retries(tx)?;
        drain_pending_starts(sup, tx, spawn_child_tx, starters);
    }
    Ok(())
}

/// Exit the supervisor process abnormally when it stops (restart intensity
/// exceeded / `auto_shutdown`), OTP's `{shutdown, reached_max_restart_intensity}`
/// exit, so its linked / monitoring peers see the reason. The drive task cannot
/// hold `&mut Scheduler`, so it queues a [`HostOp::TerminateLocal`] the scheduler
/// drain applies (the same exit path the P2 panic route uses).
fn stop_supervisor(host_op_tx: &HostOpSender, supervisor_pid: &ErlPid) {
    let reason = DreamTerm::tuple(vec![
        DreamTerm::atom_indexed(dreamvm_term::AtomIndex::pack(Atom::known("shutdown"), 0, 0)),
        DreamTerm::atom_indexed(dreamvm_term::AtomIndex::pack(
            Atom::known("reached_max_restart_intensity"),
            0,
            0,
        )),
    ]);
    let _ = host_op_tx.send(HostOp::TerminateLocal {
        pid: supervisor_pid.clone(),
        reason: Some(reason),
    });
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
    strategy: RestartStrategy,
    max_restarts: u32,
    max_seconds: u64,
    auto_shutdown: AutoShutdown,
    children: Vec<SupervisedChildSpec>,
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
        strategy,
        max_restarts,
        max_seconds,
    );
    // OTP-24 auto_shutdown flag. `set_auto_shutdown` only rejects
    // simple_one_for_one (which this named-child seam never spawns), so a
    // rejection here is a caller bug: log it and fall back to the OTP-default
    // `never` rather than silently claiming a policy that did not take.
    if let Err(e) = sup.set_auto_shutdown::<dreamvm_node_substrate::SubstrateError>(auto_shutdown) {
        tracing::error!(error = %e, "supervisor: auto_shutdown rejected, staying never");
    }
    let mut starters: HashMap<Atom, ChildFactory> = HashMap::new();

    // Initial starts, in order (through the scheduler spawn seam).
    for child in children {
        if let Err(e) = start_initial_child(
            &mut sup,
            &mut tx,
            &spawn_child_tx,
            &mut starters,
            child.spec,
            child.factory,
        ) {
            tracing::error!(error = %e, "supervisor: initial child start failed");
        }
    }
    // An initial start failure may have scheduled a retry; drive it. If the
    // retries exhaust intensity before the first message, stop now.
    if drive_retries_until_settled(&mut sup, &mut tx, &spawn_child_tx, &starters).is_err() {
        tracing::warn!("supervisor: stopping at init (restart intensity exceeded)");
        stop_supervisor(&stop_host_op_tx, &sup_pid_for_stop);
        return;
    }
    let _ = sup.take_events();

    while let Some(dream_term) = inbound_rx.recv().await {
        let Ok(etf) = dream_to_etf(&dream_term, &atom_table) else {
            continue;
        };
        let Some(event) = decode_supervisor_event(&etf) else {
            continue;
        };
        // A child DOWN either restarts (one_for_one), begins a group sequence
        // (one_for_all / rest_for_one), or -- if a (re)start fails repeatedly and
        // exhausts restart intensity -- stops the supervisor. `handle_event` Err
        // is the immediate intensity / auto_shutdown stop; the retry drive is the
        // deferred start-failure stop.
        let stop = match sup.handle_event(&mut tx, event) {
            Ok(()) => {
                drain_pending_starts(&mut sup, &mut tx, &spawn_child_tx, &starters);
                drive_retries_until_settled(&mut sup, &mut tx, &spawn_child_tx, &starters).is_err()
            }
            Err(_) => true,
        };
        let _ = sup.take_events();
        if stop {
            // OTP: the supervisor exits {shutdown, reached_max_restart_intensity}.
            // (A full teardown -- terminate every surviving child on the way down
            // -- is a bounded follow-up; the exit signal + the intensity contract
            // are what this closes.)
            tracing::warn!("supervisor: stopping (restart intensity / auto_shutdown)");
            stop_supervisor(&stop_host_op_tx, &sup_pid_for_stop);
            return;
        }
    }
}
