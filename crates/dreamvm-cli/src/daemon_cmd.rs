//! `dreamvm daemon`: the long-lived node-runner.
//!
//! One invocation:
//!
//! - Resolves a [`VmConfig`] through the configuration precedence chain
//!   (`CLI flags > env > dream.toml > defaults`), reading an optional
//!   `dream.toml` (`--config`) and projecting any OTP `vm.args`-style
//!   forward-compat flags through `CliOverrides::from_vm_args`.
//! - Boots a [`Scheduler`] (the VM substrate: it owns ProcessState and the resident Store the
//!   node routes incoming dist messages into, and the `ac_tab` the B2 seeders
//!   write into), configures that VM's logging backend, and seeds `sys.config`
//!   / `.app` env into that controller at boot order via B2's
//!   `collect_daemon_env_tuples`.
//! - Constructs a [`DreamNode`] from the resolved node name and cookie, enabling
//!   TLS distribution (the C5 seam) when `dream.toml [dist]` carries TLS
//!   material, and -- when a node name is configured -- `listen`s (binding a
//!   dist listener + registering with EPMD).
//! - Prints a startup banner (node name, version, OTP-compat line).
//! - Runs the accept + poll loop until SIGTERM/SIGINT, then shuts down
//!   cleanly: `stop_listening` (unregister EPMD) + disconnect peers.
//!
//! `--check` performs steps 1-2 + the banner, then parses the same
//! `--boot-app` / `--sys-config` (+ vm.args `-config` / `-configfd`) env-config sources the
//! launch path reads, and exits 0 without binding any socket: a dry-run that
//! validates the real launch configuration.
//!
//! ## On-demand code loading (D1b)
//!
//! The daemon assembles the runtime code search path from `-pa`/`-pz` (the
//! forward-compat flags + `--vm-args`), `ERL_LIBS`, and the `dream.toml`
//! `[code] paths`, then installs it on the scheduler via
//! [`configure_code_path`]. With the path set, a cross-module call into a
//! module that is not yet in the dispatch table resolves its `.beam` on disk
//! and loads it lazily -- DREAM's `error_handler:undefined_function/3` then
//! `code:ensure_loaded/1` auto-load hook, where the scheduler's
//! `ensure_module_loaded` fulfils the interpreter's `ModuleNotLoaded` signal.
//! The `code:*` BIFs are served natively over the same registry. This lets a
//! real OTP/Phoenix application load its hundreds of modules lazily on first
//! call instead of needing every one preloaded.
//!
//! ## Auto-start (Phase 6.0)
//!
//! After step 6 (the `.boot` script, if any) the daemon drives
//! `application:ensure_all_started/1` for each app in the resolved
//! `start_apps` list. The list is the union of `dream.toml [boot] start_apps`
//! (Phase 6.0 config surface) and any `--start <app>` CLI flags (CLI apps
//! appended after file apps, deduplicated). This mirrors exactly the in-process
//! boot script that `crates/dreamvm/tests/phase5_phoenix_boot.rs` proves; the
//! daemon now runs the same path.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use dreamvm_atom_table::{AtomLimit, AtomTable};
use dreamvm_bif_erlang as _;
use dreamvm_config::{
    CliOverrides, CookieMode, DistTlsParams, DistTlsVerify, DreamToml, EnvOverrides, EnvTuple,
    EpmdMode, NodeNameMode, VmConfig, VmFlags, collect_env_tuples_from_app,
    collect_env_tuples_from_sys_config, resolve, validate_mode_flag,
};
use dreamvm_distribution::DistTlsConfig;
use dreamvm_node::{
    DistributionRuntime, DistributionWorkerBridge, DistributionWorkerEndpoint,
    DistributionWorkerEndpointDrive, DistributionWorkerTransitionOutcome, DreamNode, EpmdLease,
    EpmdOwnership, EpmdStrategy, InboundListenerEvent,
};
use dreamvm_sched::Scheduler;
use erly_symbols::NodeName;

use crate::health_probe::{ReadyFlag, serve as serve_health_probe};
use crate::{EXIT_EXCEPTION, EXIT_LOAD_ERROR, EXIT_SUCCESS, EXIT_USAGE};
use boot::{
    register_init_relay, run_boot_executor_with_distribution, run_boot_script,
    run_deferred_distributed_apps, run_start_apps,
};
use code_path::{
    OtpSource, configure_code_path, erl_flags_has_eval_or_run, erl_flags_have_custom_user,
    erl_flags_have_peer_user, extract_root_from_args, resolve_otp_source,
};
pub(crate) use code_path::{augment_run_code_path_with_otp_libs, path_candidates};
use config::{
    apply_release_layout_defaults, apply_resolved_release_environment, build_beam_environment,
    erl_flags_to_vm_args, expose_self_tool_commands, prepare_release_runtime_config,
    prepare_vm_clock, read_vm_args, resolve_config, resolve_release_layout,
    validate_beam_environment_assignments,
};
#[cfg(unix)]
use cookie::start_custom_epmd;
use cookie::{
    BootDistribution, acquire_epmd, prepare_static_configured_distribution, print_banner,
    start_dynamic_remsh_distribution, start_static_configured_distribution,
};
use erlexec::{
    check_elixir_cli_flag_support, compat_flag_support, dispatch_erlexec_man,
    erl_shim_halts_before_shell, expand_args_file_in_erl_flags, extract_erlexec_frontend_flags,
    terminal_s_missing_module,
};
pub(crate) use erlexec::{
    erl_shim_wants_shell, normalize_erlexec_mode_flags, prepare_erlexec_args,
};
use hosts::{
    install_native_code_host, install_native_file_server_2, install_native_global_host,
    install_native_io_host, install_native_net_kernel_host, native_host_name_is_free,
};
use init_args::{
    DeferredRemoteShell, PEER_USER_MODULE, configure_init_args, has_erl_remsh_arg,
    host_part_for_bare_name, invoked_program_name, local_hostname_for_node, resolve_boot_value,
    seed_init_script_name,
};
pub(crate) use init_args::{extract_boot_flag, extract_boot_var_flags, inject_scripted_boot};
use kernel_io::{
    clear_deferred_remsh_noshell, clear_deferred_user_nouser, custom_user_mod,
    defers_custom_user_start, register_kernel_io_processes, selected_custom_user,
    spawn_custom_user_process_concurrent, spawn_remote_shell_concurrent, start_custom_user_process,
};
use on_demand::{
    OnDemandDist, bring_up_on_demand_dist, drain_on_demand_dist_workers,
    drain_on_demand_stop_requests, drive_on_demand_dist_owner_step,
    fail_closed_dynamic_distribution, finish_on_demand_dist, on_demand_tick_wait,
    pump_on_demand_dist_boot, serve_master_distribution_boot_step,
};
#[cfg(test)]
use resources::resolve_scheduler_counts;
use resources::{
    SchedulerCounts, VmResourceSnapshot, apply_cgroup_advisory_defaults, configure_vm_flags,
    configured_atom_table, extract_atom_table_size, resolve_dirty_cpu_scheduler_counts,
    resolve_scheduler_counts_with_percentages, resolved_async_threads,
};
pub(crate) use serve::halt_code_for_exit;
use serve::{
    drive_scheduler_until_signal, forced_scheduler_stop_requested, pump_scheduler_until_tracked,
    run_until_signal, service_inbound_listener, settle_cli_observed_halt,
};
use shim::{
    DynamicDistPrimaryCadence, DynamicDistWorkers, ShimSiblings, etf_charlist,
    read_erlang_startup_file, run_erl_shim_flags_scaled, spawn_erl_shim_flags_concurrent,
    spawn_sibling_scheduler, startup_flags_follow,
};
#[cfg(any(unix, not(unix)))]
use signals::ShutdownSignals;
#[cfg(any(unix, not(unix)))]
pub(crate) use signals::install_signal_handlers;
#[cfg(feature = "oom-hook")]
use signals::oom_hook_fn;
use signals::{
    PanicCapture, arm_forced_shutdown_signal, daemon_crash_reason, install_oom_hook,
    set_break_query_sender,
};
pub(crate) use signals::{sd_notify_ready, sd_notify_stopping, write_crashdump_now};
use sys_config::{
    collect_daemon_env_tuples, load_daemon_sys_configs, load_unprepared_file_sys_configs,
};

#[cfg(feature = "test-observability")]
type StoppedRuntimeObservation = crate::runtime_observation::StoppedRuntimeObservation;
#[cfg(not(feature = "test-observability"))]
type StoppedRuntimeObservation = ();

#[cfg(feature = "test-observability")]
fn stopped_runtime_observation(scheduler: &Scheduler) -> StoppedRuntimeObservation {
    let observation = crate::runtime_observation::StoppedRuntimeObservation::capture(scheduler);
    if tracing::enabled!(target: "dreamvm_cli::effect_counts", tracing::Level::DEBUG) {
        tracing::debug!(
            target: "dreamvm_cli::effect_counts",
            scheduler = scheduler.scheduler_id().get(),
            counts = ?dreamvm_sched::effect_counters::take(),
            dispatch = ?dreamvm_interp::dispatch_observation::snapshot(),
            "stopped scheduler effects"
        );
    }
    observation
}

#[cfg(not(feature = "test-observability"))]
fn stopped_runtime_observation(_scheduler: &Scheduler) -> StoppedRuntimeObservation {}

/// The ceiling on the dirty/offload trap pool -- tokio's blocking pool, where
/// every `#[bif(flavor = dirty_cpu | dirty_io)]` body and every `spawn_blocking`
/// trap runs (v0.8 F2).
///
/// This is tokio's own default (512), adopted DELIBERATELY rather than inherited
/// implicitly. The number is unchanged; what changes is that DREAM now KNOWS it,
/// so `dreamvm:blocking_pool_info/0` can answer `pool_size` with a real value
/// instead of the `unknown` sentinel -- and an operator watching `in_flight`
/// against it can see how close a node is to saturating the pool, which was
/// unanswerable while the denominator was a shrug.
///
/// It is a ceiling, not a reservation: tokio spawns blocking threads on demand
/// and reaps them after an idle timeout, so an idle node holds none of these.
const BLOCKING_POOL_SIZE: usize = 512;

/// True when this process is an interactive-shell boot (`dreamvm erl` /
/// `daemon --shell`). Set once at the top of [`run_inner`], before any
/// banner is printed; read by [`daemon_note!`] / [`daemon_enote!`].
///
/// Shell mode keeps the tty as clean as OTP's `erl`, which prints exactly
/// one banner line (`erlang:system_info(system_version)`, written by
/// `user_drv:init_shell/2`), a blank line, the `Eshell V...` line, and the
/// prompt. DREAM's `system_version` already reads `DREAM x.y.z --
/// BEAM-compatible VM (OTP-x.y.z compatible)`, so the one DREAM-identifying
/// banner the user sees arrives through the OTP path itself -- the
/// CLI's own operator-facing progress lines are demoted to `tracing` and
/// recoverable via `DREAM_LOG=info`.
///
/// A process-wide flag (not a threaded parameter) because daemon mode is a
/// process-wide property and the print sites span the drive thread, the
/// dist serve loop, and the accept-join helper.
static SHELL_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Process-wide flag: this run is an OTP-tool launcher (`escript`, `erlc`)
/// where stdout is a strict program-output contract.
///
/// OTP's `escript`/`erlc` emit nothing to stdout but the program's own output
/// (escript) or write a `.beam` to disk (erlc) -- they print no VM banner and
/// no progress lines. DREAM's daemon progress notes (`dreamvm daemon: ...`)
/// would otherwise pollute that stdout, breaking any caller that captures an
/// escript's output (rebar3, gleam, mix shell-outs). When set, the note macros
/// are demoted exactly like shell mode: `daemon_note!`/`daemon_enote!` route to
/// `tracing::info!` (off by default; recoverable via `DREAM_LOG=info`).
///
/// Set by the OTP-tool launcher for every launcher invocation; never set for
/// the long-lived `daemon` subcommand, whose operator-facing progress lines
/// are scraped by the integration tests.
static QUIET_LAUNCHER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Mark this run as an OTP-tool launcher invocation so the DREAM banner and
/// `dreamvm daemon: ...` progress notes are demoted to `tracing` (off by
/// default; `DREAM_LOG=info` recovers them).
///
/// The OTP-tool launcher sets this for `erlc`/`escript`/`iex`/... The
/// `dreamvm erl` arm routes directly through the daemon path to preserve the
/// interactive REPL, so it must set the flag itself. Without this, a
/// `-noshell` `dreamvm erl` (shell=false, so SHELL_MODE off) would leak the
/// banner + boot notes onto stdout, corrupting the `-eval` output contract.
pub(crate) fn mark_quiet_launcher() {
    QUIET_LAUNCHER.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether daemon progress notes should be suppressed (demoted to `tracing`).
///
/// True in interactive shell mode (`dreamvm erl`) and in OTP-tool launcher mode
/// (`escript`/`erlc`): both are contexts where OTP itself prints none of the
/// `dreamvm daemon: ...` lines and stdout belongs to the program.
fn notes_quiet() -> bool {
    SHELL_MODE.load(std::sync::atomic::Ordering::Relaxed)
        || QUIET_LAUNCHER.load(std::sync::atomic::Ordering::Relaxed)
}

/// Operator-facing daemon progress line on stdout.
///
/// Daemon mode: `println!` -- operators and the integration tests scrape
/// these lines verbatim. Shell mode: demoted to `tracing::info!` so a
/// default `dreamvm erl` boot prints nothing OTP's `erl` would not print.
macro_rules! daemon_note {
    ($($arg:tt)*) => {
        if notes_quiet() {
            tracing::info!($($arg)*);
        } else {
            println!($($arg)*);
        }
    };
}

/// Stderr counterpart of [`daemon_note!`] for boot/shutdown notices.
///
/// Same shell-mode demotion; reserved for the advisory notes daemon
/// operators read on stderr (non-distributed note, halt/SIGTERM notices).
/// Genuine error and warning paths stay loud `eprintln!` in both modes.
macro_rules! daemon_enote {
    ($($arg:tt)*) => {
        if notes_quiet() {
            tracing::info!($($arg)*);
        } else {
            eprintln!($($arg)*);
        }
    };
}

mod boot;
mod code_path;
mod config;
mod cookie;
mod erlexec;
mod hosts;
mod init_args;
mod kernel_io;
mod on_demand;
mod resources;
mod serve;
mod shim;
mod signals;
mod sys_config;

#[cfg(test)]
mod tests;

/// Initial environment policy for a CLI-started VM.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub enum BeamEnvMode {
    /// Snapshot the command's host environment when the VM starts.
    #[default]
    Inherit,
    /// Do not inherit host variables. DREAM adds a private PATH and HOME fallback.
    Empty,
}

#[derive(Debug)]
pub(crate) struct LoadedSysConfig {
    pub(crate) display: String,
    pub(crate) config: erly_config::SysConfig,
    pub(crate) configfd_cache: Option<(i32, erly_etf::Term)>,
}

/// Internal launch scratchpad mutated during boot, separated from the operator-facing
/// [`DaemonArgs`].
#[derive(Debug, Default)]
pub(crate) struct DaemonLaunchState {
    pub(crate) epmd_start_command: Option<String>,
    pub(crate) eval_erlangrc: bool,
    pub(crate) loaded_sys_config: Option<Vec<LoadedSysConfig>>,
    pub(crate) prepared_env: Option<Vec<EnvTuple>>,
    pub(crate) erlexec_prepared: bool,
    elixir_cli_startup: bool,
}

/// Arguments for `dreamvm daemon` and `dreamvm erl`.
#[derive(Args, Debug, Default)]
pub struct DaemonArgs {
    /// Path to a `dream.toml` VM-config file. If omitted, DREAM uses
    /// `dream.toml` in the current directory when present.
    #[arg(long = "config", value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Node name (`name@host`). This overrides `DREAM_NODE`, `dream.toml`, and
    /// `-name` or `-sname` in the trailing Erlang flags.
    #[arg(long = "name", value_name = "NODE")]
    pub name: Option<String>,

    /// Distribution cookie. This overrides `DREAM_COOKIE`, `ERL_COOKIE`,
    /// `dream.toml`, and `-setcookie` in the trailing Erlang flags.
    #[arg(long = "cookie", value_name = "COOKIE")]
    pub cookie: Option<String>,

    /// Override the primary log level (`emergency`..`debug`, or `none`/`all`).
    #[arg(long = "log-level", value_name = "LEVEL")]
    pub log_level: Option<String>,

    /// Initial environment visible to BEAM code and programs it starts.
    /// Both modes expose this executable's DREAM language-tool commands.
    /// DREAM supplies a private writable HOME when neither mode provides one.
    #[arg(long = "beam-env", value_enum, default_value_t = BeamEnvMode::Inherit)]
    pub beam_env: BeamEnvMode,

    /// Set one variable in the VM environment after applying --beam-env.
    /// Repeat for additional variables. The first '=' separates name and value.
    /// An explicit PATH follows DREAM's private language-tool directory.
    #[arg(long = "beam-env-set", value_name = "NAME=VALUE")]
    pub beam_env_set: Vec<String>,

    /// OTP release root directory. When set, DREAM reads
    /// `releases/start_erl.data` to find the active release version and
    /// uses its `start.boot`, `lib/`, `sys.config`, `vm.args`, and standard
    /// release environment as launch defaults. Explicit options and environment
    /// variables override the discovered values.
    /// If omitted, DREAM checks `DREAM_RELEASE_ROOT`, then looks for sibling
    /// `releases/` and `lib/` directories above the executable.
    #[arg(long = "release-root", value_name = "DIR")]
    pub release_root: Option<PathBuf>,

    /// Select an OTP root. A directory uses that on-disk installation. `auto`
    /// discovers the installation through `erl` on PATH. If omitted, DREAM
    /// uses `DREAM_OTP_ROOT`, then the OTP runtime embedded in this executable.
    /// The command fails if none is available.
    #[arg(long = "otp-root", value_name = "DIR|auto")]
    pub otp_root: Option<String>,

    /// Path to an OTP `vm.args` file (`-args_file` equivalent). Explicit
    /// `--name` and `--cookie` options override values from this file.
    #[arg(long = "vm-args", value_name = "FILE")]
    pub vm_args: Option<PathBuf>,

    /// Path to an OTP `sys.config` file (`-config` equivalent). Repeat to load
    /// more files; later files override earlier ones for the same key.
    #[arg(long = "sys-config", value_name = "FILE")]
    pub sys_config: Vec<PathBuf>,

    /// Path to a `.app` / `.app.src` resource whose `{env, ...}` defaults seed
    /// the env table first (below `sys.config`). Repeatable.
    #[arg(long = "boot-app", value_name = "FILE")]
    pub boot_app: Vec<PathBuf>,

    /// Path to an OTP `.boot` release script (`-boot` equivalent). DREAM runs
    /// it before serving traffic. If omitted, modules load on demand and
    /// applications start only when requested.
    #[arg(long = "boot", value_name = "FILE")]
    pub boot: Option<PathBuf>,

    /// Bind a variable used by an OTP boot script (`-boot_var VAR VALUE`
    /// equivalent). Repeat as needed. `$ROOT` is always derived from the boot
    /// file location.
    #[arg(long = "boot-var", value_names = ["VAR", "VALUE"], num_args = 2, action = clap::ArgAction::Append)]
    pub boot_var: Vec<String>,

    /// OTP application to start after the boot script. Repeat as needed.
    /// Applications from `dream.toml [boot].start_apps` run first; duplicates
    /// use their first occurrence.
    #[arg(long = "start", value_name = "APP")]
    pub start: Vec<String>,

    /// Distribution listen port. `0` (the default) binds an ephemeral port. A
    /// `dream.toml [dist] port_min` is used when this is unset.
    #[arg(long = "listen-port", value_name = "PORT")]
    pub listen_port: Option<u16>,

    /// EPMD daemon address (`host:port`). Highest precedence; beats the
    /// `dream.toml [dist] epmd`. Absent: the standard `127.0.0.1:4369`. Point a
    /// node at a private EPMD on an ephemeral port to avoid contending for the
    /// well-known port across parallel clusters.
    #[arg(long = "epmd-address", value_name = "ADDR")]
    pub epmd_address: Option<String>,

    /// EPMD sourcing policy: `auto` (default), `embedded`, or `external`.
    ///
    /// `auto` mirrors OTP `erl`'s first-node-starts-epmd behaviour: if no
    /// external EPMD answers at the configured address, DREAM binds its own
    /// in-process EPMD daemon; otherwise it registers against the running one.
    /// `embedded` always binds the in-process daemon and fails if the address
    /// is already taken. `external` requires an external EPMD. This option beats
    /// `DREAM_EPMD_MODE` and `dream.toml [dist] epmd_mode`. Ignored when
    /// `ERL_DIST_PORT` is set (that path bypasses EPMD entirely).
    #[arg(long = "epmd-mode", value_name = "MODE")]
    pub epmd_mode: Option<String>,

    /// Maximum milliseconds to wait for applications to shut down cleanly.
    /// OTP's `-shutdown_time` equivalent. When omitted, the kernel application's
    /// `shutdown_timeout` setting may supply the deadline; without either value,
    /// DREAM waits indefinitely. `0` also means no deadline.
    #[arg(long = "shutdown-time", value_name = "MS")]
    pub shutdown_time: Option<u64>,

    /// HTTP health probe bind address (`host:port`). When set, DREAM serves:
    ///   GET /healthz -> 200 OK (liveness: daemon is alive)
    ///   GET /readyz  -> 200 OK after apps start, 503 before (readiness)
    /// If omitted, no HTTP listener is started. This option overrides
    /// `DREAM_HEALTH_BIND` and `dream.toml [health].bind`. Systemd readiness is
    /// reported at the same point in the boot sequence.
    #[arg(long = "healthz-addr", value_name = "ADDR")]
    pub healthz_addr: Option<String>,

    /// Resolve config, init logging, print the banner, parse the same
    /// `--boot-app` / `--sys-config` env-config files the launch path reads,
    /// and exit 0 without binding a socket. This validates the same files used
    /// by a real launch.
    #[arg(long = "check")]
    pub check: bool,

    /// Boot DREAM as an interactive Erlang shell (`erl`-style REPL).
    ///
    /// The `erl` command enables this automatically. `daemon --shell` is the
    /// equivalent long form.
    #[arg(long = "shell")]
    pub shell: bool,

    /// Crashdump format: `text` (OTP-compatible `erl_crash.dump`), `cbor`
    /// (DREAM-native CBOR), or `both` (the default). `text` enables
    /// `crashdump_viewer:start/1` and `:recon` dump tools; `cbor` is compact
    /// and machine-readable; `both` writes both files side-by-side. Beats
    /// `dream.toml [crashdump] format` and the built-in default.
    #[arg(long = "crashdump-format", value_name = "FORMAT")]
    pub crashdump_format: Option<String>,

    /// Erlang runtime flags that a release wrapper may pass
    /// (`-name`, `-sname`, `-setcookie`, `-config`, `-pa`, `-pz`,
    /// `-proto_dist`, `-boot`, and `-mode`). Recognized options participate in
    /// the same configuration precedence as their DREAM equivalents. Pass them
    /// after `--`, for example `daemon -- -name n@h -setcookie c`.
    ///
    /// `-remsh n@host` connects this shell to a named remote node. Without an
    /// explicit local `-name`/`-sname`, the target assigns DREAM a hidden dynamic
    /// name. A named DREAM node can also serve remote shells from other BEAM
    /// nodes.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "ERL_FLAGS"
    )]
    pub erl_flags: Vec<String>,

    /// Effective parsed VM and inline flags cached for reuse across boot resolution.
    #[arg(skip)]
    pub(crate) effective_flags: Option<EffectiveFlags>,
}

#[derive(Debug, Clone)]
pub(crate) struct EffectiveFlags {
    pub(super) vm_args: Option<erly_config::VmArgs>,
    pub(super) inline: erly_config::VmArgs,
}

impl EffectiveFlags {
    fn load(args: &DaemonArgs, effective_vm_args: Option<&Path>) -> Result<Self, DaemonError> {
        let vm_args = match effective_vm_args {
            Some(path) => Some(read_vm_args(path)?),
            None => None,
        };
        let inline = erl_flags_to_vm_args(&args.erl_flags);
        Ok(Self { vm_args, inline })
    }

    pub(super) fn combined_runtime_vm_args(&self) -> erly_config::VmArgs {
        let mut combined = self
            .vm_args
            .clone()
            .unwrap_or(erly_config::VmArgs { flags: Vec::new() });
        combined.flags.extend(
            self.inline
                .flags
                .iter()
                .filter(|flag| flag.name != "++S")
                .cloned(),
        );
        combined
    }
}

impl DaemonArgs {
    pub(crate) fn default_for_launcher(erl_flags: Vec<String>) -> Self {
        Self {
            erl_flags,
            ..Default::default()
        }
    }

    fn effective_flags(
        &self,
        effective_vm_args: Option<&Path>,
    ) -> Result<std::borrow::Cow<'_, EffectiveFlags>, DaemonError> {
        if let Some(ref flags) = self.effective_flags {
            Ok(std::borrow::Cow::Borrowed(flags))
        } else {
            Ok(std::borrow::Cow::Owned(EffectiveFlags::load(
                self,
                effective_vm_args,
            )?))
        }
    }
}

/// Run a daemon while carrying an exact generated native-text expectation.
pub(crate) fn run_with_bundle_and_native_text_plan(
    args: DaemonArgs,
    bundle: dreamvm_code_server::RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> std::process::ExitCode {
    run_with_bundle_and_launch_state_and_native_text_plan(
        args,
        DaemonLaunchState::default(),
        bundle,
        native_text_plan_input,
    )
}

/// Run a daemon with explicit launch state while carrying an exact generated native-text expectation.
pub(crate) fn run_with_bundle_and_launch_state_and_native_text_plan(
    args: DaemonArgs,
    launch_state: DaemonLaunchState,
    bundle: dreamvm_code_server::RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> std::process::ExitCode {
    if let Some(mode) = crate::core_engine::selected_mode()
        && let Some(plan_res) = try_build_core_erl_launch_plan(&args, &bundle)
    {
        return match plan_res {
            Ok(plan) => crate::core_engine::run_erl_plan_on_core_vm(plan, mode),
            Err(code) => code,
        };
    }
    let result = run_inner(args, launch_state, bundle, native_text_plan_input);
    // The VM is done. Restore cooked tty unconditionally before returning the
    // ExitCode -- the interactive `halt`/`init:stop` and post-boot SIGTERM
    // paths terminate by returning from `main` (the interp halt-drain surfaces
    // `HaltRequested`). This is the return-from-main half of our
    // `sys_tty_reset`; the `process::exit`/abort and break-menu paths restore at
    // their own call sites. Idempotent.
    dreamvm_bif_erlang::prim_tty::force_restore_tty();
    match result {
        Ok(code) => std::process::ExitCode::from(code),
        Err(DaemonError { code, message, .. }) => {
            eprintln!("error: {message}");
            std::process::ExitCode::from(code)
        }
    }
}

/// Classify user-authored paths and local execution targets before a language
/// launcher adds its standard-library prefix.
pub(crate) fn elixir_cli_startup_eligible(tool: &str, user_args: &[String]) -> bool {
    if !matches!(tool, "elixir" | "elixirc" | "iex" | "mix") {
        return false;
    }
    if [
        "ELIXIR_ERL_OPTIONS",
        "ERL_AFLAGS",
        "ERL_FLAGS",
        "ERL_ZFLAGS",
        "ERL_LIBS",
    ]
    .into_iter()
    .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return false;
    }
    if tool == "mix" {
        return true;
    }
    if tool == "elixirc"
        && user_args
            .iter()
            .take_while(|arg| arg.as_str() != "--")
            .any(|arg| matches!(arg.as_str(), "-pa" | "-pz"))
    {
        return false;
    }

    let mut has_local_target = matches!(tool, "elixirc" | "iex");
    let mut i = 0;
    while i < user_args.len() {
        let tok = user_args[i].as_str();
        let Some((_class, arity)) = erlexec::elixir_cli_flag_class(tok) else {
            if matches!(tok, "--version" | "--help" | "-h") {
                return false;
            }
            if tok == "--" {
                if user_args.get(i + 1).is_some() {
                    has_local_target = true;
                }
            } else {
                has_local_target = true;
            }
            break;
        };
        if matches!(
            tok,
            "-pa"
                | "-pz"
                | "--erl"
                | "--vm-args"
                | "--boot"
                | "--erl-config"
                | "--rpc-eval"
                | "--remsh"
                | "-v"
        ) {
            return false;
        }
        if matches!(tok, "+elixirc" | "+iex" | "-e" | "--eval" | "-r" | "-pr") {
            has_local_target = true;
        }
        i += 1 + (arity - 1).min(user_args.len().saturating_sub(i + 1));
    }
    has_local_target
}

/// Prepare daemon arguments and launch state for an `erl` tool or subcommand invocation.
///
/// Unifies flag preparation, quiet launcher suppression, Elixir CLI flag validation,
/// `.erlang` startup evaluation derivation, scripted boot injection, and pre-shell halt
/// slogan emission across `erl` basename execution and `dreamvm erl`.
pub(crate) fn prepare_erl_tool_daemon_args(
    tool: &'static str,
    mut args: DaemonArgs,
) -> Result<(DaemonArgs, DaemonLaunchState), std::process::ExitCode> {
    // OTP-tool launcher: suppress the DREAM banner + daemon progress notes.
    // `erl`/`erlc`/`escript`/`iex`/`elixir`/`mix` all reach the VM through this
    // entry, and none of them print the `dreamvm daemon: ...` lines OTP itself
    // would never emit -- stdout belongs to the program (escript output, an
    // `-eval` result, the interactive shell). The notes are recoverable via
    // `DREAM_LOG=info`. The long-lived `daemon` subcommand does NOT call
    // the OTP-tool launcher, so its operator-facing progress lines (scraped by the
    // integration tests) are unaffected.
    mark_quiet_launcher();
    let elixir_cli_startup =
        args.vm_args.is_none() && elixir_cli_startup_eligible(tool, &args.erl_flags);
    let erl_flags = prepare_erlexec_args(tool, args.erl_flags)?;
    // CB-4f (Elixir follow-up): the erlexec classifier above stops at `-extra`,
    // but the Elixir/iex/mix user-facing flags (`-e`, `--erl`, `--pipe-to`, ...)
    // are consumed by the `:elixir` CLI from the post-`-extra` plain args. Run the
    // Elixir-CLI classifier over that tail for the Elixir family so a recognised
    // unimplemented Elixir flag raises + records rather than silently mis-running.
    if matches!(tool, "elixir" | "elixirc" | "iex" | "mix")
        && let Some(extra) = erl_flags.iter().position(|t| t == "-extra")
        && let Err(DaemonError { code, message, .. }) =
            check_elixir_cli_flag_support(tool, &erl_flags[extra + 1..])
    {
        eprintln!("error: {message}");
        return Err(std::process::ExitCode::from(code));
    }
    // .erlang: OTP's default `erl` boots `start.boot`, whose trailing
    // `{apply,{c,erlangrc,[]}}` evaluates `$HOME/.erlang`. The basename-`erl`
    // launcher stands in for that default boot, so it must evaluate `.erlang` too
    // -- for BOTH the interactive REPL and `-noshell` scripting (`-noshell` only
    // suppresses the shell; OTP still boots the default system and runs erlangrc).
    // Mirror the `dreamvm erl` subcommand's `!user_supplied_boot` decision, computed
    // from the RAW user flags NOW -- before the `inject_scripted_boot` below, which
    // prepends `-boot no_dot_erlang` as DREAM's AC-bootstrap for `-eval`/`-run`/`-s`
    // and must NOT itself suppress erlangrc (run_inner evaluates `.erlang` via a
    // SEPARATE `eval_erlangrc` step after that boot, matching OTP's start.boot =
    // AC + erlangrc). Suppressed for:
    //   - non-`erl` tools (erlc/escript/iex/elixir/mix/dialyzer/...): `-boot
    //     no_dot_erlang` by design, they never evaluate `$HOME/.erlang`;
    //   - an explicit user `-boot <value>`: that boot script owns its own erlangrc
    //     decision;
    //   - a custom `-user <Mod>`: OTP's `peer` self-spawn re-execs `erl` with
    //     `-user peer` and must keep the historical no-erlangrc / unconditional-
    //     `started` behaviour (a peer child must not run the operator's interactive
    //     `.erlang`); other custom-user launchers are treated the same.
    // When `eval_erlangrc && shell`, `run_inner` arms that scheduler's typed boot
    // gate so the interactive first input line waits for erlangrc completion; a
    // `-noshell` run skips the gate but still evaluates erlangrc, matching OTP's
    // ordering. Pinned by `dream_dot_erlang_startup_diff` (erl-symlink cases).
    let eval_erlangrc = tool == "erl"
        && args.boot.is_none()
        && extract_boot_flag(&erl_flags).is_none()
        && !erl_flags_have_custom_user(&erl_flags);
    let erl_flags = inject_scripted_boot(erl_flags, args.boot.is_some());
    if args.boot.is_none() {
        args.boot = extract_boot_flag(&erl_flags).map(PathBuf::from);
    }
    args.boot_var.extend(extract_boot_var_flags(&erl_flags));
    let wants_shell = args.shell || erl_shim_wants_shell(&erl_flags);
    let startup_halts = erl_shim_halts_before_shell(&erl_flags);
    if wants_shell && startup_halts {
        // `user_drv` normally owns the emulator slogan. An init action that
        // halts before user_sup releases the shell (ct_run's normal launcher
        // shape) still gets OTP's emulator banner, but never an Eshell banner.
        // Emit DREAM's corresponding slogan at the same boundary.
        println!(
            "DREAM {} -- BEAM-compatible VM (OTP-{} compatible)\n",
            env!("CARGO_PKG_VERSION"),
            dreamvm_interp::pinned_otp_version()
        );
    }
    args.shell = wants_shell && !startup_halts;
    args.erl_flags = erl_flags;
    let launch_state = DaemonLaunchState {
        erlexec_prepared: true,
        elixir_cli_startup,
        eval_erlangrc,
        ..DaemonLaunchState::default()
    };
    Ok((args, launch_state))
}

/// Bundle-aware OTP-compat entry point for a named tool (`erl`, `erlc`,
/// `escript`, etc.).
///
/// The entire argv (everything after `argv[0]`) is treated as OTP-style flags
/// -- no clap subcommand prefix required. This is exactly the `daemon` path
/// but with all flags fed into `erl_flags` so the existing `erl_flags_to_vm_args`
/// + `run_erl_shim_flags` machinery processes them unchanged.
pub(crate) fn run_as_erl_tool_with_bundle_and_native_text_plan(
    tool: &'static str,
    erl_flags: Vec<String>,
    bundle: dreamvm_code_server::RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
    elixir_cli_startup: bool,
) -> std::process::ExitCode {
    let args = DaemonArgs::default_for_launcher(erl_flags);
    let (args, mut launch_state) = match prepare_erl_tool_daemon_args(tool, args) {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    // This bit describes raw user arguments, before generated -pa paths.
    launch_state.elixir_cli_startup = elixir_cli_startup;
    run_with_bundle_and_launch_state_and_native_text_plan(
        args,
        launch_state,
        bundle,
        native_text_plan_input,
    )
}

/// Prepared headless `erl` / `erlc` / `escript` launch specification for [`dreamvm::CoreVm`].
pub(crate) struct CoreErlLaunchPlan {
    pub(crate) code_path: dreamvm_code_server::CodePath,
    pub(crate) init_flags: Vec<(String, Vec<Vec<String>>)>,
    pub(crate) plain_args: Vec<String>,
    pub(crate) actions: Vec<dreamvm::CoreBootAction>,
}

/// Discover OTP `ebin` directories (including `erts-*/ebin` when on disk) and optional
/// embedded OTP archive for [`dreamvm::CoreVm`].
pub(crate) fn discover_otp_ebins_for_core_vm(
    otp_root: Option<&str>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> (
    Vec<PathBuf>,
    Option<dreamvm_code_server::EmbeddedArchive>,
    Option<PathBuf>,
) {
    let source = code_path::resolve_otp_source_opt(otp_root, bundle)
        .ok()
        .or_else(|| code_path::discover_otp_root_auto().map(OtpSource::OnDisk));
    match source {
        Some(OtpSource::OnDisk(root)) => {
            let mut ebins = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&root) {
                let mut erts_ebins: Vec<PathBuf> = entries
                    .filter_map(Result::ok)
                    .filter(|e| {
                        e.file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with("erts-"))
                    })
                    .map(|e| e.path().join("ebin"))
                    .filter(|p| p.is_dir())
                    .collect();
                erts_ebins.sort();
                ebins.extend(erts_ebins);
            }
            if let Some(lib_ebins) = code_path::otp_lib_ebins_on_disk(&root) {
                ebins.extend(lib_ebins);
            }
            (ebins, None, Some(root))
        }
        Some(OtpSource::Embedded(embedded)) => {
            let ebins = embedded.lib_ebin_dirs();
            (ebins, Some(embedded), None)
        }
        None => (Vec::new(), None, None),
    }
}

/// Build a [`CoreErlLaunchPlan`] when `args` represents a non-distributed, headless scripted
/// `erl` invocation (`-eval`, `-s`, `-run`, `-S`). Returns `None` for interactive shells,
/// distributed nodes, or long-lived daemons without scripted boot actions.
pub(crate) fn try_build_core_erl_launch_plan(
    args: &DaemonArgs,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Option<Result<CoreErlLaunchPlan, std::process::ExitCode>> {
    use dreamvm_code_server::{CodePath, CodePathSources, vm_args_code_dirs};

    if args.check
        || args.shell
        || args.name.is_some()
        || std::env::var_os("DREAM_NODE").is_some()
        || erl_flags_have_custom_user(&args.erl_flags)
    {
        return None;
    }
    if args
        .erl_flags
        .iter()
        .take_while(|t| t.as_str() != "-extra")
        .any(|t| matches!(t.as_str(), "-name" | "-sname" | "-remsh"))
    {
        return None;
    }
    if let Some(boot) = args
        .boot
        .as_ref()
        .and_then(|p| p.to_str().map(str::to_owned))
        .or_else(|| extract_boot_flag(&args.erl_flags))
    {
        let stem = Path::new(&boot)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(boot.as_str());
        if !matches!(stem, "start" | "start_clean" | "no_dot_erlang") {
            return None;
        }
    }

    let entries = match shim::collect_shim_entries(args, args.vm_args.as_deref()) {
        Ok(e) => e,
        Err(DaemonError { code, message, .. }) => {
            eprintln!("error: {message}");
            return Some(Err(std::process::ExitCode::from(code)));
        }
    };
    let mfas = match shim::shim_entries_to_mfas(&entries) {
        Ok(m) => m,
        Err(DaemonError { code, message, .. }) => {
            eprintln!("error: {message}");
            return Some(Err(std::process::ExitCode::from(code)));
        }
    };
    if mfas.is_empty() {
        return None;
    }

    let flags = match args.effective_flags(args.vm_args.as_deref()) {
        Ok(f) => f,
        Err(DaemonError { code, message, .. }) => {
            eprintln!("error: {message}");
            return Some(Err(std::process::ExitCode::from(code)));
        }
    };
    let mut pa = Vec::new();
    let mut pz = Vec::new();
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
        erl_libs: std::env::var_os("ERL_LIBS"),
        ..Default::default()
    };
    let mut path = CodePath::from_sources(&sources);
    bundle.applications().append_code_paths(&mut path);
    let mut path_entries: Vec<PathBuf> = path.get_path().to_vec();

    let explicit_root = extract_root_from_args(args).ok().flatten();
    let otp_root_opt = args.otp_root.as_deref().or(explicit_root.as_deref());
    let (otp_ebins, embedded_otp, on_disk_root) =
        discover_otp_ebins_for_core_vm(otp_root_opt, bundle);
    for ebin in otp_ebins {
        if !path_entries.contains(&ebin) {
            path_entries.push(ebin);
        }
    }
    code_path::append_embedded_elixir_paths(&mut path_entries, bundle);
    if !path_entries.iter().any(|p| p.as_os_str() == ".") {
        path_entries.push(PathBuf::from("."));
    }
    for dir in pz {
        if !path_entries.contains(&dir) {
            path_entries.push(dir);
        }
    }
    path.set_path(path_entries);
    if let Some(arch) = embedded_otp {
        path.add_embedded_archive(arch);
    }
    bundle.register_archives(&mut path);

    let root_str = on_disk_root
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| dreamvm_code_server::EMBEDDED_OTP_ROOT.to_owned());
    let mut init_flags: Vec<(String, Vec<Vec<String>>)> = vec![
        ("root".to_owned(), vec![vec![root_str]]),
        ("progname".to_owned(), vec![vec![invoked_program_name()]]),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        init_flags.push((
            "home".to_owned(),
            vec![vec![home.to_string_lossy().into_owned()]],
        ));
    }
    let combined = flags.combined_runtime_vm_args();
    for f in &combined.flags {
        let key = f.name.trim_start_matches(['-', '+']).to_owned();
        if key.is_empty() {
            continue;
        }
        if let Some((_, groups)) = init_flags.iter_mut().find(|(k, _)| *k == key) {
            groups.push(f.args.clone());
        } else {
            init_flags.push((key, vec![f.args.clone()]));
        }
    }
    let plain_args: Vec<String> = match args.erl_flags.iter().position(|t| t == "-extra") {
        Some(pos) => args.erl_flags[pos + 1..].to_vec(),
        None => Vec::new(),
    };

    let actions = mfas
        .into_iter()
        .map(|(m, f, a)| dreamvm::CoreBootAction::Apply {
            module: m.as_str().to_owned(),
            function: f.as_str().to_owned(),
            args: a,
        })
        .collect();

    Some(Ok(CoreErlLaunchPlan {
        code_path: path,
        init_flags,
        plain_args,
        actions,
    }))
}

/// A daemon-startup failure: an exit code + a human-readable diagnostic.
#[derive(Debug)]
struct DaemonError {
    code: u8,
    message: String,
    source: Option<PreloadedModuleActivationRetry>,
}

struct PreloadedModuleActivationRetry {
    module: erly_symbols::Atom,
    _retry: dreamvm_code_server::ModuleActivationRetry,
}

impl std::fmt::Debug for PreloadedModuleActivationRetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreloadedModuleActivationRetry")
            .field("module", &self.module)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for PreloadedModuleActivationRetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "preloaded module {} collided with an activation in progress",
            self.module
        )
    }
}

impl std::error::Error for PreloadedModuleActivationRetry {}

impl std::fmt::Display for DaemonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DaemonError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

impl DaemonError {
    fn exception(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_EXCEPTION,
            message: message.into(),
            source: None,
        }
    }
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_USAGE,
            message: message.into(),
            source: None,
        }
    }
    fn load(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_LOAD_ERROR,
            message: message.into(),
            source: None,
        }
    }

    fn preloaded_activation(
        module: erly_symbols::Atom,
        retry: dreamvm_code_server::ModuleActivationRetry,
    ) -> Self {
        let source = PreloadedModuleActivationRetry {
            module,
            _retry: retry,
        };
        Self {
            code: EXIT_LOAD_ERROR,
            message: source.to_string(),
            source: Some(source),
        }
    }
}

fn validate_native_boot_registrations(scheduler: &mut Scheduler) -> Result<(), DaemonError> {
    let report = dreamvm_host_runtime::validate_native_registrations(scheduler);

    for reg in &report.imports.deferred {
        tracing::warn!(
            target = %format!("{}:{}/{}", reg.module, reg.function, reg.arity),
            "native import target module is not loaded yet; validation deferred"
        );
    }

    if report.imports.should_fail_boot() {
        let targets = report
            .imports
            .missing
            .iter()
            .map(|reg| format!("{}:{}/{}", reg.module, reg.function, reg.arity))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(DaemonError::load(format!(
            "native imports refer to missing exports in loaded modules: {targets}"
        )));
    }

    Ok(())
}

fn run_inner(
    args: DaemonArgs,
    mut launch_state: DaemonLaunchState,
    bundle: dreamvm_code_server::RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> Result<u8, DaemonError> {
    // 0. Expand any -args_file tokens in the trailing erl_flags before any flag
    //    interpretation. OTP's erlexec.c::initial_argv_massage does this before
    //    the entire flag-scan loop, so a -noshell (or any flag) inside a
    //    command-line-referenced args file is visible to all downstream consumers
    //    (projected_vm_args, collect_vm_args_flags, configure_init_args, ...).
    //    OTP-tool launchers set `erlexec_prepared` after the complete
    //    environment merge and skip this command-line-only fallback.
    let mut args = args;
    let (expanded, batch_mode) = if launch_state.erlexec_prepared {
        (std::mem::take(&mut args.erl_flags), false)
    } else {
        let expanded = expand_args_file_in_erl_flags(std::mem::take(&mut args.erl_flags))?;
        normalize_erlexec_mode_flags(expanded)
    };
    if let Some(code) = dispatch_erlexec_man(&expanded) {
        return Ok(code);
    }
    if terminal_s_missing_module(&expanded) {
        eprint!(
            "Error! The -S option must be followed by at least a module to start, such as \
             `-S Module` or `-S Module Function` to start with a function.\r\n\r\n"
        );
        return Ok(0);
    }
    let expanded = if batch_mode {
        // This path is only needed when a batch mode arrived through an args file
        // after the outer launcher made its shell and boot decisions.
        args.shell = false;
        let flags = inject_scripted_boot(expanded, args.boot.is_some());
        if args.boot.is_none() {
            args.boot = extract_boot_flag(&flags).map(PathBuf::from);
        }
        flags
    } else {
        expanded
    };
    let frontend = extract_erlexec_frontend_flags(expanded)?;
    args.erl_flags = frontend.flags;
    args.beam_env_set.extend(frontend.environment);
    let custom_epmd = frontend.epmd_start_command;
    if custom_epmd.is_some() && args.epmd_mode.is_some() {
        return Err(DaemonError::usage(
            "erl -epmd cannot be combined with --epmd-mode; choose one EPMD startup policy",
        ));
    }
    if custom_epmd.is_some() {
        // The launcher command is the startup mechanism. Once it returns,
        // registration must use that external daemon rather than hiding a
        // failed command behind DREAM's normal embedded fallback.
        args.epmd_mode = Some("external".to_owned());
    } else if args.epmd_mode.is_none() {
        args.epmd_mode = frontend.epmd_mode.map(str::to_owned);
    }
    launch_state.epmd_start_command =
        custom_epmd.filter(|_| frontend.epmd_mode != Some("external"));

    // 0b. Publish the shell-mode flag before any banner or progress line so
    //    `daemon_note!`/`daemon_enote!` route correctly from the first print.
    SHELL_MODE.store(args.shell, std::sync::atomic::Ordering::Relaxed);

    // 1a. Attempt OTP release-layout discovery before resolving config so the
    //     discovered sys.config + vm.args can participate in the precedence fold.
    //     Discovery is opportunistic and never fatal: `None` means "no release
    //     tree found; use config-only mode".
    let release_layout = resolve_release_layout(&args);
    let _runtime_sys_config = if let Some(layout) = release_layout.as_ref() {
        apply_release_layout_defaults(&mut args, layout);
        validate_beam_environment_assignments(&args.beam_env_set)?;
        prepare_release_runtime_config(&mut args, layout)?
    } else {
        None
    };

    // vm.args and inline erl_flags are parsed once and cached on DaemonArgs
    // so downstream configuration, resource, and environment resolvers reuse them.
    let effective_vm_args: Option<&Path> = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.as_ref().map(|l| l.vm_args.as_path()));
    args.effective_flags = Some(EffectiveFlags::load(&args, effective_vm_args)?);

    // Configuration descriptors are one-shot process resources. Read and
    // close them once, before any dry-run or runtime consumer inspects the
    // application environment, and keep the parsed value for the lifetime of
    // this VM. File-backed sources are prepared in the same pass so `-config`
    // and `-configfd` retain their exact interleaved command-line order.
    launch_state.loaded_sys_config = Some(load_daemon_sys_configs(
        &args,
        release_layout.as_ref(),
        &bundle,
    )?);

    launch_state.prepared_env = Some(collect_daemon_env_tuples(
        &args,
        release_layout.as_ref(),
        launch_state.loaded_sys_config.as_deref(),
    )?);

    // 1b. Resolve VmConfig via B2's precedence chain. The mapping logic lives in
    //     dreamvm-config; the CLI only fills the override structs and calls
    //     `resolve` (thin-shell discipline). The release layout is passed so the
    //     discovered vm.args participates in the CliOverrides projection.
    let config = resolve_config(&args, release_layout.as_ref(), Some(&launch_state))?;
    if let Some(layout) = release_layout.as_ref() {
        apply_resolved_release_environment(&mut args, layout, &config);
    }
    validate_beam_environment_assignments(&args.beam_env_set)?;

    // erlexec starts EPMD before launching the emulator, and only when the
    // command line already selected a named node. Keep the custom command on
    // this side of runtime and scheduler construction as well. DREAM's
    // validate-only mode deliberately remains side-effect free, while its
    // fixed-port bypass has no EPMD to start.
    if !args.check
        && config.node.is_some()
        && config.dist.erl_dist_port.is_none()
        && let Some(command) = launch_state.epmd_start_command.as_deref()
    {
        #[cfg(unix)]
        start_custom_epmd(command)?;
        #[cfg(not(unix))]
        return Err(DaemonError::usage(
            "erl -epmd is not supported on this platform",
        ));
    }

    // Validate pre-boot capacity flags before `--check` can return success.
    // Keep the constructed table and hand that exact instance to the
    // scheduler so validation and launch cannot drift apart.
    let pre_effective_vm_args: Option<&Path> = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.as_ref().map(|l| l.vm_args.as_path()));
    let memory_limit = dreamvm_config::read_memory_limit();
    // Observed first, so a jemalloc provider has set up its arenas before the
    // VM leases its origins.
    let observation = crate::GLOBAL
        .observe_global()
        .map_err(|_| DaemonError::exception("cannot observe the installed allocation provider"))?;
    let memory_accounting = dreamvm_alloc::VmAccounting::new();
    memory_accounting.certify_complete_contexts(observation);
    let _boot_accounting = memory_accounting
        .context(dreamvm_alloc::AllocationCategory::Other)
        .enter();
    let atom_table_size = extract_atom_table_size(&args, pre_effective_vm_args)?;
    let atom_table = memory_accounting
        .context(dreamvm_alloc::AllocationCategory::Atom)
        .with_scope(|| configured_atom_table(atom_table_size, memory_limit))?;
    let resources = VmResourceSnapshot {
        atom_table,
        memory_limit,
        memory_accounting,
    };

    // 2b. Install the tracing subscriber with the resolved output format.
    //     `DREAM_LOG_FORMAT=json` / `dream.toml [logging] format = "json"` select
    //     the JSON layer. Any other value (or absent) uses the default text layer.
    //     `DREAM_LOG_FILE=<path>` (read inside `init`, per thin-shell
    //     discipline) routes the layer to a file instead of stdout. The `init`
    //     call is idempotent -- if a global subscriber was already installed
    //     (e.g. in tests), it is a no-op.
    //
    //     Shell-mode default: `warning` (not the config level).  In shell mode
    //     the daemon's operator-facing info lines (`daemon_note!` /
    //     `daemon_enote!`) are routed through `tracing::info!`; using `notice`
    //     (-> `info`) as the default would still surface them on stdout and
    //     pollute the REPL tty.  Raising the default to `warning` suppresses
    //     them transparently -- OTP's `erl` prints none of those lines.  The
    //     operator recovers the info stream with `DREAM_LOG=info` (which
    //     `build_filter` checks before the default directive, so this override
    //     has no effect when the env var is set).
    {
        let format = if config.logging.format.eq_ignore_ascii_case("json") {
            dreamvm_logging::Format::Json
        } else {
            dreamvm_logging::Format::Text
        };
        // Quiet contexts -- the interactive shell AND the OTP-tool launchers
        // (`escript`/`erlc`/`elixir`/`iex`/`mix`) -- default to `warn`, not the
        // config level (`info`/`notice`). In these contexts the daemon's
        // operator notes are routed through `tracing::info!` (`daemon_note!`
        // demotion via `notes_quiet()`); leaving the default at `info` would
        // emit them, and the launcher fmt layer writes to the process stdout
        // the program owns. OTP's `erl`/`elixir` print none of those lines.
        // `notes_quiet()` is the exact predicate (`SHELL_MODE` set above |
        // `QUIET_LAUNCHER` set by the OTP-tool launcher); keying only on
        // `args.shell` missed every launcher. `DREAM_LOG=info` still recovers
        // the stream (`build_filter` checks the env before this default).
        let default_directive = if notes_quiet() {
            "warn"
        } else {
            &config.logging.level
        };
        // The file target + rotation come from the resolved `[logging]` config
        // (DREAM_LOG_FILE env > dream.toml [logging] file > stderr). Passing it
        // explicitly lets the file rung work, not just the env var.
        dreamvm_logging::init_with_target(
            format,
            default_directive,
            crate::logging_file_target(&config.logging),
        );
    }

    // 2c. Install the panic hook: capture a crashdump on a Rust-level panic
    //     before the default panic handler aborts the process. The hook runs on
    //     the panicking thread with no async context; capture uses a synchronous,
    //     deadline-bounded request/reply path.
    //
    //     Scheduler-owned state is collected through the cooperative crashdump
    //     handle. The faulting scheduler is skipped because it cannot reach a
    //     safe slot boundary; healthy siblings can still contribute. Shared
    //     registries use non-blocking lock attempts and unavailable data stays
    //     absent.
    //
    //     The hook clones the crashdump path out of the config before installing
    //     so the closure is 'static (no borrow of `config`).
    let panic_dump_path = config.crashdump.path.clone();
    let panic_dump_seconds = config.crashdump.dump_seconds;
    let panic_dump_format = config.crashdump.format;
    let panic_capture = Arc::new(PanicCapture::default());
    let hook_capture = Arc::clone(&panic_capture);
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
            .unwrap_or("<non-string panic payload>");
        // P6 gate: a panic about to be caught + isolated by a synchronous native
        // dispatch catch_unwind (a `#[bif]` body or `RustProcessHost::drive`, which
        // hold a `dreamvm_resources::CaughtDispatch` guard) must NOT overwrite the
        // crash dump, reset the tty, or spam stderr with a PANIC banner meant for a
        // genuine VM crash. `daemon_crash_reason` returns `None` for such a panic
        // (and appends a P5 force-captured backtrace on the real-crash path). The
        // hook runs on the panicking thread before the stack unwinds, so the guard
        // reads live here. See docs/stewardship/resilience.md P6.
        let Some(reason) = daemon_crash_reason(payload) else {
            return;
        };
        // Restore the terminal to cooked mode first (our `sys_tty_reset`): a
        // panic unwinds/aborts past `ShellState`'s Drop, so without this the
        // PANIC message and the operator's shell are stranded in raw mode.
        dreamvm_bif_erlang::prim_tty::force_restore_tty();
        // Restore the default panic output so the operator still sees the message.
        let location = info.location().map(|l| format!("{l}")).unwrap_or_default();
        eprintln!("dreamvm daemon: PANIC at {location}: {reason}");

        // Write a best-effort VM-wide crashdump. The node handle is not retained
        // by the panic hook, so distribution state remains absent.
        write_crashdump_now(
            &reason,
            hook_capture.crashdump.get(),
            None, // node not safely accessible from panic hook
            hook_capture.logging_backend.get().map(Arc::as_ref),
            panic_dump_path.as_deref(),
            panic_dump_seconds,
            panic_dump_format,
        );
    }));

    // 2d. OOM hook: install an allocator error handler so OOM produces a
    //     crashdump and an emergency log line instead of a silent abort().
    //
    //     OTP reference: `erts/emulator/beam/erl_alloc.c::erts_alloc_error`
    //     calls `erl_exit` with a formatted crash message. DREAM mirrors this.
    //
    //     Implementation gap: `std::alloc::set_alloc_error_hook` (std feature
    //     `alloc_error_hook`, tracking issue #51245) is still UNSTABLE as of
    //     Rust 1.92. The hook signature requires a bare `fn(Layout)` (no
    //     closure captures), which would prevent capturing the crashdump path.
    //
    //     Workaround: we store the crashdump path in a process-global static
    //     (`OOM_CRASHDUMP_PATH`) and register a non-capturing `fn` hook. A
    //     `feature` gate on the unstable API keeps the binary compilable on
    //     stable toolchains; without the feature the hook is a no-op (abort()
    //     fires as before) and the scope-doc gap is recorded below.
    //
    //     Scope-doc note: until `alloc_error_hook` stabilises, OOM on stable
    //     Rust kills the process with the default "memory allocation of N bytes
    //     failed" abort message and no crashdump. The feature flag
    //     `oom-hook` (see Cargo.toml) enables the hook on nightly builds or
    //     once the feature stabilises. Reference:
    //     https://github.com/rust-lang/rust/issues/51245
    install_oom_hook(
        config.crashdump.path.as_deref(),
        config.crashdump.dump_seconds,
        config.crashdump.format,
    );

    // 3. Banner.
    print_banner(&config);

    // 3b. Announce the release layout (if one was discovered) after the banner
    //     so operators always see which release root is in use, including during
    //     `--check` dry-runs. This also ensures the announcement is visible in
    //     integration tests that use --check.
    if let Some(layout) = &release_layout {
        daemon_note!(
            "dreamvm daemon: release layout: root={} vsn={}",
            layout.release_root.display(),
            layout.release_vsn
        );
        if args.vm_args.is_none() {
            daemon_note!(
                "dreamvm daemon: vm.args (release default): {}",
                layout.vm_args.display()
            );
        }
        if args.sys_config.is_empty() {
            daemon_note!(
                "dreamvm daemon: sys.config (release default): {}",
                layout.sys_config.display()
            );
        }
    }

    // 4. --check: validate-and-exit (no socket bound). The G1 health hook.
    //
    //    The health gate must validate the SAME config the launch path reads,
    //    not a subset of it. The launch path (`run_node`) reads and parses the
    //    `--boot-app` / `--sys-config` (+ vm.args `-config`) files via
    //    `collect_daemon_env_tuples`; a malformed sys.config there fails the
    //    daemon at boot. So `--check` parses them too -- otherwise the gate
    //    would pass on a config the daemon cannot actually launch with.
    if args.check {
        println!("dreamvm daemon: config OK (--check), not starting");
        return Ok(EXIT_SUCCESS);
    }

    // 5. Boot the VM substrate + seed the env table, then run the node lifecycle
    //    on a tokio runtime until a shutdown signal arrives.
    //
    // `+A N` sets the tokio multi-thread worker count. The flag must be parsed
    // here before the runtime is built because tokio's `worker_threads` must
    // be supplied to the builder. OTP first reads ERL_THREAD_POOL_SIZE, then
    // lets an explicit +A override it, and defaults to one async thread.
    // The full VmFlags application happens after the scheduler is live.
    // Effective vm.args for pre-runtime flag extraction (same precedence rule
    // as the runtime path: CLI --vm-args wins; fall back to release layout).
    let async_threads = resolved_async_threads(&args, pre_effective_vm_args)?;
    let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
    rt_builder.enable_all();
    // This is the actual pool later observed by system_info(thread_pool_size).
    // Leaving Tokio's CPU-count default in place would report a different
    // value from OTP for an otherwise ordinary unconfigured VM.
    rt_builder.worker_threads(async_threads);
    tracing::info!(worker_threads = async_threads, "VM async worker count set");
    // The dirty/offload trap pool (v0.8 F2). DREAM used to leave this to tokio's
    // implicit default, which meant `dreamvm:blocking_pool_info/0` could only
    // answer `pool_size => unknown`: tokio exposes the pool's momentary
    // POPULATION through `RuntimeMetrics`, never its ceiling, and reporting a
    // population as a size is the plausible lie `08-observability.md` forbids
    // (it reads low on an idle node and climbs under load). Setting the ceiling
    // deliberately makes the answer real. `run_node` builds this VM's accounting
    // from the same binding, so the reported cap cannot drift from the runtime.
    rt_builder.max_blocking_threads(BLOCKING_POOL_SIZE);

    let runtime = rt_builder
        .build()
        .map_err(|e| DaemonError::load(format!("failed to build tokio runtime: {e}")))?;

    run_node_on_scheduler_thread(
        runtime,
        args,
        launch_state,
        config,
        release_layout,
        panic_capture,
        RuntimeComposition {
            bundle,
            native_text_plan_input,
        },
        resources,
    )
}

/// Runtime payload and generated identity input carried to one VM assembly.
struct RuntimeComposition {
    bundle: dreamvm_code_server::RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
}

// Capture the original daemon System scope for spawn, poll and cancellation.
fn spawn_daemon_future<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let context = dreamvm_alloc::capture_context()
        .map(|context| context.with_category(dreamvm_alloc::AllocationCategory::Other));
    let future = crate::accounted_future::AccountedFuture::new(future, context.clone());
    match context {
        Some(context) => context.with_scope(|| tokio::spawn(future)),
        None => tokio::spawn(future),
    }
}

/// Own one node's scheduler lifecycle on a single, adequately-sized OS thread.
///
/// Boot actions drive the scheduler synchronously. The steady-state loop must
/// therefore remain on this same thread: a native fiber pins its coroutine to
/// the OS thread of its first poll, and moving the scheduler after boot would
/// move an already-started coroutine. Tokio's worker threads remain available
/// for I/O and shutdown coordination while this thread drives BEAM reductions.
#[allow(clippy::too_many_arguments)]
fn run_node_on_scheduler_thread(
    runtime: tokio::runtime::Runtime,
    args: DaemonArgs,
    launch_state: DaemonLaunchState,
    config: VmConfig,
    release_layout: Option<crate::release_layout::ReleaseLayout>,
    panic_capture: Arc<PanicCapture>,
    composition: RuntimeComposition,
    resources: VmResourceSnapshot,
) -> Result<u8, DaemonError> {
    let run_thread = std::thread::Builder::new()
        .name("dreamvm-scheduler".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            // The primary scheduler keeps explicit thread caches for the
            // origins it allocates in.
            dreamvm_alloc::use_thread_caches();
            let accounting = resources
                .memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Other);
            let result = runtime.block_on(async {
                let future = run_node(
                    args,
                    launch_state,
                    config,
                    release_layout,
                    panic_capture,
                    composition,
                    resources,
                );
                crate::accounted_future::AccountedFuture::new(future, Some(accounting.clone()))
                    .await
            });

            // Fatal-boot teardown. A boot-apply failure (e.g. `dreamvm elixir`
            // with no Elixir install -> `elixir:start_cli/0` undef) can leave
            // detached receive timers sleeping. Dropping the runtime advances
            // its shutting-down time driver and can make those timer tasks
            // panic. The process is about to exit, so skip Runtime::drop on this
            // path; the OS reclaims its workers with the process.
            if result.is_err() {
                std::mem::forget(runtime);
            } else {
                let _accounting = accounting.enter();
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

/// Boot the scheduler + node and run the lifecycle until a shutdown signal.
async fn run_node(
    args: DaemonArgs,
    mut launch_state: DaemonLaunchState,
    config: VmConfig,
    release_layout: Option<crate::release_layout::ReleaseLayout>,
    panic_capture: Arc<PanicCapture>,
    composition: RuntimeComposition,
    resources: VmResourceSnapshot,
) -> Result<u8, DaemonError> {
    let RuntimeComposition {
        bundle,
        native_text_plan_input,
    } = composition;
    let VmResourceSnapshot {
        atom_table,
        memory_limit,
        memory_accounting,
    } = resources;
    // Effective vm.args path: CLI `--vm-args` wins; fall back to the
    // release-discovered vm.args (when a layout was found). This is the same
    // precedence rule used in `resolve_config`; computing it once here keeps
    // all runtime functions (code-path, init-args, vm-flags) in lockstep.
    //
    // Atom selection already consumed this effective path before entering
    // `run_node`; keep the same path for the remaining runtime flags.
    let effective_vm_args: Option<&Path> = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.as_ref().map(|l| l.vm_args.as_path()));

    // Refuse a name whose host part the selected domain cannot run under,
    // before anything is built for it. OTP's `net_kernel:create_hostpart/2`
    // answers `{error, short}` for a dotted host under `shortnames`, which
    // takes `net_sup` down with `{'EXIT', nodistribution}` and, under
    // `clean_halt => true`, exits the whole VM with status 1 having run no user
    // code. DREAM used to boot such a node instead, and the node it booted was
    // self-contradictory: `dreamvm erl -sname n@127.0.0.1` reported
    // `node() = 'n@127.0.0.1'` with `net_kernel:longnames() = false`, which is
    // precisely the pair the name-domain derivation exists to prevent -- and
    // `peer:name_arg/3` reads `longnames()` to decide the flag it gives a child.
    // Reproducing a configuration OTP rejects has to include the rejection.
    if let Some(name) = config.node.as_deref()
        && dreamvm_config::node_name_contradicts_domain(name, config.node_name_mode)
    {
        return Err(DaemonError::exception(format!(
            "Can't set short node name!\nPlease check your configuration\n\
             (the host part of {name} contains a dot, which only the long name \
             domain accepts; use -name instead of -sname)"
        )));
    }

    // Qualify a bare node name before constructing the distribution
    // coordinator. The scheduler begins node-neutral; DreamNode atomically
    // activates this VM's identity domain after the listener and registered
    // creation are ready. `erlang:node/0` then observes that complete snapshot.
    //
    // OTP semantics (net_kernel.erl::create_name/3):
    //   - bare `-sname foo`    -> `foo@<shorthostname>`
    //   - bare `-name foo`     -> `foo@<fqdn>`
    //   - `foo@host` form      -> used as-is
    //   - no name flag         -> nonode@nohost (config.node stays None)
    //
    // The B-DIST block below (around `local_hostname_for_node`) remains for
    // the distribution bring-up path, but after this point `config.node` is
    // already fully qualified, so it becomes a no-op for the common case.
    let config = if let Some(ref name) = config.node
        && !name.contains('@')
    {
        // The long arm is not a formality. `create_hostpart/2` requires BOTH
        // `inet_db:gethostname()` and `inet_db:res_option(domain)` to be
        // non-empty and never falls back to the bare hostname, so a box whose
        // `/etc/resolv.conf` carries `search` but no `domain` gets no long node
        // name at all: `erl -name n` exits 1 having run no user code. DREAM
        // qualified from the kernel hostname alone, allowing a short host part
        // such as `n@test-host` under the long domain.
        let host = match host_part_for_bare_name(config.node_name_mode) {
            Ok(host) => host,
            Err(refusal) => {
                let word = refusal.otp_name_domain_word();
                return Err(DaemonError::exception(format!(
                    "Can't set {word} node name!\nPlease check your configuration\n\
                     (no resolver domain for {name}; a long node name needs one, and \
                     this host's resolver has none. A `search` line does not supply it \
                     -- `create_hostpart/2` reads `domain` alone. Set `domain` in \
                     resolv.conf, give the host an FQDN, or pass an explicit \
                     {name}@host.)"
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

    // The scheduler is the VM substrate: it owns ProcessState and ResidentStore the node
    // routes incoming dist traffic into and the ac_tab the seeders write.
    //
    // Locally minted identities retain their VM provenance and follow the
    // identity domain's current wire snapshot. They do not need to be stamped
    // with a guessed node name before distribution owns a real creation.
    //
    // `+t N` (atom table size): parsed pre-boot so the AtomTable constructor
    // receives the requested cap. OTP's `erl_init.c::process_runtime_flags`
    // sets `atom_table_size` before `erts_atom_table_init` is called; DREAM
    // mirrors this by extracting `+t` before constructing the scheduler.
    //
    // Daemon canonical table: the scheduler takes ownership and wraps it in Arc
    // internally. All subsystems receive a clone
    // of that Arc via `scheduler.arc_atom_table()` -- they share this one table.
    tracing::info!(
        atom_table_size = atom_table.capacity(),
        "+t: atom table cap set"
    );
    let environment = build_beam_environment(args.beam_env, &args.beam_env_set)?;
    // Both environment modes expose this executable's compatibility commands.
    // Empty mode uses a private directory containing only those commands;
    // inherited mode may reuse a complete adjacent DREAM link directory. A
    // missing HOME gets a separate private directory in either mode. Keep the
    // optional TempDir guard in this async frame until the VM stops.
    let _self_tool_commands =
        expose_self_tool_commands(&environment, args.beam_env).map_err(DaemonError::load)?;
    let bif_table = crate::build_bif_table();
    let native_code_service = native_text_plan_input.as_ref().and_then(|input| {
        let bif_abi = bif_table.abi_fingerprint().ok()?;
        let plan = input
            .finalize(
                std::collections::BTreeSet::new(),
                dreamvm_native_code::helper_abi_fingerprint(),
                dreamvm_native_code::Fingerprint::new(*bif_abi.as_bytes()),
            )
            .ok()?;
        Some(dreamvm_jit_cranelift::runtime_native_code_service_factory().build(plan))
    });
    let clock = prepare_vm_clock(&args, effective_vm_args)?;
    let mut scheduler = Scheduler::with_environment_clock_native_code_service_and_accounting(
        atom_table,
        bif_table,
        environment,
        native_code_service,
        clock,
        memory_accounting,
    );
    scheduler.configure_blocking_pool_size(Some(BLOCKING_POOL_SIZE));
    scheduler
        .vm_registries()
        .set_dirty_io_schedulers(config.dirty_io_schedulers.max(1));
    if let Some(threshold) = dreamvm_logging::Threshold::from_atom_name(&config.logging.level) {
        scheduler
            .logging_backend()
            .configure(config.logging.ring_capacity, threshold);
    }
    panic_capture
        .logging_backend
        .set(scheduler.logging_backend())
        .unwrap_or_else(|_| panic!("panic hook logging backend installed twice"));
    panic_capture
        .crashdump
        .set(scheduler.crashdump_handle())
        .unwrap_or_else(|_| panic!("panic hook crashdump handle installed twice"));

    // ADR 0033: `run_node_on_scheduler_thread` constructed this scheduler on
    // its final OS thread. Boot actions, the serve loop, and drop all happen on
    // this thread, so a fiber may be polled immediately during boot and retain
    // the same thread pin for its entire lifetime.

    // Collect application-environment tuples from parsed config (B2 consumer
    // path): `.app` env first (rung 1), then `sys.config` (rung 2) overriding
    // it. No ETS writes happen here -- the tuples are passed to `run_start_apps`
    // which emits them as `BootInstruction::Apply(ets:insert(ac_tab, Object))`
    // directives placed AFTER the `kernelProcess(application_controller, ...)`
    // instruction. This avoids the `badarg` that pre-creating `ac_tab` would
    // cause when the real OTP `application_controller:init/2` calls
    // `ets:new(ac_tab, ...)` (OTP `application_controller.erl:544`).
    // The release-discovered sys.config (if any) is included as the lowest-
    // precedence source; explicit `--sys-config` flags override it.
    let mut env_tuples = match launch_state.prepared_env.take() {
        Some(env) => env,
        None => collect_daemon_env_tuples(
            &args,
            release_layout.as_ref(),
            launch_state.loaded_sys_config.as_deref(),
        )?,
    };
    // The resolved DREAM level overrides the compatibility fallback from
    // sys.config and becomes the value returned by application:get_env/2.
    // Keeping this final in the ordered tuple list preserves the environment's
    // existing last-wins contract.
    env_tuples.push((
        "kernel".to_owned(),
        erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(b"logger_level").expect("static atom")),
        erly_etf::Term::Atom(
            erly_symbols::Atom::from_utf8(config.logging.level.as_bytes())
                .expect("validated log level is a static-sized atom"),
        ),
    ));

    // D1b: assemble the runtime code search path from the BEAM-faithful
    // precedence (`-pa` > `-pz` > `ERL_LIBS` > `dream.toml [code] paths`) and
    // install it on the scheduler so a cross-module call into an unloaded
    // module resolves its `.beam` on disk (the auto-load hook). Without this
    // the daemon could not load a second module on demand -- Phoenix loads
    // hundreds of modules lazily on first call.
    configure_code_path(
        &mut scheduler,
        &args,
        &config,
        effective_vm_args,
        &bundle,
        &env_tuples,
    )?;

    // GAP-13: seed the `erl_prim_loader` loader config unconditionally, before
    // any boot/start path runs. In C BEAM the emulator starts `erl_prim_loader`
    // (efile mode) *before* `init`, so `erl_prim_loader:get_loader_config/0`
    // (`persistent_term:get(erl_prim_loader)`) always answers regardless of
    // whether a `.boot` script runs. DREAM does its own module loading and never
    // starts `erl_prim_loader`; without this seed, the lazy-load flow (no
    // `--boot`) leaves the persistent_term unset. A RELATIVE `-pa`/`-pz` then
    // wedges code_server boot: `code_server:absname/1` -> `erl_prim_loader:get_cwd/0`
    // -> `get_loader_config/0` raises `badarg` (an ABSOLUTE `-pa` skips the
    // `absname` resolution, which is why it worked). Seeding here -- not only in
    // `run_boot_script` -- closes the relative-path gap for every boot mode.
    // OTP reference: `erts/preloaded/src/erl_prim_loader.erl`
    // (`start_efile/1` -> `set_loader_config({efile, undefined})`,
    // `get_loader_config/0` = `persistent_term:get(?MODULE)`).
    dreamvm_sched::ensure_prim_loader_config(&scheduler)
        .map_err(|source| DaemonError::load(source.to_string()))?;

    // Plumb the parsed command-line flags into the scheduler so the
    // `init:get_argument/1` intercept in dreamvm-interp can answer real
    // operator-supplied flags (`progname`, `boot`, `cookie`, feature flags,
    // etc.) instead of OTP's "flag not set" `error` for everything. The
    // same `--vm-args` file + inline forward-compat tokens that feed the
    // code-path assembly drive this; reusing the same source keeps the
    // two surfaces in lockstep.
    // Native distribution normally follows an explicit node name. OTP 23+
    // also starts it for an otherwise unnamed interactive `erl -remsh`: that
    // client asks the target to assign a hidden dynamic name. Pre-scan for that
    // candidate so configure_init_args can defer user_drv until DREAM's native
    // transport is ready; its shell-control checks remain authoritative.
    let may_use_dynamic_remsh =
        config.node.is_none() && has_erl_remsh_arg(&args, effective_vm_args)?;
    let may_own_native_dist = config.node.is_some() || may_use_dynamic_remsh;
    let (mut deferred_remsh, deferred_custom_user) = configure_init_args(
        &mut scheduler,
        &args,
        effective_vm_args,
        may_own_native_dist,
        config.node.as_ref().map(|_| config.node_name_mode),
        launch_state.loaded_sys_config.as_deref(),
    )?;
    // Install explicit launch configuration before auth or any boot callback.
    // Later sync_cookie promotion and runtime writes must never be reset by a
    // postboot replay of this seed.
    if let Some(cookie) = config.cookie.as_deref() {
        dreamvm_bif_erlang::lifecycle::seed_default_cookie(&scheduler.vm_registries(), cookie)
            .map_err(|error| DaemonError::load(error.to_string()))?;
    }
    seed_init_script_name(&mut scheduler, &args, &bundle)?;
    let dynamic_remsh =
        config.node.is_none() && matches!(deferred_remsh, Some(DeferredRemoteShell::Erlang(_)));
    if dynamic_remsh
        && let Some(DeferredRemoteShell::Erlang(target)) = deferred_remsh.as_mut()
        && !target.contains('@')
    {
        *target = format!(
            "{target}@{}",
            local_hostname_for_node(config.node_name_mode)
        );
    }
    let native_dist_owns = config.node.is_some() || dynamic_remsh;

    // Parse `+`-prefixed VM-capacity flags from the same vm.args / erl_flags
    // sources and apply them to the scheduler. Unrecognised flags are
    // warn-and-continue (operator typos must not bring down nodes).
    configure_vm_flags(&mut scheduler, &args, effective_vm_args)?;

    // Task #109: wire the boot mode from VmConfig into the scheduler so the
    // `ModuleNotLoaded` auto-load hook respects Embedded mode (no disk search).
    scheduler.set_boot_mode(config.boot.boot_mode);

    // Wire the optional mailbox hard cap. An absent setting leaves the VM
    // unbounded; a finite value arms the additional owner-boundary check.
    if let Some(cap) = config.scheduler.max_message_queue_len {
        scheduler
            .set_max_message_queue_len(cap)
            .map_err(|error| DaemonError::usage(error.to_string()))?;
        tracing::info!(
            max_message_queue_len = cap,
            "[resilience] mailbox hard cap armed; processes exceeding it are \
             terminated with {{message_queue_overflow, N}}"
        );
    }

    // Wire the optional pending-signal hard cap under the same unbounded default.
    if let Some(cap) = config.scheduler.max_signal_queue_len {
        scheduler
            .set_max_signal_queue_len(cap)
            .map_err(|error| DaemonError::usage(error.to_string()))?;
        tracing::info!(
            max_signal_queue_len = cap,
            "[resilience] signal-queue hard cap armed; processes exceeding it are \
             terminated with {{signal_queue_overflow, N}}"
        );
    }

    // Cgroup v2 memory-limit awareness for max_processes. Atom-table scaling
    // was selected before the immutable table was constructed; `+t` and `+P`
    // still win independently over their advisory defaults.
    apply_cgroup_advisory_defaults(&mut scheduler, &args, effective_vm_args, memory_limit)?;

    // File-configured limits flow through the same resolved fields as +P/+e.
    // Apply them after the cgroup advisory so an explicit dream.toml value is
    // never replaced by a host-derived default.
    apply_resolved_capacity_limits(&mut scheduler, &config)?;

    // Validate scheduler topologies early so invalid CLI configurations fail fast.
    let early_scheduler_counts = resolve_scheduler_counts_with_percentages(
        config.scheduler.scheduler_count,
        config.scheduler.scheduler_online_count,
        config.scheduler.scheduler_percentages,
    )?;
    let _ = resolve_dirty_cpu_scheduler_counts(
        early_scheduler_counts.total,
        early_scheduler_counts.online,
        config.scheduler.dirty_cpu_schedulers,
        config.scheduler.dirty_cpu_schedulers_online,
        config.scheduler.dirty_cpu_percentages,
    )?;

    // Health probe (#77): spawn the probe listener task before the boot script
    // so /healthz returns 200 as soon as the listener is bound (independent of
    // application startup). /readyz stays 503 until `ready.set_ready()` is
    // called at the final branch handoff. For a distributed node that includes
    // binding distribution, sync_nodes, and deferred distributed applications.
    //
    // The task is fire-and-forget on the tokio runtime; it runs until the
    // runtime shuts down. A bind failure is logged and tolerated (the probe is
    // a management aid, not a correctness constraint).
    let health_ready = ReadyFlag::new();
    if config.health.enabled
        && let Some(bind_addr) = config.health.bind
    {
        let ready_clone = health_ready.clone();
        let listener_context = dreamvm_alloc::capture_context()
            .map(|context| context.with_category(dreamvm_alloc::AllocationCategory::Other));
        spawn_daemon_future(async move {
            if let Err(e) = serve_health_probe(bind_addr, ready_clone, listener_context).await {
                tracing::warn!(
                    bind = %bind_addr,
                    err = %e,
                    "health probe failed to bind; continuing without health endpoints"
                );
            }
        });
        daemon_note!("dreamvm daemon: health probe binding on {bind_addr}");
    }

    // Install signal handlers BEFORE the boot work below. A real Phoenix
    // boot can take 30+ seconds on a debug build; if SIGTERM hits during
    // that window before the handlers are wired up, the default disposition
    // terminates the process with exit code 143 (SIGTERM) and the operator
    // never sees the orderly shutdown banner. Installing the SIGUSR1 /
    // SIGUSR2 / SIGHUP handlers here also means operators can request a
    // crashdump (SIGUSR1) or rotate logs (SIGHUP) during a slow boot.
    install_signal_handlers(
        config.crashdump.path.clone(),
        config.crashdump.dump_seconds,
        config.crashdump.format,
        scheduler.logging_backend(),
        scheduler.crashdump_handle(),
    );

    // Boot-time SIGTERM watchdog: catch SIGTERM during the boot phase and
    // exit cleanly. The orderly-drain receiver is created at the final boot
    // handoff and passed into the serve loop. Before readiness, cancellation
    // deliberately abandons partial startup rather than attempting to drain a
    // scheduler and application tree that may still be under construction.
    //
    // The persistent orderly-drain streams are registered before this watcher
    // is aborted, so there is no signal-loss window at the handoff.
    let boot_sigterm_active = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let boot_sigterm_watch = {
        use tokio::signal::unix::{SignalKind, signal};
        let active = Arc::clone(&boot_sigterm_active);
        // Register the SIGTERM sigaction SYNCHRONOUSLY here -- not inside the
        // spawned task. `signal()` installs the kernel-level disposition the
        // moment it is called; deferring it into the task body means a
        // saturated runtime can delay the task's first poll long enough that
        // an early SIGTERM still hits the *default* disposition (exit 143)
        // instead of this clean exit(0) -- defeating the whole point of the
        // watchdog. Creating the stream here and only awaiting it in the task
        // closes that window to "execution reaches this line", which is before
        // the slow boot-script work below.
        let term = signal(SignalKind::terminate());
        spawn_daemon_future(async move {
            let mut term = match term {
                Ok(s) => s,
                Err(_) => return,
            };
            term.recv().await;
            // At the boot-to-serve handoff a persistent ShutdownSignals stream
            // is registered first, then this flag is cleared. A signal racing
            // that handoff is therefore owned by exactly one policy: immediate
            // boot exit before the store, orderly drain after it.
            if !active.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            daemon_enote!("dreamvm daemon: SIGTERM during boot -- exiting");
            // Restore cooked tty before the destructor-skipping exit, in case an
            // interactive shell booted into raw mode before this fired.
            dreamvm_bif_erlang::prim_tty::force_restore_tty();
            dreamvm_resources::process_exit::exit(0);
        })
    };

    // Arm the interactive-shell `.erlang`-ordering gate BEFORE the
    // boot brings up `user_drv`/`shell`. Once armed, a shell that reaches
    // `init:notify_when_started/1` during boot parks in
    // `init:wait_until_started/0` instead of racing ahead of erlangrc; the gate
    // is released post-erlangrc below. Only for the interactive default-boot
    // path that actually evaluates `.erlang` (`args.shell && args.eval_erlangrc`);
    // every other path leaves `notify_when_started/1` at its historical
    // unconditional `started` answer.
    if args.shell && launch_state.eval_erlangrc {
        scheduler
            .arm_interactive_init_started_gate()
            .map_err(|error| {
                DaemonError::load(format!("init boot gate admission failed: {error}"))
            })?;
    }

    // Install the VM's compiled native child factories before boot scripts or
    // application startup can evaluate a supervised dreamvm:spawn_native call.
    // This publishes only the selected factory capability and its runtime
    // handle. Child admission, argument custody and initialization remain on
    // the scheduler's original native-spawn path.
    dreamvm_host_runtime::install_compiled_native_child_factories(
        &scheduler,
        &tokio::runtime::Handle::current(),
    );

    // Master relays require transport before OTP boot. Ordinary named boot
    // retains the same configured node but publishes its listener only when
    // the registered net_sup child submits the original startup claim.
    let master_node = scheduler
        .init_args()
        .get("master")
        .and_then(|occurrences| match occurrences.as_slice() {
            [values] => match values.as_slice() {
                [node] => Some(node.clone()),
                _ => None,
            },
            _ => None,
        });
    let dynamic_target = match deferred_remsh.as_ref() {
        Some(DeferredRemoteShell::Erlang(target)) if dynamic_remsh => Some(target.clone()),
        _ => None,
    };
    let dynamic_host = dynamic_remsh.then(|| local_hostname_for_node(config.node_name_mode));

    let mut node_name = config.node.clone().or_else(|| {
        dynamic_host
            .as_ref()
            .map(|host| format!("undefined@{host}"))
    });

    let mut early_distribution = if let Some(master) = master_node.as_deref() {
        let node_name = config.node.as_deref().ok_or_else(|| {
            DaemonError::usage(format!(
                "erl -master {master} requires -name or -sname so the child can \
                 start distribution before the master file/user relays"
            ))
        })?;
        if config.dist.erl_dist_port.is_none() && config.dist.effective_epmd_module() != "erl_epmd"
        {
            return Err(DaemonError::usage(format!(
                "erl -master {master} with custom BEAM epmd_module {} is not \
                 supported: the module callback is unavailable before the OTP \
                 boot script starts file_server and user_sup; use erl_epmd or \
                 ERL_DIST_PORT",
                config.dist.effective_epmd_module()
            )));
        }
        tracing::info!(
            master,
            node = node_name,
            "starting configured native distribution before OTP master relays"
        );
        let master_name = NodeName::parse(master).map_err(|error| {
            DaemonError::usage(format!("invalid -master node {master:?}: {error}"))
        })?;
        let mut distribution =
            start_static_configured_distribution(&mut scheduler, &args, &config, node_name).await?;
        distribution
            .node_mut()
            .connect(&master_name)
            .await
            .map_err(|error| {
                DaemonError::load(format!(
                    "cannot connect -master child {node_name} to {master}: {error}"
                ))
            })?;
        // Publish the connected peer into the VM-local node pool before OTP's
        // first `rpc:call`. The ordinary serve loop does this in
        // `drive_scheduler_once`; master boot needs the same step before the
        // boot driver starts rather than after its first drain.
        serve_master_distribution_boot_step(&mut distribution, &mut scheduler).await;
        Some(BootDistribution::running(distribution))
    } else {
        {
            if let (Some(host), Some(target)) = (dynamic_host.as_deref(), dynamic_target.as_deref())
            {
                let (distribution, assigned_name) =
                    start_dynamic_remsh_distribution(&mut scheduler, &config, host, target).await?;
                node_name = Some(assigned_name);
                Some(BootDistribution::running(distribution))
            } else if let Some(name) = node_name.as_deref() {
                if config.dist.erl_dist_port.is_none()
                    && config.dist.effective_epmd_module() != "erl_epmd"
                {
                    return Err(DaemonError::usage(format!(
                        "selected pg startup with custom BEAM epmd_module {} is not \
                         supported by configured distribution; use erl_epmd or ERL_DIST_PORT",
                        config.dist.effective_epmd_module()
                    )));
                }
                let mut distribution =
                    prepare_static_configured_distribution(&mut scheduler, &args, &config, name)
                        .await?;
                // Lazy application startup can synchronize with peers before
                // reaching the serve loop. Its original query host is ready;
                // scripted launches wait for the original supervised child.
                if args.boot.is_none() && !args.shell {
                    distribution.publish(&mut scheduler).await?;
                }
                Some(distribution)
            } else {
                None
            }
        }
    };

    // `init` first, because every application master started below decides once
    // and for all what to relay its io_requests to and never revisits it. See
    // `register_init_relay`.
    register_init_relay(&mut scheduler, early_distribution.as_mut())?;

    // ADR 0012: the OTP path is canonical. Drive the `.boot`-script executor
    // when a boot file is configured; otherwise continue with lazy-load-only.
    let boot_script_ran = args.boot.is_some();
    let startup_flags_follow = startup_flags_follow(&args, effective_vm_args)?;
    run_boot_script(
        &mut scheduler,
        &args,
        &config,
        &env_tuples,
        &bundle,
        early_distribution.as_mut(),
        startup_flags_follow,
    )?;

    // Phase 6.0: auto-start apps via `application:ensure_all_started/1`.
    // The list is the union of `dream.toml [boot] start_apps` (file rung) and
    // `--start` CLI flags (CLI apps appended after file apps, deduplicated).
    // Independent of `--boot`: an operator can supply `--start dream_acceptance`
    // without a `.boot` file. When both are supplied, the `.boot` script ran
    // first (above), then the start_apps list runs here.
    //
    // `boot_script_ran` tells the impl whether a `.boot` script already started
    // the kernel processes (logger_server etc.): if no `.boot` was supplied,
    // the impl prepends a `KernelProcess(logger_server)` to bootstrap the
    // logger before `ensure_all_started(kernel)` can succeed -- the same preamble
    // that `crates/dreamvm/tests/phase5_phoenix_boot.rs` uses.
    // `env_tuples` carries the collected env (from `.app` files + sys.config)
    // as raw ETF data; `run_start_apps` emits one Apply(ets:insert) per tuple
    // after the kernelProcess(application_controller) directive.
    //
    // R5b: distributed apps (those named in `kernel:distributed`) are NOT
    // started here -- `run_start_apps` returns them so the daemon can start them
    // AFTER the `sync_nodes` barrier connects the mandatory peers (see the
    // deferred application pass below). On a non-distributed node this list is
    // always empty and boot is byte-identical to the pre-R5b path.
    if launch_state.elixir_cli_startup
        && effective_vm_args.is_none()
        && config.code_paths.is_empty()
    {
        boot::activate_elixir_cli_cohort(&mut scheduler, early_distribution.as_mut())?;
    }

    let deferred_distributed_apps = run_start_apps(
        &mut scheduler,
        &args,
        &config,
        boot_script_ran,
        &env_tuples,
        early_distribution.as_mut(),
        startup_flags_follow,
    )?;

    // A completed kernel startup has already evaluated user_sup's selector.
    // A custom boot script or an application without kernel dependencies need
    // not start it, so inspect the actual supervisor rather than launch knobs.
    // Only the explicitly suppressed peer startup remains ours afterward.
    let boot_owns_user = !native_host_name_is_free(&scheduler, "kernel_sup");

    // Custom scripts can omit kernel startup entirely. Only that absent
    // subtree needs the original bare query host after the script completes.
    if let Some(distribution) = early_distribution.as_mut() {
        let name = distribution.node().local_name().as_str().to_owned();
        install_native_net_kernel_host(&mut scheduler, &name, config.node_name_mode.is_long());
        distribution.publish(&mut scheduler).await?;
    }

    // `user_sup` has now started `user_drv` in the temporary no-shell mode
    // used to keep `-remsh` from trying to connect before DREAM's native
    // distribution loop exists. Remove the implementation-only flag after
    // boot so runtime code sees the arguments the operator supplied: `-remsh`,
    // not `-noshell`.
    if deferred_remsh.is_some() {
        clear_deferred_remsh_noshell(&mut scheduler);
    }

    // `user_sup` has run (or been skipped) by here, so the `-nouser` that kept
    // it away from `-user peer` has done its job. Drop it before any BEAM code
    // can observe a flag the operator never passed; the `peer:start/0` below
    // reads the `user` entry, which was never touched. The original deferral
    // receipt identifies our appended occurrence; an operator's own nouser
    // selector survives.
    if deferred_custom_user {
        clear_deferred_user_nouser(&mut scheduler);
    }

    // Install the kernel I/O names before any `-s`/`-run`/`-eval` dispatch.
    // `standard_error` always gets a host-backed io_server. `user` gets the
    // no-TTY server unless an interactive or custom user process already owns
    // it. Each registration is guarded, so this is safe after a boot script.
    register_kernel_io_processes(&mut scheduler, early_distribution.as_mut())?;

    // OTP erl-shim flags: `-s M F [Args...]`, `-run M F [Args...]`, `-eval Expr`.
    // These are executed in source order after boot, before the node enters its
    // idle/serve loop. `-noshell` is handled by its presence in `init_args`
    // (OTP code calls `init:get_argument(noshell)` to suppress the shell); the
    // daemon never starts an interactive shell so it is a semantic no-op here.
    //
    // The flags are already in InitArgs (they flow through configure_init_args
    // above) so `init:get_argument/1` answers correctly. This call dispatches
    // the side-effecting MFA entries that OTP's init.erl would execute via its
    // boot-instruction evaluator.
    //
    // At `+S N` on the non-distributed path, assemble the final N-thread
    // scheduler topology around the synchronous shim run. The same sibling
    // threads continue into the post-boot drive loop. At `N == 1` this remains
    // byte-identical to a bare `run_erl_shim_flags` call.
    //
    // DIST-STARTUP ORDERING: the synchronous shim runs here ONLY on the
    // NON-distributed path (`config.node.is_none()`). On the DISTRIBUTED path
    // the `-eval`/`-s`/`-run` MFAs are DEFERRED to one ordered runner alongside
    // the serve loop after distribution is brought up
    // (`spawn_erl_shim_flags_concurrent`, just before `run_until_signal`).
    //
    // Why: OTP brings `net_kernel` up from `-name`/`-sname` as part of
    // kernel-app start, BEFORE `init` runs any `-eval`/`-s`/`-run` MFA
    // (`erts/preloaded/src/init.erl::do_boot/3` runs the boot script -- which
    // starts the kernel app incl. net_kernel -- and only then `start_em/1` runs
    // the shim entries). DREAM brings native distribution up in the block far
    // below (qualify name -> `install_native_net_kernel_host` ->
    // `seed_node_alive(true)` -> bind the dist listener). Running the shim HERE,
    // before that block, makes an MFA observe `is_alive() = false`,
    // `whereis(net_kernel) = undefined`, and `net_kernel:connect_node/1 =
    // ignored` (the node is not alive and there is no serve loop to dial a
    // peer) -- diverging from OTP. Deferring the runner matches OTP:
    // by then net_kernel is registered, `is_alive()` is true, the listener is
    // bound, and `run_until_signal` services the parked connect on its next
    // iteration. (Mirrors the `-user` deferral landed for default-dist
    // `peer:start_link` boot-concurrency.)
    // .erlang startup file: OTP's default boot script evaluates
    // `{apply, {c, erlangrc, []}}` during `do_boot`, BEFORE `init:start_em/1`
    // runs the `-s`/`-eval`/`-run` MFAs. Mirror that ordering here -- dispatch
    // `c:erlangrc/0` NOW, before the erl-shim below, so a `-eval` MFA observes
    // any state `.erlang` set. Gated on `eval_erlangrc` (set only by the
    // `dreamvm erl` default-boot path -- see the field doc): the OTP-tool
    // launchers and explicit-`-boot` runs own their own erlangrc decision. The
    // distributed path runs this before the deferred concurrent shim too;
    // `.erlang` does not depend on distribution.
    if launch_state.eval_erlangrc {
        read_erlang_startup_file(&mut scheduler, early_distribution.as_mut());
        // The interactive REPL gates its first evaluated line on
        // erlangrc completion. OTP's `shell:server/1` parks in
        // `init:wait_until_started/0` until `init` reports `started` (which OTP
        // does only after the boot script's trailing `{apply,{c,erlangrc,[]}}`).
        // DREAM's `dispatch_init` mirrors that via the VM-owned gate armed above
        // for this path. Now that erlangrc has run, signal boot complete
        // and deliver `{init, started}` to any shell parked in
        // `wait_until_started/0`. Inert on the `-noshell` path (no shell parks;
        // the gate was never armed unless `args.shell`).
        if args.shell {
            scheduler
                .complete_interactive_init_started_gate()
                .map_err(|error| {
                    DaemonError::load(format!("init boot completion failed: {error}"))
                })?;
        }
    }

    // Distribution brought up on-demand by a `net_kernel:start/1,2` issued
    // from a synchronous boot-eval expression (`-eval`/`-s`/`-run`/escript). The
    // shim's drain hook populates this; it is then handed to the post-shim
    // idle/serve loop so a non-halting `-noshell` node keeps distribution alive
    // (matching OTP, where `net_kernel:start` brings the node up for good). Stays
    // `None` for the overwhelmingly common case (no boot-eval `net_kernel:start`),
    // keeping the loop below byte-identical.
    let mut on_demand_dist: Option<OnDemandDist> = None;
    let scheduler_counts = resolve_scheduler_counts_with_percentages(
        config.scheduler.scheduler_count,
        config.scheduler.scheduler_online_count,
        config.scheduler.scheduler_percentages,
    )?;
    let (dirty_cpu_total, dirty_cpu_online) = resolve_dirty_cpu_scheduler_counts(
        scheduler_counts.total,
        scheduler_counts.online,
        config.scheduler.dirty_cpu_schedulers,
        config.scheduler.dirty_cpu_schedulers_online,
        config.scheduler.dirty_cpu_percentages,
    )?;
    let (scheduler, shim_exit, shim_siblings) = if !native_dist_owns {
        scheduler.set_dirty_cpu_scheduler_counts(dirty_cpu_total, dirty_cpu_online);
        run_erl_shim_flags_scaled(
            scheduler,
            &args,
            effective_vm_args,
            scheduler_counts,
            &mut on_demand_dist,
        )?
    } else {
        // Distributed path: defer. No siblings here (the shim is single-threaded
        // on this path -- served by `run_until_signal` at N=1), and no synchronous
        // halt to surface (a halt/init:stop in a deferred MFA exits via the serve
        // loop's HaltRequested branch).
        (scheduler, None, ShimSiblings::none())
    };
    let mut scheduler = scheduler;
    if let Some(exit_code) = shim_exit {
        scheduler.vm_registries().net_kernel_start_queue.close();
        // erlang:halt / init:stop was called during -eval/-s/-run dispatch.
        // Exit immediately without entering the idle/serve loop. This is the
        // normal exit path for `erl -noshell -eval 'halt().'` and
        // `erl -noshell -s init stop`. (Any K-A siblings were already torn down
        // inside `run_erl_shim_flags_scaled` on the halt path.)
        //
        // Cancel the boot-watchdog task (it would otherwise keep the tokio
        // runtime alive until its timeout fires). The abort is best-effort;
        // if the task already exited we get a JoinError on poll which is fine.
        if let Some(distribution) = on_demand_dist.take() {
            // `run_node` itself runs on the multi-thread Tokio runtime, while
            // the synchronous distribution owner uses `Handle::block_on` to
            // drive its bounded teardown. Yield this worker thread to Tokio
            // before entering that owner so an ordinary
            // `net_kernel:start(...), halt().` cannot nest `block_on`.
            tokio::task::block_in_place(|| {
                finish_on_demand_dist(
                    distribution,
                    &mut scheduler,
                    &tokio::runtime::Handle::current(),
                );
            });
        }
        #[cfg(feature = "test-observability")]
        {
            let code_service_observation = scheduler.code_service_observation();
            let mut observations = vec![stopped_runtime_observation(&scheduler)];
            shim_siblings.shutdown(&mut observations);
            if let Some(code_service) =
                crate::runtime_observation::take_complete_stopped_code_service_observation(
                    scheduler_counts.total,
                    &observations,
                    code_service_observation,
                )
            {
                crate::runtime_observation::write_if_requested(
                    scheduler_counts.total,
                    &observations,
                    code_service,
                );
            }
        }
        #[cfg(not(feature = "test-observability"))]
        shim_siblings.shutdown(&mut Vec::new());
        boot_sigterm_watch.abort();
        return Ok(exit_code);
    }

    // A bare launch has no user_sup to apply the selected user module.
    // The explicitly deferred peer also needs its original apply here (or
    // concurrently below) so the serve loop can drive its startup exchange.
    // A booted kernel owns every other custom-user startup itself.
    if !native_dist_owns
        && (!boot_owns_user || deferred_custom_user)
        && let Some(user_mod) = custom_user_mod(&scheduler)
    {
        start_custom_user_process(&mut scheduler, &user_mod)?;
    }

    // Chain A: ensure a live `file_server_2` exists. When OTP's `kernel` booted
    // (a `.boot` script or `ensure_all_started(kernel)`), `kernel_sup`'s
    // `{file_server, start_link, []}` child already registered `file_server_2`
    // and is the front door -- installing the native host under the same name
    // would double-register and destabilise a working boot. So we install the
    // native `SupervisedFileHost` ONLY on the bare-VM path, where nothing
    // registered the name. See `install_native_file_server_2`.
    install_native_file_server_2(&mut scheduler);

    // K-C C-2: install the group-leader io device as an ADDITIVE, non-rerouting
    // presence. It registers `group_leader` discovery-only (no process's GL field
    // changes) and renders to a discard sink, so the daemon's existing
    // `user`/logger output path is untouched. See `install_io_host`.
    install_native_io_host(&mut scheduler);

    // K-C C-4 (a): install the code_server query host as an ADDITIVE, registered
    // presence. It serves `get_object_code` / `all_loaded` over the gen_call /
    // `{code_call, ...}` protocol from a point-in-time module snapshot. Dynamic
    // loading stays on the existing BIF-side CodeServer (ADR 0010); this host is
    // the gen_server query front door for the OTP `code_server` protocol. See
    // `install_native_code_host`.
    install_native_code_host(&mut scheduler);

    // (The native child-spawn seam is installed much earlier -- before
    // `run_boot_script` / `run_start_apps` -- because supervised native children
    // are started by those calls. See the install site for why the ordering is
    // load-bearing.)

    // K-C C-4 (b): install the global_name_server local-registry host as an
    // ADDITIVE presence. The query hatch is wired (the global host's liveness
    // gate reads the rooted ProcessServices name registry). See
    // `install_native_global_host`.
    install_native_global_host(&mut scheduler);

    // The linked Rust inventory is complete before main, but its targets are not
    // meaningful until OTP boot has loaded the configured applications and code.
    // Validate here, after boot/start_apps and before advertising readiness.
    // Targets in modules/apps that load lazily remain deferred; a loaded module
    // missing an imported export is a configuration error and stops boot.
    validate_native_boot_registrations(&mut scheduler)?;

    // Tokio/epoll cannot register `/dev/null` (EPERM), so prim_tty's ordinary
    // readiness watcher never reaches read_nif to report its immediate EOF.
    // This is the stdin shape used by non-TTY subprocess launchers. Seed the
    // same per-VM EOF latch after boot has released the shell, preserving the
    // banner/prompt ordering while letting the first scheduler slot take the
    // normal halt path. Pipes and terminals stay owned by prim_tty.
    if args.shell && stdin_is_dev_null() {
        scheduler
            .vm_registries()
            .console_input_eof
            .store(true, std::sync::atomic::Ordering::Release);
    }

    // A node without a name is a non-distributed node: skip dist setup but
    // still drive the scheduler so any BEAM workload that does not require
    // distribution (a single-node Phoenix endpoint, a CLI script, a Phase 6.3
    // bisection harness that wants to rule out dist as a confounder) keeps
    // making progress. With a name, bring up distribution.
    //
    // Historical note: the original path here was a bare
    // a bare signal wait, which froze the scheduler instantly --
    // no `run_one` calls ran, so any spawned process (e.g. a Bandit
    // acceptor) sat parked indefinitely. The acceptance harness worked
    // around this by always supplying a node name in the single-daemon
    // variant, which forced the dist-driving `run_until_signal` loop to
    // also drive the scheduler. That coupling hid the daemon-vs-probe
    // substrate gap behind a "dist is always on" confound; the dist-less
    // drive loop lets a Phase 6.3 single-daemon test isolate dist as a
    // variable.
    let Some(node_name) = node_name else {
        // RELEASE_DISTRIBUTION=none is the canonical reason for forced
        // non-distributed mode from a mix/Elixir release script; log it
        // explicitly so the operator can distinguish "forgot to set DREAM_NODE"
        // from "intentionally non-distributed."
        if std::env::var("RELEASE_DISTRIBUTION").as_deref() == Ok("none") {
            daemon_enote!("note: RELEASE_DISTRIBUTION=none -- running non-distributed");
        } else {
            daemon_enote!("note: no node name configured; running non-distributed");
        }
        // R5b: a non-distributed node has no `sync_nodes` barrier, so there is
        // nothing to wait for -- start any deferred distributed apps now (the
        // configured peer list cannot match the `nonode@nohost` sentinel, so
        // dist_ac leaves them loaded-not-running, matching C BEAM on a node
        // started without `-name`/`-sname`).
        run_deferred_distributed_apps(&mut scheduler, &deferred_distributed_apps, None)?;
        // Boot is now complete on the non-distributed path. Hand SIGTERM from
        // the boot watchdog to the orderly-shutdown loop before advertising
        // readiness, then publish both readiness mechanisms together.
        let shutdown_signals = ShutdownSignals::new();
        boot_sigterm_active.store(false, std::sync::atomic::Ordering::Release);
        boot_sigterm_watch.abort();
        health_ready.set_ready();
        sd_notify_ready();
        // Multi-scheduler R6 + K-A chunk 6: the BEAM-scheduler count is `+S`
        // (config `scheduler_count`); when unset it DEFAULTS to the logical-core
        // count, matching C BEAM (`resolve_scheduler_count`). At N>1 the
        // non-distributed daemon spawns N scheduler threads over the shared
        // Arc<Environment>; the distributed path stays N=1. See ADR 0014 /
        // multi-scheduler-runtime.md (R6 / K-A).
        // `shim_siblings` carries the already-running sibling threads assembled
        // around `-eval`, `-run`, or `-s`. The drive loop reuses the exact
        // topology and winds it down at shutdown.
        let exit_code = drive_scheduler_until_signal(
            scheduler,
            scheduler_counts,
            args.shutdown_time,
            shim_siblings,
            on_demand_dist,
            shutdown_signals,
        )
        .await;
        daemon_note!("dreamvm daemon: shutdown complete");
        return Ok(exit_code);
    };

    let _ = node_name;

    // K-A: the distributed path stays N=1 (the shim was run single-threaded, so
    // `shim_siblings` is inert here). Wind it down explicitly so the binding is
    // consumed on this path too -- a no-op for the empty handle.
    shim_siblings.shutdown(&mut Vec::new());

    // B-DIST: qualify a bare node name (`-sname x` / a short `--name x`) into the
    // `name@host` form the native `DreamNode` requires. OTP's `net_kernel`
    // qualifies a short `-sname` name with the local short hostname and a long
    // `-name` name with the FQDN (`lib/kernel/src/net_kernel.erl::create_name/3`
    // via `inet:gethostname/0`). The daemon's `--name dnode@host` path is already
    // fully qualified, so this is a no-op there; only the erl-mode `-sname`/short
    // path needs it. A name that already contains `@` is left untouched.

    let mut distribution = early_distribution
        .take()
        .expect("selected named startup retains its configured distribution");

    // C9: the seed nodes the daemon dials on boot + reconnects to on drop.
    let seeds = config
        .cluster
        .seed_nodes
        .iter()
        .map(|name| {
            NodeName::parse(name)
                .map_err(|e| DaemonError::usage(format!("invalid cluster seed node {name:?}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !seeds.is_empty() {
        daemon_note!("dreamvm daemon: cluster seeds {seeds:?} (dial-on-boot + periodic reconnect)");
    }

    // R5b: post-barrier distributed-application placement.
    //
    // Original kernel startup has connected the mandatory peers, so
    // `nodes()` now reflects the agreed cluster membership. Start the deferred
    // distributed apps NOW: dist_ac (already running, controlling each app via
    // `control_application` at boot) sees the start request, runs
    // `find_start_node` over the real `nodes()` set, and replies `start_it` on
    // exactly the first reachable node in the configured `[Nodes]` list (the
    // primary) and `not_started` everywhere else (loaded-not-running standbys).
    //
    // This mirrors OTP's ordering: the boot-script app-start list reaches a
    // distributed app only after `kernel_config:sync_nodes/0` (the barrier) and
    // `dist_ac:sync_dacs/1` (DAC agreement) have run, so every node decides
    // placement over the same membership. DREAM's simplified dist_ac drops
    // `sync_dacs` but keeps the load-bearing constraint: the app starts strictly
    // after the barrier. OTP refs: `kernel_config.erl::sync_nodes/0`,
    // `dist_ac.erl:203` (`sync_dacs`), `dist_ac.erl:1067` (`find_start_node`),
    // `application_controller.erl:84-122` (the `ac_start_application_*` protocol).
    //
    // The node must be driven (scheduler slots run) while the placement
    // handshake completes; `run_deferred_distributed_apps` pumps the BootExecutor
    // synchronously the same way `run_start_apps` does.
    //
    // Peer controller publication makes the agreed membership immediately
    // available through the canonical directory before placement is decided.
    run_deferred_distributed_apps(
        &mut scheduler,
        &deferred_distributed_apps,
        Some(&mut distribution),
    )?;
    let mut distribution = distribution.into_runtime();

    // The native transport is already bound. Run only the remaining bare or
    // explicitly deferred startup concurrently with its original serve loop,
    // which carries the peer's startup call and reply.
    if !matches!(deferred_remsh.as_ref(), Some(DeferredRemoteShell::Iex(_)))
        && (!boot_owns_user || deferred_custom_user)
        && let Some(user_mod) = custom_user_mod(&scheduler)
    {
        spawn_custom_user_process_concurrent(&mut scheduler, &user_mod)?;
    }

    // DREAM's native distribution transport is serviced by the serve loop,
    // which does not exist while the OTP boot script is being driven. Start
    // the remote shell concurrently only now: `user_drv:start_shell/1` may
    // park on `net_kernel:connect_node/1`, and the immediately-following
    // `run_until_signal` iteration can then perform that dial.
    if let Some(shell) = deferred_remsh.as_ref() {
        spawn_remote_shell_concurrent(&mut scheduler, shell)?;
    }

    // DIST-STARTUP ORDERING: the deferred `-eval`/`-s`/`-run` shim MFAs. Spawn
    // their ordered runner here, alongside the serve loop below -- mirroring
    // OTP's ordering (net_kernel up from `-name`/`-sname` before `init` runs the
    // MFAs) and the `-user` deferral just above. Distribution is fully up by here:
    // net_kernel is registered, `is_alive()` is seeded true, the dist listener is
    // bound, the sync_nodes barrier has run, and the connected-peer node-pool
    // snapshot has been pushed -- so an MFA's `net_kernel:connect_node/1` parks a
    // connect request that the very next `run_until_signal` iteration dials, and
    // `is_alive()` / `whereis(net_kernel)` answer as OTP does. A `halt()` /
    // `init:stop` in an MFA surfaces as the serve loop's HaltRequested branch and
    // exits the process with that code (the byte-identical synchronous-shim halt
    // path on the non-distributed branch handles its own exit above).
    let shim_runner = spawn_erl_shim_flags_concurrent(&mut scheduler, &args, effective_vm_args)?;

    // Distribution is bound, the sync_nodes barrier has completed, and every
    // deferred application/startup process is installed. Only now is the node
    // ready for service-manager or HTTP traffic. Keep the boot-time SIGTERM
    // watcher alive until this exact handoff so a signal during distribution
    // setup cannot be swallowed between Tokio signal streams.
    let shutdown_signals = ShutdownSignals::new();
    boot_sigterm_active.store(false, std::sync::atomic::Ordering::Release);
    boot_sigterm_watch.abort();
    health_ready.set_ready();
    sd_notify_ready();

    // Run the accept + poll + seed-dial loop until a shutdown signal arrives,
    // then tear the node down cleanly (drop peer connections; EPMD is not
    // registered in ERL_DIST_PORT mode, so no deregistration needed there).
    let exit_code = run_until_signal(
        &mut distribution,
        &mut scheduler,
        &seeds,
        args.shutdown_time,
        shutdown_signals,
        shim_runner,
    )
    .await;

    // Stop the embedded EPMD daemon (if any) last -- after the node has
    // closed its dist + EPMD-client connections, so the node's
    // unregister-on-conn-close has already fired against the daemon. This
    // releases the bound EPMD port for the next boot.
    let epmd_shutdown_note = if distribution.epmd_ownership() == Some(EpmdOwnership::Embedded) {
        " + embedded EPMD stopped"
    } else {
        ""
    };
    distribution.finish_shutdown().await;
    scheduler.begin_vm_shutdown();
    let shutdown_msg = if dynamic_remsh {
        "dreamvm daemon: shutdown complete (dynamic peer closed)".to_owned()
    } else if config.dist.erl_dist_port.is_some() {
        "dreamvm daemon: shutdown complete (peers closed)".to_owned()
    } else {
        format!(
            "dreamvm daemon: shutdown complete (EPMD unregistered, peers closed{epmd_shutdown_note})"
        )
    };
    daemon_note!("{shutdown_msg}");
    Ok(exit_code)
}

fn apply_resolved_capacity_limits(
    scheduler: &mut Scheduler,
    config: &VmConfig,
) -> Result<(), DaemonError> {
    if let Some(limit) = config.scheduler.max_processes {
        let limit = u32::try_from(limit).map_err(|_| {
            DaemonError::usage(format!(
                "max_processes must fit in the runtime process limit, got {limit}"
            ))
        })?;
        scheduler.set_max_processes(limit);
        tracing::info!(max_processes = limit, "process limit configured");
    }
    if let Some(limit) = config.scheduler.max_ets_tables {
        scheduler.set_max_ets_tables(limit);
        tracing::info!(max_ets_tables = limit, "ETS table limit configured");
    }
    Ok(())
}

#[cfg(unix)]
fn stdin_is_dev_null() -> bool {
    let Ok(stdin) = rustix::fs::fstat(rustix::stdio::stdin()) else {
        return false;
    };
    let Ok(null) = rustix::fs::stat("/dev/null") else {
        return false;
    };
    stdin.st_dev == null.st_dev && stdin.st_ino == null.st_ino
}

#[cfg(not(unix))]
fn stdin_is_dev_null() -> bool {
    false
}
