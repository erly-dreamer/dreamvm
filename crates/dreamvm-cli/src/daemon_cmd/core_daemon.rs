//! `CoreVm` sole-authority daemon and `erl` runtime driver.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use dreamvm::{CoreBootAction, CoreExecOutcome, CoreVm};
use dreamvm_config::{BootMode, DistTlsVerify, VmConfig};
use dreamvm_core_code::{
    ApplyEntry, BootInstruction, BootScript, CodePath, CodePathSources, EMBEDDED_OTP_ROOT,
    EmbeddedArchive, KernelProcessEntry, RuntimeBundle, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf, parse_boot_script, vm_args_code_dirs,
};
use dreamvm_node::EpmdOwnership;
use dreamvm_node::core_node::{CoreDistributionRuntime, CoreDreamNode, CoreTlsConfig};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName};

use super::*;
use crate::core_engine::{
    CoreEngineMode, CoreVmLimits, build_core_vm_configured, install_core_vm_subsystems,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn run_node_on_core_vm(
    runtime: tokio::runtime::Runtime,
    args: DaemonArgs,
    launch_state: DaemonLaunchState,
    config: VmConfig,
    release_layout: Option<crate::release_layout::ReleaseLayout>,
    bundle: RuntimeBundle,
    mode: CoreEngineMode,
) -> Result<u8, DaemonError> {
    let run_thread = std::thread::Builder::new()
        .name("dreamvm-core-main".into())
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            dreamvm_alloc::use_thread_caches();
            let result = run_core_node_inner(
                &runtime,
                args,
                launch_state,
                config,
                release_layout,
                bundle,
                mode,
            );
            if result.is_err() {
                std::mem::forget(runtime);
            } else {
                drop(runtime);
            }
            result
        })
        .map_err(|e| DaemonError::load(format!("failed to spawn scheduler thread: {e}")))?;

    match run_thread.join() {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn run_core_node_inner(
    runtime: &tokio::runtime::Runtime,
    args: DaemonArgs,
    mut launch_state: DaemonLaunchState,
    config: VmConfig,
    release_layout: Option<crate::release_layout::ReleaseLayout>,
    bundle: RuntimeBundle,
    mode: CoreEngineMode,
) -> Result<u8, DaemonError> {
    let effective_vm_args: Option<&Path> = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.as_ref().map(|l| l.vm_args.as_path()));

    if let Some(name) = config.node.as_deref()
        && dreamvm_config::node_name_contradicts_domain(name, config.node_name_mode)
    {
        return Err(DaemonError::exception(format!(
            "Can't set short node name!\nPlease check your configuration\n\
             (the host part of {name} contains a dot, which only the long name \
             domain accepts; use -name instead of -sname)"
        )));
    }

    let config = if let Some(ref name) = config.node
        && !name.contains('@')
    {
        let host = match host_part_for_bare_name(config.node_name_mode) {
            Ok(host) => host,
            Err(refusal) => {
                let word = refusal.otp_name_domain_word();
                return Err(DaemonError::exception(format!(
                    "Can't set {word} node name!\nPlease check your configuration\n\
                     (no resolver domain for {name}; a long node name needs one, and \
                     this host's resolver has none. Set `domain` in resolv.conf, give \
                     the host an FQDN, or pass an explicit {name}@host.)"
                )));
            }
        };
        let qualified = format!("{name}@{host}");
        daemon_note!("dreamvm daemon: qualified node name {name} -> {qualified}");
        VmConfig {
            node: Some(qualified),
            ..config
        }
    } else {
        config
    };

    let environment = build_beam_environment(args.beam_env, &args.beam_env_set)?;
    let _self_tool_commands =
        expose_self_tool_commands(&environment, args.beam_env).map_err(DaemonError::load)?;

    let mut env_tuples = match launch_state.prepared_env.take() {
        Some(env) => env,
        None => collect_daemon_env_tuples(
            &args,
            release_layout.as_ref(),
            launch_state.loaded_sys_config.as_deref(),
        )?,
    };
    env_tuples.push((
        "kernel".to_owned(),
        EtfTerm::Atom(Atom::from_utf8(b"logger_level").expect("static atom")),
        EtfTerm::Atom(
            Atom::from_utf8(config.logging.level.as_bytes())
                .expect("validated log level is a static-sized atom"),
        ),
    ));

    let (code_path, otp_root_str) = build_core_daemon_code_path(
        &args,
        &config,
        effective_vm_args,
        release_layout.is_some(),
        &bundle,
        &env_tuples,
    )?;

    let (mut scheduler_total, mut scheduler_online) = {
        let counts = resolve_scheduler_counts_with_percentages(
            config.scheduler.scheduler_count,
            config.scheduler.scheduler_online_count,
            config.scheduler.scheduler_percentages,
        )?;
        let _ = resolve_dirty_cpu_scheduler_counts(
            counts.total,
            counts.online,
            config.scheduler.dirty_cpu_schedulers,
            config.scheduler.dirty_cpu_schedulers_online,
            config.scheduler.dirty_cpu_percentages,
        )?;
        (counts.total, counts.online)
    };
    if config.scheduler.scheduler_count.is_none()
        && let Ok(raw_sched) = std::env::var("SCHEDULERS")
        && let Ok(parsed_s) = raw_sched.trim().parse::<usize>()
        && parsed_s >= 1
    {
        scheduler_total = parsed_s.clamp(1, 1024);
        scheduler_online = scheduler_total;
    }

    let unicode_io = resolve_core_unicode_io(&args, effective_vm_args);
    let limits = CoreVmLimits {
        process: resolve_process_limit(config.scheduler.max_processes)?,
        atom: resolve_atom_limit(&args, effective_vm_args)?,
    };
    let mut vm = build_core_vm_configured(
        mode,
        scheduler_total,
        scheduler_online,
        unicode_io,
        limits,
        std::sync::Arc::clone(&environment),
    )
    .map_err(DaemonError::load)?;
    vm.configure_code_path(code_path.clone());

    let (boot_init_flags, final_init_flags, plain_args, peer_cookies, is_hidden, custom_user_mod) =
        assemble_core_init_args(&args, effective_vm_args, &otp_root_str)?;

    let tokio_handle = runtime.handle().clone();
    let daemon = !launch_state.erlexec_prepared;
    let break_mode = parse_effective_vm_flags(&args, effective_vm_args)?
        .0
        .break_mode;
    let (_operator_signals, _break_handler) = match vm.os_signals() {
        Some(owner) => {
            set_otp_boot_dispositions(owner, daemon)?;
            if daemon {
                let traps = trap_daemon_operator_signals(
                    owner,
                    config.crashdump.path.clone(),
                    config.crashdump.dump_seconds,
                    config.crashdump.format,
                );
                (traps, None)
            } else {
                let vm_view = break_handler::BreakVm {
                    dir: Arc::clone(vm.dir()),
                    atoms: Arc::clone(vm.atoms()),
                    code: vm.code_server(),
                };
                (
                    Vec::new(),
                    break_handler::install(owner, break_mode, vm_view),
                )
            }
        }
        None => (Vec::new(), None),
    };

    let mut dist_rt: Option<CoreDistributionRuntime> = None;
    let mut epmd_port_override: Option<u16> = None;

    if let Some(ref qualified_name) = config.node {
        if config.dist.erl_dist_port.is_none() && config.dist.effective_epmd_module() != "erl_epmd"
        {
            return Err(DaemonError::usage(format!(
                "selected pg startup with custom BEAM epmd_module {} is not \
                 supported by configured distribution; use erl_epmd or ERL_DIST_PORT",
                config.dist.effective_epmd_module()
            )));
        }
        let cookie = resolve_configured_cookie(&config)?;
        let local_name = NodeName::parse(qualified_name)
            .map_err(|e| DaemonError::usage(format!("invalid node configuration: {e}")))?;

        let configured_epmd_addr = config
            .dist
            .epmd
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 4369)));
        let epmd_lease = if config.dist.erl_dist_port.is_some() {
            None
        } else {
            Some(runtime.block_on(acquire_epmd(config.dist.epmd_mode, configured_epmd_addr))?)
        };
        let epmd_addr = epmd_lease
            .as_ref()
            .map(EpmdLease::address)
            .unwrap_or(configured_epmd_addr);
        if epmd_addr.port() != 4369 {
            epmd_port_override = Some(epmd_addr.port());
        }

        let mut node = CoreDreamNode::start(
            local_name,
            cookie,
            Arc::clone(vm.atoms()),
            Arc::clone(&vm.code_server().nodes),
            Arc::clone(vm.dir()),
        )
        .map_err(|e| DaemonError::usage(format!("invalid node configuration: {e}")))?
        .with_epmd(epmd_addr)
        .with_visibility(!is_hidden);

        if let Some(fixed_port) = config.dist.erl_dist_port {
            node = node.with_erl_dist_port(fixed_port);
        }
        if let Some(EtfTerm::Integer(nt)) =
            dreamvm_config::kernel_env_value(&env_tuples, "net_ticktime")
            && *nt > 0
        {
            node = node.with_net_ticktime(Duration::from_secs(*nt as u64));
        } else if let Some(EtfTerm::SmallInteger(nt)) =
            dreamvm_config::kernel_env_value(&env_tuples, "net_ticktime")
            && *nt > 0
        {
            node = node.with_net_ticktime(Duration::from_secs(u64::from(*nt)));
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
        for (peer_str, peer_cookie) in &peer_cookies {
            if let Ok(peer_name) = NodeName::parse(peer_str) {
                node.set_peer_cookie(&peer_name, peer_cookie.clone());
            }
        }
        node.enable_auto_beam_spawn();

        let epmd_is_embedded = epmd_lease
            .as_ref()
            .is_some_and(|lease| lease.ownership() == EpmdOwnership::Embedded);
        let node_arc = Arc::new(node);
        let format_listen_err = |e: dreamvm_node::core_node::CoreNodeError| match e {
            dreamvm_node::core_node::CoreNodeError::Epmd(msg) => DaemonError::load(format!(
                "dist listen failed: EPMD registration failed: {msg}"
            )),
            other => DaemonError::load(format!("dist listen failed: {other}")),
        };
        let bound = runtime.block_on(async {
            if let Some(port) = config.dist.erl_dist_port.or(args.listen_port) {
                node_arc
                    .listen(SocketAddr::from(([0, 0, 0, 0], port)))
                    .await
                    .map_err(format_listen_err)
            } else if let Some((lo, hi)) = config.dist.port_range {
                let mut last_err = None;
                for p in lo..=hi {
                    match node_arc.listen(SocketAddr::from(([0, 0, 0, 0], p))).await {
                        Ok(addr) => return Ok(addr),
                        Err(e) => last_err = Some(e),
                    }
                }
                Err(DaemonError::load(format!(
                    "dist listen failed across port range {lo}..={hi}: {}",
                    last_err
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "empty range".to_owned())
                )))
            } else {
                node_arc
                    .listen(SocketAddr::from(([0, 0, 0, 0], 0)))
                    .await
                    .map_err(format_listen_err)
            }
        })?;

        let started_rt = runtime
            .block_on(async {
                CoreDistributionRuntime::start_arc(Arc::clone(&node_arc), epmd_lease)
            })
            .map_err(|e| DaemonError::load(format!("dist runtime startup failed: {e}")))?;
        if let Some(fixed_port) = config.dist.erl_dist_port {
            daemon_note!(
                "dreamvm daemon: {qualified_name} listening on dist port {bound} \
                 (ERL_DIST_PORT={fixed_port}; EPMD bypassed -- peers connect directly)"
            );
        } else {
            let epmd_kind = if epmd_is_embedded {
                "embedded EPMD"
            } else {
                "external EPMD"
            };
            daemon_note!(
                "dreamvm daemon: {qualified_name} listening on dist port {bound}, \
                 registered with {epmd_kind} at {epmd_addr}"
            );
        }
        vm.set_local_node_identity(qualified_name, node_arc.creation());
        let _pg = install_core_vm_subsystems(
            &vm,
            Some(Arc::clone(&node_arc)),
            Some(config.node_name_mode.is_long()),
            Some(tokio_handle.clone()),
        );
        dist_rt = Some(started_rt);
    } else {
        let _pg = install_core_vm_subsystems(&vm, None, None, Some(tokio_handle.clone()));
    }

    let mut boot_flags = boot_init_flags;
    let mut post_boot_flags = final_init_flags;
    if let Some(port) = epmd_port_override {
        let p_str = port.to_string();
        append_init_flag_group(&mut boot_flags, "epmd_port", vec![p_str.clone()]);
        append_init_flag_group(&mut post_boot_flags, "epmd_port", vec![p_str]);
    }
    vm.set_init_args(boot_flags, plain_args.clone());

    let health_ready = ReadyFlag::new();
    if config.health.enabled
        && let Some(bind_addr) = config.health.bind
    {
        let ready_clone = health_ready.clone();
        tokio_handle.spawn(async move {
            if let Err(e) = serve_health_probe(bind_addr, ready_clone, None).await {
                tracing::warn!(
                    bind = %bind_addr,
                    err = %e,
                    "health probe failed to bind; continuing without health endpoints"
                );
            }
        });
        daemon_note!("dreamvm daemon: health probe binding on {bind_addr}");
    }

    set_undelivered_sigterm(UndeliveredSigterm::CancelBoot);

    // If `-master Node` was supplied, connect before running the boot script.
    if let Some(master) = post_boot_flags
        .iter()
        .find(|(k, _)| k == "master")
        .and_then(|(_, groups)| groups.first())
        .and_then(|g| g.first())
        .cloned()
    {
        let Some(ref rt_dist) = dist_rt else {
            return Err(DaemonError::usage(format!(
                "erl -master {master} requires -name or -sname"
            )));
        };
        let master_name = NodeName::parse(&master)
            .map_err(|e| DaemonError::usage(format!("invalid -master node {master:?}: {e}")))?;
        let node_ref = rt_dist.node_arc();
        runtime
            .block_on(node_ref.connect_node(&master_name))
            .map_err(|e| DaemonError::load(format!("cannot connect -master to {master}: {e}")))?;
    }

    // 1. Primordial `init` relay & preloaded process sinks.
    vm.ensure_init_relay_before_boot()
        .map_err(|e| DaemonError::load(format!("init relay bring-up: {e}")))?;

    let boot_script_ran = args.boot.is_some();
    let startup_flags_follow = startup_flags_follow(&args, effective_vm_args)?;

    // 2. `.boot` script execution (when configured).
    if let Some(early_exit) = run_core_boot_script(
        &mut vm,
        &args,
        &config,
        &env_tuples,
        &bundle,
        startup_flags_follow,
    )? {
        shutdown_dist_rt(runtime, dist_rt.take());
        return Ok(early_exit);
    }

    // 3. Auto-start applications (`dream.toml [boot] start_apps` + `--start`).
    let (deferred_distributed_apps, start_apps_exit) = run_core_start_apps(
        &mut vm,
        &code_path,
        &args,
        &config,
        boot_script_ran,
        &env_tuples,
        startup_flags_follow,
    )?;
    if let Some(early_exit) = start_apps_exit {
        shutdown_dist_rt(runtime, dist_rt.take());
        return Ok(early_exit);
    }

    // Restore public `-sname` / `-name` in `init` flags now that `kernel_sup` has started.
    vm.set_init_args(post_boot_flags, plain_args);

    // 4. Start `dreamvm_net_kernel` surrogate + dial cluster seeds + deferred distributed apps.
    let mut seed_task: Option<tokio::task::JoinHandle<()>> = None;
    if let Some(ref rt_dist) = dist_rt {
        let nk_atom = vm.atoms().intern("net_kernel");
        if vm.dir().whereis_name(nk_atom).is_none() {
            let _ = vm.run_scheduled_etf("dreamvm_net_kernel", "start_link", &[]);
        }

        let seeds: Vec<NodeName> = config
            .cluster
            .seed_nodes
            .iter()
            .map(|name| {
                NodeName::parse(name).map_err(|e| {
                    DaemonError::usage(format!("invalid cluster seed node {name:?}: {e}"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !seeds.is_empty() {
            daemon_note!(
                "dreamvm daemon: cluster seeds {seeds:?} (dial-on-boot + periodic reconnect)"
            );
            let node_dial = rt_dist.node_arc();
            runtime.block_on(async {
                for seed in &seeds {
                    if seed != node_dial.local_name() {
                        let _ = node_dial.connect_node(seed).await;
                    }
                }
            });
            let node_bg = rt_dist.node_arc();
            seed_task = Some(tokio_handle.spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(2));
                loop {
                    interval.tick().await;
                    for seed in &seeds {
                        if seed != node_bg.local_name() && !node_bg.is_connected(seed) {
                            let _ = node_bg.connect_node(seed).await;
                        }
                    }
                }
            }));
        }
    } else if std::env::var("RELEASE_DISTRIBUTION").as_deref() == Ok("none") {
        daemon_enote!("note: RELEASE_DISTRIBUTION=none -- running non-distributed");
    } else {
        daemon_enote!("note: no node name configured; running non-distributed");
    }

    if !deferred_distributed_apps.is_empty()
        && let Some(early_exit) =
            run_core_deferred_distributed_apps(&mut vm, &deferred_distributed_apps, &config)?
    {
        if let Some(t) = seed_task.take() {
            t.abort();
        }
        shutdown_dist_rt(runtime, dist_rt.take());
        return Ok(early_exit);
    }

    // 5. Custom `-user <Mod>` (such as OTP `peer` child nodes). OTP's `user_sup:init/1` applies
    //    `Mod:start()` during kernel start, before `.erlang` and `-eval`; it runs here because the
    //    boot withholds it until the node name and distribution are in place.
    if let Some(user_mod) = custom_user_mod
        && let Ok(CoreExecOutcome::Halted(code)) = vm.run_scheduled_etf(&user_mod, "start", &[])
    {
        if let Some(t) = seed_task.take() {
            t.abort();
        }
        shutdown_dist_rt(runtime, dist_rt.take());
        return Ok(halt_code_for_exit(&vm, code));
    }

    // 6. Ensure headless `user` / `standard_error` / `file_server_2` are registered if no boot claimed them.
    vm.ensure_kernel_io()
        .map_err(|e| DaemonError::load(format!("kernel I/O initialization: {e}")))?;

    // 7. `.erlang` startup file (`dreamvm erl` default boot).
    if launch_state.eval_erlangrc && vm.check_module_export("c", "erlangrc", 0).is_ok() {
        let _ = vm.run_scheduled_etf("c", "erlangrc", &[]);
    }

    // 8. `-eval` / `-s` / `-run` / `-S` command-line boot actions.
    let shim_entries = collect_shim_entries(&args, effective_vm_args)?;
    let shim_mfas = shim_entries_to_mfas(&shim_entries)?;
    if !shim_mfas.is_empty() {
        let actions: Vec<CoreBootAction> = shim_mfas
            .into_iter()
            .map(|(m, f, a)| CoreBootAction::Apply {
                module: m.as_str().to_owned(),
                function: f.as_str().to_owned(),
                args: a,
            })
            .collect();
        match vm.run_erl_boot_actions(&actions) {
            Ok(CoreExecOutcome::Halted(code)) => {
                if let Some(t) = seed_task.take() {
                    t.abort();
                }
                shutdown_dist_rt(runtime, dist_rt.take());
                return Ok(halt_code_for_exit(&vm, code));
            }
            Ok(CoreExecOutcome::Value(_)) => {}
            Ok(CoreExecOutcome::Exception { class, reason }) => {
                eprintln!(
                    "init terminating in do_boot ({{{class},{}}})",
                    erly_dialect::Dialect::Erlang.term(&reason),
                );
                if let Some(t) = seed_task.take() {
                    t.abort();
                }
                shutdown_dist_rt(runtime, dist_rt.take());
                return Ok(EXIT_EXCEPTION);
            }
            Err(err) => {
                if let Some(t) = seed_task.take() {
                    t.abort();
                }
                shutdown_dist_rt(runtime, dist_rt.take());
                return Err(DaemonError::load(err.to_string()));
            }
        }
    }

    // 9. Steady-state serve loop until `erlang:halt` / `init:stop` or `SIGTERM` / `SIGINT`.
    let stop_flag = Arc::new(AtomicBool::new(false));
    // The erl launchers' SIGINT belongs to the break handler.
    let interrupt = vm
        .os_signals()
        .filter(|_| daemon)
        .and_then(|owner| trap_interrupt(owner, &stop_flag, vm.dir()));
    set_undelivered_sigterm(if daemon {
        UndeliveredSigterm::Stop {
            stop_flag: Arc::clone(&stop_flag),
            dir: Arc::downgrade(vm.dir()),
        }
    } else {
        UndeliveredSigterm::Drop
    });
    health_ready.set_ready();
    sd_notify_ready();

    let halt_res = vm
        .park_daemon_until_halt_or_stop(&stop_flag)
        .map_err(|e| DaemonError::load(e.to_string()))?;
    sd_notify_stopping();
    drop(interrupt);
    if let Some(t) = seed_task.take() {
        t.abort();
    }

    let exit_code = match halt_res {
        Some(code) => halt_code_for_exit(&vm, code),
        None => EXIT_SUCCESS,
    };

    if let Some(rt_dist) = dist_rt.take() {
        let epmd_shutdown_note = if rt_dist
            .epmd_lease()
            .is_some_and(|l| l.ownership() == EpmdOwnership::Embedded)
        {
            " + embedded EPMD stopped"
        } else {
            ""
        };
        runtime.block_on(rt_dist.finish_shutdown());
        let shutdown_msg = if config.dist.erl_dist_port.is_some() {
            "dreamvm daemon: shutdown complete (peers closed)".to_owned()
        } else {
            format!(
                "dreamvm daemon: shutdown complete (EPMD unregistered, peers closed{epmd_shutdown_note})"
            )
        };
        daemon_note!("{shutdown_msg}");
    } else {
        daemon_note!("dreamvm daemon: shutdown complete");
    }

    Ok(exit_code)
}

fn shutdown_dist_rt(runtime: &tokio::runtime::Runtime, dist_rt: Option<CoreDistributionRuntime>) {
    if let Some(rt) = dist_rt {
        runtime.block_on(rt.finish_shutdown());
    }
}

fn build_core_daemon_code_path(
    args: &DaemonArgs,
    config: &VmConfig,
    effective_vm_args: Option<&Path>,
    has_release_layout: bool,
    bundle: &RuntimeBundle,
    env_tuples: &[EnvTuple],
) -> Result<(CodePath, String), DaemonError> {
    let mut pa: Vec<PathBuf> = Vec::new();
    let mut pz: Vec<PathBuf> = Vec::new();

    let flags = args.effective_flags(effective_vm_args)?;
    if let Some(parsed) = &flags.vm_args {
        let dirs = vm_args_code_dirs(parsed);
        pa.extend(dirs.pa);
        pz.extend(dirs.pz);
    }
    if !flags.inline.flags.is_empty() {
        let mut dirs = vm_args_code_dirs(&flags.inline);
        dirs.pa.append(&mut pa);
        pa = dirs.pa;
        pz.extend(dirs.pz);
    }

    let sources = CodePathSources {
        pa,
        pz: Vec::new(),
        library_dirs: Vec::new(),
        erl_libs: std::env::var_os("ERL_LIBS"),
        dream_toml_paths: config.code_paths.clone(),
        boot_paths: Vec::new(),
    };
    let mut path = CodePath::from_sources(&sources);
    bundle.applications().append_code_paths(&mut path);
    let mut entries: Vec<PathBuf> = path.get_path().to_vec();

    let needs_otp_libs = args.shell
        || args.boot.is_some()
        || !args.erl_flags.is_empty()
        || !args.start.is_empty()
        || !config.boot.start_apps.is_empty()
        || has_release_layout
        || dreamvm_config::kernel_env_value(env_tuples, "sync_nodes_timeout").is_some()
        || bundle.has_otp();

    let explicit_root_storage = extract_root_from_args(args)?;
    let explicit_root = args.otp_root.as_deref().or_else(|| {
        explicit_root_storage
            .as_deref()
            .filter(|r| Path::new(r).join("bin").is_dir() || Path::new(r).join("lib").is_dir())
    });
    let configured_otp_source =
        explicit_root.is_some() || std::env::var_os("DREAM_OTP_ROOT").is_some() || bundle.has_otp();

    let otp_source = if configured_otp_source {
        Some(resolve_otp_source(args, bundle)?)
    } else if let Some(root) = entries
        .iter()
        .find(|p| is_app_ebin(p, "kernel"))
        .and_then(|p| p.parent())
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
    {
        Some(OtpSource::OnDisk(root))
    } else if needs_otp_libs {
        resolve_otp_source(args, bundle)
            .ok()
            .or_else(|| discover_otp_root_auto().map(OtpSource::OnDisk))
    } else {
        None
    };

    let mut embedded_otp = None;
    let mut otp_root_str = EMBEDDED_OTP_ROOT.to_owned();
    if let Some(source) = otp_source {
        let ebins = match source {
            OtpSource::OnDisk(root) => {
                otp_root_str = root.to_string_lossy().into_owned();
                otp_lib_ebins_on_disk(&root).unwrap_or_default()
            }
            OtpSource::Embedded(embedded) => {
                let e = embedded.lib_ebin_dirs();
                embedded_otp = Some(embedded);
                e
            }
        };
        if needs_otp_libs && !entries.iter().any(|p| is_app_ebin(p, "kernel")) {
            for ebin in &ebins {
                if !entries.contains(ebin) {
                    entries.push(ebin.clone());
                }
            }
        } else if let Some(stdlib) = ebins.iter().find(|p| is_app_ebin(p, "stdlib"))
            && !entries.contains(stdlib)
        {
            entries.push(stdlib.clone());
        }
        if let Some(erts) = ebins.iter().find(|p| is_app_ebin(p, "erts"))
            && !entries.contains(erts)
        {
            entries.push(erts.clone());
        }
    }

    append_embedded_elixir_paths(&mut entries, bundle);

    if !entries.iter().any(|p| p.as_os_str() == ".") {
        entries.push(PathBuf::from("."));
    }
    for dir in pz {
        if !entries.contains(&dir) {
            entries.push(dir);
        }
    }

    path.set_path(entries);
    if let Some(arch) = embedded_otp {
        path.add_embedded_archive(arch);
    }
    bundle.register_archives(&mut path);
    daemon_note!(
        "dreamvm daemon: code path = {} ebin dir(s) (on-demand loading enabled)",
        path.get_path().len()
    );
    Ok((path, otp_root_str))
}

fn resolve_core_unicode_io(args: &DaemonArgs, effective_vm_args: Option<&Path>) -> bool {
    let mut unicode = true;
    for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            let upper = val.to_ascii_uppercase();
            unicode = upper.contains("UTF-8") || upper.contains("UTF8");
            break;
        }
    }
    if let Ok(flags) = args.effective_flags(effective_vm_args) {
        let combined = flags.combined_runtime_vm_args();
        for f in &combined.flags {
            if f.name == "+pc"
                && let Some(mode) = f.args.first()
            {
                match mode.as_str() {
                    "latin1" => unicode = false,
                    "unicode" => unicode = true,
                    _ => {}
                }
            }
        }
    }
    unicode
}

type CoreInitArgsParts = (
    Vec<(String, Vec<Vec<String>>)>,
    Vec<(String, Vec<Vec<String>>)>,
    Vec<String>,
    Vec<(String, String)>,
    bool,
    Option<String>,
);

fn assemble_core_init_args(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    otp_root_str: &str,
) -> Result<CoreInitArgsParts, DaemonError> {
    let mut pairs: Vec<(String, Vec<String>)> = Vec::new();
    let mut plain_args: Vec<String> = Vec::new();

    let flags = args.effective_flags(effective_vm_args)?;
    if let Some(parsed) = &flags.vm_args {
        for flag in &parsed.flags {
            if flag.name == "-extra" {
                plain_args.extend(flag.args.iter().cloned());
            } else if flag.name != "-heart" || cfg!(unix) {
                pairs.push((flag.name.clone(), flag.args.clone()));
            }
        }
    }
    for flag in &flags.inline.flags {
        if flag.name == "-extra" {
            plain_args.extend(flag.args.iter().cloned());
        } else if flag.name != "-heart" || cfg!(unix) {
            let name = if flag.name == "++S" {
                "-S".to_owned()
            } else {
                flag.name.clone()
            };
            pairs.push((name, flag.args.clone()));
        }
    }

    let release_vars: &[(&str, &str)] = &[
        ("RELEASE_VSN", "-release_vsn"),
        ("RELEASE_ROOT", "-release_root"),
        ("RELEASE_TMP", "-release_tmp"),
        ("RELEASE_PROG", "-release_prog"),
        ("RELEASE_COMMAND", "-release_command"),
        ("RELEASE_DISTRIBUTION", "-release_distribution"),
        ("RELEASE_NODE", "-release_node"),
    ];
    for &(env_var, flag_name) in release_vars {
        if let Ok(val) = std::env::var(env_var)
            && !val.is_empty()
        {
            pairs.push((flag_name.to_owned(), vec![val]));
        }
    }

    let root_already_set = pairs
        .iter()
        .any(|(name, _)| name.trim_start_matches(['-', '+']) == "root");
    if !root_already_set {
        pairs.insert(0, ("-root".to_owned(), vec![otp_root_str.to_owned()]));
    }
    let progname_already_set = pairs
        .iter()
        .any(|(name, _)| name.trim_start_matches(['-', '+']) == "progname");
    if !progname_already_set {
        pairs.insert(1, ("-progname".to_owned(), vec![invoked_program_name()]));
    }
    let home_already_set = pairs
        .iter()
        .any(|(name, _)| name.trim_start_matches(['-', '+']) == "home");
    if !home_already_set && let Some(home) = std::env::var_os("HOME") {
        pairs.insert(
            2,
            (
                "-home".to_owned(),
                vec![home.to_string_lossy().into_owned()],
            ),
        );
    }

    let is_hidden = pairs
        .iter()
        .any(|(name, _)| matches!(name.trim_start_matches(['-', '+']), "hidden"));

    let mut peer_cookies_map: std::collections::BTreeMap<String, Option<String>> =
        std::collections::BTreeMap::new();
    for (name, values) in &pairs {
        if name == "-setcookie"
            && let [node, cookie] = values.as_slice()
        {
            peer_cookies_map
                .entry(node.clone())
                .and_modify(|c| *c = None)
                .or_insert_with(|| Some(cookie.clone()));
        }
    }
    let peer_cookies: Vec<(String, String)> = peer_cookies_map
        .into_iter()
        .filter_map(|(n, c)| c.map(|cookie| (n, cookie)))
        .collect();

    let custom_user_opt = selected_custom_user(
        pairs
            .iter()
            .map(|(name, values)| (name.trim_start_matches(['-', '+']), values.as_slice())),
    )
    .map(str::to_owned);

    let mut final_flags: Vec<(String, Vec<Vec<String>>)> = Vec::new();
    let mut boot_flags: Vec<(String, Vec<Vec<String>>)> = Vec::new();
    for (raw_name, vals) in pairs {
        if raw_name.starts_with('+') {
            continue;
        }
        let key = raw_name.trim_start_matches('-').to_owned();
        if key.is_empty() {
            continue;
        }
        append_init_flag_group(&mut final_flags, &key, vals.clone());
        // Withhold `sname` / `name` during `kernel_sup` startup so `erl_distribution:start_link/0`
        // returns `ignore` while `CoreDreamNode` + `dreamvm_net_kernel` own distribution.
        if !matches!(key.as_str(), "sname" | "name") {
            append_init_flag_group(&mut boot_flags, &key, vals);
        }
    }
    if custom_user_opt.is_some() {
        append_init_flag_group(&mut boot_flags, "nouser", Vec::new());
    }

    Ok((
        boot_flags,
        final_flags,
        plain_args,
        peer_cookies,
        is_hidden,
        custom_user_opt,
    ))
}

fn append_init_flag_group(
    list: &mut Vec<(String, Vec<Vec<String>>)>,
    key: &str,
    vals: Vec<String>,
) {
    if let Some((_, groups)) = list.iter_mut().find(|(k, _)| k == key) {
        groups.push(vals);
    } else {
        list.push((key.to_owned(), vec![vals]));
    }
}

fn run_core_boot_script(
    vm: &mut CoreVm,
    args: &DaemonArgs,
    config: &VmConfig,
    env_tuples: &[EnvTuple],
    bundle: &RuntimeBundle,
    startup_flags_follow: bool,
) -> Result<Option<u8>, DaemonError> {
    let Some(raw) = &args.boot else {
        daemon_enote!(
            "dreamvm daemon: no --boot supplied; \
             continuing with lazy-load-only flow (apps must be started over the wire)"
        );
        return Ok(None);
    };

    let otp = resolve_otp_source(args, bundle)?;
    let path: PathBuf = if raw.is_file() {
        raw.clone()
    } else {
        let value = raw.to_string_lossy();
        resolve_boot_value(&value, &otp).ok_or_else(|| {
            DaemonError::usage(format!(
                "cannot resolve -boot {value}: no such .boot file and no \
                 $ROOT/bin/{value}.boot found"
            ))
        })?
    };

    let bytes = match &otp {
        OtpSource::Embedded(embedded) if embedded.owns(&path) => {
            embedded.read_file(&path).ok_or_else(|| {
                DaemonError::usage(format!("embedded -boot {} absent", path.display()))
            })?
        }
        _ => std::fs::read(&path).map_err(|e| {
            DaemonError::usage(format!("cannot read -boot {}: {e}", path.display()))
        })?,
    };
    let mut script = parse_boot_script(&bytes)
        .map_err(|e| DaemonError::load(format!("{}: {e}", path.display())))?;

    let seed = env_seed_instructions(env_tuples)?;
    let _ = splice_env_seed_after_ac(&mut script, seed);

    let root_dir = derive_boot_root_dir(&path);
    let boot_vars: HashMap<String, PathBuf> = args
        .boot_var
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (pair[0].clone(), PathBuf::from(&pair[1])))
        .collect();

    daemon_note!(
        "dreamvm daemon: executing .boot script ({} instructions) via OTP path (ADR 0012)",
        script.instructions.len()
    );

    let embedded_mode = config.boot.boot_mode == BootMode::Embedded;
    let outcome = vm
        .run_boot_script(
            &script,
            root_dir.as_deref(),
            &boot_vars,
            embedded_mode,
            Some(!startup_flags_follow),
        )
        .map_err(|e| DaemonError::load(format!("boot script: {e}")))?;

    match outcome {
        CoreExecOutcome::Value(_) => {
            daemon_note!("dreamvm daemon: .boot script complete");
            Ok(None)
        }
        CoreExecOutcome::Halted(code) => Ok(Some(halt_code_for_exit(vm, code))),
        CoreExecOutcome::Exception { class, reason } => Err(DaemonError::load(format!(
            "boot script failed ({class}: {})",
            erly_dialect::Dialect::Erlang.term(&reason)
        ))),
    }
}

fn run_core_start_apps(
    vm: &mut CoreVm,
    code_path: &CodePath,
    args: &DaemonArgs,
    config: &VmConfig,
    boot_script_ran: bool,
    env_tuples: &[EnvTuple],
    startup_flags_follow: bool,
) -> Result<(Vec<String>, Option<u8>), DaemonError> {
    let mut apps: Vec<String> = Vec::new();
    for a in &config.boot.start_apps {
        if !apps.contains(a) {
            apps.push(a.clone());
        }
    }
    for a in &args.start {
        if !apps.contains(a) {
            apps.push(a.clone());
        }
    }
    if apps.is_empty() && args.shell && !boot_script_ran {
        apps.push("kernel".to_owned());
    }

    let distributed = distributed_app_names(env_tuples);
    let deferred: Vec<String> = apps
        .iter()
        .filter(|a| distributed.contains(*a))
        .cloned()
        .collect();
    apps.retain(|a| !distributed.contains(a));

    let sync_configured =
        dreamvm_config::kernel_env_value(env_tuples, "sync_nodes_timeout").is_some();
    if (!deferred.is_empty() || sync_configured) && !apps.iter().any(|a| a == "kernel") {
        apps.insert(0, "kernel".to_owned());
    }

    if apps.is_empty() && deferred.is_empty() {
        return Ok((deferred, None));
    }

    let mut instructions: Vec<BootInstruction> = Vec::new();
    let mut started_synthetic_ac = false;

    if !boot_script_ran && let Ok(keys) = kernel_app_keys_from_code_path(code_path) {
        started_synthetic_ac = true;
        if !apps.iter().any(|a| a == "kernel") {
            apps.insert(0, "kernel".to_owned());
        }
        let packed = pack_app_descriptor_etf("kernel", &keys)
            .map_err(|e| DaemonError::load(e.to_string()))?;
        instructions.push(BootInstruction::KernelProcess(KernelProcessEntry {
            name: Atom::from_utf8(b"application_controller").expect("static atom"),
            module: Atom::from_utf8(b"application_controller").expect("static atom"),
            function: Atom::from_utf8(b"start").expect("static atom"),
            args: vec![packed],
        }));
    }

    let is_kernel_distributed = |app_name: &str, key: &EtfTerm| {
        app_name == "kernel" && matches!(key, EtfTerm::Atom(a) if a.as_str() == "distributed")
    };
    let has_distributed = !boot_script_ran
        && env_tuples
            .iter()
            .any(|(app, key, _)| is_kernel_distributed(app, key));

    for (app_name, key_etf, val_etf) in env_tuples {
        if has_distributed && is_kernel_distributed(app_name, key_etf) {
            continue;
        }
        instructions.push(env_insert_instruction(app_name, key_etf, val_etf)?);
    }

    instructions.extend(make_logger_preamble(!boot_script_ran));
    if let Some(level) = logger_level_from_env_tuples(env_tuples) {
        instructions.push(logger_primary_level_instruction(level));
    }

    for app in &apps {
        let app_atom = Atom::from_utf8(app.as_bytes()).map_err(|e| {
            DaemonError::usage(format!(
                "invalid application name {app:?}: {e} \
                 (OTP atom names must be valid UTF-8 and at most 255 bytes)"
            ))
        })?;
        instructions.push(BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"dreamvm_boot_driver").expect("static atom"),
            function: Atom::from_utf8(b"ensure_application_started").expect("static atom"),
            args: vec![EtfTerm::Atom(app_atom)],
        }));
        if started_synthetic_ac && app == "kernel" {
            let dir_terms: Vec<EtfTerm> = code_path
                .get_path()
                .iter()
                .map(|dir| {
                    let bytes: Vec<EtfTerm> = dir
                        .to_string_lossy()
                        .bytes()
                        .map(EtfTerm::SmallInteger)
                        .collect();
                    EtfTerm::List {
                        elements: bytes,
                        tail: Box::new(EtfTerm::Nil),
                    }
                })
                .collect();
            instructions.push(BootInstruction::Apply(ApplyEntry {
                module: Atom::from_utf8(b"code").expect("static atom"),
                function: Atom::from_utf8(b"add_pathsz").expect("static atom"),
                args: vec![EtfTerm::List {
                    elements: dir_terms,
                    tail: Box::new(EtfTerm::Nil),
                }],
            }));
        }
    }

    if has_distributed {
        for (app_name, key_etf, val_etf) in env_tuples {
            if is_kernel_distributed(app_name, key_etf) {
                instructions.push(env_insert_instruction(app_name, key_etf, val_etf)?);
            }
        }
        instructions.push(BootInstruction::KernelProcess(KernelProcessEntry {
            name: Atom::from_utf8(b"dist_ac").expect("static atom"),
            module: Atom::from_utf8(b"dreamvm_dist_ac").expect("static atom"),
            function: Atom::from_utf8(b"start_link").expect("static atom"),
            args: vec![],
        }));
    }

    let script = BootScript {
        name: "start_apps".into(),
        version: "1.0".into(),
        instructions,
    };

    daemon_note!(
        "dreamvm daemon: auto-starting {} application(s) via ensure_all_started",
        apps.len()
    );

    let embedded_mode = config.boot.boot_mode == BootMode::Embedded;
    let publish_status = if boot_script_ran {
        None
    } else {
        Some(!startup_flags_follow)
    };
    let outcome = vm
        .run_boot_script(
            &script,
            None,
            &HashMap::new(),
            embedded_mode,
            publish_status,
        )
        .map_err(|e| DaemonError::load(format!("start_apps: {e}")))?;

    match outcome {
        CoreExecOutcome::Value(_) => {
            for app in &apps {
                daemon_note!("dreamvm daemon: started application {app}");
            }
            Ok((deferred, None))
        }
        CoreExecOutcome::Halted(code) => Ok((deferred, Some(halt_code_for_exit(vm, code)))),
        CoreExecOutcome::Exception { class, reason } => Err(DaemonError::load(format!(
            "start_apps: {class}: {}",
            erly_dialect::Dialect::Erlang.term(&reason)
        ))),
    }
}

fn run_core_deferred_distributed_apps(
    vm: &mut CoreVm,
    apps: &[String],
    config: &VmConfig,
) -> Result<Option<u8>, DaemonError> {
    let mut instructions: Vec<BootInstruction> = Vec::with_capacity(apps.len());
    for app in apps {
        let app_atom = Atom::from_utf8(app.as_bytes()).map_err(|e| {
            DaemonError::usage(format!("invalid distributed application name {app:?}: {e}"))
        })?;
        instructions.push(BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"dreamvm_boot_driver").expect("static atom"),
            function: Atom::from_utf8(b"ensure_application_started").expect("static atom"),
            args: vec![EtfTerm::Atom(app_atom)],
        }));
    }
    let script = BootScript {
        name: "start_distributed_apps".into(),
        version: "1.0".into(),
        instructions,
    };
    let embedded_mode = config.boot.boot_mode == BootMode::Embedded;
    match vm
        .run_boot_script(&script, None, &HashMap::new(), embedded_mode, None)
        .map_err(|e| DaemonError::load(format!("start_distributed_apps: {e}")))?
    {
        CoreExecOutcome::Value(_) => Ok(None),
        CoreExecOutcome::Halted(code) => Ok(Some(halt_code_for_exit(vm, code))),
        CoreExecOutcome::Exception { class, reason } => Err(DaemonError::load(format!(
            "start_distributed_apps: {class}: {}",
            erly_dialect::Dialect::Erlang.term(&reason)
        ))),
    }
}

// ---------------------------------------------------------------------------
// Pure OTP code-path, boot, VM-flag, and launcher shim helpers
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) enum OtpSource {
    OnDisk(PathBuf),
    Embedded(EmbeddedArchive),
}

pub(super) fn is_app_ebin(path: &Path, app: &str) -> bool {
    if path.file_name() != Some(std::ffi::OsStr::new("ebin")) {
        return false;
    }
    let Some(dir) = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    else {
        return false;
    };
    dir == app
        || dir
            .strip_prefix(app)
            .is_some_and(|rest| rest.starts_with('-'))
}

pub(super) fn extract_root_from_args(args: &DaemonArgs) -> Result<Option<String>, DaemonError> {
    if let Some(root) = args.otp_root.as_deref() {
        return Ok(Some(root.to_owned()));
    }
    let flags = args.effective_flags(args.vm_args.as_deref())?;
    if let Some(dir) = flags
        .inline
        .flags
        .iter()
        .rev()
        .filter(|f| f.name == "-root")
        .find_map(|f| f.args.first().cloned())
    {
        return Ok(Some(dir));
    }
    if let Some(dir) = flags.vm_args.as_ref().and_then(|parsed| {
        parsed
            .flags
            .iter()
            .rev()
            .filter(|f| f.name == "-root")
            .find_map(|f| f.args.first().cloned())
    }) {
        return Ok(Some(dir));
    }
    Ok(None)
}

pub(super) fn resolve_otp_source(
    args: &DaemonArgs,
    bundle: &RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    let explicit_storage = extract_root_from_args(args)?;
    let explicit = args.otp_root.as_deref().or_else(|| {
        explicit_storage
            .as_deref()
            .filter(|r| Path::new(r).join("bin").is_dir() || Path::new(r).join("lib").is_dir())
    });
    resolve_otp_source_opt(explicit, bundle)
}

pub(super) fn resolve_otp_source_opt(
    otp_root: Option<&str>,
    bundle: &RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    if let Some(raw) = otp_root {
        if raw == "auto" {
            return discover_otp_root_auto()
                .map(OtpSource::OnDisk)
                .ok_or_else(|| {
                    DaemonError::usage(
                        "--otp-root auto: no OTP install discovered (no working `erl` on PATH \
                         answering code:root_dir())"
                            .to_string(),
                    )
                });
        }
        let p = PathBuf::from(raw);
        if p.is_dir() {
            return Ok(OtpSource::OnDisk(p));
        }
        return Err(DaemonError::usage(format!(
            "--otp-root {raw}: not a directory (and not the literal `auto`)"
        )));
    }

    if let Ok(root) = std::env::var("DREAM_OTP_ROOT") {
        let p = PathBuf::from(&root);
        if p.is_dir() {
            return Ok(OtpSource::OnDisk(p));
        }
        return Err(DaemonError::usage(format!(
            "DREAM_OTP_ROOT is set but is not a directory: {root}"
        )));
    }

    if let Some(embedded) = bundle.otp_archive().cloned() {
        return Ok(OtpSource::Embedded(embedded));
    }

    Err(DaemonError::usage(
        "this build has no embedded OTP; set DREAM_OTP_ROOT=<path>, pass \
         --otp-root <path>, or pass --otp-root auto to discover an OTP install \
         via the `erl` on PATH"
            .to_string(),
    ))
}

pub(super) fn otp_lib_ebins_on_disk(root: &Path) -> Option<Vec<PathBuf>> {
    let mut ebins: Vec<PathBuf> = std::fs::read_dir(root.join("lib"))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    if ebins.is_empty() {
        return None;
    }
    ebins.sort();
    Some(ebins)
}

pub(super) fn append_embedded_elixir_paths(entries: &mut Vec<PathBuf>, bundle: &RuntimeBundle) {
    let Some(elixir) = bundle.elixir_archive() else {
        return;
    };
    for ebin in elixir.lib_ebin_dirs() {
        if !entries.contains(&ebin) {
            entries.push(ebin);
        }
    }
}

pub(crate) fn augment_run_code_path_with_otp_libs(
    code_path: &mut CodePath,
    bundle: &RuntimeBundle,
) {
    if code_path
        .get_path()
        .iter()
        .any(|p| is_app_ebin(p, "kernel"))
    {
        return;
    }
    match resolve_otp_source_opt(None, bundle) {
        Ok(OtpSource::OnDisk(root)) => {
            if let Some(ebins) = otp_lib_ebins_on_disk(&root) {
                code_path.add_paths(ebins);
            }
        }
        Ok(OtpSource::Embedded(embedded)) => {
            code_path.add_paths(embedded.lib_ebin_dirs());
            code_path.add_embedded_archive(embedded);
        }
        Err(_) => {}
    }
}

pub(super) fn discover_otp_root_auto() -> Option<PathBuf> {
    let me = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    for erl in path_candidates("erl") {
        if let (Ok(resolved), Some(me)) = (erl.canonicalize(), me.as_ref())
            && resolved == *me
        {
            continue;
        }

        let Ok(out) = std::process::Command::new(&erl)
            .args([
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                r#"io:format("~s", [code:root_dir()]), halt(0)."#,
            ])
            .env("DREAMVM_OTP_DISCOVERY", "1")
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let Ok(stdout) = String::from_utf8(out.stdout) else {
            continue;
        };
        let root = PathBuf::from(stdout.trim());
        if root.is_dir() {
            return Some(root);
        }
    }
    None
}

pub(crate) fn path_candidates(name: &str) -> Vec<PathBuf> {
    let Some(path_var) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .filter(|candidate| candidate.is_file())
        .collect()
}

pub(super) fn erl_flags_has_eval_or_run(tokens: &[String]) -> bool {
    tokens
        .iter()
        .take_while(|t| t.as_str() != "-extra")
        .any(|t| matches!(t.as_str(), "-eval" | "-run" | "-s" | "-S" | "++S"))
}

pub(super) fn erl_flags_have_custom_user(tokens: &[String]) -> bool {
    tokens
        .iter()
        .take_while(|t| !matches!(t.as_str(), "-extra" | "++S"))
        .any(|t| t.as_str() == "-user")
}

pub(super) fn erl_flags_have_peer_user(tokens: &[String]) -> bool {
    let flags = &tokens[..tokens
        .iter()
        .position(|token| matches!(token.as_str(), "-extra" | "++S"))
        .unwrap_or(tokens.len())];
    flags
        .windows(2)
        .any(|pair| pair[0] == "-user" && pair[1] == PEER_USER_MODULE)
}

fn env_insert_instruction(
    app_name: &str,
    key_etf: &EtfTerm,
    val_etf: &EtfTerm,
) -> Result<BootInstruction, DaemonError> {
    let ac_tab_atom = EtfTerm::Atom(Atom::from_utf8(b"ac_tab").expect("static atom"));
    let env_tuple = EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::from_utf8(b"env").expect("static atom")),
        EtfTerm::Atom(Atom::from_utf8(app_name.as_bytes()).map_err(|e| {
            DaemonError::usage(format!("invalid app name in env tuple {app_name:?}: {e}"))
        })?),
        key_etf.clone(),
    ]);
    let object = EtfTerm::Tuple(vec![env_tuple, val_etf.clone()]);
    Ok(BootInstruction::Apply(ApplyEntry {
        module: Atom::from_utf8(b"ets").expect("static atom"),
        function: Atom::from_utf8(b"insert").expect("static atom"),
        args: vec![ac_tab_atom, object],
    }))
}

fn env_seed_instructions(env_tuples: &[EnvTuple]) -> Result<Vec<BootInstruction>, DaemonError> {
    let mut out = Vec::new();
    for (app_name, key_etf, val_etf) in env_tuples {
        out.push(env_insert_instruction(app_name, key_etf, val_etf)?);
    }
    if let Some(level) = logger_level_from_env_tuples(env_tuples) {
        out.push(logger_primary_level_instruction(level));
    }
    Ok(out)
}

fn logger_level_from_env_tuples(env_tuples: &[EnvTuple]) -> Option<Atom> {
    let (_, _, value) = env_tuples.iter().rev().find(|(app, key, _)| {
        app == "kernel" && matches!(key, EtfTerm::Atom(atom) if atom.as_str() == "logger_level")
    })?;
    match value {
        EtfTerm::Atom(level)
            if dreamvm_logging::Threshold::from_atom_name(level.as_str()).is_some() =>
        {
            Some(level.clone())
        }
        _ => None,
    }
}

fn logger_primary_level_instruction(level: Atom) -> BootInstruction {
    BootInstruction::Apply(ApplyEntry {
        module: Atom::from_utf8(b"logger").expect("static atom"),
        function: Atom::from_utf8(b"set_primary_config").expect("static atom"),
        args: vec![
            EtfTerm::Atom(Atom::from_utf8(b"level").expect("static atom")),
            EtfTerm::Atom(level),
        ],
    })
}

fn make_logger_preamble(include_logger_server: bool) -> Vec<BootInstruction> {
    let atom = |s: &[u8]| Atom::from_utf8(s).expect("static atom name is valid utf8");
    let mut out = Vec::with_capacity(2);
    if include_logger_server {
        out.push(BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom(b"logger"),
            module: atom(b"logger_server"),
            function: atom(b"start_link"),
            args: vec![],
        }));
    }
    out.push(BootInstruction::Apply(ApplyEntry {
        module: atom(b"logger"),
        function: atom(b"add_handler"),
        args: vec![
            EtfTerm::Atom(atom(b"dream_ring_buffer")),
            EtfTerm::Atom(atom(b"dreamvm_log_handler")),
            EtfTerm::Map(vec![]),
        ],
    }));
    out
}

fn splice_env_seed_after_ac(script: &mut BootScript, seed: Vec<BootInstruction>) -> bool {
    if seed.is_empty() {
        return false;
    }
    let ac_pos = script.instructions.iter().position(|instr| {
        matches!(
            instr,
            BootInstruction::KernelProcess(e) if e.name.as_str() == "application_controller"
        )
    });
    let Some(pos) = ac_pos else {
        return false;
    };
    let tail = script.instructions.split_off(pos + 1);
    script.instructions.extend(seed);
    script.instructions.extend(tail);
    true
}

fn derive_boot_root_dir(boot_path: &Path) -> Option<PathBuf> {
    let vsn_dir = boot_path.parent()?;
    let releases_or_bin = vsn_dir.parent()?;
    if releases_or_bin.file_name().is_some_and(|n| n == "releases") {
        return releases_or_bin.parent().map(Path::to_path_buf);
    }
    if vsn_dir.file_name().is_some_and(|n| n == "bin") {
        return Some(releases_or_bin.to_path_buf());
    }
    None
}

fn distributed_app_names(env_tuples: &[EnvTuple]) -> Vec<String> {
    let value = env_tuples.iter().rev().find_map(|(app, key, val)| {
        (app == "kernel" && matches!(key, EtfTerm::Atom(a) if a.as_str() == "distributed"))
            .then_some(val)
    });
    let Some(EtfTerm::List { elements, .. }) = value else {
        return Vec::new();
    };
    elements
        .iter()
        .filter_map(|entry| match entry {
            EtfTerm::Tuple(t) => match t.first() {
                Some(EtfTerm::Atom(a)) => Some(a.as_str().to_owned()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SchedulerCounts {
    pub(super) total: usize,
    pub(super) online: usize,
}

pub(super) fn resolve_scheduler_counts_with_percentages(
    scheduler_count: Option<i32>,
    scheduler_online_count: Option<i32>,
    percentages: Option<(u32, u32)>,
) -> Result<SchedulerCounts, DaemonError> {
    const DEBUG_TEST_PIN: usize = 2;

    let env_count = std::env::var("DREAM_SCHEDULERS")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok());
    let no_test_pin = std::env::var_os("DREAM_SCHEDULERS_NO_TEST_PIN").is_some();
    let host_default = if cfg!(debug_assertions)
        && !no_test_pin
        && scheduler_count.is_none()
        && scheduler_online_count.is_none()
        && env_count.is_none()
    {
        DEBUG_TEST_PIN
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1)
    };

    let total_spec = scheduler_count.or(env_count);
    let resolve_half = |label: &str, spec: Option<i32>| -> Result<usize, DaemonError> {
        let resolved = match spec {
            None | Some(0) => host_default as i64,
            Some(n) if n > 0 => n as i64,
            Some(n) => host_default as i64 + n as i64,
        };
        if !(1..=1024).contains(&resolved) {
            return Err(DaemonError::usage(format!(
                "+S: resolved {label} count must be between 1 and 1024, got {resolved}"
            )));
        }
        Ok(resolved as usize)
    };

    let mut total = resolve_half("scheduler", total_spec)?;
    let mut online = match scheduler_online_count {
        Some(spec) => resolve_half("online scheduler", Some(spec))?,
        None => host_default.min(total),
    };

    if let Some((p_tot, p_onln)) = percentages {
        total = (total * p_tot as usize / 100).max(1);
        online = (online * p_onln as usize / 100).max(1);
        if total > 1024 {
            return Err(DaemonError::usage(format!(
                "+SP: resolved scheduler count ({total}) cannot exceed 1024"
            )));
        }
    }

    if online > total {
        return Err(DaemonError::usage(format!(
            "+S: online scheduler count ({online}) cannot exceed total schedulers ({total})"
        )));
    }

    Ok(SchedulerCounts { total, online })
}

pub(super) fn resolve_dirty_cpu_scheduler_counts(
    normal_total: usize,
    normal_online: usize,
    dirty_cpu: Option<i32>,
    dirty_cpu_online: Option<i32>,
    percentages: Option<(u32, u32)>,
) -> Result<(usize, usize), DaemonError> {
    let mut total = match dirty_cpu {
        None | Some(0) => normal_total,
        Some(n) if n > 0 => n as usize,
        Some(n) => {
            let offset = normal_total as i64 + n as i64;
            if offset < 1 {
                return Err(DaemonError::usage(format!(
                    "+SDcpu: dirty CPU scheduler count ({offset}) must be at least 1"
                )));
            }
            offset as usize
        }
    };
    if !(1..=1024).contains(&total) {
        return Err(DaemonError::usage(format!(
            "+SDcpu: dirty CPU scheduler count ({total}) must be between 1 and 1024"
        )));
    }
    let mut online = match dirty_cpu_online {
        Some(0) => normal_online,
        Some(n) if n > 0 => n as usize,
        Some(n) => {
            let offset = normal_online as i64 + n as i64;
            if offset < 1 {
                return Err(DaemonError::usage(format!(
                    "+SDcpu: dirty CPU scheduler online count ({offset}) must be at least 1"
                )));
            }
            offset as usize
        }
        None if dirty_cpu.is_some() => total.min(normal_online),
        None => normal_online,
    };
    if !(1..=1024).contains(&online) {
        return Err(DaemonError::usage(format!(
            "+SDcpu: dirty CPU scheduler online count ({online}) must be between 1 and 1024"
        )));
    }
    if online > total {
        return Err(DaemonError::usage(format!(
            "+SDcpu: dirty CPU scheduler online count ({online}) cannot exceed total dirty CPU schedulers ({total})"
        )));
    }

    if let Some((p_tot, p_onln)) = percentages {
        total = (total * p_tot as usize / 100).max(1);
        online = (online * p_onln as usize / 100).max(1);
        if online > total {
            return Err(DaemonError::usage(format!(
                "+SDPcpu: dirty CPU scheduler online count ({online}) cannot exceed total dirty CPU schedulers ({total})"
            )));
        }
    }

    total = total.min(normal_total).max(1);
    online = online.min(normal_online).min(total).max(1);
    Ok((total, online))
}

pub(super) fn extract_async_threads(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<Option<u32>, DaemonError> {
    use dreamvm_config::parse_vm_flags;

    let flags = args.effective_flags(effective_vm_args)?;
    let synthetic = flags.combined_runtime_vm_args();
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    Ok(vm_flags.async_threads)
}

pub(super) fn resolved_async_threads(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<usize, DaemonError> {
    if let Some(requested) = extract_async_threads(args, effective_vm_args)? {
        if !(1..=1024).contains(&requested) {
            return Err(DaemonError::usage(format!(
                "bad number of async threads {requested} (+A accepts 1..1024)"
            )));
        }
        return Ok(requested as usize);
    }
    let overlay = args.beam_env_set.iter().rev().find_map(|entry| {
        entry
            .split_once('=')
            .and_then(|(key, value)| (key == "ERL_THREAD_POOL_SIZE").then_some(value))
    });
    let inherited = if args.beam_env == BeamEnvMode::Inherit {
        std::env::var("ERL_THREAD_POOL_SIZE").ok()
    } else {
        None
    };
    let configured = overlay.or(inherited.as_deref());
    Ok(configured.map_or(1, otp_async_threads_from_env))
}

fn otp_async_threads_from_env(value: &str) -> usize {
    let mut bytes = value.trim_ascii_start().bytes();
    let first = bytes.next();
    let negative = first == Some(b'-');
    let digits = match first {
        Some(b'-' | b'+') => bytes,
        Some(_) => value.trim_ascii_start().bytes(),
        None => return 1,
    };
    let mut count = 0usize;
    let mut saw_digit = false;
    for digit in digits.take_while(u8::is_ascii_digit) {
        saw_digit = true;
        count = count
            .saturating_mul(10)
            .saturating_add(usize::from(digit - b'0'));
    }
    if negative || !saw_digit {
        1
    } else {
        count.clamp(1, 1024)
    }
}

/// Validate pre-boot `+`-prefixed VM flags (`+t` atom capacity and unknown `+` flags).
pub(super) fn validate_preboot_vm_flags(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<(), DaemonError> {
    use dreamvm_config::report_unrecognized_vm_flags;

    let (_, unknown) = parse_effective_vm_flags(args, effective_vm_args)?;
    report_unrecognized_vm_flags(&unknown).map_err(|e| DaemonError::usage(e.to_string()))?;
    resolve_atom_limit(args, effective_vm_args).map(|_| ())
}

fn parse_effective_vm_flags(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<(dreamvm_config::VmFlags, Vec<String>), DaemonError> {
    let flags = args.effective_flags(effective_vm_args)?;
    let synthetic = flags.combined_runtime_vm_args();
    dreamvm_config::parse_vm_flags_checked(&synthetic)
        .map_err(|error| DaemonError::emulator_flag(error.to_string()))
}

/// `+t`, validated like `erl_init.c` (`bad atom table size`).
fn resolve_atom_limit(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<dreamvm_core_word::AtomLimit, DaemonError> {
    use dreamvm_core_word::AtomLimit;

    let (vm_flags, _) = parse_effective_vm_flags(args, effective_vm_args)?;
    match vm_flags.atom_table_size {
        None => Ok(AtomLimit::DEFAULT),
        Some(requested) => AtomLimit::from_request(requested).ok_or_else(|| {
            DaemonError::emulator_flag(format!(
                "bad atom table size {requested}; expected {}..={}",
                AtomLimit::MIN_REQUEST,
                AtomLimit::MAX_REQUEST
            ))
        }),
    }
}

/// `+P` or `[scheduler] max_processes`, already range-checked by `dreamvm-config`.
fn resolve_process_limit(
    requested: Option<u64>,
) -> Result<dreamvm_core_actor::ProcessLimit, DaemonError> {
    use dreamvm_core_actor::ProcessLimit;

    match requested {
        None => Ok(ProcessLimit::DEFAULT),
        Some(requested) => ProcessLimit::from_request(requested).ok_or_else(|| {
            DaemonError::emulator_flag(format!(
                "bad number of processes {requested}; expected {}..={}",
                ProcessLimit::MIN_REQUEST,
                ProcessLimit::MAX_REQUEST
            ))
        }),
    }
}

type ShimMfa = (Atom, Atom, Vec<EtfTerm>);

fn startup_flags_follow(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<bool, DaemonError> {
    let entries = collect_shim_entries(args, effective_vm_args)?;
    Ok(!shim_entries_to_mfas(&entries)?.is_empty())
}

fn collect_shim_entries(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<Vec<(String, Vec<String>)>, DaemonError> {
    let mut s_entries: Vec<(String, Vec<String>)> = Vec::new();
    let flags = args.effective_flags(effective_vm_args)?;
    if let Some(parsed) = &flags.vm_args {
        for flag in &parsed.flags {
            if matches!(
                flag.name.as_str(),
                "-s" | "-run" | "-S" | "-eval" | "-noshell"
            ) {
                s_entries.push((flag.name.clone(), flag.args.clone()));
            }
        }
    }
    for flag in &flags.inline.flags {
        if matches!(
            flag.name.as_str(),
            "-s" | "-run" | "++S" | "-eval" | "-noshell"
        ) {
            let kind = if flag.name == "++S" { "-S" } else { &flag.name };
            s_entries.push((kind.to_owned(), flag.args.clone()));
        }
    }
    Ok(s_entries)
}

fn shim_entries_to_mfas(entries: &[(String, Vec<String>)]) -> Result<Vec<ShimMfa>, DaemonError> {
    let mut mfas = Vec::new();
    for (flag, raw_args) in entries {
        match flag.as_str() {
            "-noshell" => {}
            "-eval" => {
                let expr = raw_args.join(" ");
                let expr_atom =
                    Atom::from_utf8(b"dreamvm_boot_driver").expect("dreamvm_boot_driver is ascii");
                let eval_atom = Atom::from_utf8(b"eval").expect("eval is ascii");
                mfas.push((
                    expr_atom,
                    eval_atom,
                    vec![EtfTerm::Binary(expr.into_bytes())],
                ));
            }
            "-s" => mfas.extend(s_flag_to_mfa(raw_args)?),
            "-run" => mfas.extend(run_flag_to_mfa(raw_args)?),
            "-S" => mfas.push(terminal_s_flag_to_mfa(raw_args)?),
            _ => {}
        }
    }
    Ok(mfas)
}

fn shim_atom(flag: &str, token: &str) -> Result<Atom, DaemonError> {
    Atom::from_utf8(token.as_bytes()).map_err(|error| {
        DaemonError::usage(format!(
            "{flag} argument {token:?} is not a valid atom: {error}"
        ))
    })
}

fn s_flag_to_mfa(raw_args: &[String]) -> Result<Option<ShimMfa>, DaemonError> {
    if raw_args.is_empty() {
        return Ok(None);
    }
    let module = shim_atom("-s", &raw_args[0])?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-s", name)?,
        None => Atom::from_utf8(b"start").expect("static atom"),
    };
    let extra: &[String] = raw_args.get(2..).unwrap_or(&[]);
    if extra.is_empty() {
        Ok(Some((module, function, vec![])))
    } else {
        let atom_list: Vec<EtfTerm> = extra
            .iter()
            .map(|s| shim_atom("-s", s).map(EtfTerm::Atom))
            .collect::<Result<_, _>>()?;
        let arg = EtfTerm::List {
            elements: atom_list,
            tail: Box::new(EtfTerm::Nil),
        };
        Ok(Some((module, function, vec![arg])))
    }
}

fn run_flag_to_mfa(raw_args: &[String]) -> Result<Option<ShimMfa>, DaemonError> {
    if raw_args.is_empty() {
        return Ok(None);
    }
    let module = shim_atom("-run", &raw_args[0])?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-run", name)?,
        None => Atom::from_utf8(b"start").expect("static atom"),
    };
    let args: Vec<EtfTerm> = if raw_args.len() >= 3 {
        let arg_strings: Vec<EtfTerm> = raw_args
            .get(2..)
            .unwrap_or(&[])
            .iter()
            .map(|value| etf_charlist(value))
            .collect();
        vec![EtfTerm::List {
            elements: arg_strings,
            tail: Box::new(EtfTerm::Nil),
        }]
    } else {
        vec![]
    };
    Ok(Some((module, function, args)))
}

fn etf_charlist(value: &str) -> EtfTerm {
    EtfTerm::List {
        elements: value
            .chars()
            .map(|codepoint| {
                let codepoint = codepoint as u32;
                if codepoint <= u8::MAX as u32 {
                    EtfTerm::SmallInteger(codepoint as u8)
                } else {
                    EtfTerm::Integer(codepoint as i32)
                }
            })
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn terminal_s_flag_to_mfa(raw_args: &[String]) -> Result<ShimMfa, DaemonError> {
    let Some(module) = raw_args.first() else {
        return Err(DaemonError::usage(
            "the -S option must be followed by at least a module to start, such as \
             `-S Module` or `-S Module Function` to start with a function",
        ));
    };
    let module = shim_atom("-S", module)?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-S", name)?,
        None => Atom::from_utf8(b"start").expect("static atom"),
    };
    let elements = raw_args
        .get(2..)
        .unwrap_or(&[])
        .iter()
        .map(|value| {
            let value = if value == "\\--" {
                "--"
            } else {
                value.as_str()
            };
            etf_charlist(value)
        })
        .collect();

    Ok((
        module,
        function,
        vec![EtfTerm::List {
            elements,
            tail: Box::new(EtfTerm::Nil),
        }],
    ))
}

fn selected_custom_user<'a>(
    flags: impl DoubleEndedIterator<Item = (&'a str, &'a [String])> + Clone,
) -> Option<&'a str> {
    let detached = flags.clone().any(|(name, _)| name == "detached");
    flags
        .rev()
        .find_map(|(name, values)| match (name, values) {
            ("user", [module]) => Some(Some(module.as_str())),
            ("oldshell", []) if !detached => Some(None),
            ("nouser" | "noshell" | "noinput", []) | ("master", [_]) => Some(None),
            _ => None,
        })
        .flatten()
}

/// Maps a VM halt to the process exit code. A halt that carried a crash-dump slogan prints it
/// and writes the dump first, as `erlang:halt(Slogan)` does.
pub(crate) fn halt_code_for_exit(vm: &CoreVm, code: i32) -> u8 {
    if let Some(slogan) = vm.code_server().take_halt_slogan() {
        write_halt_crashdump(&slogan);
    }
    if code < 0 { 1 } else { code as u8 }
}
