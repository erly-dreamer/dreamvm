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
    /// The configured cookie cannot be represented by the original atom store.
    #[error("could not seed distribution cookie: {0}")]
    Cookie(#[from] dreamvm_bif_erlang::vm_registries::CookieProjectionError),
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
    let node_name = config.name.as_atom().clone();

    let init_args = {
        let current = scheduler.init_args();
        current.as_ref().clone()
    };
    scheduler.set_init_args(init_args.with_static_node_longnames(config.longnames));

    runtime.block_on(async move {
        let epmd = EpmdLease::start(config.epmd_strategy, config.epmd_address).await?;
        let epmd_address = epmd.address();
        let allocation_context = scheduler
            .vm_registries()
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Other);
        let constructed = allocation_context.with_scope(|| {
            DreamNode::with_epmd_in_domain(
                config.name.clone(),
                &config.cookie,
                scheduler.arc_atom_table(),
                epmd_address,
                scheduler.vm_identity_domain().clone(),
                scheduler.port_id_generator(),
            )
        });
        let mut node = match constructed {
            Ok(node) => allocation_context.with_scope(|| {
                node.with_allocation_context(allocation_context.clone())
                    .with_io_accounting(scheduler.io_accounting())
                    .with_net_ticktime(std::time::Duration::from_secs(u64::from(
                        config.net_ticktime,
                    )))
                    .with_visibility(config.visible)
                    .with_native_callback_handle(scheduler.native_callback_handle())
                    .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit())
                    // Outgoing handshakes read the VM cookie store at dial time.
                    .with_cookie_resolver(std::sync::Arc::new(
                        crate::VmCookieResolver::new(scheduler.vm_registries()).with_auth_queries(
                            scheduler.native_callback_handle(),
                            scheduler.process_services().clone(),
                        ),
                    ))
            }),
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
        if let Err(error) =
            dreamvm_bif_erlang::lifecycle::seed_default_cookie(&registries, &config.cookie)
        {
            node.stop_listening();
            epmd.shutdown().await;
            return Err(error.into());
        }
        dreamvm_bif_erlang::lifecycle::seed_node_alive(&registries, true);
        dreamvm_bif_erlang::lifecycle::seed_live_node(&registries, config.name.as_str());
        let creation = node.node_creation();
        dreamvm_bif_erlang::lifecycle::seed_node_creation(&registries, creation);
        if let Err(error) = install_net_kernel_host(
            scheduler,
            node_name,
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
        distribution.install_primary_dist_outbox_publisher(scheduler);
        if let Some(publisher) = config.control {
            let control = distribution.enable_control();
            let _ = publisher.send(control);
        }
        Ok(distribution)
    })
}
