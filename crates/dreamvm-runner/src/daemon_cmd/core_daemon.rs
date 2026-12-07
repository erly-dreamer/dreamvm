//! `VmIsolate` sole-authority daemon and `erl` runtime driver.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[cfg(feature = "distribution")]
use dreamvm_cluster::NodeStartOptions;
use dreamvm_core_code::{
    CodePath, CodePathSources, EMBEDDED_OTP_ROOT, EmbeddedArchive, RuntimeBundle, vm_args_code_dirs,
};
use dreamvm_host_runtime::config::{SchedulerConfig, SchedulerCountOp, VmConfig};
use dreamvm_host_runtime::core_vm::VmIsolate;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName};

#[cfg(feature = "distribution")]
use super::dist_bringup::DistBringup;
use super::*;
use crate::core_engine::{
    CoreDistAttachment, CoreEngineMode, CoreVmLimits, build_core_vm_configured_with_jit_grace,
    build_core_vm_from_boot_snapshot, install_core_vm_subsystems,
};

const ERROR_RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

fn abort_and_join_task(
    runtime: &tokio::runtime::Runtime,
    handle: Option<tokio::task::JoinHandle<()>>,
) {
    if let Some(handle) = handle {
        handle.abort();
        let _ = runtime.block_on(handle);
    }
}

struct ForegroundTasks<'a> {
    readiness: tokio::task::JoinHandle<()>,
    jit_grace: Option<tokio::task::JoinHandle<()>>,
    health_ready: &'a ReadyFlag,
    health_listener: Option<tokio::task::JoinHandle<()>>,
}

/// Runs the blocking foreground VM wait and unconditionally executes terminal
/// daemon teardown (aborting background tasks, clearing `/readyz`, emitting
/// `STOPPING=1`, running the shutdown drain, and stopping the health listener)
/// whether the wait returns `Ok` or `Err`.
fn run_foreground_wait_with_teardown<C, W, S>(
    runtime: &tokio::runtime::Runtime,
    ctx: &mut C,
    tasks: ForegroundTasks<'_>,
    wait: W,
    on_stopping: S,
) -> Result<Option<i32>, DaemonError>
where
    W: FnOnce(&mut C) -> Result<Option<i32>, DaemonError>,
    S: FnOnce(&mut C, &Result<Option<i32>, DaemonError>),
{
    let wait_result = wait(ctx);
    tasks.health_ready.set_not_ready();
    abort_and_join_task(runtime, Some(tasks.readiness));
    abort_and_join_task(runtime, tasks.jit_grace);
    tasks.health_ready.set_not_ready();
    sd_notify_stopping();
    on_stopping(ctx, &wait_result);
    abort_and_join_task(runtime, tasks.health_listener);
    wait_result
}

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
                runtime.shutdown_timeout(ERROR_RUNTIME_SHUTDOWN_TIMEOUT);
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

/// OTP's `net_kernel:create_name/3` bare-name refusal with DREAM's hint
/// appended, naming what this host is missing for the refused domain.
fn bare_name_refusal_message(
    name: &str,
    refusal: dreamvm_host_runtime::config::BareNameHostError,
) -> String {
    let word = refusal.otp_name_domain_word();
    let hint = match refusal {
        dreamvm_host_runtime::config::BareNameHostError::Short => format!(
            "this host has no hostname; set the host's hostname, or pass an explicit \
             {name}@host."
        ),
        dreamvm_host_runtime::config::BareNameHostError::Long => format!(
            "a long node name needs a hostname and resolver domain, and this host is \
             missing one. Set `domain` in resolv.conf, give the host an FQDN, or pass \
             an explicit {name}@host."
        ),
    };
    format!("Can't set {word} node name!\nPlease check your configuration\n({hint})")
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
        && dreamvm_host_runtime::config::node_name_contradicts_domain(name, config.node_name_mode)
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
                return Err(DaemonError::exception(bare_name_refusal_message(
                    name, refusal,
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

    // Compatibility tool launches (`erl`, `elixir`, `mix`, `iex`, `elixirc`,
    // etc.) always default `-progname` to `erl`, matching stock `bin/erl` /
    // `bin/elixir`, even when `PROGNAME` is inherited from the parent
    // environment so `peer`/`slave` always start `erl` rather than `mix`.
    let default_progname = if launch_state.erlexec_prepared {
        "erl".to_owned()
    } else {
        vm_program_name()
    };
    let environment = build_beam_environment(args.beam_env, &args.beam_env_set)?;
    for (name, value) in launch_state.native_env.drain(..) {
        environment.put(name, value);
    }
    let _self_tool_commands =
        expose_self_tool_commands(&environment, args.beam_env, &default_progname)
            .map_err(DaemonError::load)?;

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

    let (code_path, otp_root_str, elixir_present) = build_core_daemon_code_path(
        &args,
        &config,
        effective_vm_args,
        release_layout.is_some(),
        &bundle,
        &env_tuples,
    )?;

    let SchedulerCounts {
        total: scheduler_total,
        online: scheduler_online,
        dirty_cpu_total,
        dirty_cpu_online,
    } = resolve_scheduler_counts(&config.scheduler)?;

    let (vm_flags, _) = parse_effective_vm_flags(&args, effective_vm_args)?;
    let limits = CoreVmLimits {
        process: resolve_process_limit(config.scheduler.max_processes)?,
        atom: resolve_atom_limit(&args, effective_vm_args, config.scheduler.max_atoms)?,
        slice_policy: crate::core_engine::core_slice_policy_from_config(
            config.scheduler.slice_reductions,
        ),
        max_memory: config.scheduler.max_memory,
    };
    // `dreamvm daemon` is the launcher; the `erl`-family tools arrive with erlexec's flags.
    let daemon = !launch_state.erlexec_prepared;
    let async_threads = resolved_async_threads(
        &args,
        effective_vm_args,
        config.scheduler.async_threads,
        daemon,
        config.node.is_some(),
    )?;
    let jit_startup_grace = launch_state
        .elixir_cli_startup
        .then(|| Arc::new(AtomicBool::new(true)));
    let bindir = boot_bindir(&otp_root_str, &bundle);
    let CoreInitArgs {
        mut boot_args,
        peer_cookies,
        is_hidden,
    } = assemble_core_init_args(
        &args,
        effective_vm_args,
        &otp_root_str,
        bindir.clone(),
        release_layout.as_ref(),
        daemon && !args.shell,
        &default_progname,
        &config,
    )?;

    let otp_level = super::config::effective_otp_logger_level(
        &args,
        release_layout.as_ref(),
        effective_vm_args,
        launch_state.loaded_sys_config.as_deref(),
    )?;
    let mut start_apps: Vec<String> = Vec::new();
    for app in config.boot.start_apps.iter().chain(&args.start) {
        if !start_apps.contains(app) {
            start_apps.push(app.clone());
        }
    }

    let unicode_stdio = dreamvm_host_runtime::core_vm::host_locale_is_utf8();
    let mut cached_boot: Option<boot_cache::BootCacheSelection> = None;
    let mut restored_image: Option<dreamvm_host_runtime::core_vm::PrevalidatedBootImage> = None;
    if config.node.is_none() && config.dist.epmd.is_none() && config.dist.erl_dist_port.is_none() {
        let mut candidate_boot_args = boot_args.clone();
        if otp_level.as_deref().unwrap_or("notice") != config.logging.level {
            insert_before_start_flags(
                &mut candidate_boot_args,
                &[
                    "-kernel".to_owned(),
                    "logger_level".to_owned(),
                    config.logging.level.clone(),
                ],
            );
        }
        let mut flag = vec![
            "-s".to_owned(),
            "dreamvm_boot".to_owned(),
            if daemon { "daemon" } else { "start" }.to_owned(),
        ];
        flag.extend(start_apps.iter().cloned());
        insert_before_start_flags(&mut candidate_boot_args, &flag);
        candidate_boot_args.splice(0..0, code_server_path_groups(&config.code_paths, &bundle));

        if let Some(sel) = boot_cache::select_boot_cache(
            &args,
            &launch_state,
            &config,
            release_layout.as_ref(),
            effective_vm_args,
            &vm_flags,
            &env_tuples,
            &bundle,
            &bindir,
            &candidate_boot_args,
            unicode_stdio,
        ) {
            if let Some(img) = boot_cache::try_load_cached_snapshot(&sel.cache_dir, &sel.snap_path)
            {
                restored_image = Some(img);
                cached_boot = Some(sel);
            } else if let Some(img) = capture_standard_boot_snapshot(
                sel.profile,
                &bundle,
                unicode_stdio,
                &sel.capture_boot_args,
            ) {
                boot_cache::store_cached_snapshot(&sel.cache_dir, &sel.snap_path, &img.to_bytes());
                restored_image = Some(img);
                cached_boot = Some(sel);
            }
        }
    }

    let mut vm = if let Some(ref image) = restored_image {
        build_core_vm_from_boot_snapshot(
            image,
            mode,
            scheduler_total,
            scheduler_online,
            limits,
            std::sync::Arc::clone(&environment),
            jit_startup_grace.clone(),
        )
        .map_err(DaemonError::load)?
    } else {
        build_core_vm_configured_with_jit_grace(
            mode,
            scheduler_total,
            scheduler_online,
            limits,
            std::sync::Arc::clone(&environment),
            jit_startup_grace.clone(),
        )
        .map_err(DaemonError::load)?
    };
    seed_vm_settings(vm.vm_context().settings(), &vm_flags);
    vm.dir()
        .set_dirty_cpu_schedulers(dirty_cpu_total, dirty_cpu_online);
    vm.dir().set_dirty_io_schedulers(config.dirty_io_schedulers);
    vm.dir().set_async_threads(async_threads);
    if let Some(ets_quota) = config.scheduler.max_ets_tables_quota {
        #[cfg(feature = "ets")]
        vm.ets_registry().set_max_tables(ets_quota);
    }
    if let Some(ets_limit) = resolve_effective_ets_limit(&args, &vm_flags, &config) {
        vm.dir().set_ets_limit(ets_limit as usize);
    }
    if let Some(port_max) = resolve_effective_port_limit(&args, &vm_flags, &config) {
        #[cfg(feature = "ports")]
        vm.port_host().set_max_ports(port_max);
        vm.dir().set_port_limit(port_max);
    }
    if let Some(bytes) = vm_flags.dist_buf_busy_limit {
        vm.dir().set_dist_buf_busy_limit(bytes as usize);
    }
    // `+D` turns debugger support on; `+Dibpl` sets line-breakpoint
    // instrumentation for modules loaded from then on (`erl_init.c`).
    let debugger = &vm.code_server().debugger;
    if vm_flags.debugger_enabled {
        debugger.enable();
    }
    if let Some(line_breakpoints) = vm_flags.debugger_line_breakpoints {
        debugger.set_line_breakpoints(line_breakpoints);
    }
    vm.configure_code_path(code_path.clone());

    let tokio_handle = runtime.handle().clone();
    let break_mode = vm_flags.break_mode;
    // Set by `SIGTERM` or `SIGINT` to end the serve loop (or cancel pre-boot cleanly).
    let stop_flag = Arc::new(AtomicBool::new(false));
    set_boot_sigterm(BootSigterm {
        code_server: Arc::downgrade(&vm.code_server()),
        boot_stop: Arc::clone(&stop_flag),
        dir: Arc::downgrade(vm.dir()),
        unreceived: if daemon {
            UnreceivedSigterm::Stop {
                stop_flag: Arc::clone(&stop_flag),
                dir: Arc::downgrade(vm.dir()),
            }
        } else {
            UnreceivedSigterm::Drop
        },
    });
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
                    code: vm.code_server_view(),
                    #[cfg(feature = "ets")]
                    ets: Arc::clone(vm.ets_registry()),
                    #[cfg(feature = "ports")]
                    ports: Arc::clone(vm.port_host()),
                };
                (
                    Vec::new(),
                    break_handler::install(owner, break_mode, vm_view),
                )
            }
        }
        None => (Vec::new(), None),
    };

    let mut epmd_port_override: Option<u16> = None;

    #[cfg(feature = "distribution")]
    let hooks = {
        let bringup = DistBringup::new(
            config.clone(),
            args.listen_port,
            peer_cookies,
            Arc::clone(vm.atoms()),
            Arc::clone(&vm.code_server().nodes),
            Arc::clone(vm.dir()),
            vm.code_server_view(),
        );
        if let Some(ref qualified_name) = config.node {
            let kernel_dist_listen_false = matches!(
                dreamvm_host_runtime::config::kernel_env_value(&env_tuples, "dist_listen"),
                Some(EtfTerm::Atom(a)) if a.as_str() == "false"
            );
            let init_groups = init_flag_groups(&boot_args).0;
            if kernel_dist_listen_false && !init_groups.iter().any(|(k, _)| k == "dist_listen") {
                insert_before_start_flags(
                    &mut boot_args,
                    &["-dist_listen".to_owned(), "false".to_owned()],
                );
            }
            let dist_listen = match init_groups.iter().find(|(k, _)| k == "dist_listen") {
                Some((_, groups)) => !groups
                    .first()
                    .and_then(|g| g.first())
                    .is_some_and(|v| v == "false"),
                None => !kernel_dist_listen_false,
            };
            if dist_listen {
                let (net_ticktime, tick_intensity) = kernel_tick_options(&env_tuples);
                // As OTP's `net_kernel:init/1` decides, only `erl_epmd` registers with an
                // EPMD; `-no_epmd` (or `epmd_mode = "none"`) leaves it out of `net_sup`.
                let erl_epmd = config.dist.epmd_mode
                    != dreamvm_host_runtime::config::EpmdMode::None
                    && config.dist.effective_epmd_module() == "erl_epmd"
                    && !init_groups.iter().any(|(key, _)| key == "no_epmd");
                let prepared = runtime.block_on(bringup.prepare(&NodeStartOptions {
                    qualified_name: qualified_name.clone(),
                    hidden: is_hidden,
                    net_ticktime,
                    tick_intensity,
                    listen: true,
                    erl_epmd,
                }))?;
                if let Some(lease) = &prepared.epmd_lease
                    && lease.address().port() != 4369
                {
                    epmd_port_override = Some(lease.address().port());
                }
                install_core_vm_subsystems(
                    &vm,
                    CoreDistAttachment::Boot {
                        prepared,
                        longnames: config.node_name_mode.is_long(),
                        bringup: Arc::new(bringup),
                    },
                    Some(tokio_handle.clone()),
                    &config.logging,
                )
            } else {
                install_core_vm_subsystems(
                    &vm,
                    CoreDistAttachment::OnDemand(Arc::new(bringup)),
                    Some(tokio_handle.clone()),
                    &config.logging,
                )
            }
        } else {
            install_core_vm_subsystems(
                &vm,
                CoreDistAttachment::OnDemand(Arc::new(bringup)),
                Some(tokio_handle.clone()),
                &config.logging,
            )
        }
    };
    #[cfg(not(feature = "distribution"))]
    let _hooks = {
        let _ = (&peer_cookies, is_hidden, &mut epmd_port_override);
        if config.node.is_some() {
            return Err(DaemonError::usage(
                "distributed node startup requires Cargo feature `distribution`",
            ));
        }
        install_core_vm_subsystems(
            &vm,
            CoreDistAttachment::Unavailable,
            Some(tokio_handle.clone()),
            &config.logging,
        )
    };

    // OTP's `erl_epmd` finds EPMD through the `-epmd_port` init flag
    // (`erl_epmd:get_epmd_port/0`), which erlexec adds from `ERL_EPMD_PORT`
    // (`erts/etc/common/erlexec.c`, `add_epmd_port/0`). It takes a fixed listen
    // port without EPMD from `-erl_epmd_port` (`erl_epmd_node_listen_port/0`),
    // which is how DREAM's `ERL_DIST_PORT` extension (no erlexec counterpart)
    // reaches it.
    let epmd_port = epmd_port_override.or(config.dist.epmd.map(|addr| addr.port()));
    let derived = [
        ("epmd_port", epmd_port),
        ("erl_epmd_port", config.dist.erl_dist_port),
    ];
    for (key, port) in derived {
        if let Some(port) = port
            && !init_flag_groups(&boot_args).0.iter().any(|(k, _)| k == key)
        {
            insert_before_start_flags(&mut boot_args, &[format!("-{key}"), port.to_string()]);
        }
    }
    if config.dist.epmd_mode == dreamvm_host_runtime::config::EpmdMode::None
        && config.node.is_some()
        && !init_flag_groups(&boot_args)
            .0
            .iter()
            .any(|(k, _)| k == "no_epmd")
    {
        insert_before_start_flags(&mut boot_args, &["-no_epmd".to_owned()]);
    }
    // Kernel starts `net_sup` only from the `-name` / `-sname` init flag
    // (`erl_distribution:start_link/0`), so a name configured another way
    // (`--name`, `DREAMVM_NODE`, `dreamvm.toml`) reaches it as that flag. Its
    // `net_kernel` then exists while `kernel_config` waits for `sync_nodes_*`.
    if let Some(node) = &config.node
        && !init_flag_groups(&boot_args)
            .0
            .iter()
            .any(|(key, _)| key == "name" || key == "sname")
    {
        let flag = if config.node_name_mode.is_long() {
            "-name"
        } else {
            "-sname"
        };
        insert_before_start_flags(&mut boot_args, &[flag.to_owned(), node.clone()]);
    }
    // DREAM's own settings reach OTP as boot arguments. An explicit DREAM log level
    // (`--log-level`, `DREAMVM_LOG_LEVEL`, `dreamvm.toml`) overrides OTP's sources the way a
    // command-line `-kernel logger_level` overrides `-config`.
    if otp_level.as_deref().unwrap_or("notice") != config.logging.level {
        insert_before_start_flags(
            &mut boot_args,
            &[
                "-kernel".to_owned(),
                "logger_level".to_owned(),
                config.logging.level.clone(),
            ],
        );
    }
    // DREAM's boot extensions run after OTP's boot script, before the command line's own
    // `-s`, `-run` and `-eval` instructions: `dreamvm_boot` starts the `dreamvm.toml [project]
    // start_apps` and `--start` applications, and for `dreamvm daemon` adds the
    // `dream_ring_buffer` logger handler. An `erl`-family tool's log output stays OTP's.
    let mut flag = vec![
        "-s".to_owned(),
        "dreamvm_boot".to_owned(),
        if daemon { "daemon" } else { "start" }.to_owned(),
    ];
    flag.extend(start_apps.iter().cloned());
    insert_before_start_flags(&mut boot_args, &flag);
    boot_args.splice(0..0, code_server_path_groups(&config.code_paths, &bundle));

    let seeds: Vec<NodeName> = config
        .cluster
        .seed_nodes
        .iter()
        .map(|name| {
            NodeName::parse(name)
                .map_err(|e| DaemonError::usage(format!("invalid cluster seed node {name:?}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let health_ready = ReadyFlag::new();
    let health_listener = if config.health.enabled
        && let Some(bind_addr) = config.health.bind
    {
        let ready_clone = health_ready.clone();
        let handle = tokio_handle.spawn(async move {
            if let Err(e) = serve_health_probe(bind_addr, ready_clone, None).await {
                tracing::warn!(
                    bind = %bind_addr,
                    err = %e,
                    "health probe failed to bind; continuing without health endpoints"
                );
            }
        });
        daemon_note!("dreamvm daemon: health probe binding on {bind_addr}");
        Some(handle)
    } else {
        None
    };

    // An Elixir VM finds the public `DreamVM` modules whichever Elixir it
    // runs (embedded archive, `DREAMVM_ELIXIR_ROOT`, `[toolchain] elixir_root`,
    // or `-elixir_root`); they load on first use, as `-pz` code does.
    let has_elixir_support = elixir_present
        || init_flag_groups(&boot_args)
            .0
            .iter()
            .any(|(flag, _)| flag == "elixir_root");
    if has_elixir_support {
        let ebin = dreamvm_host_runtime::add_elixir_support_path(
            &mut vm
                .code_path_handle()
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if let Some(ebin) = ebin {
            insert_before_start_flags(
                &mut boot_args,
                &["-pz".to_owned(), ebin.to_string_lossy().into_owned()],
            );
        }
    }
    if stop_flag.load(std::sync::atomic::Ordering::Acquire) {
        abort_and_join_task(runtime, health_listener);
        #[cfg(feature = "distribution")]
        {
            let _ = runtime.block_on(hooks.node.finish_shutdown());
        }
        return Ok(EXIT_SUCCESS);
    }
    let (init_flags, plain_args) = init_flag_groups(&boot_args);
    vm.set_init_args(init_flags, plain_args);
    if let Some(sel) = cached_boot {
        let raw_flags_etf = boot_cache::raw_flags_to_etf(&sel.parsed.raw_flags);
        let plain_bins_etf = boot_cache::plain_args_to_etf(&sel.parsed.plain_args);
        match sel.profile {
            boot_cache::BootCacheProfile::Elixir => {
                let eval_plan = eval_cache::plan_elixir_eval_cache(&bundle, &sel.parsed.plain_args);
                let eval_etf = eval_cache::eval_plan_to_etf(eval_plan);
                let _ = vm.spawn_background_beam_mfa(
                    "dreamvm_boot",
                    "run_cached_elixir",
                    &[raw_flags_etf, plain_bins_etf, eval_etf],
                );
            }
            boot_cache::BootCacheProfile::Otp => {
                let user_instructions = sel.parsed.start_instructions.get(1..).unwrap_or(&[]);
                let instrs_etf = boot_cache::erl_instructions_to_etf(user_instructions);
                let _ = vm.spawn_background_beam_mfa(
                    "dreamvm_boot",
                    "run_cached_erl",
                    &[raw_flags_etf, plain_bins_etf, instrs_etf],
                );
            }
        }
    } else {
        prewarm_boot_and_elixir_modules(
            &vm,
            &code_path,
            &otp_root_str,
            &boot_args,
            launch_state.elixir_cli_startup
                && effective_vm_args.is_none()
                && config.code_paths.is_empty(),
        );
        if let Err((used, limit)) = vm.check_memory_limit() {
            abort_and_join_task(runtime, health_listener);
            return Err(DaemonError::load(format!(
                "boot: VM memory usage ({used} bytes) exceeds configured max_memory limit ({limit} bytes)"
            )));
        }
        if let Err(e) = vm.boot_through_init(&boot_args) {
            abort_and_join_task(runtime, health_listener);
            return Err(DaemonError::load(format!("boot: {e}")));
        }
        if let Err((used, limit)) = vm.check_memory_limit() {
            abort_and_join_task(runtime, health_listener);
            return Err(DaemonError::load(format!(
                "boot: VM memory usage ({used} bytes) exceeds configured max_memory limit ({limit} bytes)"
            )));
        }
    }

    if config.node.is_none() {
        if std::env::var("RELEASE_DISTRIBUTION").as_deref() == Ok("none") {
            daemon_enote!("note: RELEASE_DISTRIBUTION=none; running non-distributed");
        } else {
            daemon_enote!("note: no node name configured; running non-distributed");
        }
    }

    // 9. Serve-loop setup: the SIGTERM/SIGINT handoff, the JIT startup grace,
    // and the readiness task, which waits for boot, dials cluster seeds, and
    // publishes readiness. Steady state begins at the park below.
    // The erl launchers' SIGINT belongs to the break handler.
    let interrupt = vm
        .os_signals()
        .filter(|_| daemon)
        .and_then(|owner| trap_interrupt(owner, &stop_flag, vm.dir()));
    // Readiness follows OTP's boot: `dreamvm_boot` records when its applications run and
    // `init` reports `started`. Boot lasts until then, kernel's `erl_signal_server` included.
    let boot_code_server = vm.code_server();
    let jit_grace_task = jit_startup_grace.map(|grace| {
        let grace_cs = Arc::clone(&boot_code_server);
        tokio_handle.spawn(async move {
            for _ in 0..30 {
                if grace_cs.boot_started() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            grace.store(false, std::sync::atomic::Ordering::Release);
        })
    });
    #[cfg(feature = "distribution")]
    let node_hooks = Arc::clone(&hooks.node);
    let readiness_flag = health_ready.clone();
    let mut reprovided_config_fds = std::mem::take(&mut launch_state.reprovided_config_fds);
    let readiness = tokio_handle.spawn(async move {
        while !boot_code_server.boot_started() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // OTP's `application_controller` already read and cached `-configfd`
        // during boot (via `init:set_configfd/2`), and `prim_file` duplicated
        // the descriptor via `F_DUPFD_CLOEXEC`. Release the raw pipe read ends
        // now so they do not stay open for the lifetime of the daemon.
        reprovided_config_fds.clear();
        if daemon {
            for app in &start_apps {
                daemon_note!("dreamvm daemon: started application {app}");
            }
        }
        #[cfg(feature = "distribution")]
        let node = node_hooks.node().filter(|_| !seeds.is_empty());
        #[cfg(feature = "distribution")]
        if let Some(node) = &node {
            daemon_note!(
                "dreamvm daemon: cluster seeds {seeds:?} (dial-on-boot + periodic reconnect)"
            );
            for seed in &seeds {
                if *seed != node.local_name() {
                    let _ = node.connect_node(seed).await;
                }
            }
        }
        #[cfg(not(feature = "distribution"))]
        let _ = &seeds;
        readiness_flag.set_ready();
        sd_notify_ready();
        tokio::time::sleep(Duration::from_millis(500)).await;
        boot_code_server.clear_prelowered_modules();
        #[cfg(feature = "distribution")]
        if let Some(node) = node {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            loop {
                interval.tick().await;
                for seed in &seeds {
                    if *seed != node.local_name() && !node.is_connected(seed) {
                        let _ = node.connect_node(seed).await;
                    }
                }
            }
        }
    });

    let mut exit_code = EXIT_SUCCESS;
    // Foreground wait: park the scheduler until `erlang:halt` / `init:stop` or
    // SIGTERM / SIGINT, then run the teardown below. The readiness task may
    // still be waiting for boot when the park begins; the teardown joins it.
    let _ = run_foreground_wait_with_teardown(
        runtime,
        &mut vm,
        ForegroundTasks {
            readiness,
            jit_grace: jit_grace_task,
            health_ready: &health_ready,
            health_listener,
        },
        |vm| {
            vm.park_daemon_until_halt_or_stop(&stop_flag)
                .map_err(|e| DaemonError::load(e.to_string()))
        },
        |vm, res| {
            drop(interrupt);
            if let Ok(halt_res) = res {
                exit_code = match halt_res {
                    Some(code) => halt_code_for_exit(vm, *code),
                    None => EXIT_SUCCESS,
                };
            }
            #[cfg(feature = "distribution")]
            if let Some(embedded) = runtime.block_on(hooks.node.finish_shutdown()) {
                // The shutdown outcome says a runtime ran and whether it owned
                // the embedded EPMD; peers are always closed, and whether a
                // registration with an external EPMD existed is not reported,
                // so the note claims only both of those.
                let epmd_shutdown_note = if embedded {
                    " + embedded EPMD stopped"
                } else {
                    ""
                };
                let shutdown_msg =
                    format!("dreamvm daemon: shutdown complete (peers closed{epmd_shutdown_note})");
                daemon_note!("{shutdown_msg}");
            } else {
                daemon_note!("dreamvm daemon: shutdown complete");
            }
            #[cfg(not(feature = "distribution"))]
            daemon_note!("dreamvm daemon: shutdown complete");
        },
    )?;

    Ok(exit_code)
}

/// The boot node's tick settings, completed from the `kernel` environment exactly as
/// `net_kernel:make_init_opts/1` does (`lib/kernel/src/net_kernel.erl:922`): the tick time
/// in milliseconds rounded up to a multiple of the intensity.
#[cfg(feature = "distribution")]
fn kernel_tick_options(env_tuples: &[EnvTuple]) -> (Duration, u32) {
    let integer = |key: &str| match dreamvm_host_runtime::config::kernel_env_value(env_tuples, key)
    {
        Some(EtfTerm::Integer(n)) => Some(i64::from(*n)),
        Some(EtfTerm::SmallInteger(n)) => Some(i64::from(*n)),
        _ => None,
    };
    let ticktime_ms: u64 = match integer("net_ticktime") {
        Some(n) if n < 1 => 1000,
        Some(n) => (n as u64).saturating_mul(1000),
        None => 60_000,
    };
    let intensity: u32 = match integer("net_tickintensity") {
        Some(n) => n.clamp(4, 1000) as u32,
        None => 4,
    };
    let per = u64::from(intensity);
    let ticktime_ms = ticktime_ms.div_ceil(per).saturating_mul(per);
    (Duration::from_millis(ticktime_ms), intensity)
}

fn build_core_daemon_code_path(
    args: &DaemonArgs,
    config: &VmConfig,
    effective_vm_args: Option<&Path>,
    has_release_layout: bool,
    bundle: &RuntimeBundle,
    env_tuples: &[EnvTuple],
) -> Result<(CodePath, String, bool), DaemonError> {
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
        || dreamvm_host_runtime::config::kernel_env_value(env_tuples, "sync_nodes_timeout")
            .is_some()
        || bundle.has_otp();

    let explicit_root_storage = extract_root_from_args(args)?;
    let explicit_root = args.otp_root.as_deref().or_else(|| {
        explicit_root_storage
            .as_deref()
            .filter(|r| Path::new(r).join("bin").is_dir() || Path::new(r).join("lib").is_dir())
    });
    let configured_otp_source = explicit_root.is_some()
        || std::env::var_os("DREAMVM_OTP_ROOT").is_some_and(|v| !v.is_empty())
        || config.toolchain_otp_root.is_some()
        || bundle.has_otp();

    let otp_source = if configured_otp_source {
        Some(resolve_otp_source(
            args,
            config.toolchain_otp_root.as_deref(),
            bundle,
        )?)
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
        // A boot that needs OTP and finds none fails with the resolution error rather
        // than booting a VM with no `init` to run its start instructions.
        match resolve_otp_source(args, config.toolchain_otp_root.as_deref(), bundle) {
            Ok(source) => Some(source),
            Err(error) => Some(
                discover_otp_root_auto()
                    .map(OtpSource::OnDisk)
                    .ok_or(error)?,
            ),
        }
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

    let elixir_present = append_elixir_paths(
        &mut entries,
        config.toolchain_elixir_root.as_deref(),
        bundle,
    )?;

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
        "dreamvm daemon: code path = {} search-path entries (on-demand loading enabled)",
        path.get_path().len()
    );
    Ok((path, otp_root_str, elixir_present))
}

/// Install the per-VM settings the emulator flags select, as `erl_init.c`
/// fixes them at boot: `+W` (the `error_logger` warning map),
/// `+fnl`/`+fnu`/`+fna` with their `w|i|e` mode (filename encoding), and
/// `+pc` (the printable range the logging formatter honours).
fn seed_vm_settings(
    settings: &dreamvm_resources::vm_settings::VmSettings,
    flags: &dreamvm_host_runtime::config::VmFlags,
) {
    use dreamvm_resources::vm_settings::{
        FilenameWarningMode, NativeNameEncoding, PrintableRange, WarningMapMode,
    };
    if let Some(mode) = flags.warning_map {
        settings.set_warning_map(match mode {
            dreamvm_host_runtime::config::WarningMap::Warning => WarningMapMode::Warning,
            dreamvm_host_runtime::config::WarningMap::Info => WarningMapMode::Info,
            dreamvm_host_runtime::config::WarningMap::Error => WarningMapMode::Error,
        });
    }
    // `+fna` and no flag leave the encoding to the locale probe, OTP's
    // ERL_FILENAME_UNKNOWN resolution; macOS, Windows, and Android default to
    // UTF-8 without probing.
    match flags.filename_encoding {
        Some(dreamvm_host_runtime::config::FilenameEncoding::Latin1) => {
            settings.set_native_name_encoding(Some(NativeNameEncoding::Latin1));
        }
        Some(dreamvm_host_runtime::config::FilenameEncoding::Utf8) => {
            settings.set_native_name_encoding(Some(NativeNameEncoding::Utf8));
        }
        Some(dreamvm_host_runtime::config::FilenameEncoding::Auto) => {
            settings.set_native_name_encoding(None)
        }
        None => {
            if cfg!(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "android"
            )) {
                settings.set_native_name_encoding(Some(NativeNameEncoding::Utf8));
            }
        }
    }
    if let Some(mode) = flags.filename_warning_mode {
        settings.set_filename_warning_mode(Some(match mode {
            dreamvm_host_runtime::config::FilenameWarningMode::Warning => {
                FilenameWarningMode::Warning
            }
            dreamvm_host_runtime::config::FilenameWarningMode::Ignore => {
                FilenameWarningMode::Ignore
            }
            dreamvm_host_runtime::config::FilenameWarningMode::Error => FilenameWarningMode::Error,
        }));
    }
    if let Some(range) = flags.printable_range {
        settings.set_printable_range(match range {
            dreamvm_host_runtime::config::PrintableRange::Unicode => PrintableRange::Unicode,
            dreamvm_host_runtime::config::PrintableRange::Latin1 => PrintableRange::Latin1,
        });
    }
}

/// The launcher's init flags in OTP's `BootArgs` shape (`erl_init:start/2`): each flag
/// followed by its values, in command-line order, then `-extra` and the plain arguments.
struct CoreInitArgs {
    boot_args: Vec<String>,
    peer_cookies: Vec<(String, String)>,
    is_hidden: bool,
}

/// Give OTP's `auth` the cookie the host resolved.
///
/// `auth:init_cookie/0` reads only the flags and the home cookie file. When the
/// cookie came from anywhere else, its flag replaces every flag that sets this
/// node's own cookie. `-setcookie Node Cookie` names a peer's cookie and stays.
fn select_guest_cookie(pairs: &mut Vec<(String, Vec<String>)>, config: &VmConfig) {
    let winner = match (&config.cookie_source, &config.cookie) {
        (CookieSource::HomeFile | CookieSource::LaunchFlags, _) => return,
        (CookieSource::Disabled, _) => ("-nocookie".to_owned(), Vec::new()),
        (_, Some(cookie)) => ("-setcookie".to_owned(), vec![cookie.clone()]),
        (_, None) => return,
    };
    pairs.retain(|(name, values)| match name.as_str() {
        "-setcookie" => values.len() > 1,
        name => name != "-nocookie",
    });
    pairs.insert(0, winner);
}

#[allow(clippy::too_many_arguments)]
fn assemble_core_init_args(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    otp_root_str: &str,
    bindir: PathBuf,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    headless: bool,
    default_progname: &str,
    config: &VmConfig,
) -> Result<CoreInitArgs, DaemonError> {
    let mut pairs: Vec<(String, Vec<String>)> = Vec::new();
    let mut plain_args: Vec<String> = Vec::new();
    // A command-line `-S` (`++S`) ends the arguments, so it follows every flag
    // added below.
    let mut terminal_s: Option<Vec<String>> = None;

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
            // A `-S` from an environment source is an ordinary flag, which a later `--`
            // marks (`init:check/2` reads `-S` as a flag when one follows).
            match flag.name.as_str() {
                "++S" => terminal_s = Some(flag.args.clone()),
                "-S" => {
                    pairs.push(("-S".to_owned(), flag.args.clone()));
                    pairs.push(("--".to_owned(), Vec::new()));
                }
                _ => pairs.push((flag.name.clone(), flag.args.clone())),
            }
        }
    }

    select_guest_cookie(&mut pairs, config);

    let has_flag = |pairs: &[(String, Vec<String>)], key: &str| {
        pairs
            .iter()
            .any(|(name, _)| name.trim_start_matches(['-', '+']) == key)
    };
    // DREAM's own launch options name the boot script, its variables and the
    // configuration files that OTP's `erl` takes as `-boot`, `-boot_var` and `-config`.
    if !has_flag(&pairs, "boot")
        && let Some(boot) = &args.boot
    {
        pairs.push(("-boot".to_owned(), vec![boot_option_operand(boot)]));
    }
    let given_boot_vars = extract_boot_var_flags(
        &pairs
            .iter()
            .flat_map(|(name, values)| std::iter::once(name).chain(values))
            .cloned()
            .collect::<Vec<_>>(),
    );
    for pair in args.boot_var.as_chunks::<2>().0 {
        if !given_boot_vars
            .as_chunks::<2>()
            .0
            .iter()
            .any(|given| given[0] == pair[0])
        {
            pairs.push(("-boot_var".to_owned(), pair.to_vec()));
        }
    }
    let mut config_files: Vec<String> = args
        .sys_config
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if config_files.is_empty()
        && !has_flag(&pairs, "config")
        && let Some(layout) = release_layout
    {
        config_files.push(layout.sys_config.to_string_lossy().into_owned());
    }
    if !config_files.is_empty() {
        pairs.push(("-config".to_owned(), config_files));
    }

    // A daemon without `--shell` never reads its standard input: it boots as
    // `erl -noinput` does (erlexec records `-noshell -noinput`), so kernel's
    // `user_sup` starts `user_drv` without an Eshell that would halt the node
    // on end of input. An explicit user-control flag keeps its own selection.
    let explicit_user_mode = pairs.iter().any(|(name, _)| {
        matches!(
            name.trim_start_matches(['-', '+']),
            "user" | "nouser" | "noshell" | "noinput" | "oldshell" | "master"
        )
    });
    if headless && !explicit_user_mode {
        pairs.push(("-noshell".to_owned(), Vec::new()));
        pairs.push(("-noinput".to_owned(), Vec::new()));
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

    // OTP's `erl` script leads with `-root`, `-bindir` (`init:boot/1` requires exactly one),
    // `-progname` and `-home`.
    let mut leading: Vec<(String, Vec<String>)> = Vec::new();
    if !has_flag(&pairs, "root") {
        leading.push(("-root".to_owned(), vec![otp_root_str.to_owned()]));
    }
    if !has_flag(&pairs, "bindir") {
        leading.push((
            "-bindir".to_owned(),
            vec![bindir.to_string_lossy().into_owned()],
        ));
    }
    if !has_flag(&pairs, "progname") {
        leading.push(("-progname".to_owned(), vec![default_progname.to_owned()]));
    }
    if !has_flag(&pairs, "home")
        && let Some(home) = std::env::var_os("HOME")
    {
        leading.push((
            "-home".to_owned(),
            vec![home.to_string_lossy().into_owned()],
        ));
    }
    pairs.splice(0..0, leading);

    let is_hidden = has_flag(&pairs, "hidden");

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

    let mut boot_args = Vec::new();
    for (name, values) in pairs {
        if name.starts_with('-') {
            boot_args.push(name);
            boot_args.extend(values);
        }
    }
    // After `-extra`, OTP's launcher passes even `-S` as plain arguments, in its
    // own spelling.
    let terminal_flag = if plain_args.is_empty() { "-S" } else { "++S" };
    if !plain_args.is_empty() {
        boot_args.push("-extra".to_owned());
        boot_args.extend(plain_args);
    }
    if let Some(arguments) = terminal_s {
        boot_args.push(terminal_flag.to_owned());
        boot_args.extend(arguments);
    }

    Ok(CoreInitArgs {
        boot_args,
        peer_cookies,
        is_hidden,
    })
}

/// `init:boot/1` arguments for `dreamvm run`, which boots OTP without a shell or `.erlang`,
/// or `None` without an OTP runtime to boot. Its code path reaches OTP's code server as
/// `erl -pa`/`-pz` would put it: `pa` first, in order, then `dreamvm.toml` `[project] code_paths` and
/// the bundled ebins, then OTP, then `pz`. The last start instruction runs the entry
/// function where `init` runs `-run` and `-eval` (`dreamvm_boot:run_entry/0`).
#[cfg(feature = "cli")]
pub(crate) fn run_boot_args(
    bundle: &RuntimeBundle,
    config_otp_root: Option<&Path>,
    pa: &[PathBuf],
    code_paths: &[PathBuf],
    pz: &[PathBuf],
) -> Result<Option<Vec<String>>, DaemonError> {
    let (_, embedded, on_disk) =
        super::discover_otp_ebins_for_core_vm(None, config_otp_root, bundle)?;
    let root = match (embedded, on_disk) {
        (Some(_), _) => EMBEDDED_OTP_ROOT.to_owned(),
        (None, Some(root)) => root.to_string_lossy().into_owned(),
        (None, None) => return Ok(None),
    };
    let bindir = boot_bindir(&root, bundle).to_string_lossy().into_owned();
    let path_text = |dir: &PathBuf| dir.to_string_lossy().into_owned();
    let mut boot_args = code_server_path_groups(code_paths, bundle);
    // The code server adds a group's directories to the front one by one
    // (`code_server:add_pa_pz/3`), so the highest-precedence one goes last.
    if !pa.is_empty() {
        boot_args.push("-pa".to_owned());
        boot_args.extend(pa.iter().rev().map(path_text));
    }
    if !pz.is_empty() {
        boot_args.push("-pz".to_owned());
        boot_args.extend(pz.iter().map(path_text));
    }
    boot_args.extend([
        "-root".to_owned(),
        root.clone(),
        "-bindir".to_owned(),
        bindir,
        "-progname".to_owned(),
        invoked_program_name(),
        "-noshell".to_owned(),
        "-boot".to_owned(),
        format!("{root}/bin/no_dot_erlang"),
        "-s".to_owned(),
        "dreamvm_boot".to_owned(),
        "start".to_owned(),
        "-s".to_owned(),
        "dreamvm_boot".to_owned(),
        "run_entry".to_owned(),
    ]);
    Ok(Some(boot_args))
}

/// The `-pa` groups that put `dreamvm.toml` `[project] code_paths` and an assembled executable's
/// bundled application ebins on OTP's code server path, below the command line's own
/// paths and above OTP. `init` puts the last `-pa` group first (`init:path_flags/1`),
/// so these lead the boot arguments: the bundled ebins, and an `elixir` profile's
/// embedded Elixir applications after them, come last among the `-pa` paths.
pub(crate) fn code_server_path_groups(
    code_paths: &[PathBuf],
    bundle: &RuntimeBundle,
) -> Vec<String> {
    let bundled_ebins: Vec<String> = bundle
        .applications()
        .applications()
        .iter()
        .map(|application| application.ebin_dir().to_path_buf())
        .chain(
            bundle
                .elixir_archive()
                .into_iter()
                .flat_map(|elixir| elixir.lib_ebin_dirs()),
        )
        .map(|ebin| ebin.to_string_lossy().into_owned())
        .collect();
    let toml_paths: Vec<String> = code_paths
        .iter()
        .filter(|dir| dir.is_dir())
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect();
    [bundled_ebins, toml_paths]
        .into_iter()
        .filter(|group| !group.is_empty())
        .flat_map(|group| std::iter::once("-pa".to_owned()).chain(group))
        .collect()
}

/// The `-bindir` `erl` passes: `erts-<vsn>/bin` under the OTP root, or for the embedded root
/// the cache directory its `inet_gethost` port program is written to.
fn boot_bindir(otp_root: &str, bundle: &RuntimeBundle) -> PathBuf {
    dreamvm_core_code::otp_bindir(Path::new(otp_root), bundle.otp_archive()).unwrap_or_else(|| {
        Path::new(otp_root)
            .join(format!(
                "erts-{}",
                dreamvm_host_runtime::config::PINNED_ERTS_VERSION
            ))
            .join("bin")
    })
}

/// Inserts `flag` before the first `-s`, `-run`, `-eval` or `-S` start instruction (or before
/// `-extra`), so `init` sees it among the flags and runs it after the boot script.
fn insert_before_start_flags(boot_args: &mut Vec<String>, flag: &[String]) {
    let at = boot_args
        .iter()
        .position(|arg| matches!(arg.as_str(), "-s" | "-run" | "-eval" | "-S" | "-extra"))
        .unwrap_or(boot_args.len());
    boot_args.splice(at..at, flag.iter().cloned());
}

/// One `init` flag and the value groups of its occurrences, as `init:get_argument/1` gives.
type InitFlagGroup = (String, Vec<Vec<String>>);

/// The flag groups and plain arguments `init:parse_boot_args/1` derives from `boot_args`, for
/// the Rust `code` intercepts that read `-root` and `-elixir_root`.
fn init_flag_groups(boot_args: &[String]) -> (Vec<InitFlagGroup>, Vec<String>) {
    let mut groups: Vec<InitFlagGroup> = Vec::new();
    let mut plain_args: Vec<String> = Vec::new();
    let mut at = 0;
    while at < boot_args.len() {
        let arg = boot_args[at].as_str();
        if arg == "-extra" {
            plain_args.extend(boot_args[at + 1..].iter().cloned());
            return (groups, plain_args);
        }
        if arg == "-S" && !boot_args[at + 1..].iter().any(|value| value == "--") {
            return (groups, plain_args);
        }
        let values_end = boot_args[at + 1..]
            .iter()
            .position(|value| value.starts_with('-'))
            .map_or(boot_args.len(), |offset| at + 1 + offset);
        if arg == "--" {
            plain_args.extend(boot_args[at + 1..values_end].iter().cloned());
        } else if let Some(flag) = arg.strip_prefix('-')
            && !matches!(flag, "s" | "run" | "eval" | "S" | "-")
        {
            append_init_flag_group(&mut groups, flag, boot_args[at + 1..values_end].to_vec());
        }
        at = values_end;
    }
    (groups, plain_args)
}

fn append_init_flag_group(list: &mut Vec<InitFlagGroup>, key: &str, vals: Vec<String>) {
    if let Some((_, groups)) = list.iter_mut().find(|(k, _)| k == key) {
        groups.push(vals);
    } else {
        list.push((key.to_owned(), vec![vals]));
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
    config_otp_root: Option<&Path>,
    bundle: &RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    let explicit_storage = extract_root_from_args(args)?;
    let explicit = args.otp_root.as_deref().or_else(|| {
        explicit_storage
            .as_deref()
            .filter(|r| Path::new(r).join("bin").is_dir() || Path::new(r).join("lib").is_dir())
    });
    resolve_otp_source_opt(explicit, config_otp_root, bundle)
}

pub(super) fn resolve_otp_source_opt(
    otp_root: Option<&str>,
    config_otp_root: Option<&Path>,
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
        if !p.is_dir() {
            return Err(DaemonError::usage(format!(
                "--otp-root {raw}: not a directory (and not the literal `auto`)"
            )));
        }
        if !dreamvm_host_runtime::toolchain_discovery::is_valid_otp_root(&p) {
            return Err(DaemonError::usage(format!(
                "--otp-root {raw}: not a valid OTP installation root (missing lib/kernel-*/ebin and lib/stdlib-*/ebin)"
            )));
        }
        let abs = std::path::absolute(&p).unwrap_or(p);
        return Ok(OtpSource::OnDisk(abs));
    }

    if let Some(raw_root) = std::env::var_os("DREAMVM_OTP_ROOT").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(&raw_root);
        if !p.is_dir() {
            return Err(DaemonError::usage(format!(
                "DREAMVM_OTP_ROOT is set but is not a directory: {}",
                p.display()
            )));
        }
        if !dreamvm_host_runtime::toolchain_discovery::is_valid_otp_root(&p) {
            return Err(DaemonError::usage(format!(
                "DREAMVM_OTP_ROOT is not a valid OTP installation root (missing lib/kernel-*/ebin and lib/stdlib-*/ebin): {}",
                p.display()
            )));
        }
        let abs = std::path::absolute(&p).unwrap_or(p);
        return Ok(OtpSource::OnDisk(abs));
    }

    if let Some(cfg_root) = config_otp_root {
        if dreamvm_host_runtime::toolchain_discovery::is_valid_otp_root(cfg_root) {
            let abs = std::path::absolute(cfg_root).unwrap_or_else(|_| cfg_root.to_path_buf());
            return Ok(OtpSource::OnDisk(abs));
        }
        return Err(DaemonError::usage(format!(
            "[toolchain] otp_root in dreamvm.toml is not a valid OTP installation root: {}",
            cfg_root.display()
        )));
    }

    if let Some(embedded) = bundle.otp_archive().cloned() {
        return Ok(OtpSource::Embedded(embedded));
    }

    Err(DaemonError::usage(
        "this build has no embedded OTP; set DREAMVM_OTP_ROOT=<path>, configure [toolchain] \
         otp_root in dreamvm.toml, pass --otp-root <path>, or pass --otp-root auto to discover \
         an OTP install via the `erl` on PATH"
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

pub(crate) fn append_elixir_paths(
    entries: &mut Vec<PathBuf>,
    config_elixir_root: Option<&Path>,
    bundle: &RuntimeBundle,
) -> Result<bool, DaemonError> {
    if let Some(raw_env) = std::env::var_os("DREAMVM_ELIXIR_ROOT").filter(|v| !v.is_empty()) {
        let env_root = match raw_env.into_string() {
            Ok(raw_str) => {
                PathBuf::from(dreamvm_host_runtime::config::substitute_env_vars(&raw_str))
            }
            Err(non_utf8) => PathBuf::from(non_utf8),
        };
        if !dreamvm_host_runtime::toolchain_discovery::is_valid_elixir_root(&env_root) {
            return Err(DaemonError::load(format!(
                "DREAMVM_ELIXIR_ROOT is not a valid Elixir installation root (missing lib/elixir/ebin): {}",
                env_root.display()
            )));
        }
        if let Some(ebins) = otp_lib_ebins_on_disk(&env_root) {
            for ebin in ebins {
                if !entries.contains(&ebin) {
                    entries.push(ebin);
                }
            }
        }
        return Ok(true);
    }
    if let Some(cfg_root) = config_elixir_root {
        if !dreamvm_host_runtime::toolchain_discovery::is_valid_elixir_root(cfg_root) {
            return Err(DaemonError::load(format!(
                "[toolchain] elixir_root in dreamvm.toml is not a valid Elixir installation root (missing lib/elixir/ebin): {}",
                cfg_root.display()
            )));
        }
        if let Some(ebins) = otp_lib_ebins_on_disk(cfg_root) {
            for ebin in ebins {
                if !entries.contains(&ebin) {
                    entries.push(ebin);
                }
            }
        }
        return Ok(true);
    }
    let Some(elixir) = bundle.elixir_archive() else {
        return Ok(false);
    };
    for ebin in elixir.lib_ebin_dirs() {
        if !entries.contains(&ebin) {
            entries.push(ebin);
        }
    }
    Ok(true)
}

#[cfg(feature = "cli")]
pub(crate) fn augment_run_code_path_with_otp_libs(
    code_path: &mut CodePath,
    config_otp_root: Option<&Path>,
    bundle: &RuntimeBundle,
) {
    if code_path
        .get_path()
        .iter()
        .any(|p| is_app_ebin(p, "kernel"))
    {
        return;
    }
    match resolve_otp_source_opt(None, config_otp_root, bundle) {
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
    let path_var = std::env::var_os("PATH");
    dreamvm_host_runtime::toolchain_discovery::discover_otp_root_with(
        None,
        None,
        path_var.as_deref(),
    )
    .ok()
    .flatten()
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

/// Scheduler threads to create, and how many of them start online.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SchedulerCounts {
    total: usize,
    online: usize,
    dirty_cpu_total: usize,
    dirty_cpu_online: usize,
}

/// The scheduler counts for this host.
fn resolve_scheduler_counts(config: &SchedulerConfig) -> Result<SchedulerCounts, DaemonError> {
    const DEBUG_TEST_PIN: usize = 2;

    let online = std::thread::available_parallelism().map_or(1, usize::from);
    let pinned = cfg!(debug_assertions)
        && config.scheduler_ops.is_empty()
        && std::env::var_os("DREAMVM_SCHEDULERS_NO_TEST_PIN").is_none();
    if pinned {
        let dirty = config.dirty_cpu_schedulers.unwrap_or(0);
        let dirty = usize::try_from(dirty).unwrap_or(0);
        let pin = DEBUG_TEST_PIN.max(dirty.min(online));
        fold_scheduler_counts(config, pin, pin)
    } else {
        fold_scheduler_counts(config, configured_cpus().max(online), online)
    }
}

/// Logical CPUs the host is configured with, including any that are offline or
/// outside this process's affinity mask; 0 when the platform does not say.
fn configured_cpus() -> usize {
    let Ok(entries) = std::fs::read_dir("/sys/devices/system/cpu") else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("cpu"))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        })
        .count()
}

/// OTP's scheduler arithmetic (`early_init` in `erl_init.c`) for a host with
/// `configured` CPUs, `online` of them available to this process.
///
/// Dirty CPU counts are relative to the host, like normal ones, and only then
/// capped by the normal counts. Where OTP would stop with a usage message, so
/// does this.
fn fold_scheduler_counts(
    config: &SchedulerConfig,
    configured: usize,
    online: usize,
) -> Result<SchedulerCounts, DaemonError> {
    const MAX: i64 = 1024;
    let host = (configured as i64, online as i64);
    let check = |flag: &str, (total, online): (i64, i64)| {
        if !(1..=MAX).contains(&total) {
            return Err(DaemonError::emulator_flag(format!(
                "{flag}: the scheduler count must be from 1 to {MAX}, got {total}"
            )));
        }
        if online < 1 {
            return Err(DaemonError::emulator_flag(format!(
                "{flag}: the online scheduler count must be at least 1, got {online}"
            )));
        }
        if online > total {
            return Err(DaemonError::emulator_flag(format!(
                "{flag}: online scheduler count ({online}) cannot exceed total schedulers ({total})"
            )));
        }
        Ok((total, online))
    };
    let fold = |flag: &str, ops: &[SchedulerCountOp]| {
        ops.iter().try_fold(host, |(_, current), op| {
            let total = op.total.map_or(host.0, i64::from);
            // An omitted online count copies a zero or negative total as
            // written, so `+S -1` takes one from each count.
            let online = op.online.map_or(total.min(current), i64::from);
            let resolve = |n: i64, host: i64| if n > 0 { n } else { host + n };
            check(flag, (resolve(total, host.0), resolve(online, host.1)))
        })
    };
    let scale = |count: i64, percent: u32| count * i64::from(percent) / 100;

    let (mut total, mut online) = fold("+S", &config.scheduler_ops)?;
    if let Some((total_pct, online_pct)) = config.scheduler_percentages
        && (total_pct, online_pct) != (100, 100)
    {
        (total, online) = check(
            "+SP",
            (
                scale(total, total_pct).max(1),
                scale(online, online_pct).max(1),
            ),
        )?;
    }
    let (mut dirty_total, mut dirty_online) = fold("+SDcpu", &config.dirty_cpu_ops)?;
    if let Some((total_pct, online_pct)) = config.dirty_cpu_percentages {
        dirty_total = scale(dirty_total, total_pct);
        dirty_online = scale(dirty_online, online_pct);
    }
    let dirty_total = dirty_total.clamp(1, total);
    // OTP leaves the online count above the total when `+SDPcpu` asks for it.
    let dirty_online = dirty_online.clamp(1, online.min(dirty_total));
    Ok(SchedulerCounts {
        total: total as usize,
        online: online as usize,
        dirty_cpu_total: dirty_total as usize,
        dirty_cpu_online: dirty_online as usize,
    })
}

pub(super) fn extract_async_threads(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<Option<u32>, DaemonError> {
    use dreamvm_host_runtime::config::parse_vm_flags;

    let flags = args.effective_flags(effective_vm_args)?;
    let synthetic = flags.combined_runtime_vm_args();
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    Ok(vm_flags.async_threads)
}

fn beam_env_lookup(args: &DaemonArgs, key: &str) -> Option<String> {
    if let Some(overlay) = args.beam_env_set.iter().rev().find_map(|entry| {
        entry
            .split_once('=')
            .and_then(|(k, value)| (k == key).then_some(value))
    }) {
        return (!overlay.is_empty()).then(|| overlay.to_owned());
    }
    if args.beam_env == BeamEnvMode::Inherit {
        return std::env::var(key).ok().filter(|v| !v.is_empty());
    }
    None
}

fn resolve_effective_ets_limit(
    args: &DaemonArgs,
    vm_flags: &dreamvm_host_runtime::config::VmFlags,
    config: &VmConfig,
) -> Option<u32> {
    if let Some(plus_e) = vm_flags.max_tables {
        return Some(plus_e.max(8_192));
    }
    if let Some(cfg_max) = config.scheduler.max_ets_tables_quota {
        return Some(cfg_max);
    }
    beam_env_lookup(args, "ERL_MAX_ETS_TABLES")
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .map(|n| n.max(8_192))
}

fn resolve_effective_port_limit(
    args: &DaemonArgs,
    vm_flags: &dreamvm_host_runtime::config::VmFlags,
    config: &VmConfig,
) -> Option<usize> {
    let round_otp_ports = |n: u64| -> usize {
        (n.clamp(1024, (1 << 27) - 1)
            .next_power_of_two()
            .min(1 << 27)) as usize
    };
    if let Some(plus_q) = vm_flags.max_ports {
        return Some(round_otp_ports(plus_q));
    }
    if let Some(cfg_max) = config.scheduler.max_ports {
        return Some(
            usize::try_from(cfg_max)
                .unwrap_or(1 << 27)
                .clamp(1024, 1 << 27),
        );
    }
    beam_env_lookup(args, "ERL_MAX_PORTS")
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(round_otp_ports)
}

pub(super) fn resolved_async_threads(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    configured_async_threads: Option<u32>,
    is_daemon: bool,
    is_distributed: bool,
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
    if let Some(configured) = overlay {
        return Ok(otp_async_threads_from_env(configured));
    }
    if let Some(configured) = configured_async_threads {
        return Ok((configured as usize).clamp(1, 1024));
    }
    let inherited = if args.beam_env == BeamEnvMode::Inherit {
        std::env::var("ERL_THREAD_POOL_SIZE").ok()
    } else {
        None
    };
    if let Some(configured) = inherited.as_deref() {
        return Ok(otp_async_threads_from_env(configured));
    }
    if !is_daemon && !is_distributed {
        return Ok(1);
    }
    Ok(1)
}

const ELIXIR_STARTUP_PREWARM_COHORT: &[&str] = &[
    "unicode_util",
    "elixir_parser",
    "elixir_expand",
    "Elixir.Enum",
    "Elixir.Kernel",
    "erl_scan",
    "erl_eval",
    "erl_lint",
    "erl_parse",
    "erl_features",
    "erl_bits",
    "erl_posix_msg",
    "elixir_tokenizer",
    "epp",
    "string",
    "Elixir.Code",
    "Elixir.Code.Normalizer",
    "Elixir.Code.Identifier",
    "Elixir.Kernel.CLI",
    "elixir_config",
    "elixir_sup",
    "elixir_code_server",
    "elixir_compiler",
    "elixir_module",
    "elixir_def",
    "elixir_fn",
    "elixir_import",
    "elixir_locals",
    "elixir_lexical",
    "elixir_quote",
    "elixir_erl",
    "elixir_erl_compiler",
    "elixir_erl_pass",
    "elixir_erl_var",
    "elixir_erl_try",
    "elixir_bitstring",
    "elixir_map",
    "elixir_dispatch",
    "elixir_env",
    "elixir_utils",
    "elixir_interpolation",
    "elixir_aliases",
    "elixir_rewrite",
    "Elixir.Application",
    "Elixir.Atom",
    "Elixir.Keyword",
    "Elixir.Access",
    "Elixir.Map",
    "Elixir.List",
    "Elixir.List.Chars",
    "Elixir.List.Chars.List",
    "Elixir.List.Chars.BitString",
    "Elixir.Tuple",
    "Elixir.String",
    "Elixir.String.Chars",
    "Elixir.String.Chars.Atom",
    "Elixir.String.Chars.BitString",
    "Elixir.String.Chars.Integer",
    "Elixir.String.Chars.List",
    "Elixir.String.Tokenizer",
    "Elixir.Process",
    "Elixir.Exception",
    "Elixir.Macro",
    "Elixir.Macro.Env",
    "Elixir.System",
    "Elixir.IO",
    "Elixir.Logger",
    "Elixir.Logger.App",
    "Elixir.Logger.Formatter",
    "Elixir.Logger.Utils",
    "ordsets",
    "eval_bits",
    "erl_anno",
    "erl_internal",
    "elixir",
    "logger_proxy",
    "logger_olp",
    "io_lib",
    "io_lib_format",
    "os",
    "elixir_clauses",
    "elixir_erl_clauses",
    "elixir_erl_for",
];

const PRELOADED_BOOT_SKIP: &[&str] = &[
    "atomics",
    "counters",
    "erl_init",
    "erl_prim_loader",
    "erl_tracer",
    "erlang",
    "erts_code_purger",
    "erts_dirty_process_signal_handler",
    "erts_internal",
    "erts_literal_area_collector",
    "erts_trace_cleaner",
    "init",
    "persistent_term",
    "prim_buffer",
    "prim_eval",
    "prim_file",
    "prim_inet",
    "prim_net",
    "prim_socket",
    "prim_tty",
    "prim_zip",
    "zlib",
];

fn boot_uses_standard_clean_script(boot_args: &[String]) -> bool {
    let mut it = boot_args
        .iter()
        .map(String::as_str)
        .take_while(|&a| a != "-extra");
    // Init boots from the first `-boot`.
    while let Some(tok) = it.next() {
        if tok == "-boot"
            && let Some(val) = it.next()
        {
            let stem = Path::new(val)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(val);
            return matches!(stem, "no_dot_erlang" | "start_clean");
        }
    }
    true
}

fn parse_no_dot_primload_modules(script: &str, out: &mut Vec<String>) {
    let needle = "{primLoad,";
    let mut rest = script;
    while let Some(pos) = rest.find(needle) {
        rest = &rest[pos + needle.len()..];
        let Some(start) = rest.find('[') else {
            break;
        };
        rest = &rest[start + 1..];
        let Some(end) = rest.find(']') else {
            break;
        };
        for tok in rest[..end].split(',').map(str::trim) {
            if !tok.is_empty() && PRELOADED_BOOT_SKIP.binary_search(&tok).is_err() {
                out.push(tok.to_owned());
            }
        }
        rest = &rest[end + 1..];
    }
}

const SNAPSHOT_ELIXIR_EVAL_MODULES: &[&str] = &[
    "Elixir.Kernel.CLI",
    "Elixir.Code",
    "Elixir.IO",
    "Elixir.System",
    "Elixir.String",
    "Elixir.String.Chars",
    "Elixir.String.Chars.Atom",
    "Elixir.String.Chars.BitString",
    "Elixir.String.Chars.Integer",
    "Elixir.String.Chars.List",
    "Elixir.List.Chars.BitString",
    "Elixir.Enum",
    "Elixir.Exception",
    "eval_bits",
];

fn prewarm_module_list_parallel(
    vm: &dreamvm_host_runtime::core_vm::VmIsolate,
    code_path: &CodePath,
    mods: &[&str],
) {
    let max_workers = std::thread::available_parallelism().map_or(1, usize::from);
    let mut resolved_cows: Vec<std::borrow::Cow<'_, [u8]>> = Vec::with_capacity(mods.len());
    let atoms = vm.atoms();
    let cs = vm.code_server();
    for &mod_name in mods {
        if atoms
            .lookup(mod_name)
            .and_then(|id| cs.active_id_of(id))
            .is_some()
        {
            continue;
        }
        if let Ok(Some((_, bytes))) = code_path.resolve_module_name_cow(mod_name) {
            resolved_cows.push(bytes);
        }
    }
    if resolved_cows.is_empty() {
        return;
    }
    let quota = vm.memory_quota().cloned();
    let options = cs.load_options();
    if max_workers <= 1 || resolved_cows.len() < 8 {
        dreamvm_core_heap::quota::with_isolate_quota(quota.as_ref(), || {
            let loaded: Vec<_> = resolved_cows
                .iter()
                .filter_map(|cow| {
                    dreamvm_core_code::beam_loader::load_beam_module_with(cow, atoms, options).ok()
                })
                .collect();
            cs.insert_prelowered_modules(options, loaded);
        });
        return;
    }
    let workers = (resolved_cows.len() / 8).clamp(2, max_workers.min(8));
    let cursor = core::sync::atomic::AtomicUsize::new(0);
    let slices_ref = resolved_cows.as_slice();
    let batches: Vec<Vec<dreamvm_core_code::CodeModule>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            let cursor_ref = &cursor;
            let worker_quota = quota.clone();
            handles.push(scope.spawn(move || {
                dreamvm_alloc::use_thread_caches();
                dreamvm_core_heap::quota::with_isolate_quota(worker_quota.as_ref(), || {
                    let mut local = Vec::with_capacity(slices_ref.len() / workers + 2);
                    loop {
                        let idx = cursor_ref.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        let Some(cow) = slices_ref.get(idx) else {
                            break;
                        };
                        if let Ok(m) = dreamvm_core_code::beam_loader::load_beam_module_with(
                            cow, atoms, options,
                        ) {
                            local.push(m);
                        }
                    }
                    local
                })
            }));
        }
        let main_batch = dreamvm_core_heap::quota::with_isolate_quota(quota.as_ref(), || {
            let mut main_batch = Vec::with_capacity(slices_ref.len() / workers + 2);
            loop {
                let idx = cursor.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                let Some(cow) = slices_ref.get(idx) else {
                    break;
                };
                if let Ok(m) =
                    dreamvm_core_code::beam_loader::load_beam_module_with(cow, atoms, options)
                {
                    main_batch.push(m);
                }
            }
            main_batch
        });
        let mut all = Vec::with_capacity(workers);
        all.push(main_batch);
        for h in handles {
            if let Ok(v) = h.join() {
                all.push(v);
            }
        }
        all
    });
    dreamvm_core_heap::quota::with_isolate_quota(quota.as_ref(), || {
        cs.insert_prelowered_modules(options, batches.into_iter().flatten());
    });
}

const OTP_CLI_PREWARM_COHORT: &[&str] = &[
    "erl_eval",
    "erl_scan",
    "erl_parse",
    "erl_lint",
    "erl_features",
    "erl_bits",
    "erl_anno",
    "erl_internal",
    "io_lib",
    "io_lib_format",
    "io_lib_pretty",
    "os",
    "filelib",
    "filename",
    "shell",
    "unicode_util",
    "string",
];

/// The `erl` arguments a standard boot snapshot for `profile` is captured with. They decide
/// what the image holds, the code path above all, so the boot cache keys an image by them.
pub(super) fn standard_boot_capture_args(
    profile: boot_cache::BootCacheProfile,
    bundle: &RuntimeBundle,
    bindir: &Path,
) -> Option<Vec<String>> {
    bundle.otp_archive()?;
    if profile == boot_cache::BootCacheProfile::Elixir && bundle.elixir_archive().is_none() {
        return None;
    }
    // Mirror `run_core_node_inner`, which prepends `code_server_path_groups`
    // for every bundled Elixir launch including `dreamvm erl`.
    let mut capture_boot_args = code_server_path_groups(&[], bundle);
    capture_boot_args.extend([
        "-root".to_owned(),
        EMBEDDED_OTP_ROOT.to_owned(),
        "-bindir".to_owned(),
        bindir.to_string_lossy().into_owned(),
        "-progname".to_owned(),
        "erl".to_owned(),
        "-home".to_owned(),
        "/".to_owned(),
        "-noshell".to_owned(),
        "-noinput".to_owned(),
        "-boot".to_owned(),
        // Qualified so a `no_dot_erlang.boot` in the working directory cannot
        // shadow the embedded script.
        "$ROOT/no_dot_erlang".to_owned(),
    ]);
    if profile == boot_cache::BootCacheProfile::Elixir {
        capture_boot_args.extend(crate::elixir_root_flag_pair(Path::new(
            dreamvm_core_code::EMBEDDED_ELIXIR_LIB,
        )));
    }
    capture_boot_args.extend([
        "-s".to_owned(),
        "dreamvm_boot".to_owned(),
        "snapshot_barrier".to_owned(),
        match profile {
            boot_cache::BootCacheProfile::Otp => "otp",
            boot_cache::BootCacheProfile::Elixir => "elixir",
        }
        .to_owned(),
    ]);
    Some(capture_boot_args)
}

fn capture_standard_boot_snapshot(
    profile: boot_cache::BootCacheProfile,
    bundle: &RuntimeBundle,
    unicode_stdio: bool,
    capture_boot_args: &[String],
) -> Option<dreamvm_host_runtime::core_vm::PrevalidatedBootImage> {
    let otp = bundle.otp_archive()?.clone();
    let mut entries = otp.lib_ebin_dirs();
    if let Some(elixir) = bundle.elixir_archive() {
        for ebin in elixir.lib_ebin_dirs() {
            if !entries.contains(&ebin) {
                entries.push(ebin);
            }
        }
    }
    if !entries.iter().any(|p| p.as_os_str() == ".") {
        entries.push(PathBuf::from("."));
    }

    let mut code_path = CodePath::new();
    code_path.set_path(entries);
    code_path.add_embedded_archive(otp);
    bundle.register_archives(&mut code_path);

    let cfg = dreamvm_host_runtime::core_vm::VmIsolateConfig {
        schedulers: 1,
        multi_threaded: false,
        max_turns: 1_000_000,
        unicode_stdio,
        seed: 0x5EED_C0DE_2912,
        process_limit: dreamvm_host_runtime::ProcessLimit::DEFAULT,
        atom_limit: dreamvm_host_runtime::AtomLimit::DEFAULT,
        environment: Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(std::ffi::OsString, std::ffi::OsString)>(),
        )),
        slice_policy: dreamvm_host_runtime::core_vm::SlicePolicy::default(),
    };
    let mut vm = {
        #[cfg(feature = "embedded-otp")]
        let frozen = dreamvm_embedded_bundles::embedded_frozen_atoms_arc();
        #[cfg(not(feature = "embedded-otp"))]
        let frozen: Option<Arc<dreamvm_core_word::FrozenAtomBase>> = None;
        match frozen {
            Some(base) => VmIsolate::with_config_and_frozen_atoms(cfg, base),
            None => VmIsolate::with_config(cfg),
        }
    };
    vm.configure_code_path(code_path.clone());
    if let Err(err) = vm.preload_boot_support_modules() {
        tracing::debug!(error = %err, "snapshot capture: boot support preload failed");
        return None;
    }
    for &(mod_name, bytes) in dreamvm_host_runtime::RUNNER_SUPPORT_MODULES {
        if let Err(err) = vm.load_bytes(bytes, mod_name) {
            tracing::debug!(error = %err, module = mod_name, "snapshot capture: support module load failed");
            return None;
        }
    }

    let (init_flags, plain_args) = init_flag_groups(capture_boot_args);
    vm.set_init_args(init_flags, plain_args);
    prewarm_boot_and_elixir_modules(
        &vm,
        &code_path,
        EMBEDDED_OTP_ROOT,
        capture_boot_args,
        profile == boot_cache::BootCacheProfile::Elixir,
    );
    if profile == boot_cache::BootCacheProfile::Elixir {
        prewarm_module_list_parallel(&vm, &code_path, SNAPSHOT_ELIXIR_EVAL_MODULES);
    }
    vm.enable_real_time_clock();
    if let Err(err) = vm.boot_through_init(capture_boot_args) {
        tracing::debug!(error = %err, "snapshot capture: boot through init failed");
        return None;
    }
    match vm.run_scheduled_etf("dreamvm_boot", "await_snapshot_ready", &[]) {
        Ok(dreamvm_host_runtime::core_vm::ExecOutcome::Value(_)) => {}
        Ok(outcome) => {
            tracing::debug!(
                ?outcome,
                "snapshot capture: boot barrier did not report ready"
            );
            return None;
        }
        Err(err) => {
            tracing::debug!(error = %err, "snapshot capture: boot barrier call failed");
            return None;
        }
    }
    match vm.capture_snapshot_before_listen() {
        Ok(image) => Some(image),
        Err(err) => {
            tracing::debug!(error = %err, "standard boot snapshot capture skipped");
            None
        }
    }
}

fn prewarm_boot_and_elixir_modules(
    vm: &dreamvm_host_runtime::core_vm::VmIsolate,
    code_path: &dreamvm_core_code::CodePath,
    otp_root_str: &str,
    boot_args: &[String],
    include_elixir_cohort: bool,
) {
    if vm.code_server().is_from_boot_snapshot() || vm.atoms().limit().capacity() < 65_536 {
        return;
    }
    let max_workers = std::thread::available_parallelism().map_or(1, usize::from);
    if max_workers <= 1 {
        return;
    }

    let mut wanted: Vec<String> = Vec::with_capacity(240);
    let mut seen = std::collections::HashSet::with_capacity(280);

    if boot_uses_standard_clean_script(boot_args) {
        let script_rel = format!(
            "releases/{}/no_dot_erlang.script",
            dreamvm_core_code::SUPPORTED_OTP_RELEASE
        );
        let script_path = Path::new(otp_root_str).join(script_rel);
        let script_cow = code_path
            .read_loader_virtual_file_cow(&script_path)
            .or_else(|| {
                std::fs::read(&script_path)
                    .ok()
                    .map(std::borrow::Cow::Owned)
            });
        if let Some(bytes) = script_cow
            && let Ok(text) = core::str::from_utf8(&bytes)
        {
            let mut prim_mods = Vec::with_capacity(192);
            parse_no_dot_primload_modules(text, &mut prim_mods);
            for m in prim_mods {
                if seen.insert(m.clone()) {
                    wanted.push(m);
                }
            }
        }
        for &m in OTP_CLI_PREWARM_COHORT {
            if seen.insert(m.to_owned()) {
                wanted.push(m.to_owned());
            }
        }
    }

    if include_elixir_cohort {
        for &m in ELIXIR_STARTUP_PREWARM_COHORT {
            if seen.insert(m.to_owned()) {
                wanted.push(m.to_owned());
            }
        }
    }

    if wanted.len() < 8 {
        return;
    }

    let mut resolved_cows: Vec<std::borrow::Cow<'_, [u8]>> = Vec::with_capacity(wanted.len());
    for mod_name in &wanted {
        if let Ok(Some((_, bytes))) = code_path.resolve_module_name_cow(mod_name) {
            resolved_cows.push(bytes);
        }
    }
    if resolved_cows.len() < 8 {
        return;
    }

    let cs = vm.code_server();
    let atoms = vm.atoms();
    let options = cs.load_options();
    let workers = (resolved_cows.len() / 12).clamp(2, max_workers.min(8));
    let cursor = core::sync::atomic::AtomicUsize::new(0);
    let slices_ref = resolved_cows.as_slice();

    let batches: Vec<Vec<dreamvm_core_code::CodeModule>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            let cursor_ref = &cursor;
            handles.push(scope.spawn(move || {
                dreamvm_alloc::use_thread_caches();
                let mut local = Vec::with_capacity(slices_ref.len() / workers + 2);
                loop {
                    let idx = cursor_ref.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    let Some(cow) = slices_ref.get(idx) else {
                        break;
                    };
                    if let Ok(m) =
                        dreamvm_core_code::beam_loader::load_beam_module_with(cow, atoms, options)
                    {
                        local.push(m);
                    }
                }
                local
            }));
        }
        let mut main_batch = Vec::with_capacity(slices_ref.len() / workers + 2);
        loop {
            let idx = cursor.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            let Some(cow) = slices_ref.get(idx) else {
                break;
            };
            if let Ok(m) =
                dreamvm_core_code::beam_loader::load_beam_module_with(cow, atoms, options)
            {
                main_batch.push(m);
            }
        }
        let mut all = Vec::with_capacity(workers);
        all.push(main_batch);
        for h in handles {
            if let Ok(v) = h.join() {
                all.push(v);
            }
        }
        all
    });

    cs.insert_prelowered_modules(options, batches.into_iter().flatten());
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
    configured_max_atoms: Option<u64>,
) -> Result<(), DaemonError> {
    use dreamvm_host_runtime::config::report_unrecognized_vm_flags;

    let (_, unknown) = parse_effective_vm_flags(args, effective_vm_args)?;
    report_unrecognized_vm_flags(&unknown).map_err(|e| DaemonError::usage(e.to_string()))?;
    resolve_atom_limit(args, effective_vm_args, configured_max_atoms).map(|_| ())
}

fn parse_effective_vm_flags(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<(dreamvm_host_runtime::config::VmFlags, Vec<String>), DaemonError> {
    let flags = args.effective_flags(effective_vm_args)?;
    let synthetic = flags.combined_runtime_vm_args();
    dreamvm_host_runtime::config::parse_vm_flags_checked(&synthetic)
        .map_err(|error| DaemonError::emulator_flag(error.to_string()))
}

/// `+t` or `[limits] max_atoms` / `DREAMVM_MAX_ATOMS`, validated like `erl_init.c` (`bad atom table size`).
fn resolve_atom_limit(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    configured_max_atoms: Option<u64>,
) -> Result<dreamvm_core_word::AtomLimit, DaemonError> {
    use dreamvm_core_word::AtomLimit;

    let (vm_flags, _) = parse_effective_vm_flags(args, effective_vm_args)?;
    match vm_flags.atom_table_size.or(configured_max_atoms) {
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

/// `+P` or `[scheduler] max_processes`, already range-checked by `dreamvm-host-runtime`.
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

/// Resolved VM topology and resource limits shared by single-call `dreamvm run` and `dreamvm erl`.
#[cfg(feature = "cli")]
pub(crate) struct ResolvedRunVmSettings {
    pub(crate) scheduler_total: usize,
    pub(crate) scheduler_online: usize,
    pub(crate) dirty_cpu_total: usize,
    pub(crate) dirty_cpu_online: usize,
    pub(crate) dirty_io_schedulers: usize,
    pub(crate) async_threads: usize,
    pub(crate) limits: CoreVmLimits,
    pub(crate) ets_quota: Option<u32>,
    pub(crate) ets_limit: Option<u32>,
    pub(crate) port_limit: Option<usize>,
}

#[cfg(feature = "cli")]
pub(crate) fn resolve_run_vm_settings(
    config: &VmConfig,
) -> Result<ResolvedRunVmSettings, DaemonError> {
    let counts = resolve_scheduler_counts(&config.scheduler)?;
    let default_args = DaemonArgs::default();
    let default_flags = dreamvm_host_runtime::config::VmFlags::default();
    let async_threads = resolved_async_threads(
        &default_args,
        None,
        config.scheduler.async_threads,
        false,
        false,
    )?;
    let limits = CoreVmLimits {
        process: resolve_process_limit(config.scheduler.max_processes)?,
        atom: resolve_atom_limit(&default_args, None, config.scheduler.max_atoms)?,
        slice_policy: crate::core_engine::core_slice_policy_from_config(
            config.scheduler.slice_reductions,
        ),
        max_memory: config.scheduler.max_memory,
    };
    Ok(ResolvedRunVmSettings {
        scheduler_total: counts.total,
        scheduler_online: counts.online,
        dirty_cpu_total: counts.dirty_cpu_total,
        dirty_cpu_online: counts.dirty_cpu_online,
        dirty_io_schedulers: config.dirty_io_schedulers,
        async_threads,
        limits,
        ets_quota: config.scheduler.max_ets_tables_quota,
        ets_limit: resolve_effective_ets_limit(&default_args, &default_flags, config),
        port_limit: resolve_effective_port_limit(&default_args, &default_flags, config),
    })
}

/// Maps a VM halt to the process exit code. A halt that carried a crash-dump slogan prints it
/// and writes the dump first, as `erlang:halt(Slogan)` does.
pub(crate) fn halt_code_for_exit(vm: &VmIsolate, code: i32) -> u8 {
    if let Some(slogan) = vm.code_server().take_halt_slogan() {
        write_halt_crashdump(&slogan);
    }
    if code < 0 { 1 } else { code as u8 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    /// Expected values follow `early_init` in OTP's `erl_init.c` for a host with
    /// 16 configured CPUs and an affinity mask or quota that leaves 6.
    #[test]
    fn scheduler_counts_follow_otp_when_fewer_cpus_are_online_than_configured() {
        let counts = |line: &str| {
            let tokens: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            let (flags, _) = dreamvm_host_runtime::config::parse_vm_flags_checked(
                &super::super::config::erl_flags_to_vm_args(&tokens),
            )
            .expect(line);
            let config = SchedulerConfig {
                scheduler_ops: flags.scheduler_ops,
                dirty_cpu_ops: flags.dirty_cpu_ops,
                scheduler_percentages: flags.scheduler_percentages,
                dirty_cpu_percentages: flags.dirty_cpu_percentages,
                ..SchedulerConfig::default()
            };
            fold_scheduler_counts(&config, 16, 6).map(|counts| {
                (
                    (counts.total, counts.online),
                    (counts.dirty_cpu_total, counts.dirty_cpu_online),
                )
            })
        };
        for (line, normal, dirty) in [
            ("", (16, 6), (16, 6)),
            ("+S 0", (16, 6), (16, 6)),
            ("+S -1", (15, 5), (15, 5)),
            ("+S 4", (4, 4), (4, 4)),
            ("+S 10", (10, 6), (10, 6)),
            ("+S :3", (16, 3), (16, 3)),
            ("+S 10:-1", (10, 5), (10, 5)),
            ("+S 10:0", (10, 6), (10, 6)),
            // Later flags start from the online count earlier ones left.
            ("+S 8:2 +S 10", (10, 2), (10, 2)),
            ("+S 8:2 +S 0", (16, 6), (16, 6)),
            // Dirty counts are relative to the host, then capped.
            ("+S 4:2 +SDcpu -1", (4, 2), (4, 2)),
            ("+S 4:2 +SDcpu 12:5", (4, 2), (4, 2)),
            ("+SDcpu -14:1", (16, 6), (2, 1)),
            ("+SDcpu 0", (16, 6), (16, 6)),
            ("+SP 50", (8, 3), (8, 3)),
            ("+SP 0", (1, 1), (1, 1)),
            ("+SDPcpu 25:50", (16, 6), (4, 3)),
        ] {
            assert_eq!(counts(line).expect(line), (normal, dirty), "{line}");
        }
        for line in [
            "+S -6",
            "+S -16",
            "+S 1025",
            "+S 2:3",
            // Invalid when read, though a later flag would replace it.
            "+S 2:3 +S 4",
            "+S 4:2 +SDcpu 2:3",
            "+SDcpu -6",
            "+SP 10:100",
            "+SP 10000",
        ] {
            let error = counts(line).expect_err(line);
            assert_eq!(error.code, EXIT_EXCEPTION, "{line}");
        }
    }

    #[test]
    fn the_guest_receives_one_local_cookie_and_every_peer_cookie() {
        let flags = [
            ("-setcookie", &["old"][..]),
            ("-setcookie", &["peer@h", "theirs"]),
            ("-setcookie", &[]),
            ("-nocookie", &[]),
            ("-noshell", &[]),
        ]
        .map(|(name, values)| {
            let values: Vec<String> = values.iter().map(|v| (*v).to_owned()).collect();
            (name.to_owned(), values)
        });
        let select = |cookie_source, cookie: Option<&str>| {
            let mut pairs = flags.to_vec();
            let config = VmConfig {
                cookie_source,
                cookie: cookie.map(str::to_owned),
                ..VmConfig::default()
            };
            select_guest_cookie(&mut pairs, &config);
            let words: Vec<String> = pairs
                .into_iter()
                .flat_map(|(name, values)| std::iter::once(name).chain(values))
                .collect();
            words.join(" ")
        };
        assert_eq!(
            select(CookieSource::Configured, Some("new")),
            "-setcookie new -setcookie peer@h theirs -noshell"
        );
        assert_eq!(
            select(CookieSource::Disabled, Some("nocookie")),
            "-nocookie -setcookie peer@h theirs -noshell"
        );
        // OTP applies its own rule to the flags as written.
        for source in [CookieSource::LaunchFlags, CookieSource::HomeFile] {
            assert_eq!(
                select(source, None),
                "-setcookie old -setcookie peer@h theirs -setcookie -nocookie -noshell"
            );
        }
    }

    #[test]
    fn run_node_on_core_vm_shuts_down_runtime_tasks_on_error() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build runtime");
        let dropped = Arc::new(AtomicBool::new(false));
        let sentinel = DropFlag(Arc::clone(&dropped));
        let started = Arc::new(tokio::sync::Notify::new());
        let started_clone = Arc::clone(&started);
        runtime.spawn(async move {
            let _sentinel = sentinel;
            started_clone.notify_one();
            std::future::pending::<()>().await;
        });
        runtime.block_on(started.notified());

        let config = VmConfig {
            node: Some("bad@127.0.0.1".to_owned()),
            node_name_mode: NodeNameMode::Short,
            ..VmConfig::default()
        };
        let err = run_node_on_core_vm(
            runtime,
            DaemonArgs::default(),
            DaemonLaunchState::default(),
            config,
            None,
            RuntimeBundle::minimal(dreamvm_core_code::ApplicationBundle::default()),
            CoreEngineMode::Interp,
        )
        .expect_err("short node name with dotted host must fail before boot");
        assert_eq!(err.code, EXIT_EXCEPTION);

        assert!(
            dropped.load(Ordering::Acquire),
            "run_node_on_core_vm error path must shut down the Tokio runtime instead of leaking it"
        );
    }

    #[test]
    fn run_foreground_wait_with_teardown_clears_readiness_runs_stopping_and_stops_listener_on_error()
     {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build runtime");
        let health_ready = ReadyFlag::new();
        health_ready.set_ready();

        let readiness_dropped = Arc::new(AtomicBool::new(false));
        let readiness_sentinel = DropFlag(Arc::clone(&readiness_dropped));
        let readiness = runtime.spawn(async move {
            let _s = readiness_sentinel;
            std::future::pending::<()>().await;
        });

        let jit_grace_dropped = Arc::new(AtomicBool::new(false));
        let jit_grace_sentinel = DropFlag(Arc::clone(&jit_grace_dropped));
        let jit_grace = Some(runtime.spawn(async move {
            let _s = jit_grace_sentinel;
            std::future::pending::<()>().await;
        }));

        let listener_dropped = Arc::new(AtomicBool::new(false));
        let listener_sentinel = DropFlag(Arc::clone(&listener_dropped));
        let health_listener = Some(runtime.spawn(async move {
            let _s = listener_sentinel;
            std::future::pending::<()>().await;
        }));

        let mut stopping_called = false;
        let mut stopping_saw_ready = Some(true);
        let mut listener_still_live_during_stopping = None;
        let mut ctx = ();
        let outcome = run_foreground_wait_with_teardown(
            &runtime,
            &mut ctx,
            ForegroundTasks {
                readiness,
                jit_grace,
                health_ready: &health_ready,
                health_listener,
            },
            |_| Err(DaemonError::load("jit wait failure")),
            |_, _| {
                stopping_called = true;
                stopping_saw_ready = Some(health_ready.is_ready());
                listener_still_live_during_stopping =
                    Some(!listener_dropped.load(Ordering::Acquire));
            },
        );

        let err = outcome.expect_err("wait error must propagate after teardown");
        assert_eq!(err.code, EXIT_LOAD_ERROR);
        assert!(
            stopping_called,
            "stopping drain must run even on wait error"
        );
        assert_eq!(
            stopping_saw_ready,
            Some(false),
            "readiness must be cleared before shutdown drain"
        );
        assert_eq!(
            listener_still_live_during_stopping,
            Some(true),
            "health listener stays alive during stopping drain and is stopped right after"
        );
        assert!(
            readiness_dropped.load(Ordering::Acquire),
            "readiness task must be stopped on wait error"
        );
        assert!(
            jit_grace_dropped.load(Ordering::Acquire),
            "jit grace task must be stopped on wait error"
        );
        assert!(
            listener_dropped.load(Ordering::Acquire),
            "health listener task must be stopped at terminal boundary"
        );
    }

    #[test]
    fn bare_name_refusal_hint_matches_the_refused_domain() {
        use dreamvm_host_runtime::config::BareNameHostError;

        let short = bare_name_refusal_message("n", BareNameHostError::Short);
        assert!(
            short.starts_with("Can't set short node name!\nPlease check your configuration\n"),
            "the first two lines stay OTP's create_name/3 refusal: {short}"
        );
        assert!(
            short.contains("this host has no hostname"),
            "a short refusal names the missing hostname, not a resolver domain: {short}"
        );
        assert!(!short.contains("resolv.conf"), "{short}");

        let long = bare_name_refusal_message("n", BareNameHostError::Long);
        assert!(
            long.starts_with("Can't set long node name!\nPlease check your configuration\n"),
            "{long}"
        );
        assert!(
            long.contains("a long node name needs a hostname and resolver domain")
                && long.contains("resolv.conf"),
            "a long refusal names the missing hostname/domain pair: {long}"
        );
        assert!(!long.contains("this host has no hostname;"), "{long}");
        assert!(
            short.contains("explicit n@host.") && long.contains("explicit n@host."),
            "both hints end with the explicit-escape hatch: {short} / {long}"
        );
    }
}
