//! Release layout, configuration resolution, logging levels and `vm.args`.

use super::*;

/// Resolve the active OTP release root and discover the release layout.
///
/// Precedence (highest first):
/// 1. `--release-root <DIR>` CLI flag.
/// 2. `DREAM_RELEASE_ROOT` environment variable.
/// 3. Auto-detect: walk upward from the running binary's directory looking for
///    a `releases/` + `lib/` sibling pair.
///
/// Returns `None` when no release layout is detected (any step fails or the
/// discovered root does not have a valid `releases/start_erl.data`). The
/// caller falls back to the existing config-only behaviour without error.
pub(super) fn resolve_release_layout(
    args: &DaemonArgs,
) -> Option<crate::release_layout::ReleaseLayout> {
    use crate::release_layout::{autodetect_release_root, discover_release_layout};

    // Step 1: explicit CLI flag.
    if let Some(root) = &args.release_root {
        let layout = discover_release_layout(root);
        if layout.is_none() {
            tracing::warn!(
                root = %root.display(),
                "--release-root was set but no valid OTP release layout was found there \
                 (missing releases/start_erl.data, sys.config, or vm.args). \
                 Falling back to config-only mode."
            );
        }
        return layout;
    }

    // Step 2: environment variable.
    if let Ok(root_str) = std::env::var("DREAM_RELEASE_ROOT")
        && !root_str.is_empty()
    {
        let root = std::path::PathBuf::from(&root_str);
        let layout = discover_release_layout(&root);
        if layout.is_none() {
            tracing::warn!(
                root = %root.display(),
                "DREAM_RELEASE_ROOT is set but no valid OTP release layout was found there. \
                 Falling back to config-only mode."
            );
        }
        return layout;
    }

    // Step 3: auto-detect from binary location.
    let bin_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));

    if let Some(bin_dir) = bin_dir
        && let Some(root) = autodetect_release_root(&bin_dir)
        && let Some(layout) = discover_release_layout(&root)
    {
        tracing::info!(
            root = %root.display(),
            release_vsn = %layout.release_vsn,
            "release auto-discovery: found OTP release layout"
        );
        return Some(layout);
    }

    None
}

/// Fill the launcher details implied by a standard OTP release tree.
///
/// `--release-root` is a launch interface, not merely a shortcut for locating
/// two config files. Mix's generated script selects `start.boot`, binds
/// `$RELEASE_LIB`, and exports the paths consumed by `Config.Provider`. DREAM
/// supplies the same mechanical defaults while leaving explicit CLI options,
/// `--beam-env-set`, and inherited environment variables in control.
pub(super) fn apply_release_layout_defaults(
    args: &mut DaemonArgs,
    layout: &crate::release_layout::ReleaseLayout,
) {
    if args.vm_args.is_none() {
        args.vm_args = std::env::var_os("RELEASE_VM_ARGS")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
    }
    if args.sys_config.is_empty()
        && let Some(value) =
            std::env::var_os("RELEASE_SYS_CONFIG").filter(|value| !value.is_empty())
    {
        let base = PathBuf::from(value);
        args.sys_config.push(if base.is_file() {
            base
        } else {
            base.with_extension("config")
        });
    }
    if args.boot.is_none() {
        let boot_name = std::env::var("RELEASE_BOOT_SCRIPT")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "start".to_owned());
        let raw = PathBuf::from(boot_name);
        let raw = if raw.is_absolute() {
            raw
        } else {
            layout
                .boot
                .parent()
                .unwrap_or(&layout.release_root)
                .join(raw)
        };
        let boot = if raw.extension().is_some() {
            raw
        } else {
            raw.with_extension("boot")
        };
        if boot.is_file() {
            args.boot = Some(boot);
        }
    }

    let has_release_lib = args
        .boot_var
        .as_chunks::<2>()
        .0
        .iter()
        .any(|pair| pair[0] == "RELEASE_LIB");
    if !has_release_lib {
        args.boot_var.push("RELEASE_LIB".to_owned());
        args.boot_var.push(
            layout
                .release_root
                .join("lib")
                .to_string_lossy()
                .into_owned(),
        );
    }

    let sys_config = args
        .sys_config
        .last()
        .unwrap_or(&layout.sys_config)
        .with_extension("");
    let vm_args = args.vm_args.as_ref().unwrap_or(&layout.vm_args);
    let defaults = [
        (
            "RELEASE_ROOT",
            layout.release_root.to_string_lossy().into_owned(),
        ),
        ("RELEASE_VSN", layout.release_vsn.clone()),
        (
            "RELEASE_SYS_CONFIG",
            sys_config.to_string_lossy().into_owned(),
        ),
        ("RELEASE_VM_ARGS", vm_args.to_string_lossy().into_owned()),
        (
            "RELEASE_TMP",
            layout
                .release_root
                .join("tmp")
                .to_string_lossy()
                .into_owned(),
        ),
        ("RELEASE_MODE", "embedded".to_owned()),
        ("RELEASE_BOOT_SCRIPT", "start".to_owned()),
        ("RELEASE_COMMAND", "start".to_owned()),
    ];

    prepend_missing_beam_environment_defaults(args, defaults);
}

/// Stage a writable `sys.config` when a Mix release may rewrite it at boot.
///
/// Mix marks rebootable Config.Provider input with `RUNTIME_CONFIG=true`. Its
/// generated launcher copies that file under `RELEASE_TMP`, exports the copied
/// base path as `RELEASE_SYS_CONFIG`, and passes the copy to the VM. This keeps
/// the assembled release tree immutable while Config.Provider records its
/// booted state. DREAM follows the same launcher contract and keeps the
/// temporary file alive until the VM exits.
pub(super) fn prepare_release_runtime_config(
    args: &mut DaemonArgs,
    layout: &crate::release_layout::ReleaseLayout,
) -> Result<Option<tempfile::NamedTempFile>, DaemonError> {
    use std::io::Write;

    let source = args
        .sys_config
        .last()
        .cloned()
        .unwrap_or_else(|| layout.sys_config.clone());
    let contents = std::fs::read(&source).map_err(|error| {
        DaemonError::usage(format!(
            "cannot read release runtime configuration {}: {error}",
            source.display()
        ))
    })?;
    if !contents
        .windows(b"RUNTIME_CONFIG=true".len())
        .any(|window| window == b"RUNTIME_CONFIG=true")
    {
        return Ok(None);
    }

    let release_tmp = effective_beam_environment_value(args, "RELEASE_TMP")
        .map(PathBuf::from)
        .unwrap_or_else(|| layout.release_root.join("tmp"));
    std::fs::create_dir_all(&release_tmp).map_err(|error| {
        DaemonError::usage(format!(
            "cannot prepare release runtime configuration in {}: {error}. Set RELEASE_TMP to a writable directory",
            release_tmp.display()
        ))
    })?;

    let mut staged = tempfile::Builder::new()
        .prefix("dreamvm-")
        .suffix(".runtime.config")
        .tempfile_in(&release_tmp)
        .map_err(|error| {
            DaemonError::usage(format!(
                "cannot create a writable release runtime configuration in {}: {error}. Set RELEASE_TMP to a writable directory",
                release_tmp.display()
            ))
        })?;
    staged.write_all(&contents).map_err(|error| {
        DaemonError::usage(format!(
            "cannot copy release runtime configuration to {}: {error}. Set RELEASE_TMP to a writable directory",
            staged.path().display()
        ))
    })?;
    staged.flush().map_err(|error| {
        DaemonError::usage(format!(
            "cannot finish the release runtime configuration copy at {}: {error}",
            staged.path().display()
        ))
    })?;

    let staged_config = staged.path().to_path_buf();
    if let Some(last) = args.sys_config.last_mut() {
        *last = staged_config.clone();
    } else {
        args.sys_config.push(staged_config.clone());
    }
    set_beam_environment_assignment(
        args,
        "RELEASE_SYS_CONFIG",
        staged_config
            .with_extension("")
            .to_string_lossy()
            .into_owned(),
    );

    Ok(Some(staged))
}

pub(super) fn effective_beam_environment_value(
    args: &DaemonArgs,
    name: &str,
) -> Option<std::ffi::OsString> {
    let mut value = match args.beam_env {
        BeamEnvMode::Inherit => std::env::var_os(name),
        BeamEnvMode::Empty => None,
    };
    for assignment in &args.beam_env_set {
        if let Some((key, assigned)) = assignment.split_once('=')
            && key == name
        {
            value = Some(assigned.into());
        }
    }
    value.filter(|value| !value.is_empty())
}

pub(super) fn set_beam_environment_assignment(args: &mut DaemonArgs, name: &str, value: String) {
    args.beam_env_set.retain(|assignment| {
        assignment
            .split_once('=')
            .is_none_or(|(key, _)| key != name)
    });
    args.beam_env_set.push(format!("{name}={value}"));
}

/// Add release variables whose defaults depend on resolved VM settings.
pub(super) fn apply_resolved_release_environment(
    args: &mut DaemonArgs,
    layout: &crate::release_layout::ReleaseLayout,
    config: &VmConfig,
) {
    let distribution = std::env::var("RELEASE_DISTRIBUTION")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            if config.node.is_some() {
                match config.node_name_mode {
                    NodeNameMode::Short => "sname".to_owned(),
                    NodeNameMode::Long => "name".to_owned(),
                }
            } else {
                "none".to_owned()
            }
        });
    let node = config
        .node
        .clone()
        .unwrap_or_else(|| layout.release_name.clone());
    let mut defaults = vec![
        ("RELEASE_NAME", layout.release_name.clone()),
        ("RELEASE_NODE", node),
        ("RELEASE_DISTRIBUTION", distribution),
    ];
    if let Some(cookie) = config.cookie.clone() {
        defaults.push(("RELEASE_COOKIE", cookie));
    }

    prepend_missing_beam_environment_defaults(args, defaults);
}

pub(super) fn prepend_missing_beam_environment_defaults(
    args: &mut DaemonArgs,
    defaults: impl IntoIterator<Item = (&'static str, String)>,
) {
    let explicit_names: std::collections::HashSet<String> = args
        .beam_env_set
        .iter()
        .filter_map(|assignment| assignment.split_once('=').map(|(name, _)| name.to_owned()))
        .collect();
    let mut missing = Vec::new();
    for (name, value) in defaults {
        let inherited = args.beam_env == BeamEnvMode::Inherit && std::env::var_os(name).is_some();
        if !inherited && !explicit_names.contains(name) {
            missing.push(format!("{name}={value}"));
        }
    }
    missing.append(&mut args.beam_env_set);
    args.beam_env_set = missing;
}

/// Build the resolved [`VmConfig`] from the daemon's flags, environment, any
/// `dream.toml`, and the forward-compat `vm.args`-style flags.
///
/// Precedence (highest first): explicit `--name`/`--cookie`/`--log-level`
/// flags, then the projected `vm.args` flags (same CLI rung, explicit wins via
/// `merge_over`), then environment, then `dream.toml`, then defaults. B2 owns
/// the fold; this only assembles the override structs.
///
/// Release layout: when an OTP release tree is detected (via `--release-root`,
/// `DREAM_RELEASE_ROOT`, or auto-detect), the discovered `sys.config` and
/// `vm.args` are inserted as *defaults* below any explicit CLI flags. The full
/// precedence for those two sources is therefore:
///
///   CLI `--sys-config` / `--vm-args` > release-discovered defaults > nothing
///
/// The `+P`/`+e`/`+S`/`+K`/`+stbt` capacity flags from `vm.args` are parsed
/// here and threaded into `resolve` so `VmConfig::scheduler` reflects the
/// operator's intent even before the scheduler subsystem is live. The live
/// wiring (calling `set_max_processes`, `set_max_tables`, etc.) still happens
/// later in `configure_vm_flags` once the scheduler is constructed.
pub(super) fn resolve_config(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    launch_state: Option<&DaemonLaunchState>,
) -> Result<VmConfig, DaemonError> {
    // Effective vm.args path: CLI `--vm-args` wins (highest precedence); absent
    // -> release-discovered vm.args (when a layout was found). This is threaded
    // into `projected_vm_args` and `collect_vm_args_flags` so the release
    // vm.args participates in the OTP-flag projection and `+P`/`+e` parsing.
    let effective_vm_args: Option<&Path> = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.map(|l| l.vm_args.as_path()));

    let is_erlexec = launch_state.is_some_and(|ls| ls.erlexec_prepared);
    let mut file = load_dream_toml_for_runtime(
        args.config.as_deref(),
        args.profile.as_deref(),
        if is_erlexec {
            dreamvm_host_runtime::config::unified::SubcommandKind::Run
        } else {
            dreamvm_host_runtime::config::unified::SubcommandKind::Daemon
        },
    )?;
    if is_erlexec && args.config.is_none() {
        // `erl`-family tools (`erl`, `elixir`, `iex`, `mix`, `escript`) own their own
        // application startup and keep OTP's `"notice"` logger level unless overridden
        // via `--start`, `--config`, `--log-level`, or `DREAM_LOG_LEVEL`.
        file.boot.start_apps.clear();
        file.logging.level = None;
    }

    // Validate an explicit `--epmd-address` up front so a typo'd `host:port` is
    // a loud usage error here, not a silent fall-back to the file/default at
    // resolve time (dream.toml's own `[dist] epmd` is validated by `parse`).
    if let Some(addr) = &args.epmd_address
        && addr.parse::<SocketAddr>().is_err()
    {
        return Err(DaemonError::usage(format!(
            "--epmd-address must be a host:port address, got {addr:?}"
        )));
    }

    // Validate an explicit `--epmd-mode` up front: an unrecognised value is a
    // loud usage error (never a silent fall-back to the file/default mode, so
    // an operator asking for `external` is not silently given `auto`).
    let epmd_mode = match &args.epmd_mode {
        Some(s) => match dreamvm_host_runtime::config::EpmdMode::parse_mode(s) {
            Some(mode) => Some(mode),
            None => {
                return Err(DaemonError::usage(format!(
                    "--epmd-mode must be auto|embedded|external, got {s:?}"
                )));
            }
        },
        None => None,
    };

    // The explicit flags (highest precedence at the CLI rung).
    // boot_mode has no explicit CLI flag (`--mode` is not a daemon flag);
    // it flows in from the forward-compat erl_flags / vm.args via projected_vm_args.
    let crashdump_format = args.crashdump_format.as_deref().and_then(|s| {
        let fmt = dreamvm_host_runtime::config::CrashdumpFormat::parse(s);
        if fmt.is_none() {
            eprintln!(
                "warning: unknown --crashdump-format value {s:?}; \
                 expected text|cbor|both; using default (both)"
            );
        }
        fmt
    });
    let slice_reductions = args
        .slice_reductions
        .as_deref()
        .map(dreamvm_host_runtime::config::SlicePolicyConfig::parse)
        .transpose()
        .map_err(|e| DaemonError::usage(format!("--slice-reductions: {e}")))?;
    let explicit = CliOverrides {
        node: args.name.clone(),
        node_name_mode: args.name.as_ref().map(|_| NodeNameMode::Long),
        cookie: args.cookie.clone(),
        log_level: args.log_level.clone(),
        epmd_address: args.epmd_address.clone(),
        epmd_mode,
        boot_mode: None,
        health_bind: args.healthz_addr.clone(),
        crashdump_format,
        slice_reductions,
    };

    // The forward-compat OTP flags, projected into CLI-rung overrides via B2.
    // Two sources, merged in this order (explicit wins): an `--vm-args` file
    // (the `-args_file` mechanism) and any inline `-- -name ...` trailing flags.
    // `effective_vm_args` carries the release-discovered path when no explicit
    // `--vm-args` was given.
    let from_args = projected_vm_args(args, effective_vm_args)?;
    let cli = explicit.merge_over(from_args);

    // Parse the +P/+e/+S/+K/+stbt capacity flags from vm.args so VmConfig
    // reflects the operator's intent. `collect_vm_args` expands -args_file
    // chains; `parse_vm_flags` pulls the +flags out.
    let vm_flags = collect_vm_args_flags(args, effective_vm_args)?;

    let mut env =
        EnvOverrides::from_env().map_err(|error| DaemonError::usage(error.to_string()))?;
    if let Some(layout) = release_layout {
        // A release tree defaults the domain to `sname`, matching the generated
        // launcher verbatim: Elixir's `mix release` writes
        // `RELEASE_DISTRIBUTION="${RELEASE_DISTRIBUTION:-"sname"}"` into
        // `releases/<vsn>/env.sh` (`Mix.Tasks.Release.Init`) and then passes
        // `--sname "$RELEASE_NODE"`. Keeping the default is what makes a release
        // whose `RELEASE_NODE` is dotted fail here the way it fails on OTP --
        // `net_kernel:create_hostpart/2` refuses the pair, and `run_node`
        // reproduces that refusal. Deriving `name` from the dotted node instead
        // would boot a node the upstream launcher never could.
        env.release_distribution
            .get_or_insert_with(|| "sname".to_owned());
        if env.node.is_none() && file.node.is_none() {
            env.node = std::env::var("RELEASE_NODE")
                .ok()
                .filter(|value| !value.is_empty())
                .or_else(|| Some(layout.release_name.clone()));
        }
        if env.cookie.is_none() && file.cookie.is_none() {
            env.cookie = std::env::var("RELEASE_COOKIE")
                .ok()
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    std::fs::read_to_string(layout.release_root.join("releases/COOKIE"))
                        .ok()
                        .map(|value| value.trim().to_owned())
                        .filter(|value| !value.is_empty())
                });
        }
        env.release_vsn
            .get_or_insert_with(|| layout.release_vsn.clone());
        env.release_root
            .get_or_insert_with(|| layout.release_root.to_string_lossy().into_owned());
        env.release_tmp.get_or_insert_with(|| {
            layout
                .release_root
                .join("tmp")
                .to_string_lossy()
                .into_owned()
        });
    }

    // `kernel.logger_level` is OTP's conventional startup source. Keep it as
    // the compatibility fallback when DREAM's CLI, environment, and config
    // file are all silent. An explicit DREAM setting wins and is written back
    // into the application environment later, so the BEAM logger and native
    // backend start from one value.
    if cli.log_level.is_none() && env.log_level.is_none() && file.logging.level.is_none() {
        file.logging.level = effective_otp_logger_level(
            args,
            release_layout,
            effective_vm_args,
            launch_state.and_then(|s| s.loaded_sys_config.as_deref()),
        )?;
    }

    let mut config = resolve(&cli, &env, &file, &vm_flags);
    // `epmd_module` is an OTP vm.args/init argument rather than a DREAM config
    // rung. Preserve the complete source order (vm.args first, inline flags
    // second) and resolve its two accepted spellings exactly once here so both
    // ordinary distribution and the early `-master` boundary see the same
    // effective module.
    let flags = args.effective_flags(effective_vm_args)?;
    let mut epmd_args = erly_release::config::VmArgs { flags: Vec::new() };
    if let Some(vm_args) = &flags.vm_args {
        epmd_args.flags.extend(vm_args.flags.clone());
    }
    epmd_args.flags.extend(flags.inline.flags.clone());
    let fallback;
    let env = if let Some(env) = launch_state.and_then(|s| s.prepared_env.as_deref()) {
        env
    } else {
        fallback = collect_daemon_env_tuples(
            args,
            release_layout,
            launch_state.and_then(|s| s.loaded_sys_config.as_deref()),
        )?;
        &fallback
    };
    let kernel_module = dreamvm_host_runtime::config::kernel_env_value(env, "epmd_module");
    config.dist.epmd_module = if config.node.is_some() {
        dreamvm_host_runtime::config::resolve_epmd_module(&epmd_args, kernel_module)
            .map_err(|error| DaemonError::usage(error.to_string()))?
    } else {
        // An unnamed boot does not consume registrar configuration. Preserve
        // that inert environment even when its registrar value is invalid.
        // Native on-demand startup has a separate validation/lifecycle gap.
        epmd_args
            .flags_named("-epmd_module")
            .find_map(|flag| flag.args.first().cloned())
            .or_else(|| match kernel_module {
                Some(erly_etf::Term::Atom(module)) => Some(module.as_str().to_owned()),
                _ => None,
            })
    };
    validate_logging_level(&config.logging.level)?;
    Ok(config)
}

pub(super) const LOGGING_LEVELS: &str =
    "emergency|alert|critical|error|warning|notice|info|debug|all|none";

pub(super) fn validate_logging_level(level: &str) -> Result<(), DaemonError> {
    if dreamvm_host_runtime::logging::Threshold::from_atom_name(level).is_some() {
        Ok(())
    } else {
        Err(DaemonError::usage(format!(
            "log level must be one of {LOGGING_LEVELS}, got {level:?}"
        )))
    }
}

/// Return the effective OTP `kernel.logger_level` startup value.
///
/// Application command-line environment (`-kernel logger_level LEVEL`) layers
/// over `sys.config`, matching `application_controller:get_cmd_env/1`. The
/// effective `vm.args` file is applied first and inline Erlang flags last.
/// Within one `-kernel` occurrence the first value for a repeated key wins;
/// across occurrences the later one wins, matching OTP's `get_cmd_env/1` fold.
pub(super) fn effective_otp_logger_level(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    effective_vm_args: Option<&Path>,
    loaded_sys_config: Option<&[LoadedSysConfig]>,
) -> Result<Option<String>, DaemonError> {
    let mut effective = effective_sys_config_logger_level(args, release_layout, loaded_sys_config)?;

    let flags = args.effective_flags(effective_vm_args)?;
    if let Some(loaded) = &flags.vm_args {
        effective = command_logger_level(loaded, "vm.args")?.or(effective);
    }
    effective = command_logger_level(&flags.inline, "inline Erlang flags")?.or(effective);

    Ok(effective)
}

/// Extract the last effective `logger_level` from `-kernel` application
/// environment arguments. Values use Erlang term syntax, just as OTP's
/// `application_controller:make_term/1` does.
pub(super) fn command_logger_level(
    args: &erly_release::config::VmArgs,
    display: &str,
) -> Result<Option<String>, DaemonError> {
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    let raw = args
        .flags_named("-kernel")
        .filter_map(|flag| {
            flag.args
                .as_chunks::<2>()
                .0
                .iter()
                .find(|pair| pair[0] == "logger_level")
                .map(|pair| pair[1].as_str())
        })
        .last();
    let Some(raw) = raw else {
        return Ok(None);
    };

    // Reuse the sys.config term parser rather than maintaining a second,
    // subtly different Erlang-literal parser for command-line values.
    let source = format!("[{{kernel, [{{logger_level, {raw}}}]}}].");
    let parsed = erly_release::config::parse_sys_config(source.as_bytes()).map_err(|error| {
        DaemonError::usage(format!(
            "{display}: invalid -kernel logger_level value {raw:?}: {error}"
        ))
    })?;
    let kernel = Atom::from_utf8(b"kernel").expect("static atom");
    let logger_level = Atom::from_utf8(b"logger_level").expect("static atom");
    let env = parsed.merged_env();
    let value = env
        .get(&kernel)
        .and_then(|env| env.get(&logger_level))
        .expect("synthetic logger configuration contains the requested value");

    match value {
        EtfTerm::Atom(level)
            if dreamvm_host_runtime::logging::Threshold::from_atom_name(level.as_str())
                .is_some() =>
        {
            Ok(Some(level.as_str().to_owned()))
        }
        value => Err(DaemonError::usage(format!(
            "{display}: -kernel logger_level must be one of {LOGGING_LEVELS}, got {value:?}"
        ))),
    }
}

/// Return the last effective `kernel.logger_level` from the prepared
/// `sys.config` sources. Later config files have the same last-wins precedence
/// used when the application environment is seeded.
pub(super) fn effective_sys_config_logger_level(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    loaded_sys_config: Option<&[LoadedSysConfig]>,
) -> Result<Option<String>, DaemonError> {
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    let fallback;
    let configs = if let Some(configs) = loaded_sys_config {
        configs
    } else {
        fallback = load_unprepared_file_sys_configs(args, release_layout)?;
        &fallback
    };

    let kernel = Atom::from_utf8(b"kernel").expect("static atom");
    let logger_level = Atom::from_utf8(b"logger_level").expect("static atom");
    let mut effective: Option<(String, EtfTerm)> = None;
    for loaded in configs {
        if let Some(value) = loaded
            .config
            .merged_env()
            .get(&kernel)
            .and_then(|env| env.get(&logger_level))
        {
            effective = Some((loaded.display.clone(), value.clone()));
        }
    }

    match &effective {
        None => Ok(None),
        Some((_, EtfTerm::Atom(level)))
            if dreamvm_host_runtime::logging::Threshold::from_atom_name(level.as_str())
                .is_some() =>
        {
            Ok(Some(level.as_str().to_owned()))
        }
        Some((display, value)) => Err(DaemonError::usage(format!(
            "{display}: kernel.logger_level must be one of {LOGGING_LEVELS}, got {value:?}"
        ))),
    }
}

/// Collect all `+`-prefixed VM-capacity flags from the `--vm-args` file and
/// any inline `--` erl-flags, returning a parsed [`VmFlags`].
///
/// `vm_args_path` is the effective vm.args path: `args.vm_args` (CLI explicit)
/// or a release-discovered fallback, computed by the caller. Passing `None`
/// means no vm.args file (inline erl_flags only).
///
/// This is a lightweight parse for config-resolution time (before the
/// scheduler is built). The parsed vm.args and erl flags are cached so
/// later consumers such as `configure_vm_flags` reuse them without re-reading
/// or re-parsing.
pub(super) fn collect_vm_args_flags(
    args: &DaemonArgs,
    vm_args_path: Option<&Path>,
) -> Result<VmFlags, DaemonError> {
    use dreamvm_host_runtime::config::{
        parse_scheduler_arg, parse_scheduler_percentage_arg, parse_vm_flags_checked,
    };

    let flags = args.effective_flags(vm_args_path)?;
    let collected: Vec<erly_release::config::VmFlag> = flags.combined_runtime_vm_args().flags;

    // `+S`, `+SDio`, `+SP`, `+SDcpu`, and `+SDPcpu` are startup topology
    // contracts, not advisory tuning flags. OTP aborts startup for a missing or
    // malformed value; do the same before the general unknown-flag warning path
    // can silently fall back to defaults.
    for flag in &collected {
        let value = if flag.name == "+S" {
            flag.args.first().map(String::as_str)
        } else {
            flag.name.strip_prefix("+S").filter(|value| {
                !value.is_empty()
                    && value
                        .as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_digit() || matches!(b, b':' | b'-' | b'+'))
            })
        };
        if flag.name == "+S" && value.is_none() {
            return Err(DaemonError::usage("+S requires a scheduler count"));
        }
        if let Some(value) = value
            && parse_scheduler_arg(value).is_none()
        {
            return Err(DaemonError::usage(format!(
                "invalid +S scheduler specification {value:?}; expected N, N:M, N:, or :M"
            )));
        }

        let (is_sdio, sdio_value) = if flag.name == "+SDio" {
            (true, flag.args.first().map(String::as_str))
        } else if let Some(suffix) = flag.name.strip_prefix("+SDio") {
            (
                true,
                if suffix.is_empty() {
                    flag.args.first().map(String::as_str)
                } else {
                    Some(suffix)
                },
            )
        } else {
            (false, None)
        };
        if is_sdio {
            let Some(val) = sdio_value else {
                return Err(DaemonError::usage(
                    "+SDio requires a dirty I/O scheduler count",
                ));
            };
            match val.parse::<usize>() {
                Ok(n) if (1..=1024).contains(&n) => {}
                _ => {
                    return Err(DaemonError::usage(format!(
                        "invalid +SDio dirty I/O scheduler count {val:?}; expected an integer from 1 to 1024"
                    )));
                }
            }
        }

        let (is_sp, sp_value) = if flag.name == "+SP" {
            (true, flag.args.first().map(String::as_str))
        } else if let Some(suffix) = flag.name.strip_prefix("+SP") {
            (
                true,
                if suffix.is_empty() {
                    flag.args.first().map(String::as_str)
                } else {
                    Some(suffix)
                },
            )
        } else {
            (false, None)
        };
        if is_sp {
            let Some(val) = sp_value else {
                return Err(DaemonError::usage(
                    "+SP requires a scheduler percentage specification",
                ));
            };
            if parse_scheduler_percentage_arg(val).is_none() {
                return Err(DaemonError::usage(format!(
                    "invalid +SP scheduler percentage specification {val:?}; expected P, P1:P2, P:, or :P"
                )));
            }
        }

        let (is_sdcpu, sdcpu_value) = if flag.name == "+SDcpu" {
            (true, flag.args.first().map(String::as_str))
        } else if let Some(suffix) = flag.name.strip_prefix("+SDcpu") {
            (
                true,
                if suffix.is_empty() {
                    flag.args.first().map(String::as_str)
                } else {
                    Some(suffix)
                },
            )
        } else {
            (false, None)
        };
        if is_sdcpu {
            let Some(val) = sdcpu_value else {
                return Err(DaemonError::usage(
                    "+SDcpu requires a dirty CPU scheduler count",
                ));
            };
            if parse_scheduler_arg(val).is_none() {
                return Err(DaemonError::usage(format!(
                    "invalid +SDcpu dirty CPU scheduler specification {val:?}; expected D, D1:D2, D:, or :D"
                )));
            }
        }

        let (is_sdpcpu, sdpcpu_value) = if flag.name == "+SDPcpu" {
            (true, flag.args.first().map(String::as_str))
        } else if let Some(suffix) = flag.name.strip_prefix("+SDPcpu") {
            (
                true,
                if suffix.is_empty() {
                    flag.args.first().map(String::as_str)
                } else {
                    Some(suffix)
                },
            )
        } else {
            (false, None)
        };
        if is_sdpcpu {
            let Some(val) = sdpcpu_value else {
                return Err(DaemonError::usage(
                    "+SDPcpu requires a dirty CPU scheduler percentage specification",
                ));
            };
            if parse_scheduler_percentage_arg(val).is_none() {
                return Err(DaemonError::usage(format!(
                    "invalid +SDPcpu dirty CPU scheduler percentage specification {val:?}; expected P, P1:P2, P:, or :P"
                )));
            }
        }
    }

    let synthetic = erly_release::config::VmArgs { flags: collected };
    let (vm_flags, _) = parse_vm_flags_checked(&synthetic)
        .map_err(|error| DaemonError::emulator_flag(error.to_string()))?;
    Ok(vm_flags)
}

/// Returns `true` when raw TOML uses legacy runtime section names (`[dist]`, `[code]`, `[boot]`, etc.)
/// emitted by legacy test harnesses (`dreamvm-acceptance`), allowing fallback to [`DreamToml::parse`]
/// while keeping strict `#[serde(deny_unknown_fields)]` typo rejection on both schemas.
pub(crate) fn raw_toml_uses_legacy_sections(text: &str) -> bool {
    let Ok(val) = toml::from_str::<toml::Value>(text) else {
        return false;
    };
    let Some(tbl) = val.as_table() else {
        return false;
    };
    const LEGACY_KEYS: &[&str] = &[
        "node",
        "cookie",
        "code",
        "boot",
        "dist",
        "cluster",
        "scheduler",
        "security",
        "health",
        "crashdump",
        "native",
        "release",
        "heart_command",
        "dirty_io_schedulers",
    ];
    tbl.keys().any(|k| {
        LEGACY_KEYS.contains(&k.as_str())
            && !(k == "node" && tbl.get("node").is_some_and(toml::Value::is_table))
    })
}

/// Converts a resolved [`dreamvm_host_runtime::config::unified::ResolvedDreamConfig`] into a [`DreamToml`] file-rung
/// structure so `vm.args`, `RELEASE_*`, `sys.config`, and CLI overrides layer cleanly on top.
pub(crate) fn unified_resolved_to_dream_toml(
    resolved: &dreamvm_host_runtime::config::unified::ResolvedDreamConfig,
) -> DreamToml {
    use dreamvm_host_runtime::config::unified::ConfigRung;
    let e = &resolved.effective;
    let is_non_default = |key: &str| {
        resolved
            .provenance_of(key)
            .is_some_and(|r| !matches!(r, ConfigRung::Default | ConfigRung::Env(_)))
    };
    let mut dt = DreamToml::default();
    if is_non_default("node.name") {
        dt.node = e.node_name.clone();
    }
    if is_non_default("node.cookie") {
        dt.cookie = e.cookie.clone();
    }
    dt.code.paths = e.code_paths.clone();
    dt.logging.level = is_non_default("logging.level").then(|| e.log_level.clone());
    dt.logging.ring_capacity =
        is_non_default("logging.ring_capacity").then_some(e.log_ring_capacity);
    dt.logging.format = is_non_default("logging.format").then(|| e.log_format.clone());
    dt.logging.file = is_non_default("logging.file")
        .then(|| e.log_file.clone())
        .flatten();
    dt.logging.max_no_bytes = e.log_rotation.map(|r| r.max_no_bytes);
    dt.logging.max_no_files = e.log_rotation.map(|r| r.max_no_files);
    dt.crashdump.enabled =
        is_non_default("observability.crashdump.enabled").then_some(e.crashdump.enabled);
    dt.crashdump.path = is_non_default("observability.crashdump.path")
        .then(|| e.crashdump.path.clone())
        .flatten();
    dt.crashdump.dump_seconds = is_non_default("observability.crashdump.timeout")
        .then_some(e.crashdump.dump_seconds)
        .flatten();
    dt.crashdump.format = is_non_default("observability.crashdump.format")
        .then(|| e.crashdump.format.as_str().to_owned());
    dt.scheduler.schedulers = e.schedulers;
    dt.scheduler.slice_reductions =
        is_non_default("vm.slice_reductions").then_some(e.slice_reductions);
    dt.scheduler.max_processes =
        is_non_default("limits.max_processes").then_some(e.max_processes as u64);
    dt.scheduler.max_ets_tables = is_non_default("limits.max_ets_tables")
        .then(|| u32::try_from(e.max_ets_tables).unwrap_or(u32::MAX));
    dt.dist.port_min = e.port_range.map(|(lo, _)| lo);
    dt.dist.port_max = e.port_range.map(|(_, hi)| hi);
    dt.dist.tls_cert = e.node_tls.as_ref().map(|tls| tls.cert.clone());
    dt.dist.tls_key = e.node_tls.as_ref().map(|tls| tls.key.clone());
    dt.dist.tls_ca = e.node_tls.as_ref().map(|tls| tls.ca.clone());
    dt.dist.tls_verify = e.node_tls.as_ref().map(|tls| match tls.verify {
        dreamvm_host_runtime::config::DistTlsVerify::MutualAuth => "mutual".to_owned(),
        dreamvm_host_runtime::config::DistTlsVerify::ServerAuth => "server".to_owned(),
    });
    dt.dist.epmd = e.epmd.map(|a| a.to_string());
    dt.dist.epmd_mode = is_non_default("node.epmd_mode")
        .then(|| e.epmd_mode.to_legacy_epmd_mode().as_str().to_owned());
    dt.cluster.seed_nodes = e.seed_nodes.clone();
    dt.boot.start_apps = e.start_apps.clone();
    dt.health.enabled =
        is_non_default("observability.health_bind").then_some(e.health_bind.is_some());
    dt.health.bind = e.health_bind.map(|a| a.to_string());
    dt.security.cookie_mode =
        is_non_default("node.cookie_mode").then(|| e.cookie_mode.as_str().to_owned());
    dt
}

/// Load `dream.toml` (honoring `--config`, `DREAM_CONFIG`, `--profile`, `DREAM_PROFILE`,
/// `[profiles.*]`, `[targets.*]`, and `dream.local.toml`), failing loudly when an explicit
/// `--config` or `DREAM_CONFIG` path is missing.
pub(crate) fn load_dream_toml_for_runtime(
    explicit: Option<&Path>,
    profile: Option<&str>,
    subcommand: dreamvm_host_runtime::config::unified::SubcommandKind,
) -> Result<DreamToml, DaemonError> {
    use dreamvm_host_runtime::config::unified::{
        UnifiedCliOverrides, UnifiedDreamToml, UnifiedEnvOverrides, UnifiedResolveInputs,
        host_target_triple, resolve_unified,
    };

    let env_cfg = std::env::var_os("DREAM_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let chosen_explicit = explicit.map(Path::to_path_buf).or(env_cfg);

    // If an explicit file was requested and uses legacy runtime sections, parse via DreamToml;
    // if missing, fail loudly without falling back!
    if let Some(ref exp_path) = chosen_explicit {
        let text = std::fs::read_to_string(exp_path)
            .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", exp_path.display())))?;
        if UnifiedDreamToml::parse(&text).is_err() && raw_toml_uses_legacy_sections(&text) {
            return DreamToml::parse(&text)
                .map_err(|e| DaemonError::usage(format!("{}: {e}", exp_path.display())));
        }
    }

    let base_path = PathBuf::from("dream.toml");
    if chosen_explicit.is_none() && base_path.is_file() {
        let text = std::fs::read_to_string(&base_path)
            .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", base_path.display())))?;
        if UnifiedDreamToml::parse(&text).is_err() && raw_toml_uses_legacy_sections(&text) {
            return DreamToml::parse(&text)
                .map_err(|e| DaemonError::usage(format!("{}: {e}", base_path.display())));
        }
    }

    let u_env =
        UnifiedEnvOverrides::from_process_env().map_err(|e| DaemonError::usage(e.to_string()))?;
    let u_cli = UnifiedCliOverrides {
        profile: profile.map(str::to_owned),
        config_path: explicit.map(Path::to_path_buf),
        ..UnifiedCliOverrides::default()
    };

    let base_file = if base_path.is_file() {
        let raw = std::fs::read_to_string(&base_path)
            .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", base_path.display())))?;
        Some(UnifiedDreamToml::parse(&raw).map_err(|e| {
            DaemonError::usage(format!(
                "dream.toml parse error ({}): {e}",
                base_path.display()
            ))
        })?)
    } else {
        None
    };

    let local_path = PathBuf::from("dream.local.toml");
    let local_file = if subcommand.allows_local_override() && local_path.is_file() {
        let raw = std::fs::read_to_string(&local_path).map_err(|e| {
            DaemonError::usage(format!("cannot read {}: {e}", local_path.display()))
        })?;
        Some(UnifiedDreamToml::parse(&raw).map_err(|e| {
            DaemonError::usage(format!(
                "dream.toml parse error ({}): {e}",
                local_path.display()
            ))
        })?)
    } else {
        None
    };

    let runtime_file = if let Some(rt_path) = chosen_explicit {
        let raw = std::fs::read_to_string(&rt_path)
            .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", rt_path.display())))?;
        let parsed = UnifiedDreamToml::parse(&raw).map_err(|e| {
            DaemonError::usage(format!(
                "dream.toml parse error ({}): {e}",
                rt_path.display()
            ))
        })?;
        Some((rt_path, parsed))
    } else {
        None
    };

    if base_file.is_none() && local_file.is_none() && runtime_file.is_none() {
        return Ok(DreamToml::default());
    }

    let resolved = resolve_unified(&UnifiedResolveInputs {
        subcommand,
        cli: u_cli,
        env: u_env,
        runtime_file,
        local_file,
        base_file,
        host_target: Some(host_target_triple().to_owned()),
    })
    .map_err(|e| DaemonError::usage(e.to_string()))?;

    Ok(unified_resolved_to_dream_toml(&resolved))
}

#[allow(dead_code)]
pub(super) fn load_dream_toml(explicit: Option<&Path>) -> Result<DreamToml, DaemonError> {
    load_dream_toml_for_runtime(
        explicit,
        None,
        dreamvm_host_runtime::config::unified::SubcommandKind::Daemon,
    )
}

/// Parse the forward-compat OTP flags (a `--vm-args` file plus any inline
/// trailing `-- -name ...` tokens) and project them through B2's
/// `CliOverrides::from_vm_args`. The inline flags layer over the file (inline
/// wins) at the same CLI precedence rung.
///
/// `vm_args_path` is the effective vm.args path: `args.vm_args` (CLI explicit)
/// or a release-discovered fallback, computed by the caller. Passing `None`
/// means no vm.args file (inline erl_flags only).
pub(super) fn projected_vm_args(
    args: &DaemonArgs,
    vm_args_path: Option<&Path>,
) -> Result<CliOverrides, DaemonError> {
    let mut overrides = CliOverrides::default();
    let flags = args.effective_flags(vm_args_path)?;

    if let Some(loaded) = &flags.vm_args {
        validate_mode_flag(loaded)
            .map_err(|e| DaemonError::usage(format!("vm.args -mode: {e}")))?;
        overrides = CliOverrides::from_vm_args(loaded);
    }

    if !flags.inline.flags.is_empty() {
        validate_mode_flag(&flags.inline)
            .map_err(|e| DaemonError::usage(format!("erl flags -mode: {e}")))?;
        overrides = CliOverrides::from_vm_args(&flags.inline).merge_over(overrides);
    }

    Ok(overrides)
}

/// Parse a `vm.args` file with recursive `-args_file` chaining and cycle
/// detection.
///
/// OTP's `erl` launcher supports nested `-args_file <path>` directives inside
/// a `vm.args` file (`erlexec.c::read_args_file` calls itself recursively when
/// it encounters `-args_file`). DREAM mirrors this: after parsing the bytes of
/// the named file, any `-args_file <path>` flags it contains are read and
/// spliced in at the point they appear, with the flags of each included file
/// appended before the flags that come after the `-args_file` directive in the
/// parent. Duplicate paths (a cycle) are detected; the offending path is
/// reported as a loud usage error.
///
/// ## Cycle detection
///
/// OTP does not detect cycles (`erlexec.c` will follow a self-including file
/// until the call stack overflows). DREAM enforces a strict no-revisit policy:
/// a path that appears in the chain (directly or indirectly) is a loud usage
/// error. The check uses canonical paths so a symlink and its target are
/// treated as the same file.
///
/// ## Path resolution
///
/// A relative `-args_file` path is resolved from the launcher's current
/// working directory. OTP passes every nested filename directly to
/// `read_args_file`, whose file open uses that process working directory.
/// An absolute path is used as-is.
pub(super) fn read_vm_args(path: &Path) -> Result<erly_release::config::VmArgs, DaemonError> {
    let expanded = super::erlexec::read_erlexec_args_file(path)?;
    Ok(erl_flags_to_vm_args(&expanded.before_extra))
}

/// Re-shape a flat argv flag stream (`["-name","n@h","-setcookie","c"]`) into
/// `vm.args`-style one-flag-per-line text (`"-name n@h\n-setcookie c\n"`).
///
/// A token starting with `-` or `+` opens a new flag line; subsequent
/// non-flag tokens are that flag's arguments. Leading non-flag tokens (none in
/// well-formed input) are dropped. This is the bridge between an `erl`-style
/// command line and the typed [`VmArgs`] model B2 consumes.
///
/// `-extra` terminates flag recognition (`init.erl::parse_boot_args/1`:
/// everything after it is a plain argument for
/// `init:get_plain_arguments/0`, even tokens that look like flags). All
/// remaining tokens stay on the `-extra` flag's `args` so `configure_init_args`
/// routes them into `plain_args` instead of minting phantom flags --
/// real OTP opens a shell on `erl -extra -noshell`.
/// Command-line `-S` is likewise terminal, but its remaining tokens become the
/// single string-list argument to the selected MFA.
///
/// The grouping is built directly into [`VmArgs`] rather than serialised to
/// `vm.args` text and re-parsed. `erl_flags` is already structured argv (one
/// token per `Vec` element), so a value may legitimately contain bytes the
/// `vm.args` text format cannot round-trip -- most notably an embedded newline
/// (`elixir -e $'IO.puts(:a)\nIO.puts(:b)'`). The line-oriented parser splits
/// on raw newlines *before* tokenising, so no escaping can keep such a value on
/// one logical line; the round-trip split it in two and raised `MalformedFlag`,
/// aborting the boot. OTP never serialises argv to `vm.args` for these flags
/// either -- `erlexec` keeps the argv vector verbatim -- so building the typed
/// model directly is what matches it.
pub(super) fn erl_flags_to_vm_args(tokens: &[String]) -> erly_release::config::VmArgs {
    use erly_release::config::{VmArgs, VmFlag};

    let mut flags: Vec<VmFlag> = Vec::new();
    let mut bare_plain: Vec<String> = Vec::new();
    let mut in_extra = false;
    let mut current_flag = None;
    for tok in tokens {
        if !in_extra && tok == "--" {
            // erlexec inserts this boundary between environment and command
            // sources. It is not an init argument, but it prevents a plain
            // token in the next source from becoming a value of the previous
            // flag.
            current_flag = None;
            continue;
        }
        if !in_extra && (tok.starts_with('-') || tok.starts_with('+')) {
            // The internal `++S` spelling marks command-line `-S` as an ending
            // start argument. Every remaining token belongs to its one list
            // argument, including values beginning with `-` or `+`. A literal
            // `-S` from an environment source has a later `--` boundary and is
            // an ordinary init flag. A lone `-` (not `--`) starts OTP's empty-atom
            // flag (`{flag, ''}`).
            in_extra = matches!(tok.as_str(), "-extra" | "++S");
            // `line` mirrors the one-flag-per-line shape the text bridge used
            // to produce; it is only surfaced in `MalformedFlag` diagnostics,
            // which this direct construction cannot raise.
            let line = u32::try_from(flags.len() + 1).unwrap_or(u32::MAX);
            flags.push(VmFlag {
                line,
                name: tok.clone(),
                args: Vec::new(),
            });
            current_flag = Some(flags.len() - 1);
        } else if let Some(index) = current_flag {
            flags[index].args.push(tok.clone());
        } else {
            // OTP `init:parse_boot_args/1` collects unflagged bare tokens
            // (such as values following `--`) into plain args ahead of `-extra`.
            bare_plain.push(tok.clone());
        }
    }
    if !bare_plain.is_empty() {
        if let Some(s_pos) = flags.iter().position(|f| f.name == "++S") {
            let line = u32::try_from(s_pos + 1).unwrap_or(u32::MAX);
            flags.insert(
                s_pos,
                VmFlag {
                    line,
                    name: "--".to_owned(),
                    args: bare_plain,
                },
            );
        } else if let Some(extra_flag) = flags.iter_mut().find(|f| f.name == "-extra") {
            bare_plain.extend(std::mem::take(&mut extra_flag.args));
            extra_flag.args = bare_plain;
        } else {
            let line = u32::try_from(flags.len() + 1).unwrap_or(u32::MAX);
            flags.push(VmFlag {
                line,
                name: "-extra".to_owned(),
                args: bare_plain,
            });
        }
    }
    VmArgs { flags }
}

pub(super) fn build_beam_environment(
    mode: BeamEnvMode,
    assignments: &[String],
) -> Result<Arc<dreamvm_resources::env_store::EnvStore>, DaemonError> {
    validate_beam_environment_assignments(assignments)?;
    let environment = match mode {
        BeamEnvMode::Inherit => dreamvm_resources::env_store::EnvStore::from_host(),
        BeamEnvMode::Empty => dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ),
    };

    for assignment in assignments {
        let (key, value) = assignment
            .split_once('=')
            .expect("BEAM environment assignment validated above");
        environment.put(key, value);
    }

    Ok(Arc::new(environment))
}

/// Keep DREAM's multi-call entry points reachable from BEAM child processes.
///
/// Elixir's `System.cmd/3`, `System.find_executable/1`, and several Mix tasks
/// resolve bare commands through the VM-owned `PATH` before opening a port.
/// A copied application binary has no adjacent `mix` or `elixir` symlinks, so
/// an otherwise self-contained application would fail before the child spawn.
/// Mix's dependency partitioner also resolves an `elixir` executable before it
/// calls `Port.open({:spawn_executable, ...})`. The resulting path must keep the
/// `elixir` basename because this multi-call binary dispatches by `argv[0]`.
///
/// An installed layout already has the links beside `dreamvm`. For a standalone
/// binary, create a private temporary link directory and keep its guard alive
/// for the VM's lifetime. The names come from the same list as `dreamvm link`.
/// Returning the guard lets the caller control that lifetime explicitly.
///
/// An empty BEAM environment always gets a private directory. Reusing an
/// installed `bin` directory there would also expose unrelated programs from
/// that directory, weakening the hermetic environment contract. Either mode
/// gets a private `HOME` when the selected environment did not provide one:
/// Mix requires a home directory even for `mix --version`, and its default
/// `.mix` and `.hex` paths must remain writable without borrowing a host value.
pub(super) fn expose_self_tool_commands(
    environment: &dreamvm_resources::env_store::EnvStore,
    mode: BeamEnvMode,
) -> Result<Option<dreamvm_host_runtime::ChildCommandGuard>, String> {
    // The launcher's own name joins the compat basenames, because OTP re-execs
    // the emulator by looking `progname` up on PATH.
    //
    // `erlexec.c::get_parameters` sets progname from `$PROGNAME` or the
    // hardcoded `"erl"`, so it is always a BARE NAME, never a path -- which is
    // why `invoked_program_name` returning `argv[0]`'s basename is right and
    // stays as it is. OTP gets away with a bare name because its `erl` script
    // is on PATH by construction; DREAM's binary usually is not, being run by
    // absolute path out of a build or release directory. The name was therefore
    // faithful but unresolvable, and `os:find_executable(progname)` answered
    // `false`.
    //
    // That answer decides which emulator a CHILD NODE is.  `peer:exec/1`
    // (lib/stdlib/src/peer.erl) takes `os:find_executable(progname)` and, on
    // `false`, falls through `maybe_otp_test_suite/1` into `default_erts()`,
    // which derives `code:root_dir()/erts-<vsn>/bin/erlexec`. Under the
    // embedded OTP that root has no on-disk tree, so `open_port` raised
    // `badarg`; where a real OTP root happened to be reachable the fallback
    // succeeded SILENTLY and started OTP's own `beam.smp` instead of DREAM.
    // `slave:start/5` and `ct_slave` re-exec the same way.
    //
    // Adding the basename here is the whole fix: it resolves through the
    // directory DREAM already puts on the VM PATH for `erl`, `mix`, and the
    // rest, so the fallback stops being reachable and the child is DREAM.
    //
    // A rejected name is SKIPPED, not fatal. `invoked_program_name` honours
    // `$PROGNAME` verbatim, exactly as `erlexec` does, so a launcher is free to
    // export a path there; that is not a valid command basename and the policy
    // refuses it. Failing the VM's boot over a cosmetic environment choice
    // would be worse than losing the re-exec lookup this one entry adds, and
    // the standard compat basenames are installed either way.
    let base = dreamvm_host_runtime::ChildCommandPolicy::current_executable();
    let policy = base
        .clone()
        .with_current_executable(invoked_program_name())
        .unwrap_or(base);
    #[cfg(unix)]
    if mode == BeamEnvMode::Inherit
        && environment.get("HOME").is_some_and(|h| !h.is_empty())
        && install_cached_unix_self_tool_shims(environment, &policy)
    {
        return Ok(None);
    }
    dreamvm_host_runtime::install_child_commands(environment, &policy, mode == BeamEnvMode::Inherit)
        .map_err(|error| error.to_string())
}

#[cfg(unix)]
fn install_cached_unix_self_tool_shims(
    environment: &dreamvm_resources::env_store::EnvStore,
    policy: &dreamvm_host_runtime::ChildCommandPolicy,
) -> bool {
    let Ok(exe) = std::env::current_exe().and_then(std::fs::canonicalize) else {
        return false;
    };
    if let Some(exe_dir) = exe.parent()
        && policy
            .command_names()
            .all(|name| std::fs::canonicalize(exe_dir.join(name)).is_ok_and(|target| target == exe))
    {
        prepend_env_path(environment, exe_dir);
        return true;
    }

    let xdg = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let home = environment
        .get("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());

    let Some(dreamvm_cache_dir) = xdg
        .map(|base| base.join("dreamvm"))
        .or_else(|| home.as_ref().map(|h| h.join(".cache/dreamvm")))
    else {
        return false;
    };

    let Some(expected_uid) = current_process_uid_fallback(home.as_deref()) else {
        return false;
    };

    install_cached_unix_self_tool_shims_at(
        environment,
        policy,
        &exe,
        &dreamvm_cache_dir,
        expected_uid,
    )
}

#[cfg(unix)]
fn current_process_uid_fallback(home: Option<&Path>) -> Option<u32> {
    use std::os::unix::fs::MetadataExt as _;
    if let Ok(meta) = std::fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    home.and_then(|h| std::fs::symlink_metadata(h).ok().map(|m| m.uid()))
}

#[cfg(unix)]
fn verify_private_owned_dir(dir: &Path, expected_uid: u32) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.file_type().is_dir() || meta.uid() != expected_uid {
        return false;
    }
    if (meta.mode() & 0o077) != 0 {
        if std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_err() {
            return false;
        }
        let Ok(recheck) = std::fs::symlink_metadata(dir) else {
            return false;
        };
        if !recheck.file_type().is_dir()
            || recheck.uid() != expected_uid
            || (recheck.mode() & 0o077) != 0
        {
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn ensure_private_owned_dir(dir: &Path, expected_uid: u32) -> bool {
    use std::os::unix::fs::DirBuilderExt as _;
    if std::fs::symlink_metadata(dir).is_err() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        if builder.create(dir).is_err() {
            return false;
        }
    }
    verify_private_owned_dir(dir, expected_uid)
}

#[cfg(unix)]
fn verify_cached_shim_tree(
    root_dir: &Path,
    bin_dir: &Path,
    marker: &Path,
    exe: &Path,
    policy: &dreamvm_host_runtime::ChildCommandPolicy,
    expected_uid: u32,
) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    if !verify_private_owned_dir(root_dir, expected_uid)
        || !verify_private_owned_dir(bin_dir, expected_uid)
    {
        return false;
    }
    let Ok(marker_meta) = std::fs::symlink_metadata(marker) else {
        return false;
    };
    if !marker_meta.file_type().is_file() || marker_meta.uid() != expected_uid {
        return false;
    }
    policy.command_names().all(|name| {
        let link = bin_dir.join(name);
        std::fs::symlink_metadata(&link)
            .is_ok_and(|m| m.file_type().is_symlink() && m.uid() == expected_uid)
            && std::fs::read_link(&link).is_ok_and(|target| target == exe)
    })
}

#[cfg(unix)]
fn install_cached_unix_self_tool_shims_at(
    environment: &dreamvm_resources::env_store::EnvStore,
    policy: &dreamvm_host_runtime::ChildCommandPolicy,
    exe: &Path,
    dreamvm_cache_dir: &Path,
    expected_uid: u32,
) -> bool {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::DirBuilderExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SHIM_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

    let shims_base = dreamvm_cache_dir.join("shims");
    if let Some(cache_parent) = dreamvm_cache_dir.parent()
        && let Ok(parent_meta) = std::fs::symlink_metadata(cache_parent)
        && parent_meta.file_type().is_symlink()
    {
        return false;
    }
    if !ensure_private_owned_dir(dreamvm_cache_dir, expected_uid)
        || !ensure_private_owned_dir(&shims_base, expected_uid)
    {
        return false;
    }

    let mut hasher = Sha256::new();
    hasher.update(expected_uid.to_le_bytes());
    hasher.update(exe.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    for name in policy.command_names() {
        hasher.update(name.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    let mut hex16 = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(hex16, "{b:02x}");
    }
    let root_dir = shims_base.join(format!("u{expected_uid}-{hex16}"));
    let bin_dir = root_dir.join("bin");
    let marker = root_dir.join(".complete");

    if verify_cached_shim_tree(&root_dir, &bin_dir, &marker, exe, policy, expected_uid) {
        prepend_env_path(environment, &bin_dir);
        return true;
    }

    // Remove a stale/incomplete non-symlink directory owned by us before re-staging.
    if let Ok(existing_meta) = std::fs::symlink_metadata(&root_dir) {
        use std::os::unix::fs::MetadataExt as _;
        if existing_meta.file_type().is_symlink() || existing_meta.uid() != expected_uid {
            return false;
        }
        let _ = std::fs::remove_dir_all(&root_dir);
    }

    let seq = SHIM_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = shims_base.join(format!(
        "u{expected_uid}-{hex16}-stage-{}-{seq}",
        std::process::id()
    ));
    let stage_bin = stage_dir.join("bin");
    let mut dir_builder = std::fs::DirBuilder::new();
    dir_builder.recursive(true).mode(0o700);
    if dir_builder.create(&stage_bin).is_err()
        || !verify_private_owned_dir(&stage_dir, expected_uid)
        || !verify_private_owned_dir(&stage_bin, expected_uid)
    {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return false;
    }

    for name in policy.command_names() {
        if std::os::unix::fs::symlink(exe, stage_bin.join(name)).is_err() {
            let _ = std::fs::remove_dir_all(&stage_dir);
            return false;
        }
    }
    if std::fs::write(stage_dir.join(".complete"), b"ok\n").is_err() {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return false;
    }
    if std::fs::rename(&stage_dir, &root_dir).is_err() {
        let _ = std::fs::remove_dir_all(&stage_dir);
    }
    if !verify_cached_shim_tree(&root_dir, &bin_dir, &marker, exe, policy, expected_uid) {
        return false;
    }
    prepend_env_path(environment, &bin_dir);
    true
}

#[cfg(unix)]
fn prepend_env_path(environment: &dreamvm_resources::env_store::EnvStore, bin_dir: &Path) {
    let mut paths = vec![bin_dir.to_path_buf()];
    if let Some(existing) = environment.get("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        environment.put("PATH", joined);
    }
}

pub(super) fn validate_beam_environment_assignments(
    assignments: &[String],
) -> Result<(), DaemonError> {
    for assignment in assignments {
        let Some((key, value)) = assignment.split_once('=') else {
            return Err(DaemonError::usage(format!(
                "--beam-env-set expects NAME=VALUE, got {assignment:?}"
            )));
        };
        if key.is_empty() {
            return Err(DaemonError::usage(
                "--beam-env-set requires a non-empty variable name",
            ));
        }
        if key.contains('\0') || value.contains('\0') {
            return Err(DaemonError::usage(
                "--beam-env-set cannot contain a NUL byte",
            ));
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod shim_cache_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt as _;

    #[test]
    fn private_shim_cache_verifies_all_commands_repairs_partial_entries_and_stages_concurrently() {
        let temp = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .expect("current_exe");
        let uid = current_process_uid_fallback(Some(temp.path())).expect("uid");
        let cache_dir = temp.path().join(".cache/dreamvm");
        let policy = dreamvm_host_runtime::ChildCommandPolicy::current_executable();

        // Concurrent initial staging across 8 threads must not collide.
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let (barrier, cache_dir, exe, policy) = (&barrier, &cache_dir, &exe, &policy);
                scope.spawn(move || {
                    let env = dreamvm_resources::env_store::EnvStore::from_pairs(
                        std::iter::empty::<(&str, &str)>(),
                    );
                    barrier.wait();
                    assert!(install_cached_unix_self_tool_shims_at(
                        &env, policy, exe, cache_dir, uid
                    ));
                    let path_val = env.get("PATH").expect("PATH populated");
                    let bin_dir = std::env::split_paths(&path_val).next().expect("first PATH");
                    for cmd in policy.command_names() {
                        assert_eq!(
                            std::fs::read_link(bin_dir.join(cmd)).ok(),
                            Some(exe.clone())
                        );
                    }
                });
            }
        });

        let cache_meta = std::fs::symlink_metadata(&cache_dir).expect("cache meta");
        assert_eq!(cache_meta.mode() & 0o077, 0);

        // Removing a non-`erl` shim (`elixir`) must invalidate cache hit and repair it.
        let env =
            dreamvm_resources::env_store::EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        assert!(install_cached_unix_self_tool_shims_at(
            &env, &policy, &exe, &cache_dir, uid
        ));
        let bin_dir = std::env::split_paths(&env.get("PATH").unwrap())
            .next()
            .unwrap();
        let elixir_link = bin_dir.join("elixir");
        if elixir_link.symlink_metadata().is_ok() {
            std::fs::remove_file(&elixir_link).expect("remove elixir shim");
            let env2 = dreamvm_resources::env_store::EnvStore::from_pairs(std::iter::empty::<(
                &str,
                &str,
            )>());
            assert!(install_cached_unix_self_tool_shims_at(
                &env2, &policy, &exe, &cache_dir, uid
            ));
            assert_eq!(std::fs::read_link(&elixir_link).ok(), Some(exe.clone()));
        }

        // A symlinked cache directory must be refused.
        let sym_target = temp.path().join("real_target");
        std::fs::create_dir_all(&sym_target).expect("mkdir");
        let sym_cache = temp.path().join("symlink_dreamvm");
        std::os::unix::fs::symlink(&sym_target, &sym_cache).expect("symlink");
        let env3 =
            dreamvm_resources::env_store::EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        assert!(!install_cached_unix_self_tool_shims_at(
            &env3, &policy, &exe, &sym_cache, uid
        ));
    }
}
