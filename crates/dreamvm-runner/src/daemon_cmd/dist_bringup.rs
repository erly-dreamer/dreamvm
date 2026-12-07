//! Native distribution bring-up shared by a `-sname`/`-name` boot and a later
//! `net_kernel:start/1,2`.
//!
//! Both a `-sname`/`-name` boot and `net_kernel:start/1,2` only prepare the node
//! and its EPMD ([`DistBringup::prepare`]); `net_kernel`'s own listen sequence
//! binds it and registers it through the `epmd_module`, so as in OTP no peer
//! reaches the node before `net_kernel` exists. A boot whose kernel starts no
//! `net_sup` runs the same sequence from the bare `dreamvm_net_kernel`.
//! Outbound-only nodes (`dist_listen false`) skip both steps: they start
//! through [`DistBringup::start_outbound`] with no listener and no EPMD
//! registration, dialing peers only.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

#[cfg(feature = "tls")]
use dreamvm_cluster::core_node::NodeTlsConfig;
use dreamvm_cluster::core_node::{CoreDistributionRuntime, CoreDreamNode};
use dreamvm_cluster::{
    EpmdLease, NodeBringup, NodeStartError, NodeStartOptions, PreparedNode, StartedNode,
};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_exec::CodeServerView;
use dreamvm_core_heap::etf_wire::SharedLocalFunResolver;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
#[cfg(feature = "tls")]
use dreamvm_host_runtime::config::DistTlsVerify;
use dreamvm_host_runtime::config::{NodeNameMode, VmConfig};
use erly_symbols::NodeName;

use super::cookie::CookieHome;
use super::{
    DaemonError, acquire_epmd, host_part_for_bare_name, notes_quiet, resolve_configured_cookie,
};

/// The configuration a node is started from, captured once per VM.
pub(crate) struct DistBringup {
    pub(super) config: VmConfig,
    pub(super) cookie_home: CookieHome,
    pub(super) listen_port: Option<u16>,
    pub(super) peer_cookies: Vec<(String, String)>,
    pub(super) atoms: Arc<AtomTable>,
    pub(super) nodes: Arc<NodeIdentityTable>,
    pub(super) dir: Arc<PidSlotDirectory>,
    pub(super) code_server: CodeServerView,
}

impl DistBringup {
    /// Qualifies a `net_kernel:start` name the way `net_kernel:create_name/3` does
    /// (`lib/kernel/src/net_kernel.erl:2404`): the part from the first `@` is the
    /// host, or is derived when it is only that `@`, and the part before it is
    /// the head.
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
        let (head, host) = name.split_at(name.find('@').unwrap_or(name.len()));
        let host = if host.len() > 1 {
            // `create_hostpart/2`: a short name cannot carry a dotted host, and
            // `validate_hostname/1` takes the Latin-1 graphic characters.
            if !longnames && host.contains('.') {
                return Err("Can't set short node name!\nPlease check your configuration\n");
            }
            if !host[1..].chars().all(|c| ('!'..='\u{ff}').contains(&c)) {
                return Err(INVALID);
            }
            host.to_owned()
        } else {
            match host_part_for_bare_name(mode) {
                Ok(host) => format!("@{host}"),
                Err(dreamvm_host_runtime::config::BareNameHostError::Short) => {
                    return Err("Can't set short node name!\nPlease check your configuration\n");
                }
                Err(dreamvm_host_runtime::config::BareNameHostError::Long) => {
                    return Err("Can't set long node name!\nPlease check your configuration\n");
                }
            }
        };
        // `valid_name_head/1`.
        if head.is_empty()
            || !head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(INVALID);
        }
        let qualified = format!("{head}{host}");
        NodeName::parse(&qualified).map_err(|_| INVALID)?;
        Ok(qualified)
    }

    /// The configured EPMD registrar address, or loopback:4369 as in OTP.
    fn epmd_addr(&self) -> SocketAddr {
        self.config
            .dist
            .epmd
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4369)))
    }

    /// Starts a node that only dials out (`dist_listen false`): no listener and no
    /// EPMD registration. A node named `undefined@Host` takes its name from the
    /// first peer it connects to.
    fn start_outbound(&self, opts: &NodeStartOptions) -> Result<StartedNode, DaemonError> {
        let mut node = self.configure(opts, self.epmd_addr())?;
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
    pub(super) async fn prepare(
        &self,
        opts: &NodeStartOptions,
    ) -> Result<PreparedNode, DaemonError> {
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
    ) -> Result<(Option<EpmdLease>, SocketAddr), DaemonError> {
        let config = &self.config;
        let configured_epmd_addr = self.epmd_addr();
        let epmd_lease = if !needed || config.dist.erl_dist_port.is_some() {
            None
        } else {
            Some(acquire_epmd(config.dist.epmd_mode, configured_epmd_addr).await?)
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
    ) -> Result<CoreDreamNode, DaemonError> {
        let config = &self.config;
        let invalid = |e: &dyn std::fmt::Display| {
            DaemonError::usage(format!("invalid node configuration: {e}"))
        };
        let (local_name, cookie) =
            name_and_cookie(config, &self.cookie_home, &opts.qualified_name)?;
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
        #[cfg(not(feature = "tls"))]
        if config.dist.tls.is_some() {
            return Err(invalid(
                &"distribution over TLS needs DREAM's `tls` Cargo feature",
            ));
        }
        #[cfg(feature = "tls")]
        if let Some(tls_params) = &config.dist.tls {
            let core_tls = match tls_params.verify {
                DistTlsVerify::MutualAuth => {
                    NodeTlsConfig::mutual_auth(&tls_params.cert, &tls_params.key, &tls_params.ca)
                }
                DistTlsVerify::ServerAuth => {
                    NodeTlsConfig::server_auth(&tls_params.cert, &tls_params.key, &tls_params.ca)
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
        node.set_literal_resolver(dreamvm_host_runtime::distribution::literal_resolver(
            self.code_server.clone(),
        ));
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
}

/// The local node name and the cookie it authenticates with. The name comes
/// first: resolving the cookie can create the cookie file, which a node that
/// cannot start must not leave behind.
fn name_and_cookie(
    config: &VmConfig,
    home: &CookieHome,
    qualified_name: &str,
) -> Result<(NodeName, String), DaemonError> {
    let name = NodeName::parse(qualified_name)
        .map_err(|e| DaemonError::usage(format!("invalid node configuration: {e}")))?;
    let cookie = resolve_configured_cookie(config, home)?;
    Ok((name, cookie))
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
                .map_err(|error| NodeStartError(error.to_string()))
        })
    }

    fn prepare(
        &self,
        options: NodeStartOptions,
    ) -> Pin<Box<dyn Future<Output = Result<PreparedNode, NodeStartError>> + Send + '_>> {
        Box::pin(async move {
            self.prepare(&options)
                .await
                .map_err(|error| NodeStartError(error.to_string()))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn qualify(name: &str, longnames: bool) -> Result<String, &'static str> {
        DistBringup::qualify(name, longnames)
    }

    const INVALID: &str = "Invalid node name!\nPlease check your configuration\n";

    /// `create_name/3` takes everything from the first `@` as the host, and
    /// answers `Can't set short node name!` for a dotted host under `-sname`.
    #[test]
    fn explicit_hosts_are_checked_like_create_name() {
        assert_eq!(qualify("n@host", false).as_deref(), Ok("n@host"));
        assert_eq!(qualify("n@host", true).as_deref(), Ok("n@host"));
        assert_eq!(qualify("n@a.example", true).as_deref(), Ok("n@a.example"));
        assert_eq!(
            qualify("n@a.example", false),
            Err("Can't set short node name!\nPlease check your configuration\n")
        );
        // `[!-\u{ff}]` only: no space, no control, nothing above U+00FF.
        assert_eq!(qualify("n@a b", true), Err(INVALID));
        assert_eq!(qualify("n@a\u{1}b", true), Err(INVALID));
        assert_eq!(qualify("n@a\u{100}b", true), Err(INVALID));
        assert_eq!(qualify("n@a\u{e9}b", true).as_deref(), Ok("n@a\u{e9}b"));
    }

    /// `valid_name_head/1`: ASCII letters, digits, `_` and `-`, and not empty.
    #[test]
    fn the_node_head_is_checked_like_valid_name_head() {
        assert_eq!(qualify("a-B_9@host", false).as_deref(), Ok("a-B_9@host"));
        for head in ["", "a b", "a.b", "a:b", "caf\u{e9}", "a/b"] {
            assert_eq!(
                qualify(&format!("{head}@host"), false),
                Err(INVALID),
                "{head:?}"
            );
        }
        // The first `@` ends the head, so a second one belongs to the host.
        assert_eq!(qualify("a@b@c", false), Err(INVALID));
    }

    /// `foo@` has no host part, so the host is derived as for a bare `foo`
    /// (`create_hostpart/2` matches `[$@, _ | _]`, which `"@"` does not).
    #[test]
    fn an_empty_host_is_derived_like_a_bare_name() {
        assert_eq!(qualify("foo@", false), qualify("foo", false));
        assert_eq!(qualify("foo@", true), qualify("foo", true));
        assert_eq!(qualify("@", false), qualify("", false));
    }

    fn named_boot(name: &str) -> VmConfig {
        VmConfig {
            node: Some(name.to_owned()),
            ..VmConfig::default()
        }
    }

    /// The named-boot entry applies the guest's own name grammar, and derives
    /// a missing host for `foo@` as it does for a bare `foo`.
    #[test]
    fn a_named_boot_validates_and_qualifies_its_name() {
        use super::super::core_daemon::qualify_boot_node;

        let qualified = |name: &str| qualify_boot_node(named_boot(name)).map(|c| c.node);
        for refused in ["bad.name@host", "a b@host", "@host", "n@a b"] {
            let error = qualified(refused).unwrap_err();
            assert!(
                error.to_string().contains("Invalid node name!"),
                "{refused:?}: {error}"
            );
        }
        assert_eq!(qualified("n@host").unwrap().as_deref(), Some("n@host"));
        match (qualified("foo@"), qualified("foo")) {
            (Ok(trailing), Ok(bare)) => {
                assert_eq!(trailing, bare);
                assert!(trailing.is_some_and(|name| name.len() > "foo@".len()));
            }
            (Err(trailing), Err(bare)) => assert_eq!(trailing.to_string(), bare.to_string()),
            (trailing, bare) => panic!("`foo@` and `foo` differ: {trailing:?} vs {bare:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_invalid_node_name_creates_no_cookie_file() {
        use super::super::core_daemon::qualify_boot_node;
        use super::super::guest_args::{GuestArgs, guest_flag};
        use dreamvm_host_runtime::config::CookieMode;

        let home = tempfile::tempdir().unwrap();
        let guest = GuestArgs {
            flags: vec![guest_flag("-home", [home.path()])],
            ..GuestArgs::default()
        };
        let cookie_home = CookieHome::of_guest(
            &guest,
            &dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
        );
        let mut config = VmConfig::default();
        config.security.cookie_mode = CookieMode::AutoMint;

        // The wire name parser accepts this; the guest's local-name grammar
        // does not, and the named boot refuses it before any cookie lookup.
        let mut refused = config.clone();
        refused.node = Some("bad.name@host".to_owned());
        assert!(qualify_boot_node(refused).is_err());
        assert!(!home.path().join(".erlang.cookie").exists());

        let refused = name_and_cookie(&config, &cookie_home, "not a node name").unwrap_err();
        assert!(
            refused.to_string().contains("invalid node configuration"),
            "{refused}"
        );
        assert!(!home.path().join(".erlang.cookie").exists());

        name_and_cookie(&config, &cookie_home, "n@host").unwrap();
        assert!(home.path().join(".erlang.cookie").exists());
    }
}
