//! Native distribution bring-up shared by a `-sname`/`-name` boot and a later
//! `net_kernel:start/1,2`.
//!
//! Both paths bind the listener and register with EPMD (or use `ERL_DIST_PORT`)
//! through [`DistBringup::bind`], then start accepting with [`BoundDist::accept`].
//! The boot path binds before any BEAM code, so `-master` can dial out, but
//! accepts only when kernel's `net_sup` starts its `net_kernel` child: as in OTP,
//! no peer reaches the node before `net_kernel` exists. The dynamic path does both
//! on the Tokio runtime while the `net_sup` process that asked waits for the answer.

use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use dreamvm_config::{DistTlsVerify, NodeNameMode, VmConfig};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_code::{CLOSURE_FLAG_HAS_MOD_ID, CodeServer};
use dreamvm_core_heap::etf_wire::{LocalFunWireMeta, SharedLocalFunResolver};
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use dreamvm_node::core_node::{
    CoreDistributionRuntime, CoreDreamNode, CoreNodeError, CoreTlsConfig,
};
use dreamvm_node::{EpmdLease, EpmdOwnership};
use erly_symbols::NodeName;

use super::{DaemonError, acquire_epmd, host_part_for_bare_name, resolve_configured_cookie};

/// The configuration a node is started from, captured once per VM.
pub(crate) struct DistBringup {
    config: VmConfig,
    listen_port: Option<u16>,
    peer_cookies: Vec<(String, String)>,
    atoms: Arc<AtomTable>,
    nodes: Arc<NodeIdentityTable>,
    dir: Arc<PidSlotDirectory>,
    code_servers: Arc<RwLock<Arc<CodeServer>>>,
}

/// The per-start choices: the boot flags, or the completed `net_kernel` options.
pub(crate) struct DistOptions {
    pub(crate) qualified_name: String,
    pub(crate) hidden: bool,
    pub(crate) net_ticktime: Option<Duration>,
    pub(crate) tick_intensity: Option<u32>,
}

/// A node whose listener is bound and whose name is registered, not yet accepting.
pub(crate) struct BoundDist {
    pub(crate) node: Arc<CoreDreamNode>,
    epmd_lease: Option<EpmdLease>,
    bound: SocketAddr,
    pub(crate) epmd_addr: SocketAddr,
}

/// A node that is listening and accepting connections.
pub(crate) struct StartedDist {
    pub(crate) node: Arc<CoreDreamNode>,
    pub(crate) runtime: CoreDistributionRuntime,
}

/// Why [`DistBringup::start`] produced no node.
#[allow(private_interfaces)]
pub(crate) enum DistStartError {
    /// The cookie, EPMD, or node configuration was unusable.
    Config(DaemonError),
    /// The listener could not be bound, or EPMD refused the registration.
    Listen(CoreNodeError),
}

impl DistStartError {
    /// EPMD refused the name, OTP's `{error, duplicate_name}` (`erl_epmd.erl:489`).
    pub(crate) fn is_duplicate_name(&self) -> bool {
        matches!(self, Self::Listen(error) if error.is_duplicate_name())
    }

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
        code_servers: Arc<RwLock<Arc<CodeServer>>>,
    ) -> Self {
        Self {
            config,
            listen_port,
            peer_cookies,
            atoms,
            nodes,
            dir,
            code_servers,
        }
    }

    pub(crate) fn config(&self) -> &VmConfig {
        &self.config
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

    /// Binds the listener and registers the name, without accepting connections yet.
    pub(crate) async fn bind(&self, opts: DistOptions) -> Result<BoundDist, DistStartError> {
        let config = &self.config;
        let cookie = resolve_configured_cookie(config).map_err(DistStartError::Config)?;
        let local_name = NodeName::parse(&opts.qualified_name).map_err(|e| {
            DistStartError::Config(DaemonError::usage(format!(
                "invalid node configuration: {e}"
            )))
        })?;

        let configured_epmd_addr = config
            .dist
            .epmd
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4369)));
        let epmd_lease = if config.dist.erl_dist_port.is_some() {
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

        let mut node = CoreDreamNode::start(
            local_name,
            cookie,
            Arc::clone(&self.atoms),
            Arc::clone(&self.nodes),
            Arc::clone(&self.dir),
        )
        .map_err(|e| {
            DistStartError::Config(DaemonError::usage(format!(
                "invalid node configuration: {e}"
            )))
        })?
        .with_epmd(epmd_addr)
        .with_visibility(!opts.hidden);
        if let Some(fixed_port) = config.dist.erl_dist_port {
            node = node.with_erl_dist_port(fixed_port);
        }
        if let Some(net_ticktime) = opts.net_ticktime {
            node = node.with_net_ticktime(net_ticktime);
        }
        if let Some(tick_intensity) = opts.tick_intensity {
            node = node.with_tick_intensity(tick_intensity);
        }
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
        node.set_system_logger(self.system_logger());

        let node = Arc::new(node);
        let bound = self.listen(&node).await?;
        Ok(BoundDist {
            node,
            epmd_lease,
            bound,
            epmd_addr,
        })
    }

    /// Local funs travel as `NEW_FUN_EXT` with their defining module's lambda metadata
    /// and, since OTP 27, the sending node's `init` process as creator
    /// (`erts/emulator/beam/external.c:3974`).
    fn local_fun_resolver(&self) -> SharedLocalFunResolver {
        let code_servers = Arc::clone(&self.code_servers);
        let dir = Arc::clone(&self.dir);
        let init_atom = self.atoms.intern("init");
        Arc::new(move |flags: u8, packed: u64| {
            let code_server = Arc::clone(&code_servers.read().unwrap_or_else(|e| e.into_inner()));
            let lam_idx = (packed >> 32) as usize;
            let module = if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
                code_server.get_by_id(packed as u32)?
            } else {
                code_server.get_by_id(code_server.active_id_of(packed as u32)?)?
            };
            let lam = module.lambdas.get(lam_idx)?;
            Some(LocalFunWireMeta {
                mod_atom: module.name_atom,
                arity: lam.arity,
                uniq: module.md5,
                index: lam.index,
                old_index: lam.old_index as i32,
                old_uniq: lam.old_uniq as i32,
                creator_pid: dir.whereis_name(init_atom)?,
            })
        })
    }

    /// The process `erlang:system_logger/1` names: the registered `logger` by default.
    fn system_logger(&self) -> dreamvm_node::core_node::SystemLoggerFn {
        let code_servers = Arc::clone(&self.code_servers);
        let dir = Arc::clone(&self.dir);
        let logger_atom = self.atoms.intern("logger");
        Arc::new(move || {
            let configured = code_servers
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .system_logger
                .load(std::sync::atomic::Ordering::Acquire);
            match dreamvm_core_word::RawWord(configured) {
                _ if configured == 0 => dir.whereis_name(logger_atom),
                w if w.as_pid().is_some() => Some(w),
                w => w.as_atom().and_then(|name| dir.whereis_name(name)),
            }
        })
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

impl BoundDist {
    /// Starts the accept loop. Must run inside the Tokio runtime.
    pub(crate) fn accept(self) -> Result<StartedDist, DistStartError> {
        let runtime = CoreDistributionRuntime::start_arc(Arc::clone(&self.node), self.epmd_lease)
            .map_err(|e| {
            DistStartError::Config(DaemonError::load(format!(
                "dist runtime startup failed: {e}"
            )))
        })?;
        Ok(StartedDist {
            node: self.node,
            runtime,
        })
    }

    /// The operator note printed once the node is bound.
    pub(crate) fn listening_note(&self, config: &VmConfig) -> String {
        let name = self.node.local_name();
        let bound = self.bound;
        if let Some(fixed_port) = config.dist.erl_dist_port {
            return format!(
                "dreamvm daemon: {name} listening on dist port {bound} \
                 (ERL_DIST_PORT={fixed_port}; EPMD bypassed -- peers connect directly)"
            );
        }
        let epmd_kind = if self
            .epmd_lease
            .as_ref()
            .is_some_and(|lease| lease.ownership() == EpmdOwnership::Embedded)
        {
            "embedded EPMD"
        } else {
            "external EPMD"
        };
        format!(
            "dreamvm daemon: {name} listening on dist port {bound}, \
             registered with {epmd_kind} at {}",
            self.epmd_addr
        )
    }
}
