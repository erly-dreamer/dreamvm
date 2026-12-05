//! Release layout, configuration resolution, logging levels and `vm.args`.

use super::*;

/// Resolve the active OTP release root and discover the release layout.
///
/// Precedence (highest first):
/// 1. `--release-root <DIR>` CLI flag.
/// 2. `DREAMVM_RELEASE_ROOT` environment variable.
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

    // Step 2: environment variable (preserve non-UTF-8 OS paths verbatim).
    if let Some(raw_root) = std::env::var_os("DREAMVM_RELEASE_ROOT").filter(|v| !v.is_empty()) {
        let root = std::path::PathBuf::from(raw_root);
        let layout = discover_release_layout(&root);
        if layout.is_none() {
            tracing::warn!(
                root = %root.display(),
                "DREAMVM_RELEASE_ROOT is set but no valid OTP release layout was found there. \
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
        let raw = std::env::var_os("RELEASE_BOOT_SCRIPT")
            .filter(|value| !value.is_empty())
            .map_or_else(|| PathBuf::from("start"), PathBuf::from);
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

/// Add release variables whose defaults combine three sources: the host
/// environment (`RELEASE_DISTRIBUTION` is honored when set), the resolved VM
/// configuration (node name, name mode, cookie), and the release layout
/// (`RELEASE_NAME`). Existing `beam_env` assignments win over these defaults;
/// inherited host values for a name also suppress its default.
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
    let explicit_names: std::collections::HashSet<&str> = args
        .beam_env_set
        .iter()
        .filter_map(|assignment| assignment.split_once('=').map(|(name, _)| name))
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
/// `dreamvm.toml`, and the forward-compat `vm.args`-style flags.
///
/// Precedence (highest first): explicit `--name`/`--cookie`/`--log-level`
/// flags, then the projected `vm.args` flags (same CLI rung, explicit wins via
/// `merge_over`), then environment, then `dreamvm.toml`, then defaults.
/// `resolve_from_unified` owns the fold; this only assembles the override
/// structs.
///
/// Release layout: when an OTP release tree is detected (via `--release-root`,
/// `DREAMVM_RELEASE_ROOT`, or auto-detect), the discovered `sys.config` and
/// `vm.args` are inserted as *defaults* below any explicit CLI flags, and the
/// `RELEASE_SYS_CONFIG` / `RELEASE_VM_ARGS` environment selections fill the
/// gap between an empty CLI field and those defaults (`RELEASE_NODE` and
/// `RELEASE_COOKIE` are consulted only when the environment rung and the
/// config file are both silent for their setting). The full precedence
/// for those two sources is therefore:
///
///   CLI `--sys-config` / `--vm-args` > `RELEASE_SYS_CONFIG` / `RELEASE_VM_ARGS`
///   environment > release-discovered defaults > nothing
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
    let (manifest_dir, unified) = load_unified_for_runtime(
        args.manifest.as_deref(),
        args.config.as_deref(),
        args.profile.as_deref(),
        if is_erlexec {
            dreamvm_host_runtime::config::unified::SubcommandKind::Run
        } else {
            dreamvm_host_runtime::config::unified::SubcommandKind::Daemon
        },
    )?;
    let erlexec_tool_defaults = is_erlexec && args.manifest.is_none() && args.config.is_none();

    // Validate an explicit `--epmd-address` up front so a typo'd `ip:port` is
    // a loud usage error here, not a silent fall-back to the file/default at
    // resolve time (dreamvm.toml's own `[node] epmd` is validated by `parse`).
    // Parsing requires a numeric IPv4/IPv6 address and port: hostnames are
    // never resolved here, matching the `-epmd_address` kernel setting.
    if let Some(addr) = &args.epmd_address
        && addr.parse::<SocketAddr>().is_err()
    {
        return Err(DaemonError::usage(format!(
            "--epmd-address must be a numeric ip:port socket address (no hostname \
             resolution), got {addr:?}"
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
                    "--epmd-mode must be auto|embedded|external|private|none, got {s:?}"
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
                 expected text|cbor|both; falling back to lower-precedence \
                 configuration (default: both)"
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
        node: args.name.clone().or_else(|| args.sname.clone()),
        node_name_mode: match (&args.name, &args.sname) {
            (Some(_), _) => Some(NodeNameMode::Long),
            (None, Some(_)) => Some(NodeNameMode::Short),
            (None, None) => None,
        },
        cookie: args.cookie.clone(),
        log_level: args.log_level.clone(),
        epmd_address: args.epmd_address.clone(),
        epmd_mode,
        boot_mode: None,
        health_bind: args.healthz_addr.clone(),
        crashdump_format,
        slice_reductions,
    };

    // The forward-compat OTP flags, projected into CLI-rung overrides via
    // `CliOverrides::from_vm_args`.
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
    let is_file_rung = |key: &str| -> bool {
        use dreamvm_host_runtime::config::unified::ConfigRung;
        unified
            .provenance_of(key)
            .is_some_and(|rung| !matches!(rung, ConfigRung::Default | ConfigRung::Env(_)))
    };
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
        if env.node.is_none() && !is_file_rung("node.name") {
            env.node = std::env::var("RELEASE_NODE")
                .ok()
                .filter(|value| !value.is_empty())
                .or_else(|| Some(layout.release_name.clone()));
        }
        if env.cookie.is_none() && !is_file_rung("node.cookie") {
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
    let file_has_log_level = !erlexec_tool_defaults && is_file_rung("logging.level");
    let fallback_log_level =
        if cli.log_level.is_none() && env.log_level.is_none() && !file_has_log_level {
            effective_otp_logger_level(
                args,
                release_layout,
                effective_vm_args,
                launch_state.and_then(|s| s.loaded_sys_config.as_deref()),
            )?
        } else {
            None
        };

    let mut config = resolve_from_unified(
        &cli,
        &env,
        Some((&unified, manifest_dir.as_path())),
        erlexec_tool_defaults,
        fallback_log_level,
        &vm_flags,
    )
    .map_err(|e| DaemonError::usage(e.to_string()))?;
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

/// A `+NAME`-family flag's value: the flag's own value argument when the name
/// matches exactly (as `+SDio 16`), its inline suffix otherwise (as
/// `+SDio16`), and `None` for a flag this family does not apply to. The outer
/// `Option` answers "does this family apply"; the inner one carries the value.
fn attached_flag_value<'a>(
    flag: &'a erly_release::config::VmFlag,
    name: &str,
) -> Option<Option<&'a str>> {
    if flag.name == name {
        return Some(flag.args.first().map(String::as_str));
    }
    flag.name.strip_prefix(name).map(|suffix| {
        if suffix.is_empty() {
            flag.args.first().map(String::as_str)
        } else {
            Some(suffix)
        }
    })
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
        // A glued suffix belongs to another `+S`-family flag when the name
        // carries that family's prefix; any other non-empty suffix is a
        // malformed `+S` value (as `+Sgarbage`), which pinned OTP aborts
        // through `erts_usage` rather than ignoring.
        let other_s_family = ["+SDio", "+SDcpu", "+SDPcpu", "+SP", "+sbt", "+stbt"]
            .iter()
            .any(|family| flag.name.starts_with(family));
        let value = if flag.name == "+S" {
            flag.args.first().map(String::as_str)
        } else if other_s_family {
            None
        } else {
            flag.name
                .strip_prefix("+S")
                .filter(|value| !value.is_empty())
        };
        if flag.name == "+S" && value.is_none() {
            return Err(DaemonError::emulator_flag("+S requires a scheduler count"));
        }
        if let Some(value) = value
            && parse_scheduler_arg(value).is_none()
        {
            return Err(DaemonError::emulator_flag(format!(
                "invalid +S scheduler specification {value:?}; expected N, N:M, N:, or :M"
            )));
        }

        if let Some(val) = attached_flag_value(flag, "+SDio") {
            let Some(val) = val else {
                return Err(DaemonError::emulator_flag(
                    "+SDio requires a dirty I/O scheduler count",
                ));
            };
            match val.parse::<usize>() {
                Ok(n) if (1..=1024).contains(&n) => {}
                _ => {
                    return Err(DaemonError::emulator_flag(format!(
                        "invalid +SDio dirty I/O scheduler count {val:?}; expected an integer from 1 to 1024"
                    )));
                }
            }
        }

        if let Some(val) = attached_flag_value(flag, "+SP") {
            let Some(val) = val else {
                return Err(DaemonError::emulator_flag(
                    "+SP requires a scheduler percentage specification",
                ));
            };
            if parse_scheduler_percentage_arg(val).is_none() {
                return Err(DaemonError::emulator_flag(format!(
                    "invalid +SP scheduler percentage specification {val:?}; expected P, P1:P2, P:, or :P"
                )));
            }
        }

        if let Some(val) = attached_flag_value(flag, "+SDcpu") {
            let Some(val) = val else {
                return Err(DaemonError::emulator_flag(
                    "+SDcpu requires a dirty CPU scheduler count",
                ));
            };
            if parse_scheduler_arg(val).is_none() {
                return Err(DaemonError::emulator_flag(format!(
                    "invalid +SDcpu dirty CPU scheduler specification {val:?}; expected D, D1:D2, D:, or :D"
                )));
            }
        }

        if let Some(val) = attached_flag_value(flag, "+SDPcpu") {
            let Some(val) = val else {
                return Err(DaemonError::emulator_flag(
                    "+SDPcpu requires a dirty CPU scheduler percentage specification",
                ));
            };
            if parse_scheduler_percentage_arg(val).is_none() {
                return Err(DaemonError::emulator_flag(format!(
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

/// Load the configuration for a daemon, `run`, or launcher command: an explicit
/// `--config`, else `DREAMVM_CONFIG`, else `./dreamvm.toml` (never a parent
/// directory), with `--profile` / `DREAMVM_PROFILE`, `[profiles.*]`,
/// `[targets.*]`, and `dreamvm.local.toml` where the command allows it.
pub(crate) fn load_unified_for_runtime(
    manifest: Option<&Path>,
    config: Option<&Path>,
    profile: Option<&str>,
    subcommand: dreamvm_host_runtime::config::unified::SubcommandKind,
) -> Result<
    (
        PathBuf,
        dreamvm_host_runtime::config::unified::ResolvedDreamConfig,
    ),
    DaemonError,
> {
    use dreamvm_host_runtime::config::unified::{
        ManifestSearch, UnifiedCliOverrides, UnifiedEnvOverrides, load_and_resolve_unified,
    };

    let env =
        UnifiedEnvOverrides::from_process_env().map_err(|e| DaemonError::usage(e.to_string()))?;
    let cli = UnifiedCliOverrides {
        profile: profile.map(str::to_owned),
        manifest_path: manifest.map(Path::to_path_buf),
        config_path: config.map(Path::to_path_buf),
        ..UnifiedCliOverrides::default()
    };
    load_and_resolve_unified(
        Path::new("."),
        ManifestSearch::StartDirOnly,
        subcommand,
        &cli,
        &env,
    )
    .map(|loaded| (loaded.dir, loaded.resolved))
    .map_err(|e| DaemonError::usage(e.to_string()))
}

/// Parse the forward-compat OTP flags (a `--vm-args` file plus any inline
/// trailing `-- -name ...` tokens) and project them through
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
/// non-flag tokens are that flag's arguments. Bare non-flag tokens that open
/// no flag line are not dropped: like OTP's
/// `init:parse_boot_args/1`, they are collected into plain-argument groups --
/// published as a synthetic `--` flag ahead of a `++S` marker, folded into the
/// `-extra` flag's arguments, or carried by a synthetic `-extra` group when no
/// boundary exists. This is the bridge between an `erl`-style
/// command line and the typed [`VmArgs`] model.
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
/// On Unix with an inherited BEAM environment and a usable home directory the
/// links come from a retained source: an installed layout already has them
/// beside `dreamvm`, and their directory joins the VM-owned `PATH` as is;
/// otherwise they are published into a private per-user cache tree under
/// `XDG_CACHE_HOME` (or `$HOME/.cache`) that survives across runs. Inherited
/// mode can reuse the adjacent directory even without a usable `HOME`, and a
/// cache miss falls back to the installer, which either reuses that adjacent
/// directory or creates a private temporary link directory whose guard is
/// returned so the caller controls its lifetime. The names come from the same
/// list as `dreamvm link`.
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
    progname: &str,
) -> Result<Option<dreamvm_host_runtime::ChildCommandGuard>, String> {
    // The VM's `progname` must resolve on this PATH, because OTP starts a
    // child node by looking it up. `peer:exec/1` (lib/stdlib/src/peer.erl)
    // takes `os:find_executable(progname)` and, on `false`, falls through
    // `maybe_otp_test_suite/1` into `default_erts()`, which derives
    // `code:root_dir()/erts-<vsn>/bin/erlexec`. Under the embedded OTP that
    // root has no on-disk tree, so `open_port` raises `badarg`; where a real
    // OTP root is reachable the fallback silently starts OTP's own `beam.smp`
    // instead of DREAM. `slave:start/5` and `ct_slave` re-exec the same way.
    //
    // Compatibility tool launches report `erl`, which the standard names below
    // already map to this executable; daemon launches honor `$PROGNAME`
    // verbatim when set (matching `erlexec`), and that name joins the standard
    // ones. A rejected name is SKIPPED, not fatal: `$PROGNAME` may hold a path,
    // which is not a valid command basename.
    let base = dreamvm_host_runtime::ChildCommandPolicy::current_executable();
    let policy = base
        .clone()
        .with_current_executable(progname)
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
        && prepend_env_path(environment, exe_dir)
    {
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
    let missing = match std::fs::symlink_metadata(dir) {
        Ok(_) => false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => return false,
    };
    if missing {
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

/// Hold an exclusive lock on the shim cache until the returned file drops.
#[cfg(unix)]
fn lock_shim_cache(shims_base: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(shims_base.join(".lock"))?;
    file.lock()?;
    Ok(file)
}

/// Build a complete shim tree at `stage_dir`. The directory is created
/// exclusively and removed on failure only when this call created it.
#[cfg(unix)]
fn stage_shim_tree(
    stage_dir: &Path,
    exe: &Path,
    policy: &dreamvm_host_runtime::ChildCommandPolicy,
    expected_uid: u32,
) -> bool {
    use std::os::unix::fs::DirBuilderExt as _;
    let mut dir_builder = std::fs::DirBuilder::new();
    dir_builder.mode(0o700);
    if dir_builder.create(stage_dir).is_err() {
        return false;
    }
    let stage_bin = stage_dir.join("bin");
    let staged = dir_builder.create(&stage_bin).is_ok()
        && verify_private_owned_dir(stage_dir, expected_uid)
        && verify_private_owned_dir(&stage_bin, expected_uid)
        && policy
            .command_names()
            .all(|name| std::os::unix::fs::symlink(exe, stage_bin.join(name)).is_ok())
        && std::fs::write(stage_dir.join(".complete"), b"ok\n").is_ok();
    if !staged {
        let _ = std::fs::remove_dir_all(stage_dir);
    }
    staged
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
    use std::sync::atomic::{AtomicU64, Ordering};

    static SHIM_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

    let shims_base = dreamvm_cache_dir.join("shims");
    // Another user must not be able to swap entries of the verified path, so a
    // symlinked or group/world-writable non-sticky parent is not trusted.
    if let Some(cache_parent) = dreamvm_cache_dir.parent()
        && let Ok(parent_meta) = std::fs::symlink_metadata(cache_parent)
    {
        use std::os::unix::fs::MetadataExt as _;
        let mode = parent_meta.mode();
        if parent_meta.file_type().is_symlink() || (mode & 0o022 != 0 && mode & 0o1000 == 0) {
            return false;
        }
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
        return prepend_env_path(environment, &bin_dir);
    }

    // Repair and publication are serialized across launchers; another launcher
    // may have published while this one waited.
    let Ok(_lock) = lock_shim_cache(&shims_base) else {
        return false;
    };
    if verify_cached_shim_tree(&root_dir, &bin_dir, &marker, exe, policy, expected_uid) {
        return prepend_env_path(environment, &bin_dir);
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
    if !stage_shim_tree(&stage_dir, exe, policy, expected_uid) {
        return false;
    }
    if std::fs::rename(&stage_dir, &root_dir).is_err() {
        let _ = std::fs::remove_dir_all(&stage_dir);
    }
    if !verify_cached_shim_tree(&root_dir, &bin_dir, &marker, exe, policy, expected_uid) {
        return false;
    }
    prepend_env_path(environment, &bin_dir)
}

/// Put `bin_dir` first on `PATH`; false when the result cannot be joined
/// (for example a directory name containing the PATH separator).
#[cfg(unix)]
fn prepend_env_path(environment: &dreamvm_resources::env_store::EnvStore, bin_dir: &Path) -> bool {
    let mut paths = vec![bin_dir.to_path_buf()];
    if let Some(existing) = environment.get("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let Ok(joined) = std::env::join_paths(paths) else {
        return false;
    };
    environment.put("PATH", joined);
    true
}

pub(super) fn validate_beam_environment_assignments(
    assignments: &[String],
) -> Result<(), DaemonError> {
    for assignment in assignments {
        let Some((key, value)) = assignment.split_once('=') else {
            return Err(DaemonError::usage(
                "--beam-env-set expects NAME=VALUE (for example --beam-env-set LANG=C.UTF-8)",
            ));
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

#[cfg(test)]
mod vm_args_flag_tests {
    use super::*;

    /// Malformed topology flags are emulator-flag failures (OTP's `erl`
    /// reports them through `erts_usage` and exits 1), not CLI usage errors.
    /// The glued forms cover the attached operands: OTP forwards the operand
    /// and aborts the same way.
    #[test]
    fn malformed_topology_flags_fail_with_the_emulator_flag_exit_class() {
        let parse = |flags: &[&str]| {
            collect_vm_args_flags(
                &DaemonArgs::default_for_launcher(flags.iter().map(|f| (*f).to_owned()).collect()),
                None,
            )
        };

        for malformed in [
            &["+SDio", "garbage"][..],
            &["+SDio"][..],
            &["+S", "garbage"][..],
            &["+SP", "bogus"][..],
            &["+SDPcpu", "bogus"][..],
            &["+SDiogarbage"][..],
            &["+Sgarbage"][..],
            &["+SPgarbage"][..],
            &["+SDcpugarbage"][..],
            &["+SDPcpugarbage"][..],
        ] {
            let err = parse(malformed).expect_err("a malformed topology flag must refuse startup");
            assert_eq!(
                err.exit_code(),
                crate::EXIT_EXCEPTION,
                "{malformed:?}: {err}"
            );
        }

        assert!(parse(&["+SDio", "16"]).is_ok());
        assert!(parse(&["+SDio16"]).is_ok());
    }

    /// The launcher's compat gate must forward a malformed attached operand
    /// of a recognized topology family to the checked validator instead of
    /// refusing it as an unsupported flag: that refusal is a CLI usage error
    /// (exit 2) and would pre-empt the emulator-flag exit (1) OTP uses.
    #[test]
    fn launcher_gate_forwards_malformed_attached_topology_operands() {
        for flag in [
            "+SDiogarbage",
            "+Sgarbage",
            "+SPgarbage",
            "+SDcpugarbage",
            "+SDPcpugarbage",
        ] {
            let tokens = [flag.to_owned()];
            super::erlexec::check_compat_flag_support("erl", &tokens).unwrap_or_else(|err| {
                panic!("the launcher gate must forward {flag} to the validator: {err}")
            });
        }
    }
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

        // Concurrent initial staging across 8 threads must not collide, and
        // every worker must observe the same shared publication.
        let barrier = std::sync::Barrier::new(8);
        let worker_bin_dirs = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..8 {
                let (barrier, cache_dir, exe, policy) = (&barrier, &cache_dir, &exe, &policy);
                handles.push(scope.spawn(move || {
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
                    bin_dir
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("worker"))
                .collect::<Vec<_>>()
        });
        assert!(
            worker_bin_dirs.windows(2).all(|pair| pair[0] == pair[1]),
            "every worker must resolve the one shared publication: {worker_bin_dirs:?}"
        );

        let cache_meta = std::fs::symlink_metadata(&cache_dir).expect("cache meta");
        assert_eq!(cache_meta.mode() & 0o077, 0);
        // The published tree shares the cache's privacy: the shims directory,
        // the published root, and its bin directory are owner-only and owned
        // by the invoking user, exactly what the production verifier
        // requires before trusting the cached shims.
        let shims_meta = std::fs::symlink_metadata(cache_dir.join("shims")).expect("shims meta");
        assert_eq!(shims_meta.mode() & 0o077, 0);
        let bin_dir = &worker_bin_dirs[0];
        let bin_meta = std::fs::symlink_metadata(bin_dir).expect("published bin meta");
        assert_eq!(bin_meta.mode() & 0o077, 0);
        assert_eq!(bin_meta.uid(), uid);
        let root_meta = std::fs::symlink_metadata(bin_dir.parent().expect("published root"))
            .expect("root meta");
        assert_eq!(root_meta.mode() & 0o077, 0);
        assert_eq!(root_meta.uid(), uid);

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
        {
            assert!(elixir_link.symlink_metadata().is_ok(), "elixir shim exists");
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

    #[test]
    fn path_publication_failure_is_reported() {
        let env =
            dreamvm_resources::env_store::EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        assert!(!prepend_env_path(&env, Path::new("/tmp/has:separator/bin")));
        assert!(env.get("PATH").is_none());
        assert!(prepend_env_path(&env, Path::new("/tmp/plain/bin")));
        assert!(env.get("PATH").is_some());
    }

    #[test]
    fn shim_stage_collision_leaves_the_incumbent_and_fails() {
        let temp = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .expect("current_exe");
        let uid = current_process_uid_fallback(Some(temp.path())).expect("uid");
        let policy = dreamvm_host_runtime::ChildCommandPolicy::current_executable();
        let stage = temp.path().join("stage");
        std::fs::create_dir(&stage).expect("incumbent stage");
        std::fs::write(stage.join("keep"), b"incumbent").expect("incumbent file");
        assert!(!stage_shim_tree(&stage, &exe, &policy, uid));
        assert_eq!(std::fs::read(stage.join("keep")).unwrap(), b"incumbent");
    }

    #[test]
    fn shim_cache_refuses_a_writable_non_sticky_parent() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .expect("current_exe");
        let uid = current_process_uid_fallback(Some(temp.path())).expect("uid");
        let policy = dreamvm_host_runtime::ChildCommandPolicy::current_executable();
        let parent = temp.path().join("shared");
        std::fs::create_dir(&parent).expect("parent");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        let env =
            dreamvm_resources::env_store::EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        assert!(!install_cached_unix_self_tool_shims_at(
            &env,
            &policy,
            &exe,
            &parent.join("dreamvm"),
            uid
        ));
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o1777)).expect("chmod");
        assert!(install_cached_unix_self_tool_shims_at(
            &env,
            &policy,
            &exe,
            &parent.join("dreamvm"),
            uid
        ));
    }

    #[test]
    fn malformed_environment_assignment_diagnostic_omits_the_supplied_text() {
        let err = validate_beam_environment_assignments(&["sample-token".to_owned()])
            .expect_err("missing separator");
        assert!(err.message.contains("NAME=VALUE"));
        assert!(err.message.contains("for example"));
        assert!(!err.message.contains("sample-token"));
    }

    #[test]
    fn shim_repair_waits_for_the_cache_lock() {
        let temp = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .expect("current_exe");
        let uid = current_process_uid_fallback(Some(temp.path())).expect("uid");
        let policy = dreamvm_host_runtime::ChildCommandPolicy::current_executable();
        let cache_dir = temp.path().join(".cache/dreamvm");
        let env =
            dreamvm_resources::env_store::EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        assert!(install_cached_unix_self_tool_shims_at(
            &env, &policy, &exe, &cache_dir, uid
        ));
        let bin_dir = std::env::split_paths(&env.get("PATH").unwrap())
            .next()
            .unwrap();
        std::fs::remove_file(bin_dir.join("elixir")).expect("break the published tree");

        let lock = lock_shim_cache(&cache_dir.join("shims")).expect("lock");
        std::thread::scope(|scope| {
            let repair = scope.spawn(|| {
                let env = dreamvm_resources::env_store::EnvStore::from_pairs(std::iter::empty::<(
                    &str,
                    &str,
                )>());
                install_cached_unix_self_tool_shims_at(&env, &policy, &exe, &cache_dir, uid)
            });
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(!repair.is_finished(), "repair ran without the lock");
            drop(lock);
            assert!(repair.join().expect("join"));
        });
    }
}
