//! Environment seeding, the boot executor, boot scripts and start apps.

use super::*;

/// ADR 0011: drive the OTP-path `.boot`-script executor when the resolved
/// `[boot] controller` is `"otp"` (the default) and a `--boot` path was
/// supplied. Walks the script in order: primLoad + kernelProcess + apply,
/// blocking each apply until its MFA reaches a terminal state. A failure is
/// fatal (a real boot cannot proceed past a failed primLoad or a crashed
/// apply); the daemon surfaces it as a load error and exits.
///
/// ADR 0012: the OTP path is the canonical and only boot path. Walks the
/// script in order (primLoad + kernelProcess + apply), blocking each apply
/// until its MFA reaches a terminal state. A failure is fatal; the daemon
/// surfaces it as a load error and exits.
///
/// When no `--boot` is supplied, the daemon continues with the lazy-load-only
/// flow (apps must be started over the wire).
/// Build one `{apply,{ets,insert,[ac_tab,{{env,App,Key},Val}]}}` boot
/// instruction per env tuple, mirroring OTP `application_controller.erl:927`
/// (`set_env_l/2` writes `{{env,App,Key},Val}` into the public `ac_tab`).
///
/// Used by the `--boot` path to seed `.app`, `sys.config`, and command-line
/// environment values into `ac_tab` after the release boot script's
/// `kernelProcess(application_controller,...)` creates the table and before
/// the `Config.Provider:boot/0` / `application:start_boot/2` directives read
/// it. Without this, an embedded Elixir release sees no `sys.config` env
/// (notably the `elixir` `config_provider_init` map), so `Config.Provider`
/// finds no providers and the `config/runtime.exs` runtime config is never
/// applied. Kernel synchronization settings remain original application
/// environment values consumed by `kernel_config` under `kernel_sup`.
/// The `ets:insert(ac_tab, {{env, App, Key}, Val})` boot instruction that seeds
/// one application-environment entry.
pub(super) fn env_insert_instruction(
    app_name: &str,
    key_etf: &erly_etf::Term,
    val_etf: &erly_etf::Term,
) -> Result<dreamvm_code_server::BootInstruction, DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction};
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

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

pub(super) fn env_seed_instructions(
    env_tuples: &[EnvTuple],
) -> Result<Vec<dreamvm_code_server::BootInstruction>, DaemonError> {
    let mut out = Vec::new();
    for (app_name, key_etf, val_etf) in env_tuples {
        out.push(env_insert_instruction(app_name, key_etf, val_etf)?);
    }
    if let Some(level) = logger_level_from_env_tuples(env_tuples) {
        out.push(logger_primary_level_instruction(level));
    }
    Ok(out)
}

pub(super) fn logger_level_from_env_tuples(env_tuples: &[EnvTuple]) -> Option<erly_symbols::Atom> {
    use erly_etf::Term as EtfTerm;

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

pub(super) fn logger_primary_level_instruction(
    level: erly_symbols::Atom,
) -> dreamvm_code_server::BootInstruction {
    use dreamvm_code_server::{ApplyEntry, BootInstruction};
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    BootInstruction::Apply(ApplyEntry {
        module: Atom::from_utf8(b"logger").expect("static atom"),
        function: Atom::from_utf8(b"set_primary_config").expect("static atom"),
        args: vec![
            EtfTerm::Atom(Atom::from_utf8(b"level").expect("static atom")),
            EtfTerm::Atom(level),
        ],
    })
}

/// Splice `seed` instructions into `script` immediately after the
/// `kernelProcess(application_controller, ...)` directive (which creates
/// `ac_tab`), so the env is in place before `Config.Provider:boot/0` and the
/// app `start_boot` directives run. When no such directive exists (a boot
/// script that does not start the AC), the seeds are not inserted -- there is
/// no `ac_tab` for them to target, and they would `badarg`.
pub(super) fn splice_env_seed_after_ac(
    script: &mut dreamvm_code_server::BootScript,
    seed: Vec<dreamvm_code_server::BootInstruction>,
) -> bool {
    use dreamvm_code_server::BootInstruction;

    if seed.is_empty() {
        return false;
    }
    let ac_pos = script.instructions.iter().position(|instr| {
        matches!(instr,
            BootInstruction::KernelProcess(e)
                if e.name.as_str() == "application_controller")
    });
    let Some(pos) = ac_pos else {
        return false;
    };
    // Insert right after the AC kernelProcess directive (index pos), preserving
    // the seed order.
    let tail = script.instructions.split_off(pos + 1);
    script.instructions.extend(seed);
    script.instructions.extend(tail);
    true
}

/// Run one synchronous boot-executor batch while progressing its configured
/// distribution startup and connected peers.
///
/// Named launches pass the one retained transport through every synchronous
/// pre-serve batch. Its hook publishes scripted distribution at the original
/// kernel child's claim and drives live peers before each scheduler slot.
pub(super) fn run_boot_executor_with_distribution(
    scheduler: &mut Scheduler,
    script: &dreamvm_code_server::BootScript,
    boot_distribution: Option<&mut BootDistribution>,
    publishes_boot_status: bool,
) -> Result<(), DaemonError> {
    run_configured_boot_executor(scheduler, script, boot_distribution, |executor| {
        if publishes_boot_status {
            executor.with_init_status_lifecycle()
        } else {
            executor
        }
    })
}

/// Report this boot's progress and completion to init. Startup flags
/// (`-eval`, `-s`, `-run`, an escript) that follow run inside OTP's boot
/// process, so init must stay `starting` until they finish; the executor that
/// runs them completes the status instead.
fn init_status_lifecycle(
    executor: dreamvm_sched::BootExecutor<'_>,
    startup_flags_follow: bool,
) -> dreamvm_sched::BootExecutor<'_> {
    if startup_flags_follow {
        executor.with_deferred_init_status_lifecycle()
    } else {
        executor.with_init_status_lifecycle()
    }
}

/// Build a boot executor, let `configure` set it up, and run `script`,
/// attaching the configured distribution progress hook when one is retained.
/// The single home of that hook.
pub(super) fn run_configured_boot_executor(
    scheduler: &mut Scheduler,
    script: &dreamvm_code_server::BootScript,
    boot_distribution: Option<&mut BootDistribution>,
    configure: impl for<'a> FnOnce(dreamvm_sched::BootExecutor<'a>) -> dreamvm_sched::BootExecutor<'a>,
) -> Result<(), DaemonError> {
    let executor = configure(dreamvm_sched::BootExecutor::new(scheduler));
    let Some(distribution) = boot_distribution else {
        return executor
            .run(script)
            .map_err(|error| DaemonError::load(error.to_string()));
    };

    let runtime = tokio::runtime::Handle::current();
    let mut publication_error = None;
    let result = {
        let mut progress_hook = |scheduler: &mut Scheduler| {
            if publication_error.is_some() {
                return;
            }
            let result =
                tokio::task::block_in_place(|| runtime.block_on(distribution.progress(scheduler)));
            if let Err(error) = result {
                // Refuse the original child startup wait so its supervisor
                // unwinds through the existing boot failure path. Retain the
                // concrete listen error rather than replacing it with the
                // child's resulting nodistribution diagnostic.
                scheduler.net_kernel_start_queue().close();
                publication_error = Some(error);
            }
        };
        executor.with_progress_hook(&mut progress_hook).run(script)
    };
    match publication_error {
        Some(error) => Err(error),
        None => result.map_err(|error| DaemonError::load(error.to_string())),
    }
}

pub(super) fn run_boot_script(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    _config: &VmConfig,
    env_tuples: &[EnvTuple],
    bundle: &dreamvm_code_server::RuntimeBundle,
    boot_distribution: Option<&mut BootDistribution>,
    startup_flags_follow: bool,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::parse_boot_script;

    let Some(raw) = &args.boot else {
        // Without a boot script OTP's `erl` still runs the default `start`
        // script, so `init:script_id/0` names it; `release_handler:init/1`
        // matches on that tuple and sasl cannot start on `[]`.
        let release = dreamvm_interp::pinned_otp_version();
        let major = release.split('.').next().unwrap_or(release);
        let init_args = Arc::clone(&*scheduler.init_args());
        scheduler.set_init_args(
            init_args
                .as_ref()
                .clone()
                .with_script_id("Erlang/OTP".to_owned(), major.to_owned()),
        );
        daemon_enote!(
            "dreamvm daemon: no --boot supplied; \
             continuing with lazy-load-only flow (apps must be started over the wire)"
        );
        return Ok(());
    };

    // CB-0: resolve the value the way OTP's init.erl::get_boot/2 does. An
    // existing `.boot` file is used verbatim; a *named* boot
    // (`no_dot_erlang`/`start_clean`/...) resolves to `$ROOT/bin/<name>.boot`,
    // where `$ROOT` is the chosen OTP source (on-disk install or the embedded
    // virtual root).
    let otp = resolve_otp_source(args, bundle)?;
    let path: PathBuf = if raw.is_file() {
        raw.clone()
    } else {
        let value = raw.to_string_lossy();
        resolve_boot_value(&value, &otp).ok_or_else(|| {
            DaemonError::usage(format!(
                "cannot resolve -boot {value}: no such .boot file and no \
                 $ROOT/bin/{value}.boot found (set DREAM_OTP_ROOT, pass \
                 --otp-root <path>/auto, or build with embedded OTP)"
            ))
        })?
    };

    // Read the boot-script bytes: from the embedded blob for a virtual embedded
    // path, otherwise from disk. (The boot script's `primLoad` modules then load
    // through the code server, which is already pointed at the same source.)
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

    let init_args = Arc::clone(&*scheduler.init_args());
    scheduler.set_init_args(
        init_args
            .as_ref()
            .clone()
            .with_script_id(script.name.clone(), script.version.clone()),
    );

    // Seed the collected `.app`, `sys.config`, and command-line environment
    // into `ac_tab` from WITHIN the boot script, immediately after the
    // `kernelProcess(application_controller)` directive creates the table. On
    // the `--boot` path the release boot script runs `Config.Provider:boot/0`
    // and the per-app `application:start_boot/2` directives in this same
    // `BootExecutor::run`, before `run_start_apps` (which seeds env on the lazy
    // path) gets a turn. Without seeding here, an embedded Elixir release sees
    // an empty `ac_tab`: the `elixir` `config_provider_init` map (carried in
    // `sys.config`) is absent, so `Config.Provider` finds no providers and the
    // `config/runtime.exs` runtime config is never applied
    // (`Application.get_env` reads the unset default). OTP gets this for free
    // because its `application_controller:init/2` loads the `-config` files
    // itself at AC-start time.
    let seed = env_seed_instructions(env_tuples)?;
    let spliced = splice_env_seed_after_ac(&mut script, seed);
    if spliced {
        tracing::debug!(
            tuples = env_tuples.len(),
            "boot script: spliced sys.config/.app env seed after \
             kernelProcess(application_controller)"
        );
    }

    // The `erl_prim_loader` loader config is seeded unconditionally in
    // `run_node` (right after `configure_code_path`), before this boot path or
    // the lazy-load `run_start_apps` path runs -- so `code_server:init/3`'s
    // `erl_prim_loader:get_loader_config/0` answers `{efile, undefined}` here
    // exactly as it would in C BEAM. See `ensure_prim_loader_config` and its
    // GAP-13 call-site rationale.

    // Derive the $ROOT for boot-script `{path, ["$ROOT/..."]}` expansion.
    //
    // OTP's `init.erl::get_boot_vars/2` seeds `<<"ROOT">> => Root` where
    // `Root = get_root(Flags)` (the `-root` arg `erlexec` passes). DREAM
    // does not have `erlexec`, so we infer it from the boot file's location:
    //
    // - mix/rebar3 release: `<root>/releases/<vsn>/start.boot`
    //   -> root = boot_path.parent(releases/<vsn>)
    //              .parent(releases)
    //              .parent(root)
    //   Detection: parent dir's parent dir is named "releases".
    //
    // - OTP install: `<root>/bin/<name>.boot`
    //   -> root = boot_path.parent(bin).parent(root)
    //   Detection: parent dir is named "bin".
    //
    // OTP source: `erts/preloaded/src/init.erl::get_root/1`,
    // `get_boot_vars/2`, `fix_path/2`, `add_var/2`.
    let root_dir: Option<std::path::PathBuf> = derive_boot_root_dir(&path);
    if let Some(ref r) = root_dir {
        tracing::debug!(
            root = %r.display(),
            boot = %path.display(),
            "boot script: $ROOT derived for {{path,...}} expansion"
        );
    }

    daemon_note!(
        "dreamvm daemon: executing .boot script ({} instructions) via OTP path (ADR 0012)",
        script.instructions.len()
    );

    // Thread `--boot-var VAR VALUE` pairs into the executor so `{path,Dirs}`
    // directives that reference `$VAR` (notably `$RELEASE_LIB` for an embedded
    // mix/rebar3 release) resolve. clap captures the flag as a flat `[VAR,
    // VALUE, VAR, VALUE, ...]` list (`num_args = 2`, `Append`); pair them up.
    let boot_vars: Vec<(String, std::path::PathBuf)> = args
        .boot_var
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (pair[0].clone(), std::path::PathBuf::from(&pair[1])))
        .collect();
    let result = run_configured_boot_executor(scheduler, &script, boot_distribution, |executor| {
        let mut executor = init_status_lifecycle(executor, startup_flags_follow);
        if let Some(root) = root_dir {
            executor = executor.with_root_dir(root);
        }
        if !boot_vars.is_empty() {
            executor = executor.with_boot_vars(boot_vars);
        }
        executor
    });
    result.map_err(|e| DaemonError::load(format!("boot script: {e}")))?;

    daemon_note!("dreamvm daemon: .boot script complete");
    Ok(())
}

/// Infer the `$ROOT` value for boot-script `{path, ["$ROOT/..."]}` expansion
/// from the on-disk location of the `.boot` file.
///
/// Two layouts are recognised:
///
/// - Mix/rebar3 release: `<root>/releases/<vsn>/<name>.boot`
///   The parent chain is `<vsn> -> releases -> <root>`, detected by checking
///   that `boot_path.parent().parent()` is named `"releases"`.
///
/// - OTP install: `<root>/bin/<name>.boot`
///   The parent chain is `bin -> <root>`, detected by checking that
///   `boot_path.parent()` is named `"bin"`.
///
/// Returns `None` when neither layout matches (e.g. an arbitrary path).
///
/// OTP source: `erts/preloaded/src/init.erl::get_root/1` reads the `-root`
/// flag that `erlexec` injects; DREAM derives the equivalent from the boot file
/// location since it does not run `erlexec`.
pub(super) fn derive_boot_root_dir(boot_path: &std::path::Path) -> Option<std::path::PathBuf> {
    let vsn_dir = boot_path.parent()?; // .../releases/<vsn>  OR  .../bin
    let releases_or_bin = vsn_dir.parent()?; // .../releases         OR  root

    // Case 1: mix/rebar3 release -- parent is named "releases".
    if releases_or_bin
        .file_name()
        .map(|n| n == "releases")
        .unwrap_or(false)
    {
        return releases_or_bin.parent().map(|p| p.to_path_buf());
    }

    // Case 2: OTP install -- parent dir is named "bin".
    if vsn_dir.file_name().map(|n| n == "bin").unwrap_or(false) {
        return Some(releases_or_bin.to_path_buf());
    }

    None
}

/// Phase 6.0: auto-start the apps in the resolved `start_apps` list via
/// `application:ensure_all_started/1`. The list is the union of
/// `dream.toml [boot] start_apps` (file rung) and `--start` CLI flags (CLI
/// apps appended after file apps, deduplicated first-occurrence wins).
///
/// `boot_script_ran`: whether a `.boot` script was executed before this call.
/// When `false`, prepends a `KernelProcess(logger_server)` preamble to
/// bootstrap the logger.
pub(super) fn run_start_apps(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    config: &VmConfig,
    boot_script_ran: bool,
    env_tuples: &[EnvTuple],
    boot_distribution: Option<&mut BootDistribution>,
    startup_flags_follow: bool,
) -> Result<Vec<String>, DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
    use dreamvm_sched::{kernel_app_keys_from_code_path, pack_app_descriptor_etf};
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    // Merge: file rung first, then CLI flags appended; deduplicate
    // first-occurrence wins (stable order preserved).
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
        // An interactive shell lives under kernel's supervision tree
        // (user_sup -> user_drv -> group -> shell); `erl` always boots
        // kernel via the default .boot script. With no boot source at
        // all, synthesize the same so a bare `dreamvm erl` gets a REPL.
        apps.push("kernel".to_string());
    }

    // R5b: split off distributed apps. An app named in `kernel:distributed`
    // must NOT be started in this pre-barrier auto-start pass -- if it were,
    // each node would run `find_start_node` before the sync_nodes barrier has
    // connected the mandatory peers, so every node would see only itself as
    // reachable and elect itself the primary (two primaries, not one). Instead
    // the distributed apps are returned to the caller and started AFTER
    // kernel startup connects the peers, so dist_ac's `find_start_node` reads
    // the real cluster `nodes()` set and exactly the first-reachable node starts
    // the app. Non-distributed apps keep their EXACT pre-barrier start order.
    //
    // OTP ordering: `dist_ac` (a `kernel_sup` child started only when
    // `kernel:distributed` is set, kernel.erl::start_dist_ac/0) takes control
    // of each distributed app at boot, then the `sync_nodes` barrier
    // (`kernel_config:sync_nodes/0`) connects mandatory peers, then `sync_dacs`
    // (dist_ac.erl:203) lets the DACs agree, and only then does the boot-script
    // app-start list reach the distributed app -- by which point all nodes share
    // the same reachable set. DREAM's simplified dist_ac drops `sync_dacs` but
    // preserves the load-bearing ordering: the distributed app starts strictly
    // after the barrier. See `docs/design/distribution/release-handling-and-dist-applications.md`.
    let distributed = distributed_app_names(env_tuples);
    let deferred: Vec<String> = apps
        .iter()
        .filter(|a| distributed.contains(*a))
        .cloned()
        .collect();
    apps.retain(|a| !distributed.contains(a));

    // Start the original kernel before deferred application placement. A
    // bare daemon with an explicit synchronization policy also needs that
    // application to consume it. Presence alone selects admission: the real
    // kernel_config validates the raw value, including malformed timeouts.
    // ensure_all_started remains idempotent when a boot script started kernel.
    let sync_configured =
        dreamvm_config::kernel_env_value(env_tuples, "sync_nodes_timeout").is_some();
    if (!deferred.is_empty() || sync_configured) && !apps.iter().any(|a| a == "kernel") {
        apps.insert(0, "kernel".to_string());
    }

    if apps.is_empty() && deferred.is_empty() {
        return Ok(deferred);
    }

    let mut instructions: Vec<BootInstruction> = Vec::new();

    // Chain A item 5: when DREAM is booting synthetically (no `--boot` script),
    // prepend a `kernelProcess(application_controller, start, [PackedKernel])`
    // directive. This is the OTP-faithful start of the application controller:
    // `application_controller:start(KernelApp)` (kernel/src/application_controller.erl:198)
    // spawns the AC, which registers itself and creates `ac_tab`, then awaits
    // the `{ack, AC, ok}` handshake. The `KernelApp` arg is the packed
    // `{application, kernel, [...]}` term `systools_make:pack_app/1` produces
    // from `kernel.app`.
    //
    // If kernel.app is not on the code path, we skip the directive and fall
    // through to the legacy logger preamble; this preserves the unit-test
    // boot path (no real OTP install present) without flapping CI.
    let atoms = scheduler.arc_atom_table();
    // A real `.boot` script already started AC; do not double-start.
    if !boot_script_ran {
        match kernel_app_keys_from_code_path(&scheduler.code_path(), &atoms) {
            Ok(keys) => {
                let packed = pack_app_descriptor_etf("kernel", &keys, &atoms)
                    .map_err(|error| DaemonError::load(error.to_string()))?;
                instructions.push(BootInstruction::KernelProcess(KernelProcessEntry {
                    name: Atom::from_utf8(b"application_controller").expect("static atom"),
                    module: Atom::from_utf8(b"application_controller").expect("static atom"),
                    function: Atom::from_utf8(b"start").expect("static atom"),
                    args: vec![packed],
                }));
            }
            Err(e) => {
                tracing::info!(
                    "kernel.app not on code path ({e}); skipping synthetic \
                     kernelProcess(application_controller). Set `--vm-args` / \
                     `-pa $OTP/lib/kernel-VSN/ebin` to enable the OTP-AC boot."
                );
            }
        }
    }

    // Env-seed Apply directives: emit one `{apply, {ets, insert, [ac_tab, Object]}}`
    // per tuple, placed AFTER the kernelProcess(application_controller) instruction.
    //
    // The real OTP `application_controller:init/2` creates `ac_tab` via
    // `ets:new(ac_tab, [set, public, named_table, {read_concurrency,true}])`
    // (OTP `application_controller.erl:544`) and then loads env from the packed
    // kernel descriptor. Emitting ets:insert AFTER kernelProcess ensures AC's
    // `init/2` always runs first, which avoids the `badarg` that pre-creating
    // `ac_tab` would cause.
    //
    // When a `.boot` script was already used (`boot_script_ran`), AC is already
    // running and `ac_tab` already exists as a public named table -- the inserts
    // still work because `ac_tab` is public. We emit them in both paths so
    // sys.config env is always applied regardless of whether a boot script ran.
    //
    // OTP reference: `application_controller.erl:927` -- `set_env_l/2` writes
    // `{{env, App, Key}, Val}` into `ac_tab` at runtime. We use the same shape.
    // R5b: the `kernel:distributed` env seed is held back from this first batch.
    // OTP's `kernel_sup` reads `kernel:distributed` at kernel-start time and, if
    // present, starts its OWN `dist_ac` child (kernel.erl::start_dist_ac/0). If
    // we seeded the distributed env before `ensure_all_started(kernel)` runs,
    // kernel_sup would start the real OTP `dist_ac` -- which collides on the
    // `dist_ac` registered name with DREAM's `dreamvm_dist_ac` shim
    // (`{already_started, dist_ac}`, crashing kernel). So we mirror R5a's proven
    // ordering: start kernel WITHOUT the distributed env visible, THEN seed the
    // distributed env, THEN start `dreamvm_dist_ac`. All other env is seeded
    // up-front (it does not influence kernel_sup's child set).
    let is_kernel_distributed = |app_name: &str, key: &EtfTerm| {
        app_name == "kernel" && matches!(key, EtfTerm::Atom(a) if a.as_str() == "distributed")
    };
    let has_distributed = !boot_script_ran
        && env_tuples
            .iter()
            .any(|(app, key, _)| is_kernel_distributed(app, key));

    // Seed application environment before application startup. Hold back
    // only `kernel:distributed` while arranging the dist_ac start order.
    for (app_name, key_etf, val_etf) in env_tuples {
        if has_distributed && is_kernel_distributed(app_name, key_etf) {
            continue;
        }
        instructions.push(env_insert_instruction(app_name, key_etf, val_etf)?);
    }

    // Logger preamble: depends on whether AC ran (above) -- when AC is in
    // place, `ac_tab` is owned by the real AC gen_server and a direct
    // `ets:insert(ac_tab, ...)` from the boot script still writes through
    // because `ac_tab` is `public`.
    instructions.extend(dreamvm_logging::make_logger_preamble(
        /* include_logger_server = */ !boot_script_ran,
    ));
    if let Some(level) = logger_level_from_env_tuples(env_tuples) {
        instructions.push(logger_primary_level_instruction(level));
    }

    // Eagerly start kernel (and any non-distributed app) BEFORE the distributed
    // env + dreamvm_dist_ac so kernel_sup never starts the real OTP dist_ac.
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
    }

    // Now seed the held-back `kernel:distributed` env + start DREAM's dist_ac
    // shim. dist_ac's `init/1` reads `application:get_env(kernel, distributed)`,
    // so the env insert must precede the start. The shim registers as `dist_ac`
    // (the name OTP code expects) -- by now kernel is running with NO dist_ac of
    // its own (the env was invisible at kernel-start), so there is no collision.
    //
    // OTP reference:
    //   `lib/kernel/src/kernel.erl::start_dist_ac/0` -- kernel_sup's dist_ac
    //     child spec, gated on `kernel:distributed`.
    //   `lib/kernel/src/dist_ac.erl::start_link/0` -- registers as `dist_ac`;
    //     DREAM uses `dreamvm_dist_ac:start_link/0` as the BEAM entry point.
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

    // Configured distribution installs its native net_kernel host before
    // application boot. Reuse that owner: starting the BEAM surrogate here
    // collides with the registered host and aborts named application startup.

    // (Distributed apps are NOT started here -- they are deferred to the
    // post-sync_nodes pass; see the `deferred` split above and
    // `run_deferred_distributed_apps`.)

    let script = BootScript {
        name: "start_apps".into(),
        version: "1.0".into(),
        instructions,
    };

    if deferred.is_empty() {
        daemon_note!(
            "dreamvm daemon: auto-starting {} application(s) via ensure_all_started",
            apps.len()
        );
    } else {
        daemon_note!(
            "dreamvm daemon: pre-barrier boot starting {} application(s) + dist_ac; \
             {} distributed application(s) deferred to the post-sync_nodes start pass",
            apps.len(),
            deferred.len()
        );
    }

    run_configured_boot_executor(scheduler, &script, boot_distribution, |executor| {
        if boot_script_ran {
            executor
        } else {
            init_status_lifecycle(executor, startup_flags_follow)
        }
    })
    .map_err(|e| DaemonError::load(format!("start_apps: {e}")))?;

    for app in &apps {
        daemon_note!("dreamvm daemon: started application {app}");
    }
    Ok(deferred)
}

/// R5b: start the deferred distributed applications after the `sync_nodes`
/// barrier (or immediately, on a non-distributed node).
///
/// Each app is started via `application:ensure_all_started/1`, the same boot
/// instruction `run_start_apps` uses for non-distributed apps. Because dist_ac
/// took control of these apps at boot (`control_application/1`), the real
/// `application_controller` routes the start request through dist_ac, which runs
/// `find_start_node` over the now-connected `nodes()` set and starts the app
/// only on the primary (first reachable node in the configured list). On a
/// standby node dist_ac replies `not_started` and the AC leaves the app
/// loaded-but-not-running -- so `ensure_all_started` still returns `{ok, _}` on
/// every node (the placement decision is not an error).
///
/// OTP refs: `application_controller.erl:84-122` (the `ac_start_application_*`
/// protocol), `dist_ac.erl:1067` (`find_start_node`).
pub(super) fn run_deferred_distributed_apps(
    scheduler: &mut Scheduler,
    apps: &[String],
    boot_distribution: Option<&mut BootDistribution>,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    if apps.is_empty() {
        return Ok(());
    }

    let mut instructions: Vec<BootInstruction> = Vec::with_capacity(apps.len());
    for app in apps {
        let app_atom = Atom::from_utf8(app.as_bytes()).map_err(|e| {
            DaemonError::usage(format!(
                "invalid distributed application name {app:?}: {e} \
                 (OTP atom names must be valid UTF-8 and at most 255 bytes)"
            ))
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

    daemon_note!(
        "dreamvm daemon: post-sync_nodes placement: starting {} distributed application(s) \
         via ensure_all_started (dist_ac elects the primary)",
        apps.len()
    );

    run_boot_executor_with_distribution(scheduler, &script, boot_distribution, false)
        .map_err(|e| DaemonError::load(format!("start_distributed_apps: {e}")))?;

    for app in apps {
        daemon_note!(
            "dreamvm daemon: distributed application {app} placement complete \
             (running on the primary; loaded-not-running on standbys)"
        );
    }
    Ok(())
}

/// Extract the application names listed in the `kernel:distributed` env value.
///
/// The `distributed` env carries `[{App, [Node...]} | {App, Time, [Node...]}]`
/// (OTP `kernel_app(6)` + `dist_ac.erl:1361-1374`). The app names are the first
/// element of each tuple; we collect them so the daemon boot path can defer
/// starting those apps until after the `sync_nodes` barrier (R5b).
///
/// Only the LAST `kernel:distributed` entry wins (env tuples arrive in
/// lowest-to-highest precedence order; the final write is the effective value),
/// mirroring the ETS last-wins seeding `run_start_apps` performs.
pub(super) fn distributed_app_names(env_tuples: &[EnvTuple]) -> Vec<String> {
    use erly_etf::Term as EtfTerm;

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
            // `{App, _Nodes}` or `{App, _Time, _Nodes}` -- App is element 0.
            EtfTerm::Tuple(t) => match t.first() {
                Some(EtfTerm::Atom(a)) => Some(a.as_str().to_owned()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Register the `init` io relay before any application master can start.
///
/// `application_master:init/3` resolves `group_leader() == whereis(init)` once,
/// at its own start, recording the atom `init` when it holds and the raw group
/// leader pid when it does not. `relay_to_group_leader/2` then forwards every
/// later io_request to what it recorded, and only the atom form is re-resolved
/// to `whereis(user)` per request (`lib/kernel/src/application_master.erl`).
///
/// The boot driver that runs the `.boot` script and the start-apps batch is
/// transient. With `init` unregistered, that test was false for every
/// application master, each recorded the driver's pid, and once the driver
/// exited an io_request relayed through an application's own group leader was
/// delivered to a dead process: no output, no `io_reply`, and a caller parked
/// forever on an otherwise idle VM. `io:format/2` from any process under an
/// application is such a caller.
///
/// Registering `init` here restores OTP's order: `init:boot/1` registers itself
/// before it reads the boot script (`erts/preloaded/src/init.erl`), so it is
/// already the group leader of everything boot starts, it outlives boot, and it
/// relays io_requests to whichever process holds `user` when the request
/// arrives. `dreamvm_user_io`'s `init` sink already performs that relay; before
/// this it was simply never anyone's group leader.
///
/// Idempotent: `ensure_init_relay/0` is `whereis` guarded, and the later
/// `register_kernel_io_processes` bring-up guards the same name.
pub(super) fn register_init_relay(
    scheduler: &mut Scheduler,
    boot_distribution: Option<&mut BootDistribution>,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use erly_symbols::Atom;

    let script = BootScript {
        name: "init_relay".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"dreamvm_user_io").expect("static atom"),
            function: Atom::from_utf8(b"ensure_init_relay").expect("static atom"),
            args: vec![],
        })],
    };

    run_boot_executor_with_distribution(scheduler, &script, boot_distribution, false)
        .map_err(|e| DaemonError::load(format!("init relay bring-up: {e}")))?;
    dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(scheduler)
        .map_err(|e| DaemonError::load(format!("init identity admission: {e}")))
}

/// Admit ordinary CLI candidates through code's path-ordered batch loader.
/// This is not a boot-script primLoad and contributes no fetch_loaded notices.
pub(super) fn activate_elixir_cli_cohort(
    scheduler: &mut Scheduler,
    boot_distribution: Option<&mut BootDistribution>,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use erly_etf::Term;
    use erly_symbols::Atom;

    let modules = dreamvm_sched::ELIXIR_STARTUP_PREWARM_COHORT
        .iter()
        // Expression-dependent and sibling-application candidates stay warm in
        // source-keyed preparation without loading before `elixir:start/2`
        // installs sibling application paths or the expression demands them.
        .filter(|name| {
            !matches!(
                **name,
                "Elixir.IO"
                    | "Elixir.Logger"
                    | "Elixir.Logger.App"
                    | "Elixir.Logger.Formatter"
                    | "Elixir.Logger.Utils"
                    | "elixir_aliases"
                    | "elixir_interpolation"
            )
        })
        .map(|name| Term::Atom(Atom::from_utf8(name.as_bytes()).expect("static module atom")))
        .collect();
    let script = BootScript {
        name: "elixir_cli_modules".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::known("code"),
            function: Atom::known("ensure_modules_loaded"),
            args: vec![Term::List {
                elements: modules,
                tail: Box::new(Term::Nil),
            }],
        })],
    };
    run_configured_boot_executor(scheduler, &script, boot_distribution, |executor| executor)
}
