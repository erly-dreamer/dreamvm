//! Release layout, configuration resolution, logging levels and `vm.args`.

use std::ffi::OsStr;

use dreamvm_host_runtime::config::{
    ConfigRung, CrashdumpFormat, LaunchContext, LoadedConfig, ManifestSearch, ReleaseConfig,
    ReleaseConfigDefaults, SlicePolicyConfig, SubcommandKind, UnifiedCliOverrides,
    UnifiedEnvOverrides, UnifiedEpmdMode, VmFlags, is_flag_token, load_and_resolve_launch,
    load_and_resolve_unified, parse_vm_flags_checked, project_launch_stream,
};
use erly_release::config::{describe_redacted_term, otp_config_path_os, strip_otp_config_suffix};

use super::cookie::read_selected_cookie;
#[cfg(feature = "cli")]
use super::core_daemon::resolve_scheduler_counts;
use super::logger_env::{check_kernel_logger_env, log_level};
#[cfg(feature = "cli")]
use super::sys_config::load_disk_sys_configs;
use super::sys_config::{StagedRuntimeConfig, stage_runtime_config};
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

/// Select the release's `vm.args` and `sys.config`: `RELEASE_VM_ARGS` and
/// `RELEASE_SYS_CONFIG`, else its own files.
///
/// A `vm.args` the launch already passes is not selected again. An `erl`-family
/// `tool` started with an `-args_file` comes from a generated release launcher,
/// which passes exactly the files its command needs (`rpc` takes neither).
pub(super) fn select_release_files(
    args: &mut DaemonArgs,
    layout: &crate::release_layout::ReleaseLayout,
    tool: bool,
) {
    let args_files: Vec<&OsString> = args
        .erl_flags
        .windows(2)
        .take_while(|pair| !matches!(pair[0].to_str(), Some("-extra" | "-S" | "++S")))
        .filter(|pair| pair[0] == "-args_file")
        .map(|pair| &pair[1])
        .collect();
    if tool && !args_files.is_empty() {
        return;
    }
    let variable = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let vm_args = variable("RELEASE_VM_ARGS").map_or_else(|| layout.vm_args.clone(), PathBuf::from);
    let passed = args_files
        .iter()
        .any(|file| same_file(file.as_ref(), &vm_args));
    if args.vm_args.is_none() && !passed {
        args.vm_args = Some(vm_args);
    }
    args.release_sys_config = Some(variable("RELEASE_SYS_CONFIG").map_or_else(
        || layout.sys_config.clone(),
        |base| otp_config_path_os(&base),
    ));
}

fn same_file(left: &Path, right: &Path) -> bool {
    left == right
        || matches!((left.canonicalize(), right.canonicalize()), (Ok(left), Ok(right)) if left == right)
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
    drop_repeated_release_config(args);
    let sys_config = args
        .release_sys_config
        .as_ref()
        .unwrap_or(&layout.sys_config);
    let release_sys_config = strip_otp_config_suffix(sys_config);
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
        args.boot_var.push("RELEASE_LIB".into());
        args.boot_var.push(layout.release_root.join("lib").into());
    }

    let vm_args = args.vm_args.as_ref().unwrap_or(&layout.vm_args);
    let defaults: [(&str, OsString); 8] = [
        ("RELEASE_ROOT", layout.release_root.clone().into()),
        ("RELEASE_VSN", layout.release_vsn.clone().into()),
        ("RELEASE_SYS_CONFIG", release_sys_config.into()),
        ("RELEASE_VM_ARGS", vm_args.clone().into()),
        ("RELEASE_TMP", layout.release_root.join("tmp").into()),
        ("RELEASE_MODE", "embedded".into()),
        ("RELEASE_BOOT_SCRIPT", "start".into()),
        ("RELEASE_COMMAND", "start".into()),
    ];

    prepend_missing_beam_environment_defaults(args, defaults);
}

/// Read the release's `sys.config` only in its own place, before every other
/// source, when `-config` or `--sys-config` names it again.
///
/// A second reading would undo what `vm.args` overrides, and after Mix reboots
/// with the configuration it wrote to the staged copy, it would undo that too.
fn drop_repeated_release_config(args: &mut DaemonArgs) {
    let Some(release) = &args.release_sys_config else {
        return;
    };
    let other = |file: &OsStr| !same_file(&otp_config_path_os(file), release);
    if let Some(launch) = &mut args.launch_flags {
        launch.flags.flags.retain_mut(|flag| {
            if flag.name != "-config" {
                return true;
            }
            // Without operands, `-config` names the file `.config`.
            if flag.args.is_empty() {
                return other(OsStr::new(""));
            }
            flag.args.retain(|file| other(file));
            !flag.args.is_empty()
        });
    }
    args.sys_config.retain(|file| other(file.as_os_str()));
}

/// Give the guest a writable copy of the release's `sys.config`, whose
/// `contents` say that Mix may rewrite it at boot.
///
/// Mix marks rebootable Config.Provider input with `RUNTIME_CONFIG=true`. Its
/// generated launcher copies that file under `RELEASE_TMP`, exports the copied
/// base path as `RELEASE_SYS_CONFIG`, and passes the copy to the VM. This keeps
/// the assembled release tree immutable while Config.Provider records its
/// booted state.
pub(super) fn publish_release_runtime_config(
    args: &mut DaemonArgs,
    layout: &crate::release_layout::ReleaseLayout,
    contents: &[u8],
) -> Result<StagedRuntimeConfig, DaemonError> {
    let source = args
        .release_sys_config
        .as_ref()
        .unwrap_or(&layout.sys_config);
    let release_tmp = effective_beam_environment_value(args, "RELEASE_TMP")
        .map_or_else(|| layout.release_root.join("tmp"), PathBuf::from);
    let staged = stage_runtime_config(source, contents, &release_tmp)?;
    // As Mix passes it: `-config` and `RELEASE_SYS_CONFIG` without the suffix.
    let base = strip_otp_config_suffix(&staged.config);
    set_beam_environment_assignment(args, "RELEASE_SYS_CONFIG", base.as_os_str());
    // OTP would take the `a.config` of `a.config.config` for the file itself.
    let names_copy = otp_config_path_os(base.as_os_str()) == staged.config;
    args.release_sys_config = Some(if names_copy {
        base
    } else {
        staged.config.clone()
    });
    Ok(staged)
}

pub(super) fn effective_beam_environment_value(
    args: &DaemonArgs,
    name: &str,
) -> Option<std::ffi::OsString> {
    assigned_value(&args.beam_env_set, name)
        .map(OsStr::to_owned)
        .or_else(|| match args.beam_env {
            BeamEnvMode::Inherit => std::env::var_os(name),
            BeamEnvMode::Empty => None,
        })
        .filter(|value| !value.is_empty())
}

pub(super) fn set_beam_environment_assignment(args: &mut DaemonArgs, name: &str, value: &OsStr) {
    args.beam_env_set
        .retain(|assignment| split_assignment(assignment).is_none_or(|(key, _)| key != name));
    args.beam_env_set.push(assignment(name, value));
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
    if config.cookie_source != CookieSource::Disabled
        && let Some(cookie) = config.cookie.clone()
    {
        defaults.push(("RELEASE_COOKIE", cookie));
    }

    prepend_missing_beam_environment_defaults(args, defaults);
}

pub(super) fn prepend_missing_beam_environment_defaults(
    args: &mut DaemonArgs,
    defaults: impl IntoIterator<Item = (&'static str, impl AsRef<OsStr>)>,
) {
    let mut missing = Vec::new();
    for (name, value) in defaults {
        let inherited = args.beam_env == BeamEnvMode::Inherit && std::env::var_os(name).is_some();
        if !inherited && assigned_value(&args.beam_env_set, name).is_none() {
            missing.push(assignment(name, value));
        }
    }
    missing.append(&mut args.beam_env_set);
    args.beam_env_set = missing;
}

/// Build the resolved [`VmConfig`] from the daemon's flags, environment, any
/// `dreamvm.toml`, and the forward-compat `vm.args`-style flags.
///
/// Precedence (highest first): explicit `--name`/`--cookie`/`--log-level`
/// flags, then the `erl` flags of `vm.args` and the command line, then
/// environment, then `dreamvm.toml`, then the release, then defaults.
/// `resolve_unified` owns the fold; this only assembles its inputs.
///
/// The `+P`/`+e`/`+S`/`+K`/`+stbt` capacity flags from `vm.args` are parsed
/// here and threaded into `to_vm_config` so `VmConfig::scheduler` reflects the
/// operator's intent even before the scheduler subsystem is live. The live
/// wiring (calling `set_max_processes`, `set_max_tables`, etc.) still happens
/// later in `configure_vm_flags` once the scheduler is constructed.
pub(super) fn resolve_config(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    erl_tool: bool,
    env: &[EnvTuple],
) -> Result<ResolvedLaunch, DaemonError> {
    let cli = daemon_cli_overrides(args, &args.launch_flags()?.flags)?;
    let resolution = LaunchResolution {
        search: ManifestSearch::StartDirOnly,
        subcommand: if erl_tool {
            SubcommandKind::Run
        } else {
            SubcommandKind::Daemon
        },
        erl_tool,
        read_cookie: true,
    };
    let mut launch = resolve_launch_config(args, release_layout, &cli, env, resolution)?;
    let embedded = crate::EMBEDDED_PROJECT_ENTRY
        .get()
        .map_or(&[][..], |entry| entry.start_apps);
    launch.apply_embedded_start_apps(&args.start, embedded);
    Ok(launch)
}

/// A launch's resolved configuration.
pub(super) struct ResolvedLaunch {
    loaded: LoadedConfig,
    pub(super) config: VmConfig,
    #[cfg_attr(not(feature = "cli"), expect(dead_code))]
    vm_flags: VmFlags,
    /// Whether OTP's own sources give a log level other than `config`'s.
    pub(super) otp_level_differs: bool,
    /// `[vm] shutdown_timeout` from the TOML config, in milliseconds.
    pub(super) shutdown_timeout_ms: Option<u64>,
}

impl ResolvedLaunch {
    fn apply_embedded_start_apps(&mut self, cli_start: &[String], embedded: &[&str]) {
        if self.loaded.file.is_none() && cli_start.is_empty() {
            self.config
                .boot
                .start_apps
                .extend(embedded.iter().map(|app| (*app).to_owned()));
        }
    }
}

/// How one command resolves a launch.
struct LaunchResolution {
    search: ManifestSearch,
    subcommand: SubcommandKind,
    erl_tool: bool,
    read_cookie: bool,
}

/// Resolve and validate the configuration of a launch, for starting a VM and
/// for `dreamvm config` alike. `env` is the launch's application environment.
fn resolve_launch_config(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    cli: &UnifiedCliOverrides,
    env: &[EnvTuple],
    resolution: LaunchResolution,
) -> Result<ResolvedLaunch, DaemonError> {
    let usage = |error: &dyn std::fmt::Display| DaemonError::usage(error.to_string());
    let launch = args.launch_flags()?;
    let (vm_flags, _) = parse_vm_flags_checked(&launch.flags)
        .map_err(|error| DaemonError::emulator_flag(error.to_string()))?;
    let overrides = UnifiedEnvOverrides::from_process_env().map_err(|e| usage(&e))?;
    let mut loaded = load_and_resolve_launch(
        Path::new("."),
        resolution.search,
        resolution.subcommand,
        cli,
        &overrides,
        LaunchContext {
            erl_tool: resolution.erl_tool,
            release: release_layout.map(release_config_defaults),
        },
    )
    .map_err(|e| usage(&e))?;
    let LoadedConfig { dir, resolved, .. } = &mut loaded;
    if resolution.read_cookie {
        read_selected_cookie(resolved, dir)?;
    }

    // `kernel.logger_level` is OTP's conventional startup source. Keep it as
    // the compatibility fallback when DREAM's CLI, environment, and config
    // file are all silent. An explicit DREAM setting wins, even over an OTP
    // setting that is invalid, and reaches the guest as a boot argument.
    let otp_level = dreamvm_host_runtime::config::kernel_env_value(env, "logger_level");
    let dream_silent = resolved.provenance_of("logging.level") == Some(&ConfigRung::Default);
    match otp_level.filter(|_| dream_silent) {
        None => validate_logging_level(&resolved.effective.log_level)?,
        Some(setting) => {
            let level = log_level(setting).ok_or_else(|| {
                DaemonError::usage(format!(
                    "kernel logger_level must be one of {LOGGING_LEVELS}, got {}",
                    describe_redacted_term(setting)
                ))
            })?;
            resolved.set_otp_log_level(level, OTP_LOG_LEVEL_SOURCE);
        }
    }
    check_kernel_logger_env(env)?;

    // `epmd_module` is an OTP init argument or `kernel` setting rather than a
    // DREAM config rung. Resolve its two accepted spellings exactly once here
    // so both ordinary distribution and the early `-master` boundary see the
    // same effective module.
    let kernel_module = dreamvm_host_runtime::config::kernel_env_value(env, "epmd_module");
    let epmd_module = if resolved.effective.node_name.is_some() {
        dreamvm_host_runtime::config::resolve_epmd_module(&launch.flags, kernel_module)
            .map_err(|e| usage(&e))?
    } else {
        // An unnamed boot does not consume registrar configuration. Preserve
        // that inert environment even when its registrar value is invalid.
        // Native on-demand startup has a separate validation/lifecycle gap.
        launch
            .flags
            .flags_named("-epmd_module")
            .find_map(|flag| flag.text(0).map(str::to_owned))
            .or_else(|| match kernel_module {
                Some(erly_etf::Term::Atom(module)) => Some(module.as_str().to_owned()),
                _ => None,
            })
    };
    let shutdown_timeout_ms = match resolved.provenance_of("vm.shutdown_timeout") {
        Some(rung) if *rung != ConfigRung::Default => {
            Some(resolved.effective.shutdown_timeout.as_millis())
        }
        _ => None,
    };
    let config = resolved.to_vm_config(dir, &vm_flags, epmd_module);
    let otp_level_differs = match otp_level {
        None => config.logging.level != "notice",
        Some(erly_etf::Term::Atom(level)) => config.logging.level != level.as_str(),
        Some(_) => true,
    };
    Ok(ResolvedLaunch {
        loaded,
        config,
        vm_flags,
        otp_level_differs,
        shutdown_timeout_ms,
    })
}

/// How `dreamvm config effective` names OTP's log level setting.
const OTP_LOG_LEVEL_SOURCE: &str = "kernel logger_level";

/// What an OTP release tree supplies below `dreamvm.toml`.
fn release_config_defaults(layout: &crate::release_layout::ReleaseLayout) -> ReleaseConfigDefaults {
    ReleaseConfigDefaults {
        node_name: layout.release_name.clone(),
        cookie_path: layout.release_root.join("releases/COOKIE"),
        release: ReleaseConfig {
            vsn: Some(layout.release_vsn.clone().into()),
            root: Some(layout.release_root.clone().into()),
            tmp: Some(layout.release_root.join("tmp").into()),
            prog: None,
        },
    }
}

/// The command-line rung: `dreamvm daemon` options over `launch_flags`.
///
/// A malformed option is an error here rather than a silent fall-back to a
/// lower rung.
fn daemon_cli_overrides(
    args: &DaemonArgs,
    launch_flags: &erly_release::config::VmArgs,
) -> Result<UnifiedCliOverrides, DaemonError> {
    fn option<T>(
        flag: &str,
        value: Option<&String>,
        expected: &str,
        parse: impl Fn(&str) -> Option<T>,
    ) -> Result<Option<T>, DaemonError> {
        value
            .map(|raw| {
                parse(raw).ok_or_else(|| {
                    DaemonError::usage(format!("{flag} must be {expected}, got {raw:?}"))
                })
            })
            .transpose()
    }
    let socket = |raw: &str| raw.parse::<SocketAddr>().ok();

    validate_mode_flag(launch_flags).map_err(|e| DaemonError::usage(e.to_string()))?;
    Ok(UnifiedCliOverrides {
        profile: args.profile.clone(),
        manifest_path: args.manifest.clone(),
        config_path: args.config.clone(),
        node_name: args.name.clone().or_else(|| args.sname.clone()),
        node_name_mode: match (&args.name, &args.sname) {
            (Some(_), _) => Some(NodeNameMode::Long),
            (None, Some(_)) => Some(NodeNameMode::Short),
            (None, None) => None,
        },
        cookie: args.cookie.clone(),
        epmd_mode: option(
            "--epmd-mode",
            args.epmd_mode.as_ref(),
            "auto|embedded|external|private|none",
            UnifiedEpmdMode::parse_mode,
        )?,
        epmd: option(
            "--epmd-address",
            args.epmd_address.as_ref(),
            "a numeric ip:port socket address (no hostname resolution)",
            socket,
        )?,
        log_level: args.log_level.clone(),
        health_bind: option(
            "--healthz-addr",
            args.healthz_addr.as_ref(),
            "a numeric ip:port socket address (no hostname resolution)",
            socket,
        )?,
        crashdump_format: option(
            "--crashdump-format",
            args.crashdump_format.as_ref(),
            "text|cbor|both",
            CrashdumpFormat::parse,
        )?,
        slice_reductions: args
            .slice_reductions
            .as_deref()
            .map(SlicePolicyConfig::parse)
            .transpose()
            .map_err(|e| DaemonError::usage(format!("--slice-reductions: {e}")))?,
        launch: project_launch_stream(launch_flags),
        ..UnifiedCliOverrides::default()
    })
}

/// Resolve what `dreamvm daemon` would use, for `dreamvm config`.
///
/// Reads and validates what a launch would, from files only. It never reads an
/// inherited `-configfd` descriptor, stages a Mix runtime configuration, or
/// creates `~/.erlang.cookie`. `read_cookie` is false for `config check`, so a
/// build machine can check a file whose deployment secret it does not hold.
#[cfg(feature = "cli")]
pub(crate) fn resolve_for_inspection(
    cli: UnifiedCliOverrides,
    read_cookie: bool,
) -> Result<LoadedConfig, DaemonError> {
    let (mut args, mut state) =
        prepare_launch(None, DaemonArgs::default(), DaemonLaunchState::default())?;
    let stream = state.stream.take().unwrap_or_default();
    apply_launch_stream(&mut args, &mut state, stream)?;
    let layout = state.release_layout;
    if let Some(layout) = &layout {
        apply_release_layout_defaults(&mut args, layout);
    }
    validate_beam_environment_assignments(&args.beam_env_set)?;
    let env = collect_daemon_env_tuples(&args, &load_disk_sys_configs(&args)?)?;

    let launch = daemon_cli_overrides(&args, &args.launch_flags()?.flags)?;
    let cli = UnifiedCliOverrides {
        epmd_mode: launch.epmd_mode,
        launch: launch.launch,
        ..cli
    };
    let resolution = LaunchResolution {
        search: ManifestSearch::Upward,
        subcommand: SubcommandKind::Daemon,
        erl_tool: false,
        read_cookie,
    };
    let ResolvedLaunch {
        mut loaded,
        config,
        vm_flags,
        ..
    } = resolve_launch_config(&args, layout.as_ref(), &cli, &env, resolution)?;
    validate_preboot_vm_flags(&args, &config)?;
    let counts = resolve_scheduler_counts(&config.scheduler)?;
    loaded
        .resolved
        .record_vm_flags(&vm_flags, counts.total, counts.dirty_cpu_total);
    Ok(loaded)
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

/// Load the configuration for a daemon, `run`, or launcher command: an explicit
/// `--config`, else `DREAMVM_CONFIG`, else `./dreamvm.toml` (never a parent
/// directory), with `--profile` / `DREAMVM_PROFILE`, `[profiles.*]`,
/// `[targets.*]`, and `dreamvm.local.toml` where the command allows it.
pub(crate) fn load_unified_for_runtime(
    manifest: Option<&Path>,
    config: Option<&Path>,
    profile: Option<&str>,
    subcommand: SubcommandKind,
) -> Result<(PathBuf, ResolvedDreamConfig), DaemonError> {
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

/// Group the ordinary flags of a launch the way OTP's `init` does, and return
/// them with the plain arguments that belong to no flag.
///
/// A token starting with `-` opens a flag; the plain tokens after it are its
/// arguments. A `+` flag belongs to the emulator and takes only its own
/// operands, even ones that look like flags (`+S -1`), so the tokens after them
/// still belong to the `-` flag before it. `--` ends a flag source: a plain
/// token after it belongs to no flag. A lone `-` starts OTP's empty-atom flag.
///
/// This builds [`VmArgs`](erly_release::config::VmArgs) directly rather than
/// through `vm.args` text, which could not carry an argument holding a newline
/// (`elixir -e $'IO.puts(:a)\nIO.puts(:b)'`).
pub(super) fn erl_flags_to_vm_args(
    tokens: &[OsString],
) -> (erly_release::config::VmArgs, Vec<OsString>) {
    use erly_release::config::{VmArgs, VmFlag};

    let mut flags: Vec<VmFlag> = Vec::new();
    let mut bare = Vec::new();
    let mut current = None;
    let mut at = 0;
    while let Some(token) = tokens.get(at) {
        at += 1;
        if token == "--" {
            current = None;
        } else if is_flag_token(token) {
            let name = token.to_string_lossy().into_owned();
            let mut args = Vec::new();
            if name.starts_with('+') {
                let end = at + launcher_operand_count(tokens, at - 1);
                args.extend_from_slice(&tokens[at..end]);
                at = end;
            } else {
                current = Some(flags.len());
            }
            let line = u32::try_from(flags.len() + 1).unwrap_or(u32::MAX);
            flags.push(VmFlag { line, name, args });
        } else if let Some(index) = current {
            flags[index].args.push(token.clone());
        } else {
            bare.push(token.clone());
        }
    }
    (VmArgs { flags }, bare)
}

pub(super) fn build_beam_environment(
    mode: BeamEnvMode,
    assignments: &[OsString],
) -> Result<Arc<dreamvm_resources::env_store::EnvStore>, DaemonError> {
    validate_beam_environment_assignments(assignments)?;
    let environment = match mode {
        BeamEnvMode::Inherit => dreamvm_resources::env_store::EnvStore::from_host(),
        BeamEnvMode::Empty => dreamvm_resources::env_store::EnvStore::from_pairs(
            std::iter::empty::<(String, String)>(),
        ),
    };

    for assignment in assignments {
        let (key, value) =
            split_assignment(assignment).expect("BEAM environment assignment validated above");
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
    assignments: &[OsString],
) -> Result<(), DaemonError> {
    for assignment in assignments {
        let Some((key, _)) = split_assignment(assignment) else {
            return Err(DaemonError::usage(
                "--beam-env-set expects NAME=VALUE (for example --beam-env-set LANG=C.UTF-8)",
            ));
        };
        if key.is_empty() {
            return Err(DaemonError::usage(
                "--beam-env-set requires a non-empty variable name",
            ));
        }
        if assignment.as_encoded_bytes().contains(&0) {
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
            resolve_config(
                &DaemonArgs {
                    erl_flags: flags.iter().map(OsString::from).collect(),
                    ..DaemonArgs::default()
                },
                None,
                false,
                &[],
            )
            .map(|launch| launch.config)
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
            // Operands OTP's usage path refuses on flags the node honours.
            &["+W", "x"][..],
            &["+pc", "bogus"][..],
            &["+C", "bogus"][..],
            &["+JPcover", "maybe"][..],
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
        assert!(parse(&["+W", "e"]).is_ok());
    }

    #[test]
    fn emulator_flags_take_only_their_own_operands() {
        let tokens = [
            "-foo", "+S", "-1", "bar", "+hms", "233", "--", "+B", "plain",
        ];
        let (parsed, bare) = erl_flags_to_vm_args(&tokens.map(OsString::from));
        let groups: Vec<(&str, Vec<&str>)> = parsed
            .flags
            .iter()
            .map(|flag| {
                let args = flag.args.iter().filter_map(|arg| arg.to_str()).collect();
                (flag.name.as_str(), args)
            })
            .collect();
        assert_eq!(
            groups,
            [
                ("-foo", vec!["bar"]),
                ("+S", vec!["-1"]),
                ("+hms", vec!["233"]),
                ("+B", vec![]),
            ]
        );
        assert_eq!(bare, ["plain"]);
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
            let tokens = [flag.into()];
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
        let err = validate_beam_environment_assignments(&["sample-token".into()])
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_host_runtime::config::unified::{
        UnifiedDreamToml, UnifiedResolveInputs, resolve_unified,
    };

    #[test]
    fn a_bare_config_flag_naming_the_release_file_is_not_read_twice() {
        let flags = |args: &DaemonArgs| {
            let launch = args.launch_flags().unwrap();
            launch
                .flags
                .flags
                .iter()
                .map(|f| f.name.clone())
                .collect::<Vec<_>>()
        };
        let mut args = DaemonArgs {
            erl_flags: ["-config", "-s", "x"].map(OsString::from).into(),
            ..DaemonArgs::default()
        };
        args.launch_flags = Some(args.launch_flags().unwrap().into_owned());
        args.release_sys_config = Some(PathBuf::from(".config"));
        assert_eq!(flags(&args), ["-config", "-s"]);
        drop_repeated_release_config(&mut args);
        assert_eq!(flags(&args), ["-s"]);

        args.release_sys_config = Some(PathBuf::from("other.config"));
        args.erl_flags = ["-config"].map(OsString::from).into();
        args.launch_flags = None;
        args.launch_flags = Some(args.launch_flags().unwrap().into_owned());
        drop_repeated_release_config(&mut args);
        assert_eq!(flags(&args), ["-config"]);
    }
    #[test]
    fn embedded_apps_are_used_only_without_launch_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("launch.toml");
        let empty = "[project]\nstart_apps = []\n";
        std::fs::write(&file, empty).unwrap();
        for (manifest_path, config_path, start, expected) in [
            (None, None, vec![], vec!["embedded"]),
            (Some(file.clone()), None, vec![], vec![]),
            (None, Some(file), vec![], vec![]),
            (None, None, vec!["explicit".to_owned()], vec![]),
        ] {
            let args = DaemonArgs {
                manifest: manifest_path,
                config: config_path,
                start,
                ..DaemonArgs::default()
            };
            let mut launch = resolve_config(&args, None, false, &[]).unwrap();
            launch.apply_embedded_start_apps(&args.start, &["embedded"]);
            assert_eq!(launch.config.boot.start_apps, expected);
        }
    }

    #[test]
    fn daemon_async_threads_match_the_effective_config() {
        let args = DaemonArgs {
            beam_env: BeamEnvMode::Empty,
            ..DaemonArgs::default()
        };
        for source in ["", "[vm]\nasync_threads = 7\n"] {
            let resolved = resolve_unified(&UnifiedResolveInputs {
                subcommand: SubcommandKind::Daemon,
                base_file: Some(UnifiedDreamToml::parse(source).unwrap()),
                ..UnifiedResolveInputs::default()
            })
            .unwrap();
            let config = resolved.to_vm_config(Path::new("."), &VmFlags::default(), None);
            let threads =
                resolved_async_threads(&args, config.scheduler.async_threads, true).unwrap();
            assert_eq!(threads, resolved.effective.async_threads);
        }
        assert_eq!(resolved_async_threads(&args, None, false).unwrap(), 1);
    }
}
