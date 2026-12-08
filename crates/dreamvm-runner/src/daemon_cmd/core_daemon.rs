//! `VmIsolate` sole-authority daemon and `erl` runtime driver.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[cfg(feature = "distribution")]
use dreamvm_cluster::NodeStartOptions;
use dreamvm_core_code::code_path::CodePathMode;
use dreamvm_core_code::{
    CodePath, CodePathSources, EMBEDDED_OTP_ROOT, EmbeddedArchive, RuntimeBundle, vm_args_code_dirs,
};
use dreamvm_host_runtime::config::{
    BootMode, SchedulerConfig, SchedulerCountOp, VmConfig, launch_node,
};
use dreamvm_host_runtime::core_vm::{InitArg, VmIsolate};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName};

use super::cookie::CookieHome;
#[cfg(feature = "distribution")]
use super::dist_bringup::DistBringup;
use super::guest_args::{GuestArgs, GuestFlag, guest_flag};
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

/// Qualifies the `-sname`/`-name` boot's node name as `net_kernel:create_name/3`
/// does, before anything is prepared for it: a name with no host part (`foo` or
/// `foo@`) takes the host derived for the node name mode, and the result is
/// held to the same head and host grammar the guest's distribution start
/// applies, so a refused name never reaches cookie lookup, which can mint a
/// cookie file.
pub(super) fn qualify_boot_node(config: VmConfig) -> Result<VmConfig, DaemonError> {
    let Some(name) = config.node.as_deref() else {
        return Ok(config);
    };
    let host_part_empty = name.find('@').is_none_or(|at| at + 1 == name.len());
    let candidate = if host_part_empty {
        let head = name.strip_suffix('@').unwrap_or(name);
        let host = host_part_for_bare_name(config.node_name_mode)
            .map_err(|refusal| DaemonError::exception(bare_name_refusal_message(head, refusal)))?;
        format!("{head}@{host}")
    } else {
        name.to_owned()
    };
    #[cfg(feature = "distribution")]
    let candidate = DistBringup::qualify(&candidate, config.node_name_mode.is_long())
        .map_err(|refusal| DaemonError::exception(refusal.trim_end().to_owned()))?;
    if candidate != name {
        daemon_note!("dreamvm daemon: qualified node name {name} -> {candidate}");
    }
    Ok(VmConfig {
        node: Some(candidate),
        ..config
    })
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
    if let Some(name) = config.node.as_deref()
        && dreamvm_host_runtime::config::node_name_contradicts_domain(name, config.node_name_mode)
    {
        return Err(DaemonError::exception(format!(
            "Can't set short node name!\nPlease check your configuration\n\
             (the host part of {name} contains a dot, which only the long name \
             domain accepts; use -name instead of -sname)"
        )));
    }

    let selected_node = config.node.clone();
    let config = qualify_boot_node(config)?;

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
    let _self_tool_commands =
        expose_self_tool_commands(&environment, args.beam_env, &default_progname)
            .map_err(DaemonError::load)?;

    let mut env_tuples = std::mem::take(&mut launch_state.env);
    env_tuples.push((
        "kernel".to_owned(),
        EtfTerm::Atom(Atom::from_utf8(b"logger_level").expect("static atom")),
        EtfTerm::Atom(
            Atom::from_utf8(config.logging.level.as_bytes())
                .expect("validated log level is a static-sized atom"),
        ),
    ));

    let otp_source = daemon_otp_source(
        &args,
        &config,
        release_layout.is_some(),
        &bundle,
        &env_tuples,
    )?;
    let otp_root = match &otp_source {
        Some(OtpSource::OnDisk(root)) => root.clone(),
        Some(OtpSource::Embedded(_)) | None => PathBuf::from(EMBEDDED_OTP_ROOT),
    };

    let SchedulerCounts {
        total: scheduler_total,
        online: scheduler_online,
        dirty_cpu_total,
        dirty_cpu_online,
    } = resolve_scheduler_counts(&config.scheduler)?;

    let (vm_flags, _) = parse_launch_vm_flags(&args)?;
    let limits = resolve_core_vm_limits(&config.scheduler)?;
    // `dreamvm daemon` is the launcher; the `erl`-family tools arrive with erlexec's flags.
    let daemon = !launch_state.erlexec_prepared;
    let async_threads = resolved_async_threads(&args, config.scheduler.async_threads, daemon)?;
    let jit_startup_grace = launch_state
        .elixir_cli_startup
        .then(|| Arc::new(AtomicBool::new(true)));
    let bindir = boot_bindir(&otp_root, &bundle);
    let mut guest = assemble_guest_args(
        &args,
        &otp_root,
        &bindir,
        daemon && !args.shell,
        &default_progname,
    )?;
    let code_path = daemon_code_path(&args, &config, &bundle, &guest, &otp_root, otp_source)?;
    let elixir_present = elixir_source(config.toolchain_elixir_root.as_deref(), &bundle)?.is_some();
    let cookie_home = CookieHome::of_guest(&guest, &environment);
    #[cfg(feature = "distribution")]
    let config = with_policy_cookie(config, &cookie_home)?;
    select_guest_cookie(&mut guest.flags, &config, &cookie_home);
    select_guest_node(&mut guest, &args, selected_node.as_deref(), &config)?;
    select_guest_shutdown_time(
        &mut guest.flags,
        args.shutdown_time,
        launch_state.shutdown_timeout_ms,
    );

    let mut start_apps: Vec<String> = Vec::new();
    for app in config.boot.start_apps.iter().chain(&args.start) {
        if !start_apps.contains(app) {
            start_apps.push(app.clone());
        }
    }
    // DREAM's boot extensions run after OTP's boot script, before the command line's own
    // `-s`, `-run` and `-eval` instructions: `dreamvm_boot` starts the `dreamvm.toml [project]
    // start_apps` and `--start` applications, and for `dreamvm daemon` adds the
    // `dream_ring_buffer` logger handler. An `erl`-family tool's log output stays OTP's.
    let start_flag = guest_flag(
        "-s",
        ["dreamvm_boot", if daemon { "daemon" } else { "start" }]
            .into_iter()
            .chain(start_apps.iter().map(String::as_str)),
    );

    let unicode_stdio = dreamvm_host_runtime::core_vm::host_locale_is_utf8();
    let mut cached_boot: Option<boot_cache::BootCacheSelection> = None;
    let mut restored_image: Option<dreamvm_host_runtime::core_vm::PrevalidatedBootImage> = None;
    if config.node.is_none() && config.dist.epmd.is_none() && config.dist.erl_dist_port.is_none() {
        let mut candidate = guest.clone();
        add_boot_flags(
            &mut candidate,
            launch_state.otp_level_differs,
            &config,
            &start_flag,
            &bundle,
        );

        if let Some(sel) = boot_cache::select_boot_cache(
            &args,
            &launch_state,
            &config,
            release_layout.as_ref(),
            &vm_flags,
            &env_tuples,
            &bundle,
            &bindir,
            &candidate,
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
                &sel.capture_args,
            ) {
                // The cache is an optimisation: an image the format cannot
                // hold just boots from the captured copy without persisting.
                match img.try_to_bytes() {
                    Ok(bytes) => {
                        boot_cache::store_cached_snapshot(&sel.cache_dir, &sel.snap_path, &bytes);
                    }
                    Err(err) => tracing::debug!(
                        error = %err,
                        "not persisting an unencodable boot snapshot"
                    ),
                }
                restored_image = Some(img);
                cached_boot = Some(sel);
            }
        }
    }

    let (mut vm, restored) = restored_or_cold(
        restored_image.as_ref().map(|image| {
            build_core_vm_from_boot_snapshot(
                image,
                mode,
                scheduler_total,
                scheduler_online,
                limits,
                std::sync::Arc::clone(&environment),
                jit_startup_grace.clone(),
            )
        }),
        || {
            build_core_vm_configured_with_jit_grace(
                mode,
                scheduler_total,
                scheduler_online,
                limits,
                std::sync::Arc::clone(&environment),
                jit_startup_grace.clone(),
            )
        },
    )
    .map_err(DaemonError::load)?;
    if !restored {
        cached_boot = None;
    }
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
    #[cfg(feature = "fs")]
    vm.file_registry()
        .bind_configfd_replay(std::mem::take(&mut launch_state.config_descriptors));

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
                    break_handler::install(owner, break_mode, vm_view, config.crashdump.clone()),
                )
            }
        }
        None => (Vec::new(), None),
    };

    let mut epmd_port_override: Option<u16> = None;

    #[cfg(feature = "distribution")]
    let hooks = {
        let bringup = DistBringup {
            config: config.clone(),
            cookie_home,
            listen_port: args.listen_port,
            peer_cookies: guest_peer_cookies(&guest),
            atoms: Arc::clone(vm.atoms()),
            nodes: Arc::clone(&vm.code_server().nodes),
            dir: Arc::clone(vm.dir()),
            code_server: vm.code_server_view(),
        };
        if let Some(ref qualified_name) = config.node {
            let kernel_dist_listen_false = matches!(
                dreamvm_host_runtime::config::kernel_env_value(&env_tuples, "dist_listen"),
                Some(EtfTerm::Atom(a)) if a.as_str() == "false"
            );
            if kernel_dist_listen_false && !guest.has("dist_listen") {
                guest.insert_before_start_flags(guest_flag("-dist_listen", ["false"]));
            }
            let dist_listen = guest
                .groups("dist_listen")
                .next()
                .is_none_or(|values| values.first().is_none_or(|v| v.as_os_str() != "false"));
            if dist_listen {
                let (net_ticktime, tick_intensity) = kernel_tick_options(&env_tuples);
                // As OTP's `net_kernel:init/1` decides, only `erl_epmd` registers with an
                // EPMD; `-no_epmd` (or `epmd_mode = "none"`) leaves it out of `net_sup`.
                let erl_epmd = config.dist.epmd_mode
                    != dreamvm_host_runtime::config::EpmdMode::None
                    && config.dist.effective_epmd_module() == "erl_epmd"
                    && !guest.has("no_epmd");
                let prepared = runtime.block_on(bringup.prepare(&NodeStartOptions {
                    qualified_name: qualified_name.clone(),
                    hidden: guest.has("hidden"),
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
                .map_err(native_child_host_error)?
            } else {
                install_core_vm_subsystems(
                    &vm,
                    CoreDistAttachment::OnDemand(Arc::new(bringup)),
                    Some(tokio_handle.clone()),
                    &config.logging,
                )
                .map_err(native_child_host_error)?
            }
        } else {
            install_core_vm_subsystems(
                &vm,
                CoreDistAttachment::OnDemand(Arc::new(bringup)),
                Some(tokio_handle.clone()),
                &config.logging,
            )
            .map_err(native_child_host_error)?
        }
    };
    #[cfg(not(feature = "distribution"))]
    let _hooks = {
        let _ = (&cookie_home, &mut epmd_port_override);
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
        .map_err(native_child_host_error)?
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
            && !guest.has(key)
        {
            guest.insert_before_start_flags(guest_flag(format!("-{key}"), [port.to_string()]));
        }
    }
    add_no_epmd_for_epmd_mode_none(&mut guest, &config);
    add_boot_flags(
        &mut guest,
        launch_state.otp_level_differs,
        &config,
        &start_flag,
        &bundle,
    );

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
    if elixir_present || guest.has("elixir_root") {
        let ebin = dreamvm_host_runtime::add_elixir_support_path(
            &mut vm
                .code_path_handle()
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if let Some(ebin) = ebin {
            guest.insert_before_start_flags(guest_flag("-pz", [init_path(&ebin)]));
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
    let (init_flags, plain_args) = guest.init_arguments();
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
            &otp_root,
            &guest,
            launch_state.elixir_cli_startup
                && args.vm_args.is_none()
                && config.code_paths.is_empty(),
        );
        if let Err((used, limit)) = vm.check_memory_limit() {
            abort_and_join_task(runtime, health_listener);
            return Err(DaemonError::load(format!(
                "boot: VM memory usage ({used} bytes) exceeds configured max_memory limit ({limit} bytes)"
            )));
        }
        if let Err(e) = vm.boot_through_init(&guest.boot_args()) {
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
    let readiness = tokio_handle.spawn(async move {
        while !boot_code_server.boot_started() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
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

/// A native child host that cannot start fails the boot with a load error,
/// instead of a panic that names only a node-name invariant.
fn native_child_host_error(error: dreamvm_host_runtime::CoreBootError) -> DaemonError {
    DaemonError::load(format!("cannot start the native child host: {error}"))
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

/// The `ebin` directories of an assembled executable: its own applications,
/// then an `elixir` profile's Elixir.
pub(super) fn bundled_ebins(bundle: &RuntimeBundle) -> Vec<PathBuf> {
    let mut ebins: Vec<PathBuf> = bundle
        .applications()
        .applications()
        .iter()
        .map(|application| application.ebin_dir().to_path_buf())
        .collect();
    if let Some(elixir) = bundle.elixir_archive() {
        ebins.extend(elixir.lib_ebin_dirs());
    }
    ebins
}

/// The directories OTP's standard boot scripts put on the path.
fn standard_boot_paths(otp_ebins: &[PathBuf]) -> Vec<PathBuf> {
    ["kernel", "stdlib"]
        .into_iter()
        .filter_map(|app| otp_ebins.iter().find(|ebin| is_app_ebin(ebin, app)))
        .cloned()
        .collect()
}

/// The path the guest's boot script leaves in force (its last `{path, Dirs}`),
/// or `None` when there is no script to read and `init` refuses the boot.
fn boot_script_paths(
    guest: &GuestArgs,
    loader_path: &[PathBuf],
    otp_root: &Path,
    otp: &OtpSource,
) -> Option<Vec<PathBuf>> {
    use erly_release::boot_script::{Instruction, parse_bytes};

    let operand = guest
        .groups("boot")
        .next()
        .and_then(|values| values.first())
        .map_or(DEFAULT_BOOT_OPERAND.as_ref(), InitArg::as_os_str);
    let bytes = read_boot_file(operand, loader_path).or_else(|| {
        let file = resolve_named_boot(operand, otp)?;
        match otp {
            OtpSource::OnDisk(_) => std::fs::read(file).ok(),
            OtpSource::Embedded(archive) => archive.read_file(&file),
        }
    })?;
    let script = parse_bytes(&bytes).ok()?;
    let dirs = script
        .instructions
        .iter()
        .rev()
        .find_map(|step| match step {
            Instruction::Path(dirs) => Some(dirs),
            _ => None,
        })?;
    // `init:add_var/2`, for native paths.
    let expand = |dir: &String| {
        let Some(dir) = dir.strip_prefix('$') else {
            return Some(PathBuf::from(dir));
        };
        let (name, rest) = dir.split_once('/').unwrap_or((dir, ""));
        let value = if name == "ROOT" {
            Some(otp_root.as_os_str())
        } else {
            let bound = guest.groups("boot_var").filter_map(|values| match values {
                [key, value] if key.as_os_str() == name => Some(value.as_os_str()),
                _ => None,
            });
            bound.last()
        };
        let mut path = value?.to_owned();
        path.push("/");
        path.push(rest);
        Some(PathBuf::from(path))
    };
    dirs.iter().map(expand).collect()
}

/// The path sources the launch's own options give, without an OTP runtime.
fn launch_path_sources(
    args: &DaemonArgs,
    config: &VmConfig,
    bundle: &RuntimeBundle,
) -> Result<CodePathSources, DaemonError> {
    let launch = args.launch_flags()?;
    let mode = match config.boot.boot_mode {
        BootMode::Embedded => CodePathMode::Embedded,
        BootMode::Interactive | BootMode::Minimal => CodePathMode::Interactive,
    };
    let dirs = vm_args_code_dirs(&launch.flags);
    let pa = match mode {
        CodePathMode::Embedded => dirs.pa,
        // `code_server:add_pa_pz/3` puts each directory in front of the last.
        CodePathMode::Interactive => {
            let mut pa: Vec<PathBuf> = launch
                .flags
                .flags_named("-pa")
                .flat_map(|flag| flag.args.iter().map(PathBuf::from))
                .collect();
            pa.reverse();
            pa
        }
    };
    Ok(CodePathSources {
        mode,
        pa,
        pz: dirs.pz,
        explicit_path: explicit_path(&launch.flags),
        erl_libs: effective_beam_environment_value(args, "ERL_LIBS"),
        dream_toml_paths: config.code_paths.clone(),
        bundled_paths: bundled_ebins(bundle),
        ..CodePathSources::default()
    })
}

/// The OTP runtime a launch boots, or `None` when it configures none and needs none.
fn daemon_otp_source(
    args: &DaemonArgs,
    config: &VmConfig,
    has_release_layout: bool,
    bundle: &RuntimeBundle,
    env_tuples: &[EnvTuple],
) -> Result<Option<OtpSource>, DaemonError> {
    let resolve = || resolve_otp_source(args, config.toolchain_otp_root.as_deref(), bundle);
    let configured = explicit_otp_root(args)?.is_some()
        || std::env::var_os("DREAMVM_OTP_ROOT").is_some_and(|v| !v.is_empty())
        || config.toolchain_otp_root.is_some()
        || bundle.has_otp();
    if configured {
        return resolve().map(Some);
    }
    let on_path = CodePath::from_sources(&launch_path_sources(args, config, bundle)?)
        .get_path()
        .iter()
        .find(|ebin| is_kernel_ebin(ebin))
        .and_then(|ebin| ebin.ancestors().nth(3))
        .map(Path::to_path_buf);
    if let Some(root) = on_path {
        return Ok(Some(OtpSource::OnDisk(root)));
    }
    let needed = args.shell
        || args.boot.is_some()
        || !args.launch_flags()?.is_empty()
        || !args.start.is_empty()
        || !config.boot.start_apps.is_empty()
        || has_release_layout
        || dreamvm_host_runtime::config::kernel_env_value(env_tuples, "sync_nodes_timeout")
            .is_some();
    if !needed {
        return Ok(None);
    }
    // A boot that needs OTP and finds none fails with the resolution error rather
    // than booting a VM with no `init` to run its start instructions.
    resolve()
        .or_else(|error| discover_otp_root_auto().map(OtpSource::OnDisk).ok_or(error))
        .map(Some)
}

/// The search path the host resolves modules on: the one OTP's code server
/// starts with, from the guest's own boot arguments and environment.
fn daemon_code_path(
    args: &DaemonArgs,
    config: &VmConfig,
    bundle: &RuntimeBundle,
    guest: &GuestArgs,
    otp_root: &Path,
    otp: Option<OtpSource>,
) -> Result<CodePath, DaemonError> {
    let mut sources = launch_path_sources(args, config, bundle)?;
    if let Some(otp) = &otp {
        sources.otp_lib_paths = otp.lib_ebins()?;
        let loader_path =
            initial_loader_path(&args.launch_flags()?.flags, &config.code_paths, bundle);
        sources.boot_paths = boot_script_paths(guest, &loader_path, otp_root, otp)
            .unwrap_or_else(|| standard_boot_paths(&sources.otp_lib_paths));
    }
    let path = runtime_code_path(&sources, otp, bundle);
    daemon_note!(
        "dreamvm daemon: code path = {} search-path entries (on-demand loading enabled)",
        path.get_path().len()
    );
    Ok(path)
}

/// `sources` as a code path that reads from the runtime's archives, and OTP's
/// preloaded modules from the runtime itself.
fn runtime_code_path(
    sources: &CodePathSources,
    otp: Option<OtpSource>,
    bundle: &RuntimeBundle,
) -> CodePath {
    let mut path = CodePath::from_sources(sources);
    let erts = sources
        .otp_lib_paths
        .iter()
        .find(|ebin| is_app_ebin(ebin, "erts"));
    path.set_preloaded_dir(erts.cloned());
    if let Some(OtpSource::Embedded(archive)) = otp {
        path.add_embedded_archive(archive);
    }
    bundle.register_archives(&mut path);
    path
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

/// Settle the cookie of a node named at boot where DREAM's cookie policy and
/// `auth` disagree about the cookie file: `auth` refuses one that other users
/// can access, and creates a missing one.
///
/// The one value read here then serves the host and, through
/// [`select_guest_cookie`], the guest. Any other file stays `auth`'s to read,
/// because OTP reads it again when `auth` restarts. Every handshake asks `auth`,
/// so a file that changes after the host read it cannot split the two.
#[cfg(feature = "distribution")]
fn with_policy_cookie(config: VmConfig, home: &CookieHome) -> Result<VmConfig, DaemonError> {
    let differs = config.node.is_some()
        && config.cookie.is_none()
        && (home.is_shared() || home.uses_empty_cookie(config.security.cookie_mode));
    if !differs {
        return Ok(config);
    }
    let cookie = Some(resolve_configured_cookie(&config, home)?);
    Ok(VmConfig { cookie, ..config })
}

/// Give OTP's `auth` the cookie the host resolved.
///
/// `auth:init_cookie/0` reads only the flags and the home cookie file. When the
/// cookie came from anywhere else, its flag replaces every flag that sets this
/// node's own cookie. `-setcookie Node Cookie` names a peer's cookie and stays.
fn select_guest_cookie(flags: &mut Vec<GuestFlag>, config: &VmConfig, home: &CookieHome) {
    let cookie = match (&config.cookie_source, &config.cookie) {
        (CookieSource::LaunchFlags, _) => return,
        (CookieSource::Disabled, _) => None,
        (_, Some(cookie)) => Some(cookie.as_str()),
        // `auth` would create the file the host is told to do without.
        (_, None) if home.uses_empty_cookie(config.security.cookie_mode) => Some(""),
        (_, None) => return,
    };
    flags.retain(|(name, values)| match name.as_str() {
        "-setcookie" => values.len() > 1,
        name => name != "-nocookie",
    });
    let winner = match cookie {
        Some(cookie) => guest_flag("-setcookie", [InitArg::value(cookie)]),
        None => guest_flag("-nocookie", [""; 0]),
    };
    flags.insert(0, winner);
}

/// The VM restored from the cached boot image, or the one `cold` builds when
/// there is no image or it cannot become this VM, and whether it was restored.
///
/// An image that validated but cannot be restored is not the boot, as a cache
/// with no image is not. A configuration both builds reject fails the cold build
/// with its own error.
fn restored_or_cold<T>(
    restore: Option<Result<T, String>>,
    cold: impl FnOnce() -> Result<T, String>,
) -> Result<(T, bool), String> {
    match restore {
        Some(Ok(vm)) => Ok((vm, true)),
        Some(Err(error)) => {
            tracing::warn!("ignoring the cached boot snapshot: {error}");
            cold().map(|vm| (vm, false))
        }
        None => cold().map(|vm| (vm, false)),
    }
}

/// Select the deadline passed to OTP init. A DREAM deadline of zero removes
/// the flag because OTP treats `-shutdown_time 0` as an immediate timeout.
fn select_guest_shutdown_time(
    flags: &mut Vec<GuestFlag>,
    cli_ms: Option<u64>,
    configured_ms: Option<u64>,
) {
    let shutdown_time = cli_ms.or_else(|| {
        if flags.iter().any(|(name, _)| name == "-shutdown_time") {
            None
        } else {
            configured_ms
        }
    });
    let Some(milliseconds) = shutdown_time else {
        return;
    };
    flags.retain(|(name, _)| name != "-shutdown_time");
    if milliseconds > 0 {
        flags.insert(0, guest_flag("-shutdown_time", [milliseconds.to_string()]));
    }
}

/// Give OTP's `kernel` the node name the host resolved.
///
/// Kernel starts distribution only from the `-name` / `-sname` flags
/// (`erl_distribution:start_link/0`). When `selected` came from elsewhere
/// (`--name`, `--sname`, `DREAMVM_NODE`, `dreamvm.toml`), its flag replaces them all, so
/// `node()` is the name this VM listens under. `config` has it qualified.
fn select_guest_node(
    guest: &mut GuestArgs,
    args: &DaemonArgs,
    selected: Option<&str>,
    config: &VmConfig,
) -> Result<(), DaemonError> {
    let Some(node) = &config.node else {
        return Ok(());
    };
    let selected = selected.map(|name| (name, config.node_name_mode));
    let explicit = args.name.is_some() || args.sname.is_some();
    if explicit || launch_node(&args.launch_flags()?.flags) != selected {
        guest
            .flags
            .retain(|(name, _)| !matches!(name.as_str(), "-name" | "-sname"));
        let flag = if config.node_name_mode.is_long() {
            "-name"
        } else {
            "-sname"
        };
        guest.insert_before_start_flags(guest_flag(flag, [InitArg::value(node)]));
    }
    Ok(())
}

/// `epmd_mode = "none"` is `-no_epmd` for the whole boot, so a VM that boots
/// unnamed and starts distribution later with `net_kernel:start/1,2` still
/// registers with no EPMD.
fn add_no_epmd_for_epmd_mode_none(guest: &mut GuestArgs, config: &VmConfig) {
    if config.dist.epmd_mode == dreamvm_host_runtime::config::EpmdMode::None
        && !guest.has("no_epmd")
    {
        guest.insert_before_start_flags(guest_flag("-no_epmd", [""; 0]));
    }
}

/// The `-setcookie Node Cookie` pairs. `auth` ignores a node named twice.
#[cfg(feature = "distribution")]
fn guest_peer_cookies(guest: &GuestArgs) -> Vec<(String, String)> {
    let text = |value: &InitArg| value.as_os_str().to_str().map(str::to_owned);
    let mut cookies = std::collections::BTreeMap::new();
    for values in guest.groups("setcookie") {
        if let [node, cookie] = values
            && let (Some(node), Some(cookie)) = (text(node), text(cookie))
        {
            cookies
                .entry(node)
                .and_modify(|cookie| *cookie = None)
                .or_insert(Some(cookie));
        }
    }
    cookies
        .into_iter()
        .filter_map(|(node, cookie)| Some((node, cookie?)))
        .collect()
}

/// Add what every boot gets last: DREAM's log level, its start instruction and
/// the configured code paths.
fn add_boot_flags(
    guest: &mut GuestArgs,
    otp_level_differs: bool,
    config: &VmConfig,
    start_flag: &GuestFlag,
    bundle: &RuntimeBundle,
) {
    // DREAM's own settings reach OTP as boot arguments. An explicit DREAM log level
    // (`--log-level`, `DREAMVM_LOG_LEVEL`, `dreamvm.toml`) overrides OTP's sources the way a
    // command-line `-kernel logger_level` overrides `-config`.
    if otp_level_differs {
        guest.insert_before_start_flags(guest_flag(
            "-kernel",
            ["logger_level", &config.logging.level],
        ));
    }
    guest.insert_before_start_flags(start_flag.clone());
    guest
        .flags
        .splice(0..0, code_server_path_groups(&config.code_paths, bundle));
}

/// The guest's boot arguments from the launch's flags and DREAM's own options.
fn assemble_guest_args(
    args: &DaemonArgs,
    otp_root: &Path,
    bindir: &Path,
    headless: bool,
    default_progname: &str,
) -> Result<GuestArgs, DaemonError> {
    let launch = args.launch_flags()?;
    let mut guest = GuestArgs {
        flags: launch
            .flags
            .flags
            .iter()
            .filter(|flag| flag.name.starts_with('-') && (flag.name != "-heart" || cfg!(unix)))
            .map(|flag| guest_flag(&flag.name, &flag.args))
            .collect(),
        bare: launch.bare.clone(),
        extra: launch.extra.clone(),
        terminal_s: launch.terminal_s.clone(),
    };

    // The configuration files keep the order `daemon_sys_config_sources` lists.
    if let Some(release) = &args.release_sys_config {
        let first = guest_flag("-config", [init_path(release)]);
        guest.flags.insert(0, first);
    }

    // DREAM's own launch options name the boot script, its variables and the
    // configuration files that OTP's `erl` takes as `-boot`, `-boot_var` and `-config`.
    if !guest.has("boot")
        && let Some(boot) = &args.boot
    {
        guest
            .flags
            .push(guest_flag("-boot", [boot_option_operand(boot)]));
    }
    for [name, value] in args.boot_var.as_chunks::<2>().0 {
        let given = guest.groups("boot_var").any(|values| {
            values
                .first()
                .is_some_and(|given| given.as_os_str() == name)
        });
        if !given {
            let value = init_path(Path::new(value));
            guest
                .flags
                .push(guest_flag("-boot_var", [name.clone(), value]));
        }
    }
    if !args.sys_config.is_empty() {
        let files = args.sys_config.iter().map(|file| init_path(file));
        guest.flags.push(guest_flag("-config", files));
    }

    // A daemon without `--shell` never reads its standard input: it boots as
    // `erl -noinput` does (erlexec records `-noshell -noinput`), so kernel's
    // `user_sup` starts `user_drv` without an Eshell that would halt the node
    // on end of input. An explicit user-control flag keeps its own selection.
    let explicit_user_mode = ["user", "nouser", "noshell", "noinput", "oldshell", "master"]
        .iter()
        .any(|flag| guest.has(flag));
    if headless && !explicit_user_mode {
        guest
            .flags
            .extend(["-noshell", "-noinput"].map(|flag| guest_flag(flag, [""; 0])));
    }

    for (variable, flag) in [
        ("RELEASE_VSN", "-release_vsn"),
        ("RELEASE_ROOT", "-release_root"),
        ("RELEASE_TMP", "-release_tmp"),
        ("RELEASE_PROG", "-release_prog"),
        ("RELEASE_COMMAND", "-release_command"),
        ("RELEASE_DISTRIBUTION", "-release_distribution"),
        ("RELEASE_NODE", "-release_node"),
    ] {
        if let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
            guest.flags.push(guest_flag(flag, [value]));
        }
    }

    // OTP's `erl` script leads with `-root`, `-bindir` (`init:boot/1` requires exactly one),
    // `-progname` and `-home`.
    let leading = [
        ("root", Some(otp_root.into())),
        ("bindir", Some(bindir.into())),
        ("progname", Some(default_progname.into())),
        ("home", std::env::var_os("HOME")),
    ];
    let leading: Vec<GuestFlag> = leading
        .into_iter()
        .filter(|(name, _)| !guest.has(name))
        .filter_map(|(name, value)| Some(guest_flag(format!("-{name}"), [value?])))
        .collect();
    guest.flags.splice(0..0, leading);
    Ok(guest)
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
) -> Result<Option<Vec<InitArg>>, DaemonError> {
    let (_, embedded, on_disk) =
        super::discover_otp_ebins_for_core_vm(None, config_otp_root, bundle)?;
    let root = match (embedded, on_disk) {
        (Some(_), _) => PathBuf::from(EMBEDDED_OTP_ROOT),
        (None, Some(root)) => root,
        (None, None) => return Ok(None),
    };
    let bindir = boot_bindir(&root, bundle);
    let mut flags = code_server_path_groups(code_paths, bundle);
    // The code server adds a group's directories to the front one by one
    // (`code_server:add_pa_pz/3`), so the highest-precedence one goes last.
    if !pa.is_empty() {
        flags.push(guest_flag("-pa", pa.iter().rev().map(|dir| init_path(dir))));
    }
    if !pz.is_empty() {
        flags.push(guest_flag("-pz", pz.iter().map(|dir| init_path(dir))));
    }
    flags.extend([
        guest_flag("-root", [&root]),
        guest_flag("-bindir", [bindir]),
        guest_flag("-progname", [invoked_program_name()]),
        guest_flag("-noshell", [""; 0]),
        guest_flag("-boot", [root.join("bin/no_dot_erlang")]),
        guest_flag("-s", ["dreamvm_boot", "start"]),
        guest_flag("-s", ["dreamvm_boot", "run_entry"]),
    ]);
    let guest = GuestArgs {
        flags,
        ..GuestArgs::default()
    };
    Ok(Some(guest.boot_args()))
}

/// The `-pa` flags that put `dreamvm.toml` `[project] code_paths` and then an assembled
/// executable's bundled application ebins (an `elixir` profile's embedded Elixir
/// applications last) on OTP's code server path, below the command line's own `-pa`
/// directories and above OTP.
///
/// A later `-pa` flag comes first on the path, so these lead the boot arguments in
/// reverse. Each directory has its own flag because interactive mode reverses the
/// directories within one and embedded mode (`init:path_flags/1`) does not.
fn code_server_path_groups(code_paths: &[PathBuf], bundle: &RuntimeBundle) -> Vec<GuestFlag> {
    let mut dirs = code_paths.to_vec();
    dirs.extend(bundled_ebins(bundle));
    dirs.iter()
        .rev()
        .map(|dir| guest_flag("-pa", [init_path(dir)]))
        .collect()
}

/// The `-bindir` `erl` passes: `erts-<vsn>/bin` under the OTP root, or for the embedded root
/// the cache directory its `inet_gethost` port program is written to.
fn boot_bindir(otp_root: &Path, bundle: &RuntimeBundle) -> PathBuf {
    dreamvm_core_code::otp_bindir(otp_root, bundle.otp_archive()).unwrap_or_else(|| {
        otp_root
            .join(format!(
                "erts-{}",
                dreamvm_host_runtime::config::PINNED_ERTS_VERSION
            ))
            .join("bin")
    })
}

// ---------------------------------------------------------------------------
// Pure OTP code-path, boot, VM-flag, and launcher shim helpers
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) enum OtpSource {
    OnDisk(PathBuf),
    Embedded(EmbeddedArchive),
}

impl OtpSource {
    /// The `ebin` directories under the root's `lib`.
    fn lib_ebins(&self) -> Result<Vec<PathBuf>, DaemonError> {
        match self {
            Self::OnDisk(root) => otp_lib_ebins_on_disk(root),
            Self::Embedded(archive) => Ok(archive.lib_ebin_dirs()),
        }
    }
}

pub(crate) fn is_app_ebin(path: &Path, app: &str) -> bool {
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

/// A `kernel[-vsn]/ebin` directory that holds the application: an empty one,
/// or one left by a failed install, is not the kernel.
pub(crate) fn is_kernel_ebin(path: &Path) -> bool {
    is_app_ebin(path, "kernel")
        && ["kernel.app", "kernel.beam"]
            .iter()
            .any(|file| path.join(file).is_file())
}

/// `--otp-root`, else the last `-root` when it names a runtime tree.
fn explicit_otp_root(args: &DaemonArgs) -> Result<Option<PathBuf>, DaemonError> {
    if args.otp_root.is_some() {
        return Ok(args.otp_root.clone());
    }
    Ok(args
        .launch_flags()?
        .flags
        .flags
        .iter()
        .rev()
        .filter(|flag| flag.name == "-root")
        .find_map(|flag| flag.args.first().map(PathBuf::from))
        .filter(|root| root.join("bin").is_dir() || root.join("lib").is_dir()))
}

pub(super) fn resolve_otp_source(
    args: &DaemonArgs,
    config_otp_root: Option<&Path>,
    bundle: &RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    resolve_otp_source_opt(explicit_otp_root(args)?.as_deref(), config_otp_root, bundle)
}

pub(super) fn resolve_otp_source_opt(
    otp_root: Option<&Path>,
    config_otp_root: Option<&Path>,
    bundle: &RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    if let Some(p) = otp_root {
        if p == Path::new("auto") {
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
        if !p.is_dir() {
            return Err(DaemonError::usage(format!(
                "--otp-root {}: not a directory (and not the literal `auto`)",
                p.display()
            )));
        }
        if !dreamvm_host_runtime::toolchain_discovery::is_valid_otp_root(p) {
            return Err(DaemonError::usage(format!(
                "--otp-root {}: not a valid OTP installation root (missing lib/kernel-*/ebin and lib/stdlib-*/ebin)",
                p.display()
            )));
        }
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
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

/// The `ebin` directories of the applications under `root/lib`, in name order.
/// A `lib` that cannot be listed in full is an error, not a shorter list: a
/// code path that silently lacks libraries fails later, far from the cause.
pub(super) fn otp_lib_ebins_on_disk(root: &Path) -> Result<Vec<PathBuf>, DaemonError> {
    super::ebin_dirs_in(&root.join("lib"), |_| true)
}

/// The `ebin` directories of the selected Elixir (`DREAMVM_ELIXIR_ROOT`, then
/// `[toolchain] elixir_root`, then the embedded one), or `None` without one.
pub(crate) fn elixir_source(
    config_elixir_root: Option<&Path>,
    bundle: &RuntimeBundle,
) -> Result<Option<Vec<PathBuf>>, DaemonError> {
    let env_root = std::env::var_os("DREAMVM_ELIXIR_ROOT")
        .filter(|root| !root.is_empty())
        .map(|raw| match raw.into_string() {
            Ok(text) => PathBuf::from(dreamvm_host_runtime::config::substitute_env_vars(&text)),
            Err(non_utf8) => PathBuf::from(non_utf8),
        });
    let (root, name) = match (&env_root, config_elixir_root) {
        (Some(root), _) => (root.as_path(), "DREAMVM_ELIXIR_ROOT"),
        (None, Some(root)) => (root, "[toolchain] elixir_root in dreamvm.toml"),
        (None, None) => return Ok(bundle.elixir_archive().map(EmbeddedArchive::lib_ebin_dirs)),
    };
    if !dreamvm_host_runtime::toolchain_discovery::is_valid_elixir_root(root) {
        return Err(DaemonError::load(format!(
            "{name} is not a valid Elixir installation root (missing lib/elixir/ebin): {}",
            root.display()
        )));
    }
    otp_lib_ebins_on_disk(root).map(Some)
}

/// The search path `dreamvm run` resolves its module on. [`run_boot_args`] gives
/// OTP's code server the same one. An OTP library directory that cannot be
/// listed is an error here as it is for `dreamvm daemon`, not a shorter path.
#[cfg(feature = "cli")]
pub(crate) fn run_code_path(
    bundle: &RuntimeBundle,
    config_otp_root: Option<&Path>,
    pa: Vec<PathBuf>,
    code_paths: Vec<PathBuf>,
    pz: Vec<PathBuf>,
) -> Result<CodePath, DaemonError> {
    let explicit_root = config_otp_root.is_some()
        || std::env::var_os("DREAMVM_OTP_ROOT").is_some_and(|root| !root.is_empty());
    let otp = match resolve_otp_source_opt(None, config_otp_root, bundle) {
        Ok(otp) => Some(otp),
        // A root the user named that cannot be used is an error; having no
        // OTP at all is not.
        Err(error) if explicit_root => return Err(error),
        Err(_) => None,
    };
    run_code_path_from(otp, bundle, pa, code_paths, pz)
}

#[cfg(feature = "cli")]
fn run_code_path_from(
    otp: Option<OtpSource>,
    bundle: &RuntimeBundle,
    pa: Vec<PathBuf>,
    code_paths: Vec<PathBuf>,
    pz: Vec<PathBuf>,
) -> Result<CodePath, DaemonError> {
    let otp_lib_paths = match &otp {
        Some(otp) => otp.lib_ebins()?,
        None => Vec::new(),
    };
    let sources = CodePathSources {
        pa,
        pz,
        erl_libs: std::env::var_os("ERL_LIBS"),
        dream_toml_paths: code_paths,
        bundled_paths: bundled_ebins(bundle),
        boot_paths: standard_boot_paths(&otp_lib_paths),
        otp_lib_paths,
        ..CodePathSources::default()
    };
    Ok(runtime_code_path(&sources, otp, bundle))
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
pub(super) struct SchedulerCounts {
    pub(super) total: usize,
    pub(super) online: usize,
    pub(super) dirty_cpu_total: usize,
    pub(super) dirty_cpu_online: usize,
}

/// The scheduler counts for this host.
///
/// A debug build that nobody configured runs few schedulers, which keeps
/// parallel test suites fast. Any explicit count is relative to the real host.
pub(super) fn resolve_scheduler_counts(
    config: &SchedulerConfig,
) -> Result<SchedulerCounts, DaemonError> {
    const DEBUG_TEST_PIN: usize = 2;

    let pinned = cfg!(debug_assertions)
        && config.scheduler_ops.is_empty()
        && config.scheduler_percentages.is_none()
        && config.dirty_cpu_ops.is_empty()
        && config.dirty_cpu_percentages.is_none()
        && std::env::var_os("DREAMVM_SCHEDULERS_NO_TEST_PIN").is_none();
    if pinned {
        return fold_scheduler_counts(config, DEBUG_TEST_PIN, DEBUG_TEST_PIN);
    }
    let online = std::thread::available_parallelism().map_or(1, usize::from);
    fold_scheduler_counts(
        config,
        configured_cpus().unwrap_or(online).max(online),
        online,
    )
}

/// Logical CPUs the host is configured with, as ERTS counts them: including any
/// that are offline or outside this process's affinity mask. `None` when the
/// platform does not say.
fn configured_cpus() -> Option<usize> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use nix::unistd::{SysconfVar, sysconf};
        let count = sysconf(SysconfVar::_NPROCESSORS_CONF).ok().flatten()?;
        usize::try_from(count).ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    None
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

fn beam_env_lookup(args: &DaemonArgs, key: &str) -> Option<String> {
    let value = match assigned_value(&args.beam_env_set, key) {
        Some(value) => value.to_owned(),
        None if args.beam_env == BeamEnvMode::Inherit => std::env::var_os(key)?,
        None => return None,
    };
    value.into_string().ok().filter(|value| !value.is_empty())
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
    configured_async_threads: Option<u32>,
    is_daemon: bool,
) -> Result<usize, DaemonError> {
    if let Some(requested) = parse_launch_vm_flags(args)?.0.async_threads {
        if !(1..=1024).contains(&requested) {
            return Err(DaemonError::usage(format!(
                "bad number of async threads {requested} (+A accepts 1..1024)"
            )));
        }
        return Ok(requested as usize);
    }
    if let Some(configured) = assigned_value(&args.beam_env_set, "ERL_THREAD_POOL_SIZE") {
        return Ok(otp_async_threads_from_env(&configured.to_string_lossy()));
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
    if !is_daemon {
        return Ok(1);
    }
    Ok(dreamvm_host_runtime::config::unified::DEFAULT_ASYNC_THREADS)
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

fn boot_uses_standard_clean_script(guest: &GuestArgs) -> bool {
    // Init boots from the first `-boot`.
    guest
        .groups("boot")
        .next()
        .and_then(|values| values.first())
        .is_none_or(|boot| {
            let stem = Path::new(boot.as_os_str()).file_stem();
            stem.is_some_and(|stem| stem == "no_dot_erlang" || stem == "start_clean")
        })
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
) -> Option<GuestArgs> {
    bundle.otp_archive()?;
    if profile == boot_cache::BootCacheProfile::Elixir && bundle.elixir_archive().is_none() {
        return None;
    }
    // Mirror `run_core_node_inner`, which prepends `code_server_path_groups`
    // for every bundled Elixir launch including `dreamvm erl`.
    let mut flags = code_server_path_groups(&[], bundle);
    flags.extend([
        guest_flag("-root", [EMBEDDED_OTP_ROOT]),
        guest_flag("-bindir", [bindir]),
        guest_flag("-progname", ["erl"]),
        guest_flag("-home", ["/"]),
        guest_flag("-noshell", [""; 0]),
        guest_flag("-noinput", [""; 0]),
        // Qualified so a `no_dot_erlang.boot` in the working directory cannot
        // shadow the embedded script.
        guest_flag("-boot", ["$ROOT/no_dot_erlang"]),
    ]);
    let image = match profile {
        boot_cache::BootCacheProfile::Otp => "otp",
        boot_cache::BootCacheProfile::Elixir => {
            // As `elixir_root_flag_pair` launches the embedded Elixir.
            let lib = Path::new(dreamvm_core_code::EMBEDDED_ELIXIR_LIB);
            flags.push(guest_flag("-elixir_root", [lib]));
            flags.push(guest_flag("-pa", [lib.join("elixir/ebin")]));
            "elixir"
        }
    };
    flags.push(guest_flag(
        "-s",
        ["dreamvm_boot", "snapshot_barrier", image],
    ));
    Some(GuestArgs {
        flags,
        ..GuestArgs::default()
    })
}

fn capture_standard_boot_snapshot(
    profile: boot_cache::BootCacheProfile,
    bundle: &RuntimeBundle,
    unicode_stdio: bool,
    capture_args: &GuestArgs,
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

    let (init_flags, plain_args) = capture_args.init_arguments();
    vm.set_init_args(init_flags, plain_args);
    prewarm_boot_and_elixir_modules(
        &vm,
        &code_path,
        Path::new(EMBEDDED_OTP_ROOT),
        capture_args,
        profile == boot_cache::BootCacheProfile::Elixir,
    );
    if profile == boot_cache::BootCacheProfile::Elixir {
        prewarm_module_list_parallel(&vm, &code_path, SNAPSHOT_ELIXIR_EVAL_MODULES);
    }
    vm.enable_real_time_clock();
    if let Err(err) = vm.boot_through_init(&capture_args.boot_args()) {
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
    otp_root: &Path,
    guest: &GuestArgs,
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

    if boot_uses_standard_clean_script(guest) {
        let script_rel = format!(
            "releases/{}/no_dot_erlang.script",
            dreamvm_core_code::SUPPORTED_OTP_RELEASE
        );
        let script_path = otp_root.join(script_rel);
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

/// Validate what the emulator checks before boot: unknown `+` flags, the atom
/// table size and the scheduler counts.
pub(super) fn validate_preboot_vm_flags(
    args: &DaemonArgs,
    config: &VmConfig,
) -> Result<(), DaemonError> {
    use dreamvm_host_runtime::config::report_unrecognized_vm_flags;

    let (_, unknown) = parse_launch_vm_flags(args)?;
    report_unrecognized_vm_flags(&unknown).map_err(|e| DaemonError::usage(e.to_string()))?;
    resolve_atom_limit(config.scheduler.max_atoms)?;
    resolve_scheduler_counts(&config.scheduler)?;
    Ok(())
}

fn parse_launch_vm_flags(
    args: &DaemonArgs,
) -> Result<(dreamvm_host_runtime::config::VmFlags, Vec<String>), DaemonError> {
    dreamvm_host_runtime::config::parse_vm_flags_checked(&args.launch_flags()?.flags)
        .map_err(|error| DaemonError::emulator_flag(error.to_string()))
}

/// `+t` or `[limits] max_atoms` / `DREAMVM_MAX_ATOMS`, validated like `erl_init.c` (`bad atom table size`).
fn resolve_atom_limit(requested: Option<u64>) -> Result<dreamvm_core_word::AtomLimit, DaemonError> {
    use dreamvm_core_word::AtomLimit;

    match requested {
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

fn resolve_core_vm_limits(config: &SchedulerConfig) -> Result<CoreVmLimits, DaemonError> {
    Ok(CoreVmLimits {
        process: resolve_process_limit(config.max_processes)?,
        atom: resolve_atom_limit(config.max_atoms)?,
        slice_policy: crate::core_engine::core_slice_policy_from_config(config.slice_reductions),
        max_memory: config.max_memory,
        default_max_heap_words: config.default_max_heap_words,
    })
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
    let async_threads =
        resolved_async_threads(&default_args, config.scheduler.async_threads, false)?;
    let limits = resolve_core_vm_limits(&config.scheduler)?;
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
    #[test]
    fn epmd_mode_none_adds_no_epmd_even_for_an_unnamed_boot() {
        let none = |name: Option<&str>| VmConfig {
            node: name.map(str::to_owned),
            dist: dreamvm_host_runtime::config::DistConfig {
                epmd_mode: dreamvm_host_runtime::config::EpmdMode::None,
                ..VmConfig::default().dist
            },
            ..VmConfig::default()
        };
        for name in [None, Some("n@h")] {
            let mut guest = GuestArgs::default();
            add_no_epmd_for_epmd_mode_none(&mut guest, &none(name));
            assert!(guest.has("no_epmd"), "node {name:?}");
            // An explicit `-no_epmd` is not repeated.
            add_no_epmd_for_epmd_mode_none(&mut guest, &none(name));
            assert_eq!(guest.groups("no_epmd").count(), 1, "node {name:?}");
        }
        let mut guest = GuestArgs::default();
        add_no_epmd_for_epmd_mode_none(&mut guest, &VmConfig::default());
        assert!(!guest.has("no_epmd"));
    }

    use super::*;
    use std::sync::atomic::Ordering;

    #[cfg(feature = "cli")]
    #[test]
    fn run_settings_carry_the_configured_process_limit() {
        use dreamvm_core_actor::ProcessLimit;
        let mut config = VmConfig::default();
        let default = resolve_run_vm_settings(&config).unwrap().limits.process;
        assert_eq!(default, ProcessLimit::DEFAULT);

        config.scheduler.max_processes = Some(ProcessLimit::MIN_REQUEST);
        let configured = resolve_run_vm_settings(&config).unwrap().limits.process;
        assert_eq!(
            configured,
            ProcessLimit::from_request(ProcessLimit::MIN_REQUEST).unwrap()
        );
        assert_ne!(configured, default);
    }

    #[test]
    fn native_child_host_failure_is_a_load_error_naming_its_cause() {
        let error = native_child_host_error(dreamvm_host_runtime::CoreBootError::TokioRuntime(
            std::io::Error::other("worker threads exhausted"),
        ));
        assert_eq!(error.code, EXIT_LOAD_ERROR);
        let message = error.to_string();
        assert!(message.contains("native child host"), "{message}");
        assert!(message.contains("worker threads exhausted"), "{message}");
    }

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
            let tokens: Vec<_> = line.split_whitespace().map(Into::into).collect();
            let (flags, _) = dreamvm_host_runtime::config::parse_vm_flags_checked(
                &super::super::config::erl_flags_to_vm_args(&tokens).0,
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
            // The largest admitted percentage cannot overflow the products.
            ("+SDPcpu 2147483647", (16, 6), (16, 6)),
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
            "+SP 2147483647",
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
        .map(|(name, values)| guest_flag(name, values));
        let select = |cookie_source, cookie: Option<&str>| {
            let mut flags = flags.to_vec();
            let config = VmConfig {
                cookie_source,
                cookie: cookie.map(str::to_owned),
                ..VmConfig::default()
            };
            select_guest_cookie(&mut flags, &config, &CookieHome::default());
            let guest = GuestArgs {
                flags,
                ..GuestArgs::default()
            };
            let words: Vec<_> = guest
                .boot_args()
                .iter()
                .map(|arg| arg.as_os_str().to_string_lossy().into_owned())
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

    /// The file changes after the host read it.
    #[cfg(all(unix, feature = "distribution"))]
    #[test]
    fn a_cookie_file_auth_refuses_is_read_once_for_host_and_guest() {
        use std::os::unix::fs::PermissionsExt as _;

        let home = tempfile::tempdir().unwrap();
        let file = home.path().join(".erlang.cookie");
        std::fs::write(&file, "-first").unwrap();
        let set_mode = |mode| {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let mut guest = GuestArgs {
            flags: vec![guest_flag("-home", [home.path()])],
            ..GuestArgs::default()
        };
        let environment = dreamvm_resources::env_store::EnvStore::default();
        let cookie_home = CookieHome::of_guest(&guest, &environment);
        let named = VmConfig {
            node: Some("n@h".to_owned()),
            ..VmConfig::default()
        };

        // `auth` reads a private file itself, and an unnamed VM needs no cookie yet.
        set_mode(0o600);
        let private = with_policy_cookie(named.clone(), &cookie_home).unwrap();
        assert_eq!(private.cookie, None);
        set_mode(0o644);
        let unnamed = with_policy_cookie(VmConfig::default(), &cookie_home).unwrap();
        assert_eq!(unnamed.cookie, None);

        let config = with_policy_cookie(named, &cookie_home).unwrap();
        std::fs::write(&file, "second").unwrap();
        select_guest_cookie(&mut guest.flags, &config, &cookie_home);
        assert!(guest.flags[0] == guest_flag("-setcookie", [InitArg::value("-first")]));
        assert_eq!(
            resolve_configured_cookie(&config, &cookie_home).unwrap(),
            "-first"
        );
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

    #[test]
    fn a_cached_image_that_cannot_be_restored_falls_back_to_a_cold_build() {
        let cold = || Ok::<_, String>("cold");
        assert_eq!(
            restored_or_cold(Some(Ok("restored")), cold),
            Ok(("restored", true))
        );
        assert_eq!(restored_or_cold(None, cold), Ok(("cold", false)));
        assert_eq!(
            restored_or_cold(Some(Err("version".to_owned())), cold),
            Ok(("cold", false))
        );
        // A refusal both builds share is the cold build's own.
        assert_eq!(
            restored_or_cold(Some(Err("restore".to_owned())), || Err::<&str, _>(
                "cold".to_owned()
            )),
            Err("cold".to_owned())
        );
        assert_eq!(
            restored_or_cold(Some(Ok("restored")), || -> Result<_, String> {
                panic!("a restored VM needs no cold build")
            }),
            Ok(("restored", true))
        );
    }

    #[test]
    fn shutdown_timeout_respects_cli_guest_and_explicit_config_precedence() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("dreamvm.toml");
        let resolve_timeout = |raw| {
            std::fs::write(&file, raw).unwrap();
            let args = DaemonArgs {
                manifest: Some(file.clone()),
                ..DaemonArgs::default()
            };
            config::resolve_config(&args, None, false, &[])
                .unwrap()
                .shutdown_timeout_ms
        };
        let default = resolve_timeout("");
        assert_eq!(default, None);
        let explicit = resolve_timeout("[vm]\nshutdown_timeout = \"250ms\"\n");
        assert_eq!(explicit, Some(250));
        let guest = |ms| vec![guest_flag("-shutdown_time", [ms])];
        let flags = |mut flags: Vec<GuestFlag>, cli, configured| {
            select_guest_shutdown_time(&mut flags, cli, configured);
            flags
                .iter()
                .flat_map(|(name, values)| {
                    std::iter::once(name.clone()).chain(values.iter().map(lossy_text))
                })
                .collect::<Vec<_>>()
        };
        assert!(flags(vec![], None, default).is_empty());
        assert_eq!(flags(vec![], None, explicit), ["-shutdown_time", "250"]);
        assert_eq!(
            flags(guest("5000"), None, default),
            ["-shutdown_time", "5000"]
        );
        assert_eq!(
            flags(guest("5000"), None, explicit),
            ["-shutdown_time", "5000"]
        );
        assert_eq!(
            flags(guest("5000"), Some(125), explicit),
            ["-shutdown_time", "125"]
        );
        assert!(flags(guest("5000"), Some(0), explicit).is_empty());
    }

    #[test]
    fn configured_heap_limit_reaches_the_vms_process_default() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("dreamvm.toml");
        std::fs::write(&file, "[limits]\ndefault_max_heap_words = 65536\n").unwrap();
        let args = DaemonArgs {
            manifest: Some(file),
            ..DaemonArgs::default()
        };
        let config = config::resolve_config(&args, None, false, &[])
            .unwrap()
            .config;
        let limits = resolve_core_vm_limits(&config.scheduler).unwrap();
        let vm = build_core_vm_configured_with_jit_grace(
            CoreEngineMode::Interp,
            1,
            1,
            limits,
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            None,
        )
        .unwrap();
        let limit = vm.code_server().system_max_heap_size();
        assert_eq!(limit.size, 65536);
        assert!(limit.kill);
    }

    fn lossy_text(arg: &InitArg) -> String {
        arg.as_os_str().to_string_lossy().into_owned()
    }

    /// Library directory names are native paths: one that is not UTF-8 is
    /// still a library.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_library_directory_with_a_non_utf8_name_is_listed() {
        use std::os::unix::ffi::OsStrExt as _;

        let root = tempfile::tempdir().unwrap();
        let name = std::ffi::OsStr::from_bytes(b"odd-\xff");
        let ebin = root.path().join("lib").join(name).join("ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        assert_eq!(otp_lib_ebins_on_disk(root.path()).unwrap(), [ebin]);
    }

    #[test]
    fn a_library_directory_that_cannot_be_listed_is_an_error_not_an_empty_path() {
        let root = tempfile::tempdir().unwrap();
        let error = otp_lib_ebins_on_disk(root.path()).unwrap_err().to_string();
        assert!(
            error.contains("cannot list") && error.contains("lib"),
            "{error}"
        );

        let lib = root.path().join("lib");
        std::fs::create_dir_all(lib.join("kernel-1/ebin")).unwrap();
        std::fs::create_dir_all(lib.join("stdlib-1/ebin")).unwrap();
        std::fs::create_dir_all(lib.join("no_ebin")).unwrap();
        let listed = otp_lib_ebins_on_disk(root.path()).unwrap();
        assert_eq!(
            listed,
            [lib.join("kernel-1/ebin"), lib.join("stdlib-1/ebin")]
        );
        // A root whose `lib` is a file lists nothing either.
        let file_root = tempfile::tempdir().unwrap();
        std::fs::write(file_root.path().join("lib"), b"").unwrap();
        assert!(otp_lib_ebins_on_disk(file_root.path()).is_err());
    }

    /// `dreamvm run` resolves its module on the inventory `dreamvm daemon`
    /// does: an OTP root whose libraries cannot be listed fails the command.
    #[cfg(feature = "cli")]
    #[test]
    fn run_code_path_refuses_an_otp_root_whose_libraries_cannot_be_listed() {
        let bundle = RuntimeBundle::minimal(dreamvm_core_code::ApplicationBundle::default());
        let root = tempfile::tempdir().unwrap();
        let otp = Some(OtpSource::OnDisk(root.path().to_path_buf()));
        let error = run_code_path_from(otp, &bundle, Vec::new(), Vec::new(), Vec::new()).err();
        let error = error
            .expect("a root with no lib directory is an error")
            .to_string();
        assert!(
            error.contains("cannot list") && error.contains("lib"),
            "{error}"
        );

        let ebin = root.path().join("lib/kernel-1/ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        let otp = Some(OtpSource::OnDisk(root.path().to_path_buf()));
        let path = run_code_path_from(otp, &bundle, Vec::new(), Vec::new(), Vec::new()).unwrap();
        assert!(path.get_path().iter().any(|dir| dir == &ebin));
    }
}
