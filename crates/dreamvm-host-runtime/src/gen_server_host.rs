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
//!
//! Before a callback channel is known, envelope storage refusal stops the
//! service with `system_limit`; refusal to publish a magic-reference recovery
//! edge stops it with `badarg`. Both raw and typed drivers retire the exact
//! envelope before stopping.

use std::future::Future;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;

use dreamvm_node_substrate::SelectedNativeExitSource;
use dreamvm_node_substrate::{DreamSubstrateTx, ResidentHostEffects, SubstrateError};
use dreamvm_process::{PendingWorkLimits, PidGenerator, SpawnOpts};
use dreamvm_rust_process::{ExitDisposition, RustProcess};
use dreamvm_sched::{
    ChildAdmission, ChildConfig, ChildSeat, ChildSpawnError, ResidentRuntime,
    ResidentRuntimeReceiver, RootRustHostAdmissionError, RootRustHostConfig, Scheduler,
};

use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{GenServer, GenServerError, Timeout};

use erly_node_substrate::{GenCallEnvelope, NodeSubstrate, TimerError, classify_system_message};
use erly_symbols::Atom;
use futures_util::FutureExt;
use tokio::runtime::Handle;

use crate::gen_supervisor_host::StartedChild;
use crate::hibernate::{Hibernate, HibernateAfter};
use crate::process_tier::{
    InitAck, NativeMailbox, RecvTimeout, TaskBridge, duration_to_relative_ms,
};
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
    target.local_parts(host_op_tx.identity_domain()).is_some()
        || host_op_tx.live_node().as_str() != "nonode@nohost"
}

/// The resident mailbox and lifecycle owner of a hosted service.
///
/// Mail is withdrawn only for the driver's one receive intent. During a
/// suspended callback the same resident inbox belongs to the applied BEAM
/// body. Orderly exit has one separate control slot so termination can run
/// without turning unread mail into an off-slot value queue.
pub struct SupervisedGenServer {
    bridge: TaskBridge,
    mailbox: Arc<NativeMailbox>,
    exit: Weak<Mutex<ServiceTerminal>>,
    cancel_tx: tokio::sync::watch::Sender<bool>,
}

pub(crate) struct GenServerInbound {
    mailbox: Arc<NativeMailbox>,
    exit: Arc<Mutex<ServiceTerminal>>,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
}

enum ServiceTerminal {
    Open,
    Exit(dreamvm_term::OwnedTerm),
    Closed,
}

pub(crate) enum GenServerInboundEvent {
    Message(dreamvm_term::OwnedTerm),
    Exit(dreamvm_term::OwnedTerm),
    ParentExit(dreamvm_term::OwnedTerm),
}

impl GenServerInbound {
    #[cfg(feature = "beam")]
    pub(crate) fn mailbox(&self) -> &Arc<NativeMailbox> {
        &self.mailbox
    }

    #[cfg(feature = "beam")]
    pub(crate) fn cancellation(&self) -> tokio::sync::watch::Receiver<bool> {
        self.cancel_rx.clone()
    }

    fn take_exit(&self) -> Option<dreamvm_term::OwnedTerm> {
        let mut terminal = self.exit.lock().expect("service terminal slot poisoned");
        if matches!(*terminal, ServiceTerminal::Exit(_)) {
            let ServiceTerminal::Exit(reason) =
                std::mem::replace(&mut *terminal, ServiceTerminal::Closed)
            else {
                unreachable!("the exact terminal slot contains its exit reason");
            };
            Some(reason)
        } else {
            None
        }
    }

    async fn join_closed_terminal(&self) {
        // Closed effects can precede their queued original exit hook. Observe
        // that existing reason slot before choosing any factory disposition.
        if self.mailbox.ensure_live().is_ok() {
            return;
        }
        self.wait_for_terminal().await;
    }

    async fn wait_for_terminal(&self) {
        let mut lifecycle = self.cancel_rx.clone();
        loop {
            if !matches!(
                *self.exit.lock().expect("service terminal slot poisoned"),
                ServiceTerminal::Open
            ) || *lifecycle.borrow()
            {
                return;
            }
            if lifecycle.changed().await.is_err() {
                return;
            }
        }
    }

    async fn join_effects_closed_terminal(&self, effects: &ResidentHostEffects) {
        if effects.has_live_generation() {
            // A disconnected host lane does not promise a lifecycle hook.
            self.join_closed_terminal().await;
        } else {
            // Selected close withdraws the original generation before its hook.
            self.wait_for_terminal().await;
        }
    }

    pub(crate) async fn receive(
        &self,
        effects: &crate::RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
    ) -> Result<GenServerInboundEvent, RecvTimeout> {
        self.receive_selected(effects, timeout, probe, false).await
    }

    async fn receive_system(
        &self,
        effects: &crate::RuntimeHostEffects,
    ) -> Result<GenServerInboundEvent, RecvTimeout> {
        self.receive_selected(effects, None, false, true).await
    }

    async fn receive_selected(
        &self,
        effects: &crate::RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        system_only: bool,
    ) -> Result<GenServerInboundEvent, RecvTimeout> {
        if let Some(reason) = self.take_exit() {
            return Ok(GenServerInboundEvent::Exit(reason));
        }
        // Subscribe before observing closure: a source incident closes effects
        // before the scheduler delivers its original orderly terminal.
        let mut lifecycle = self.cancel_rx.clone();
        let message = self
            .mailbox
            .receive_service(effects, timeout, probe, system_only)
            .await;
        loop {
            if let Some(reason) = self.take_exit() {
                crate::process_tier::retire_native_home_value(message);
                return Ok(GenServerInboundEvent::Exit(reason));
            }
            if !matches!(message, Err(RecvTimeout::Closed))
                || *lifecycle.borrow()
                || lifecycle.changed().await.is_err()
            {
                return message.map(|delivery| match delivery {
                    crate::process_tier::NativeServiceMessage::ParentExit(source) => {
                        let reason = crate::typed_gen_server::selected_tuple_field(source, 2)
                            .expect("the original parent exit selector retains its tuple reason");
                        GenServerInboundEvent::ParentExit(reason)
                    }
                    crate::process_tier::NativeServiceMessage::Message(source) => {
                        GenServerInboundEvent::Message(source)
                    }
                });
            }
        }
    }
}

impl Drop for GenServerInbound {
    fn drop(&mut self) {
        let retired = {
            let mut terminal = self.exit.lock().expect("service terminal slot poisoned");
            std::mem::replace(&mut *terminal, ServiceTerminal::Closed)
        };
        self.mailbox.close();
        crate::process_tier::retire_native_home_value(retired);
    }
}

impl SupervisedGenServer {
    pub(crate) fn new() -> (Self, GenServerInbound) {
        let mailbox = Arc::new(NativeMailbox::default());
        let exit = Arc::new(Mutex::new(ServiceTerminal::Open));
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        (
            Self {
                bridge: TaskBridge::new(Arc::clone(&mailbox)),
                mailbox: Arc::clone(&mailbox),
                exit: Arc::downgrade(&exit),
                cancel_tx,
            },
            GenServerInbound {
                mailbox,
                exit,
                cancel_rx,
            },
        )
    }
}

impl RustProcess for SupervisedGenServer {
    fn take_message_owned(
        &mut self,
        residents: &mut dreamvm_process::ResidentOps<'_, '_>,
        pid: &DreamPid,
    ) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<
        Option<(
            dreamvm_term::OwnedTerm,
            Option<dreamvm_process::OwnedSeqTraceToken>,
        )>,
    > {
        self.bridge.take_message_owned(residents, pid)
    }

    fn handle_message_owned(&mut self, message: dreamvm_term::OwnedTerm) {
        self.bridge.handle_message_owned(message);
    }

    fn handle_kill(&mut self) {
        self.cancel_tx.send_replace(true);
    }

    fn handle_shutdown(&mut self) -> ExitDisposition {
        // Closed means the reason was consumed, not that its task retired.
        // The original task watcher is the only completion producer here.
        self.cancel_tx.send_replace(true);
        self.mailbox.close();
        ExitDisposition::Deferred
    }

    fn handle_exit_owned(&mut self, reason: dreamvm_term::OwnedTerm) -> ExitDisposition {
        let Some(exit) = self.exit.upgrade() else {
            crate::process_tier::retire_native_home_value(reason);
            return ExitDisposition::Immediate;
        };
        let mut terminal = exit.lock().expect("service terminal slot poisoned");
        let mut reason = Some(reason);
        let disposition = match &*terminal {
            ServiceTerminal::Open => {
                *terminal = ServiceTerminal::Exit(reason.take().unwrap());
                ExitDisposition::Deferred
            }
            ServiceTerminal::Exit(_) => ExitDisposition::Deferred,
            ServiceTerminal::Closed => ExitDisposition::Immediate,
        };
        drop(terminal);
        crate::process_tier::retire_native_home_value(reason);
        self.mailbox.close();
        // Wake an original driver whose effects closed before this hook ran.
        // An earlier untrappable kill remains sticky on this same channel.
        self.cancel_tx.send_if_modified(|killed| !*killed);
        disposition
    }
}

#[cfg(test)]
mod bridge_accounting_tests {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use super::{
        ExitDisposition, ReceiveTimeout, ReceiveTimeoutArm, RustProcess, SupervisedGenServer,
    };
    use dreamvm_node_substrate::{DreamSubstrateTx, HostOpSender};
    use dreamvm_process::PidGenerator;
    use erly_symbols::Atom;

    #[test]
    fn retired_service_driver_refuses_deferred_exit_after_weak_upgrade() {
        let (mut bridge, inbound) = SupervisedGenServer::new();
        // A concurrent exit has upgraded the weak route before the original
        // driver retires. That temporary strong reference is no consumer.
        let _in_flight_exit = bridge.exit.upgrade().unwrap();
        drop(inbound);
        assert_eq!(
            bridge.handle_exit_owned(dreamvm_term::OwnedTerm::portable_atom(Atom::known(
                "shutdown"
            ))),
            ExitDisposition::Immediate,
        );
    }

    fn resident_effects_fixture() -> (
        dreamvm_process::ProcessTable,
        dreamvm_term::Pid,
        dreamvm_node_substrate::ResidentHostEffects,
        mpsc::Receiver<dreamvm_node_substrate::HostOp>,
    ) {
        let mut table =
            dreamvm_process::ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let pid = table
            .reserve_direct_process(dreamvm_process::SpawnOpts::default())
            .unwrap()
            .publish(&mut table);
        let directory = table.pid_directory_handle();
        let generation = directory.directory_generation(&pid).unwrap();
        let (tx, rx) = mpsc::channel();
        let sender = HostOpSender::without_wake_in_domain(tx, table.identity_domain().clone())
            .with_pid_directory(directory);
        let effects =
            dreamvm_node_substrate::ResidentHostEffects::bind(sender, pid.clone(), generation);
        (table, pid, effects, rx)
    }

    #[test]
    fn withdrawn_generation_joins_kill_before_its_hook_with_a_live_mailbox() {
        use futures_util::FutureExt;

        struct GenerationOwner;

        impl RustProcess for GenerationOwner {
            fn handle_message_owned(&mut self, _message: dreamvm_term::OwnedTerm) {}
        }

        let mut kernel = dreamvm_sched::ProcessKernel::new();
        let pid = kernel
            .admit_root_rust_host(
                GenerationOwner,
                dreamvm_sched::RootRustHostConfig::new(
                    dreamvm_process::SpawnOpts::default(),
                    "gen_server",
                ),
            )
            .expect("admit the generation owner");
        let effects = dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
            kernel.host_op_sender(),
            pid.clone(),
        )
        .expect("bind the admitted generation");
        let (mut bridge, inbound) = SupervisedGenServer::new();
        // Retire the generation through its kernel owner while the lifecycle
        // hook under test remains pending on the independent inbound bridge.
        kernel.terminate_process(&pid, dreamvm_process::ExitReason::Kill);
        assert!(!effects.has_live_generation());
        assert!(inbound.mailbox.ensure_live().is_ok());
        assert!(
            inbound
                .join_effects_closed_terminal(&effects)
                .now_or_never()
                .is_none(),
            "selected close must await its original hook"
        );
        bridge.handle_kill();
        assert!(
            inbound
                .join_effects_closed_terminal(&effects)
                .now_or_never()
                .is_some()
        );
        assert!(*inbound.cancel_rx.borrow());
        assert!(inbound.take_exit().is_none());
    }

    #[test]
    fn disconnected_lane_with_a_live_generation_keeps_shutdown_fallback() {
        use futures_util::FutureExt;

        let (_table, pid, effects, host_op_rx) = resident_effects_fixture();
        let (_bridge, inbound) = SupervisedGenServer::new();
        drop(host_op_rx);
        let mut tx =
            DreamSubstrateTx::with_resident(effects.clone(), Arc::new(PidGenerator::new()));
        let mut timer = ReceiveTimeout::new();
        assert_eq!(
            timer.arm(&mut tx, &pid, Duration::from_millis(1)),
            ReceiveTimeoutArm::SubstrateClosed
        );
        assert!(effects.has_live_generation());
        assert!(inbound.mailbox.ensure_live().is_ok());
        assert!(
            inbound
                .join_effects_closed_terminal(&effects)
                .now_or_never()
                .is_some(),
            "a disconnected lane has no promised lifecycle hook"
        );
        assert!(!*inbound.cancel_rx.borrow());
        assert!(inbound.take_exit().is_none());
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
        let mut tx =
            DreamSubstrateTx::with_self_pid(host_op_tx, Arc::new(PidGenerator::new()), pid.clone());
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

    fn into_selected_source(
        self,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedNativeExitSource;
}

pub(crate) trait ChildInitFailureReason:
    InitFailureReason<ChildBootReason = dreamvm_nif::OwnedTerm>
{
}

impl<R> ChildInitFailureReason for R where
    R: InitFailureReason<ChildBootReason = dreamvm_nif::OwnedTerm>
{
}

impl InitFailureReason for EtfTerm {
    type ChildBootReason = dreamvm_nif::OwnedTerm;

    fn from_etf(reason: EtfTerm) -> Self {
        reason
    }

    fn into_selected_source(
        self,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedNativeExitSource {
        SelectedNativeExitSource::from_etf(&self, identity_domain)
            .unwrap_or_else(|_| SelectedNativeExitSource::system_limit())
    }
}

pub(crate) enum SelectedHostedInitReason {
    Etf(EtfTerm),
    Native(SelectedNativeExitSource),
}

impl SelectedHostedInitReason {
    fn retire(self) {
        match self {
            Self::Etf(reason) => drop(reason),
            Self::Native(source) => crate::retire_selected_native_exit_source(source),
        }
    }
}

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

    let Some(resource_owner) = sched.capture_resource_owner(&supervisor_pid) else {
        sched.reap_failed_hosted_service_start(&supervisor_pid);
        return Err(GenServerBootError::ProcessLimitReached);
    };
    let wiring = GenServerWiring {
        resource_owner: Some(resource_owner),
        #[cfg(feature = "beam")]
        accounting: Some(
            sched
                .vm_registries()
                .memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Other),
        ),
        #[cfg(not(feature = "beam"))]
        accounting: None,
        effects: ResidentHostEffects::try_bind_current(
            sched.host_op_sender(),
            supervisor_pid.clone(),
        )
        .expect("admitted gen_server retains its exact directory generation"),
        pid_gen: sched.arc_pid_gen(),
        atom_table: sched.arc_atom_table(),
    };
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
    let mut config = ChildConfig::new("gen_server")
        .proc_lib_startup()
        .trap_exit(trap_exit);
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
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>");
    dreamvm_resources::truncate_panic_message(message).to_owned()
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

struct GenServerWiring {
    accounting: Option<dreamvm_alloc::AccountingContext>,
    effects: ResidentHostEffects,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    resource_owner: Option<dreamvm_resources::ResourceOwner>,
}

impl GenServerWiring {
    fn from_runtime(runtime: &ResidentRuntime) -> Self {
        Self {
            accounting: runtime.allocation_context(),
            effects: runtime.resident_effects(),
            pid_gen: runtime.pid_generator(),
            atom_table: runtime.atom_table(),
            resource_owner: None,
        }
    }

    fn terminal_producer_exit_route(&self, pid: &DreamPid) -> crate::supervise::HostExitRoute {
        debug_assert_eq!(self.effects.pid(), pid);
        crate::supervise::HostExitRoute::terminal_producer_for_resident(self.effects.clone())
            .with_accounting(self.accounting.clone())
    }

    fn into_substrate(self, pid: &DreamPid) -> (DreamSubstrateTx, Arc<AtomTable>) {
        debug_assert_eq!(self.effects.pid(), pid);
        (
            DreamSubstrateTx::with_resident(self.effects, self.pid_gen),
            self.atom_table,
        )
    }
}

/// The standard sys tuple describes this native driver, not an Erlang
/// callback module. Dictionary pairs and parent are the original owner read.
struct NativeSysStatus {
    pid: DreamPid,
    suspended: bool,
    metadata: dreamvm_process::ResidentNativeSysMetadata,
    state: dreamvm_term::OwnedTerm,
}

impl dreamvm_nif::Encode for NativeSysStatus {
    fn owned_role_count(&self) -> usize {
        self.metadata
            .dictionary_roles
            .iter()
            .fold(self.state.owned_role_count(), |count, role| {
                count.saturating_add(role.owned_role_count())
            })
    }

    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let mut dictionary = context.nil()?;
        for pair in self
            .metadata
            .dictionary_roles
            .as_chunks::<2>()
            .0
            .iter()
            .rev()
        {
            let key = pair[0].encode(context)?;
            let value = pair[1].encode(context)?;
            let pair = context.tuple(&[key, value])?;
            dictionary = context.cons(pair, dictionary)?;
        }
        let sys_state = Atom::known(if self.suspended {
            "suspended"
        } else {
            "running"
        })
        .encode(context)?;
        let parent = match &self.metadata.parent {
            Some(parent) => parent.encode(context)?,
            None => Atom::known("undefined").encode(context)?,
        };
        let debug = context.nil()?;
        let state = self.state.encode(context)?;
        let nil = context.nil()?;
        let body = context.cons(state, nil)?;
        let body = context.cons(debug, body)?;
        let body = context.cons(parent, body)?;
        let body = context.cons(sys_state, body)?;
        let body = context.cons(dictionary, body)?;
        let status = Atom::known("status").encode(context)?;
        let pid = self.pid.encode(context)?;
        let module = Atom::known("module").encode(context)?;
        let descriptor = Atom::known("dreamvm_native_service").encode(context)?;
        let module = context.tuple(&[module, descriptor])?;
        context.tuple(&[status, pid, module, body])
    }
}

pub(crate) async fn reply_system_status(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    from: dreamvm_messaging::ReplyTo,
    mailbox: &Arc<NativeMailbox>,
    effects: &crate::RuntimeHostEffects,
    suspended: bool,
    state: dreamvm_term::OwnedTerm,
) -> bool {
    let Ok(metadata) = mailbox.sys_metadata(effects).await else {
        crate::process_tier::retire_native_home_value(state);
        return false;
    };
    tx.reply_term(
        from,
        NativeSysStatus {
            pid: pid.clone(),
            suspended,
            metadata,
            state,
        },
    )
    .is_ok()
}

/// Callback-specific work run inside the shared hosted-service lifecycle.
///
/// The raw driver converts callback payloads through ETF; the typed driver
/// decodes DREAM terms directly. Both settle owned actions and retain
/// the same pid bridge, timeout arbitration, hibernation waits, termination
/// ordering, and scheduler effect route.
pub(crate) trait HostedDriver: Send + 'static {
    type State: Send + 'static;

    fn bind_pid(_state: &mut Self::State, _pid: &DreamPid) {}

    fn bind_resource_owner(_state: &mut Self::State, _owner: dreamvm_resources::ResourceOwner) {}

    fn bind_mailbox(state: &mut Self::State, mailbox: Arc<NativeMailbox>);

    fn bind_cancellation(
        _state: &mut Self::State,
        _cancellation: tokio::sync::watch::Receiver<bool>,
    ) {
    }

    fn started(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        state: Self::State,
    ) -> impl Future<Output = Served<Self::State>> + Send;

    fn run_continue(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        state: Self::State,
        cont: EtfTerm,
    ) -> impl Future<Output = ContinueControl<Self::State>> + Send;

    fn serve_one_owned(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        atom_table: &AtomTable,
        state: Self::State,
        suspended: &mut bool,
        delivery: dreamvm_messaging::OpenGenServerDelivery,
    ) -> impl Future<Output = Served<Self::State>> + Send;

    fn stop_continue(
        tx: &mut DreamSubstrateTx,
        pid: &DreamPid,
        reason: EtfTerm,
        state: Self::State,
    ) -> impl Future<Output = ()> + Send;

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

    fn resume(dormant: Self::Dormant) -> Result<Self::State, SelectedHostedExitReason>;
}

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

    fn handle_call(
        _state: Self::State,
        _envelope: GenCallEnvelope,
    ) -> erly_genserver_core::CallReply<Self::State> {
        unreachable!("raw callbacks run through the owned service driver")
    }

    fn handle_cast(
        _state: Self::State,
        _msg: EtfTerm,
    ) -> erly_genserver_core::CastReply<Self::State> {
        unreachable!("raw callbacks run through the owned service driver")
    }

    fn handle_info(
        _state: Self::State,
        _msg: EtfTerm,
    ) -> erly_genserver_core::InfoReply<Self::State> {
        unreachable!("raw callbacks run through the owned service driver")
    }

    fn trap_exit() -> bool {
        G::trap_exit()
    }

    fn terminate(reason: EtfTerm, state: Self::State) {
        let mut context = raw::Context::new_terminal(&state.reply_router);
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

    fn bind_mailbox(state: &mut Self::State, mailbox: Arc<NativeMailbox>) {
        state.reply_router.bind_mailbox(mailbox);
    }

    fn bind_cancellation(
        state: &mut Self::State,
        cancellation: tokio::sync::watch::Receiver<bool>,
    ) {
        #[cfg(feature = "beam")]
        state.reply_router.bind_cancellation(cancellation);
        #[cfg(not(feature = "beam"))]
        let _ = (state, cancellation);
    }

    async fn started(
        _tx: &mut DreamSubstrateTx,
        _timer: &mut ReceiveTimeout,
        _pid: &DreamPid,
        state: Self::State,
    ) -> Served<Self::State> {
        Served::Continue(state)
    }

    async fn run_continue(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        state: Self::State,
        cont: EtfTerm,
    ) -> ContinueControl<Self::State> {
        settle_facade_action::<G>(
            tx,
            timer,
            pid,
            state.reply_router,
            raw::Action::ContinueWith {
                state: state.inner,
                cont,
            },
        )
        .await
    }

    async fn serve_one_owned(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        atom_table: &AtomTable,
        state: Self::State,
        suspended: &mut bool,
        delivery: dreamvm_messaging::OpenGenServerDelivery,
    ) -> Served<Self::State> {
        serve_one_facade_owned::<G>(tx, timer, pid, atom_table, state, suspended, delivery).await
    }

    async fn stop_continue(
        tx: &mut DreamSubstrateTx,
        pid: &DreamPid,
        reason: EtfTerm,
        state: Self::State,
    ) {
        let _ = begin_hosted_exit_etf(tx, pid, &reason).await;
        let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut context = raw::Context::new_terminal(&state.reply_router);
            G::terminate(reason.clone(), state.inner, &mut context);
        }));
        if let Err(payload) = termination {
            std::panic::resume_unwind(payload);
        }
        drop(reason);
    }

    fn terminate_from_vm_exit(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        reason: dreamvm_term::OwnedTerm,
        state: Self::State,
    ) {
        let reason = dreamvm_etf::owned_to_etf(reason)
            .unwrap_or_else(|_| EtfTerm::Atom(Atom::known("shutdown")));
        let mut context = raw::Context::new_terminal(&state.reply_router);
        G::terminate(reason, state.inner, &mut context);
    }

    fn shutdown(_tx: &mut DreamSubstrateTx, _pid: &DreamPid, state: Self::State) {
        let mut context = raw::Context::new_terminal(&state.reply_router);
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
            boot.inbound.cancel_rx.clone(),
            boot.inbound,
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
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, async move {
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
                    let cleanup = claim_selected_init_reason(&runtime_authority, reason);

                    let _ = ack_tx.send(InitAck::Failed { cleanup });
                    return;
                }
            };
            D::bind_pid(&mut state, &pid);
            let drive = drive::<D>(
                inbound.cancel_rx.clone(),
                inbound,
                wiring,
                pid,
                state,
                init_timeout,
                init_continue,
            );
            if ack_tx.send(InitAck::Ready).is_err() {
                return;
            }
            if !runtime_authority.wait_startup_ready().await {
                return;
            }
            drive.await;
        });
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
    F: FnOnce(&ResidentRuntime, Arc<NativeMailbox>) -> Fut + Send + 'static,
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
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, async move {
            let init = init(&runtime_authority, Arc::clone(&inbound.mailbox));
            let result = await_async_owned_init(inbound.cancel_rx.clone(), init).await;
            let effects = crate::RuntimeHostEffects::resident(wiring.effects.clone());
            let _ = inbound.mailbox.wait_owner_idle(&effects).await;
            inbound.join_closed_terminal().await;
            if let Some(reason) = inbound.take_exit() {
                // The scheduler already selected the exact startup reason and
                // original hosted exit purpose. Join that cleanup, without
                // replacing it with a factory result or publishing ready.
                crate::process_tier::retire_native_home_value(reason);
                crate::process_tier::retire_native_home_value(result);
                let cleanup = runtime_authority.selected_initialization_close_claim();
                let _ = ack_tx.send(InitAck::Failed { cleanup });
                return;
            }
            if let Some(cleanup) = runtime_authority.selected_initialization_close_claim() {
                crate::process_tier::retire_native_home_value(result);
                let _ = ack_tx.send(InitAck::Failed {
                    cleanup: Some(cleanup),
                });
                return;
            }
            let Some(result) = result else {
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
            let drive = drive::<D>(
                inbound.cancel_rx.clone(),
                inbound,
                wiring,
                pid,
                state,
                Timeout::Infinity,
                None,
            );
            if ack_tx.send(InitAck::Ready).is_err() {
                return;
            }
            if !runtime_authority.wait_startup_ready().await {
                return;
            }
            drive.await;
        });
    });
    Ok((
        seat,
        StartedChild::initializing(started_pid, ack_rx, init_timeout),
    ))
}

async fn await_async_owned_init<S, Fut>(
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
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
        match result {
            Ok(Ok(state)) => crate::process_tier::retire_native_home_value(state),
            Ok(Err(reason)) => reason.retire(),
            Err(incident) => crate::process_tier::retire_native_home_value(incident),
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

fn init_cancelled(cancel_rx: &tokio::sync::watch::Receiver<bool>) -> bool {
    cancel_rx.has_changed().unwrap_or(true)
}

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
            boot.inbound.cancel_rx.clone(),
            boot.inbound,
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
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, async move {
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
                    let cleanup = claim_selected_init_reason(&runtime_authority, reason);

                    let _ = ack_tx.send(InitAck::Failed { cleanup });
                    return;
                }
            };
            D::bind_pid(&mut state, &pid);
            let drive = drive_hibernating::<D>(
                inbound.cancel_rx.clone(),
                inbound,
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
            drive.await;
        });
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
    F: FnOnce(&ResidentRuntime, Arc<NativeMailbox>) -> Fut + Send + 'static,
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
        let exit_route = Some(wiring.terminal_producer_exit_route(&pid));
        crate::supervise::spawn_supervised(&runtime, "gen_server", exit_route, async move {
            let init = init(&runtime_authority, Arc::clone(&inbound.mailbox));
            let result = await_async_owned_init(inbound.cancel_rx.clone(), init).await;
            let effects = crate::RuntimeHostEffects::resident(wiring.effects.clone());
            let _ = inbound.mailbox.wait_owner_idle(&effects).await;
            inbound.join_closed_terminal().await;
            if let Some(reason) = inbound.take_exit() {
                // The scheduler already selected the exact startup reason and
                // original hosted exit purpose. Join that cleanup, without
                // replacing it with a factory result or publishing ready.
                crate::process_tier::retire_native_home_value(reason);
                crate::process_tier::retire_native_home_value(result);
                let cleanup = runtime_authority.selected_initialization_close_claim();
                let _ = ack_tx.send(InitAck::Failed { cleanup });
                return;
            }
            if let Some(cleanup) = runtime_authority.selected_initialization_close_claim() {
                crate::process_tier::retire_native_home_value(result);
                let _ = ack_tx.send(InitAck::Failed {
                    cleanup: Some(cleanup),
                });
                return;
            }
            let Some(result) = result else {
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
            let drive = drive_hibernating::<D>(
                inbound.cancel_rx.clone(),
                inbound,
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
            drive.await;
        });
    });
    Ok((
        seat,
        StartedChild::initializing(started_pid, ack_rx, init_timeout),
    ))
}

#[derive(Default)]
pub(crate) struct ReceiveTimeout {
    pending: Option<DreamRef>,
    relative: Option<Duration>,
}

impl ReceiveTimeout {
    fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.pending.is_some()
    }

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
                    self.relative = None;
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
                self.relative = Some(after);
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

    /// Restart the retained relative interval, or keep an infinite wait.
    /// False means the owner can no longer accept the timer effect.
    fn restart_relative(&mut self, tx: &mut DreamSubstrateTx, owner: &DreamPid) -> bool {
        match self.relative {
            Some(after) => self.arm(tx, owner, after) == ReceiveTimeoutArm::Armed,
            None => true,
        }
    }

    fn cancel(&mut self, tx: &mut DreamSubstrateTx, owner: &DreamPid) {
        self.relative = None;
        self.pause_for_system(tx, owner);
    }

    // OTP sys carries a plain relative receive timeout through Misc. Resuming
    // the ordinary loop starts that interval again; it is not an absolute timer.
    fn pause_for_system(&mut self, tx: &mut DreamSubstrateTx, owner: &DreamPid) {
        if let Some(timer) = self.pending.take() {
            let _ = tx.cancel_timer(owner.to_erly(), &timer.to_erly());
        }
    }
}

async fn classify_owned_gen_server_message(
    source: dreamvm_term::OwnedTerm,
) -> dreamvm_messaging::OpenGenServerDelivery {
    use dreamvm_messaging::{OpenGenServerDeliveryProgress, classify_open_gen_server};

    let mut progress = classify_open_gen_server(source).resume(64);
    loop {
        match progress {
            OpenGenServerDeliveryProgress::Pending { session, .. } => {
                tokio::task::yield_now().await;
                progress = session.resume(64);
            }
            OpenGenServerDeliveryProgress::RoleSelectionFailed { failure, draft, .. } => {
                let rejection = failure.rejection;
                crate::process_tier::retire_native_home_value((
                    failure.source,
                    failure.paths,
                    draft,
                ));
                panic!("open gen-server role selection invariant failed: {rejection:?}");
            }
            OpenGenServerDeliveryProgress::Ready {
                delivery,
                retired_source,
                ..
            } => {
                drop(retired_source);
                return delivery;
            }
            OpenGenServerDeliveryProgress::Failed { source, .. } => {
                crate::process_tier::retire_native_home_value(source);
                panic!("open gen-server envelope projection invariant failed");
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiveTimeoutArm {
    Armed,
    SubstrateClosed,
}

/// The result of running the init/continue chain: continue the loop with the
/// warmed-up state, or stop before the first mailbox message.
pub(crate) enum ContinueControl<S> {
    Continue(S),
    Hibernate(S),
    SubstrateClosed(S),
    Stop { reason: EtfTerm, state: S },
}

/// The tokio drive loop for a hosted gen_server: owns the substrate + callback
/// state + receive-timeout tracker, and threads each inbound mailbox term
/// through the selected resident mailbox and owned callback actions from
/// `erly-genserver-core` (the same surface `run_drive_loop` drives over a
/// concrete `Node`; waiting uses the shared resident receive endpoint).
///
/// Runs until a `Stop` callback fires or the original resident closes.
#[allow(clippy::too_many_arguments)]
async fn drive<D: HostedDriver>(
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    inbound: GenServerInbound,
    mut wiring: GenServerWiring,
    pid: DreamPid,
    mut state: D::State,
    init_timeout: Timeout,
    init_continue: Option<EtfTerm>,
) {
    D::bind_cancellation(&mut state, cancel_rx.clone());
    D::bind_mailbox(&mut state, Arc::clone(&inbound.mailbox));
    if let Some(owner) = wiring.resource_owner.take() {
        D::bind_resource_owner(&mut state, owner);
    }
    until_untrappable_kill(
        cancel_rx,
        drive_inner::<D>(inbound, wiring, pid, state, init_timeout, init_continue),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn drive_hibernating<D: HostedHibernateDriver>(
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    inbound: GenServerInbound,
    mut wiring: GenServerWiring,
    pid: DreamPid,
    mut state: D::State,
    init_timeout: Timeout,
    init_continue: Option<EtfTerm>,
    hibernate_after: HibernateAfter,
) {
    D::bind_cancellation(&mut state, cancel_rx.clone());
    D::bind_mailbox(&mut state, Arc::clone(&inbound.mailbox));
    if let Some(owner) = wiring.resource_owner.take() {
        D::bind_resource_owner(&mut state, owner);
    }
    until_untrappable_kill(
        cancel_rx,
        drive_hibernating_inner::<D>(
            inbound,
            wiring,
            pid,
            state,
            init_timeout,
            init_continue,
            hibernate_after,
        ),
    )
    .await;
}

async fn until_untrappable_kill(
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    drive: impl std::future::Future<Output = ()>,
) {
    tokio::pin!(drive);
    loop {
        if *cancel_rx.borrow() {
            return;
        }
        tokio::select! {
            biased;
            changed = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return;
                }
                if changed.is_err() {
                    // Ordinary close still consumes the exact queued exit.
                    drive.await;
                    return;
                }
            }
            () = &mut drive => return,
        }
    }
}

async fn finish_closed_drive<D: HostedDriver>(
    inbound: &GenServerInbound,
    effects: &ResidentHostEffects,
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    state: D::State,
) {
    inbound.join_effects_closed_terminal(effects).await;
    let cancelled = *inbound.cancel_rx.borrow();
    if cancelled {
        crate::process_tier::retire_native_home_value(state);
    } else if let Some(reason) = inbound.take_exit() {
        D::terminate_from_vm_exit(tx, pid, reason, state);
    } else {
        D::shutdown(tx, pid, state);
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive_inner<D: HostedDriver>(
    inbound: GenServerInbound,
    wiring: GenServerWiring,
    pid: DreamPid,
    mut state: D::State,
    init_timeout: Timeout,
    init_continue: Option<EtfTerm>,
) {
    let resident_effects = wiring.effects.clone();
    let receive_effects = crate::RuntimeHostEffects::resident(resident_effects.clone());
    let (mut tx, atom_table) = wiring.into_substrate(&pid);
    let mut timer = ReceiveTimeout::new();

    state = match D::started(&mut tx, &mut timer, &pid, state).await {
        Served::Continue(next) | Served::Hibernate(next) => next,
        Served::SubstrateClosed(state) => {
            finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
            return;
        }
        Served::Stopped => return,
    };

    // OTP `{ok, State, {continue, C}}`: run the init continue chain BEFORE
    // arming the init timeout and BEFORE the first mailbox message.
    if let Some(cont) = init_continue {
        match D::run_continue(&mut tx, &mut timer, &pid, state, cont).await {
            ContinueControl::Continue(next) => state = next,
            // The plain host has no dormant representation. Its task still
            // parks on the same resident receive as a hibernated server.
            ContinueControl::Hibernate(next) => state = next,
            ContinueControl::SubstrateClosed(state) => {
                finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
                return;
            }
            ContinueControl::Stop { reason, state } => {
                D::stop_continue(&mut tx, &pid, reason, state).await;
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
        finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
        return;
    }

    let mut suspended = false;
    loop {
        let event = if suspended {
            inbound.receive_system(&receive_effects).await
        } else {
            inbound.receive(&receive_effects, None, false).await
        };
        let Ok(event) = event else { break };
        match event {
            GenServerInboundEvent::Message(dream_term) => {
                let delivery = classify_owned_gen_server_message(dream_term).await;
                let Some(delivery) = timer.intercept_owned(&mut tx, &pid, delivery) else {
                    continue;
                };
                let system = matches!(
                    &delivery,
                    dreamvm_messaging::OpenGenServerDelivery::System { .. }
                );
                if system {
                    timer.pause_for_system(&mut tx, &pid);
                }
                let served = D::serve_one_owned(
                    &mut tx,
                    &mut timer,
                    &pid,
                    &atom_table,
                    state,
                    &mut suspended,
                    delivery,
                )
                .await;
                let served = if system
                    && inbound.mailbox.ensure_live().is_ok()
                    && !suspended
                    && matches!(&served, Served::Continue(_) | Served::Hibernate(_))
                    && !timer.restart_relative(&mut tx, &pid)
                {
                    match served {
                        Served::Continue(state) | Served::Hibernate(state) => {
                            Served::SubstrateClosed(state)
                        }
                        other => other,
                    }
                } else {
                    served
                };
                match served {
                    Served::Continue(next) | Served::Hibernate(next) => state = next,
                    Served::SubstrateClosed(state) => {
                        finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state)
                            .await;
                        return;
                    }
                    Served::Stopped => return,
                }
            }
            GenServerInboundEvent::ParentExit(reason) => {
                if begin_selected_hosted_exit(
                    &mut tx,
                    &pid,
                    SelectedHostedExitReason::Owned(reason.clone()),
                )
                .await
                {
                    D::terminate_from_vm_exit(&mut tx, &pid, reason, state);
                } else {
                    crate::process_tier::retire_native_home_value(reason);
                    crate::process_tier::retire_native_home_value(state);
                }
                return;
            }
            GenServerInboundEvent::Exit(reason) => {
                {
                    let termination =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            D::terminate_from_vm_exit(&mut tx, &pid, reason, state);
                        }));
                    match termination {
                        Ok(()) => (),
                        Err(payload) => std::panic::resume_unwind(payload),
                    }
                }
                return;
            }
        }
    }

    finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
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
async fn drive_hibernating_inner<D: HostedHibernateDriver>(
    inbound: GenServerInbound,
    wiring: GenServerWiring,
    pid: DreamPid,
    state: D::State,
    init_timeout: Timeout,
    init_continue: Option<EtfTerm>,
    hibernate_after: HibernateAfter,
) {
    let resident_effects = wiring.effects.clone();
    let receive_effects = crate::RuntimeHostEffects::resident(resident_effects.clone());
    let (mut tx, atom_table) = wiring.into_substrate(&pid);
    let mut timer = ReceiveTimeout::new();

    let (mut state, mut hibernate_now) = match D::started(&mut tx, &mut timer, &pid, state).await {
        Served::Continue(next) => (next, false),
        Served::Hibernate(next) => (next, true),
        Served::SubstrateClosed(state) => {
            finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
            return;
        }
        Served::Stopped => return,
    };
    if let Some(cont) = init_continue {
        match D::run_continue(&mut tx, &mut timer, &pid, state, cont).await {
            ContinueControl::Continue(next) => state = next,
            ContinueControl::Hibernate(next) => {
                state = next;
                hibernate_now = true;
            }
            ContinueControl::SubstrateClosed(state) => {
                finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
                return;
            }
            ContinueControl::Stop { reason, state } => {
                D::stop_continue(&mut tx, &pid, reason, state).await;
                return;
            }
        }
    }
    if let Timeout::After { after_ms } = init_timeout
        && timer.arm(&mut tx, &pid, Duration::from_millis(after_ms))
            == ReceiveTimeoutArm::SubstrateClosed
    {
        finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
        return;
    }

    let idle = hibernate_after.deadline();
    let mut suspended = false;
    loop {
        // A callback-requested hibernate first checks for queued work, matching
        // OTP's zero-time receive before `erlang:hibernate/0`. If a message is
        // already waiting, process it without shedding and rebuilding state.
        let next = if suspended {
            inbound.receive_system(&receive_effects).await.ok()
        } else if hibernate_now {
            hibernate_now = false;
            match inbound.receive(&receive_effects, None, true).await {
                Ok(event) => Some(event),
                Err(RecvTimeout::Closed) => None,
                Err(RecvTimeout::Timeout) => {
                    let dormant = D::hibernate(state);
                    let woken = inbound.receive(&receive_effects, None, false).await.ok();
                    match D::resume(dormant) {
                        Ok(next_state) => state = next_state,
                        Err(reason) => {
                            let _ = begin_selected_hosted_exit(&mut tx, &pid, reason).await;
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
                None => inbound.receive(&receive_effects, None, false).await.ok(),
                Some(deadline) => match inbound
                    .receive(&receive_effects, Some(deadline), false)
                    .await
                {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeout::Closed) => None,
                    Err(RecvTimeout::Timeout) => {
                        // Quiescent: shed the working set and sleep properly.
                        let dormant = D::hibernate(state);
                        let woken = inbound.receive(&receive_effects, None, false).await.ok();
                        match D::resume(dormant) {
                            Ok(next_state) => state = next_state,
                            Err(reason) => {
                                // No state to hand `terminate`: the working set is
                                // exactly what could not be rebuilt. Exit with the
                                // author's reason and let the supervisor restart.

                                let _ = begin_selected_hosted_exit(&mut tx, &pid, reason).await;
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
                let delivery = classify_owned_gen_server_message(dream_term).await;
                let Some(delivery) = timer.intercept_owned(&mut tx, &pid, delivery) else {
                    continue;
                };
                let system = matches!(
                    &delivery,
                    dreamvm_messaging::OpenGenServerDelivery::System { .. }
                );
                if system {
                    timer.pause_for_system(&mut tx, &pid);
                }
                let served = D::serve_one_owned(
                    &mut tx,
                    &mut timer,
                    &pid,
                    &atom_table,
                    state,
                    &mut suspended,
                    delivery,
                )
                .await;
                let served = if system
                    && inbound.mailbox.ensure_live().is_ok()
                    && !suspended
                    && matches!(&served, Served::Continue(_) | Served::Hibernate(_))
                    && !timer.restart_relative(&mut tx, &pid)
                {
                    match served {
                        Served::Continue(state) | Served::Hibernate(state) => {
                            Served::SubstrateClosed(state)
                        }
                        other => other,
                    }
                } else {
                    served
                };
                match served {
                    Served::Continue(nxt) => state = nxt,
                    Served::Hibernate(nxt) => {
                        state = nxt;
                        hibernate_now = true;
                    }
                    Served::SubstrateClosed(state) => {
                        finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state)
                            .await;
                        return;
                    }
                    Served::Stopped => return,
                }
            }
            GenServerInboundEvent::ParentExit(reason) => {
                if begin_selected_hosted_exit(
                    &mut tx,
                    &pid,
                    SelectedHostedExitReason::Owned(reason.clone()),
                )
                .await
                {
                    D::terminate_from_vm_exit(&mut tx, &pid, reason, state);
                } else {
                    crate::process_tier::retire_native_home_value(reason);
                    crate::process_tier::retire_native_home_value(state);
                }
                return;
            }
            GenServerInboundEvent::Exit(reason) => {
                {
                    let termination =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            D::terminate_from_vm_exit(&mut tx, &pid, reason, state);
                        }));
                    match termination {
                        Ok(()) => (),
                        Err(payload) => std::panic::resume_unwind(payload),
                    }
                }
                return;
            }
        }
    }

    finish_closed_drive::<D>(&inbound, &resident_effects, &mut tx, &pid, state).await;
}

/// What [`serve_one`] leaves behind: the state to keep looping with, or nothing
/// (the callback stopped the server and `terminate` has already run).
pub(crate) enum Served<S> {
    Continue(S),
    Hibernate(S),
    SubstrateClosed(S),
    Stopped,
}

async fn serve_one_facade_owned<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    atom_table: &AtomTable,
    state: FacadeState<G>,
    suspended: &mut bool,
    delivery: dreamvm_messaging::OpenGenServerDelivery,
) -> Served<FacadeState<G>> {
    use dreamvm_messaging::OpenGenServerDelivery;

    match delivery {
        OpenGenServerDelivery::DecodeRejected { source, rejection } => {
            crate::process_tier::retire_native_home_value(source);
            let Some(reason) =
                crate::typed_gen_server::open_envelope_decode_rejection_exit_atom(&rejection)
            else {
                crate::process_tier::retire_native_home_value(rejection);
                panic!("open gen-server decoder rejected its envelope invariant")
            };
            apply_selected_facade_action::<G>(
                tx,
                timer,
                pid,
                state.reply_router,
                raw::Action::Stop {
                    reason: EtfTerm::Atom(Atom::known(reason)),
                    state: state.inner,
                },
            )
            .await
        }
        OpenGenServerDelivery::Call { msg, from } => {
            let caller = from.caller().to_erly();
            let request = match dreamvm_etf::owned_to_etf(msg) {
                Ok(request) => request,
                Err(error) => {
                    drop(from);
                    return stop_for_term_conversion::<G>(
                        tx,
                        pid,
                        "raw_call_conversion_error",
                        error,
                        state.inner,
                        state.reply_router,
                    )
                    .await;
                }
            };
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
            .await
        }
        OpenGenServerDelivery::Cast(msg) => {
            let msg = match dreamvm_etf::owned_to_etf(msg) {
                Ok(msg) => msg,
                Err(error) => return skip_unreadable("cast", &error, state),
            };
            let action = {
                let mut context = raw::Context::new(&state.reply_router);
                G::handle_cast(state.inner, msg, &mut context)
            };
            apply_selected_facade_action::<G>(tx, timer, pid, state.reply_router, action).await
        }
        OpenGenServerDelivery::Info(msg) => {
            let msg = match dreamvm_etf::owned_to_etf(msg) {
                Ok(msg) => msg,
                Err(error) => return skip_unreadable("info", &error, state),
            };
            let action = {
                let mut context = raw::Context::new(&state.reply_router);
                G::handle_info(state.inner, msg, &mut context)
            };
            apply_selected_facade_action::<G>(tx, timer, pid, state.reply_router, action).await
        }
        OpenGenServerDelivery::System {
            request,
            from,
            source,
        } => {
            let request = match dreamvm_etf::owned_to_etf(request) {
                Ok(request) => request,
                Err(error) => {
                    drop(source);
                    crate::process_tier::retire_native_home_value(from);
                    return skip_unreadable("system", &error, state);
                }
            };
            let message = classify_system_message(request);
            drop(source);
            #[derive(Copy, Clone, Eq, PartialEq)]
            enum SysControlKind {
                Suspend,
                Resume,
                GetStatus,
                Other,
            }
            let control_kind = match &message {
                raw::SystemMessage::Suspend => SysControlKind::Suspend,
                raw::SystemMessage::Resume => SysControlKind::Resume,
                raw::SystemMessage::GetStatus => SysControlKind::GetStatus,
                _ => SysControlKind::Other,
            };
            let reply = {
                let mut context = raw::Context::new(&state.reply_router);
                G::handle_sys(state.inner, message, &mut context)
            };
            if !state.reply_router.native_home_is_live() {
                let inner = match reply {
                    raw::SysReply::Reply { reply_term, state } => {
                        crate::process_tier::retire_native_home_value(reply_term);
                        state
                    }
                    raw::SysReply::Ignore { state } => state,
                };
                crate::process_tier::retire_native_home_value(from);
                return Served::Continue(FacadeState {
                    inner,
                    reply_router: state.reply_router,
                });
            }
            match control_kind {
                SysControlKind::Suspend => *suspended = true,
                SysControlKind::Resume => *suspended = false,
                _ => {}
            }
            match reply {
                raw::SysReply::Reply {
                    reply_term,
                    state: inner,
                } => {
                    let reply_to = raw::ReplyTo::new(&state.reply_router, from);
                    if let Err(error) = queue_facade_reply(tx, reply_to, reply_term, atom_table) {
                        return stop_for_term_conversion::<G>(
                            tx,
                            pid,
                            "raw_system_reply_conversion_error",
                            error,
                            inner,
                            state.reply_router,
                        )
                        .await;
                    }
                    Served::Continue(FacadeState {
                        inner,
                        reply_router: state.reply_router,
                    })
                }
                raw::SysReply::Ignore { state: inner } => {
                    if control_kind == SysControlKind::GetStatus {
                        let state = FacadeState {
                            inner,
                            reply_router: state.reply_router,
                        };
                        let Some(mailbox) = state.reply_router.native_mailbox() else {
                            return Served::SubstrateClosed(state);
                        };
                        let replied = reply_system_status(
                            tx,
                            pid,
                            from,
                            mailbox,
                            state.reply_router.effects(),
                            *suspended,
                            dreamvm_term::OwnedTerm::portable_atom(Atom::known("$opaque")),
                        )
                        .await;
                        return if replied {
                            Served::Continue(state)
                        } else {
                            Served::SubstrateClosed(state)
                        };
                    }
                    if matches!(
                        control_kind,
                        SysControlKind::Suspend | SysControlKind::Resume
                    ) {
                        let _ = tx.reply_term(from, Atom::known("ok"));
                    } else {
                        drop(from);
                    }
                    Served::Continue(FacadeState {
                        inner,
                        reply_router: state.reply_router,
                    })
                }
            }
        }
        OpenGenServerDelivery::Timeout { message, .. } => {
            drop(message);
            unreachable!("receive-timeout arbitration resolves timeout deliveries")
        }
    }
}

async fn settle_facade_action<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: raw::ReplyRouter,
    mut action: raw::Action<G::State>,
) -> ContinueControl<FacadeState<G>> {
    loop {
        if !reply_router.native_home_is_live() {
            return ContinueControl::Continue(FacadeState {
                inner: action.retire_unpublished(),
                reply_router,
            });
        }
        match action {
            raw::Action::Apply(apply) => {
                let result = reply_router
                    .apply(apply.target, apply.arguments, apply.caught)
                    .await;
                if matches!(result, Err(dreamvm_messaging::ProcessApplyError::Closed))
                    || !reply_router.native_home_is_live()
                {
                    crate::process_tier::retire_native_home_value(result);
                    crate::process_tier::retire_native_home_value(apply.resume);
                    return ContinueControl::Continue(FacadeState {
                        inner: apply.state,
                        reply_router,
                    });
                }
                let mut context = raw::Context::new(&reply_router);
                action = (apply.resume)(apply.state, result, &mut context);
            }
            raw::Action::Request(request) => {
                let result = match request.pending {
                    Ok(pending) => pending.await_reply(request.timeout).await,
                    Err(error) => Err(error),
                };
                if matches!(result, Err(dreamvm_messaging::ProcessCallError::Closed))
                    || !reply_router.native_home_is_live()
                {
                    crate::process_tier::retire_native_home_value(result);
                    crate::process_tier::retire_native_home_value(request.resume);
                    return ContinueControl::Continue(FacadeState {
                        inner: request.state,
                        reply_router,
                    });
                }
                let mut context = raw::Context::new(&reply_router);
                action = (request.resume)(request.state, result, &mut context);
            }
            raw::Action::ContinueWith { state, cont } => {
                let mut context = raw::Context::new(&reply_router);
                action = G::handle_continue(state, cont, &mut context);
            }
            raw::Action::Continue { state } => {
                return ContinueControl::Continue(FacadeState {
                    inner: state,
                    reply_router,
                });
            }
            raw::Action::ContinueTimeout { state, after_ms } => {
                let state = FacadeState {
                    inner: state,
                    reply_router,
                };
                return match timer.arm(tx, pid, Duration::from_millis(after_ms)) {
                    ReceiveTimeoutArm::Armed => ContinueControl::Continue(state),
                    ReceiveTimeoutArm::SubstrateClosed => ContinueControl::SubstrateClosed(state),
                };
            }
            raw::Action::Hibernate { state } => {
                return ContinueControl::Hibernate(FacadeState {
                    inner: state,
                    reply_router,
                });
            }
            raw::Action::Stop { reason, state } => {
                return ContinueControl::Stop {
                    reason,
                    state: FacadeState {
                        inner: state,
                        reply_router,
                    },
                };
            }
        }
    }
}

async fn apply_selected_facade_action<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: raw::ReplyRouter,
    action: raw::Action<G::State>,
) -> Served<FacadeState<G>> {
    match settle_facade_action::<G>(tx, timer, pid, reply_router, action).await {
        ContinueControl::Continue(state) => Served::Continue(state),
        ContinueControl::Hibernate(state) => Served::Hibernate(state),
        ContinueControl::SubstrateClosed(state) => Served::SubstrateClosed(state),
        ContinueControl::Stop { reason, state } => {
            FacadeDriver::<G>::stop_continue(tx, pid, reason, state).await;
            Served::Stopped
        }
    }
}

async fn apply_selected_facade_call_reply<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    atom_table: &AtomTable,
    reply_router: raw::ReplyRouter,
    reply: raw::CallReply<G::State>,
) -> Served<FacadeState<G>> {
    let mut reply = reply;
    loop {
        if !reply_router.native_home_is_live() {
            return Served::Continue(FacadeState {
                inner: reply.retire_unpublished(),
                reply_router,
            });
        }
        if let raw::CallReply::Request(request) = reply {
            let result = match request.pending {
                Ok(pending) => pending.await_reply(request.timeout).await,
                Err(error) => Err(error),
            };
            if matches!(result, Err(dreamvm_messaging::ProcessCallError::Closed))
                || !reply_router.native_home_is_live()
            {
                crate::process_tier::retire_native_home_value(result);
                crate::process_tier::retire_native_home_value(request.resume);
                return Served::Continue(FacadeState {
                    inner: request.state,
                    reply_router,
                });
            }
            let mut context = raw::Context::new(&reply_router);
            reply = (request.resume)(request.state, result, &mut context);
            continue;
        }
        if let raw::CallReply::Apply(apply) = reply {
            let result = reply_router
                .apply(apply.target, apply.arguments, apply.caught)
                .await;
            if matches!(result, Err(dreamvm_messaging::ProcessApplyError::Closed))
                || !reply_router.native_home_is_live()
            {
                crate::process_tier::retire_native_home_value(result);
                crate::process_tier::retire_native_home_value(apply.resume);
                return Served::Continue(FacadeState {
                    inner: apply.state,
                    reply_router,
                });
            }
            reply = {
                let mut context = raw::Context::new(&reply_router);
                (apply.resume)(apply.state, result, &mut context)
            };
            continue;
        }
        return match reply {
            raw::CallReply::Apply(_) => {
                unreachable!("apply action is settled before reply disposition")
            }
            raw::CallReply::Request(_) => {
                unreachable!("request action is settled before reply disposition")
            }

            raw::CallReply::Reply(reply) => {
                if let Err(error) =
                    queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
                {
                    return stop_for_term_conversion::<G>(
                        tx,
                        pid,
                        "raw_reply_conversion_error",
                        error,
                        reply.state,
                        reply_router,
                    )
                    .await;
                }
                Served::Continue(FacadeState {
                    inner: reply.state,
                    reply_router,
                })
            }
            raw::CallReply::ReplyTimeout(reply) => {
                if let Err(error) =
                    queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
                {
                    return stop_for_term_conversion::<G>(
                        tx,
                        pid,
                        "raw_reply_conversion_error",
                        error,
                        reply.state,
                        reply_router,
                    )
                    .await;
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
                if let Err(error) =
                    queue_facade_reply(tx, reply.reply_to, reply.reply_term, atom_table)
                {
                    return stop_for_term_conversion::<G>(
                        tx,
                        pid,
                        "raw_reply_conversion_error",
                        error,
                        reply.state,
                        reply_router,
                    )
                    .await;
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
                let _ = begin_hosted_exit_etf(tx, pid, &reply.reason).await;
                let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut context = raw::Context::new_terminal(&reply_router);
                    G::terminate(reply.reason.clone(), reply.state, &mut context);
                }));
                if let Err(error) =
                    tx.reply_hosted_callback_etf(reply.reply_to.into_inner(), reply.reply_term)
                {
                    tracing::error!(
                        service_pid = ?pid,
                        error = %error,
                        "raw gen_server stop reply could not be converted; callback stop reason wins"
                    );
                }
                if let Err(payload) = termination {
                    std::panic::resume_unwind(payload);
                }
                drop(reply.reason);
                Served::Stopped
            }
            raw::CallReply::StopNoReply { reason, state } => {
                let _ = begin_hosted_exit_etf(tx, pid, &reason).await;
                let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut context = raw::Context::new_terminal(&reply_router);
                    G::terminate(reason.clone(), state, &mut context);
                }));
                if let Err(payload) = termination {
                    std::panic::resume_unwind(payload);
                }
                drop(reason);
                Served::Stopped
            }
        };
    }
}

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

/// Drop one delivery the raw callback API cannot represent.
///
/// A payload holding a native resource has no ETF form. Any process can send
/// one, so it must not stop the service or skip its `terminate`; the service
/// simply never sees the message.
fn skip_unreadable<G: RawGenServer>(
    kind: &str,
    error: &dreamvm_etf::EtfError,
    state: FacadeState<G>,
) -> Served<FacadeState<G>> {
    tracing::warn!(%error, "dropped a {kind} message the raw gen_server API cannot represent");
    Served::Continue(state)
}

async fn stop_for_term_conversion<G: RawGenServer>(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason_tag: &'static str,
    error: dreamvm_etf::EtfError,
    state: G::State,
    reply_router: raw::ReplyRouter,
) -> Served<FacadeState<G>> {
    let callback_reason = EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known(reason_tag)),
        EtfTerm::Binary(error.to_string().into_bytes()),
    ]);
    let _ = begin_hosted_exit_etf(tx, pid, &callback_reason).await;
    let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut context = raw::Context::new_terminal(&reply_router);
        G::terminate(callback_reason.clone(), state, &mut context);
    }));
    if let Err(payload) = termination {
        std::panic::resume_unwind(payload);
    }
    drop(callback_reason);
    Served::Stopped
}

async fn begin_hosted_exit_etf(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason: &EtfTerm,
) -> bool {
    if tx
        .prepare_hosted_exit_etf(pid.to_erly(), reason)
        .await
        .is_err()
    {
        tx.terminate_local(&pid.to_erly());
        false
    } else {
        true
    }
}

async fn begin_selected_hosted_exit(
    tx: &mut DreamSubstrateTx,
    pid: &DreamPid,
    reason: SelectedHostedExitReason,
) -> bool {
    let result = match reason {
        SelectedHostedExitReason::Etf(reason) => {
            tx.prepare_hosted_exit_etf(pid.to_erly(), &reason).await
        }
        SelectedHostedExitReason::Owned(reason) => {
            tx.prepare_hosted_exit_owned(pid.to_erly(), reason).await
        }
    };
    if result.is_err() {
        tx.terminate_local(&pid.to_erly());
        false
    } else {
        true
    }
}
