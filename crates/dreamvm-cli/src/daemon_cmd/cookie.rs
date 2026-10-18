//! Cookies, the banner, EPMD and static or remote-shell distribution start.

use super::*;

/// Build a [`DistTlsConfig`] from B2's parsed [`DistTlsParams`].
///
/// This is the C5 seam: B2 carries the cert/key/CA PEM paths + verify posture
/// forward as plain data (it does not depend on `dreamvm-distribution`), and
/// the daemon -- an L9 consumer that legitimately depends on both -- constructs
/// the transport config here and threads it into `DreamNode::with_tls`.
pub(super) fn build_tls_config(params: &DistTlsParams) -> DistTlsConfig {
    match params.verify {
        DistTlsVerify::MutualAuth => {
            DistTlsConfig::mutual_auth(&params.cert, &params.key, &params.ca)
        }
        DistTlsVerify::ServerAuth => {
            DistTlsConfig::server_auth(&params.cert, &params.key, &params.ca)
        }
    }
}

/// Resolve the cookie when `~/.erlang.cookie` is missing, according to the
/// configured [`CookieMode`].
///
/// Called only from the `NotFound` arm of the cookie-read match in
/// [`run_node`]; the happy path (cookie present or explicit) is handled
/// inline.
pub(super) fn resolve_missing_cookie(mode: CookieMode) -> Result<String, DaemonError> {
    match mode {
        CookieMode::AutoMint => {
            let c = erly_cookie::ensure_default().map_err(|e| {
                DaemonError::usage(format!("cannot read or create ~/.erlang.cookie: {e}"))
            })?;
            daemon_note!("dreamvm daemon: minted new ~/.erlang.cookie");
            Ok(c.as_atom().as_str().to_owned())
        }
        CookieMode::WarnIfMissing => {
            tracing::warn!(
                "no ~/.erlang.cookie found; using the empty authentication cookie. \
                 Only peers with the same cookie can authenticate \
                 (set [security] cookie_mode = \"auto_mint\" or supply --cookie to suppress this)"
            );
            Ok(String::new())
        }
        CookieMode::FailIfMissing => {
            tracing::error!(
                "no ~/.erlang.cookie found and cookie_mode = \"fail_if_missing\"; \
                 refusing to start -- create ~/.erlang.cookie or set \
                 [security] cookie_mode = \"auto_mint\""
            );
            Err(DaemonError::usage(
                "no ~/.erlang.cookie found and cookie_mode = \"fail_if_missing\"; \
                 refusing to start",
            ))
        }
    }
}

/// Handle the case where `~/.erlang.cookie` exists but has wrong Unix
/// permissions (`mode & 0o077 != 0`), according to the configured
/// [`CookieMode`].
///
/// OTP `auth.erl::ensure_default/0` refuses to start when the mode is not
/// `0600`/`0400` (group/other bits set). DREAM mirrors that for
/// `fail_if_missing`; for `auto_mint` and `warn_if_missing` it logs a
/// warning and continues with the cookie value read ignoring permissions.
///
/// On Windows this is never called (Unix-only mode bits).
///
/// Called from the `BadPermissions` arm of the cookie-read match in
/// [`run_node`].
pub(super) fn resolve_bad_perm_cookie(
    mode: u32,
    cookie_mode: CookieMode,
) -> Result<String, DaemonError> {
    // On non-Unix platforms mode bits have no meaning; skip the permission
    // check entirely and read the cookie through the ignore-perms path.
    // The `mode` and `cookie_mode` parameters are unused on this branch.
    #[cfg(not(unix))]
    {
        let _ = mode;
        let _ = cookie_mode;
        return erly_cookie::read_default_ignore_perms()
            .map(|c| c.as_atom().as_str().to_owned())
            .map_err(|e| DaemonError::usage(format!("cannot read ~/.erlang.cookie: {e}")));
    }

    #[cfg(unix)]
    match cookie_mode {
        CookieMode::AutoMint | CookieMode::WarnIfMissing => {
            tracing::warn!(
                cookie_file_mode = format!("{mode:#o}"),
                "~/.erlang.cookie has wrong access permissions (OTP requires mode & 0o077 == 0); \
                 proceeding anyway -- fix with: chmod 0600 ~/.erlang.cookie"
            );
            erly_cookie::read_default_ignore_perms()
                .map(|c| c.as_atom().as_str().to_owned())
                .map_err(|e| {
                    DaemonError::usage(format!(
                        "cannot read ~/.erlang.cookie (ignoring permissions): {e}"
                    ))
                })
        }
        CookieMode::FailIfMissing => {
            tracing::error!(
                cookie_file_mode = format!("{mode:#o}"),
                "~/.erlang.cookie has wrong access permissions and cookie_mode = \
                 \"fail_if_missing\"; refusing to start -- fix with: chmod 0600 \
                 ~/.erlang.cookie"
            );
            Err(DaemonError::usage(format!(
                "~/.erlang.cookie has wrong access permissions (mode {mode:#o}); \
                 refusing to start (cookie_mode = \"fail_if_missing\") -- \
                 fix with: chmod 0600 ~/.erlang.cookie"
            )))
        }
    }
}

/// Print the startup banner: node name, version, OTP-compat line.
///
/// Shell mode demotes both lines to tracing: the one DREAM-identifying
/// banner the user sees before the `Eshell V...` line is the shell slogan,
/// `erlang:system_info(system_version)` ("DREAM x.y.z -- BEAM-compatible VM
/// (OTP-x.y.z compatible)"), printed by OTP's `user_drv:init_shell/2` --
/// the exact machinery `erl` uses for its own `Erlang/OTP ...` banner.
/// See `crates/dreamvm-interp/src/dispatch/runtime_system_info.rs`.
pub(super) fn print_banner(config: &VmConfig) {
    let node = config.node.as_deref().unwrap_or("nonode@nohost");
    let tls = if config.dist.tls.is_some() {
        " +tls"
    } else {
        ""
    };
    daemon_note!("DREAM {} -- node {node}{tls}", env!("CARGO_PKG_VERSION"));
    daemon_note!("BEAM-compatible VM (OTP-compat dist; -proto_dist inet_tls when [dist] TLS set)");
}

/// Decide whether to embed EPMD and, if so, bind + serve the in-process erly
/// EPMD daemon at the configured address.
///
/// The returned lease records whether DREAM started the daemon or borrowed an
/// external one. It must remain alive until the distributed node has stopped.
///
/// Mode semantics (`[dist] epmd_mode` / `DREAM_EPMD_MODE` / `--epmd-mode`):
///
/// * [`EpmdMode::External`] -- never embed; the caller registers against the
///   external daemon at `epmd_addr` (the historical pre-embed behaviour).
/// * [`EpmdMode::Embedded`] -- always bind the in-process daemon; a bind
///   failure (e.g. the port is already taken by a real `epmd`) is a hard
///   startup error.
/// * [`EpmdMode::Auto`] (the default) -- mirror OTP `erl`'s
///   first-node-starts-epmd behaviour: if an external EPMD already answers a
///   TCP connect at `epmd_addr`, use it; otherwise bind the in-process
///   daemon. A bind race (someone grabbed the port between the probe and the
///   bind) falls back to the external daemon rather than failing.
///
/// This is only called in standard (non-bypass) mode; the `ERL_DIST_PORT`
/// bypass path skips EPMD entirely and never reaches here.
pub(super) async fn acquire_epmd(
    mode: EpmdMode,
    epmd_addr: SocketAddr,
) -> Result<EpmdLease, DaemonError> {
    let strategy = match mode {
        EpmdMode::Auto => EpmdStrategy::Auto,
        EpmdMode::Embedded => EpmdStrategy::Embedded,
        EpmdMode::External => EpmdStrategy::External,
    };
    EpmdLease::start(strategy, epmd_addr)
        .await
        .map_err(|error| DaemonError::load(format!("EPMD startup failed: {error}")))
}

/// Run the command selected by `erl -epmd COMMAND` at the erlexec boundary.
///
/// POSIX `system(3)` invokes `/bin/sh -c` and treats only failure to create or
/// wait for the shell as a launcher error. The command's own non-zero status is
/// ignored; node registration then reports the useful failure if no EPMD came
/// up. Keep that distinction so scripts which daemonize and return unusual
/// statuses behave as they do under OTP.
#[cfg(unix)]
pub(super) fn start_custom_epmd(command: &str) -> Result<(), DaemonError> {
    std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .status()
        .map(|_| ())
        .map_err(|error| {
            DaemonError::load(format!(
                "could not run custom EPMD command {command:?}: {error}"
            ))
        })
}

/// Resolve the cookie used by one statically named configured node.
///
/// Configured transports bind before OTP boot and remain the same runtime
/// through boot-time file/user connections and the ordinary serving loop.
pub(super) fn resolve_configured_cookie(config: &VmConfig) -> Result<String, DaemonError> {
    let cookie = match config.cookie.clone() {
        Some(explicit) => explicit,
        None => match erly_cookie::read_default() {
            Ok(cookie) => {
                daemon_note!("dreamvm daemon: using cookie from ~/.erlang.cookie");
                cookie.as_atom().as_str().to_owned()
            }
            Err(erly_cookie::CookieError::NotFound) => {
                resolve_missing_cookie(config.security.cookie_mode)?
            }
            Err(erly_cookie::CookieError::BadPermissions { mode }) => {
                resolve_bad_perm_cookie(mode, config.security.cookie_mode)?
            }
            Err(error) => {
                return Err(DaemonError::usage(format!(
                    "cannot read ~/.erlang.cookie: {error}"
                )));
            }
        },
    };
    Ok(cookie)
}

/// Publish the resolved EPMD port through `init:get_argument(epmd_port)`.
pub(super) fn seed_epmd_port_init_arg(scheduler: &mut Scheduler, epmd_addr: SocketAddr) {
    if epmd_addr.port() == 4369 {
        return;
    }
    let current = Arc::clone(&*scheduler.init_args());
    let mut flags = current.flags.clone();
    let mut ordered = current.ordered_flags.clone();
    let port = epmd_addr.port().to_string();
    flags
        .entry("epmd_port".to_owned())
        .or_default()
        .push(vec![port.clone()]);
    ordered.push(("epmd_port".to_owned(), vec![port]));
    let mut updated = current.as_ref().clone();
    updated.flags = flags;
    updated.ordered_flags = ordered;
    scheduler.set_init_args(updated);
}

/// Install the VM-local pg host on its original scheduler and substrate wiring.
pub(super) fn install_selected_pg_runtime(
    scheduler: &Scheduler,
    node: &mut DreamNode,
) -> Result<(), DaemonError> {
    let (handle, events) = dreamvm_host_runtime::PgHostHandle::spawn_in_domain(
        scheduler.vm_identity_domain().clone(),
        erly_symbols::Atom::known("pg"),
        dreamvm_host_runtime::PgSchedulerWiring::from_scheduler(scheduler),
        tokio::runtime::Handle::current(),
    )
    .map_err(|error| DaemonError::load(format!("cannot start selected pg host: {error}")))?;
    node.attach_pg_host(handle.clone())
        .map_err(|error| DaemonError::load(format!("cannot attach selected pg host: {error}")))?;
    let service = Arc::new(dreamvm_bif_pg::SelectedPgService::new(handle, events));
    dreamvm_bif_pg::install_selected_pg_service(
        scheduler.vm_registries().services.as_ref(),
        service,
    )
    .map_err(|_| DaemonError::load("selected pg host was installed more than once"))
}

/// The original configured transport and its not-yet-consumed listen operation.
/// Scripted boot publishes it when the registered kernel child requests startup.
pub(super) struct BootDistribution {
    runtime: DistributionRuntime,
    pending_listen: Option<StaticDistributionListen>,
}

struct StaticDistributionListen {
    address: SocketAddr,
    epmd_address: SocketAddr,
    epmd_bypassed: bool,
    longnames: bool,
}

impl BootDistribution {
    pub(super) fn running(runtime: DistributionRuntime) -> Self {
        Self {
            runtime,
            pending_listen: None,
        }
    }

    pub(super) fn node(&self) -> &DreamNode {
        self.runtime.node()
    }

    pub(super) async fn publish(&mut self, scheduler: &mut Scheduler) -> Result<(), DaemonError> {
        let Some(listen) = self.pending_listen.take() else {
            return Ok(());
        };
        let node = self.runtime.node_mut();
        let listen_result = if node.uses_custom_epmd_module() && !listen.epmd_bypassed {
            pump_scheduler_until_tracked(scheduler, &mut None, node.listen(listen.address))
                .await
                .map_err(|code| {
                    DaemonError::load(format!(
                        "scheduler stopped (exit code {code}) while dist listen was pending"
                    ))
                })?
        } else {
            node.listen(listen.address).await
        };
        let bound = listen_result
            .map_err(|error| DaemonError::load(format!("dist listen failed: {error}")))?;
        let node_name = node.local_name().as_str().to_owned();
        let vm_regs = scheduler.vm_registries();
        dreamvm_bif_erlang::lifecycle::seed_node_alive(&vm_regs, true);
        dreamvm_bif_erlang::lifecycle::seed_live_node(&vm_regs, &node_name);
        dreamvm_bif_erlang::lifecycle::seed_node_name_domain(&vm_regs, Some(listen.longnames));
        dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, node.node_creation());

        // The pg host inherits the finalized name and EPMD-assigned creation.
        // OTP kernel starts net_sup before the safe supervisor's pg child.
        install_selected_pg_runtime(scheduler, node)?;

        if listen.epmd_bypassed {
            let port = listen.address.port();
            daemon_note!(
                "dreamvm daemon: {node_name} listening on dist port {bound} \
                 (ERL_DIST_PORT={port}; EPMD bypassed -- peers connect directly)"
            );
        } else {
            let epmd_kind = if self.runtime.epmd_ownership() == Some(EpmdOwnership::Embedded) {
                "embedded EPMD"
            } else {
                "external EPMD"
            };
            let epmd_addr = listen.epmd_address;
            daemon_note!(
                "dreamvm daemon: {node_name} listening on dist port {bound}, \
                 registered with {epmd_kind} at {epmd_addr}"
            );
        }
        Ok(())
    }

    pub(super) async fn progress(&mut self, scheduler: &mut Scheduler) -> Result<(), DaemonError> {
        if self.pending_listen.is_some() {
            // The original native child registers before submitting its startup
            // claim. Publishing earlier lets EPMD discovery spend a peer's
            // setup deadline while boot cannot yet service that connection.
            let registered = matches!(
                scheduler
                    .process_services()
                    .whereis_name(&dreamvm_term::AtomIndex::pack(
                        erly_symbols::Atom::known("net_kernel"),
                        0,
                        0,
                    )),
                Some(dreamvm_process::RegName::Pid(_))
            );
            if !registered {
                return Ok(());
            }
            let mut requests = dreamvm_bif_erlang::lifecycle::drain_net_kernel_start_requests(
                &scheduler.net_kernel_start_queue(),
            )
            .into_iter();
            let Some(request) = self
                .runtime
                .prepare_configured_net_kernel_start(scheduler, &mut requests)
            else {
                return Ok(());
            };
            let requests = std::iter::once(request).chain(requests);
            if let Err(error) = self.publish(scheduler).await {
                // These original waits have left the queue. Refuse them here;
                // the boot hook closes admission for any later requests.
                for request in requests {
                    let _ =
                        request
                            .reply
                            .send(Err(dreamvm_bif_erlang::NetKernelStartError::Failure(
                                "nodistribution".to_owned(),
                            )));
                }
                return Err(error);
            }
            self.runtime
                .service_configured_net_kernel_requests(scheduler, requests)
                .await;
        }
        serve_master_distribution_boot_step(&mut self.runtime, scheduler).await;
        Ok(())
    }

    pub(super) fn into_runtime(self) -> DistributionRuntime {
        assert!(
            self.pending_listen.is_none(),
            "configured listener was not published"
        );
        self.runtime
    }
}

pub(super) async fn prepare_static_configured_distribution(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    config: &VmConfig,
    node_name: &str,
) -> Result<BootDistribution, DaemonError> {
    let cookie = resolve_configured_cookie(config)?;
    let vm_regs = scheduler.vm_registries();
    dreamvm_bif_erlang::lifecycle::seed_default_cookie(&vm_regs, &cookie)
        .map_err(|error| DaemonError::load(error.to_string()))?;
    let configured_epmd_addr = config
        .dist
        .epmd
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4369)));
    let epmd = if config.dist.erl_dist_port.is_some() {
        None
    } else {
        Some(acquire_epmd(config.dist.epmd_mode, configured_epmd_addr).await?)
    };
    let epmd_addr = epmd
        .as_ref()
        .map(EpmdLease::address)
        .unwrap_or(configured_epmd_addr);
    seed_epmd_port_init_arg(scheduler, epmd_addr);

    let allocation_context = vm_regs
        .memory_accounting
        .context(dreamvm_alloc::AllocationCategory::Other);
    let mut node = {
        let _scope = allocation_context.enter();
        DreamNode::with_epmd_in_domain(
            NodeName::parse(node_name).map_err(|error| {
                DaemonError::usage(format!("invalid node configuration: {error}"))
            })?,
            &cookie,
            scheduler.arc_atom_table(),
            epmd_addr,
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .map_err(|error| DaemonError::usage(format!("invalid node configuration: {error}")))?
        .with_allocation_context(allocation_context.clone())
        .with_io_accounting(scheduler.io_accounting())
        .with_visibility(true)
        .with_erl_dist_port(config.dist.erl_dist_port)
        .with_epmd_module(Some(config.dist.effective_epmd_module()))
        .with_native_callback_handle(scheduler.native_callback_handle())
        .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit())
        // Outgoing handshakes read the VM cookie store at dial time, so
        // `erlang:set_cookie/{1,2}` reaches the wire (OTP's `auth:get_cookie(Node)`
        // per handshake) instead of being pinned to the boot cookie.
        .with_cookie_resolver(Arc::new(
            dreamvm_node::VmCookieResolver::new(Arc::clone(&vm_regs)).with_auth_queries(
                scheduler.native_callback_handle(),
                scheduler.process_services().clone(),
            ),
        ))
    };
    if let Some(tls_params) = &config.dist.tls {
        node = allocation_context.with_scope(|| node.with_tls(build_tls_config(tls_params)));
    }

    // A real kernel boot seats net_kernel through its original net_sup child.
    // Keep the existing root query host only for the bare launch path.
    if args.boot.is_none()
        && config.boot.start_apps.is_empty()
        && args.start.is_empty()
        && !args.shell
    {
        install_native_net_kernel_host(scheduler, node_name, config.node_name_mode.is_long());
    }

    let port = config
        .dist
        .erl_dist_port
        .or(args.listen_port)
        .or(config.dist.port_range.map(|(low, _)| low))
        .unwrap_or(0);
    Ok(BootDistribution {
        runtime: DistributionRuntime::new(node, epmd),
        pending_listen: Some(StaticDistributionListen {
            address: SocketAddr::from(([0, 0, 0, 0], port)),
            epmd_address: epmd_addr,
            epmd_bypassed: config.dist.erl_dist_port.is_some(),
            longnames: config.node_name_mode.is_long(),
        }),
    })
}

pub(super) async fn start_static_configured_distribution(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    config: &VmConfig,
    node_name: &str,
) -> Result<DistributionRuntime, DaemonError> {
    let mut distribution =
        prepare_static_configured_distribution(scheduler, args, config, node_name).await?;
    distribution.publish(scheduler).await?;
    Ok(distribution.into_runtime())
}

pub(super) async fn start_dynamic_remsh_distribution(
    scheduler: &mut Scheduler,
    config: &VmConfig,
    host: &str,
    target: &str,
) -> Result<(DistributionRuntime, String), DaemonError> {
    let cookie = resolve_configured_cookie(config)?;
    let configured_epmd_addr = config
        .dist
        .epmd
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4369)));
    seed_epmd_port_init_arg(scheduler, configured_epmd_addr);
    let allocation_context = scheduler
        .vm_registries()
        .memory_accounting
        .context(dreamvm_alloc::AllocationCategory::Other);
    let mut node = {
        let _scope = allocation_context.enter();
        DreamNode::dynamic_with_epmd_in_domain(
            host,
            &cookie,
            scheduler.arc_atom_table(),
            configured_epmd_addr,
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .map_err(|error| {
            DaemonError::usage(format!("invalid dynamic node configuration: {error}"))
        })?
        .with_allocation_context(allocation_context.clone())
        .with_io_accounting(scheduler.io_accounting())
        .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit())
    };
    if let Some(tls_params) = &config.dist.tls {
        node = allocation_context.with_scope(|| node.with_tls(build_tls_config(tls_params)));
    }
    let target_name = NodeName::parse(target).map_err(|error| {
        DaemonError::usage(format!("invalid remote-shell target {target:?}: {error}"))
    })?;
    node.connect(&target_name).await.map_err(|error| {
        DaemonError::load(format!(
            "remote-shell connection to {target} failed: {error}"
        ))
    })?;
    let canonical_name = node.local_name().clone();
    let creation = node.node_creation();
    let node_name = canonical_name.as_str().to_owned();
    let vm_regs = scheduler.vm_registries();
    dreamvm_bif_erlang::lifecycle::seed_default_cookie(&vm_regs, &cookie)
        .map_err(|error| DaemonError::load(error.to_string()))?;
    dreamvm_bif_erlang::lifecycle::seed_node_alive(&vm_regs, true);
    dreamvm_bif_erlang::lifecycle::seed_live_node(&vm_regs, &node_name);
    dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, creation);
    // A peer-named remote-shell client takes its name domain from the target,
    // not from its own flags. Keep the init-flag fallback rather than seeding
    // an unmeasured long-name answer here.
    install_native_net_kernel_host(scheduler, &node_name, false);

    install_selected_pg_runtime(scheduler, &mut node)?;
    scheduler
        .set_dynamic_node_name_key(true)
        .map_err(|error| DaemonError::load(format!("dynamic node mode setup failed: {error}")))?;
    daemon_note!(
        "dreamvm daemon: remote shell connected to {target} as hidden dynamic node {node_name}"
    );
    Ok((DistributionRuntime::new(node, None), node_name))
}
