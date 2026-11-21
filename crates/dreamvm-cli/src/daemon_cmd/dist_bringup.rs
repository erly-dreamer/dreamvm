//! Native distribution bring-up shared by a `-sname`/`-name` boot and a later
//! `net_kernel:start/1,2`.
//!
//! Both a `-sname`/`-name` boot and `net_kernel:start/1,2` only prepare the node
//! and its EPMD ([`DistBringup::prepare`]); `net_kernel`'s own listen sequence
//! binds it and registers it through the `epmd_module`, so as in OTP no peer
//! reaches the node before `net_kernel` exists. A boot whose kernel starts no
//! `net_kernel` brings its node up natively instead (`NodeBringup::register`).

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use dreamvm_config::{DistTlsVerify, NodeNameMode, VmConfig};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_exec::CodeServerView;
use dreamvm_core_heap::etf_wire::SharedLocalFunResolver;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use dreamvm_node::core_node::{
    CoreDistributionRuntime, CoreDreamNode, CoreNodeError, CoreTlsConfig,
};
use dreamvm_node::{
    EpmdLease, NodeBringup, NodeStartError, NodeStartOptions, PreparedNode, StartedNode,
};
use erly_symbols::NodeName;

use super::{
    DaemonError, acquire_epmd, host_part_for_bare_name, notes_quiet, resolve_configured_cookie,
};

/// The configuration a node is started from, captured once per VM.
pub(crate) struct DistBringup {
    config: VmConfig,
    listen_port: Option<u16>,
    peer_cookies: Vec<(String, String)>,
    atoms: Arc<AtomTable>,
    nodes: Arc<NodeIdentityTable>,
    dir: Arc<PidSlotDirectory>,
    code_server: CodeServerView,
}

/// Why [`DistBringup::bind`] produced no node.
#[allow(private_interfaces)]
pub(crate) enum DistStartError {
    /// The cookie, EPMD, or node configuration was unusable.
    Config(DaemonError),
    /// The listener could not be bound, or EPMD refused the registration.
    Listen(CoreNodeError),
}

impl DistStartError {
    /// The operator-facing description, also the reason `net_kernel:start` reports.
    pub(crate) fn message(self) -> String {
        self.into_daemon_error().to_string()
    }

    /// The boot-time rendering, which ends the daemon before any BEAM code runs.
    pub(super) fn into_daemon_error(self) -> DaemonError {
        match self {
            Self::Config(error) => error,
            Self::Listen(CoreNodeError::Epmd(msg)) => DaemonError::load(format!(
                "dist listen failed: EPMD registration failed: {msg}"
            )),
            Self::Listen(other) => DaemonError::load(format!("dist listen failed: {other}")),
        }
    }
}

impl DistBringup {
    pub(crate) fn new(
        config: VmConfig,
        listen_port: Option<u16>,
        peer_cookies: Vec<(String, String)>,
        atoms: Arc<AtomTable>,
        nodes: Arc<NodeIdentityTable>,
        dir: Arc<PidSlotDirectory>,
        code_server: CodeServerView,
    ) -> Self {
        Self {
            config,
            listen_port,
            peer_cookies,
            atoms,
            nodes,
            dir,
            code_server,
        }
    }

    /// Qualifies a `net_kernel:start` name the way `net_kernel:create_name/3` does
    /// (`lib/kernel/src/net_kernel.erl:2404`).
    ///
    /// On failure the `Err` carries the text OTP logs through `error_logger:info_msg/1`
    /// before `init/1` answers `{error, badarg}`.
    pub(crate) fn qualify(name: &str, longnames: bool) -> Result<String, &'static str> {
        const INVALID: &str = "Invalid node name!\nPlease check your configuration\n";
        let mode = if longnames {
            NodeNameMode::Long
        } else {
            NodeNameMode::Short
        };
        let qualified = match name.split_once('@') {
            Some((_, "")) => return Err(INVALID),
            Some(_) => {
                if dreamvm_config::node_name_contradicts_domain(name, mode) {
                    return Err(INVALID);
                }
                name.to_owned()
            }
            None => match host_part_for_bare_name(mode) {
                Ok(host) => format!("{name}@{host}"),
                Err(dreamvm_config::BareNameHostError::Short) => {
                    return Err("Can't set short node name!\nPlease check your configuration\n");
                }
                Err(dreamvm_config::BareNameHostError::Long) => {
                    return Err("Can't set long node name!\nPlease check your configuration\n");
                }
            },
        };
        NodeName::parse(&qualified).map_err(|_| INVALID)?;
        Ok(qualified)
    }

    /// Starts a node that only dials out (`dist_listen false`): no listener and no
    /// EPMD registration. A node named `undefined@Host` takes its name from the
    /// first peer it connects to.
    fn start_outbound(&self, opts: &NodeStartOptions) -> Result<StartedNode, DistStartError> {
        let epmd_addr = self
            .config
            .dist
            .epmd
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4369)));
        let mut node = self.configure(opts, epmd_addr)?;
        if node.local_name().name() == "undefined" {
            node = node.with_dynamic_name();
        }
        let node = Arc::new(node);
        Ok(StartedNode {
            runtime: CoreDistributionRuntime::outbound_only(Arc::clone(&node), None),
            node,
        })
    }

    /// Configures a node that listens, and provides the EPMD `erl_epmd` registers
    /// with (a custom `epmd_module` needs none). `net_kernel` binds and registers
    /// it, for a `-sname`/`-name` boot as for `net_kernel:start/1,2`.
    pub(crate) async fn prepare(
        &self,
        opts: &NodeStartOptions,
    ) -> Result<PreparedNode, DistStartError> {
        let (epmd_lease, epmd_addr) = self.acquire_epmd(opts.erl_epmd).await?;
        let node = Arc::new(self.configure(opts, epmd_addr)?);
        let dist = &self.config.dist;
        let default_ports = match dist.erl_dist_port.or(self.listen_port) {
            Some(port) => (port, port),
            None => dist.port_range.unwrap_or((0, 0)),
        };
        Ok(PreparedNode {
            node,
            epmd_lease,
            default_ports,
        })
    }

    /// The EPMD this VM hosts or borrows when `needed` (never with a fixed
    /// `ERL_DIST_PORT`), and its address.
    async fn acquire_epmd(
        &self,
        needed: bool,
    ) -> Result<(Option<EpmdLease>, SocketAddr), DistStartError> {
        let config = &self.config;
        let configured_epmd_addr = config
            .dist
            .epmd
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4369)));
        let epmd_lease = if !needed || config.dist.erl_dist_port.is_some() {
            None
        } else {
            Some(
                acquire_epmd(config.dist.epmd_mode, configured_epmd_addr)
                    .await
                    .map_err(DistStartError::Config)?,
            )
        };
        let epmd_addr = epmd_lease
            .as_ref()
            .map(EpmdLease::address)
            .unwrap_or(configured_epmd_addr);
        Ok((epmd_lease, epmd_addr))
    }

    /// The node `opts` names, configured from the VM's distribution settings.
    fn configure(
        &self,
        opts: &NodeStartOptions,
        epmd_addr: SocketAddr,
    ) -> Result<CoreDreamNode, DistStartError> {
        let config = &self.config;
        let cookie = resolve_configured_cookie(config).map_err(DistStartError::Config)?;
        let invalid = |e: &dyn std::fmt::Display| {
            DistStartError::Config(DaemonError::usage(format!(
                "invalid node configuration: {e}"
            )))
        };
        let local_name = NodeName::parse(&opts.qualified_name).map_err(|e| invalid(&e))?;
        let mut node = CoreDreamNode::start(
            local_name,
            cookie,
            Arc::clone(&self.atoms),
            Arc::clone(&self.nodes),
            Arc::clone(&self.dir),
        )
        .map_err(|e| invalid(&e))?
        .with_epmd(epmd_addr)
        .with_visibility(!opts.hidden);
        if let Some(fixed_port) = config.dist.erl_dist_port {
            node = node.with_erl_dist_port(fixed_port);
        }
        node = node
            .with_net_ticktime(opts.net_ticktime)
            .with_tick_intensity(opts.tick_intensity);
        if let Some(tls_params) = &config.dist.tls {
            let core_tls = match tls_params.verify {
                DistTlsVerify::MutualAuth => {
                    CoreTlsConfig::mutual_auth(&tls_params.cert, &tls_params.key, &tls_params.ca)
                }
                DistTlsVerify::ServerAuth => {
                    CoreTlsConfig::server_auth(&tls_params.cert, &tls_params.key, &tls_params.ca)
                }
            };
            node = node.with_tls(core_tls);
        }
        for (peer_str, peer_cookie) in &self.peer_cookies {
            if let Ok(peer_name) = NodeName::parse(peer_str) {
                node.set_peer_cookie(&peer_name, peer_cookie.clone());
            }
        }
        node.enable_auto_beam_spawn();
        node.set_local_fun_resolver(self.local_fun_resolver());
        node.set_export_stub_maker(dreamvm_host_runtime::distribution::export_stub_maker(
            self.code_server.clone(),
            Arc::clone(&self.atoms),
        ));
        node.set_system_logger(dreamvm_host_runtime::distribution::system_logger(
            self.code_server.clone(),
            Arc::clone(&self.dir),
            &self.atoms,
        ));
        Ok(node)
    }

    fn local_fun_resolver(&self) -> SharedLocalFunResolver {
        dreamvm_host_runtime::distribution::local_fun_resolver(self.code_server.clone())
    }

    async fn listen(&self, node: &CoreDreamNode) -> Result<SocketAddr, DistStartError> {
        let dist = &self.config.dist;
        if let Some(port) = dist.erl_dist_port.or(self.listen_port) {
            return node
                .listen(SocketAddr::from(([0, 0, 0, 0], port)))
                .await
                .map_err(DistStartError::Listen);
        }
        if let Some((lo, hi)) = dist.port_range {
            let mut last_err = None;
            for p in lo..=hi {
                match node.listen(SocketAddr::from(([0, 0, 0, 0], p))).await {
                    Ok(addr) => return Ok(addr),
                    Err(e) => last_err = Some(e),
                }
            }
            return Err(DistStartError::Config(DaemonError::load(format!(
                "dist listen failed across port range {lo}..={hi}: {}",
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "empty range".to_owned())
            ))));
        }
        node.listen(SocketAddr::from(([0, 0, 0, 0], 0)))
            .await
            .map_err(DistStartError::Listen)
    }
}

/// The operator note printed once a node accepts connections.
fn listening_note(node: &CoreDreamNode, addr: SocketAddr, config: &VmConfig) -> String {
    let name = node.local_name();
    if let Some(fixed_port) = config.dist.erl_dist_port {
        return format!(
            "dreamvm daemon: {name} listening on dist port {addr} \
             (ERL_DIST_PORT={fixed_port}; EPMD bypassed -- peers connect directly)"
        );
    }
    format!("dreamvm daemon: {name} listening on dist port {addr}")
}

/// The reason a node reports when its accept loop cannot start.
fn accept_failure(error: CoreNodeError) -> String {
    format!("dist runtime startup failed: {error}")
}

impl NodeBringup for DistBringup {
    fn qualify(&self, name: &str, longnames: bool) -> Result<String, &'static str> {
        Self::qualify(name, longnames)
    }

    fn start_outbound(
        &self,
        options: NodeStartOptions,
    ) -> Pin<Box<dyn Future<Output = Result<StartedNode, NodeStartError>> + Send + '_>> {
        Box::pin(async move {
            self.start_outbound(&options)
                .map_err(|error| NodeStartError(error.message()))
        })
    }

    fn prepare(
        &self,
        options: NodeStartOptions,
    ) -> Pin<Box<dyn Future<Output = Result<PreparedNode, NodeStartError>> + Send + '_>> {
        Box::pin(async move {
            self.prepare(&options)
                .await
                .map_err(|error| NodeStartError(error.message()))
        })
    }

    fn register(
        &self,
        prepared: PreparedNode,
    ) -> Pin<Box<dyn Future<Output = Result<StartedNode, NodeStartError>> + Send + '_>> {
        Box::pin(async move {
            let addr = self
                .listen(&prepared.node)
                .await
                .map_err(|error| NodeStartError(error.message()))?;
            let runtime =
                CoreDistributionRuntime::start_arc(Arc::clone(&prepared.node), prepared.epmd_lease)
                    .map_err(|error| NodeStartError(accept_failure(error)))?;
            self.listening(&prepared.node, addr);
            Ok(StartedNode {
                node: prepared.node,
                runtime,
            })
        })
    }

    fn listening(&self, node: &CoreDreamNode, listen_addr: SocketAddr) {
        let note = listening_note(node, listen_addr, &self.config);
        if self.config.node.as_deref() == Some(node.local_name().as_str()) {
            daemon_note!("{note}");
        } else {
            tracing::info!("{note}");
        }
    }
}
