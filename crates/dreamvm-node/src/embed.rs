//! Named-node configuration for the embedded DREAM runtime.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc::SyncSender;

use dreamvm_host_runtime::{VmConfig, install_net_kernel_host, runtime_assembly};
use dreamvm_term::AtomIndex;
use erly_symbols::{Atom, NodeName};

use crate::runtime::DistributionControl;
use crate::{
    DistributionRuntime, DreamNode, EpmdLease, EpmdStartError, EpmdStrategy, NodeCoordError,
};

/// Configuration for one named, VM-local distribution service.
///
/// The default uses visible distribution, an ephemeral distribution listener,
/// and EPMD in `Auto` mode at `127.0.0.1:4369`. `Auto` borrows a reachable
/// daemon and otherwise hosts one in the VM's Tokio runtime. It does not dial
/// peers or add a periodic reconnect policy. Its [`fmt::Debug`] output redacts
/// the distribution cookie.
#[derive(Clone)]
pub struct NamedNodeConfig {
    name: NodeName,
    cookie: String,
    epmd_strategy: EpmdStrategy,
    epmd_address: SocketAddr,
    listen_address: SocketAddr,
    visible: bool,
    longnames: bool,
    net_ticktime: u32,
    control: Option<SyncSender<DistributionControl>>,
}

impl fmt::Debug for NamedNodeConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NamedNodeConfig")
            .field("name", &self.name)
            .field("cookie", &"[REDACTED]")
            .field("epmd_strategy", &self.epmd_strategy)
            .field("epmd_address", &self.epmd_address)
            .field("listen_address", &self.listen_address)
            .field("visible", &self.visible)
            .field("longnames", &self.longnames)
            .field("net_ticktime", &self.net_ticktime)
            .finish_non_exhaustive()
    }
}

impl PartialEq for NamedNodeConfig {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.cookie == other.cookie
            && self.epmd_strategy == other.epmd_strategy
            && self.epmd_address == other.epmd_address
            && self.listen_address == other.listen_address
            && self.visible == other.visible
            && self.longnames == other.longnames
            && self.net_ticktime == other.net_ticktime
    }
}

impl Eq for NamedNodeConfig {}

impl NamedNodeConfig {
    /// Configure a node identity and its shared authentication cookie.
    #[must_use]
    pub fn new(name: NodeName, cookie: impl Into<String>) -> Self {
        Self {
            name,
            cookie: cookie.into(),
            epmd_strategy: EpmdStrategy::Auto,
            epmd_address: SocketAddr::from((Ipv4Addr::LOCALHOST, 4369)),
            listen_address: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            visible: true,
            longnames: false,
            net_ticktime: 60,
            control: None,
        }
    }

    /// Select how EPMD is obtained and the address nodes use to reach it.
    #[must_use]
    pub fn epmd(mut self, strategy: EpmdStrategy, address: SocketAddr) -> Self {
        self.epmd_strategy = strategy;
        self.epmd_address = address;
        self
    }

    /// Select the local address for the distribution listener.
    ///
    /// Port zero requests an OS-assigned port and is the default.
    #[must_use]
    pub fn listen_address(mut self, address: SocketAddr) -> Self {
        self.listen_address = address;
        self
    }

    /// Select whether peers observe this as a visible or hidden node.
    #[must_use]
    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// Select OTP long-name behavior reported by `net_kernel`.
    #[must_use]
    pub fn longnames(mut self, longnames: bool) -> Self {
        self.longnames = longnames;
        self
    }

    /// Set the network tick time, in seconds.
    ///
    /// The value controls the actual inbound and outbound distribution
    /// connection deadlines as well as `net_kernel:get_net_ticktime/0`. VM
    /// startup rejects zero with [`NamedNodeBootError::InvalidNetTicktime`].
    #[must_use]
    pub fn net_ticktime(mut self, seconds: u32) -> Self {
        self.net_ticktime = seconds;
        self
    }

    pub(crate) fn publish_control(mut self, sender: SyncSender<DistributionControl>) -> Self {
        self.control = Some(sender);
        self
    }
}

/// Add named-node distribution to an embedded [`VmConfig`].
///
/// The service establishes the node name, cookie, creation, listener, and
/// `net_kernel` host before OTP applications start. Application callbacks
/// therefore observe the final node identity, matching static `-name` and
/// `-sname` startup in OTP. One primary scheduler owns each peer connection;
/// sibling workers publish outbound operations and receive process-targeted
/// completions through the scheduler routing layer.
pub trait VmConfigNodeExt {
    /// Attach one named distribution service to this VM.
    #[must_use]
    fn named_node(self, config: NamedNodeConfig) -> Self;
}

impl VmConfigNodeExt for VmConfig {
    fn named_node(self, config: NamedNodeConfig) -> Self {
        runtime_assembly::prepend_runtime_service(self, move |scheduler, runtime| {
            build_named_node(config.clone(), scheduler, runtime)
        })
    }
}

/// Typed projection of a named-node boot failure out of [`BeamBootError`].
///
/// The runtime-service seam is generic, so `Vm::start` retains a service's
/// failure as `dyn Error` behind [`BeamBootStage::RuntimeService`]. For the
/// DREAM-shipped named-node service this trait recovers the concrete
/// [`NamedNodeBootError`] without asking applications to downcast. The
/// pattern is the one to follow for future DREAM-shipped runtime services:
/// the extension trait lives beside the service's error type, in the crate
/// that owns it, because the boot-error crate sits below the service in the
/// layer graph and cannot name it.
///
/// [`BeamBootError`]: dreamvm_host_runtime::BeamBootError
/// [`BeamBootStage::RuntimeService`]: dreamvm_host_runtime::BeamBootStage::RuntimeService
pub trait BeamBootErrorNodeExt {
    /// Return the named-node boot failure, when this is that service.
    fn as_named_node_source(&self) -> Option<&NamedNodeBootError>;
}

impl BeamBootErrorNodeExt for dreamvm_host_runtime::BeamBootError {
    fn as_named_node_source(&self) -> Option<&NamedNodeBootError> {
        self.as_runtime_service_source()?
            .downcast_ref::<NamedNodeBootError>()
    }
}

/// Why a configured named node could not start.
#[derive(Debug, thiserror::Error)]
pub enum NamedNodeBootError {
    /// Distribution must not use an empty authentication cookie.
    #[error("named-node cookie must not be empty")]
    EmptyCookie,
    /// The configured network tick time was zero.
    #[error("named-node net tick time must be at least 1 second, got {seconds}")]
    InvalidNetTicktime {
        /// The rejected duration.
        seconds: u32,
    },
    /// Another process already owns the VM-local `net_kernel` name.
    #[error("cannot install named-node service because net_kernel is already registered")]
    NetKernelAlreadyRegistered,
    /// The VM has no process slot available for the `net_kernel` host.
    #[error("cannot install named-node service because the VM process limit has been reached")]
    ProcessLimit(#[from] dreamvm_process::SpawnLimitError),
    /// EPMD could not be acquired according to the configured strategy.
    #[error("could not acquire EPMD: {0}")]
    Epmd(#[from] EpmdStartError),
    /// The distribution coordinator or listener could not start.
    #[error("could not start distribution node: {0}")]
    Node(#[from] NodeCoordError),
}

fn build_named_node(
    config: NamedNodeConfig,
    scheduler: &mut dreamvm_sched::Scheduler,
    runtime: &tokio::runtime::Handle,
) -> Result<DistributionRuntime, NamedNodeBootError> {
    let canonical_name = config.name.clone();
    if config.cookie.is_empty() {
        return Err(NamedNodeBootError::EmptyCookie);
    }
    let net_ticktime = (config.net_ticktime > 0)
        .then_some(config.net_ticktime)
        .ok_or(NamedNodeBootError::InvalidNetTicktime {
            seconds: config.net_ticktime,
        })?;

    let net_kernel = Atom::from_utf8(b"net_kernel").expect("net_kernel is a valid atom");
    if scheduler
        .process_services()
        .whereis_name(&AtomIndex::pack(net_kernel, 0, 0))
        .is_some()
    {
        return Err(NamedNodeBootError::NetKernelAlreadyRegistered);
    }
    let node_name = Atom::from_utf8(config.name.as_str().as_bytes())
        .expect("a validated node name always fits in a BEAM atom");

    let init_args = {
        let current = scheduler.init_args();
        current.as_ref().clone()
    };
    scheduler.set_init_args(init_args.with_static_node_longnames(config.longnames));

    runtime.block_on(async move {
        let epmd = EpmdLease::start(config.epmd_strategy, config.epmd_address).await?;
        let epmd_address = epmd.address();
        let mut node = match DreamNode::with_epmd_in_domain(
            config.name.clone(),
            &config.cookie,
            scheduler.arc_atom_table(),
            epmd_address,
            scheduler.vm_identity_domain().clone(),
        ) {
            Ok(node) => node
                .with_io_accounting(scheduler.io_accounting())
                .with_net_ticktime(std::time::Duration::from_secs(u64::from(
                    config.net_ticktime,
                )))
                .with_visibility(config.visible)
                .with_native_callback_handle(scheduler.native_callback_handle())
                .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit())
                // Outgoing handshakes read the VM cookie store at dial time, so
                // `erlang:set_cookie/{1,2}` reaches the wire (OTP's
                // `auth:get_cookie(Node)` per handshake).
                .with_cookie_resolver(std::sync::Arc::new(crate::VmCookieResolver::new(
                    scheduler.vm_registries(),
                ))),
            Err(error) => {
                epmd.shutdown().await;
                return Err(error.into());
            }
        };
        if let Err(error) = node.listen(config.listen_address).await {
            epmd.shutdown().await;
            return Err(error.into());
        }

        let registries = scheduler.vm_registries();
        dreamvm_bif_erlang::lifecycle::seed_default_cookie(&registries, &config.cookie);
        dreamvm_bif_erlang::lifecycle::seed_node_alive(&registries, true);
        dreamvm_bif_erlang::lifecycle::seed_live_node(&registries, config.name.as_str());
        let creation = node.node_creation();
        dreamvm_bif_erlang::lifecycle::seed_node_creation(&registries, creation);
        if let Err(error) = install_net_kernel_host(
            scheduler,
            node_name.clone(),
            net_ticktime,
            config.longnames,
            runtime,
        ) {
            node.stop_listening();
            node.finish_distribution_stop();
            epmd.shutdown().await;
            return Err(NamedNodeBootError::ProcessLimit(error));
        }
        // Settle the host's registration before an application callback can
        // resolve `whereis(net_kernel)`.
        let _ = scheduler.run_one();

        let mut distribution = DistributionRuntime::new(node, Some(epmd));
        distribution.set_coordinator_notify(scheduler.scheduler_inbox_notify());
        distribution.set_worker_node_name(canonical_name);
        if let Some(publisher) = config.control {
            let control = distribution.enable_control();
            let _ = publisher.send(control);
        }
        Ok(distribution)
    })
}

#[cfg(test)]
mod multi_scheduler_tests {
    use std::collections::HashMap;
    use std::convert::Infallible;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::Duration;

    use dreamvm_host_runtime::{
        SchedulerRuntimeService, SchedulerTopology, ShutdownOutcome, Vm, VmConfig, runtime_assembly,
    };
    use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
    use dreamvm_process::{
        DistExitTarget, DistMonitorTarget, DistSpawnCleanupState, DistSpawnReplyState, ExitReason,
        MonitorNodesOpts, MonitorObject, OutgoingMonitorTarget, PendingDistDemonitor,
        PendingDistExit, PendingDistLink, PendingDistMonitor, PendingDistSpawnRequest,
        PendingDistUnlink, Process, ProcessStatus, SpawnOpts, signal_queue::Signal,
    };
    use dreamvm_resources::{DistInbox, connect_queue::ConnectReq};
    use dreamvm_sched::{EntryPoint, Scheduler};
    use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
    use erly_erldist::{AltactTarget, SpawnOption, SpawnReplyFlags, SpawnResult};
    use erly_erldist_tokio::{
        AsyncAdapter, ConnectOptions, DFlag, DistEvent, DistMessage, HandshakeIdentity,
        HandshakeRole, connect,
    };
    use erly_etf::Term as EtfTerm;
    use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

    use super::{NamedNodeConfig, build_named_node};
    use crate::{DreamNode, EpmdLease, EpmdStrategy};

    /// The `[link, monitor]` wire option list a linked+monitored spawn request
    /// carries, in the order OTP's rebuild emits it.
    fn link_monitor_opts() -> Term {
        Term::cons(
            Term::atom(Atom::known("link")),
            Term::cons(Term::atom(Atom::known("monitor")), Term::nil()),
        )
    }

    const NODE: &str = "multi_send_embed@127.0.0.1";
    const PEER: &str = "multi_send_peer@127.0.0.1";
    const COOKIE: &str = "multi_scheduler_send_cookie";

    fn exact_pid(scheduler: &Scheduler, pid: Pid) -> DreamPid {
        scheduler
            .vm_identity_domain()
            .mint_pid(pid.id(), pid.serial())
            .expect("test fixture pid is valid")
    }

    fn exact_ref(scheduler: &Scheduler, reference: Ref) -> dreamvm_term::Ref {
        scheduler
            .vm_identity_domain()
            .mint_ref_words(reference.ids())
            .expect("test fixture reference is valid")
    }

    fn spawn_suspended_scheduler_process(scheduler: &mut Scheduler) -> DreamPid {
        let module_name = scheduler
            .atom_table()
            .intern("relationship_routing_probe")
            .expect("probe module name is internable");
        let function = scheduler
            .atom_table()
            .intern("run")
            .expect("probe function name is internable");
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        let pid = scheduler.spawn(
            DreamModule::with_defaults(
                module_name,
                vec![FunctionIr {
                    name: function.clone(),
                    arity: 0,
                    entry: Label(1),
                }],
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::Jump { label: Label(1) },
                ],
                labels,
            ),
            EntryPoint {
                function,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        scheduler
            .process_table_mut()
            .get_mut(&pid)
            .expect("new relationship probe remains resident")
            .status = ProcessStatus::Suspended;
        pid
    }

    fn monitor_target(target: &DreamPid, watched_name: Option<&Atom>) -> DistMonitorTarget {
        match watched_name {
            Some(name) => DistMonitorTarget::Name {
                node: target.node_atom(),
                name: name.clone(),
            },
            None => DistMonitorTarget::Pid(target.clone()),
        }
    }

    #[tokio::test]
    async fn rejected_named_service_keeps_the_prior_identity_snapshot() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let before_activation = scheduler.eval_handle();
        let prior = before_activation.vm_identity_domain().wire_identity();
        let config = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), "");

        let error =
            match build_named_node(config, &mut scheduler, &tokio::runtime::Handle::current()) {
                Ok(distribution) => {
                    distribution.finish_shutdown().await;
                    panic!("an empty cookie rejects the embedded named service");
                }
                Err(error) => error,
            };

        assert!(matches!(error, super::NamedNodeBootError::EmptyCookie));
        assert_eq!(
            before_activation.vm_identity_domain().wire_identity(),
            prior,
            "a rejected embedded activation must not mutate retained handles"
        );
    }

    struct SendProducer {
        trigger: Arc<AtomicBool>,
        target: DreamPid,
        source: mpsc::Sender<u32>,
        worker: bool,
        sent: bool,
    }

    struct RelationshipProducer {
        trigger: Arc<AtomicBool>,
        cancel: Arc<AtomicBool>,
        target: DreamPid,
        watched_name: Option<Atom>,
        completion_ref: DreamRef,
        cancel_ref: DreamRef,
        setup: mpsc::Sender<(u32, DreamPid)>,
        down: mpsc::Sender<u32>,
        worker: bool,
        watcher: Option<DreamPid>,
        cancelled: bool,
        reported_down: bool,
    }

    struct AutoConnectMonitorProducer {
        trigger: Arc<AtomicBool>,
        target: DreamPid,
        ref_: DreamRef,
        setup: mpsc::Sender<(u32, DreamPid)>,
        connected: mpsc::Sender<bool>,
        worker: bool,
        queued: bool,
    }

    struct ExitProducer {
        trigger: Arc<AtomicBool>,
        target: DreamPid,
        alias: DreamRef,
        source: mpsc::Sender<u32>,
        worker: bool,
        queued: bool,
    }

    struct LinkLifecycleProducer {
        trigger: Arc<AtomicBool>,
        unlink: Arc<AtomicBool>,
        unlink_target: DreamPid,
        exit_target: DreamPid,
        setup: mpsc::Sender<(u32, DreamPid, DreamPid)>,
        unlink_ack: mpsc::Sender<u32>,
        peer_exit: mpsc::Sender<u32>,
        worker: bool,
        unlinker: Option<DreamPid>,
        exit_receiver: Option<DreamPid>,
        unlink_queued: bool,
        reported_ack: bool,
        reported_exit: bool,
    }

    struct MonitorFailureProducer {
        trigger: Arc<AtomicBool>,
        target: DreamPid,
        watched_name: Option<Atom>,
        ref_: DreamRef,
        setup: mpsc::Sender<(u32, DreamPid)>,
        down: mpsc::Sender<u32>,
        worker: bool,
        watcher: Option<DreamPid>,
        reported_down: bool,
    }

    struct NodeDownLifecycleProducer {
        trigger: Arc<AtomicBool>,
        target: DreamPid,
        ref_: DreamRef,
        setup: mpsc::Sender<(u32, DreamPid)>,
        completed: mpsc::Sender<(u32, bool, bool, bool)>,
        worker: bool,
        owner: Option<DreamPid>,
        reported: bool,
    }

    struct WorkerNoprocReplyProducer {
        trigger: Arc<AtomicBool>,
        watcher: DreamPid,
        target: DreamPid,
        ref_: DreamRef,
        source: mpsc::Sender<u32>,
        worker: bool,
        queued: bool,
    }

    struct NodeLifecycleObserver {
        peer: Atom,
        ready: mpsc::Sender<(u32, DreamPid)>,
        observed: mpsc::Sender<(u32, usize, usize)>,
        worker: bool,
        owner: Option<DreamPid>,
        last_counts: (usize, usize),
    }

    struct AutoConnectSendProducer {
        trigger: Arc<AtomicBool>,
        target: DreamPid,
        source: mpsc::Sender<u32>,
        connected: mpsc::Sender<bool>,
        worker: bool,
        queued: bool,
    }

    struct MigrationMonitorProducer {
        trigger: Arc<AtomicBool>,
        evacuate: Arc<AtomicBool>,
        target: DreamPid,
        ref_: DreamRef,
        owner: Arc<Mutex<Option<DreamPid>>>,
        setup: mpsc::Sender<(u32, DreamPid)>,
        migrated: mpsc::Sender<(u32, DreamPid)>,
        down: mpsc::Sender<u32>,
        down_reported: Arc<AtomicBool>,
        worker: bool,
        initialized: bool,
        evacuation_requested: bool,
        migration_reported: bool,
    }

    struct ShutdownSendProducer {
        target: DreamPid,
        source: mpsc::Sender<u32>,
        worker: bool,
    }

    struct SpawnRequestProducer {
        trigger: Arc<AtomicBool>,
        target_node: NodeName,
        setup: mpsc::Sender<(u32, DreamPid, DreamRef)>,
        reply: mpsc::Sender<(u32, String)>,
        worker: bool,
        requester: Option<(DreamPid, DreamRef)>,
        reported_reply: bool,
    }

    struct InboundSpawnProducer {
        trigger: Arc<AtomicBool>,
        exit_child: Arc<AtomicBool>,
        requester: DreamPid,
        request_ref: DreamRef,
        spawned: mpsc::Sender<(u32, DreamPid)>,
        worker: bool,
        queued: bool,
        child: Option<DreamPid>,
        exited: bool,
    }

    struct AbandonedSpawnProducer {
        trigger: Arc<AtomicBool>,
        abandon: Arc<AtomicBool>,
        target_node: NodeName,
        setup: mpsc::Sender<(u32, DreamPid, DreamRef)>,
        abandoned: mpsc::Sender<u32>,
        worker: bool,
        requester: Option<(DreamPid, DreamRef)>,
        cleanup_recorded: bool,
    }

    struct InboundNameMonitorTarget {
        name: Atom,
        rename: Arc<AtomicBool>,
        exit_original: Arc<AtomicBool>,
        ready: mpsc::Sender<(u32, DreamPid, DreamPid)>,
        rename_done: mpsc::Sender<()>,
        monitor_seen: mpsc::Sender<(u32, DreamPid)>,
        demonitor_seen: mpsc::Sender<(u32, DreamPid)>,
        worker: bool,
        original: Option<DreamPid>,
        replacement: Option<DreamPid>,
        renamed: bool,
        exited: bool,
        active_monitors: HashMap<(u32, (u32, u32)), DreamPid>,
    }

    fn process_has_monitor_down(
        process: &Process,
        ref_: &DreamRef,
        target: &DreamPid,
        watched_name: Option<&Atom>,
        reason_name: &str,
    ) -> bool {
        let object_matches_signal = |object: &MonitorObject| match (object, watched_name) {
            (MonitorObject::Pid(pid), None) => pid == target,
            (MonitorObject::Name { name, node }, Some(expected_name)) => {
                name.atom() == expected_name && node.atom() == &target.node_atom()
            }
            _ => false,
        };
        let queued = process.inbox.signal_iter().any(|signal| {
            matches!(
                signal,
                Signal::Down {
                    ref_id,
                    object,
                    reason,
                } if ref_id == ref_
                    && object_matches_signal(object)
                    && reason
                        .as_atom()
                        .is_some_and(|atom| atom.atom().as_str() == reason_name)
            )
        });
        let object_matches_message = |object: &Term| match watched_name {
            None => matches!(object.view(), ReprView::Pid(pid) if pid == target),
            Some(expected_name) => {
                let ReprView::Tuple(elements) = object.view() else {
                    return false;
                };
                elements.len() == 2
                    && matches!(elements[0].view(), ReprView::Atom(name) if name.atom() == expected_name)
                    && matches!(elements[1].view(), ReprView::Atom(node) if node.atom() == &target.node_atom())
            }
        };
        let materialized = process.inbox.message_iter().any(|message| {
            let ReprView::Tuple(elements) = message.view() else {
                return false;
            };
            elements.len() == 5
                && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
                && matches!(elements[1].view(), ReprView::Ref(actual) if actual == ref_)
                && matches!(elements[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "process")
                && object_matches_message(&elements[3])
                && matches!(elements[4].view(), ReprView::Atom(atom) if atom.atom().as_str() == reason_name)
        });
        queued || materialized
    }

    fn process_has_link_exit(process: &Process, target: &DreamPid, reason_name: &str) -> bool {
        let queued = process.inbox.signal_iter().any(|signal| {
            matches!(
                signal,
                Signal::Exit {
                    from,
                    reason: ExitReason::Abnormal(reason),
                    link_exit: true,
                    ..
                } if from == target
                    && reason
                        .as_atom()
                        .is_some_and(|atom| atom.atom().as_str() == reason_name)
            )
        });
        let materialized = process.inbox.message_iter().any(|message| {
            let ReprView::Tuple(elements) = message.view() else {
                return false;
            };
            elements.len() == 3
                && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "EXIT")
                && matches!(elements[1].view(), ReprView::Pid(pid) if pid == target)
                && matches!(elements[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == reason_name)
        });
        queued || materialized
    }

    fn process_has_nodedown(process: &Process, node: &Atom) -> bool {
        process.inbox.message_iter().any(|message| {
            let ReprView::Tuple(elements) = message.view() else {
                return false;
            };
            elements.len() == 2
                && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "nodedown")
                && matches!(elements[1].view(), ReprView::Atom(actual) if actual.atom() == node)
        })
    }

    fn process_node_event_counts(process: &Process, node: &Atom) -> (usize, usize) {
        process
            .inbox
            .message_iter()
            .filter_map(|message| {
                let ReprView::Tuple(elements) = message.view() else {
                    return None;
                };
                if elements.len() < 2
                    || !matches!(elements[1].view(), ReprView::Atom(actual) if actual.atom() == node)
                {
                    return None;
                }
                match elements[0].view() {
                    ReprView::Atom(tag) if tag.atom().as_str() == "nodeup" => Some((1, 0)),
                    ReprView::Atom(tag) if tag.atom().as_str() == "nodedown" => Some((0, 1)),
                    _ => None,
                }
            })
            .fold((0, 0), |(ups, downs), (up, down)| {
                (ups + up, downs + down)
            })
    }

    impl SchedulerRuntimeService for InboundNameMonitorTarget {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                name: self.name.clone(),
                rename: Arc::clone(&self.rename),
                exit_original: Arc::clone(&self.exit_original),
                ready: self.ready.clone(),
                rename_done: self.rename_done.clone(),
                monitor_seen: self.monitor_seen.clone(),
                demonitor_seen: self.demonitor_seen.clone(),
                worker: true,
                original: None,
                replacement: None,
                renamed: false,
                exited: false,
                active_monitors: HashMap::new(),
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker {
                return;
            }
            if self.original.is_none() {
                let original = spawn_suspended_scheduler_process(scheduler);
                let replacement = spawn_suspended_scheduler_process(scheduler);
                let name = scheduler
                    .atom_table()
                    .intern(self.name.as_str())
                    .expect("registered monitor name is internable");
                scheduler
                    .process_table_mut()
                    .register_name(name, original.clone())
                    .expect("test name starts unregistered");
                self.ready
                    .send((
                        scheduler.scheduler_id().get(),
                        original.clone(),
                        replacement.clone(),
                    ))
                    .expect("test still awaits inbound monitor targets");
                self.original = Some(original);
                self.replacement = Some(replacement);
            }

            let original = self.original.as_ref().expect("target initialized").clone();
            let replacement = self
                .replacement
                .as_ref()
                .expect("replacement initialized")
                .clone();
            let mut live_targets = vec![replacement.clone()];
            if !self.exited {
                live_targets.push(original.clone());
            }
            for target in &live_targets {
                let signals = {
                    let process = scheduler
                        .process_table_mut()
                        .get_mut(target)
                        .expect("live inbound monitor target remains resident");
                    std::iter::from_fn(|| process.next_signal()).collect::<Vec<_>>()
                };
                for signal in signals {
                    match signal {
                        Signal::Monitor { ref_id, by } => {
                            scheduler
                                .process_table_mut()
                                .get_mut(target)
                                .expect("monitor target remains resident")
                                .rare_mut()
                                .monitors_in
                                .insert(ref_id.clone(), by);
                        }
                        Signal::Demonitor { ref_id } => {
                            scheduler
                                .process_table_mut()
                                .get_mut(target)
                                .expect("demonitor target remains resident")
                                .rare_mut()
                                .monitors_in
                                .remove(&ref_id);
                        }
                        other => panic!("unexpected signal on inert monitor target: {other:?}"),
                    }
                }
            }

            let identity_domain = scheduler.vm_identity_domain();
            let current_monitors: HashMap<(u32, (u32, u32)), DreamPid> = live_targets
                .iter()
                .flat_map(|target| {
                    scheduler
                        .process_table()
                        .get(target)
                        .into_iter()
                        .flat_map(|process| process.rare_opt())
                        .flat_map(|rare| rare.monitors_in.keys())
                        .map(|ref_| {
                            let target_key = target
                                .local_parts(identity_domain)
                                .expect("a monitored test target belongs to this VM");
                            ((ref_.ids()[0], target_key), target.clone())
                        })
                })
                .collect();
            for (key, target) in &current_monitors {
                if self.active_monitors.contains_key(key) {
                    continue;
                }
                self.monitor_seen
                    .send((key.0, target.clone()))
                    .expect("test still awaits monitor setup");
            }
            for (key, target) in &self.active_monitors {
                if current_monitors.contains_key(key) {
                    continue;
                }
                self.demonitor_seen
                    .send((key.0, target.clone()))
                    .expect("test still awaits monitor teardown");
            }
            self.active_monitors = current_monitors;

            if self.rename.load(Ordering::Acquire) && !self.renamed {
                self.renamed = true;
                let name = scheduler
                    .atom_table()
                    .intern(self.name.as_str())
                    .expect("registered monitor name remains internable");
                assert!(scheduler.process_table_mut().unregister_name(&name));
                scheduler
                    .process_table_mut()
                    .register_name(name, replacement)
                    .expect("replacement takes the released name");
                self.rename_done
                    .send(())
                    .expect("test still awaits name reassignment");
            }
            if self.exit_original.load(Ordering::Acquire) && !self.exited {
                self.exited = true;
                self.active_monitors.retain(|_, target| target != &original);
                let finished = Term::atom(Atom::from_utf8(b"finished").expect("static exit atom"));
                scheduler
                    .terminate_process(&original, dreamvm_process::ExitReason::Abnormal(finished));
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for SendProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                target: self.target.clone(),
                source: self.source.clone(),
                worker: true,
                sent: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || self.sent || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            self.sent = true;
            let from = scheduler.process_table_mut().spawn(SpawnOpts::default());
            scheduler
                .process_table_mut()
                .get_mut(&from)
                .expect("new sender remains resident on its worker")
                .status = ProcessStatus::Suspended;
            assert_eq!(
                scheduler
                    .process_table()
                    .identity_domain()
                    .wire_identity()
                    .node()
                    .as_str(),
                NODE,
                "the named runtime installs its static identity on every worker"
            );
            let target = Term::pid(self.target.clone());
            scheduler
                .process_table_mut()
                .deliver_send(&from, &target, &Term::int(4242), false)
                .expect("ordinary BEAM send resolution queues the remote target");
            self.source
                .send(scheduler.scheduler_id().get())
                .expect("test still awaits the producing scheduler id");
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for RelationshipProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                cancel: Arc::clone(&self.cancel),
                target: self.target.clone(),
                watched_name: self.watched_name.clone(),
                completion_ref: self.completion_ref.clone(),
                cancel_ref: self.cancel_ref.clone(),
                setup: self.setup.clone(),
                down: self.down.clone(),
                worker: true,
                watcher: None,
                cancelled: false,
                reported_down: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || !self.trigger.load(Ordering::Acquire) {
                return;
            }

            if self.watcher.is_none() {
                let watcher = scheduler.process_table_mut().spawn(SpawnOpts::default());
                let watched_name_indices = self.watched_name.as_ref().map(|name| {
                    (
                        scheduler
                            .atom_table()
                            .intern(name.as_str())
                            .expect("registered monitor name is internable"),
                        scheduler
                            .atom_table()
                            .intern(self.target.node_atom().as_str())
                            .expect("remote monitor node is internable"),
                    )
                });
                let completion_ref = self.completion_ref.clone();
                let cancel_ref = self.cancel_ref.clone();
                let process = scheduler
                    .process_table_mut()
                    .get_mut(&watcher)
                    .expect("new watcher remains resident on its worker");
                process.status = ProcessStatus::Suspended;
                let target = match watched_name_indices {
                    Some((name, node)) => OutgoingMonitorTarget::Name {
                        name,
                        node,
                        resolved_local_pid: None,
                    },
                    None => OutgoingMonitorTarget::Pid(self.target.clone()),
                };
                process
                    .rare_mut()
                    .monitors_out
                    .insert(completion_ref, target.clone());
                process.rare_mut().monitors_out.insert(cancel_ref, target);

                for ref_ in [&self.completion_ref, &self.cancel_ref] {
                    scheduler
                        .process_table_mut()
                        .pending_dist_monitors
                        .push(PendingDistMonitor {
                            watcher: watcher.clone(),
                            target: monitor_target(&self.target, self.watched_name.as_ref()),
                            ref_: ref_.clone(),
                        });
                }
                self.setup
                    .send((scheduler.scheduler_id().get(), watcher.clone()))
                    .expect("test still awaits relationship setup");
                self.watcher = Some(watcher);
            }

            let watcher = self.watcher.as_ref().expect("watcher was initialized");
            if self.cancel.load(Ordering::Acquire) && !self.cancelled {
                self.cancelled = true;
                let cancel_ref = self.cancel_ref.clone();
                scheduler
                    .process_table_mut()
                    .get_mut(watcher)
                    .expect("suspended watcher remains resident")
                    .rare_mut()
                    .monitors_out
                    .remove(&cancel_ref);
                scheduler
                    .process_table_mut()
                    .pending_dist_demonitors
                    .push(PendingDistDemonitor {
                        watcher: watcher.clone(),
                        target: monitor_target(&self.target, self.watched_name.as_ref()),
                        ref_: self.cancel_ref.clone(),
                    });
            }

            if self.reported_down {
                return;
            }
            let saw_expected_down = scheduler
                .process_table()
                .get(watcher)
                .is_some_and(|process| {
                    process_has_monitor_down(
                        process,
                        &self.completion_ref,
                        &self.target,
                        self.watched_name.as_ref(),
                        "finished",
                    )
                });
            if saw_expected_down {
                self.reported_down = true;
                self.down
                    .send(scheduler.scheduler_id().get())
                    .expect("test still awaits monitor completion");
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for AutoConnectMonitorProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                target: self.target.clone(),
                ref_: self.ref_.clone(),
                setup: self.setup.clone(),
                connected: self.connected.clone(),
                worker: true,
                queued: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || self.queued || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            self.queued = true;

            let watcher = scheduler.process_table_mut().spawn(SpawnOpts::default());
            let monitor_ref = self.ref_.clone();
            scheduler
                .process_table_mut()
                .get_mut(&watcher)
                .expect("new watcher remains resident on scheduler 2")
                .rare_mut()
                .monitors_out
                .insert(monitor_ref, OutgoingMonitorTarget::Pid(self.target.clone()));

            let peer = NodeName::parse(self.target.node_atom().as_str()).unwrap();
            let state = scheduler.connect_state();
            assert!(
                state.mark_pending(&peer),
                "the worker owns the first auto-connect request"
            );
            let connected = self.connected.clone();
            state.push(ConnectReq {
                node: peer.clone(),
                reply: Some(Box::new(move |result| {
                    connected
                        .send(result)
                        .expect("test still awaits the connect result");
                })),
            });
            scheduler
                .process_table_mut()
                .pending_dist_monitors
                .push(PendingDistMonitor {
                    watcher: watcher.clone(),
                    target: DistMonitorTarget::Pid(self.target.clone()),
                    ref_: self.ref_.clone(),
                });
            self.setup
                .send((scheduler.scheduler_id().get(), watcher))
                .expect("test still awaits worker setup");
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for ExitProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                target: self.target.clone(),
                alias: self.alias.clone(),
                source: self.source.clone(),
                worker: true,
                queued: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || self.queued || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            self.queued = true;
            let from = scheduler.process_table_mut().spawn(SpawnOpts::default());
            scheduler
                .process_table_mut()
                .get_mut(&from)
                .expect("new exit sender remains resident on its worker")
                .status = ProcessStatus::Suspended;
            let target_node = NodeName::parse(self.target.node_atom().as_str()).unwrap();
            scheduler.process_table_mut().pending_dist_exits.extend([
                PendingDistExit {
                    target_node: target_node.clone(),
                    from: from.clone(),
                    to: DistExitTarget::Pid(self.target.clone()),
                    reason: OffHeapTerm::detach(&Term::atom(Atom::known("worker_pid_exit"))),
                    priority: false,
                },
                PendingDistExit {
                    target_node,
                    from,
                    to: DistExitTarget::Alias(self.alias.clone()),
                    reason: OffHeapTerm::detach(&Term::atom(Atom::known("worker_alias_exit"))),
                    priority: true,
                },
            ]);
            self.source
                .send(scheduler.scheduler_id().get())
                .expect("test still awaits the exit producer");
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for LinkLifecycleProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                unlink: Arc::clone(&self.unlink),
                unlink_target: self.unlink_target.clone(),
                exit_target: self.exit_target.clone(),
                setup: self.setup.clone(),
                unlink_ack: self.unlink_ack.clone(),
                peer_exit: self.peer_exit.clone(),
                worker: true,
                unlinker: None,
                exit_receiver: None,
                unlink_queued: false,
                reported_ack: false,
                reported_exit: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || !self.trigger.load(Ordering::Acquire) {
                return;
            }

            if self.unlinker.is_none() {
                let unlinker = spawn_suspended_scheduler_process(scheduler);
                let exit_receiver = spawn_suspended_scheduler_process(scheduler);
                for (local, remote) in [
                    (&unlinker, &self.unlink_target),
                    (&exit_receiver, &self.exit_target),
                ] {
                    let process = scheduler
                        .process_table_mut()
                        .get_mut(local)
                        .expect("new linker remains resident on scheduler 2");
                    process.flags.trap_exit = true;
                    process.rare_mut().links.insert(remote.clone());
                    scheduler
                        .process_table_mut()
                        .pending_dist_links
                        .push(PendingDistLink {
                            target_node: NodeName::parse(remote.node_atom().as_str()).unwrap(),
                            local: local.clone(),
                            remote: remote.clone(),
                        });
                }
                self.setup
                    .send((
                        scheduler.scheduler_id().get(),
                        unlinker.clone(),
                        exit_receiver.clone(),
                    ))
                    .expect("test still awaits link setup");
                self.unlinker = Some(unlinker);
                self.exit_receiver = Some(exit_receiver);
            }

            let unlinker = self.unlinker.as_ref().expect("unlinker was initialized");
            if self.unlink.load(Ordering::Acquire) && !self.unlink_queued {
                self.unlink_queued = true;
                const UNLINK_ID: u64 = 73;
                scheduler
                    .process_table_mut()
                    .get_mut(unlinker)
                    .expect("suspended unlinker remains resident")
                    .rare_mut()
                    .links_unlinking
                    .insert(self.unlink_target.clone(), UNLINK_ID);
                scheduler
                    .process_table_mut()
                    .pending_dist_unlinks
                    .push(PendingDistUnlink {
                        target_node: NodeName::parse(self.unlink_target.node_atom().as_str())
                            .unwrap(),
                        id: UNLINK_ID,
                        local: unlinker.clone(),
                        remote: self.unlink_target.clone(),
                    });
            }

            if !self.reported_ack
                && scheduler
                    .process_table()
                    .get(unlinker)
                    .is_some_and(|process| {
                        let queued = process.inbox.signal_iter().any(|signal| {
                            matches!(signal, Signal::UnlinkAck { from, id }
                                if from.node_atom() == self.unlink_target.node_atom()
                                    && from.id() == self.unlink_target.id()
                                && *id == 73)
                        });
                        let applied = process.rare_opt().is_some_and(|rare| {
                            !rare.links.contains(&self.unlink_target)
                                && !rare.links_unlinking.contains_key(&self.unlink_target)
                        });
                        queued || applied
                    })
            {
                self.reported_ack = true;
                self.unlink_ack
                    .send(scheduler.scheduler_id().get())
                    .expect("test still awaits unlink ack");
            }

            let exit_receiver = self
                .exit_receiver
                .as_ref()
                .expect("exit receiver was initialized");
            if !self.reported_exit
                && scheduler
                    .process_table()
                    .get(exit_receiver)
                    .is_some_and(|process| {
                        let applied = process
                            .rare_opt()
                            .is_some_and(|rare| !rare.links.contains(&self.exit_target));
                        process_has_link_exit(process, &self.exit_target, "peer_finished")
                            || applied
                    })
            {
                self.reported_exit = true;
                self.peer_exit
                    .send(scheduler.scheduler_id().get())
                    .expect("test still awaits peer exit");
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for MonitorFailureProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                target: self.target.clone(),
                watched_name: self.watched_name.clone(),
                ref_: self.ref_.clone(),
                setup: self.setup.clone(),
                down: self.down.clone(),
                worker: true,
                watcher: None,
                reported_down: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            if self.watcher.is_none() {
                let watcher = scheduler.process_table_mut().spawn(SpawnOpts::default());
                let watched_name_indices = self.watched_name.as_ref().map(|name| {
                    (
                        scheduler
                            .atom_table()
                            .intern(name.as_str())
                            .expect("registered monitor name is internable"),
                        scheduler
                            .atom_table()
                            .intern(self.target.node_atom().as_str())
                            .expect("remote monitor node is internable"),
                    )
                });
                let monitor_ref = self.ref_.clone();
                let process = scheduler
                    .process_table_mut()
                    .get_mut(&watcher)
                    .expect("new watcher remains resident on scheduler 2");
                process.status = ProcessStatus::Suspended;
                let target = match watched_name_indices {
                    Some((name, node)) => OutgoingMonitorTarget::Name {
                        name,
                        node,
                        resolved_local_pid: None,
                    },
                    None => OutgoingMonitorTarget::Pid(self.target.clone()),
                };
                process.rare_mut().monitors_out.insert(monitor_ref, target);
                scheduler
                    .process_table_mut()
                    .pending_dist_monitors
                    .push(PendingDistMonitor {
                        watcher: watcher.clone(),
                        target: monitor_target(&self.target, self.watched_name.as_ref()),
                        ref_: self.ref_.clone(),
                    });
                self.setup
                    .send((scheduler.scheduler_id().get(), watcher.clone()))
                    .expect("test still awaits failed monitor setup");
                self.watcher = Some(watcher);
            }

            let watcher = self.watcher.as_ref().expect("watcher was initialized");
            if !self.reported_down
                && scheduler
                    .process_table()
                    .get(watcher)
                    .is_some_and(|process| {
                        process_has_monitor_down(
                            process,
                            &self.ref_,
                            &self.target,
                            self.watched_name.as_ref(),
                            "noconnection",
                        )
                    })
            {
                self.reported_down = true;
                self.down
                    .send(scheduler.scheduler_id().get())
                    .expect("test still awaits failed monitor DOWN");
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for NodeDownLifecycleProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                target: self.target.clone(),
                ref_: self.ref_.clone(),
                setup: self.setup.clone(),
                completed: self.completed.clone(),
                worker: true,
                owner: None,
                reported: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            if self.owner.is_none() {
                let owner = spawn_suspended_scheduler_process(scheduler);
                let monitor_ref = self.ref_.clone();
                let process = scheduler
                    .process_table_mut()
                    .get_mut(&owner)
                    .expect("new relationship owner remains on scheduler 2");
                process.flags.trap_exit = true;
                process
                    .flags
                    .monitor_nodes_subscribe(MonitorNodesOpts::BARE);
                process.rare_mut().links.insert(self.target.clone());
                process
                    .rare_mut()
                    .monitors_out
                    .insert(monitor_ref, OutgoingMonitorTarget::Pid(self.target.clone()));
                let peer = NodeName::parse(self.target.node_atom().as_str()).unwrap();
                scheduler
                    .process_table_mut()
                    .pending_dist_links
                    .push(PendingDistLink {
                        target_node: peer.clone(),
                        local: owner.clone(),
                        remote: self.target.clone(),
                    });
                scheduler
                    .process_table_mut()
                    .pending_dist_monitors
                    .push(PendingDistMonitor {
                        watcher: owner.clone(),
                        target: DistMonitorTarget::Pid(self.target.clone()),
                        ref_: self.ref_.clone(),
                    });
                self.setup
                    .send((scheduler.scheduler_id().get(), owner.clone()))
                    .expect("test still awaits worker relationship setup");
                self.owner = Some(owner);
            }

            if self.reported {
                return;
            }
            let owner = self.owner.as_ref().expect("owner initialized");
            let Some(process) = scheduler.process_table().get(owner) else {
                return;
            };
            let link_exit = process_has_link_exit(process, &self.target, "noconnection");
            let monitor_down =
                process_has_monitor_down(process, &self.ref_, &self.target, None, "noconnection");
            let node_down = process_has_nodedown(process, &self.target.node_atom());
            if link_exit && monitor_down && node_down {
                self.reported = true;
                self.completed
                    .send((
                        scheduler.scheduler_id().get(),
                        link_exit,
                        monitor_down,
                        node_down,
                    ))
                    .expect("test still awaits worker node-down fanout");
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for WorkerNoprocReplyProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                watcher: self.watcher.clone(),
                target: self.target.clone(),
                ref_: self.ref_.clone(),
                source: self.source.clone(),
                worker: true,
                queued: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || self.queued || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            self.queued = true;
            scheduler
                .dist_inbox_sender()
                .push(dreamvm_resources::DistEvent::MonitorP {
                    peer_node: NodeName::parse(self.watcher.node_atom().as_str()).unwrap(),
                    to: self.target.clone(),
                    ref_: self.ref_.clone(),
                    by: self.watcher.clone(),
                });
            scheduler.dist_inbox_notify().notify_one();
            self.source
                .send(scheduler.scheduler_id().get())
                .expect("test still awaits worker noproc production");
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for NodeLifecycleObserver {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                peer: self.peer.clone(),
                ready: self.ready.clone(),
                observed: self.observed.clone(),
                worker: true,
                owner: None,
                last_counts: (0, 0),
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker {
                return;
            }
            if self.owner.is_none() {
                let owner = scheduler.process_table_mut().spawn(SpawnOpts::default());
                let process = scheduler
                    .process_table_mut()
                    .get_mut(&owner)
                    .expect("new node observer remains on scheduler 2");
                process.status = ProcessStatus::Suspended;
                process
                    .flags
                    .monitor_nodes_subscribe(MonitorNodesOpts::BARE);
                self.ready
                    .send((scheduler.scheduler_id().get(), owner.clone()))
                    .expect("test still awaits node observer setup");
                self.owner = Some(owner);
            }

            let owner = self.owner.as_ref().expect("observer initialized");
            let Some(process) = scheduler.process_table().get(owner) else {
                return;
            };
            let counts = process_node_event_counts(process, &self.peer);
            if counts != self.last_counts {
                self.last_counts = counts;
                self.observed
                    .send((scheduler.scheduler_id().get(), counts.0, counts.1))
                    .expect("test still awaits node lifecycle events");
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for AutoConnectSendProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                target: self.target.clone(),
                source: self.source.clone(),
                connected: self.connected.clone(),
                worker: true,
                queued: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || self.queued || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            self.queued = true;
            let peer = NodeName::parse(self.target.node_atom().as_str()).unwrap();
            let state = scheduler.connect_state();
            assert!(
                state.mark_pending(&peer),
                "the worker owns the first auto-connect request"
            );
            let connected = self.connected.clone();
            state.push(ConnectReq {
                node: peer,
                reply: Some(Box::new(move |result| {
                    connected
                        .send(result)
                        .expect("test still awaits auto-connect completion");
                })),
            });

            let from = scheduler.process_table_mut().spawn(SpawnOpts::default());
            let target = Term::pid(self.target.clone());
            scheduler
                .process_table_mut()
                .deliver_send(&from, &target, &Term::int(5150), false)
                .expect("the pending noconnect send queues its remote payload");
            self.source
                .send(scheduler.scheduler_id().get())
                .expect("test still awaits worker send setup");
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for MigrationMonitorProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                evacuate: Arc::clone(&self.evacuate),
                target: self.target.clone(),
                ref_: self.ref_.clone(),
                owner: Arc::clone(&self.owner),
                setup: self.setup.clone(),
                migrated: self.migrated.clone(),
                down: self.down.clone(),
                down_reported: Arc::clone(&self.down_reported),
                worker: true,
                initialized: false,
                evacuation_requested: false,
                migration_reported: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if self.worker && !self.initialized && self.trigger.load(Ordering::Acquire) {
                self.initialized = true;
                let module_name = scheduler
                    .atom_table()
                    .intern("migration_monitor_probe")
                    .expect("probe module name is internable");
                let function = scheduler
                    .atom_table()
                    .intern("run")
                    .expect("probe function name is internable");
                let mut labels = LabelOffsets::new();
                labels.insert(Label(1), 0);
                let module = DreamModule::with_defaults(
                    module_name,
                    vec![FunctionIr {
                        name: function.clone(),
                        arity: 0,
                        entry: Label(1),
                    }],
                    vec![
                        Instruction::Label { n: 1 },
                        Instruction::Jump { label: Label(1) },
                    ],
                    labels,
                );
                let watcher = scheduler.spawn(
                    module.clone(),
                    EntryPoint {
                        function: function.clone(),
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                let monitor_ref = self.ref_.clone();
                scheduler
                    .process_table_mut()
                    .get_mut(&watcher)
                    .expect("new watcher is resident until publication")
                    .rare_mut()
                    .monitors_out
                    .insert(monitor_ref, OutgoingMonitorTarget::Pid(self.target.clone()));
                scheduler
                    .process_table_mut()
                    .pending_dist_monitors
                    .push(PendingDistMonitor {
                        watcher: watcher.clone(),
                        target: DistMonitorTarget::Pid(self.target.clone()),
                        ref_: self.ref_.clone(),
                    });
                *self.owner.lock().expect("migration owner lock") = Some(watcher.clone());
                self.setup
                    .send((scheduler.scheduler_id().get(), watcher))
                    .expect("test still awaits migration setup");
            }

            let Some(owner) = self.owner.lock().expect("migration owner lock").clone() else {
                return;
            };
            if !self.worker && self.evacuate.load(Ordering::Acquire) && !self.evacuation_requested {
                self.evacuation_requested = true;
                // Taking scheduler 2 offline exercises the same bounded owner
                // evacuation used by schedulers_online. The test raises this
                // only after the remote monitor is visible on the wire, so the
                // relationship is published before its owner moves.
                scheduler.set_scheduler_counts(2, 1);
            }
            if scheduler.process_table().get(&owner).is_none() {
                return;
            }
            if !self.worker && self.evacuation_requested && !self.migration_reported {
                self.migration_reported = true;
                scheduler.set_steal_enabled(false);
                scheduler.set_scheduler_counts(2, 2);
                self.migrated
                    .send((scheduler.scheduler_id().get(), owner.clone()))
                    .expect("test still awaits migrated owner");
            }
            let saw_down = scheduler
                .process_table()
                .get(&owner)
                .is_some_and(|process| {
                    process_has_monitor_down(process, &self.ref_, &self.target, None, "migrated")
                });
            if saw_down && !self.down_reported.swap(true, Ordering::AcqRel) {
                self.down
                    .send(scheduler.scheduler_id().get())
                    .expect("test still awaits post-migration completion");
                scheduler.terminate_process(&owner, dreamvm_process::ExitReason::Normal);
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for ShutdownSendProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                target: self.target.clone(),
                source: self.source.clone(),
                worker: true,
            }))
        }

        fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

        fn begin_shutdown(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker {
                return;
            }
            let from = scheduler.process_table_mut().spawn(SpawnOpts::default());
            let target = Term::pid(self.target.clone());
            scheduler
                .process_table_mut()
                .deliver_send(&from, &target, &Term::int(9090), false)
                .expect("shutdown send queues on its worker");
            self.source
                .send(scheduler.scheduler_id().get())
                .expect("test still awaits shutdown publication source");
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for SpawnRequestProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                target_node: self.target_node.clone(),
                setup: self.setup.clone(),
                reply: self.reply.clone(),
                worker: true,
                requester: None,
                reported_reply: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || !self.trigger.load(Ordering::Acquire) {
                return;
            }

            if self.requester.is_none() {
                let requester = scheduler.process_table_mut().spawn(SpawnOpts::default());
                scheduler
                    .process_table_mut()
                    .get_mut(&requester)
                    .expect("new spawn requester remains resident on scheduler 2")
                    .status = ProcessStatus::Suspended;
                let request_ref = scheduler
                    .vm_identity_domain()
                    .mint_ref([81, 0, 0])
                    .expect("valid local ref");
                assert!(scheduler.process_table_mut().record_dist_spawn_reply_state(
                    &requester,
                    request_ref.clone(),
                    DistSpawnReplyState {
                        peer_node: self.target_node.clone(),
                        reply_tag: OffHeapTerm::detach(&Term::atom(Atom::known(
                            "worker_spawn_reply"
                        ))),
                        no_smsg: false,
                        no_emsg: false,
                        link: false,
                        monitor: false,
                        monitor_tag: None,
                    },
                ));
                scheduler
                    .process_table_mut()
                    .pending_dist_spawn_requests
                    .push(PendingDistSpawnRequest {
                        target_node: self.target_node.clone(),
                        from: requester.clone(),
                        group_leader: requester.clone(),
                        module: Atom::known("erlang"),
                        function: Atom::known("node"),
                        arity: 0,
                        args: OffHeapTerm::detach(&Term::nil()),
                        request_ref: request_ref.clone(),
                        options: OffHeapTerm::detach(&Term::nil()),
                    });
                self.setup
                    .send((
                        scheduler.scheduler_id().get(),
                        requester.clone(),
                        request_ref.clone(),
                    ))
                    .expect("test still awaits worker spawn setup");
                self.requester = Some((requester, request_ref));
            }

            if self.reported_reply {
                return;
            }
            let (requester, request_ref) = self.requester.as_ref().expect("request initialized");
            let status = scheduler
                .process_table()
                .get(requester)
                .into_iter()
                .flat_map(|process| process.inbox.message_iter())
                .find_map(|message| {
                    let ReprView::Tuple(parts) = message.view() else {
                        return None;
                    };
                    if parts.len() != 4
                        || !matches!(parts[0].view(), ReprView::Atom(tag) if tag.atom().as_str() == "worker_spawn_reply")
                        || !matches!(parts[1].view(), ReprView::Ref(ref_) if ref_ == request_ref)
                    {
                        return None;
                    }
                    match parts[2].view() {
                        ReprView::Atom(status) => Some(status.atom().as_str().to_owned()),
                        _ => None,
                    }
                });
            if let Some(status) = status {
                self.reported_reply = true;
                self.reply
                    .send((scheduler.scheduler_id().get(), status))
                    .expect("test still awaits worker spawn reply");
            } else if !scheduler
                .process_table()
                .has_dist_spawn_reply_state(requester, request_ref)
            {
                self.reported_reply = true;
                self.reply
                    .send((
                        scheduler.scheduler_id().get(),
                        "reply_state_consumed_without_message".to_owned(),
                    ))
                    .expect("test still awaits worker spawn diagnosis");
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for InboundSpawnProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                exit_child: Arc::clone(&self.exit_child),
                requester: self.requester.clone(),
                request_ref: self.request_ref.clone(),
                spawned: self.spawned.clone(),
                worker: true,
                queued: false,
                child: None,
                exited: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            if !self.queued {
                self.queued = true;
                scheduler
                    .dist_inbox_sender()
                    .push(dreamvm_resources::DistEvent::SpawnRequest {
                        peer_node: NodeName::parse(self.requester.node_atom().as_str()).unwrap(),
                        request_id: self.request_ref.clone(),
                        from: self.requester.clone(),
                        group_leader: self.requester.clone(),
                        module: "erlang".to_owned(),
                        function: "node".to_owned(),
                        arity: 0,
                        args: OffHeapTerm::detach(&Term::nil()),
                        options: OffHeapTerm::detach(&link_monitor_opts()),
                    });
                scheduler.dist_inbox_notify().notify_one();
                return;
            }

            if self.child.is_none()
                && let Some(child) = scheduler
                    .process_table()
                    .pending_dist_spawn_req_replies
                    .iter()
                    .find(|reply| reply.request_id == self.request_ref)
                    .and_then(|reply| reply.result.clone())
            {
                self.spawned
                    .send((scheduler.scheduler_id().get(), child.clone()))
                    .expect("test still awaits the worker-owned spawn child");
                self.child = Some(child);
            }

            if self.exit_child.load(Ordering::Acquire)
                && !self.exited
                && let Some(child) = self.child.as_ref()
            {
                self.exited = true;
                scheduler.terminate_process(
                    child,
                    ExitReason::Abnormal(Term::atom(Atom::known("worker_child_finished"))),
                );
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    impl SchedulerRuntimeService for AbandonedSpawnProducer {
        fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
            Some(Box::new(Self {
                trigger: Arc::clone(&self.trigger),
                abandon: Arc::clone(&self.abandon),
                target_node: self.target_node.clone(),
                setup: self.setup.clone(),
                abandoned: self.abandoned.clone(),
                worker: true,
                requester: None,
                cleanup_recorded: false,
            }))
        }

        fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
            if !self.worker || !self.trigger.load(Ordering::Acquire) {
                return;
            }
            if self.requester.is_none() {
                let requester = scheduler.process_table_mut().spawn(SpawnOpts::default());
                scheduler
                    .process_table_mut()
                    .get_mut(&requester)
                    .expect("new spawn requester remains resident on scheduler 2")
                    .status = ProcessStatus::Suspended;
                let request_ref = scheduler
                    .vm_identity_domain()
                    .mint_ref([83, 0, 0])
                    .expect("valid local ref");
                assert!(scheduler.process_table_mut().record_dist_spawn_reply_state(
                    &requester,
                    request_ref.clone(),
                    DistSpawnReplyState {
                        peer_node: self.target_node.clone(),
                        reply_tag: OffHeapTerm::detach(&Term::atom(Atom::known("spawn_reply"))),
                        no_smsg: false,
                        no_emsg: false,
                        link: true,
                        monitor: true,
                        monitor_tag: None,
                    },
                ));
                scheduler
                    .process_table_mut()
                    .pending_dist_spawn_requests
                    .push(PendingDistSpawnRequest {
                        target_node: self.target_node.clone(),
                        from: requester.clone(),
                        group_leader: requester.clone(),
                        module: Atom::known("erlang"),
                        function: Atom::known("node"),
                        arity: 0,
                        args: OffHeapTerm::detach(&Term::nil()),
                        request_ref: request_ref.clone(),
                        options: OffHeapTerm::detach(&link_monitor_opts()),
                    });
                self.setup
                    .send((
                        scheduler.scheduler_id().get(),
                        requester.clone(),
                        request_ref.clone(),
                    ))
                    .expect("test still awaits worker spawn setup");
                self.requester = Some((requester, request_ref));
            }

            if self.abandon.load(Ordering::Acquire) && !self.cleanup_recorded {
                let (requester, request_ref) =
                    self.requester.as_ref().expect("request initialized");
                let state = scheduler
                    .process_table_mut()
                    .take_dist_spawn_reply_state(requester, request_ref)
                    .expect("published request still owns reply state");
                scheduler.process_table().record_dist_spawn_cleanup(
                    requester.clone(),
                    request_ref.clone(),
                    DistSpawnCleanupState {
                        peer_node: state.peer_node,
                        link: state.link,
                        monitor: state.monitor,
                        abandoned: true,
                        exit_reason: None,
                    },
                );
                self.cleanup_recorded = true;
                self.abandoned
                    .send(scheduler.scheduler_id().get())
                    .expect("test still awaits worker abandonment");
            }
        }

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    fn unused_address() -> SocketAddr {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .expect("reserve an ephemeral address");
        listener.local_addr().expect("read ephemeral address")
    }

    #[test]
    fn named_runtime_connects_before_flushing_a_worker_monitor() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let mut peer = DreamNode::with_epmd(
            NodeName::parse(PEER).unwrap(),
            COOKIE,
            Arc::new(dreamvm_atom_table::AtomTable::default()),
            epmd_address,
        )
        .expect("construct real peer");
        runtime
            .block_on(peer.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))))
            .expect("real peer registers before the worker requests a connection");

        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target =
            DreamPid::external(Pid::new(PEER.parse().unwrap(), 99, 0, peer.node_creation()));
        let monitor_ref = Ref::new("nonode@nohost".parse().unwrap(), 0, &[51]).expect("valid ref");
        let trigger = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (connected_tx, connected_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_target = target.clone();
        let producer_ref = monitor_ref.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |scheduler, _| {
                Ok::<_, Infallible>(AutoConnectMonitorProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target: producer_target.clone(),
                    ref_: exact_ref(scheduler, producer_ref.clone()),
                    setup: setup_tx.clone(),
                    connected: connected_tx.clone(),
                    worker: false,
                    queued: false,
                })
            },
        );
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");

        trigger.store(true, Ordering::Release);
        let (worker, watcher) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes the auto-connect relationship");
        assert_eq!(worker, 2, "the monitor originates on scheduler 2");
        let accepted = runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), peer.accept_one()).await
            })
            .expect("coordinator reaches the registered peer")
            .expect("real peer accepts the worker-triggered connection");
        assert_eq!(accepted.as_str(), NODE);
        assert!(
            connected_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("connect request resolves"),
            "the worker-triggered auto-connect succeeds"
        );

        let (dist_tx, dist_rx) = DistInbox::new_in_domain(peer.identity_domain().clone());
        let saw_monitor = runtime.block_on(async {
            for _ in 0..100 {
                peer.poll_all(&dist_tx)
                    .await
                    .expect("peer polling succeeds");
                for event in dist_rx.drain() {
                    if let dreamvm_resources::DistEvent::MonitorP { to, ref_, by, .. } = event
                        && to.id() == target.id()
                        && ref_.ids() == monitor_ref.ids()
                        && by.id() == watcher.id()
                    {
                        return true;
                    }
                }
            }
            false
        });
        assert!(
            saw_monitor,
            "the coordinator must connect before applying the worker monitor"
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        peer.stop_listening();
        runtime.block_on(epmd.shutdown());
    }

    /// OTP installs the monitor origin before preparing distribution. When no
    /// connection exists, that origin receives one `DOWN` with
    /// `noconnection`; the coordinator must return it to scheduler 2 rather
    /// than applying it to its own process table.
    #[test]
    fn named_runtime_returns_worker_monitor_noconnection_to_its_owner() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = DreamPid::external(Pid::new(
            "missing_monitor_peer@127.0.0.1".parse().unwrap(),
            31,
            0,
            1,
        ));
        let monitor_ref = Ref::new("nonode@nohost".parse().unwrap(), 0, &[61]).expect("valid ref");
        let trigger = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (down_tx, down_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_target = target.clone();
        let producer_ref = monitor_ref.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |scheduler, _| {
                Ok::<_, Infallible>(MonitorFailureProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target: producer_target.clone(),
                    watched_name: None,
                    ref_: exact_ref(scheduler, producer_ref.clone()),
                    setup: setup_tx.clone(),
                    down: down_tx.clone(),
                    worker: false,
                    watcher: None,
                    reported_down: false,
                })
            },
        );
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");

        trigger.store(true, Ordering::Release);
        let (worker, _watcher) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its failed monitor setup");
        assert_eq!(worker, 2, "the monitor originates on scheduler 2");
        assert_eq!(
            down_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("noconnection DOWN reaches the owning worker"),
            2
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    /// A failed registered-name monitor keeps the BEAM-facing object from the
    /// original `{Name, Node}` request. The placeholder pid used internally to
    /// key the remote node must never escape into the worker's `DOWN` message.
    #[test]
    fn named_runtime_returns_worker_name_monitor_noconnection_with_tuple_object() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = DreamPid::external(Pid::new(
            "missing_name_peer@127.0.0.1".parse().unwrap(),
            0,
            0,
            1,
        ));
        let watched_name: Atom = "registered_worker".parse().unwrap();
        let monitor_ref = Ref::new("nonode@nohost".parse().unwrap(), 0, &[62]).expect("valid ref");
        let trigger = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (down_tx, down_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_target = target.clone();
        let producer_name = watched_name.clone();
        let producer_ref = monitor_ref.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |scheduler, _| {
                Ok::<_, Infallible>(MonitorFailureProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target: producer_target.clone(),
                    watched_name: Some(producer_name.clone()),
                    ref_: exact_ref(scheduler, producer_ref.clone()),
                    setup: setup_tx.clone(),
                    down: down_tx.clone(),
                    worker: false,
                    watcher: None,
                    reported_down: false,
                })
            },
        );
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");

        trigger.store(true, Ordering::Release);
        let (worker, _watcher) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its failed registered-name monitor");
        assert_eq!(worker, 2, "the monitor originates on scheduler 2");
        assert_eq!(
            down_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("exact {Name, Node} noconnection DOWN reaches the worker"),
            2
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn named_runtime_routes_worker_spawn_request_and_reply() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let trigger = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(SpawnRequestProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target_node: NodeName::parse(PEER).unwrap(),
                    setup: setup_tx.clone(),
                    reply: reply_tx.clone(),
                    worker: false,
                    requester: None,
                    reported_reply: false,
                })
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");

        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                break;
            }
        }

        trigger.store(true, Ordering::Release);
        let (worker, requester, local_ref) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its spawn request");
        assert_eq!(worker, 2, "the spawn requester belongs to scheduler 2");

        let (wire_ref, wire_requester) = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::SpawnRequest {
                            request_id,
                            from,
                            module,
                            function,
                            arity,
                            ..
                        } = *message
                    {
                        assert_eq!(module.as_str(), "erlang");
                        assert_eq!(function.as_str(), "node");
                        assert_eq!(arity, 0);
                        return (request_id, from);
                    }
                }
            }
            panic!("peer never received the worker's SPAWN_REQUEST");
        });
        assert_eq!(wire_requester.id(), requester.id());
        assert_eq!(wire_ref.ids(), local_ref.ids());

        let remote_child = Pid::new(PEER.parse().unwrap(), 91, 0, 1);
        runtime
            .block_on(peer.send(DistMessage::SpawnReply {
                request_id: wire_ref,
                to: wire_requester,
                flags: SpawnReplyFlags::from_raw(0),
                result: SpawnResult::Spawned(remote_child),
                trace_token: None,
            }))
            .expect("peer sends SPAWN_REPLY");
        runtime.block_on(async {
            for _ in 0..5 {
                let events = peer
                    .poll_with_timeout(Duration::from_millis(20))
                    .await
                    .expect("peer remains connected after SPAWN_REPLY");
                assert!(
                    !events
                        .iter()
                        .any(|event| matches!(event, DistEvent::Closed { .. })),
                    "DREAM must not close a valid SPAWN_REPLY"
                );
            }
        });
        assert_eq!(
            reply_rx
                .recv_timeout(Duration::from_secs(7))
                .expect("reply reaches its owner"),
            (2, "ok".to_owned())
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        let _ = runtime.block_on(peer.close());
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_sends_worker_spawn_reply_before_child_teardown() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let requester = DreamPid::external(Pid::new(PEER.parse().unwrap(), 92, 0, 1));
        let request_ref =
            DreamRef::external(Ref::new(PEER.parse().unwrap(), 1, &[82]).expect("valid ref"));
        let trigger = Arc::new(AtomicBool::new(false));
        let exit_child = Arc::new(AtomicBool::new(false));
        let (spawned_tx, spawned_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_exit = Arc::clone(&exit_child);
        let producer_requester = requester.clone();
        let producer_ref = request_ref.clone();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(InboundSpawnProducer {
                    trigger: Arc::clone(&producer_trigger),
                    exit_child: Arc::clone(&producer_exit),
                    requester: producer_requester.clone(),
                    request_ref: producer_ref.clone(),
                    spawned: spawned_tx.clone(),
                    worker: false,
                    queued: false,
                    child: None,
                    exited: false,
                })
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                break;
            }
        }

        trigger.store(true, Ordering::Release);
        let (worker, child) = spawned_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("scheduler applies the inbound spawn request");
        assert_eq!(worker, 2, "the spawned child belongs to scheduler 2");

        let (wire_child, mut saw_exit, mut saw_down) = runtime.block_on(async {
            for _ in 0..100 {
                let events = peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds");
                let mut reply_child = None;
                let mut saw_exit = false;
                let mut saw_down = false;
                for event in events {
                    if let DistEvent::Message(message) = event {
                        match *message {
                            DistMessage::SpawnReply {
                                request_id,
                                to,
                                flags,
                                result: SpawnResult::Spawned(wire_child),
                                ..
                            } if request_id == request_ref.to_erly() => {
                                assert_eq!(to, requester.to_erly());
                                assert!(flags.link_setup);
                                assert!(flags.monitor_setup);
                                reply_child = Some(wire_child);
                            }
                            DistMessage::PayloadExit { from, to, .. }
                                if from.id() == child.id() && to == requester.to_erly() =>
                            {
                                assert!(
                                    reply_child.is_some(),
                                    "spawn reply must precede its child's link exit"
                                );
                                saw_exit = true;
                            }
                            DistMessage::PayloadMonitorPExit { ref_, .. }
                                if ref_ == request_ref.to_erly() =>
                            {
                                assert!(
                                    reply_child.is_some(),
                                    "spawn reply must precede its child's monitor exit"
                                );
                                saw_down = true;
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(wire_child) = reply_child {
                    return (wire_child, saw_exit, saw_down);
                }
            }
            panic!("peer never received the worker's SPAWN_REPLY");
        });
        assert_eq!(wire_child.id(), child.id());

        exit_child.store(true, Ordering::Release);
        (saw_exit, saw_down) = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event {
                        match *message {
                            DistMessage::PayloadExit { from, to, .. }
                                if from.id() == child.id() && to == requester.to_erly() =>
                            {
                                saw_exit = true;
                            }
                            DistMessage::PayloadMonitorPExit { ref_, .. }
                                if ref_ == request_ref.to_erly() =>
                            {
                                saw_down = true;
                            }
                            _ => {}
                        }
                    }
                }
                if saw_exit && saw_down {
                    break;
                }
            }
            (saw_exit, saw_down)
        });
        assert!(
            saw_exit,
            "child exit must follow the published spawn link (monitor down seen: {saw_down})"
        );
        assert!(
            saw_down,
            "child exit must notify the published spawn monitor"
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        let _ = runtime.block_on(peer.close());
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_cleans_up_worker_abandoned_spawn_after_late_reply() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let trigger = Arc::new(AtomicBool::new(false));
        let abandon = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (abandoned_tx, abandoned_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_abandon = Arc::clone(&abandon);
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(AbandonedSpawnProducer {
                    trigger: Arc::clone(&producer_trigger),
                    abandon: Arc::clone(&producer_abandon),
                    target_node: NodeName::parse(PEER).unwrap(),
                    setup: setup_tx.clone(),
                    abandoned: abandoned_tx.clone(),
                    worker: false,
                    requester: None,
                    cleanup_recorded: false,
                })
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                break;
            }
        }

        trigger.store(true, Ordering::Release);
        let (worker, requester, local_ref) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its linked spawn request");
        assert_eq!(worker, 2, "the spawn requester belongs to scheduler 2");
        let (wire_ref, wire_requester) = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::SpawnRequest {
                            request_id,
                            from,
                            options,
                            ..
                        } = *message
                    {
                        assert!(
                            options
                                .options()
                                .expect("sender builds a proper opts list")
                                .contains(&SpawnOption::Link)
                        );
                        assert!(
                            options
                                .options()
                                .expect("sender builds a proper opts list")
                                .contains(&SpawnOption::Monitor)
                        );
                        return (request_id, from);
                    }
                }
            }
            panic!("peer never received the worker's linked SPAWN_REQUEST");
        });
        assert_eq!(wire_requester.id(), requester.id());
        assert_eq!(wire_ref.ids(), local_ref.ids());

        abandon.store(true, Ordering::Release);
        assert_eq!(
            abandoned_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker records late-reply cleanup"),
            2
        );
        let remote_child = Pid::new(PEER.parse().unwrap(), 93, 0, 1);
        runtime
            .block_on(peer.send(DistMessage::SpawnReply {
                request_id: wire_ref.clone(),
                to: wire_requester.clone(),
                flags: SpawnReplyFlags::from_raw(3),
                result: SpawnResult::Spawned(remote_child.clone()),
                trace_token: None,
            }))
            .expect("peer sends the late SPAWN_REPLY");

        let (saw_demonitor, saw_abandoned_exit) = runtime.block_on(async {
            let mut saw_demonitor = false;
            let mut saw_abandoned_exit = false;
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event {
                        match message.as_ref() {
                            DistMessage::DemonitorP { ref_, .. }
                                if ref_.ids() == wire_ref.ids() =>
                            {
                                saw_demonitor = true;
                            }
                            DistMessage::PayloadExit {
                                from,
                                to,
                                reason: EtfTerm::Atom(reason),
                                ..
                            } if from.id() == requester.id()
                                && to == &remote_child
                                && reason.as_str() == "abandoned" =>
                            {
                                saw_abandoned_exit = true;
                            }
                            _ => {}
                        }
                    }
                }
                if saw_demonitor && saw_abandoned_exit {
                    break;
                }
            }
            (saw_demonitor, saw_abandoned_exit)
        });
        assert!(
            saw_demonitor,
            "a late monitored success must remove the peer monitor (abandoned exit seen: {saw_abandoned_exit})"
        );
        assert!(
            saw_abandoned_exit,
            "a late linked success must receive the detached abandoned exit"
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        let _ = runtime.block_on(peer.close());
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_returns_worker_spawn_noconnection_to_its_owner() {
        let epmd_address = unused_address();
        let trigger = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(SpawnRequestProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target_node: NodeName::parse("missing_spawn_peer@127.0.0.1").unwrap(),
                    setup: setup_tx.clone(),
                    reply: reply_tx.clone(),
                    worker: false,
                    requester: None,
                    reported_reply: false,
                })
            },
        );
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");

        trigger.store(true, Ordering::Release);
        let (worker, _, _) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its failed spawn request");
        assert_eq!(worker, 2, "the spawn requester belongs to scheduler 2");
        assert_eq!(
            reply_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("noconnection reply reaches its owner"),
            (2, "error".to_owned())
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn named_runtime_resolves_worker_spawn_when_peer_disconnects() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let trigger = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(SpawnRequestProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target_node: NodeName::parse(PEER).unwrap(),
                    setup: setup_tx.clone(),
                    reply: reply_tx.clone(),
                    worker: false,
                    requester: None,
                    reported_reply: false,
                })
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                break;
            }
        }

        trigger.store(true, Ordering::Release);
        let (worker, _, local_ref) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its spawn request");
        assert_eq!(worker, 2, "the spawn requester belongs to scheduler 2");
        runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::SpawnRequest { request_id, .. } = *message
                        && request_id.ids() == local_ref.ids()
                    {
                        return;
                    }
                }
            }
            panic!("peer never received the worker's SPAWN_REQUEST");
        });
        runtime
            .block_on(peer.close())
            .expect("peer closes its distribution connection");

        assert_eq!(
            reply_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("disconnect reply reaches its owner"),
            (2, "error".to_owned())
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_serializes_non_primary_scheduler_sends_through_its_peer_pool() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 99, 0, 1));
        let trigger = Arc::new(AtomicBool::new(false));
        let (source_tx, source_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_target = target.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(SendProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target: producer_target.clone(),
                    source: source_tx.clone(),
                    worker: false,
                    sent: false,
                })
            },
        );

        // Exercise the in-progress multi-worker service internally while the
        // public `named_node` preflight remains conservative until every
        // distribution operation has equivalent coverage.
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });

        let mut registered = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                registered = true;
                break;
            }
        }
        assert!(registered, "coordinator registers the real inbound peer");

        trigger.store(true, Ordering::Release);
        assert_eq!(
            source_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("a scheduler publishes the outbound send"),
            2,
            "the outbound queue belongs to the non-primary scheduler"
        );

        let payload = runtime.block_on(async {
            for _ in 0..100 {
                let events = peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds");
                for event in events {
                    if let DistEvent::Message(message) = event {
                        match *message {
                            DistMessage::Send { message, .. }
                            | DistMessage::SendSender { message, .. } => return Some(message),
                            _ => {}
                        }
                    }
                }
            }
            None
        });
        assert_eq!(payload, Some(EtfTerm::Integer(4242)));

        runtime.block_on(peer.close()).ok();
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn named_runtime_serializes_non_primary_scheduler_exit2_signals() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 101, 0, 1));
        let alias = DreamRef::external(
            Ref::new(PEER.parse().unwrap(), 1, &[61]).expect("valid remote alias"),
        );
        let trigger = Arc::new(AtomicBool::new(false));
        let (source_tx, source_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_target = target.clone();
        let producer_alias = alias.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(ExitProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target: producer_target.clone(),
                    alias: producer_alias.clone(),
                    source: source_tx.clone(),
                    worker: false,
                    queued: false,
                })
            },
        );

        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let peer_identity = HandshakeIdentity::new(
            NodeName::parse(PEER).unwrap(),
            1,
            HandshakeRole::Initiator,
            dreamvm_test_epmd::initiator_dflags()
                .set(DFlag::Alias)
                .set(DFlag::AltactSig),
        );
        let mut peer = runtime.block_on(async {
            connect(
                &peer_identity,
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        let mut registered = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                registered = true;
                break;
            }
        }
        assert!(registered, "coordinator registers the real inbound peer");

        trigger.store(true, Ordering::Release);
        assert_eq!(
            source_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker publishes its exit signals"),
            2,
            "both exit signals originate on scheduler 2"
        );

        let (saw_pid_exit, saw_alias_exit) = runtime.block_on(async {
            let mut saw_pid_exit = false;
            let mut saw_alias_exit = false;
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    let DistEvent::Message(message) = event else {
                        continue;
                    };
                    match message.as_ref() {
                        DistMessage::Exit2 {
                            from, to, reason, ..
                        }
                        | DistMessage::PayloadExit2 {
                            from, to, reason, ..
                        } if to == &target.to_erly() => {
                            assert_eq!(from.node().as_str(), NODE);
                            assert!(
                                matches!(reason, EtfTerm::Atom(atom) if atom.as_str() == "worker_pid_exit")
                            );
                            saw_pid_exit = true;
                        }
                        DistMessage::AltactSigSend {
                            from,
                            to: AltactTarget::Alias(ref_),
                            is_exit: true,
                            prio: true,
                            payload,
                            ..
                        } if ref_ == &alias.to_erly() => {
                            assert_eq!(from.node().as_str(), NODE);
                            assert!(
                                matches!(payload, EtfTerm::Atom(atom) if atom.as_str() == "worker_alias_exit")
                            );
                            saw_alias_exit = true;
                        }
                        _ => {}
                    }
                }
                if saw_pid_exit && saw_alias_exit {
                    break;
                }
            }
            (saw_pid_exit, saw_alias_exit)
        });
        assert!(
            saw_pid_exit,
            "peer receives the worker's pid-targeted exit/2"
        );
        assert!(
            saw_alias_exit,
            "peer receives the worker's priority alias-targeted exit/2"
        );

        runtime.block_on(peer.close()).ok();
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    /// Exercise the worker/coordinator routing seam with scheduler-owned queue
    /// entries and a real erly distribution peer. The `.beam` monitor BIF and
    /// exact DOWN/alias semantics remain covered by
    /// `driver::tests::failed_remote_name_monitor_uses_the_canonical_down_signal_path`;
    /// this test isolates ownership, wire identity, FIFO teardown, and the
    /// migration-aware return route at `+S 2`.
    #[test]
    fn named_runtime_routes_worker_monitors_demonitors_and_down_completions() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 99, 0, 1));
        let local_node: Atom = "nonode@nohost".parse().unwrap();
        let completion_ref = Ref::new(local_node.clone(), 0, &[41]).expect("valid ref");
        let cancel_ref = Ref::new(local_node, 0, &[42]).expect("valid ref");
        let trigger = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (down_tx, down_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_cancel = Arc::clone(&cancel);
        let producer_target = target.clone();
        let producer_completion_ref = completion_ref.clone();
        let producer_cancel_ref = cancel_ref.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |scheduler, _| {
                Ok::<_, Infallible>(RelationshipProducer {
                    trigger: Arc::clone(&producer_trigger),
                    cancel: Arc::clone(&producer_cancel),
                    target: producer_target.clone(),
                    watched_name: None,
                    completion_ref: exact_ref(scheduler, producer_completion_ref.clone()),
                    cancel_ref: exact_ref(scheduler, producer_cancel_ref.clone()),
                    setup: setup_tx.clone(),
                    down: down_tx.clone(),
                    worker: false,
                    watcher: None,
                    cancelled: false,
                    reported_down: false,
                })
            },
        );

        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });

        let mut registered = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                registered = true;
                break;
            }
        }
        assert!(registered, "coordinator registers the real inbound peer");

        trigger.store(true, Ordering::Release);
        let (worker, watcher) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its monitor owner");
        assert_eq!(
            worker, 2,
            "the watcher belongs to the non-primary scheduler"
        );

        let (wire_watcher, wire_completion_ref, wire_cancel_ref) = runtime.block_on(async {
            let mut wire_watcher = None;
            let mut wire_completion_ref = None;
            let mut wire_cancel_ref = None;
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::MonitorP {
                            from,
                            to: MonitorTarget::Pid(watched),
                            ref_,
                        } = *message
                    {
                        assert_eq!(watched, target.to_erly());
                        wire_watcher.get_or_insert(from.clone());
                        assert_eq!(wire_watcher.as_ref(), Some(&from));
                        if ref_.ids() == completion_ref.ids() {
                            wire_completion_ref = Some(ref_);
                        } else if ref_.ids() == cancel_ref.ids() {
                            wire_cancel_ref = Some(ref_);
                        }
                    }
                }
                if wire_completion_ref.is_some() && wire_cancel_ref.is_some() {
                    break;
                }
            }
            (wire_watcher, wire_completion_ref, wire_cancel_ref)
        });
        let wire_completion_ref =
            wire_completion_ref.expect("peer receives the completion monitor");
        let wire_cancel_ref = wire_cancel_ref.expect("peer receives the cancellable monitor");
        assert_eq!(wire_completion_ref.node().as_str(), NODE);
        assert_eq!(wire_cancel_ref.node().as_str(), NODE);
        assert_ne!(
            wire_completion_ref.creation(),
            0,
            "the named coordinator stamps the live EPMD creation"
        );
        assert_eq!(wire_completion_ref.ids(), completion_ref.ids());
        assert_eq!(wire_cancel_ref.ids(), cancel_ref.ids());
        let wire_watcher = wire_watcher.expect("monitor carries the worker watcher");
        assert_eq!(wire_watcher.id(), watcher.id());

        runtime
            .block_on(peer.send(DistMessage::MonitorPExit {
                from: MonitorTarget::Pid(target.to_erly()),
                to: wire_watcher.clone(),
                ref_: wire_completion_ref,
                reason: EtfTerm::Atom("finished".parse().unwrap()),
            }))
            .expect("real peer returns monitor completion");
        cancel.store(true, Ordering::Release);

        let saw_demonitor = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::DemonitorP { from, to, ref_ } = *message
                        && from == wire_watcher
                        && to == MonitorTarget::Pid(target.to_erly())
                        && ref_ == wire_cancel_ref
                    {
                        return true;
                    }
                }
            }
            false
        });
        assert!(saw_demonitor, "peer receives the worker's demonitor");
        assert_eq!(
            down_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("returned DOWN reaches the owning worker"),
            2
        );

        runtime.block_on(peer.close()).ok();
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    /// OTP 29 sends the registered-name atom, not DREAM's internal remote-node
    /// placeholder pid, in `MONITOR_P`, `MONITOR_P_EXIT`, and `DEMONITOR_P`.
    /// The local observer still receives `{Name, Node}` as the `DOWN` object.
    #[test]
    fn named_runtime_routes_worker_name_monitor_lifecycle_with_otp_wire_terms() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 0, 0, 1));
        let watched_name: Atom = "registered_worker".parse().unwrap();
        let local_node: Atom = "nonode@nohost".parse().unwrap();
        let completion_ref = Ref::new(local_node.clone(), 0, &[43]).expect("valid ref");
        let cancel_ref = Ref::new(local_node, 0, &[44]).expect("valid ref");
        let trigger = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (down_tx, down_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_cancel = Arc::clone(&cancel);
        let producer_target = target.clone();
        let producer_name = watched_name.clone();
        let producer_completion_ref = completion_ref.clone();
        let producer_cancel_ref = cancel_ref.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |scheduler, _| {
                Ok::<_, Infallible>(RelationshipProducer {
                    trigger: Arc::clone(&producer_trigger),
                    cancel: Arc::clone(&producer_cancel),
                    target: producer_target.clone(),
                    watched_name: Some(producer_name.clone()),
                    completion_ref: exact_ref(scheduler, producer_completion_ref.clone()),
                    cancel_ref: exact_ref(scheduler, producer_cancel_ref.clone()),
                    setup: setup_tx.clone(),
                    down: down_tx.clone(),
                    worker: false,
                    watcher: None,
                    cancelled: false,
                    reported_down: false,
                })
            },
        );

        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });

        let mut registered = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                registered = true;
                break;
            }
        }
        assert!(registered, "coordinator registers the real inbound peer");

        // Queue setup and teardown in one worker drive. The coordinator must
        // publish both MONITOR_P records before the matching DEMONITOR_P.
        cancel.store(true, Ordering::Release);
        trigger.store(true, Ordering::Release);
        let (worker, watcher) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its registered-name monitor owner");
        assert_eq!(worker, 2, "the watcher belongs to scheduler 2");

        let (wire_watcher, wire_completion_ref, wire_cancel_ref, saw_demonitor) =
            runtime.block_on(async {
                let mut wire_watcher = None;
                let mut wire_completion_ref = None;
                let mut wire_cancel_ref = None;
                let mut saw_demonitor = false;
                for _ in 0..100 {
                    for event in peer
                        .poll_with_timeout(Duration::from_millis(50))
                        .await
                        .expect("real peer poll succeeds")
                    {
                        let DistEvent::Message(message) = event else {
                            continue;
                        };
                        match *message {
                            DistMessage::MonitorP {
                                from,
                                to: MonitorTarget::Name(name),
                                ref_,
                            } => {
                                assert_eq!(name, watched_name);
                                wire_watcher.get_or_insert(from.clone());
                                assert_eq!(wire_watcher.as_ref(), Some(&from));
                                if ref_.ids() == completion_ref.ids() {
                                    wire_completion_ref = Some(ref_);
                                } else if ref_.ids() == cancel_ref.ids() {
                                    wire_cancel_ref = Some(ref_);
                                }
                            }
                            DistMessage::DemonitorP {
                                from,
                                to: MonitorTarget::Name(name),
                                ref_,
                            } if ref_.ids() == cancel_ref.ids() => {
                                assert_eq!(name, watched_name);
                                assert_eq!(wire_watcher.as_ref(), Some(&from));
                                assert_eq!(
                                    wire_cancel_ref.as_ref(),
                                    Some(&ref_),
                                    "the matching MONITOR_P must precede DEMONITOR_P"
                                );
                                saw_demonitor = true;
                            }
                            _ => {}
                        }
                    }
                    if wire_completion_ref.is_some() && wire_cancel_ref.is_some() && saw_demonitor {
                        break;
                    }
                }
                (
                    wire_watcher,
                    wire_completion_ref,
                    wire_cancel_ref,
                    saw_demonitor,
                )
            });
        let wire_completion_ref =
            wire_completion_ref.expect("peer receives the name completion monitor");
        let wire_cancel_ref = wire_cancel_ref.expect("peer receives the cancellable name monitor");
        assert_eq!(wire_completion_ref.node().as_str(), NODE);
        assert_eq!(wire_cancel_ref.node().as_str(), NODE);
        assert_ne!(
            wire_completion_ref.creation(),
            0,
            "the named coordinator stamps the live EPMD creation"
        );
        assert_eq!(wire_completion_ref.ids(), completion_ref.ids());
        assert_eq!(wire_cancel_ref.ids(), cancel_ref.ids());
        assert!(
            saw_demonitor,
            "peer receives the name-targeted demonitor after monitor setup"
        );
        let wire_watcher = wire_watcher.expect("monitor carries the worker watcher");
        assert_eq!(wire_watcher.id(), watcher.id());

        runtime
            .block_on(peer.send(DistMessage::MonitorPExit {
                from: MonitorTarget::Name(watched_name.clone()),
                to: wire_watcher.clone(),
                ref_: wire_completion_ref,
                reason: EtfTerm::Atom("finished".parse().unwrap()),
            }))
            .expect("real peer returns registered-name monitor completion");
        assert_eq!(
            down_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("exact {Name, Node} DOWN reaches the owning worker"),
            2
        );

        runtime.block_on(peer.close()).ok();
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    /// A peer monitoring a local registered name must stay attached to the
    /// process selected by the VM-wide lookup, even when that process lives on
    /// scheduler 2 and the name is later reassigned. Target exit keeps the name
    /// atom on the reverse wire frame, and connection loss tears down a monitor
    /// whose target is also worker-owned.
    #[test]
    fn named_runtime_routes_inbound_worker_name_monitor_lifecycle() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let watched_name: Atom = "local_worker_name".parse().unwrap();
        let remote_node: Atom = PEER.parse().unwrap();
        let remote_watcher = DreamPid::external(Pid::new(remote_node.clone(), 17, 0, 1));
        let completion_ref =
            DreamRef::external(Ref::new(remote_node.clone(), 1, &[71]).expect("valid ref"));
        let cancel_ref =
            DreamRef::external(Ref::new(remote_node.clone(), 1, &[72]).expect("valid ref"));
        let disconnect_ref =
            DreamRef::external(Ref::new(remote_node, 1, &[73]).expect("valid ref"));
        let rename = Arc::new(AtomicBool::new(false));
        let exit_original = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let (rename_tx, rename_rx) = mpsc::channel();
        let (monitor_tx, monitor_rx) = mpsc::channel();
        let (demonitor_tx, demonitor_rx) = mpsc::channel();
        let service_name = watched_name.clone();
        let service_rename = Arc::clone(&rename);
        let service_exit = Arc::clone(&exit_original);
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(InboundNameMonitorTarget {
                    name: service_name.clone(),
                    rename: Arc::clone(&service_rename),
                    exit_original: Arc::clone(&service_exit),
                    ready: ready_tx.clone(),
                    rename_done: rename_tx.clone(),
                    monitor_seen: monitor_tx.clone(),
                    demonitor_seen: demonitor_tx.clone(),
                    worker: false,
                    original: None,
                    replacement: None,
                    renamed: false,
                    exited: false,
                    active_monitors: HashMap::new(),
                })
            },
        );

        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");
        let (worker, original, replacement) = ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker registers both local monitor targets");
        assert_eq!(worker, 2, "the registered target belongs to scheduler 2");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let peer_flags = dreamvm_test_epmd::initiator_dflags()
            .set(DFlag::DistMonitor)
            .set(DFlag::DistMonitorName);
        let peer_identity = HandshakeIdentity::new(
            NodeName::parse(PEER).unwrap(),
            1,
            HandshakeRole::Initiator,
            peer_flags,
        );
        let mut peer = runtime.block_on(async {
            connect(
                &peer_identity,
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        let mut connected = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                connected = true;
                break;
            }
        }
        assert!(connected, "coordinator registers the inbound monitor peer");

        for ref_ in [&completion_ref, &cancel_ref] {
            runtime
                .block_on(peer.send(DistMessage::MonitorP {
                    from: remote_watcher.to_erly(),
                    to: MonitorTarget::Name(watched_name.clone()),
                    ref_: ref_.to_erly(),
                }))
                .expect("peer sends registered-name monitor");
        }
        let mut setups = [
            monitor_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker receives first monitor"),
            monitor_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker receives second monitor"),
        ];
        setups.sort_by_key(|(id, _)| *id);
        assert_eq!(setups, [(71, original.clone()), (72, original.clone())]);

        rename.store(true, Ordering::Release);
        rename_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker reassigns the registered name");
        runtime
            .block_on(peer.send(DistMessage::DemonitorP {
                from: remote_watcher.to_erly(),
                to: MonitorTarget::Name(watched_name.clone()),
                ref_: cancel_ref.to_erly(),
            }))
            .expect("peer cancels the original named monitor");
        assert_eq!(
            demonitor_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("demonitor reaches the selected worker target"),
            (72, original.clone()),
            "demonitor is ref-keyed and must not follow the reassigned name"
        );

        exit_original.store(true, Ordering::Release);
        let saw_exit = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::PayloadMonitorPExit {
                            from: MonitorTarget::Name(name),
                            to,
                            ref_,
                            reason: EtfTerm::Atom(reason),
                        } = message.as_ref()
                        && name == &watched_name
                        && to == &remote_watcher.to_erly()
                        && ref_ == &completion_ref.to_erly()
                        && reason.as_str() == "finished"
                    {
                        return true;
                    }
                }
            }
            false
        });
        assert!(saw_exit, "target exit uses the original name wire object");

        runtime
            .block_on(peer.send(DistMessage::MonitorP {
                from: remote_watcher.to_erly(),
                to: MonitorTarget::Name(watched_name),
                ref_: disconnect_ref.to_erly(),
            }))
            .expect("peer monitors the replacement name owner");
        assert_eq!(
            monitor_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("replacement receives the monitor"),
            (73, replacement.clone())
        );
        runtime.block_on(peer.close()).expect("peer closes cleanly");
        assert_eq!(
            demonitor_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("node-down cleanup reaches the replacement owner"),
            (73, replacement)
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    /// A passive peer loss must reach every relationship and node observer on
    /// scheduler 2. Connection-owned relationships are routed by pid; the
    /// shard-wide event carries only pending-state and observer cleanup.
    #[test]
    fn named_runtime_fans_node_down_out_to_worker_relationships_and_observers() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 129, 0, 1));
        let ref_ = Ref::new("nonode@nohost".parse().unwrap(), 0, &[97]).expect("valid ref");
        let trigger = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (completed_tx, completed_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_target = target.clone();
        let producer_ref = ref_.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |scheduler, _| {
                Ok::<_, Infallible>(NodeDownLifecycleProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target: producer_target.clone(),
                    ref_: exact_ref(scheduler, producer_ref.clone()),
                    setup: setup_tx.clone(),
                    completed: completed_tx.clone(),
                    worker: false,
                    owner: None,
                    reported: false,
                })
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        let mut registered = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                registered = true;
                break;
            }
        }
        assert!(registered, "coordinator registers the real peer");

        trigger.store(true, Ordering::Release);
        let (worker, owner) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes its node-down relationship owner");
        assert_eq!(worker, 2, "the relationship owner belongs to scheduler 2");

        let (wire_owner, wire_ref) = runtime.block_on(async {
            let mut wire_owner = None;
            let mut wire_ref = None;
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    let DistEvent::Message(message) = event else {
                        continue;
                    };
                    match *message {
                        DistMessage::Link { from, to } if to == target.to_erly() => {
                            wire_owner = Some(from);
                        }
                        DistMessage::MonitorP {
                            from,
                            to: MonitorTarget::Pid(watched),
                            ref_: actual_ref,
                        } if watched == target.to_erly() && actual_ref.ids() == ref_.ids() => {
                            if let Some(existing) = wire_owner.as_ref() {
                                assert_eq!(existing.id(), from.id());
                            }
                            wire_ref = Some(actual_ref);
                        }
                        _ => {}
                    }
                }
                if wire_owner.is_some() && wire_ref.is_some() {
                    break;
                }
            }
            (wire_owner, wire_ref)
        });
        let wire_owner = wire_owner.expect("peer receives the worker link");
        assert_eq!(wire_owner.id(), owner.id());
        assert_eq!(wire_owner.node().as_str(), NODE);
        assert!(wire_ref.is_some(), "peer receives the worker monitor");

        runtime
            .block_on(peer.close())
            .expect("peer closes its distribution connection");
        assert_eq!(
            completed_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("node-down fanout reaches scheduler 2"),
            (2, true, true, true)
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        runtime.block_on(epmd.shutdown());
    }

    /// A dead-target monitor reply produced on scheduler 2 must leave through
    /// the coordinator rather than remaining in the worker's scheduler-local
    /// `NoprocReply` queue.
    #[test]
    fn named_runtime_flushes_worker_monitor_noproc_replies() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let watcher = DreamPid::external(Pid::new(PEER.parse().unwrap(), 131, 0, 1));
        let target = Pid::new("nonode@nohost".parse().unwrap(), 8_081, 0, 0);
        let ref_ = DreamRef::external(
            Ref::new(PEER.parse().unwrap(), 1, &[101]).expect("valid remote ref"),
        );
        let trigger = Arc::new(AtomicBool::new(false));
        let (source_tx, source_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_watcher = watcher.clone();
        let producer_target = target.clone();
        let producer_ref = ref_.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |scheduler, _| {
                Ok::<_, Infallible>(WorkerNoprocReplyProducer {
                    trigger: Arc::clone(&producer_trigger),
                    watcher: producer_watcher.clone(),
                    target: exact_pid(scheduler, producer_target.clone()),
                    ref_: producer_ref.clone(),
                    source: source_tx.clone(),
                    worker: false,
                    queued: false,
                })
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        let mut registered = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                registered = true;
                break;
            }
        }
        assert!(registered, "coordinator registers the real peer");

        trigger.store(true, Ordering::Release);
        assert_eq!(
            source_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker queues its noproc reply"),
            2
        );
        let saw_noproc = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::PayloadMonitorPExit {
                            from: MonitorTarget::Pid(from),
                            to,
                            ref_: actual_ref,
                            reason: EtfTerm::Atom(reason),
                        } = message.as_ref()
                        && from.id() == target.id()
                        && from.node().as_str() == NODE
                        && to == &watcher.to_erly()
                        && actual_ref == &ref_.to_erly()
                        && reason.as_str() == "noproc"
                    {
                        return true;
                    }
                }
            }
            false
        });
        assert!(saw_noproc, "worker noproc reply reaches the real peer");

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        let _ = runtime.block_on(peer.close());
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_fans_repeated_node_lifecycle_events_to_worker_observers() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (observed_tx, observed_rx) = mpsc::channel();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(NodeLifecycleObserver {
                    peer: PEER.parse().unwrap(),
                    ready: ready_tx.clone(),
                    observed: observed_tx.clone(),
                    worker: false,
                    owner: None,
                    last_counts: (0, 0),
                })
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config =
            runtime_assembly::prepend_runtime_service(config, move |scheduler, runtime| {
                build_named_node(named.clone(), scheduler, runtime)
            });
        let vm = Vm::start_blocking(config).expect("two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes control");
        assert_eq!(
            ready_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker installs its node observer")
                .0,
            2
        );

        let peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("first peer connection")
        });
        assert_eq!(
            observed_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("worker observes first nodeup"),
            (2, 1, 0)
        );
        runtime
            .block_on(peer.close())
            .expect("first connection closes passively");
        assert_eq!(
            observed_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("worker observes passive nodedown"),
            (2, 1, 1)
        );

        let peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("second peer connection")
        });
        assert_eq!(
            observed_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("worker observes second nodeup"),
            (2, 2, 1)
        );
        assert!(
            control
                .disconnect(&NodeName::parse(PEER).unwrap(), Duration::from_secs(2))
                .is_ok(),
            "coordinator disconnects the second peer explicitly"
        );
        assert_eq!(
            observed_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("worker observes explicit nodedown"),
            (2, 2, 2)
        );

        let _ = runtime.block_on(peer.close());
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_flushes_pending_noconnect_send_after_worker_auto_connect() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let mut peer = DreamNode::with_epmd(
            NodeName::parse(PEER).unwrap(),
            COOKIE,
            Arc::new(dreamvm_atom_table::AtomTable::default()),
            epmd_address,
        )
        .expect("construct real peer");
        runtime
            .block_on(peer.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))))
            .expect("peer listens before the worker requests a connection");

        let target = DreamPid::external(Pid::new(
            PEER.parse().unwrap(),
            211,
            0,
            peer.node_creation(),
        ));
        let trigger = Arc::new(AtomicBool::new(false));
        let (source_tx, source_rx) = mpsc::channel();
        let (connected_tx, connected_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_target = target.clone();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(AutoConnectSendProducer {
                    trigger: Arc::clone(&producer_trigger),
                    target: producer_target.clone(),
                    source: source_tx.clone(),
                    connected: connected_tx.clone(),
                    worker: false,
                    queued: false,
                })
            },
        );
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        let config =
            runtime_assembly::prepend_runtime_service(config, move |scheduler, runtime| {
                build_named_node(named.clone(), scheduler, runtime)
            });
        let vm = Vm::start_blocking(config).expect("two-worker named VM boots");

        trigger.store(true, Ordering::Release);
        assert_eq!(
            source_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker queues the pending send"),
            2
        );
        let accepted = runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), peer.accept_one()).await
            })
            .expect("coordinator reaches the registered peer")
            .expect("peer accepts the worker-triggered connection");
        assert_eq!(accepted.as_str(), NODE);
        assert!(
            connected_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("auto-connect resolves")
        );

        let (dist_tx, dist_rx) = DistInbox::new_in_domain(peer.identity_domain().clone());
        let saw_send = runtime.block_on(async {
            for _ in 0..100 {
                peer.poll_all(&dist_tx)
                    .await
                    .expect("peer polling succeeds");
                for event in dist_rx.drain() {
                    if let dreamvm_resources::DistEvent::Send { to, msg, .. } = event
                        && to.id() == target.id()
                        && msg.into_term().as_int() == Some(5150)
                    {
                        return true;
                    }
                }
            }
            false
        });
        assert!(saw_send, "pending noconnect payload follows auto-connect");

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        peer.stop_listening();
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_routes_monitor_completion_after_owner_migration() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 223, 0, 1));
        let ref_ = Ref::new("nonode@nohost".parse().unwrap(), 0, &[109]).expect("valid ref");
        let trigger = Arc::new(AtomicBool::new(false));
        let evacuate = Arc::new(AtomicBool::new(false));
        let owner = Arc::new(Mutex::new(None));
        let down_reported = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (migrated_tx, migrated_rx) = mpsc::channel();
        let (down_tx, down_rx) = mpsc::channel();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            {
                let trigger = Arc::clone(&trigger);
                let evacuate = Arc::clone(&evacuate);
                let owner = Arc::clone(&owner);
                let down_reported = Arc::clone(&down_reported);
                let target = target.clone();
                let ref_ = ref_.clone();
                move |scheduler, _| {
                    Ok::<_, Infallible>(MigrationMonitorProducer {
                        trigger: Arc::clone(&trigger),
                        evacuate: Arc::clone(&evacuate),
                        target: target.clone(),
                        ref_: exact_ref(scheduler, ref_.clone()),
                        owner: Arc::clone(&owner),
                        setup: setup_tx.clone(),
                        migrated: migrated_tx.clone(),
                        down: down_tx.clone(),
                        down_reported: Arc::clone(&down_reported),
                        worker: false,
                        initialized: false,
                        evacuation_requested: false,
                        migration_reported: false,
                    })
                }
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config =
            runtime_assembly::prepend_runtime_service(config, move |scheduler, runtime| {
                build_named_node(named.clone(), scheduler, runtime)
            });
        let vm = Vm::start_blocking(config).expect("two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes control");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real peer connects")
        });
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                break;
            }
        }

        trigger.store(true, Ordering::Release);
        let (source, watcher) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker creates its migratable monitor owner");
        assert_eq!(source, 2);
        let (wire_watcher, wire_ref) = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::MonitorP {
                            from,
                            to: MonitorTarget::Pid(watched),
                            ref_: wire_ref,
                        } = *message
                        && watched == target.to_erly()
                        && wire_ref.ids() == ref_.ids()
                    {
                        return (from, wire_ref);
                    }
                }
            }
            panic!("peer never receives the pre-migration monitor")
        });
        assert_eq!(wire_watcher.id(), watcher.id());
        evacuate.store(true, Ordering::Release);
        assert_eq!(
            migrated_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("idle primary steals the published monitor owner"),
            (1, watcher.clone())
        );

        runtime
            .block_on(peer.send(DistMessage::MonitorPExit {
                from: MonitorTarget::Pid(target.to_erly()),
                to: wire_watcher,
                ref_: wire_ref,
                reason: EtfTerm::Atom("migrated".parse().unwrap()),
            }))
            .expect("peer returns monitor completion after migration");
        assert_eq!(
            down_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("completion follows the owner to scheduler 1"),
            1
        );

        let _ = runtime.block_on(peer.close());
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        runtime.block_on(epmd.shutdown());
    }

    #[test]
    fn named_runtime_flushes_worker_operation_queued_during_shutdown() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let epmd = runtime
            .block_on(EpmdLease::start(
                EpmdStrategy::Embedded,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            ))
            .expect("private EPMD starts");
        let epmd_address = epmd.address();
        let target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 227, 0, 1));
        let (source_tx, source_rx) = mpsc::channel();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            {
                let target = target.clone();
                move |_, _| {
                    Ok::<_, Infallible>(ShutdownSendProducer {
                        target: target.clone(),
                        source: source_tx.clone(),
                        worker: false,
                    })
                }
            },
        );
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::External, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config =
            runtime_assembly::prepend_runtime_service(config, move |scheduler, runtime| {
                build_named_node(named.clone(), scheduler, runtime)
            });
        let vm = Vm::start_blocking(config).expect("two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes control");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real peer connects")
        });
        let mut registered = false;
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                registered = true;
                break;
            }
        }
        assert!(registered, "coordinator registers the peer before shutdown");

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        assert_eq!(
            source_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker queues its final operation during shutdown"),
            2
        );
        let saw_send = runtime.block_on(async {
            for _ in 0..100 {
                match peer.poll_with_timeout(Duration::from_millis(50)).await {
                    Ok(events) => {
                        for event in events {
                            if let DistEvent::Message(message) = event
                                && let DistMessage::Send { message, .. }
                                | DistMessage::SendSender { message, .. } = *message
                                && message == EtfTerm::Integer(9090)
                            {
                                return true;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            false
        });
        assert!(saw_send, "peer receives the worker's final shutdown send");

        let _ = runtime.block_on(peer.close());
        runtime.block_on(epmd.shutdown());
    }

    /// A non-primary scheduler owns both link endpoints. The coordinator must
    /// preserve the worker's LINK-before-UNLINK publication order, while EXIT
    /// and UNLINK_ID_ACK completions return to the actual process owner.
    #[test]
    fn named_runtime_routes_worker_link_unlink_and_peer_exit_lifecycle() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let unlink_target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 120, 0, 1));
        let exit_target = DreamPid::external(Pid::new(PEER.parse().unwrap(), 121, 0, 1));
        let trigger = Arc::new(AtomicBool::new(false));
        let unlink = Arc::new(AtomicBool::new(false));
        let (setup_tx, setup_rx) = mpsc::channel();
        let (ack_tx, ack_rx) = mpsc::channel();
        let (exit_tx, exit_rx) = mpsc::channel();
        let producer_trigger = Arc::clone(&trigger);
        let producer_unlink = Arc::clone(&unlink);
        let producer_unlink_target = unlink_target.clone();
        let producer_exit_target = exit_target.clone();
        let config = runtime_assembly::attach_runtime_service(
            VmConfig::new().scheduler_topology(topology),
            move |_, _| {
                Ok::<_, Infallible>(LinkLifecycleProducer {
                    trigger: Arc::clone(&producer_trigger),
                    unlink: Arc::clone(&producer_unlink),
                    unlink_target: producer_unlink_target.clone(),
                    exit_target: producer_exit_target.clone(),
                    setup: setup_tx.clone(),
                    unlink_ack: ack_tx.clone(),
                    peer_exit: exit_tx.clone(),
                    worker: false,
                    unlinker: None,
                    exit_receiver: None,
                    unlink_queued: false,
                    reported_ack: false,
                    reported_exit: false,
                })
            },
        );

        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let named = NamedNodeConfig::new(NodeName::parse(NODE).unwrap(), COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd_address)
            .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .publish_control(control_tx);
        let config = runtime_assembly::attach_runtime_service(config, move |scheduler, runtime| {
            build_named_node(named.clone(), scheduler, runtime)
        });
        let vm = Vm::start_blocking(config).expect("internal two-worker named VM boots");
        let control = control_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("named runtime publishes its control handle");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("peer runtime");
        let mut peer = runtime.block_on(async {
            connect(
                &dreamvm_test_epmd::initiator_identity(PEER),
                &NodeName::parse(NODE).unwrap(),
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("real distribution peer connects")
        });
        for _ in 0..50 {
            if control
                .connected_nodes(Duration::from_millis(100))
                .is_ok_and(|nodes| nodes.iter().any(|node| node.as_str() == PEER))
            {
                break;
            }
        }

        trigger.store(true, Ordering::Release);
        let (worker, unlinker, exit_receiver) = setup_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker publishes both link owners");
        assert_eq!(worker, 2, "both links originate on scheduler 2");

        let (wire_unlinker, wire_exit_receiver) = runtime.block_on(async {
            let mut wire_unlinker = None;
            let mut wire_exit_receiver = None;
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::Link { from, to } = *message
                    {
                        if to == unlink_target.to_erly() {
                            wire_unlinker = Some(from);
                        } else if to == exit_target.to_erly() {
                            wire_exit_receiver = Some(from);
                        }
                    }
                }
                if wire_unlinker.is_some() && wire_exit_receiver.is_some() {
                    break;
                }
            }
            (wire_unlinker, wire_exit_receiver)
        });
        let wire_unlinker = wire_unlinker.expect("peer receives worker unlink link");
        let wire_exit_receiver = wire_exit_receiver.expect("peer receives worker peer-exit link");
        assert_eq!(wire_unlinker.id(), unlinker.id());
        assert_eq!(wire_exit_receiver.id(), exit_receiver.id());
        assert_eq!(wire_unlinker.node().as_str(), NODE);
        assert_eq!(wire_exit_receiver.node().as_str(), NODE);

        runtime
            .block_on(peer.send(DistMessage::Exit {
                from: exit_target.to_erly(),
                to: wire_exit_receiver,
                reason: EtfTerm::Atom("peer_finished".parse().unwrap()),
                trace_token: None,
            }))
            .expect("peer sends linked exit to worker owner");
        unlink.store(true, Ordering::Release);

        let unlink_frame = runtime.block_on(async {
            for _ in 0..100 {
                for event in peer
                    .poll_with_timeout(Duration::from_millis(50))
                    .await
                    .expect("real peer poll succeeds")
                {
                    if let DistEvent::Message(message) = event
                        && let DistMessage::UnlinkId { id, from, to } = *message
                        && from == wire_unlinker
                        && to == unlink_target.to_erly()
                    {
                        return Some((id, from, to));
                    }
                }
            }
            None
        });
        let (unlink_id, from, to) = unlink_frame.expect("peer receives worker unlink");
        assert_eq!(unlink_id, 73);
        runtime
            .block_on(peer.send(DistMessage::UnlinkIdAck {
                id: unlink_id,
                from: to,
                to: from,
            }))
            .expect("peer acknowledges worker unlink");

        assert_eq!(
            exit_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("peer exit returns to owning worker"),
            2
        );
        assert_eq!(
            ack_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("unlink ack returns to owning worker"),
            2
        );

        runtime.block_on(peer.close()).ok();
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
