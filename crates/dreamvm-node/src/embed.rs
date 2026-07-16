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
    name: String,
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
    pub fn new(name: impl Into<String>, cookie: impl Into<String>) -> Self {
        Self {
            name: name.into(),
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
/// `-sname` startup in OTP. Named distribution currently requires a
/// single-scheduler [`VmConfig`]; a larger topology returns
/// [`NamedNodeBootError::MultiSchedulerUnsupported`] before acquiring runtime
/// or network resources.
pub trait VmConfigNodeExt {
    /// Attach one named distribution service to this VM.
    #[must_use]
    fn named_node(self, config: NamedNodeConfig) -> Self;
}

impl VmConfigNodeExt for VmConfig {
    fn named_node(self, config: NamedNodeConfig) -> Self {
        runtime_assembly::attach_checked_runtime_service(
            self,
            |topology| {
                (topology.total() == 1).then_some(()).ok_or(
                    NamedNodeBootError::MultiSchedulerUnsupported {
                        scheduler_count: topology.total(),
                    },
                )
            },
            move |scheduler, runtime| build_named_node(config.clone(), scheduler, runtime),
        )
    }
}

/// Why a configured named node could not start.
#[derive(Debug, thiserror::Error)]
pub enum NamedNodeBootError {
    /// Inbound distribution routing is not yet sharded across scheduler workers.
    #[error("named distribution currently requires one scheduler worker, got {scheduler_count}")]
    MultiSchedulerUnsupported {
        /// Configured BEAM scheduler-worker count.
        scheduler_count: usize,
    },
    /// The node name is not a valid `name@host` identity.
    #[error("invalid named-node identity {name:?}: {reason}")]
    InvalidNodeName {
        /// The rejected identity.
        name: String,
        /// The parser's reason.
        reason: String,
    },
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
    NodeName::parse(&config.name).map_err(|error| NamedNodeBootError::InvalidNodeName {
        name: config.name.clone(),
        reason: error.to_string(),
    })?;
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
        .process_table()
        .whereis_name(&AtomIndex::pack(net_kernel, 0, 0))
        .is_some()
    {
        return Err(NamedNodeBootError::NetKernelAlreadyRegistered);
    }
    let node_name = Atom::from_utf8(config.name.as_bytes()).map_err(|error| {
        NamedNodeBootError::InvalidNodeName {
            name: config.name.clone(),
            reason: error.to_string(),
        }
    })?;

    runtime.block_on(async move {
        let epmd = EpmdLease::start(config.epmd_strategy, config.epmd_address).await?;
        let epmd_address = epmd.address();
        let mut node = match DreamNode::with_epmd(
            &config.name,
            &config.cookie,
            scheduler.arc_atom_table(),
            epmd_address,
        ) {
            Ok(node) => node
                .with_io_accounting(scheduler.io_accounting())
                .with_net_ticktime(std::time::Duration::from_secs(u64::from(
                    config.net_ticktime,
                )))
                .with_visibility(config.visible)
                .with_native_callback_handle(scheduler.native_callback_handle())
                .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit()),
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
        dreamvm_bif_erlang::lifecycle::seed_live_node(&registries, &config.name);
        dreamvm_bif_erlang::lifecycle::seed_node_creation(&registries, node.node_creation());
        scheduler.assign_live_node(node_name.clone());
        // The VM booted before distribution selected its public node name, so
        // local pids remain keyed under the internal nonode identity. Refs
        // minted after static naming already carry the public name, while refs
        // minted before naming acquire it only on the wire. Teach process-table
        // identity boundaries that both forms name this VM; local registries
        // can then use one internal key without changing the BEAM-visible ref.
        scheduler
            .process_table_mut()
            .set_wire_node_alias(node_name.clone());

        install_net_kernel_host(
            scheduler,
            node_name.clone(),
            net_ticktime,
            config.longnames,
            runtime,
        )?;
        // Settle the host's registration before an application callback can
        // resolve `whereis(net_kernel)`.
        let _ = scheduler.run_one();

        let mut distribution = DistributionRuntime::new(node, Some(epmd));
        distribution.set_coordinator_notify(scheduler.scheduler_inbox_notify());
        distribution.set_worker_node_alias(node_name);
        if let Some(publisher) = config.control {
            let control = distribution.enable_control();
            let _ = publisher.send(control);
        }
        Ok(distribution)
    })
}

#[cfg(test)]
mod multi_scheduler_tests {
    use std::convert::Infallible;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::Duration;

    use dreamvm_host_runtime::{
        SchedulerRuntimeService, SchedulerTopology, ShutdownOutcome, Vm, VmConfig, runtime_assembly,
    };
    use dreamvm_sched::Scheduler;
    use dreamvm_term::{Pid as DreamPid, Term};
    use erly_erldist_tokio::{ConnectOptions, DistEvent, DistMessage, connect};
    use erly_etf::Term as EtfTerm;
    use erly_symbols::{NodeName, Pid};

    use super::{NamedNodeConfig, build_named_node};
    use crate::EpmdStrategy;

    const NODE: &str = "multi_send_embed@127.0.0.1";
    const PEER: &str = "multi_send_peer@127.0.0.1";
    const COOKIE: &str = "multi_scheduler_send_cookie";

    struct SendProducer {
        trigger: Arc<AtomicBool>,
        target: Pid,
        source: mpsc::Sender<u32>,
        worker: bool,
        sent: bool,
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
            let from = Pid::new("nonode@nohost".parse().unwrap(), 17, 0, 0);
            assert_eq!(
                scheduler
                    .process_table()
                    .wire_node_alias()
                    .map(|node| node.as_str()),
                Some(NODE),
                "the named runtime installs its static identity on every worker"
            );
            scheduler
                .process_table_mut()
                .deliver_send(
                    &from,
                    &Term::pid(DreamPid::new(self.target.clone())),
                    &Term::int(4242),
                    false,
                )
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

    fn unused_address() -> SocketAddr {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .expect("reserve an ephemeral address");
        listener.local_addr().expect("read ephemeral address")
    }

    #[test]
    fn named_runtime_serializes_non_primary_scheduler_sends_through_its_peer_pool() {
        let epmd_address = unused_address();
        let topology = SchedulerTopology::new(2).expect("two-worker topology is valid");
        let target = Pid::new(PEER.parse().unwrap(), 99, 0, 1);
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
        let named = NamedNodeConfig::new(NODE, COOKIE)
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
                .is_ok_and(|nodes| nodes.iter().any(|node| node == PEER))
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
}
