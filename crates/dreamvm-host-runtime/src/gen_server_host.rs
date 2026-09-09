//! Hosted Rust services using the standard `gen_server` protocol.
//!
//! Application code implements [`GenServer`] and starts it through
//! [`ServiceSpec::gen_server`](crate::ServiceSpec::gen_server). BEAM callers use
//! ordinary `gen_server:call/2` and `gen_server:cast/2`; DREAM forwards the
//! protocol to the substrate-neutral callbacks in `erly-genserver-core`.
//!
//! Initialization runs before the drive task starts. A failed initialization
//! removes the registered name and process slot. Callback panics become BEAM
//! exit reasons so links, monitors, and supervisors observe the failure.

use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::SelectedNativeExitSource;
use dreamvm_node_substrate::{DreamSubstrateTx, ResidentHostEffects, SubstrateError};
use dreamvm_process::{
    PendingMessage, PendingMessageTracker, PendingWorkLimits, PidGenerator, SpawnOpts,
};
use dreamvm_rust_process::{ExitDisposition, RustProcess};
use dreamvm_sched::{
    ChildAdmission, ChildConfig, ChildSeat, ChildSpawnError, ResidentRuntime,
    ResidentRuntimeReceiver, RootRustHostAdmissionError, RootRustHostConfig, Scheduler,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::Term as DreamTerm;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{
    ApplyResult, ContinueApply, GenServer, GenServerError, Timeout, apply_outcome,
    dispatch_continue, dispatch_event,
};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_node_substrate::GenCallTag;
use erly_node_substrate::{
    GenCallEnvelope, NodeSubstrate, SubstrateEvent, TimerError, classify_system_message,
    try_decode_system_message,
};
use erly_symbols::{Atom, Pid as ErlPid};
use futures_util::FutureExt;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;
use crate::gen_supervisor_host::StartedChild;
use crate::hibernate::{Hibernate, HibernateAfter};
use crate::process_tier::{InitAck, duration_to_relative_ms};
use crate::raw_gen_server::{self as raw, GenServer as RawGenServer};

/// Whether an enqueue-only callback effect can accept `target`.
///
/// Ordinary embedded VMs retain `nonode@nohost` and have no distribution
/// carrier. Starting named distribution publishes the selected node through
/// the shared live identity before application services start.
pub(crate) fn callback_can_route_pid(
    host_op_tx: &crate::RuntimeHostEffects,
    _service_pid: &dreamvm_term::Pid,
    target: &dreamvm_term::Pid,
) -> bool {
    let live_node = host_op_tx.live_node();
    target.local_parts(host_op_tx.identity_domain()).is_some()
        || live_node.as_str() != "nonode@nohost"
}

/// The `RustProcess` that supervises a hosted gen_server's drive task.
///
/// Its resident pid is the identity the gen_server's registered name
/// resolves to, so an inbound `gen_server:call(Name, Req)` (which sends
/// `{'$gen_call', {From, Tag}, Req}` to the name), a `gen_server:cast`, a
/// `{system, ...}` sys message, a plain `!` message, and a fired receive-timeout
/// all land in this process's mailbox; the scheduler drives them through
/// [`Self::handle_message`], which forwards each verbatim to the drive task. On
/// exit `Drop` closes the inbound channel and the drive loop ends -- tying the
/// task's lifetime to this process.
pub struct SupervisedGenServer {
    /// The inbound bridge to the drive task.
    inbound_tx: UnboundedSender<GenServerInboundEvent>,
    pending: PendingMessageTracker,
    _cancel_tx: tokio::sync::watch::Sender<()>,
}

/// The receiver half of the inbound bridge, handed to the drive task.
struct GenServerInbound {
    rx: UnboundedReceiver<GenServerInboundEvent>,
    cancel_rx: tokio::sync::watch::Receiver<()>,
}

/// Scheduler-to-task events. A terminal event carries the exact reason while
/// ordinary sender closure remains the fallback for VM-wide shutdown.
enum GenServerInboundEvent {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Message(PendingMessage<dreamvm_term::OffHeapTerm>),
    #[cfg(feature = "term-heap-kernel-migration")]
    Message(PendingMessage<dreamvm_term::OwnedTerm>),
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Exit(dreamvm_term::OffHeapTerm),
    #[cfg(feature = "term-heap-kernel-migration")]
    Exit(dreamvm_term::OwnedTerm),
}

impl SupervisedGenServer {
    fn new() -> (Self, GenServerInbound) {
        let (inbound_tx, rx) = unbounded_channel::<GenServerInboundEvent>();
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(());
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
                _cancel_tx: cancel_tx,
            },
            GenServerInbound { rx, cancel_rx },
        )
    }
}

impl Drop for SupervisedGenServer {
    fn drop(&mut self) {
        // Dropping `inbound_tx` (the only sender) closes the drive task's
        // `recv().await`, ending the loop.
    }
}

impl RustProcess for SupervisedGenServer {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward an inbound mailbox term to the drive task. No decode here: the
    /// etf conversion + protocol decode belong on the tokio task, next to the
    /// server, so the scheduler thread does the least work. A send failure means
    /// the drive task already ended; drop the message. The reply path is the
    /// `HostOp` channel, so no inline replies are returned.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let msg = self.pending.track(dreamvm_term::OffHeapTerm::detach(&msg));
        let _ = self.inbound_tx.send(GenServerInboundEvent::Message(msg));
        Vec::new()
    }

    /// Move one selected mailbox owner into the shared drive task. Channel
    /// closure and task cancellation retire queued owners through the pending
    /// tracker without rebuilding a process term.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_message_owned(
        &mut self,
        msg: dreamvm_term::OwnedTerm,
    ) -> Vec<dreamvm_term::OwnedTerm> {
        let _ = self
            .inbound_tx
            .send(GenServerInboundEvent::Message(self.pending.track(msg)));
        Vec::new()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_exit(&mut self, reason: DreamTerm) -> ExitDisposition {
        if self
            .inbound_tx
            .send(GenServerInboundEvent::Exit(
                dreamvm_term::OffHeapTerm::detach(&reason),
            ))
            .is_ok()
        {
            ExitDisposition::Deferred
        } else {
            ExitDisposition::Immediate
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_exit_owned(&mut self, reason: dreamvm_term::OwnedTerm) -> ExitDisposition {
        if self
            .inbound_tx
            .send(GenServerInboundEvent::Exit(reason))
            .is_ok()
        {
            ExitDisposition::Deferred
        } else {
            ExitDisposition::Immediate
        }
    }
}

#[cfg(test)]
mod bridge_accounting_tests {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_node_substrate::{DreamSubstrateTx, HostOpSender};
    use dreamvm_process::PidGenerator;
    use dreamvm_rust_process::RustProcess;
    use dreamvm_term::Term;

    use super::{GenServerInboundEvent, ReceiveTimeout, ReceiveTimeoutArm, SupervisedGenServer};

    #[test]
    fn forwarded_message_stays_pending_until_drive_task_receives_it() {
        let (mut host, mut inbound) = SupervisedGenServer::new();
        let tracker = host
            .pending_message_tracker()
            .expect("channel-backed host publishes its tracker");

        host.handle_message(Term::int(1));
        assert_eq!(tracker.len(), 1);

        let GenServerInboundEvent::Message(message) = inbound
            .rx
            .try_recv()
            .expect("drive task receives forwarded message")
        else {
            panic!("expected a message event");
        };
        assert_eq!(
            message.into_inner(),
            dreamvm_term::OffHeapTerm::detach(&Term::int(1))
        );
        assert!(tracker.is_empty());
    }

    #[test]
    fn receive_timeout_arm_treats_a_closed_host_op_lane_as_shutdown() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let pid = identity_domain
            .mint_pid(1, 0)
            .expect("test pid belongs to its VM identity");
        let (host_op_tx, host_op_rx) = mpsc::channel();
        drop(host_op_rx);
        let host_op_tx = HostOpSender::without_wake_in_domain(host_op_tx, identity_domain.clone());
        let mut tx = DreamSubstrateTx::with_self_pid(
            host_op_tx,
            Arc::new(PidGenerator::new()),
            Arc::new(AtomTable::new(64)),
            pid.clone(),
        );
        let mut timer = ReceiveTimeout::new();

        assert_eq!(
            timer.arm(&mut tx, &pid, Duration::from_millis(1)),
            ReceiveTimeoutArm::SubstrateClosed
        );
        assert!(!timer.is_armed());
    }
}

/// Bring a supervised Rust gen_server up to a live pid and initialized host,
/// optionally registered by name, ready for its drive task.
///
/// The shared prologue of [`spawn_gen_server`] and
/// [`spawn_hibernating_gen_server`]: the two differ only in which drive loop
/// they launch over the returned [`GenServerBoot`], and the startup contract
/// below is delicate enough that it must not exist twice.
///
/// Follows OTP's `gen_server:init_it/6` with the
/// core's documented simplifications: the pid is minted and any requested name
/// is registered before initialization, so no caller can race a call to the
/// name before the mailbox is live. `G::init(init_args)` then runs on the caller's thread. On
/// initialization failure the process is torn down (registration removed + slot
/// freed) and [`GenServerError::InitFailed`] is returned -- never leaking a slot
/// under a supervisor restart loop.
///
/// The returned `wiring` bundles the scheduler-side channels; a gen_server
/// answers from its own state and never gates on an authoritative arbitrary-pid
/// liveness read, so it is push-only (`wiring.query_tx` unused).
pub(crate) trait InitFailureReason: Sized {
    type ChildBootReason;

    fn from_etf(reason: EtfTerm) -> Self;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn into_owned(self) -> dreamvm_nif::OwnedTerm;
    #[cfg(feature = "term-heap-kernel-migration")]
    fn into_selected_source(
        self,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedNativeExitSource;
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) trait ChildInitFailureReason: InitFailureReason<ChildBootReason = Self> {}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl<R> ChildInitFailureReason for R where R: InitFailureReason<ChildBootReason = R> {}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) trait ChildInitFailureReason:
    InitFailureReason<ChildBootReason = dreamvm_nif::OwnedTerm>
{
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<R> ChildInitFailureReason for R where
    R: InitFailureReason<ChildBootReason = dreamvm_nif::OwnedTerm>
{
}

impl InitFailureReason for EtfTerm {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    type ChildBootReason = Self;
    #[cfg(feature = "term-heap-kernel-migration")]
    type ChildBootReason = dreamvm_nif::OwnedTerm;

    fn from_etf(reason: EtfTerm) -> Self {
        reason
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn into_owned(self) -> dreamvm_nif::OwnedTerm {
        let reason = dreamvm_etf::etf_to_dream_unindexed(&self)
            .expect("gen_server startup reasons are representable DREAM terms");
        dreamvm_nif::OwnedTerm::from_raw(&reason)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn into_selected_source(
        self,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedNativeExitSource {
        SelectedNativeExitSource::from_etf(&self, identity_domain)
            .unwrap_or_else(|_| SelectedNativeExitSource::system_limit())
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl InitFailureReason for OffHeapTerm {
    type ChildBootReason = Self;

    fn from_etf(reason: EtfTerm) -> Self {
        let reason = dreamvm_etf::etf_to_dream_unindexed(&reason)
            .expect("gen_server startup reasons are representable DREAM terms");
        OffHeapTerm::detach(&reason)
    }

    fn into_owned(self) -> dreamvm_nif::OwnedTerm {
        dreamvm_nif::OwnedTerm::from_off_heap(self)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedHostedInitReason {
    Etf(EtfTerm),
    Native(SelectedNativeExitSource),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedHostedInitReason {
    fn retire(self) {
        match self {
            Self::Etf(reason) => drop(reason),
            Self::Native(source) => crate::retire_selected_native_exit_source(source),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl InitFailureReason for SelectedHostedInitReason {
    type ChildBootReason = dreamvm_nif::OwnedTerm;

    fn from_etf(reason: EtfTerm) -> Self {
        Self::Etf(reason)
    }

    fn into_selected_source(
        self,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedNativeExitSource {
        match self {
            Self::Etf(reason) => SelectedNativeExitSource::from_etf(&reason, identity_domain)
                .unwrap_or_else(|_| SelectedNativeExitSource::system_limit()),
            Self::Native(source) => source,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) type HostedOwnedInitReason = OffHeapTerm;
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type HostedOwnedInitReason = SelectedHostedInitReason;

pub(crate) enum GenServerBootError<R> {
    Init(R),
    ProcessLimitReached,
}

pub(crate) enum ChildGenServerBootError<R> {
    Init(R),
    Admission(ChildSpawnError),
}

fn standard_boot_error(error: GenServerBootError<EtfTerm>) -> GenServerError<SubstrateError> {
    match error {
        GenServerBootError::Init(reason) => GenServerError::InitFailed { reason },
        GenServerBootError::ProcessLimitReached => {
            GenServerError::Substrate(SubstrateError::ProcessLimitReached)
        }
    }
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn owned_boot_error(error: GenServerBootError<OffHeapTerm>) -> OffHeapTerm {
    match error {
        GenServerBootError::Init(reason) => reason,
        GenServerBootError::ProcessLimitReached => {
            <OffHeapTerm as InitFailureReason>::from_etf(EtfTerm::Atom(Atom::known("system_limit")))
        }
    }
}

fn boot_gen_server<G, F, R>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    pending_work_limits: PendingWorkLimits,
    init: F,
) -> Result<GenServerBoot<G::State>, GenServerBootError<R>>
where
    G: GenServer,
    F: FnOnce() -> Result<G::State, R>,
    R: InitFailureReason,
{
    let prepared = prepare_gen_server::<G, R>(sched, registration, pending_work_limits)?;

    // Sync constructors retain their established scheduler-thread contract.
    // The pid, name, and mailbox are already live, matching the async path's
    // ordering, but the scheduler cannot run callbacks until this returns.
    let startup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = init()?;
        let init_timeout = G::init_timeout(&state);
        let init_continue = G::init_continue(&state);
        Ok((state, init_timeout, init_continue))
    }))
    .unwrap_or_else(|payload| Err(R::from_etf(startup_panic_reason(payload))));
    let (state, init_timeout, init_continue) = match startup {
        Ok(startup) => startup,
        Err(reason) => {
            abort_prepared_gen_server(sched, &prepared);
            return Err(GenServerBootError::Init(reason));
        }
    };

    Ok(GenServerBoot {
        pid: prepared.pid,
        inbound: prepared.inbound,
        wiring: prepared.wiring,
        state,
        init_timeout,
        init_continue,
    })
}

/// Reserve the process identity and install its pending-accounted mailbox
/// bridge without invoking user initialization.
fn prepare_gen_server<G, R>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    pending_work_limits: PendingWorkLimits,
) -> Result<PreparedGenServer, GenServerBootError<R>>
where
    G: GenServer,
    R: InitFailureReason,
{
    // Resolve `G::trap_exit` before allocation so a panic cannot leave an
    // unreachable slot behind. The state factory intentionally runs later,
    // after registration, inside the caught initialization closure.
    let trap_exit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(G::trap_exit))
        .map_err(|payload| GenServerBootError::Init(R::from_etf(startup_panic_reason(payload))))?;

    // A Rust-supplied registration name is already a canonical atom, but it
    // still has to be admitted by this VM. Distribution performs read-only
    // name lookup before decoding a registered-name payload, both to preserve
    // the atom cap and to avoid interning arbitrary peer input. Registering an
    // unadmitted name would therefore make a locally callable Rust service
    // invisible to remote `{Name, Node}` sends and monitors.
    let name_idx = match registration.as_ref() {
        Some(name) => match sched.atom_table().intern(name.as_str()) {
            Ok(name) => Some(name),
            Err(_) => {
                return Err(GenServerBootError::Init(R::from_etf(EtfTerm::Atom(
                    Atom::known("system_limit"),
                ))));
            }
        },
        None => None,
    };

    let (supervised, inbound) = SupervisedGenServer::new();
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let mut config = RootRustHostConfig::new(opts, "gen_server").trap_exit(trap_exit);
    if let Some(name) = name_idx.clone() {
        config = config.registered(name);
    }
    let supervisor_pid = match sched.admit_root_rust_host(supervised, config) {
        Ok(pid) => pid,
        Err(
            RootRustHostAdmissionError::ProcessLimit
            | RootRustHostAdmissionError::AttachmentCapacity,
        ) => {
            return Err(GenServerBootError::ProcessLimitReached);
        }
        Err(RootRustHostAdmissionError::Name { existing, .. }) => {
            let holder = match existing {
                Some(dreamvm_process::RegName::Pid(pid)) => EtfTerm::Pid(pid.to_erly()),
                Some(dreamvm_process::RegName::Port(_)) | None => {
                    EtfTerm::Atom(Atom::known("undefined"))
                }
            };
            return Err(GenServerBootError::Init(R::from_etf(EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("already_started")),
                holder,
            ]))));
        }
    };

    let wiring = GenServerWiring::Trusted(SubstrateWiring {
        host_op_tx: sched.host_op_sender(),
        pid_gen: sched.arc_pid_gen(),
        atom_table: sched.arc_atom_table(),
        // Push-only: a gen_server answers from its own state.
        query_tx: None,
    });
    Ok(PreparedGenServer {
        pid: supervisor_pid,
        inbound,
        wiring,
    })
}

fn abort_prepared_gen_server(sched: &mut Scheduler, prepared: &PreparedGenServer) {
    sched.reap_failed_hosted_service_start(&prepared.pid);
}

fn prepare_child_gen_server<G, R>(
    admission: &mut ChildAdmission<'_>,
    registration: Option<Atom>,
    runtime_receiver: ResidentRuntimeReceiver,
) -> Result<PreparedChildGenServer, ChildGenServerBootError<R::ChildBootReason>>
where
    G: GenServer,
    R: ChildInitFailureReason,
{
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let trap_exit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(G::trap_exit)).map_err(
        |payload| ChildGenServerBootError::Init(R::from_etf(startup_panic_reason(payload))),
    )?;
    #[cfg(feature = "term-heap-kernel-migration")]
    let trap_exit = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(G::trap_exit)) {
        Ok(trap_exit) => trap_exit,
        Err(payload) => {
            let reason = startup_panic_reason(payload);
            let reason = admission
                .materialize_selected_child_admission_reason(&reason)
                .unwrap_or_else(|_| {
                    dreamvm_nif::OwnedTerm::portable_atom(Atom::known("system_limit"))
                });
            return Err(ChildGenServerBootError::Init(reason));
        }
    };
    let (supervised, inbound) = SupervisedGenServer::new();
    let mut config = ChildConfig::new("gen_server").trap_exit(trap_exit);
    if let Some(name) = registration {
        config = config.registered(name);
    }
    let seat = admission
        .seat_rust_process(supervised, config)
        .map_err(ChildGenServerBootError::Admission)?;
    let pid = seat.pid().clone();
    Ok(PreparedChildGenServer {
        seat,
        pid,
        inbound,
        runtime_receiver,
    })
}

fn startup_panic_reason(payload: Box<dyn std::any::Any + Send>) -> EtfTerm {
    let message = startup_panic_message(payload);
    EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("rust_panic")),
        EtfTerm::Binary(message.into_bytes()),
    ])
}

fn startup_panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    let message = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic payload>".to_owned());
    dreamvm_resources::truncate_panic_message(&message).to_owned()
}

/// Everything `boot_gen_server` produced: a live, mailbox-backed pid
/// whose drive task has not started yet. Split out so the plain and the
/// hibernating spawn share one boot path (name registration, init, teardown on
/// failure, host install) and differ only in which drive loop they launch.
struct GenServerBoot<S> {
    pid: DreamPid,
    inbound: GenServerInbound,
    wiring: GenServerWiring,
    state: S,
    init_timeout: Timeout,
    init_continue: Option<EtfTerm>,
}

struct PreparedGenServer {
    pid: DreamPid,
    inbound: GenServerInbound,
    wiring: GenServerWiring,
}

struct PreparedChildGenServer {
    seat: ChildSeat,
    pid: DreamPid,
    inbound: GenServerInbound,
    runtime_receiver: ResidentRuntimeReceiver,
}

enum GenServerWiring {
    Trusted(SubstrateWiring),
    Resident {
        effects: ResidentHostEffects,
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
    },
}

impl GenServerWiring {
    fn from_runtime(runtime: &ResidentRuntime) -> Self {
        Self::Resident {
            effects: runtime.resident_effects(),
            pid_gen: runtime.pid_generator(),
            atom_table: runtime.atom_table(),
        }
    }

    fn terminal_producer_exit_route(&self, pid: &DreamPid) -> crate::supervise::HostExitRoute {
        match self {
            Self::Trusted(wiring) => crate::supervise::HostExitRoute::terminal_producer(
                pid.clone(),
                wiring.host_op_tx.clone(),
            ),
            Self::Resident { effects, .. } => {
                debug_assert_eq!(effects.pid(), pid);
                crate::supervise::HostExitRoute::terminal_producer_for_resident(effects.clone())
            }
        }
    }

    fn into_substrate(self, pid: &DreamPid) -> (DreamSubstrateTx, Arc<AtomTable>) {
        match self {
            Self::Trusted(wiring) => {
                let atom_table = Arc::clone(&wiring.atom_table);
                (
                    DreamSubstrateTx::with_self_pid(
                        wiring.host_op_tx,
                        wiring.pid_gen,
                        wiring.atom_table,
                        pid.clone(),
                    ),
                    atom_table,
                )
            }
            Self::Resident {
                effects,
                pid_gen,
                atom_table,
            } => {
                debug_assert_eq!(effects.pid(), pid);
                let retained = Arc::clone(&atom_table);
                (
                    DreamSubstrateTx::with_resident(effects, pid_gen, atom_table),
                    retained,
                )
            }
        }
    }
}

/// Callback-specific work run inside the shared hosted-service lifecycle.
///
/// The raw driver converts through ETF and delegates to `erly-genserver-core`.
/// The typed driver decodes the mailbox's DREAM terms directly. Both retain
/// the same pid bridge, timeout arbitration, hibernation waits, termination
/// ordering, and scheduler effect route.
pub(crate) trait HostedDriver: Send + 'static {
    type State: Send + 'static;

    fn bind_pid(_state: &mut Self::State, _pid: &DreamPid) {}

    fn started(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        state: Self::State,
    ) -> Served<Self::State>;

    fn run_continue(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        state: Self::State,
        cont: EtfTerm,
    ) -> ContinueControl<Self::State>;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn serve_one(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        atom_table: &AtomTable,
        state: Self::State,
        term: DreamTerm,
    ) -> Served<Self::State>;

    #[cfg(feature = "term-heap-kernel-migration")]
    fn serve_one_owned(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        atom_table: &AtomTable,
        state: Self::State,
        delivery: dreamvm_messaging::OpenGenServerDelivery,
    ) -> impl Future<Output = Served<Self::State>> + Send;

    fn stop_continue(
        tx: &mut DreamSubstrateTx,
        pid: &DreamPid,
        reason: EtfTerm,
        state: Self::State,
    );

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn terminate_from_vm_exit(
        tx: &mut DreamSubstrateTx,
        pid: &DreamPid,
        atom_table: &AtomTable,
        reason: DreamTerm,
        state: Self::State,
    );

    #[cfg(feature = "term-heap-kernel-migration")]
    fn terminate_from_vm_exit(
        tx: &mut DreamSubstrateTx,
        pid: &DreamPid,
        reason: dreamvm_term::OwnedTerm,
        state: Self::State,
    );

    fn shutdown(tx: &mut DreamSubstrateTx, pid: &DreamPid, state: Self::State);
}

pub(crate) trait HostedHibernateDriver: HostedDriver {
    type Dormant: Send + 'static;

    fn hibernate(state: Self::State) -> Self::Dormant;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resume(dormant: Self::Dormant) -> Result<Self::State, DreamTerm>;

    #[cfg(feature = "term-heap-kernel-migration")]
    fn resume(dormant: Self::Dormant) -> Result<Self::State, SelectedHostedExitReason>;
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedHostedExitReason {
    Etf(EtfTerm),
    Owned(dreamvm_term::OwnedTerm),
}

struct FacadeState<G: RawGenServer> {
    inner: G::State,
    reply_router: raw::ReplyRouter,
}

struct FacadeDormant<G: raw::Hibernate> {
    inner: G::Dormant,
    reply_router: raw::ReplyRouter,
}

struct FacadeAdapter<G>(PhantomData<G>);

fn map_continue_reply<G: RawGenServer>(
    reply: raw::ContinueReply<G::State>,
    reply_router: raw::ReplyRouter,
) -> erly_genserver_core::ContinueReply<FacadeState<G>> {
    use erly_genserver_core::ContinueReply;
    match reply {
        ContinueReply::NoReply { state } => ContinueReply::NoReply {
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
        ContinueReply::NoReplyTimeout { state, after_ms } => ContinueReply::NoReplyTimeout {
            state: FacadeState {
                inner: state,
                reply_router,
            },
            after_ms,
        },
        ContinueReply::Hibernate { state } => ContinueReply::Hibernate {
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
        ContinueReply::Continue { state, cont } => ContinueReply::Continue {
            state: FacadeState {
                inner: state,
                reply_router,
            },
            cont,
        },
        ContinueReply::Stop { reason, state } => ContinueReply::Stop {
            reason,
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
    }
}

fn map_cast_reply<G: RawGenServer>(
    reply: raw::CastReply<G::State>,
    reply_router: raw::ReplyRouter,
) -> erly_genserver_core::CastReply<FacadeState<G>> {
    use erly_genserver_core::CastReply;
    match reply {
        CastReply::Continue { state } => CastReply::Continue {
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
        CastReply::ContinueTimeout { state, after_ms } => CastReply::ContinueTimeout {
            state: FacadeState {
                inner: state,
                reply_router,
            },
            after_ms,
        },
        CastReply::Hibernate { state } => CastReply::Hibernate {
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
        CastReply::Stop { reason, state } => CastReply::Stop {
            reason,
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
    }
}

fn map_info_reply<G: RawGenServer>(
    reply: raw::InfoReply<G::State>,
    reply_router: raw::ReplyRouter,
) -> erly_genserver_core::InfoReply<FacadeState<G>> {
    use erly_genserver_core::InfoReply;
    match reply {
        InfoReply::Continue { state } => InfoReply::Continue {
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
        InfoReply::ContinueTimeout { state, after_ms } => InfoReply::ContinueTimeout {
            state: FacadeState {
                inner: state,
                reply_router,
            },
            after_ms,
        },
        InfoReply::Hibernate { state } => InfoReply::Hibernate {
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
        InfoReply::Stop { reason, state } => InfoReply::Stop {
            reason,
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
    }
}

fn map_sys_reply<G: RawGenServer>(
    reply: raw::SysReply<G::State>,
    reply_router: raw::ReplyRouter,
) -> erly_genserver_core::SysReply<FacadeState<G>> {
    use erly_genserver_core::SysReply;
    match reply {
        SysReply::Reply { reply_term, state } => SysReply::Reply {
            reply_term,
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
        SysReply::Ignore { state } => SysReply::Ignore {
            state: FacadeState {
                inner: state,
                reply_router,
            },
        },
    }
}

impl<G: RawGenServer> GenServer for FacadeAdapter<G> {
    type State = FacadeState<G>;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        unreachable!("facade initialization is supplied by the DREAM host")
    }

    fn init_timeout(state: &Self::State) -> Timeout {
        G::init_timeout(&state.inner)
    }

    fn init_continue(state: &Self::State) -> Option<EtfTerm> {
        G::init_continue(&state.inner)
    }

    fn handle_continue(
        state: Self::State,
        msg: EtfTerm,
    ) -> erly_genserver_core::ContinueReply<Self::State> {
        let reply = {
            let mut context = raw::Context::new(&state.reply_router);
            G::handle_continue(state.inner, msg, &mut context)
        };
        map_continue_reply(reply, state.reply_router)
    }

    fn handle_call(
        _state: Self::State,
        _envelope: GenCallEnvelope,
    ) -> erly_genserver_core::CallReply<Self::State> {
        unreachable!("facade calls are decoded before the erly adapter")
    }

    fn handle_cast(
        state: Self::State,
        msg: EtfTerm,
    ) -> erly_genserver_core::CastReply<Self::State> {
        let reply = {
            let mut context = raw::Context::new(&state.reply_router);
            G::handle_cast(state.inner, msg, &mut context)
        };
        map_cast_reply(reply, state.reply_router)
    }

    fn handle_info(
        state: Self::State,
        msg: EtfTerm,
    ) -> erly_genserver_core::InfoReply<Self::State> {
        let reply = {
            let mut context = raw::Context::new(&state.reply_router);
            G::handle_info(state.inner, msg, &mut context)
        };
        map_info_reply(reply, state.reply_router)
    }

    fn handle_sys(
        state: Self::State,
        message: erly_genserver_core::SystemMessage,
    ) -> erly_genserver_core::SysReply<Self::State> {
        let reply = {
            let mut context = raw::Context::new(&state.reply_router);
            G::handle_sys(state.inner, message, &mut context)
        };
        map_sys_reply(reply, state.reply_router)
    }

    fn trap_exit() -> bool {
        G::trap_exit()
    }

    fn terminate(reason: EtfTerm, state: Self::State) {
        let mut context = raw::Context::new(&state.reply_router);
        G::terminate(reason, state.inner, &mut context);
    }
}

impl<G: raw::Hibernate> Hibernate for FacadeAdapter<G> {
    type Dormant = FacadeDormant<G>;

    fn hibernate(state: Self::State) -> Self::Dormant {
        FacadeDormant {
            inner: G::hibernate(state.inner),
            reply_router: state.reply_router,
        }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        G::resume(dormant.inner).map(|inner| FacadeState {
            inner,
            reply_router: dormant.reply_router,
        })
    }
}

struct FacadeDriver<G>(PhantomData<G>);

impl<G: RawGenServer> HostedDriver for FacadeDriver<G> {
    type State = FacadeState<G>;

    fn bind_pid(state: &mut Self::State, pid: &DreamPid) {
        state.reply_router.bind_pid(&pid.to_erly());
    }

    fn started(
        _tx: &mut DreamSubstrateTx,
        _timer: &mut ReceiveTimeout,
        _pid: &DreamPid,
        state: Self::State,
    ) -> Served<Self::State> {
        Served::Continue(state)
    }

    fn run_continue(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        state: Self::State,
        cont: EtfTerm,
    ) -> ContinueControl<Self::State> {
        run_continue_chain::<FacadeAdapter<G>>(tx, timer, pid, state, cont)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn serve_one(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        atom_table: &AtomTable,
        state: Self::State,
        term: DreamTerm,
    ) -> Served<Self::State> {
        serve_one_facade::<G>(tx, timer, pid, atom_table, state, term)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn serve_one_owned(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        atom_table: &AtomTable,
        state: Self::State,
        delivery: dreamvm_messaging::OpenGenServerDelivery,
    ) -> impl Future<Output = Served<Self::State>> + Send {
        async move { serve_one_facade_owned::<G>(tx, timer, pid, atom_table, state, delivery) }
    }

    fn stop_continue(
        tx: &mut DreamSubstrateTx,
        pid: &DreamPid,
        reason: EtfTerm,
        state: Self::State,
    ) {
        let fenced = begin_hosted_exit_etf(tx, pid, reason.clone());
        let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut context = raw::Context::new(&state.reply_router);
            G::terminate(reason.clone(), state.inner, &mut context);
        }));
        if fenced {
            complete_hosted_exit_etf(tx, pid, reason);
        }
        if let Err(payload) = termination {
            std::panic::resume_unwind(payload);
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn terminate_from_vm_exit(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        _atom_table: &AtomTable,
        reason: DreamTerm,
        state: Self::State,
    ) {
        let reason =
            dream_to_etf(&reason).unwrap_or_else(|_| EtfTerm::Atom(Atom::known("shutdown")));
        let mut context = raw::Context::new(&state.reply_router);
        G::terminate(reason, state.inner, &mut context);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn terminate_from_vm_exit(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        reason: dreamvm_term::OwnedTerm,
        state: Self::State,
    ) {
        let reason = dreamvm_etf::owned_to_etf(reason)
            .unwrap_or_else(|_| EtfTerm::Atom(Atom::known("shutdown")));
        let mut context = raw::Context::new(&state.reply_router);
        G::terminate(reason, state.inner, &mut context);
    }

    fn shutdown(_tx: &mut DreamSubstrateTx, _pid: &DreamPid, state: Self::State) {
        let mut context = raw::Context::new(&state.reply_router);
        G::terminate(
            EtfTerm::Atom(Atom::known("shutdown")),
            state.inner,
            &mut context,
        );
    }
}

impl<G: raw::Hibernate> HostedHibernateDriver for FacadeDriver<G> {
    type Dormant = FacadeDormant<G>;

    fn hibernate(state: Self::State) -> Self::Dormant {
        <FacadeAdapter<G> as Hibernate>::hibernate(state)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resume(dormant: Self::Dormant) -> Result<Self::State, DreamTerm> {
        <FacadeAdapter<G> as Hibernate>::resume(dormant).map_err(|reason| {
            dreamvm_etf::etf_to_dream_unindexed(&reason)
                .unwrap_or_else(|_| DreamTerm::atom(Atom::known("shutdown")))
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn resume(dormant: Self::Dormant) -> Result<Self::State, SelectedHostedExitReason> {
        <FacadeAdapter<G> as Hibernate>::resume(dormant).map_err(SelectedHostedExitReason::Etf)
    }
}

/// Scheduler-level assembly seam for a registered Rust gen_server.
///
/// Application code uses [`ServiceSpec::gen_server`](crate::ServiceSpec::gen_server)
/// and [`Node::spawn_service`](crate::Node::spawn_service).
#[doc(hidden)]
pub fn spawn_gen_server<G: RawGenServer>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: EtfTerm,
    runtime: &Handle,
) -> Result<DreamPid, GenServerError<SubstrateError>> {
    spawn_raw_gen_server_with_limits::<G>(
        sched,
        Some(name),
        init_args,
        runtime,
        PendingWorkLimits::new(),
    )
}

pub(crate) fn spawn_raw_gen_server_with_limits<G: RawGenServer>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    init_args: EtfTerm,
    runtime: &Handle,
    pending_work_limits: PendingWorkLimits,
) -> Result<DreamPid, GenServerError<SubstrateError>> {
    let reply_router = raw::ReplyRouter::from_scheduler(sched, runtime);
    spawn_gen_server_with_init_reason_driver::<FacadeAdapter<G>, FacadeDriver<G>, _, EtfTerm>(
        sched,
        registration,
        runtime,
        pending_work_limits,
        || {
            G::init(init_args).map(|inner| FacadeState {
                inner,
                reply_router,
            })
        },
    )
    .map_err(standard_boot_error)
}

pub(crate) fn seat_raw_gen_server<G: RawGenServer>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    init_args: EtfTerm,
    runtime: &Handle,
) -> Result<
    (ChildSeat, StartedChild),
    ChildGenServerBootError<<EtfTerm as InitFailureReason>::ChildBootReason>,
> {
    let init_runtime = runtime.clone();
    seat_gen_server_with_init_reason_driver::<FacadeAdapter<G>, FacadeDriver<G>, _, EtfTerm>(
        admission,
        runtime_receiver,
        registration,
        runtime,
        move |resident| {
            let reply_router = raw::ReplyRouter::from_resident_runtime(resident, &init_runtime);
            G::init(init_args).map(|inner| FacadeState {
                inner,
                reply_router,
            })
        },
    )
}

pub(crate) fn spawn_gen_server_with_state_driver<G, D>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    state: D::State,
    runtime: &Handle,
) -> Result<DreamPid, GenServerError<SubstrateError>>
where
    G: GenServer<State = D::State>,
    D: HostedDriver,
{
    spawn_gen_server_with_init_driver::<G, D, _>(sched, registration, runtime, || Ok(state))
}

/// Spawn a gen_server with an explicit fallible state constructor.
///
/// The constructor runs after the pid is named, matching the raw host's init
/// ordering. A returned error or panic removes the name and process slot.
pub(crate) fn spawn_gen_server_with_init_reason_driver<G, D, F, R>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    runtime: &Handle,
    pending_work_limits: PendingWorkLimits,
    init: F,
) -> Result<DreamPid, GenServerBootError<R>>
where
    G: GenServer<State = D::State>,
    D: HostedDriver,
    F: FnOnce() -> Result<D::State, R>,
    R: InitFailureReason,
{
    let mut boot = boot_gen_server::<G, _, R>(sched, registration, pending_work_limits, init)?;
    D::bind_pid(&mut boot.state, &boot.pid);
    let pid = boot.pid.clone();
    // P2 exit-to-peers: the supervisor pid was minted before the task starts, so
    // a callback panic exits it abnormally with `{rust_panic, Msg}`.
    let exit_route = Some(boot.wiring.terminal_producer_exit_route(&boot.pid));
    crate::supervise::spawn_supervised(
        runtime,
        "gen_server",
        exit_route,
        drive::<D>(
            boot.inbound.rx,
            boot.wiring,
            boot.pid,
            boot.state,
            boot.init_timeout,
            boot.init_continue,
        ),
    );
    Ok(pid)
}

pub(crate) fn seat_gen_server_with_init_reason_driver<G, D, F, R>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    init: F,
) -> Result<
    (ChildSeat, StartedChild),
    ChildGenServerBootError<<R as InitFailureReason>::ChildBootReason>,
>
where
    G: GenServer<State = D::State>,
    D: HostedDriver,
    F: FnOnce(&ResidentRuntime) -> Result<D::State, R> + Send + 'static,
    R: ChildInitFailureReason + Send + 'static,
{
    let prepared = prepare_child_gen_server::<G, R>(admission, registration, runtime_receiver)?;
    let PreparedChildGenServer {
        seat,
        pid,
        inbound,
        runtime_receiver,
    } = prepared;
    let started_pid = pid.clone();
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let runtime = runtime.clone();
    runtime.clone().spawn(async move {
        let Ok(runtime_authority) = runtime_receiver.wait_active().await else {
            return;
        };
        let wiring = GenServerWiring::from_runtime(&runtime_authority);
        let startup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let state = init(&runtime_authority)?;
            let init_timeout = G::init_timeout(&state);
            let init_continue = G::init_continue(&state);
            Ok((state, init_timeout, init_continue))
        }))
        .unwrap_or_else(|payload| Err(R::from_etf(startup_panic_reason(payload))));
        let (mut state, init_timeout, init_continue) = match startup {
            Ok(startup) => startup,
            Err(reason) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let reason = reason.into_owned();
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let cleanup = runtime_authority.fail_initialization_claim(
                    dreamvm_process::ExitReason::from_exit_term(reason.clone().into_raw()),
                );
                #[cfg(feature = "term-heap-kernel-migration")]
                let cleanup = claim_selected_init_reason(&runtime_authority, reason);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _ = ack_tx.send(InitAck::Failed { reason, cleanup });
                #[cfg(feature = "term-heap-kernel-migration")]
                let _ = ack_tx.send(InitAck::Failed { cleanup });
                return;
            }
        };
        D::bind_pid(&mut state, &pid);
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        let drive = drive::<D>(inbound.rx, wiring, pid, state, init_timeout, init_continue);
        if ack_tx.send(InitAck::Ready).is_err() {
            return;
        }
        if !runtime_authority.wait_startup_ready().await {
            return;
        }
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, drive);
    });
    Ok((seat, StartedChild::initializing(started_pid, ack_rx, None)))
}

pub(crate) fn seat_gen_server_with_async_owned_init_driver<G, D, F, Fut>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    init_timeout: Option<Duration>,
    init: F,
) -> Result<
    (ChildSeat, StartedChild),
    ChildGenServerBootError<<HostedOwnedInitReason as InitFailureReason>::ChildBootReason>,
>
where
    G: GenServer<State = D::State>,
    D: HostedDriver,
    F: FnOnce(&ResidentRuntime) -> Fut + Send + 'static,
    Fut: Future<Output = Result<D::State, HostedOwnedInitReason>> + Send + 'static,
{
    let prepared = prepare_child_gen_server::<G, HostedOwnedInitReason>(
        admission,
        registration,
        runtime_receiver,
    )?;
    let PreparedChildGenServer {
        seat,
        pid,
        inbound,
        runtime_receiver,
    } = prepared;
    let started_pid = pid.clone();
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let runtime = runtime.clone();
    runtime.clone().spawn(async move {
        let Ok(runtime_authority) = runtime_receiver.wait_active().await else {
            return;
        };
        let wiring = GenServerWiring::from_runtime(&runtime_authority);
        let init = init(&runtime_authority);
        let Some(result) = await_async_owned_init(inbound.cancel_rx.clone(), init).await else {
            return;
        };
        let mut state = match result {
            Ok(state) => state,
            Err(reason) => {
                fail_async_init(&runtime_authority, reason, ack_tx);
                return;
            }
        };
        if init_cancelled(&inbound.cancel_rx) {
            return;
        }
        D::bind_pid(&mut state, &pid);
        if init_cancelled(&inbound.cancel_rx) {
            return;
        }
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        let drive = drive::<D>(inbound.rx, wiring, pid, state, Timeout::Infinity, None);
        if ack_tx.send(InitAck::Ready).is_err() {
            return;
        }
        if !runtime_authority.wait_startup_ready().await {
            return;
        }
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, drive);
    });
    Ok((
        seat,
        StartedChild::initializing(started_pid, ack_rx, init_timeout),
    ))
}

async fn await_async_owned_init<S, Fut>(
    mut cancel_rx: tokio::sync::watch::Receiver<()>,
    init: Fut,
) -> Option<Result<S, AsyncOwnedInitFailure>>
where
    Fut: Future<Output = Result<S, HostedOwnedInitReason>>,
{
    let initialization = std::panic::AssertUnwindSafe(init).catch_unwind();
    let result = tokio::select! {
        biased;
        _ = cancel_rx.changed() => return None,
        result = initialization => result,
    };
    if init_cancelled(&cancel_rx) {
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Ok(Err(reason)) = result {
            reason.retire();
        }
        return None;
    }
    Some(match result {
        Ok(result) => result.map_err(AsyncOwnedInitFailure::Reason),
        Err(payload) => Err(AsyncOwnedInitFailure::Panic(startup_panic_message(payload))),
    })
}

enum AsyncOwnedInitFailure {
    Reason(HostedOwnedInitReason),
    Panic(String),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn claim_selected_init(
    runtime: &dreamvm_sched::ResidentRuntime,
    source: SelectedNativeExitSource,
) -> Option<dreamvm_sched::StartupCloseClaim> {
    match runtime.fail_initialization_claim(source) {
        Ok(cleanup) => Some(cleanup),
        Err(source) => {
            crate::retire_selected_native_exit_source(source);
            None
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn claim_selected_init_reason<R: InitFailureReason>(
    runtime: &dreamvm_sched::ResidentRuntime,
    reason: R,
) -> Option<dreamvm_sched::StartupCloseClaim> {
    let effects = runtime.resident_effects();
    claim_selected_init(
        runtime,
        reason.into_selected_source(effects.identity_domain()),
    )
}

fn init_cancelled(cancel_rx: &tokio::sync::watch::Receiver<()>) -> bool {
    cancel_rx.has_changed().unwrap_or(true)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn fail_async_init(
    runtime: &dreamvm_sched::ResidentRuntime,
    failure: AsyncOwnedInitFailure,
    ack_tx: tokio::sync::oneshot::Sender<InitAck>,
) {
    let reason = match failure {
        AsyncOwnedInitFailure::Reason(reason) => reason,
        AsyncOwnedInitFailure::Panic(message) => {
            OffHeapTerm::detach(&dreamvm_resources::rust_panic_reason(&message))
        }
    };
    let cleanup = runtime.fail_initialization_claim(dreamvm_process::ExitReason::from_exit_term(
        reason.clone().into_term(),
    ));
    let _ = ack_tx.send(InitAck::Failed {
        reason: dreamvm_nif::OwnedTerm::from_off_heap(reason),
        cleanup,
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
fn fail_async_init(
    runtime: &dreamvm_sched::ResidentRuntime,
    failure: AsyncOwnedInitFailure,
    ack_tx: tokio::sync::oneshot::Sender<InitAck>,
) {
    let source = match failure {
        AsyncOwnedInitFailure::Reason(reason) => {
            let effects = runtime.resident_effects();
            reason.into_selected_source(effects.identity_domain())
        }
        AsyncOwnedInitFailure::Panic(message) => SelectedNativeExitSource::rust_panic(&message),
    };
    let cleanup = claim_selected_init(runtime, source);
    let _ = ack_tx.send(InitAck::Failed { cleanup });
}

fn spawn_gen_server_with_init_driver<G, D, F>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    runtime: &Handle,
    init: F,
) -> Result<DreamPid, GenServerError<SubstrateError>>
where
    G: GenServer<State = D::State>,
    D: HostedDriver,
    F: FnOnce() -> Result<D::State, EtfTerm>,
{
    spawn_gen_server_with_init_reason_driver::<G, D, _, EtfTerm>(
        sched,
        registration,
        runtime,
        PendingWorkLimits::new(),
        init,
    )
    .map_err(standard_boot_error)
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
pub(crate) fn spawn_gen_server_with_owned_init_driver<G, D, F>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    runtime: &Handle,
    init: F,
) -> Result<DreamPid, OffHeapTerm>
where
    G: GenServer<State = D::State>,
    D: HostedDriver,
    F: FnOnce() -> Result<D::State, OffHeapTerm>,
{
    spawn_gen_server_with_init_reason_driver::<G, D, _, OffHeapTerm>(
        sched,
        registration,
        runtime,
        PendingWorkLimits::new(),
        init,
    )
    .map_err(owned_boot_error)
}

/// Scheduler-level assembly seam for a named hibernating Rust gen_server.
///
/// Rust application code uses
/// [`ServiceSpec::hibernating_gen_server`](crate::ServiceSpec::hibernating_gen_server).
#[doc(hidden)]
pub fn spawn_hibernating_gen_server<G: raw::Hibernate>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: EtfTerm,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
) -> Result<DreamPid, GenServerError<SubstrateError>> {
    spawn_raw_hibernating_gen_server_with_limits::<G>(
        sched,
        Some(name),
        init_args,
        runtime,
        hibernate_after,
        PendingWorkLimits::new(),
    )
}

pub(crate) fn spawn_raw_hibernating_gen_server_with_limits<G: raw::Hibernate>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    init_args: EtfTerm,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
    pending_work_limits: PendingWorkLimits,
) -> Result<DreamPid, GenServerError<SubstrateError>> {
    let reply_router = raw::ReplyRouter::from_scheduler(sched, runtime);
    spawn_hibernating_gen_server_with_init_reason_driver::<
        FacadeAdapter<G>,
        FacadeDriver<G>,
        _,
        EtfTerm,
    >(
        sched,
        registration,
        runtime,
        hibernate_after,
        pending_work_limits,
        || {
            G::init(init_args).map(|inner| FacadeState {
                inner,
                reply_router,
            })
        },
    )
    .map_err(standard_boot_error)
}

pub(crate) fn seat_raw_hibernating_gen_server<G: raw::Hibernate>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    init_args: EtfTerm,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
) -> Result<
    (ChildSeat, StartedChild),
    ChildGenServerBootError<<EtfTerm as InitFailureReason>::ChildBootReason>,
> {
    let init_runtime = runtime.clone();
    seat_hibernating_gen_server_with_init_reason_driver::<
        FacadeAdapter<G>,
        FacadeDriver<G>,
        _,
        EtfTerm,
    >(
        admission,
        runtime_receiver,
        registration,
        runtime,
        hibernate_after,
        move |resident| {
            let reply_router = raw::ReplyRouter::from_resident_runtime(resident, &init_runtime);
            G::init(init_args).map(|inner| FacadeState {
                inner,
                reply_router,
            })
        },
    )
}

pub(crate) fn spawn_hibernating_gen_server_with_init_reason_driver<G, D, F, R>(
    sched: &mut Scheduler,
    registration: Option<Atom>,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
    pending_work_limits: PendingWorkLimits,
    init: F,
) -> Result<DreamPid, GenServerBootError<R>>
where
    G: Hibernate<State = D::State>,
    D: HostedHibernateDriver,
    F: FnOnce() -> Result<D::State, R>,
    R: InitFailureReason,
{
    let mut boot = boot_gen_server::<G, _, R>(sched, registration, pending_work_limits, init)?;
    D::bind_pid(&mut boot.state, &boot.pid);
    let pid = boot.pid.clone();
    let exit_route = Some(boot.wiring.terminal_producer_exit_route(&boot.pid));
    crate::supervise::spawn_supervised(
        runtime,
        "gen_server",
        exit_route,
        drive_hibernating::<D>(
            boot.inbound.rx,
            boot.wiring,
            boot.pid,
            boot.state,
            boot.init_timeout,
            boot.init_continue,
            hibernate_after,
        ),
    );
    Ok(pid)
}

pub(crate) fn seat_hibernating_gen_server_with_init_reason_driver<G, D, F, R>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
    init: F,
) -> Result<
    (ChildSeat, StartedChild),
    ChildGenServerBootError<<R as InitFailureReason>::ChildBootReason>,
>
where
    G: Hibernate<State = D::State>,
    D: HostedHibernateDriver,
    F: FnOnce(&ResidentRuntime) -> Result<D::State, R> + Send + 'static,
    R: ChildInitFailureReason + Send + 'static,
{
    let prepared = prepare_child_gen_server::<G, R>(admission, registration, runtime_receiver)?;
    let PreparedChildGenServer {
        seat,
        pid,
        inbound,
        runtime_receiver,
    } = prepared;
    let started_pid = pid.clone();
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let runtime = runtime.clone();
    runtime.clone().spawn(async move {
        let Ok(runtime_authority) = runtime_receiver.wait_active().await else {
            return;
        };
        let wiring = GenServerWiring::from_runtime(&runtime_authority);
        let startup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let state = init(&runtime_authority)?;
            let init_timeout = G::init_timeout(&state);
            let init_continue = G::init_continue(&state);
            Ok((state, init_timeout, init_continue))
        }))
        .unwrap_or_else(|payload| Err(R::from_etf(startup_panic_reason(payload))));
        let (mut state, init_timeout, init_continue) = match startup {
            Ok(startup) => startup,
            Err(reason) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let reason = reason.into_owned();
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let cleanup = runtime_authority.fail_initialization_claim(
                    dreamvm_process::ExitReason::from_exit_term(reason.clone().into_raw()),
                );
                #[cfg(feature = "term-heap-kernel-migration")]
                let cleanup = claim_selected_init_reason(&runtime_authority, reason);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _ = ack_tx.send(InitAck::Failed { reason, cleanup });
                #[cfg(feature = "term-heap-kernel-migration")]
                let _ = ack_tx.send(InitAck::Failed { cleanup });
                return;
            }
        };
        D::bind_pid(&mut state, &pid);
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        let drive = drive_hibernating::<D>(
            inbound.rx,
            wiring,
            pid,
            state,
            init_timeout,
            init_continue,
            hibernate_after,
        );
        if ack_tx.send(InitAck::Ready).is_err() {
            return;
        }
        if !runtime_authority.wait_startup_ready().await {
            return;
        }
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, drive);
    });
    Ok((seat, StartedChild::initializing(started_pid, ack_rx, None)))
}

pub(crate) fn seat_hibernating_gen_server_with_async_owned_init_driver<G, D, F, Fut>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
    init_timeout: Option<Duration>,
    init: F,
) -> Result<
    (ChildSeat, StartedChild),
    ChildGenServerBootError<<HostedOwnedInitReason as InitFailureReason>::ChildBootReason>,
>
where
    G: Hibernate<State = D::State>,
    D: HostedHibernateDriver,
    F: FnOnce(&ResidentRuntime) -> Fut + Send + 'static,
    Fut: Future<Output = Result<D::State, HostedOwnedInitReason>> + Send + 'static,
{
    let prepared = prepare_child_gen_server::<G, HostedOwnedInitReason>(
        admission,
        registration,
        runtime_receiver,
    )?;
    let PreparedChildGenServer {
        seat,
        pid,
        inbound,
        runtime_receiver,
    } = prepared;
    let started_pid = pid.clone();
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let runtime = runtime.clone();
    runtime.clone().spawn(async move {
        let Ok(runtime_authority) = runtime_receiver.wait_active().await else {
            return;
        };
        let wiring = GenServerWiring::from_runtime(&runtime_authority);
        let init = init(&runtime_authority);
        let Some(result) = await_async_owned_init(inbound.cancel_rx.clone(), init).await else {
            return;
        };
        let mut state = match result {
            Ok(state) => state,
            Err(reason) => {
                fail_async_init(&runtime_authority, reason, ack_tx);
                return;
            }
        };
        if init_cancelled(&inbound.cancel_rx) {
            return;
        }
        D::bind_pid(&mut state, &pid);
        if init_cancelled(&inbound.cancel_rx) {
            return;
        }
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        let drive = drive_hibernating::<D>(
            inbound.rx,
            wiring,
            pid,
            state,
            Timeout::Infinity,
            None,
            hibernate_after,
        );
        if ack_tx.send(InitAck::Ready).is_err() {
            return;
        }
        if !runtime_authority.wait_startup_ready().await {
            return;
        }
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, drive);
    });
    Ok((
        seat,
        StartedChild::initializing(started_pid, ack_rx, init_timeout),
    ))
}

/// Consume one inbound mailbox term (already converted to `erly_etf`) and
/// decode it into the [`SubstrateEvent`] the gen_server callbacks dispatch on.
///
/// The DREAM analogue of `erly-node-{blocking,tokio}`'s `MailboxEvent` ->
/// `SubstrateEvent` conversion, over a raw mailbox term:
///
/// - `{'$gen_call', {From, Tag}, Req}` -> [`SubstrateEvent::GenCall`];
/// - `{system, {From, Tag}, Req}` -> [`SubstrateEvent::SysCall`];
/// - anything else -> [`SubstrateEvent::Message`], which the core's `classify`
///   further routes -- a `{'$gen_cast', Msg}` to `handle_cast`, and a trapped
///   `{'EXIT', From, Reason}` / `{'DOWN', ...}` received as ordinary mailbox
///   messages to `handle_info`.
fn decode_event(etf: EtfTerm) -> SubstrateEvent {
    if let Some(envelope) = GenCallEnvelope::try_from_term(&etf) {
        return SubstrateEvent::GenCall { envelope };
    }
    if let Some(sys) = try_decode_system_message(&etf) {
        return SubstrateEvent::SysCall {
            from_pid: sys.from_pid,
            tag: sys.tag,
            message: classify_system_message(sys.request),
        };
    }
    SubstrateEvent::Message(etf)
}

#[cfg(test)]
mod decode_event_tests {
    use erly_node_substrate::{GenCallTag, SubstrateEvent, SystemMessage};
    use erly_symbols::{Atom, Pid, Ref};

    use super::{EtfTerm, decode_event};

    fn test_pid() -> Pid {
        Pid::new(Atom::known("decode@host"), 1, 0, 1)
    }

    fn test_ref() -> Ref {
        Ref::new(Atom::known("decode@host"), 1, &[1, 0, 0]).expect("valid reference")
    }

    fn from_tag() -> EtfTerm {
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(test_pid()),
            EtfTerm::Reference(test_ref()),
        ])
    }

    #[test]
    fn generic_cast_message_moves_its_owned_graph_into_the_event() {
        let bytes = vec![0x5a; 4096];
        let original_allocation = bytes.as_ptr();

        let event = decode_event(EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("$gen_cast")),
            EtfTerm::Binary(bytes),
        ]));
        let SubstrateEvent::Message(EtfTerm::Tuple(elements)) = &event else {
            panic!("a cast envelope must remain a raw message for core classification");
        };
        let EtfTerm::Binary(bytes) = &elements[1] else {
            panic!("the cast payload must remain a binary");
        };

        assert_eq!(
            bytes.as_ptr(),
            original_allocation,
            "generic dispatch must retain the input allocation instead of cloning it"
        );
        assert_eq!(bytes.len(), 4096);
        assert!(bytes.iter().all(|byte| *byte == 0x5a));
    }

    #[test]
    fn gen_call_envelopes_still_decode_before_raw_message_fallback() {
        let request = EtfTerm::Binary(vec![1, 2, 3]);
        let event = decode_event(EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("$gen_call")),
            from_tag(),
            request.clone(),
        ]));

        let SubstrateEvent::GenCall { envelope } = event else {
            panic!("a valid '$gen_call' envelope must remain a gen call");
        };
        assert_eq!(envelope.from_pid, test_pid());
        assert!(matches!(envelope.tag, GenCallTag::Mref(reference) if reference == test_ref()));
        assert_eq!(envelope.request, request);
    }

    #[test]
    fn system_envelopes_still_decode_before_raw_message_fallback() {
        let event = decode_event(EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("system")),
            from_tag(),
            EtfTerm::Atom(Atom::known("get_state")),
        ]));

        let SubstrateEvent::SysCall {
            from_pid,
            tag,
            message,
        } = event
        else {
            panic!("a valid system envelope must remain a sys call");
        };
        assert_eq!(from_pid, test_pid());
        assert!(matches!(tag, GenCallTag::Mref(reference) if reference == test_ref()));
        assert!(matches!(message, SystemMessage::GetState));
    }
}

#[derive(Default)]
pub(crate) struct ReceiveTimeout {
    pending: Option<DreamRef>,
}

impl ReceiveTimeout {
    fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn intercept(
        &mut self,
        tx: &mut DreamSubstrateTx,
        owner: &DreamPid,
        atom_table: &AtomTable,
        term: DreamTerm,
    ) -> Option<DreamTerm> {
        if let Some(fire_ref) = decode_timeout_fire(&term) {
            return match &self.pending {
                Some(pending) if pending == &fire_ref => {
                    self.pending = None;
                    Some(DreamTerm::atom(Atom::known("timeout")))
                }
                _ => None,
            };
        }

        if !is_system_message(&term, atom_table) {
            self.cancel(tx, owner);
        }
        Some(term)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn intercept_owned(
        &mut self,
        tx: &mut DreamSubstrateTx,
        owner: &DreamPid,
        delivery: dreamvm_messaging::OpenGenServerDelivery,
    ) -> Option<dreamvm_messaging::OpenGenServerDelivery> {
        use dreamvm_messaging::OpenGenServerDelivery;

        match delivery {
            OpenGenServerDelivery::Timeout { reference, message } => match &self.pending {
                Some(pending) if pending == &reference => {
                    self.pending = None;
                    Some(OpenGenServerDelivery::Info(message))
                }
                _ => None,
            },
            system @ OpenGenServerDelivery::System { .. } => Some(system),
            delivery => {
                self.cancel(tx, owner);
                Some(delivery)
            }
        }
    }

    pub(crate) fn arm(
        &mut self,
        tx: &mut DreamSubstrateTx,
        owner: &DreamPid,
        after: Duration,
    ) -> ReceiveTimeoutArm {
        self.cancel(tx, owner);
        let after_ms = duration_to_relative_ms(after);
        match tx.start_timer(
            owner.to_erly(),
            owner.to_erly(),
            after_ms,
            EtfTerm::Atom(Atom::known("$gen_timeout")),
            true,
        ) {
            Ok(timer) => {
                self.pending = Some(
                    tx.identity_domain()
                        .classify_ref(timer, None)
                        .expect("the substrate timer belongs to its VM identity"),
                );
                ReceiveTimeoutArm::Armed
            }
            Err(TimerError::Unsupported) => panic!(
                "gen_server returned a receive-timeout on a substrate without a timer engine"
            ),
            Err(TimerError::Substrate(SubstrateError::ChannelClosed)) => {
                ReceiveTimeoutArm::SubstrateClosed
            }
            Err(TimerError::Substrate(error)) => {
                panic!("gen_server receive-timeout arm failed at the substrate: {error}")
            }
        }
    }

    fn cancel(&mut self, tx: &mut DreamSubstrateTx, owner: &DreamPid) {
        if let Some(timer) = self.pending.take() {
            let _ = tx.cancel_timer(owner.to_erly(), &timer.to_erly());
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
async fn classify_owned_gen_server_message(
    source: dreamvm_term::OwnedTerm,
) -> Option<dreamvm_messaging::OpenGenServerDelivery> {
    use dreamvm_messaging::{OpenGenServerDeliveryProgress, classify_open_gen_server};

    let mut progress = classify_open_gen_server(source).resume(64);
    loop {
        match progress {
            OpenGenServerDeliveryProgress::Pending { session, .. } => {
                tokio::task::yield_now().await;
                progress = session.resume(64);
            }
            OpenGenServerDeliveryProgress::NeedCapacity {
                session,
                request: dreamvm_nif::OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                progress = session.reserve_cursor_capacity(required).resume(64);
            }
            OpenGenServerDeliveryProgress::NeedCapacity { session, .. } => {
                tokio::task::yield_now().await;
                progress = session.resume(64);
            }
            retry @ OpenGenServerDeliveryProgress::RoleSelectionFailed { .. } => {
                tokio::task::yield_now().await;
                progress = retry.retry_role_selection();
            }
            OpenGenServerDeliveryProgress::Ready {
                delivery,
                retired_source,
                ..
            } => {
                drop(retired_source);
                return Some(delivery);
            }
            OpenGenServerDeliveryProgress::Failed { source, .. } => {
                drop(source);
                return None;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiveTimeoutArm {
    Armed,
    SubstrateClosed,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_timeout_fire(term: &DreamTerm) -> Option<DreamRef> {
    let dreamvm_term::ReprView::Tuple(elements) = term.view() else {
        return None;
    };
    if elements.len() != 3
        || elements[0].as_atom()?.atom().as_str() != "timeout"
        || elements[2].as_atom()?.atom().as_str() != "$gen_timeout"
    {
        return None;
    }
    elements[1].as_reference().cloned()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn is_system_message(term: &DreamTerm, _atom_table: &AtomTable) -> bool {
    let dreamvm_term::ReprView::Tuple(elements) = term.view() else {
        return false;
    };
    if elements
        .first()
        .and_then(DreamTerm::as_atom)
        .map(|atom| atom.atom().as_str())
        != Some("system")
    {
        return false;
    }
    dream_to_etf(term)
        .ok()
        .and_then(|term| try_decode_system_message(&term))
        .is_some()
}

/// The result of running the init/continue chain: continue the loop with the
/// warmed-up state, or stop before the first mailbox message.
pub(crate) enum ContinueControl<S> {
    Continue(S),
    Hibernate(S),
    SubstrateClosed(S),
    Stop { reason: EtfTerm, state: S },
}

/// Run a continue chain to a settled state, arming a receive-timeout if the
/// final continue requested one -- OTP's handle_continue ordering: the whole
/// chain runs before the next mailbox message.
fn run_continue_chain<G: GenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    mut state: G::State,
    mut cont: EtfTerm,
) -> ContinueControl<G::State> {
    loop {
        match dispatch_continue::<G>(state, cont) {
            ContinueApply::Done { state } => return ContinueControl::Continue(state),
            ContinueApply::Timeout { state, after_ms } => {
                return match timer.arm(tx, pid, Duration::from_millis(after_ms)) {
                    ReceiveTimeoutArm::Armed => ContinueControl::Continue(state),
                    ReceiveTimeoutArm::SubstrateClosed => ContinueControl::SubstrateClosed(state),
                };
            }
            ContinueApply::Hibernate { state } => return ContinueControl::Hibernate(state),
            ContinueApply::Chain {
                state: next,
                cont: next_cont,
            } => {
                state = next;
                cont = next_cont;
            }
            ContinueApply::Stop { reason, state } => {
                return ContinueControl::Stop { reason, state };
            }
        }
    }
}

/// The tokio drive loop for a hosted gen_server: owns the substrate + callback
/// state + receive-timeout tracker, and threads each inbound mailbox term
/// through the substrate-neutral [`dispatch_event`] + [`apply_outcome`] from
/// `erly-genserver-core` (the same surface `run_drive_loop` drives over a
/// concrete `Node`; only the *waiting* differs -- here it is `recv().await` on
/// the inbound channel the scheduler feeds).
///
/// Runs until a `Stop` callback fires or the inbound channel closes (the
/// supervisor dropped its sender on process exit).
#[allow(clippy::too_many_arguments)]
async fn drive<D: HostedDriver>(
    mut inbound_rx: UnboundedReceiver<GenServerInboundEvent>,
    wiring: GenServerWiring,
    pid: DreamPid,
    mut state: D::State,
    init_timeout: Timeout,
    init_continue: Option<EtfTerm>,
) {
    let (mut tx, atom_table) = wiring.into_substrate(&pid);
    let mut timer = ReceiveTimeout::new();

    state = match D::started(&mut tx, &mut timer, &pid, state) {
        Served::Continue(next) | Served::Hibernate(next) => next,
        Served::SubstrateClosed(state) => {
            D::shutdown(&mut tx, &pid, state);
            return;
        }
        Served::Stopped => return,
    };

    // OTP `{ok, State, {continue, C}}`: run the init continue chain BEFORE
    // arming the init timeout and BEFORE the first mailbox message.
    if let Some(cont) = init_continue {
        match D::run_continue(&mut tx, &mut timer, &pid, state, cont) {
            ContinueControl::Continue(next) => state = next,
            // The plain host has no dormant representation. Its task still
            // parks on the same unbounded receive as a hibernated server.
            ContinueControl::Hibernate(next) => state = next,
            ContinueControl::SubstrateClosed(state) => {
                D::shutdown(&mut tx, &pid, state);
                return;
            }
            ContinueControl::Stop { reason, state } => {
                D::stop_continue(&mut tx, &pid, reason, state);
                return;
            }
        }
    }

    // OTP `{ok, State, Timeout}`: arm the init receive-timeout before the first
    // wait (after the continue chain, matching OTP's ordering).
    if let Timeout::After { after_ms } = init_timeout
        && timer.arm(&mut tx, &pid, Duration::from_millis(after_ms))
            == ReceiveTimeoutArm::SubstrateClosed
    {
        D::shutdown(&mut tx, &pid, state);
        return;
    }

    while let Some(event) = inbound_rx.recv().await {
        match event {
            GenServerInboundEvent::Message(dream_term) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let dream_term = dream_term.into_inner();
                    let Some(term) =
                        timer.intercept(&mut tx, &pid, &atom_table, dream_term.into_term())
                    else {
                        continue;
                    };
                    match D::serve_one(&mut tx, &mut timer, &pid, &atom_table, state, term) {
                        Served::Continue(next) | Served::Hibernate(next) => state = next,
                        Served::SubstrateClosed(state) => {
                            D::shutdown(&mut tx, &pid, state);
                            return;
                        }
                        Served::Stopped => return,
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let Some(delivery) =
                        classify_owned_gen_server_message(dream_term.into_inner()).await
                    else {
                        continue;
                    };
                    let Some(delivery) = timer.intercept_owned(&mut tx, &pid, delivery) else {
                        continue;
                    };
                    match D::serve_one_owned(
                        &mut tx,
                        &mut timer,
                        &pid,
                        &atom_table,
                        state,
                        delivery,
                    )
                    .await
                    {
                        Served::Continue(next) | Served::Hibernate(next) => state = next,
                        Served::SubstrateClosed(state) => {
                            D::shutdown(&mut tx, &pid, state);
                            return;
                        }
                        Served::Stopped => return,
                    }
                }
            }
            GenServerInboundEvent::Exit(reason) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let reason = reason.into_term();
                    D::terminate_from_vm_exit(&mut tx, &pid, &atom_table, reason.clone(), state);
                    complete_hosted_exit_term(&mut tx, &pid, reason);
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let termination =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            D::terminate_from_vm_exit(&mut tx, &pid, reason, state);
                        }));
                    complete_hosted_exit_owned(&mut tx, &pid);
                    if let Err(payload) = termination {
                        std::panic::resume_unwind(payload);
                    }
                }
                return;
            }
        }
    }

    D::shutdown(&mut tx, &pid, state);
}

/// The hibernating drive loop: [`drive`] plus an idle deadline.
///
/// Identical message handling -- it calls the same [`serve_one`] -- and differs
/// only in how it WAITS. After `hibernate_after` of silence the server trades its
/// working state for the dormant one ([`Hibernate::hibernate`]), which drops the
/// working state and frees whatever it held, then blocks indefinitely on the next
/// message and rebuilds ([`Hibernate::resume`]).
///
/// OTP fidelity, two rules, both from OTP's `gen_server` loop:
///
/// - The idle deadline lives on the `infinity` loop ONLY. A server with a
///   receive-timeout armed is not idle -- it is waiting for a deadline it asked
///   for -- and OTP's `hibernate_after` `after` clause is simply not on that
///   code path. `ReceiveTimeout::is_armed` is the gate.
/// - Once dormant, the wait is unbounded. There is nothing left to reclaim, so
///   re-arming the idle timer would only burn wakeups (OTP's `loop_hibernate`
///   likewise hands control to `erlang:hibernate` and waits for a message,
///   nothing else).
///
/// A failed `resume` exits the process with the reason it returned, through the
/// same `terminate` path as any other stop -- so the supervisor restarts it
/// rather than leaving a server wedged around a dormant state it cannot rebuild.
#[allow(clippy::too_many_arguments)]
async fn drive_hibernating<D: HostedHibernateDriver>(
    mut inbound_rx: UnboundedReceiver<GenServerInboundEvent>,
    wiring: GenServerWiring,
    pid: DreamPid,
    state: D::State,
    init_timeout: Timeout,
    init_continue: Option<EtfTerm>,
    hibernate_after: HibernateAfter,
) {
    let (mut tx, atom_table) = wiring.into_substrate(&pid);
    let mut timer = ReceiveTimeout::new();

    let (mut state, mut hibernate_now) = match D::started(&mut tx, &mut timer, &pid, state) {
        Served::Continue(next) => (next, false),
        Served::Hibernate(next) => (next, true),
        Served::SubstrateClosed(state) => {
            D::shutdown(&mut tx, &pid, state);
            return;
        }
        Served::Stopped => return,
    };
    if let Some(cont) = init_continue {
        match D::run_continue(&mut tx, &mut timer, &pid, state, cont) {
            ContinueControl::Continue(next) => state = next,
            ContinueControl::Hibernate(next) => {
                state = next;
                hibernate_now = true;
            }
            ContinueControl::SubstrateClosed(state) => {
                D::shutdown(&mut tx, &pid, state);
                return;
            }
            ContinueControl::Stop { reason, state } => {
                D::stop_continue(&mut tx, &pid, reason, state);
                return;
            }
        }
    }
    if let Timeout::After { after_ms } = init_timeout
        && timer.arm(&mut tx, &pid, Duration::from_millis(after_ms))
            == ReceiveTimeoutArm::SubstrateClosed
    {
        D::shutdown(&mut tx, &pid, state);
        return;
    }

    let idle = hibernate_after.deadline();
    loop {
        // A callback-requested hibernate first checks for queued work, matching
        // OTP's zero-time receive before `erlang:hibernate/0`. If a message is
        // already waiting, process it without shedding and rebuilding state.
        let next = if hibernate_now {
            hibernate_now = false;
            match inbound_rx.try_recv() {
                Ok(event) => Some(event),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => None,
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    let dormant = D::hibernate(state);
                    let woken = inbound_rx.recv().await;
                    match D::resume(dormant) {
                        Ok(next_state) => state = next_state,
                        Err(reason) => {
                            #[cfg(not(feature = "term-heap-kernel-migration"))]
                            if begin_hosted_exit_term(&mut tx, &pid, reason.clone()) {
                                complete_hosted_exit_term(&mut tx, &pid, reason);
                            }
                            #[cfg(feature = "term-heap-kernel-migration")]
                            if begin_selected_hosted_exit(&mut tx, &pid, reason) {
                                complete_hosted_exit_owned(&mut tx, &pid);
                            }
                            return;
                        }
                    }
                    woken
                }
            }
        // Otherwise wait for the next message, hibernating across a long
        // silence. The deadline is skipped whenever a receive-timeout is armed.
        } else {
            match idle.filter(|_| !timer.is_armed()) {
                None => inbound_rx.recv().await,
                Some(deadline) => match tokio::time::timeout(deadline, inbound_rx.recv()).await {
                    Ok(msg) => msg,
                    Err(_elapsed) => {
                        // Quiescent: shed the working set and sleep properly.
                        let dormant = D::hibernate(state);
                        let woken = inbound_rx.recv().await;
                        match D::resume(dormant) {
                            Ok(next_state) => state = next_state,
                            Err(reason) => {
                                // No state to hand `terminate`: the working set is
                                // exactly what could not be rebuilt. Exit with the
                                // author's reason and let the supervisor restart.
                                #[cfg(not(feature = "term-heap-kernel-migration"))]
                                if begin_hosted_exit_term(&mut tx, &pid, reason.clone()) {
                                    complete_hosted_exit_term(&mut tx, &pid, reason);
                                }
                                #[cfg(feature = "term-heap-kernel-migration")]
                                if begin_selected_hosted_exit(&mut tx, &pid, reason) {
                                    complete_hosted_exit_owned(&mut tx, &pid);
                                }
                                return;
                            }
                        }
                        woken
                    }
                },
            }
        };

        let Some(event) = next else { break };
        match event {
            GenServerInboundEvent::Message(dream_term) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let dream_term = dream_term.into_inner();
                    let Some(term) =
                        timer.intercept(&mut tx, &pid, &atom_table, dream_term.into_term())
                    else {
                        continue;
                    };
                    match D::serve_one(&mut tx, &mut timer, &pid, &atom_table, state, term) {
                        Served::Continue(nxt) => state = nxt,
                        Served::Hibernate(nxt) => {
                            state = nxt;
                            hibernate_now = true;
                        }
                        Served::SubstrateClosed(state) => {
                            D::shutdown(&mut tx, &pid, state);
                            return;
                        }
                        Served::Stopped => return,
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let Some(delivery) =
                        classify_owned_gen_server_message(dream_term.into_inner()).await
                    else {
                        continue;
                    };
                    let Some(delivery) = timer.intercept_owned(&mut tx, &pid, delivery) else {
                        continue;
                    };
                    match D::serve_one_owned(
                        &mut tx,
                        &mut timer,
                        &pid,
                        &atom_table,
                        state,
                        delivery,
                    )
                    .await
                    {
                        Served::Continue(nxt) => state = nxt,
                        Served::Hibernate(nxt) => {
                            state = nxt;
                            hibernate_now = true;
                        }
                        Served::SubstrateClosed(state) => {
                            D::shutdown(&mut tx, &pid, state);
                            return;
                        }
                        Served::Stopped => return,
                    }
                }
            }
            GenServerInboundEvent::Exit(reason) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let reason = reason.into_term();
                    D::terminate_from_vm_exit(&mut tx, &pid, &atom_table, reason.clone(), state);
                    complete_hosted_exit_term(&mut tx, &pid, reason);
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let termination =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            D::terminate_from_vm_exit(&mut tx, &pid, reason, state);
                        }));
                    complete_hosted_exit_owned(&mut tx, &pid);
                    if let Err(payload) = termination {
                        std::panic::resume_unwind(payload);
                    }
                }
                return;
            }
        }
    }

    D::shutdown(&mut tx, &pid, state);
}

/// What [`serve_one`] leaves behind: the state to keep looping with, or nothing
/// (the callback stopped the server and `terminate` has already run).
pub(crate) enum Served<S> {
    Continue(S),
    Hibernate(S),
    SubstrateClosed(S),
    Stopped,
}

/// Handle exactly one inbound mailbox term -- the body both drive loops share.
///
/// Decodes the term, arbitrates it against the pending receive-timeout (drop a
/// stale fire, turn this server's live fire into the synthesised `timeout` info
/// message, cancel a pending timeout on any other message (OTP's `decode_msg`),
/// dispatches it through the callbacks, and applies the outcome.
pub(crate) fn serve_one_raw<G: GenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    _atom_table: &AtomTable,
    state: G::State,
    dream_term: DreamTerm,
) -> Served<G::State> {
    // A term that does not convert (no DREAM analogue) is a non-protocol
    // message; drop it (no reply), the same fail-quiet as net_kernel.
    let Ok(etf) = dream_to_etf(&dream_term) else {
        return Served::Continue(state);
    };

    let outcome = dispatch_event::<G>(decode_event(etf), state);
    match apply_outcome::<G::State, DreamSubstrateTx>(tx, outcome) {
        ApplyResult::Continue(next) => Served::Continue(next),
        ApplyResult::ContinueTimeout {
            state: next,
            after_ms,
        } => match timer.arm(tx, pid, Duration::from_millis(after_ms)) {
            ReceiveTimeoutArm::Armed => Served::Continue(next),
            ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(next),
        },
        ApplyResult::Hibernate(next) => Served::Hibernate(next),
        ApplyResult::Stop { reason, state } => {
            let fenced = begin_hosted_exit_etf(tx, pid, reason.clone());
            G::terminate(reason.clone(), state);
            if fenced {
                complete_hosted_exit_etf(tx, pid, reason);
            }
            Served::Stopped
        }
        // OTP gen_server.erl:2511-2516: terminate runs first, and the reply
        // still fires from the `after` clause if terminate raises.
        ApplyResult::StopWithReply {
            envelope,
            reply_term,
            reason,
            state,
        } => {
            let fenced = begin_hosted_exit_etf(tx, pid, reason.clone());
            let terminate_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                G::terminate(reason.clone(), state);
            }));
            let _ = tx.reply_gen_call(&envelope, reply_term);
            if let Err(payload) = terminate_result {
                std::panic::resume_unwind(payload);
            }
            if fenced {
                complete_hosted_exit_etf(tx, pid, reason);
            }
            Served::Stopped
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn serve_one_facade<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    atom_table: &AtomTable,
    state: FacadeState<G>,
    dream_term: DreamTerm,
) -> Served<FacadeState<G>> {
    let (caller, request, reply_to) = match decode_facade_call(&dream_term) {
        Ok(Some(decoded)) => decoded,
        Ok(None) => {
            return serve_one_raw::<FacadeAdapter<G>>(
                tx, timer, pid, atom_table, state, dream_term,
            );
        }
        Err(error) => {
            return stop_for_term_conversion::<G>(
                tx,
                pid,
                "raw_call_conversion_error",
                error,
                state.inner,
                state.reply_router,
            );
        }
    };

    let call = raw::Call {
        caller,
        request,
        reply_to: raw::ReplyTo::new(&state.reply_router, reply_to),
    };
    let reply = {
        let mut context = raw::Context::new(&state.reply_router);
        G::handle_call(state.inner, call, &mut context)
    };
    let reply_router = state.reply_router;
    match reply {
        raw::CallReply::Reply(reply) => {
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                return stop_for_term_conversion::<G>(
                    tx,
                    pid,
                    "raw_reply_conversion_error",
                    error,
                    reply.state,
                    reply_router,
                );
            }
            Served::Continue(FacadeState {
                inner: reply.state,
                reply_router,
            })
        }
        raw::CallReply::ReplyTimeout(reply) => {
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                return stop_for_term_conversion::<G>(
                    tx,
                    pid,
                    "raw_reply_conversion_error",
                    error,
                    reply.state,
                    reply_router,
                );
            }
            let state = FacadeState {
                inner: reply.state,
                reply_router,
            };
            match timer.arm(tx, pid, Duration::from_millis(reply.after_ms)) {
                ReceiveTimeoutArm::Armed => Served::Continue(state),
                ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(state),
            }
        }
        raw::CallReply::ReplyHibernate(reply) => {
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                return stop_for_term_conversion::<G>(
                    tx,
                    pid,
                    "raw_reply_conversion_error",
                    error,
                    reply.state,
                    reply_router,
                );
            }
            Served::Hibernate(FacadeState {
                inner: reply.state,
                reply_router,
            })
        }
        raw::CallReply::Defer { state } => Served::Continue(FacadeState {
            inner: state,
            reply_router,
        }),
        raw::CallReply::DeferTimeout { state, after_ms } => {
            let state = FacadeState {
                inner: state,
                reply_router,
            };
            match timer.arm(tx, pid, Duration::from_millis(after_ms)) {
                ReceiveTimeoutArm::Armed => Served::Continue(state),
                ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(state),
            }
        }
        raw::CallReply::DeferHibernate { state } => Served::Hibernate(FacadeState {
            inner: state,
            reply_router,
        }),
        raw::CallReply::Stop(reply) => {
            let fenced = begin_hosted_exit_etf(tx, pid, reply.reason.clone());
            let terminate_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = raw::Context::new(&reply_router);
                G::terminate(reply.reason.clone(), reply.state, &mut context);
            }));
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                tracing::error!(
                    service_pid = ?pid,
                    error = %error,
                    "raw gen_server stop reply could not be converted; callback stop reason wins"
                );
            }
            if let Err(payload) = terminate_result {
                std::panic::resume_unwind(payload);
            }
            if fenced {
                complete_hosted_exit_etf(tx, pid, reply.reason);
            }
            Served::Stopped
        }
        raw::CallReply::StopNoReply { reason, state } => {
            let fenced = begin_hosted_exit_etf(tx, pid, reason.clone());
            let mut context = raw::Context::new(&reply_router);
            G::terminate(reason.clone(), state, &mut context);
            if fenced {
                complete_hosted_exit_etf(tx, pid, reason);
            }
            Served::Stopped
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn serve_one_facade_owned<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    atom_table: &AtomTable,
    state: FacadeState<G>,
    delivery: dreamvm_messaging::OpenGenServerDelivery,
) -> Served<FacadeState<G>> {
    use dreamvm_messaging::OpenGenServerDelivery;

    match delivery {
        OpenGenServerDelivery::Call { msg, from } => {
            let caller = from.caller().to_erly();
            let request = dreamvm_etf::owned_to_etf(msg)
                .expect("a classified selected call payload is valid ETF");
            let call = raw::Call {
                caller,
                request,
                reply_to: raw::ReplyTo::new(&state.reply_router, from),
            };
            let reply = {
                let mut context = raw::Context::new(&state.reply_router);
                G::handle_call(state.inner, call, &mut context)
            };
            apply_selected_facade_call_reply::<G>(
                tx,
                timer,
                pid,
                atom_table,
                state.reply_router,
                reply,
            )
        }
        OpenGenServerDelivery::Cast(msg) => {
            let msg = dreamvm_etf::owned_to_etf(msg)
                .expect("a classified selected cast payload is valid ETF");
            apply_selected_facade_event::<G>(tx, timer, pid, state, SubstrateEvent::Cast { msg })
        }
        OpenGenServerDelivery::System {
            request,
            from,
            source,
        } => {
            let request = dreamvm_etf::owned_to_etf(request)
                .expect("a classified selected system payload is valid ETF");
            let message = classify_system_message(request);
            drop(source);
            let (from_pid, reply_ref, reply_tag, alias) = from
                .into_unscoped_wire_parts()
                .expect("host-task reply capabilities are unscoped");
            let tag = if alias {
                GenCallTag::Alias {
                    alias_ref: reply_ref.to_erly(),
                    reply_tag: dreamvm_etf::owned_to_etf(reply_tag)
                        .expect("a classified selected reply tag is valid ETF"),
                }
            } else {
                drop(reply_tag);
                GenCallTag::Mref(reply_ref.to_erly())
            };
            apply_selected_facade_event::<G>(
                tx,
                timer,
                pid,
                state,
                SubstrateEvent::SysCall {
                    from_pid: from_pid.to_erly(),
                    tag,
                    message,
                },
            )
        }
        OpenGenServerDelivery::Info(msg) => {
            let msg = dreamvm_etf::owned_to_etf(msg)
                .expect("a classified selected info payload is valid ETF");
            apply_selected_facade_event::<G>(tx, timer, pid, state, SubstrateEvent::Message(msg))
        }
        OpenGenServerDelivery::Timeout { message, .. } => {
            drop(message);
            unreachable!("receive-timeout arbitration resolves timeout deliveries")
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn apply_selected_facade_event<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    state: FacadeState<G>,
    event: SubstrateEvent,
) -> Served<FacadeState<G>> {
    let outcome = dispatch_event::<FacadeAdapter<G>>(event, state);
    match apply_outcome::<FacadeState<G>, DreamSubstrateTx>(tx, outcome) {
        ApplyResult::Continue(next) => Served::Continue(next),
        ApplyResult::ContinueTimeout {
            state: next,
            after_ms,
        } => match timer.arm(tx, pid, Duration::from_millis(after_ms)) {
            ReceiveTimeoutArm::Armed => Served::Continue(next),
            ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(next),
        },
        ApplyResult::Hibernate(next) => Served::Hibernate(next),
        ApplyResult::Stop { reason, state } => {
            let fenced = begin_hosted_exit_etf(tx, pid, reason.clone());
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                <FacadeAdapter<G> as GenServer>::terminate(reason.clone(), state);
            }));
            if fenced {
                complete_hosted_exit_etf(tx, pid, reason);
            }
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
        ApplyResult::StopWithReply {
            envelope,
            reply_term,
            reason,
            state,
        } => {
            let fenced = begin_hosted_exit_etf(tx, pid, reason.clone());
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                <FacadeAdapter<G> as GenServer>::terminate(reason.clone(), state);
            }));
            let _ = tx.reply_gen_call(&envelope, reply_term);
            if fenced {
                complete_hosted_exit_etf(tx, pid, reason);
            }
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn apply_selected_facade_call_reply<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    atom_table: &AtomTable,
    reply_router: raw::ReplyRouter,
    reply: raw::CallReply<G::State>,
) -> Served<FacadeState<G>> {
    match reply {
        raw::CallReply::Reply(reply) => {
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                return stop_for_term_conversion::<G>(
                    tx,
                    pid,
                    "raw_reply_conversion_error",
                    error,
                    reply.state,
                    reply_router,
                );
            }
            Served::Continue(FacadeState {
                inner: reply.state,
                reply_router,
            })
        }
        raw::CallReply::ReplyTimeout(reply) => {
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                return stop_for_term_conversion::<G>(
                    tx,
                    pid,
                    "raw_reply_conversion_error",
                    error,
                    reply.state,
                    reply_router,
                );
            }
            let state = FacadeState {
                inner: reply.state,
                reply_router,
            };
            match timer.arm(tx, pid, Duration::from_millis(reply.after_ms)) {
                ReceiveTimeoutArm::Armed => Served::Continue(state),
                ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(state),
            }
        }
        raw::CallReply::ReplyHibernate(reply) => {
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                return stop_for_term_conversion::<G>(
                    tx,
                    pid,
                    "raw_reply_conversion_error",
                    error,
                    reply.state,
                    reply_router,
                );
            }
            Served::Hibernate(FacadeState {
                inner: reply.state,
                reply_router,
            })
        }
        raw::CallReply::Defer { state } => Served::Continue(FacadeState {
            inner: state,
            reply_router,
        }),
        raw::CallReply::DeferTimeout { state, after_ms } => {
            let state = FacadeState {
                inner: state,
                reply_router,
            };
            match timer.arm(tx, pid, Duration::from_millis(after_ms)) {
                ReceiveTimeoutArm::Armed => Served::Continue(state),
                ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(state),
            }
        }
        raw::CallReply::DeferHibernate { state } => Served::Hibernate(FacadeState {
            inner: state,
            reply_router,
        }),
        raw::CallReply::Stop(reply) => {
            let fenced = begin_hosted_exit_etf(tx, pid, reply.reason.clone());
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = raw::Context::new(&reply_router);
                G::terminate(reply.reason.clone(), reply.state, &mut context);
            }));
            if let Err(error) = queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
            {
                tracing::error!(
                    service_pid = ?pid,
                    error = %error,
                    "raw gen_server stop reply could not be converted; callback stop reason wins"
                );
            }
            if fenced {
                complete_hosted_exit_etf(tx, pid, reply.reason);
            }
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
        raw::CallReply::StopNoReply { reason, state } => {
            let fenced = begin_hosted_exit_etf(tx, pid, reason.clone());
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = raw::Context::new(&reply_router);
                G::terminate(reason.clone(), state, &mut context);
            }));
            if fenced {
                complete_hosted_exit_etf(tx, pid, reason);
            }
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_facade_call(
    term: &DreamTerm,
) -> Result<Option<(ErlPid, EtfTerm, dreamvm_messaging::ReplyTo)>, dreamvm_etf::EtfError> {
    let dreamvm_term::ReprView::Tuple(elements) = term.view() else {
        return Ok(None);
    };
    if elements.len() != 3
        || elements[0].as_atom().map(|atom| atom.atom().as_str()) != Some("$gen_call")
    {
        return Ok(None);
    }
    let dreamvm_term::ReprView::Tuple(from) = elements[1].view() else {
        return Ok(None);
    };
    if from.len() != 2 {
        return Ok(None);
    }
    let Some(caller) = from[0].as_pid().map(dreamvm_term::Pid::to_erly) else {
        return Ok(None);
    };
    let Some(reply_to) = dreamvm_messaging::runtime::reply_to_from_wire(&elements[1]) else {
        return Ok(None);
    };
    let request = dream_to_etf(&elements[2])?;
    Ok(Some((caller, request, reply_to)))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn queue_facade_reply(
    tx: &mut DreamSubstrateTx,
    reply_to: raw::ReplyTo,
    reply: EtfTerm,
    atom_table: &AtomTable,
) -> Result<(), dreamvm_etf::EtfError> {
    let reply =
        dreamvm_etf::etf_to_dream_in_domain(&reply, atom_table, tx.identity_domain(), None)?;
    match tx.reply_term(reply_to.into_inner(), reply) {
        Ok(()) | Err(SubstrateError::ChannelClosed) => Ok(()),
        Err(error) => panic!("valid raw reply capability was rejected: {error}"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn queue_facade_reply(
    tx: &mut DreamSubstrateTx,
    reply_to: raw::ReplyTo,
    reply: EtfTerm,
    _atom_table: &AtomTable,
) -> Result<(), dreamvm_etf::EtfError> {
    match tx.reply_etf(reply_to.into_inner(), reply) {
        Ok(()) | Err(SubstrateError::ChannelClosed) => Ok(()),
        Err(_) => Err(dreamvm_etf::EtfError::UnsupportedTermShape {
            reason: "selected raw reply preparation failed",
        }),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn stop_for_term_conversion<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason_tag: &'static str,
    error: dreamvm_etf::EtfError,
    state: G::State,
    reply_router: raw::ReplyRouter,
) -> Served<FacadeState<G>> {
    let (callback_reason, vm_reason) = match error {
        dreamvm_etf::EtfError::AtomTableCapExceeded => (
            EtfTerm::Atom(Atom::known("system_limit")),
            DreamTerm::atom(Atom::known("system_limit")),
        ),
        error => {
            let message = error.to_string().into_bytes();
            (
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known(reason_tag)),
                    EtfTerm::Binary(message.clone()),
                ]),
                DreamTerm::tuple2(
                    DreamTerm::atom(Atom::known(reason_tag)),
                    DreamTerm::binary(message),
                ),
            )
        }
    };
    let fenced = begin_hosted_exit_term(tx, pid, vm_reason.clone());
    let mut context = raw::Context::new(&reply_router);
    G::terminate(callback_reason, state, &mut context);
    if fenced {
        complete_hosted_exit_term(tx, pid, vm_reason);
    }
    Served::Stopped
}

#[cfg(feature = "term-heap-kernel-migration")]
fn stop_for_term_conversion<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason_tag: &'static str,
    error: dreamvm_etf::EtfError,
    state: G::State,
    reply_router: raw::ReplyRouter,
) -> Served<FacadeState<G>> {
    let callback_reason = match error {
        dreamvm_etf::EtfError::AtomTableCapExceeded => EtfTerm::Atom(Atom::known("system_limit")),
        error => EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known(reason_tag)),
            EtfTerm::Binary(error.to_string().into_bytes()),
        ]),
    };
    let fenced = begin_hosted_exit_etf(tx, pid, callback_reason.clone());
    let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut context = raw::Context::new(&reply_router);
        G::terminate(callback_reason.clone(), state, &mut context);
    }));
    if fenced {
        complete_hosted_exit_etf(tx, pid, callback_reason);
    }
    if let Err(payload) = termination {
        std::panic::resume_unwind(payload);
    }
    Served::Stopped
}

fn begin_hosted_exit_etf(tx: &mut DreamSubstrateTx, pid: &DreamPid, reason: EtfTerm) -> bool {
    if tx.begin_hosted_exit_etf(pid.to_erly(), reason).is_err() {
        tx.terminate_local(&pid.to_erly());
        false
    } else {
        true
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn complete_hosted_exit_etf(tx: &mut DreamSubstrateTx, pid: &DreamPid, reason: EtfTerm) {
    let _ = tx.complete_hosted_exit_etf(pid.to_erly(), reason);
}

#[cfg(feature = "term-heap-kernel-migration")]
fn complete_hosted_exit_etf(tx: &mut DreamSubstrateTx, pid: &DreamPid, reason: EtfTerm) {
    drop(reason);
    complete_hosted_exit_owned(tx, pid);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn begin_hosted_exit_term(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason: DreamTerm,
) -> bool {
    if tx.begin_hosted_exit(pid.to_erly(), reason).is_err() {
        tx.terminate_local(&pid.to_erly());
        false
    } else {
        true
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn complete_hosted_exit_term(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason: DreamTerm,
) {
    let _ = tx.complete_hosted_exit(pid.to_erly(), reason);
}

#[cfg(feature = "term-heap-kernel-migration")]
fn begin_selected_hosted_exit(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason: SelectedHostedExitReason,
) -> bool {
    let result = match reason {
        SelectedHostedExitReason::Etf(reason) => tx.begin_hosted_exit_etf(pid.to_erly(), reason),
        SelectedHostedExitReason::Owned(reason) => {
            tx.begin_hosted_exit_owned(pid.to_erly(), reason)
        }
    };
    if result.is_err() {
        tx.terminate_local(&pid.to_erly());
        false
    } else {
        true
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn complete_hosted_exit_owned(tx: &mut DreamSubstrateTx, pid: &DreamPid) {
    let _ = tx.complete_hosted_exit_owned(pid.to_erly());
}
