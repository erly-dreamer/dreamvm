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
    EpmdMode, NodeNameMode, SyncNodesConfig, VmConfig, VmFlags, collect_env_tuples_from_app,
    collect_env_tuples_from_sys_config, extract_kernel_sync_nodes, resolve, validate_mode_flag,
};
use dreamvm_distribution::DistTlsConfig;
use dreamvm_node::{
    DistributionRuntime, DistributionWorkerBridge, DistributionWorkerEndpointDrive,
    DistributionWorkerTransitionOutcome, DreamNode, EpmdLease, EpmdOwnership, EpmdStrategy,
    InboundListenerEvent,
};
use dreamvm_sched::Scheduler;
use erly_symbols::NodeName;

use crate::health_probe::{ReadyFlag, serve as serve_health_probe};
use crate::{EXIT_EXCEPTION, EXIT_LOAD_ERROR, EXIT_SUCCESS, EXIT_USAGE};

#[cfg(feature = "test-observability")]
type StoppedRuntimeObservation = crate::runtime_observation::StoppedRuntimeObservation;
#[cfg(not(feature = "test-observability"))]
type StoppedRuntimeObservation = ();

#[cfg(feature = "test-observability")]
fn stopped_runtime_observation(scheduler: &Scheduler) -> StoppedRuntimeObservation {
    crate::runtime_observation::StoppedRuntimeObservation::capture(scheduler)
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
struct LoadedSysConfig {
    display: String,
    config: erly_config::SysConfig,
    configfd_cache: Option<(i32, erly_etf::Term)>,
}

/// Arguments for `dreamvm daemon` and `dreamvm erl`.
#[derive(Args, Debug)]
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

    /// Custom command selected by `erl -epmd COMMAND`.
    ///
    /// This is launcher state rather than a `dreamvm daemon` option. The
    /// command starts an external EPMD before runtime construction; named
    /// distribution then registers against that daemon instead of falling back
    /// to DREAM's embedded implementation.
    #[arg(skip)]
    epmd_start_command: Option<String>,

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

    /// Evaluate `$HOME/.erlang` (OTP `c:erlangrc/0`) during boot, matching OTP's
    /// default `erl` -- whose `start.boot` ends with `{apply, {c, erlangrc, []}}`.
    ///
    /// Not a CLI flag. Set by the `dreamvm erl` arm in `main.rs` for the
    /// default-boot path -- both the scripted (`-noshell`) and the interactive
    /// REPL -- when the user supplied no explicit boot: `dreamvm erl` auto-injects
    /// `-boot no_dot_erlang` to start the `application_controller` (KA-5), and
    /// `no_dot_erlang.boot` deliberately omits the erlangrc apply -- so it stands
    /// in for `start.boot` and this flag adds erlangrc back. `read_erlang_startup_file`
    /// runs it synchronously (via `BootExecutor::run`, which does not poll the
    /// tokio reactor) before the `-s`/`-eval`/`-run` shim AND before the
    /// `drive_scheduler_until_signal` serve loop that first drives the interactive
    /// `user_drv` stdin-select -- so both a scripted `-eval` MFA and the shell's
    /// first evaluated line observe `.erlang`'s effects, matching OTP's ordering.
    /// Left `false` for the OTP-tool launchers (`iex`/`elixir`/`erlc`/`escript`,
    /// which ARE `-boot no_dot_erlang` by design) and for an explicit user
    /// `-boot`/`--boot` (that boot script owns its own erlangrc decision).
    #[arg(skip)]
    pub eval_erlangrc: bool,

    /// Parsed `-config` and `-configfd` inputs in their command-line order.
    ///
    /// This is internal launch state, prepared once before boot. In particular,
    /// a configuration descriptor is consumed and closed only once, while the
    /// resulting term remains available to every configuration consumer and a
    /// later `init:restart` path.
    #[arg(skip)]
    loaded_sys_config: Option<Vec<LoadedSysConfig>>,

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

    /// Whether `erl_flags` already passed through erlexec's environment merge.
    ///
    /// Clap-created daemon arguments leave this false. The `erl` launchers set
    /// it after merging `ERL_AFLAGS`, the explicit command line, `ERL_FLAGS`,
    /// and `ERL_ZFLAGS`, so `run_inner` does not expand or normalize the same
    /// stream a second time.
    #[arg(skip)]
    pub(crate) erlexec_prepared: bool,
}

/// Run a daemon while carrying an exact generated native-text expectation.
pub(crate) fn run_with_bundle_and_native_text_plan(
    args: DaemonArgs,
    bundle: dreamvm_code_server::RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> std::process::ExitCode {
    let result = run_inner(args, bundle, native_text_plan_input);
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

/// Bundle-aware OTP-compat entry point for a named tool (`erl`, `erlc`,
/// `escript`, etc.).
///
/// The entire argv (everything after `argv[0]`) is treated as OTP-style flags
/// -- no clap subcommand prefix required. This is exactly the `daemon` path
/// but with all flags fed into `erl_flags` so the existing `erl_flags_to_vm_args`
/// + `run_erl_shim_flags` machinery processes them unchanged.
///
/// Gleam uses two forms:
///   (a) `erl +B -noshell -boot start_clean -run escript start -extra ...`
///   (b) `erl -pa <ebin...> -eval testapp@@main:run(...) -noshell -extra`
///
/// Both are legal `erl_flags` vectors; the existing parser handles them.
/// The `-extra ...` convention (everything after `-extra` goes to
/// `init:get_plain_arguments/0`) is preserved because
/// `erl_flags_to_vm_args` keeps every post-`-extra` token on the
/// `-extra` flag's args, and `configure_init_args` routes those into
/// `plain_args`.
///
/// ## Shell default: interactive unless suppressed
///
/// OTP's `erl` opens an interactive shell unless a flag suppresses or
/// replaces it, so the shim mirrors that via `erl_shim_wants_shell`.
/// The Elixir family is unaffected: `bin/elixir` always injects
/// `-noshell` (and `iex` adds `-user elixir`, which the explicit-`-user`
/// precedence in `init:get_argument(user)` honours), and `mix` is an
/// `elixir` escript. The bundle belongs to this composition-root invocation
/// and is propagated to peer children without a process-global registry.
/// Bundle-aware OTP-compat entry point carrying generated native-text facts.
pub(crate) fn run_as_erl_tool_with_bundle_and_native_text_plan(
    tool: &'static str,
    erl_flags: Vec<String>,
    bundle: dreamvm_code_server::RuntimeBundle,
    native_text_plan_input: Option<dreamvm_native_code::VmNativeTextPlanInput>,
) -> std::process::ExitCode {
    // OTP-tool launcher: suppress the DREAM banner + daemon progress notes.
    // `erl`/`erlc`/`escript`/`iex`/`elixir`/`mix` all reach the VM through this
    // entry, and none of them print the `dreamvm daemon: ...` lines OTP itself
    // would never emit -- stdout belongs to the program (escript output, an
    // `-eval` result, the interactive shell). The notes are recoverable via
    // `DREAM_LOG=info`. The long-lived `daemon` subcommand does NOT call
    // the OTP-tool launcher, so its operator-facing progress lines (scraped by the
    // integration tests) are unaffected.
    QUIET_LAUNCHER.store(true, std::sync::atomic::Ordering::Relaxed);
    let erl_flags = match prepare_erlexec_args(tool, erl_flags) {
        Ok(prepared) => prepared,
        Err(exit) => return exit,
    };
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
        return std::process::ExitCode::from(code);
    }
    // CB-0: surface any `-boot <value>` so the boot-script executor
    // (`run_boot_script`) drives it. A NAMED value (`-boot no_dot_erlang`, as
    // passed by the `erlc`/`escript` launchers) resolves to its `.boot` file
    // via OTP's get_boot/2 search. The token stays in `erl_flags` so
    // `init:get_argument(boot)` still answers it the way OTP does (erlexec
    // leaves `-boot` in the init args). The last `-boot` wins -- OTP runs a
    // single boot script.
    //
    // CB-Gleam: OTP's `erlexec` always boots from a script -- `start.boot` by
    // default when no `-boot` is specified. `start.boot` starts kernel and
    // registers `application_controller`. DREAM's lazy-load path skips AC.
    // Gleam's generated runner (`hello_gleam@@main:run_module/1`) calls
    // `application:ensure_all_started('hello_gleam')` which routes through
    // `gen_server:call(application_controller, ...)` and crashes with `{noproc,
    // ...}` if AC is not running. Form (b) -- the run/test invocation:
    //   `erl -pa <ebins> -eval hello_gleam@@main:run(hello_gleam) -noshell -extra`
    // -- arrives without any `-boot` flag. OTP's default `start.boot` gives AC;
    // DREAM must match. When no `-boot` is present and the flags contain `-eval`,
    // `-run`, or `-s` (scripting-mode invocations that need AC), inject
    // `-boot no_dot_erlang` -- the same boot the Elixir family uses. This starts
    // kernel and AC without evaluating `.erlang` (appropriate for scripting use).
    // Invocations that already supply an explicit `-boot` (e.g. Gleam's escript
    // form: `-boot start_clean -run escript start`) are unaffected.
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
        && extract_boot_flag(&erl_flags).is_none()
        && !erl_flags_have_custom_user(&erl_flags);
    let erl_flags = inject_scripted_boot(erl_flags, /* clap_boot_present = */ false);
    let boot = extract_boot_flag(&erl_flags).map(PathBuf::from);
    let boot_var = extract_boot_var_flags(&erl_flags);
    let wants_shell = erl_shim_wants_shell(&erl_flags);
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
    let args = DaemonArgs {
        config: None,
        name: None,
        cookie: None,
        log_level: None,
        beam_env: BeamEnvMode::Inherit,
        beam_env_set: Vec::new(),
        release_root: None,
        otp_root: None,
        vm_args: None,
        sys_config: Vec::new(),
        boot_app: Vec::new(),
        boot,
        boot_var,
        start: Vec::new(),
        listen_port: None,
        epmd_address: None,
        epmd_mode: None,
        epmd_start_command: None,
        shutdown_time: None,
        healthz_addr: None,
        check: false,
        shell: wants_shell && !startup_halts,
        // `erl` symlink -> evaluate `$HOME/.erlang` like OTP's default boot (see the
        // `eval_erlangrc` derivation above); every other launcher (erlc/escript/
        // iex/elixir/... and the `peer` self-spawn) resolves to `false` there.
        eval_erlangrc,
        loaded_sys_config: None,
        crashdump_format: None,
        erl_flags,
        erlexec_prepared: true,
    };
    let result = run_inner(args, bundle, native_text_plan_input);
    // VM finished. Restore cooked tty before returning (the launcher half of our
    // `sys_tty_reset`): `iex`/`erl`/`elixir` exit interactively via the interp
    // halt-drain (`HaltRequested`) which returns up this stack rather than
    // through `process::exit`. Idempotent and a no-op when no raw tty was raised
    // (`-noshell`, escript, pipes). See `run`.
    dreamvm_bif_erlang::prim_tty::force_restore_tty();
    match result {
        Ok(code) => std::process::ExitCode::from(code),
        Err(DaemonError { code, message, .. }) => {
            eprintln!("error: {message}");
            std::process::ExitCode::from(code)
        }
    }
}

/// Apply the documented erlexec environment sources around one command line.
///
/// OTP builds one ordered stream from `ERL_AFLAGS`, the explicit command line,
/// `ERL_FLAGS`, and `ERL_ZFLAGS`. Each source has its own separator, so a flag
/// at the end of one source cannot consume a value from the next. `-extra`
/// tails from every source and args file are collected in encounter order and
/// appended once. Only command-line `-S` is terminal; environment and args-file
/// occurrences remain ordinary init actions.
pub(crate) fn prepare_erlexec_args(
    tool: &str,
    command_line: Vec<String>,
) -> Result<Vec<String>, std::process::ExitCode> {
    let environment = match erlexec_environment_sources() {
        Ok(environment) => environment,
        Err(DaemonError { code, message, .. }) => {
            eprintln!("error: {message}");
            return Err(std::process::ExitCode::from(code));
        }
    };
    match massage_erlexec_args(command_line, environment) {
        Ok(massaged) => {
            let prepared = normalize_erlexec_mode_flags_inner(massaged, false).0;
            if let Err(DaemonError { code, message, .. }) =
                check_compat_flag_support(tool, &prepared)
            {
                eprintln!("error: {message}");
                Err(std::process::ExitCode::from(code))
            } else {
                Ok(prepared)
            }
        }
        Err(DaemonError { code, message, .. }) => {
            eprintln!("error: {message}");
            Err(std::process::ExitCode::from(code))
        }
    }
}

fn erlexec_environment_sources() -> Result<[Option<String>; 3], DaemonError> {
    fn read(name: &str) -> Result<Option<String>, DaemonError> {
        match std::env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(DaemonError::usage(format!(
                "{name} must contain valid UTF-8 launcher arguments"
            ))),
        }
    }

    Ok([read("ERL_AFLAGS")?, read("ERL_FLAGS")?, read("ERL_ZFLAGS")?])
}

#[derive(Debug)]
struct ErlexecArgSource {
    tokens: Vec<String>,
    command_line: bool,
}

fn massage_erlexec_args(
    command_line: Vec<String>,
    [aflags, flags, zflags]: [Option<String>; 3],
) -> Result<Vec<String>, DaemonError> {
    let mut sources = Vec::with_capacity(5);
    if let Some(source) = erlexec_environment_source(aflags) {
        sources.push(source);
    }
    if !command_line.is_empty() {
        sources.push(ErlexecArgSource {
            tokens: command_line,
            command_line: true,
        });
        // OTP represents the command-line boundary as its own source. A
        // command-line `-extra` or `-S` therefore leaves two adjacent
        // separators: one from the terminal and one from this boundary.
        sources.push(ErlexecArgSource {
            tokens: vec!["--".to_owned()],
            command_line: false,
        });
    }
    if let Some(source) = erlexec_environment_source(flags) {
        sources.push(source);
    }
    if let Some(source) = erlexec_environment_source(zflags) {
        sources.push(source);
    }

    let mut ordinary = Vec::new();
    let mut extra = Vec::new();
    let mut terminal_s = Vec::new();
    let mut include_stack = std::collections::HashSet::new();

    for source in sources {
        let mut index = 0;
        while index < source.tokens.len() {
            match source.tokens[index].as_str() {
                "-args_file" => {
                    let filename = source.tokens.get(index + 1).ok_or_else(|| {
                        DaemonError::usage("-args_file requires a filename in the same flag source")
                    })?;
                    expand_erlexec_args_file(
                        Path::new(filename),
                        &mut ordinary,
                        &mut extra,
                        &mut include_stack,
                        0,
                    )?;
                    index += 2;
                }
                "-extra" => {
                    extra.extend(source.tokens[index + 1..].iter().cloned());
                    ordinary.push("--".to_owned());
                    break;
                }
                "-S" if source.command_line => {
                    terminal_s.push("++S".to_owned());
                    terminal_s.extend(source.tokens[index + 1..].iter().map(|token| {
                        if token == "--" {
                            "\\--".to_owned()
                        } else {
                            token.clone()
                        }
                    }));
                    ordinary.push("--".to_owned());
                    break;
                }
                _ => {
                    ordinary.push(source.tokens[index].clone());
                    index += 1;
                }
            }
        }
    }

    if !extra.is_empty() {
        ordinary.push("-extra".to_owned());
        ordinary.extend(extra);
    }
    ordinary.extend(terminal_s);
    Ok(ordinary)
}

fn erlexec_environment_source(value: Option<String>) -> Option<ErlexecArgSource> {
    let mut tokens = tokenize_erlexec_string(value.as_deref()?, false);
    if tokens.is_empty() {
        return None;
    }
    if !tokens.iter().any(|token| token == "-extra") {
        tokens.push("--".to_owned());
    }
    Some(ErlexecArgSource {
        tokens,
        command_line: false,
    })
}

const MAX_ERLEXEC_ARGS_FILE_DEPTH: usize = 128;

fn expand_erlexec_args_file(
    path: &Path,
    ordinary: &mut Vec<String>,
    extra: &mut Vec<String>,
    include_stack: &mut std::collections::HashSet<PathBuf>,
    depth: usize,
) -> Result<(), DaemonError> {
    if depth >= MAX_ERLEXEC_ARGS_FILE_DEPTH {
        return Err(DaemonError::usage(format!(
            "-args_file nesting exceeds {MAX_ERLEXEC_ARGS_FILE_DEPTH} files at {}",
            path.display()
        )));
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| DaemonError::usage(format!("cannot open {}: {error}", path.display())))?;
    if !include_stack.insert(canonical.clone()) {
        return Err(DaemonError::usage(format!(
            "-args_file cycle detected at {}",
            path.display()
        )));
    }

    let bytes = std::fs::read(path)
        .map_err(|error| DaemonError::usage(format!("cannot read {}: {error}", path.display())))?;
    let text = std::str::from_utf8(&bytes).map_err(|error| {
        DaemonError::usage(format!(
            "{} contains invalid UTF-8 at byte {}",
            path.display(),
            error.valid_up_to()
        ))
    })?;
    let mut tokens = tokenize_erlexec_string(text, true);
    if !tokens.iter().any(|token| token == "-extra") {
        tokens.push("--".to_owned());
    }

    let result = (|| {
        let mut index = 0;
        while index < tokens.len() {
            match tokens[index].as_str() {
                "-args_file" => {
                    let filename = tokens.get(index + 1).ok_or_else(|| {
                        DaemonError::usage(format!(
                            "{}: -args_file requires a filename",
                            path.display()
                        ))
                    })?;
                    // erlexec opens every nested filename relative to the
                    // launcher's current working directory, not its parent
                    // args file.
                    expand_erlexec_args_file(
                        Path::new(filename),
                        ordinary,
                        extra,
                        include_stack,
                        depth + 1,
                    )?;
                    index += 2;
                }
                "-extra" => {
                    extra.extend(tokens[index + 1..].iter().cloned());
                    break;
                }
                _ => {
                    ordinary.push(tokens[index].clone());
                    index += 1;
                }
            }
        }
        Ok(())
    })();
    include_stack.remove(&canonical);
    result
}

/// Tokenize an erlexec environment string or args file.
///
/// Quotes are stripped, a backslash preserves the next character, and ASCII
/// whitespace separates values. `#` begins a comment only for args files;
/// environment strings keep it as an ordinary character.
fn tokenize_erlexec_string(input: &str, allow_comments: bool) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut characters = input.chars().peekable();

    loop {
        while characters.peek().is_some_and(|character| {
            matches!(
                character,
                ' ' | '\n' | '\r' | '\t' | '\u{000b}' | '\u{000c}'
            )
        }) {
            characters.next();
        }
        if allow_comments && characters.peek() == Some(&'#') {
            for character in characters.by_ref() {
                if character == '\n' {
                    break;
                }
            }
            continue;
        }
        if characters.peek().is_none() {
            break;
        }

        let mut token = String::new();
        while let Some(&character) = characters.peek() {
            match character {
                ' ' | '\n' | '\r' | '\t' | '\u{000b}' | '\u{000c}' => break,
                '#' if allow_comments => break,
                '\'' | '"' => {
                    let quote = characters.next().expect("peeked quote");
                    for quoted in characters.by_ref() {
                        if quoted == quote {
                            break;
                        }
                        token.push(quoted);
                    }
                }
                '\\' => {
                    characters.next();
                    if let Some(escaped) = characters.next() {
                        token.push(escaped);
                    }
                }
                _ => {
                    token.push(character);
                    characters.next();
                }
            }
        }
        tokens.push(token);
    }

    tokens
}

/// Expand `-args_file <path>` tokens appearing directly in the `erl_flags`
/// command-line token stream.
///
/// OTP's `erlexec.c::initial_argv_massage` splices a command-line `-args_file`
/// at the token's position before any other processing: the file's flags replace
/// the `-args_file <path>` pair, preserving the surrounding command-line flags in
/// source order. Nested `-args_file` directives inside the referenced file chain
/// via the same recursive reader used for vm.args files (`read_vm_args_recursive`
/// with cycle detection).
///
/// ## Splice semantics (as OTP splices them)
///
/// Given `["-name", "n@h", "-args_file", "foo.args", "-mode", "embedded"]` and
/// `foo.args` containing `-noshell`, the result is
/// `["-name", "n@h", "-noshell", "-mode", "embedded"]`.
///
/// A missing file, a missing path argument, or a detected cycle is a loud
/// `DaemonError::usage` -- the same class as the existing vm.args reader.
///
/// ## Relative paths
///
/// Command-line `-args_file` paths are resolved from the process working
/// directory at invocation time (OTP `erlexec.c` uses `open()` relative to
/// the inherited CWD). Relative paths inside the referenced file are resolved
/// relative to that file's own directory (the existing recursive reader's
/// policy).
///
/// Reference: `erts/etc/common/erlexec.c::initial_argv_massage` (the
/// `strcmp(av[ix], "-args_file") == 0` branch calls `get_file_args`, which
/// processes flags and follows nested `-args_file` recursively).
fn expand_args_file_in_erl_flags(tokens: Vec<String>) -> Result<Vec<String>, DaemonError> {
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-args_file" {
            // Consume the path argument.
            i += 1;
            let path_str = tokens.get(i).ok_or_else(|| {
                DaemonError::usage("-args_file on the command line requires a path argument")
            })?;
            i += 1;
            // Use the existing recursive reader (cycle detection, nested chaining).
            let parsed = read_vm_args(Path::new(path_str.as_str()))?;
            // Convert each VmFlag back to tokens: name, then each arg value.
            for flag in &parsed.flags {
                out.push(flag.name.clone());
                out.extend(flag.args.iter().cloned());
            }
        } else {
            out.push(tokens[i].clone());
            i += 1;
        }
    }
    Ok(out)
}

/// Apply the erlexec front-end options that select process state before boot.
///
/// The real launcher consumes `-env`, `-emu_type`, `-emu_flavor`, `-epmd`, and
/// `-start_epmd` before starting the emulator; they are not visible through
/// `init:get_arguments/0`. Preserve every other token and stop interpreting
/// options at `-extra`, where values belong to the program.
struct ErlexecFrontend {
    flags: Vec<String>,
    environment: Vec<String>,
    epmd_mode: Option<&'static str>,
    epmd_start_command: Option<String>,
}

fn extract_erlexec_frontend_flags(tokens: Vec<String>) -> Result<ErlexecFrontend, DaemonError> {
    validate_emulator_selection(&tokens).map_err(DaemonError::usage)?;
    let epmd_mode = parse_start_epmd(&tokens).map_err(DaemonError::usage)?;
    let epmd_start_command = parse_epmd_start_command(&tokens).map_err(DaemonError::usage)?;

    let mut flags = Vec::with_capacity(tokens.len());
    let mut assignments = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        if tokens[i] == "-extra" {
            flags.extend(tokens[i..].iter().cloned());
            break;
        }
        if tokens[i] == "++S" {
            // Keep the internal spelling until init-action collection. A
            // literal `-S` from ERL_AFLAGS/ERL_FLAGS/ERL_ZFLAGS or an args
            // file is separated by `--` and remains an ordinary init flag.
            flags.push("++S".to_owned());
            flags.extend(tokens[i + 1..].iter().cloned());
            break;
        }
        if tokens[i] == "-env" {
            let Some(name) = tokens.get(i + 1) else {
                return Err(DaemonError::usage("-env requires NAME and VALUE"));
            };
            let Some(value) = tokens.get(i + 2) else {
                return Err(DaemonError::usage("-env requires NAME and VALUE"));
            };
            if name.is_empty() || name.contains('=') || name.contains('\0') {
                return Err(DaemonError::usage(
                    "-env requires a non-empty environment name without '=' or NUL",
                ));
            }
            if value.contains('\0') {
                return Err(DaemonError::usage("-env value cannot contain a NUL byte"));
            }
            assignments.push(format!("{name}={value}"));
            i += 3;
            continue;
        }
        if matches!(tokens[i].as_str(), "-emu_type" | "-emu_flavor") {
            // Validation above proved that the positional value exists and
            // names DREAM's sole emulator variant.
            i += 2;
            continue;
        }
        if tokens[i] == "-start_epmd" {
            // Parsing above proved that the positional value exists and is a
            // lowercase erlexec boolean.
            i += 2;
            continue;
        }
        if tokens[i] == "-epmd" {
            // Parsing above proved that the positional command exists. Like
            // erlexec, consume it at the launcher boundary rather than
            // exposing it through init:get_arguments/0.
            i += 2;
            continue;
        }

        let end = (i + 1 + erlexec_value_skip(&tokens, i)).min(tokens.len());
        flags.extend(tokens[i..end].iter().cloned());
        i = end;
    }

    Ok(ErlexecFrontend {
        flags,
        environment: assignments,
        epmd_mode,
        epmd_start_command,
    })
}

/// Return the last custom EPMD startup command selected before `-extra`.
///
/// OTP passes this string to `system(3)` on Unix when a named node needs EPMD.
/// It is intentionally one positional value: callers that need arguments or
/// shell operators quote the complete command as one launcher argument.
fn parse_epmd_start_command(tokens: &[String]) -> Result<Option<String>, String> {
    let mut command = None;
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        if token == "-epmd" {
            let value = tokens
                .get(i + 1)
                .ok_or_else(|| "flag '-epmd' requires a command".to_owned())?;
            command = Some(value.clone());
        }
        i += 1 + erlexec_value_skip(tokens, i);
    }

    Ok(command)
}

/// Translate erlexec's daemon-start switch to DREAM's EPMD ownership policy.
///
/// `true` keeps the normal first-node-starts behavior (`auto`); `false`
/// requires an already-running external daemon. As in OTP, the last occurrence
/// wins and the spelling is a lowercase boolean.
fn parse_start_epmd(tokens: &[String]) -> Result<Option<&'static str>, String> {
    let mut mode = None;
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        if token == "-start_epmd" {
            mode = Some(match tokens.get(i + 1).map(String::as_str) {
                Some("true") => "auto",
                Some("false") => "external",
                Some(value) => {
                    return Err(format!(
                        "flag '-start_epmd' expects true or false, got '{value}'"
                    ));
                }
                None => return Err("flag '-start_epmd' requires true or false".to_owned()),
            });
        }
        i += 1 + erlexec_value_skip(tokens, i);
    }

    Ok(mode)
}

/// Validate the erlexec executable-selection pair against DREAM's current
/// emulator.
///
/// OTP appends these values to the `beam` executable name. The pinned release
/// ships `beam.smp`, with `opt` represented by the absence of a type suffix.
/// DREAM has one SMP-capable executable per Cargo build. Its type is `debug`
/// when Rust assertions are compiled in and `opt` otherwise, matching the
/// value that executable reports through `system_info(emu_type)`. Other values
/// must stay loud because they request a different executable.
fn validate_emulator_selection(tokens: &[String]) -> Result<(), String> {
    let mut emu_type = dreamvm_interp::compiled_emulator_type();
    let mut emu_flavor = "smp";
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        if matches!(token, "-emu_type" | "-emu_flavor") {
            let Some(value) = tokens.get(i + 1) else {
                return Err(format!("flag '{token}' requires a value"));
            };
            if token == "-emu_type" {
                emu_type = value;
            } else {
                emu_flavor = value;
            }
        }
        i += 1 + erlexec_value_skip(tokens, i);
    }

    let current_type = dreamvm_interp::compiled_emulator_type();
    if emu_type == current_type && emu_flavor == "smp" {
        Ok(())
    } else {
        Err(format!(
            "emulator variant '-emu_type {emu_type} -emu_flavor {emu_flavor}' is unavailable; \
             DREAM provides '-emu_type {current_type} -emu_flavor smp'"
        ))
    }
}

fn is_erl_flag_token(t: &str) -> bool {
    t.starts_with('-') || t.starts_with('+')
}

fn init_shell_value_count(erl_flags: &[String], flag_index: usize) -> usize {
    erl_flags[flag_index + 1..]
        .iter()
        .take_while(|t| !is_erl_flag_token(t))
        .count()
}

fn erlexec_value_skip(erl_flags: &[String], flag_index: usize) -> usize {
    let tok = erl_flags[flag_index].as_str();
    let rest = &erl_flags[flag_index + 1..];

    match tok {
        "-env" => fixed_erlexec_value_skip(rest, 2),
        "-name" | "-sname" | "-proto_dist" | "-epmd" | "-start_epmd" | "-emu_type"
        | "-emu_flavor" | "-boot" => fixed_erlexec_value_skip(rest, 1),
        "-config" | "-configfd" => rest.iter().take_while(|t| !is_erl_flag_token(t)).count(),
        // `-smp` consumes ONE following token only when it is a mode word
        // (`auto`/`enable`/`disable`); any other token is left for the next
        // flag. Mirrors erlexec.c's pre-scan, which `i++`s only on those three
        // literals (erlexec.c:498-519) -- the same conditional-consume shape as
        // `+B`'s break-mode check.
        "-smp" => rest
            .first()
            .is_some_and(|value| matches!(value.as_str(), "auto" | "enable" | "disable"))
            as usize,
        "+B" => {
            rest.first()
                .is_some_and(|value| matches!(value.as_str(), "c" | "d" | "i")) as usize
        }
        _ => plus_erlexec_fixed_arity(tok)
            .map(|arity| fixed_erlexec_value_skip(rest, arity))
            .unwrap_or(0),
    }
}

/// Expand erlexec's high-level modes into the init actions seen by the VM.
///
/// OTP rewrites `-compile` at the option's position to
/// `-noshell -noinput -s c lc_batch` and continues scanning. It rewrites
/// `-make` to `-noshell -noinput -s make all_or_nothing`, ignores every later
/// command-line token, and appends `-s erlang halt`. Command-line `-S` injects
/// `-noshell` and makes every remaining token an argument to its terminal MFA.
/// Keeping those transformations at the launcher boundary lets boot selection,
/// shell selection, `.erlang`, and `init:get_arguments/0` all observe the same
/// effective flags as OTP.
///
/// The boolean reports whether a rewrite occurred. `run_inner` uses it only for
/// a batch mode discovered through a late-expanded `-args_file`; ordinary
/// Erlang launcher paths normalize before constructing `DaemonArgs`.
pub(crate) fn normalize_erlexec_mode_flags(tokens: Vec<String>) -> (Vec<String>, bool) {
    normalize_erlexec_mode_flags_inner(tokens, true)
}

fn normalize_erlexec_mode_flags_inner(
    tokens: Vec<String>,
    command_line_s_is_raw: bool,
) -> (Vec<String>, bool) {
    let mut flags = Vec::with_capacity(tokens.len() + 7);
    let mut rewritten = false;
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-extra" {
            flags.extend(tokens[i..].iter().cloned());
            return (flags, rewritten);
        }
        if tokens[i] == "-compile" {
            flags.extend(["-noshell", "-noinput", "-s", "c", "lc_batch"].map(str::to_owned));
            rewritten = true;
            i += 1;
            continue;
        }
        if command_line_s_is_raw && tokens[i] == "-S" {
            // OTP uses ++S internally so a second erlexec pass can distinguish
            // this command-line terminal mode from a literal flag source.
            flags.extend(["-noshell", "++S"].map(str::to_owned));
            flags.extend(tokens[i + 1..].iter().cloned());
            return (flags, true);
        }
        if tokens[i] == "++S" {
            if !command_line_s_is_raw {
                flags.push("-noshell".to_owned());
                rewritten = true;
            }
            flags.extend(tokens[i..].iter().cloned());
            return (flags, rewritten);
        }
        if tokens[i] == "-make" {
            flags.extend(
                [
                    "-noshell",
                    "-noinput",
                    "-s",
                    "make",
                    "all_or_nothing",
                    "-s",
                    "erlang",
                    "halt",
                ]
                .map(str::to_owned),
            );
            return (flags, true);
        }
        if tokens[i] == "-man" {
            // Unix erlexec replaces itself with `man` as soon as this mode is
            // reached. Its remaining tokens belong to that external command,
            // so later launcher-looking values must not be rewritten.
            flags.extend(tokens[i..].iter().cloned());
            return (flags, rewritten);
        }
        let end = (i + 1 + erlexec_value_skip(&tokens, i)).min(tokens.len());
        flags.extend(tokens[i..end].iter().cloned());
        i = end;
    }
    (flags, rewritten)
}

/// Run OTP's `erl -man` launcher mode before constructing a VM.
///
/// On Unix, erlexec sets `MANPATH` to the launcher's own `$ROOTDIR/man` and
/// calls `execvp("man", ...)`. Replacing this process matters: the external
/// viewer or its pager owns the terminal, signals, streams, and exit status.
/// A token beginning with `--` terminates the forwarded argv, matching the
/// pinned erlexec's two-byte separator check.
fn dispatch_erlexec_man(tokens: &[String]) -> Option<u8> {
    if let Some(i) = erlexec_man_index(tokens) {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;

            let environment = match erlexec_man_environment(tokens, i) {
                Ok(environment) => environment,
                Err(DaemonError { code, message, .. }) => {
                    eprintln!("error: {message}");
                    return Some(code);
                }
            };
            let args = tokens[i + 1..]
                .iter()
                .take_while(|arg| !arg.starts_with("--"));
            let _ = std::process::Command::new("man")
                .args(args)
                .envs(environment)
                .env("MANPATH", erlexec_man_root().join("man"))
                .exec();
            eprintln!("erlexec: Could not execute the 'man' command.");
            return Some(1);
        }
        #[cfg(not(unix))]
        {
            eprintln!("erlexec: -man not supported on Windows");
            return Some(1);
        }
    }
    None
}

/// Collect erlexec `-env NAME VALUE` assignments that occur before `-man`.
/// They configure the replacement process just as they would have configured
/// the emulator; values after `-man` remain ordinary manual-viewer arguments.
#[cfg(unix)]
fn erlexec_man_environment(
    tokens: &[String],
    man_index: usize,
) -> Result<Vec<(String, String)>, DaemonError> {
    let mut assignments = Vec::new();
    let mut i = 0;
    while i < man_index {
        if tokens[i] == "-env" {
            let Some(name) = tokens.get(i + 1).filter(|value| value.as_str() != "--") else {
                return Err(DaemonError::usage("-env requires NAME and VALUE"));
            };
            let Some(value) = tokens.get(i + 2).filter(|value| value.as_str() != "--") else {
                return Err(DaemonError::usage("-env requires NAME and VALUE"));
            };
            if name.is_empty() || name.contains('=') || name.contains('\0') {
                return Err(DaemonError::usage(
                    "-env requires a non-empty environment name without '=' or NUL",
                ));
            }
            if value.contains('\0') {
                return Err(DaemonError::usage("-env value cannot contain a NUL byte"));
            }
            assignments.push((name.clone(), value.clone()));
            i += 3;
        } else {
            i += 1 + erlexec_value_skip(tokens, i);
        }
    }
    Ok(assignments)
}

/// Locate a real `-man` mode while respecting positional launcher values and
/// the terminals beyond which erlexec no longer interprets flags.
fn erlexec_man_index(tokens: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" | "-make" => return None,
            "-man" => return Some(i),
            _ => i += 1 + erlexec_value_skip(tokens, i),
        }
    }
    None
}

/// Find the disk installation root whose optional `man/` tree belongs to this
/// executable. Runtime archives intentionally contain VM code rather than
/// host manual files, so this must never discover an OTP source or toolchain
/// checkout. Release launchers may provide the same root variables as OTP;
/// otherwise a binary in `ROOT/bin/` uses `ROOT`, and a standalone binary uses
/// its containing directory.
#[cfg(unix)]
fn erlexec_man_root() -> PathBuf {
    for name in ["ERL_ROOTDIR", "ROOTDIR", "DREAM_RELEASE_ROOT"] {
        if let Some(root) = std::env::var_os(name).filter(|value| !value.is_empty()) {
            return PathBuf::from(root);
        }
    }

    let executable = std::env::current_exe().ok();
    let directory = executable.as_deref().and_then(Path::parent);
    match directory {
        Some(bin) if bin.file_name().is_some_and(|name| name == "bin") => {
            bin.parent().unwrap_or(bin).to_path_buf()
        }
        Some(directory) => directory.to_path_buf(),
        None => PathBuf::from("."),
    }
}

fn terminal_s_missing_module(tokens: &[String]) -> bool {
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-extra" {
            return false;
        }
        if tokens[i] == "++S" {
            return i + 1 == tokens.len();
        }
        i += 1 + erlexec_value_skip(tokens, i);
    }
    false
}

fn fixed_erlexec_value_skip(rest: &[String], arity: usize) -> usize {
    rest.iter()
        .take(arity)
        .take_while(|t| t.as_str() != "--")
        .count()
}

fn plus_erlexec_fixed_arity(tok: &str) -> Option<usize> {
    match tok {
        "+Di" | "+IOt" | "+IOp" | "+IOPt" | "+IOPp" | "+IOs" | "+J" | "+S" | "+SP" | "+SDcpu"
        | "+SDPcpu" | "+SDio" | "+sbt" | "+stbt" | "+pc" => Some(1),
        _ if tok.len() == 2
            && matches!(
                tok.as_bytes()[1],
                b'a' | b'A'
                    | b'C'
                    | b'e'
                    | b'i'
                    | b'n'
                    | b'P'
                    | b'Q'
                    | b't'
                    | b'T'
                    | b'R'
                    | b'W'
                    | b'K'
            ) =>
        {
            Some(1)
        }
        _ => None,
    }
}

fn erl_shim_sees_flag(erl_flags: &[String], needle: &str) -> bool {
    let mut i = 0;
    while i < erl_flags.len() {
        let tok = erl_flags[i].as_str();
        if matches!(tok, "-extra" | "++S") {
            break;
        }
        if tok == needle {
            return true;
        }
        i += 1 + erlexec_value_skip(erl_flags, i);
    }
    false
}

/// Decide whether an argv[0]=`erl` shim invocation boots the interactive
/// shell. OTP's `erl` defaults to a shell; the decision is a fold over the
/// flag list in `user_sup:check_flags/3` -- **last match wins**, and each
/// clause matches only at its exact arity (`{noshell, []}` does not match
/// a `-noshell` that picked up a value token). Verified empirically
/// against OTP 29: `erl -noshell foo`, `erl -noshell -oldshell`, bare
/// `erl -user`, and `erl -extra -noshell` all open a shell.
///
/// Suppressors (matching `check_flags/3` plus the flags `erlexec.c`
/// rewrites into `-noshell` before init ever sees them):
///
/// - `-noshell` / `-noinput` (zero values) -- shell suppressed; noinput
///   also disables stdin
/// - `-nouser` (zero values) -- no user process at all
/// - `-user Mod` / `-master Node` (exactly one value) -- custom user
///   program (Elixir's `iex` passes `-user elixir`) / relay to a master
/// - `-oldshell` (zero values) -- re-selects an interactive shell, except
///   when `-detached` appears anywhere (the `keymember(detached, ...)`
///   gate in `user_sup:get_user/1`)
/// - `-detached` -- erlexec injects `-noshell -noinput`
/// - `-make` / `-compile` / `-S script` -- erlexec injects `-noshell`;
///   `-S` also ends erlexec's own flag scan, so scanning stops there
/// - `-configfd 0` -- config arrives on stdin; erlexec injects
///   `-noshell -noinput` (other fds do not suppress)
///
/// Scanning stops at `-extra` or the internal terminal `++S` marker: everything
/// after either belongs to the program, not the launcher flag set.
pub(crate) fn erl_shim_wants_shell(erl_flags: &[String]) -> bool {
    let detached = erl_shim_sees_flag(erl_flags, "-detached");
    let mut wants = true;
    let mut i = 0;
    while i < erl_flags.len() {
        let tok = erl_flags[i].as_str();
        if matches!(tok, "-extra" | "++S") {
            break;
        }
        // user_sup matches flag arity after init groups plain values, while
        // erlexec skips known launcher flags positionally before init sees
        // them. Keep those two decisions separate.
        let values = init_shell_value_count(erl_flags, i);
        match (tok, values) {
            ("-noshell" | "-noinput" | "-nouser", 0) => wants = false,
            ("-oldshell", 0) if !detached => wants = true,
            ("-user" | "-master", 1) => wants = false,
            ("-detached" | "-make" | "-compile", _) => wants = false,
            ("-S", _) if !erl_flags[i + 1..].iter().any(|token| token == "--") => {
                return false;
            }
            ("-configfd", _) if erl_flags.get(i + 1).is_some_and(|v| v == "0") => wants = false,
            _ => {}
        }
        i += 1 + erlexec_value_skip(erl_flags, i);
    }
    wants
}

/// Whether the ordered init actions explicitly halt before `user_sup` may
/// expose a shell. OTP runs `-s`/`-run` actions during init and only releases
/// the shell after they return; the canonical launcher case is ct_run's
/// `-s ct_run script_start -s erlang halt`. Starting DREAM's shell eagerly in
/// that case leaks an Eshell banner and prompt before the tool output.
fn erl_shim_halts_before_shell(erl_flags: &[String]) -> bool {
    erl_flags[..erl_flags
        .iter()
        .position(|token| matches!(token.as_str(), "-extra" | "++S"))
        .unwrap_or(erl_flags.len())]
        .windows(3)
        .any(|tokens| tokens[0] == "-s" && tokens[1] == "erlang" && tokens[2] == "halt")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompatFlagSupport {
    Supported,
    Passthrough,
    RaiseNotYet,
}

fn check_compat_flag_support(tool: &str, erl_flags: &[String]) -> Result<(), DaemonError> {
    // Once erlexec reaches `-man`, every remaining token belongs to the
    // external viewer. Do not reject a man option merely because its spelling
    // resembles an unsupported VM flag.
    let launcher_flags = erlexec_man_index(erl_flags)
        .map(|index| &erl_flags[..=index])
        .unwrap_or(erl_flags);
    validate_emulator_selection(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dream: {tool}: {message}")))?;
    parse_start_epmd(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dream: {tool}: {message}")))?;
    parse_epmd_start_command(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dream: {tool}: {message}")))?;
    validate_no_epmd_mode(launcher_flags)
        .map_err(|message| DaemonError::usage(format!("dream: {tool}: {message}")))?;

    let mut i = 0;
    while i < launcher_flags.len() {
        let tok = launcher_flags[i].as_str();
        if matches!(tok, "-extra" | "++S") {
            break;
        }
        // `-smp disable` is the two-token spelling of `-smpdisable`; OTP 29
        // rejects both ("Argument '-smp disable' not supported. Use \"+S 1\"
        // instead.", erlexec.c:521). The per-token classifier sees `-smp`
        // (passthrough) + `disable` (its consumed mode word), so the
        // pair must be caught here to stay faithful. Report it under the
        // OTP-visible `-smp disable` name.
        if tok == "-smp" && launcher_flags.get(i + 1).is_some_and(|v| v == "disable") {
            record_compat_flag_gap(tool, "-smp disable");
            return Err(DaemonError::usage(format!(
                "dream: {tool}: flag '-smp disable' not yet supported"
            )));
        }
        if compat_flag_support(tok) == Some(CompatFlagSupport::RaiseNotYet) {
            record_compat_flag_gap(tool, tok);
            return Err(DaemonError::usage(format!(
                "dream: {tool}: flag '{tok}' not yet supported"
            )));
        }
        i += 1 + erlexec_value_skip(launcher_flags, i);
    }
    Ok(())
}

/// Preserve erlexec's contract for the EPMD-less launcher mode.
///
/// `-no_epmd` is meaningful to OTP even before distribution starts: erlexec
/// requires an explicit `-proto_dist`, forwards both flags to init, and starts
/// an otherwise unnamed VM normally. DREAM supports that path and keeps the
/// flags visible through `init:get_arguments/0`.
///
/// A statically named node or `-remsh` client would make DREAM's EPMD-backed
/// native transport authoritative. Accepting the flag there would silently do
/// the opposite of what the operator requested, so that combination stays a
/// clear error until DREAM has an alternative carrier.
fn validate_no_epmd_mode(tokens: &[String]) -> Result<(), String> {
    let mut no_epmd = false;
    let mut proto_dist = false;
    let mut starts_distribution = false;
    let mut i = 0;

    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(token, "-extra" | "++S") {
            break;
        }
        no_epmd |= token == "-no_epmd";
        starts_distribution |= matches!(token, "-name" | "-sname" | "-remsh");
        if token == "-proto_dist" {
            if tokens.get(i + 1).is_none_or(|value| value == "--") {
                return Err("flag '-proto_dist' requires a protocol".to_owned());
            }
            proto_dist = true;
        }
        i += 1 + erlexec_value_skip(tokens, i);
    }

    if !no_epmd {
        return Ok(());
    }
    if !proto_dist {
        return Err("flag '-no_epmd' requires '-proto_dist PROTOCOL'".to_owned());
    }
    if starts_distribution {
        return Err(
            "flag '-no_epmd' for a named node requires an alternative distribution carrier; \
             DREAM's native distribution currently uses EPMD"
                .to_owned(),
        );
    }
    Ok(())
}

fn record_compat_flag_gap(tool: &str, flag: &str) {
    tracing::warn!(
        target: "dreamvm_cli::compat",
        tool,
        flag,
        support = "raise-not-yet",
        "compat flag not yet supported"
    );

    if let Some(path) = std::env::var_os("DREAM_COMPAT_REPORT") {
        let line = format!("tool={tool}\tflag={flag}\tsupport=raise-not-yet\n");
        if let Err(e) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(line.as_bytes())
            })
        {
            eprintln!(
                "dream: compat report write failed for {}: {e}",
                std::path::Path::new(&path).display()
            );
        }
    }
}

fn compat_flag_support(tok: &str) -> Option<CompatFlagSupport> {
    use CompatFlagSupport::{Passthrough, RaiseNotYet, Supported};

    let support = match tok {
        // VM/runtime flags DREAM applies or deliberately accepts today.
        "+P" | "+Q" | "+S" | "+t" | "+A" | "+e" | "+zdbbl" | "+Bd" | "+Bi" | "+Bc" | "+B"
        | "+W" | "+K" | "+stbt" | "+sbt" | "+pc" | "+C" => Supported,
        t if is_supported_glued_scheduler_bind_type(t) => Supported,
        t if is_supported_glued_numeric_vm_flag(t) => Supported,
        t if is_supported_glued_enum_vm_flag(t) => Supported,
        t if is_supported_filename_encoding_flag(t) => Supported,

        // OTP/erlexec `+` flags recognised by the launcher but not implemented
        // by DREAM's VM flag parser. Leave unknown `+ZZ...` pass-through so
        // typo handling stays on the existing warn/strict path.
        "+a" | "+i" | "+n" | "+T" | "+R" | "+Di" | "+IOt" | "+IOp" | "+IOPt" | "+IOPp" | "+IOs"
        | "+J" | "+SP" | "+SDcpu" | "+SDPcpu" | "+SDio" => RaiseNotYet,
        t if is_unsupported_glued_plus_flag(t) => RaiseNotYet,

        // Init / boot flags that are either applied by the daemon or made
        // visible to OTP code through init:get_argument/1.
        "-boot" | "-boot_var" | "-config" | "-mode" | "-noshell" | "-noinput" | "-nouser" | "-oldshell"
        | "-user" | "-extra" | "-s" | "-run" | "-eval" | "-name" | "-sname" | "-setcookie"
        | "-proto_dist" | "-pa" | "-pz" | "-path" | "-root" | "-bindir" | "-progname" | "-home"
        | "-remsh" | "-hidden" | "-connect_all" | "-kernel" | "-stdlib" | "-elixir_root"
        | "-heart" | "-env" | "-emu_type" | "-emu_flavor" | "-start_epmd" | "-make"
        | "-compile" | "-S" | "-master" | "-no_epmd" | "-origin"
        // Recognised erlexec flags that are no-ops on a modern always-SMP VM:
        // `-smp`/`-smpenable`/`-smpauto` (erlexec.c:498-519 -- accepted, no
        // emulator effect) and `-nohup` (erlexec.c:788 -- forwarded to init).
        // Classifying them keeps the discovery surface complete -- a recognised
        // flag must land in a class, not silently fall through as "unknown".
        //
        // `-detached` (erlexec.c -- run the VM in the background, detached from
        // the controlling terminal, injecting `-noshell -noinput`). DREAM owns
        // its own process lifecycle and already honours the no-shell intent via
        // `erl_shim_wants_shell` (the `-detached` arm forces no-shell/no-input).
        // The peer-node default-distribution path spawns the child with
        // `-detached -peer_detached`; the origin manages the spawn_executable
        // port and the child connects back over Erlang distribution, so faithful
        // behaviour is to accept the flag and run without a shell or input.
        | "-smp" | "-smpenable" | "-smpauto" | "-nohup" | "-detached" => Passthrough,

        // POSIX inherited descriptors are consumed and closed before boot.
        // Other targets keep the flag loud until they have an equivalent
        // ownership-preserving descriptor API.
        "-configfd" if cfg!(unix) => Supported,

        // POSIX erlexec passes the one command string to `system(3)`. DREAM
        // mirrors that launcher boundary on Unix. Other targets stay loud
        // until their native process-creation contract is reproduced.
        "-epmd" if cfg!(unix) => Supported,

        // Recognised erlexec/front-end flags whose OTP behaviour DREAM does
        // not yet reproduce. Failing loud is the CB-4f discovery discipline.
        "-configfd"
        | "-epmd"
        | "-version"
        | "-emu_args"
        | "-emu_args_exit"
        | "-emu_name_exit"
        | "-emu_qouted_cmd_exit"
        // `-smpdisable` (and `-smp disable`) is a recognised flag OTP 29 itself
        // rejects with `usage_notsup` ("Use \"+S 1\" instead.", erlexec.c:521).
        // DREAM is always SMP, so the faithful response is the same loud refusal
        // -- raise-and-record, not a silent accept.
        | "-smpdisable" => RaiseNotYet,

        // erlexec replaces itself with the host manual viewer before the VM
        // starts. DREAM reproduces that process contract without a host `erl`.
        "-man" => Supported,

        _ => return None,
    };
    Some(support)
}

fn is_unsupported_glued_plus_flag(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("+stbt") {
        return !rest.is_empty() && !is_scheduler_bind_type_value(rest);
    }
    if let Some(rest) = tok.strip_prefix("+sbt") {
        return !rest.is_empty() && !is_scheduler_bind_type_value(rest);
    }

    ["+P", "+Q", "+S", "+t", "+A", "+e", "+W", "+K"]
        .iter()
        .any(|prefix| tok.starts_with(prefix) && tok.len() > prefix.len())
}

fn is_supported_glued_scheduler_bind_type(tok: &str) -> bool {
    tok.strip_prefix("+stbt")
        .filter(|rest| !rest.is_empty())
        .or_else(|| tok.strip_prefix("+sbt").filter(|rest| !rest.is_empty()))
        .is_some_and(is_scheduler_bind_type_value)
}

fn is_scheduler_bind_type_value(value: &str) -> bool {
    matches!(
        value,
        "u" | "db" | "s" | "ps" | "ts" | "tnnps" | "nnps" | "nnts" | "ns"
    )
}

fn is_supported_glued_numeric_vm_flag(tok: &str) -> bool {
    glued_numeric_vm_flag_value(tok).is_some_and(|(prefix, value)| match prefix {
        "+P" | "+Q" | "+t" | "+zdbbl" => value.parse::<u64>().is_ok(),
        "+S" => dreamvm_config::parse_scheduler_arg(value).is_some(),
        "+A" | "+e" => value.parse::<u32>().is_ok(),
        _ => false,
    })
}

fn glued_numeric_vm_flag_value(tok: &str) -> Option<(&'static str, &str)> {
    for prefix in ["+zdbbl", "+P", "+Q", "+S", "+t", "+A", "+e"] {
        if let Some(value) = tok.strip_prefix(prefix)
            && !value.is_empty()
        {
            return Some((prefix, value));
        }
    }
    None
}

fn is_supported_glued_enum_vm_flag(tok: &str) -> bool {
    matches!(
        tok,
        "+Ww"
            | "+We"
            | "+Wi"
            | "+pclatin1"
            | "+pcunicode"
            | "+Cno_time_warp"
            | "+Csingle_time_warp"
            | "+Cmulti_time_warp"
    )
}

fn is_supported_filename_encoding_flag(tok: &str) -> bool {
    matches!(
        tok,
        "+fnl" | "+fnu" | "+fnuw" | "+fnui" | "+fnue" | "+fna" | "+fnaw" | "+fnai" | "+fnae"
    )
}

/// Classify the Elixir/`iex`/`mix` user-facing CLI flag surface (the
/// `-e`/`-r`/`-S`/`--erl`/`--no-halt`/... flags the `:elixir` CLI consumes),
/// raising the uniform `dream: <tool>: flag X not yet supported` for any
/// recognised-but-unimplemented Elixir flag and recording the gap (CB-4f's
/// discovery discipline, extended past the erlexec-arity classifier's scope).
///
/// ## Why this is a separate classifier from `check_compat_flag_support`
///
/// The erlexec-arity classifier stops at `-extra` -- that is correct for the
/// `erl`/`erlc`/`escript` flag surface, but the Elixir family's user flags are
/// consumed by the `:elixir` CLI *past* `-extra` (the `*_erl_flags` assemblers
/// place the user args after `-extra`, where `init:get_plain_arguments/0` hands
/// them to `elixir:start_cli/0`). So they never reach the erlexec classifier.
/// This pass runs on the post-`-extra` slice of the assembled flags (the exact
/// tokens the `:elixir` CLI receives via `init:get_plain_arguments/0`) and
/// mirrors the `bin/elixir` launcher's own argument grouping. For `iex` that
/// slice begins with the assembler's injected `--no-halt +iex` (both
/// passthrough). The dedicated Mix launcher, and the `elixir`/`iex -S mix`
/// compatibility path, evaluate `Mix.CLI.main()` followed by `--`; the
/// separator ends this scan before any task arguments.
///
/// ## Authority -- the `bin/elixir` argument scanner
///
/// `bin/elixir` (Elixir 1.19) groups each recognised flag by two counts, the
/// `C` (copy verbatim into the Elixir CLI arg stream) and `S` (shift: consume +
/// translate into an `erl` flag) accounting in its `while` loop:
///
/// ```text
///   +elixirc | +iex                                   C=1   (mode word, copied)
///   -v | --no-halt | --color | --no-color             C=1
///   -e -r -pr -pa -pz --eval --remsh --dot-iex --dbg  C=2   (flag + 1 value)
///   --rpc-eval                                         C=3   (flag + 2 values)
///   --hidden                                           S=1   -> erl -hidden
///   --logger-otp-reports | --logger-sasl-reports      S=2   -> erl -logger ...
///   --erl                                             S=2   -> erl <switches>
///   --cookie                                          S=2   -> erl -setcookie
///   --sname | --name                                  S=2   -> erl -sname/-name
///   --erl-config                                      S=2   -> erl -config
///   --vm-args                                         S=2   -> erl -args_file
///   --boot                                            S=2   -> erl -boot
///   --boot-var                                        S=3   -> erl -boot_var
///   --pipe-to                                         S=3   -> run_erl wrapper
///   *  (any other token)                              break -- script/`-S`
///                                                              tail, copied
///                                                              verbatim
/// ```
///
/// The `-S SCRIPT` form is NOT in `bin/elixir`'s case list: it falls to the `*)`
/// branch, which **breaks** the scan and copies the rest verbatim. `Kernel.CLI`
/// then matches `[~c"-S", h | t]` (`lib/elixir/lib/kernel/cli.ex:238`) and runs
/// the rest as the script + its args. So `-S` (and any script path) ends the
/// Elixir-level classification: everything after is task/script territory, the
/// Elixir analogue of `-extra`.
///
/// `iex` is `elixir --no-halt --erl "-user elixir" +iex "$@"` (`bin/iex`), so its
/// user flags (`--dot-iex`/`--remsh`/`--dbg`) are already in this table. `mix` is
/// an Elixir script whose body calls `Mix.CLI.main()`. DREAM evaluates that body
/// directly because every compatibility name points to one executable;
/// per-task Mix flags follow `--` and are out of scope here.
///
/// ## Support classes
///
/// - `passthrough`: forwarded to the `:elixir` CLI `.beam` DREAM consumes
///   (ADR 0012), which interprets it unchanged (`-e`, `-r`, `--no-halt`,
///   `--rpc-eval`, `+iex`, ...). The `--logger-*` switches translate to an erl
///   `-logger ...` pair forwarded to `init`.
/// - `supported`: translates to an `erl` flag DREAM honours directly or is
///   consumed by launcher composition before this classifier
///   (`--name`/`--sname`/`--cookie`/`--erl`/`--hidden`/`--erl-config`/
///   `--vm-args`/`--boot`/`--boot-var`/`--pipe-to`).
///
/// An unrecognised token ends the scan (the `*)` break) -- it is the script /
/// `-S` tail, never a gap, exactly as `bin/elixir` treats it.
fn check_elixir_cli_flag_support(tool: &str, user_args: &[String]) -> Result<(), DaemonError> {
    let mut i = 0;
    while i < user_args.len() {
        let tok = user_args[i].as_str();
        let Some((class, arity)) = elixir_cli_flag_class(tok) else {
            // The `*)` branch in bin/elixir: the first unrecognised token is the
            // script name / `-S` tail. Stop -- the rest is the Elixir CLI's job.
            break;
        };
        if class == CompatFlagSupport::RaiseNotYet {
            record_compat_flag_gap(tool, tok);
            return Err(DaemonError::usage(format!(
                "dream: {tool}: flag '{tok}' not yet supported"
            )));
        }
        // Consume the flag's value tokens positionally, the bin/elixir C/S model.
        // Clamp to the remaining args so a truncated final flag does not panic;
        // bin/elixir likewise just stops at end-of-argv.
        i += 1 + (arity - 1).min(user_args.len().saturating_sub(i + 1));
    }
    Ok(())
}

/// The support class and total token arity (the flag plus its values) for a
/// recognised Elixir/`iex`/`mix` CLI flag, or `None` for any other token (which
/// ends the Elixir-level scan -- the script / `-S` tail). The arities are the
/// `C`/`S` counts from `bin/elixir`'s argument scanner; see
/// [`check_elixir_cli_flag_support`] for the full table and citations.
fn elixir_cli_flag_class(tok: &str) -> Option<(CompatFlagSupport, usize)> {
    use CompatFlagSupport::{Passthrough, Supported};

    let entry = match tok {
        // C=1: copied verbatim into the Elixir CLI arg stream.
        "+elixirc" | "+iex" | "-v" | "--no-halt" | "--color" | "--no-color" => (Passthrough, 1),
        // C=2: flag + one value, copied verbatim.
        "-e" | "-r" | "-pr" | "-pa" | "-pz" | "--eval" | "--remsh" | "--dot-iex" | "--dbg" => {
            (Passthrough, 2)
        }
        // C=3: flag + two values (`NODE COMMAND`), copied verbatim.
        "--rpc-eval" => (Passthrough, 3),
        // S=2: translates to `erl -logger handle_*_reports BOOL`, forwarded to init.
        "--logger-otp-reports" | "--logger-sasl-reports" => (Passthrough, 2),
        // S=1: translates to `erl -hidden`, which DREAM honours.
        "--hidden" => (Supported, 1),
        // S=2: translate to an `erl` flag DREAM honours directly.
        "--erl" | "--cookie" | "--sname" | "--name" | "--erl-config" | "--vm-args" | "--boot" => {
            (Supported, 2)
        }
        // S=3: `--boot-var VAR VALUE` -> `erl -boot_var VAR VALUE`.
        "--boot-var" => (Supported, 3),
        // S=3: consumed by the Unix detached supervisor before VM assembly.
        // Keeping it supported here makes the classifier honest if a caller
        // presents the original launcher stream directly.
        "--pipe-to" => (Supported, 3),
        _ => return None,
    };
    Some(entry)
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    for reg in &report.app_env.unset {
        tracing::warn!(
            app = reg.app,
            key = reg.key,
            "native app-env accessor names an unset key"
        );
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    for reg in &report.app_env.deferred {
        tracing::warn!(
            app = reg.app,
            key = reg.key,
            "native app-env application is not loaded yet; validation deferred"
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
    let (expanded, batch_mode) = if args.erlexec_prepared {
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
    args.epmd_start_command = custom_epmd.filter(|_| frontend.epmd_mode != Some("external"));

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

    // Configuration descriptors are one-shot process resources. Read and
    // close them once, before any dry-run or runtime consumer inspects the
    // application environment, and keep the parsed value for the lifetime of
    // this VM. File-backed sources are prepared in the same pass so `-config`
    // and `-configfd` retain their exact interleaved command-line order.
    args.loaded_sys_config = Some(load_daemon_sys_configs(
        &args,
        release_layout.as_ref(),
        &bundle,
    )?);

    // 1b. Resolve VmConfig via B2's precedence chain. The mapping logic lives in
    //     dreamvm-config; the CLI only fills the override structs and calls
    //     `resolve` (thin-shell discipline). The release layout is passed so the
    //     discovered vm.args participates in the CliOverrides projection.
    let config = resolve_config(&args, release_layout.as_ref())?;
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
        && let Some(command) = args.epmd_start_command.as_deref()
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
    let resources = VmResourceSnapshot {
        atom_table: configured_atom_table(
            extract_atom_table_size(&args, pre_effective_vm_args),
            memory_limit,
        )?,
        memory_limit,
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
        collect_daemon_env_tuples(&args, release_layout.as_ref())?;
        println!("dreamvm daemon: config OK (--check), not starting");
        return Ok(EXIT_SUCCESS);
    }

    // 5. Boot the VM substrate + seed the env table, then run the node lifecycle
    //    on a tokio runtime until a shutdown signal arrives.
    //
    // `+A N` sets the tokio multi-thread worker count. The flag must be parsed
    // here -- before the runtime is built -- because tokio's `worker_threads`
    // must be supplied to the builder, not after construction. We parse only the
    // `+A` flag at this early stage; the full VmFlags application happens later
    // in `configure_vm_flags` once the scheduler is live.
    // Effective vm.args for pre-runtime flag extraction (same precedence rule
    // as the runtime path: CLI --vm-args wins; fall back to release layout).
    let async_threads = extract_async_threads(&args, pre_effective_vm_args);
    let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
    rt_builder.enable_all();
    if let Some(n) = async_threads {
        // `+A N` maps to tokio's async thread pool (the multi-thread runtime
        // workers). OTP's `+A` controls the async thread pool used for driver
        // I/O; DREAM uses tokio workers for the same purpose.
        //
        // OTP enforces a lower bound of 1 and an upper bound of 1024
        // (`erl_init.c::sys_init`). We follow the same bounds.
        let clamped = n.clamp(1, 1024);
        if clamped != n {
            tracing::warn!(
                requested = n,
                applied = clamped,
                "+A value clamped to the [1, 1024] range (OTP bounds)"
            );
        }
        rt_builder.worker_threads(clamped as usize);
        tracing::info!(
            worker_threads = clamped,
            "+A: tokio worker thread count set"
        );
    }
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

/// Own one node's scheduler lifecycle on a single, adequately-sized OS thread.
///
/// Boot actions drive the scheduler synchronously. The steady-state loop must
/// therefore remain on this same thread: a native fiber pins its coroutine to
/// the OS thread of its first poll, and moving the scheduler after boot would
/// move an already-started coroutine. Tokio's worker threads remain available
/// for I/O and shutdown coordination while this thread drives BEAM reductions.
fn run_node_on_scheduler_thread(
    runtime: tokio::runtime::Runtime,
    args: DaemonArgs,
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
            let result = runtime.block_on(run_node(
                args,
                config,
                release_layout,
                panic_capture,
                composition,
                resources,
            ));

            // Fatal-boot teardown. A boot-apply failure (e.g. `dreamvm elixir`
            // with no Elixir install -> `elixir:start_cli/0` undef) can leave
            // detached receive timers sleeping. Dropping the runtime advances
            // its shutting-down time driver and can make those timer tasks
            // panic. The process is about to exit, so skip Runtime::drop on this
            // path; the OS reclaims its workers with the process.
            if result.is_err() {
                std::mem::forget(runtime);
            }
            result
        })
        .map_err(|e| DaemonError::load(format!("failed to spawn scheduler thread: {e}")))?;

    match run_thread.join() {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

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
fn resolve_release_layout(args: &DaemonArgs) -> Option<crate::release_layout::ReleaseLayout> {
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
fn apply_release_layout_defaults(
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
        .chunks_exact(2)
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
fn prepare_release_runtime_config(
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

fn effective_beam_environment_value(args: &DaemonArgs, name: &str) -> Option<std::ffi::OsString> {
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

fn set_beam_environment_assignment(args: &mut DaemonArgs, name: &str, value: String) {
    args.beam_env_set.retain(|assignment| {
        assignment
            .split_once('=')
            .is_none_or(|(key, _)| key != name)
    });
    args.beam_env_set.push(format!("{name}={value}"));
}

/// Add release variables whose defaults depend on resolved VM settings.
fn apply_resolved_release_environment(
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

fn prepend_missing_beam_environment_defaults(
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
fn resolve_config(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<VmConfig, DaemonError> {
    // Effective vm.args path: CLI `--vm-args` wins (highest precedence); absent
    // -> release-discovered vm.args (when a layout was found). This is threaded
    // into `projected_vm_args` and `collect_vm_args_flags` so the release
    // vm.args participates in the OTP-flag projection and `+P`/`+e` parsing.
    let effective_vm_args: Option<&Path> = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.map(|l| l.vm_args.as_path()));

    let mut file = load_dream_toml(args.config.as_deref())?;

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
        Some(s) => match dreamvm_config::EpmdMode::parse_mode(s) {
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
        let fmt = dreamvm_config::CrashdumpFormat::parse(s);
        if fmt.is_none() {
            eprintln!(
                "warning: unknown --crashdump-format value {s:?}; \
                 expected text|cbor|both; using default (both)"
            );
        }
        fmt
    });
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
        file.logging.level = effective_otp_logger_level(args, release_layout, effective_vm_args)?;
    }

    let mut config = resolve(&cli, &env, &file, &vm_flags);
    // `epmd_module` is an OTP vm.args/init argument rather than a DREAM config
    // rung. Preserve the complete source order (vm.args first, inline flags
    // second) and resolve its two accepted spellings exactly once here so both
    // ordinary distribution and the early `-master` boundary see the same
    // effective module.
    let mut epmd_args = erly_config::VmArgs { flags: Vec::new() };
    if let Some(path) = effective_vm_args {
        epmd_args.flags.extend(read_vm_args(path)?.flags);
    }
    if !args.erl_flags.is_empty() {
        epmd_args
            .flags
            .extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }
    config.dist.epmd_module = dreamvm_config::resolve_epmd_module(&epmd_args)
        .map_err(|error| DaemonError::usage(error.to_string()))?;
    validate_logging_level(&config.logging.level)?;
    Ok(config)
}

const LOGGING_LEVELS: &str = "emergency|alert|critical|error|warning|notice|info|debug|all|none";

fn validate_logging_level(level: &str) -> Result<(), DaemonError> {
    if dreamvm_logging::Threshold::from_atom_name(level).is_some() {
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
fn effective_otp_logger_level(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    effective_vm_args: Option<&Path>,
) -> Result<Option<String>, DaemonError> {
    let mut effective = effective_sys_config_logger_level(args, release_layout)?;

    if let Some(path) = effective_vm_args {
        effective = command_logger_level(&read_vm_args(path)?, "vm.args")?.or(effective);
    }
    if !args.erl_flags.is_empty() {
        effective = command_logger_level(
            &erl_flags_to_vm_args(&args.erl_flags),
            "inline Erlang flags",
        )?
        .or(effective);
    }

    Ok(effective)
}

/// Extract the last effective `logger_level` from `-kernel` application
/// environment arguments. Values use Erlang term syntax, just as OTP's
/// `application_controller:make_term/1` does.
fn command_logger_level(
    args: &erly_config::VmArgs,
    display: &str,
) -> Result<Option<String>, DaemonError> {
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    let raw = args
        .flags_named("-kernel")
        .filter_map(|flag| {
            flag.args
                .chunks_exact(2)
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
    let parsed = erly_config::parse_sys_config(source.as_bytes()).map_err(|error| {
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
            if dreamvm_logging::Threshold::from_atom_name(level.as_str()).is_some() =>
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
fn effective_sys_config_logger_level(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Option<String>, DaemonError> {
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    let fallback;
    let configs = if let Some(configs) = args.loaded_sys_config.as_deref() {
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
            if dreamvm_logging::Threshold::from_atom_name(level.as_str()).is_some() =>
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
/// scheduler is built). The same flags are re-parsed later by
/// `configure_vm_flags` for live wiring; parsing twice is cheap and avoids
/// threading a `VmFlags` through every intermediate caller.
fn collect_vm_args_flags(
    args: &DaemonArgs,
    vm_args_path: Option<&Path>,
) -> Result<VmFlags, DaemonError> {
    use dreamvm_config::{parse_scheduler_arg, parse_vm_flags_checked};

    let mut collected: Vec<erly_config::VmFlag> = Vec::new();

    if let Some(path) = vm_args_path
        && let Ok(parsed) = read_vm_args(path)
    {
        collected.extend(parsed.flags);
    }
    if !args.erl_flags.is_empty() {
        collected.extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }

    // `+S` is a startup topology contract, not an advisory tuning flag. OTP
    // aborts startup for a missing or malformed value; do the same before the
    // general unknown-flag warning path can silently fall back to defaults.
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
    }

    let synthetic = erly_config::VmArgs { flags: collected };
    let (vm_flags, _) = parse_vm_flags_checked(&synthetic)
        .map_err(|error| DaemonError::usage(error.to_string()))?;
    Ok(vm_flags)
}

/// Load the `dream.toml`, honouring `--config` then default-discovering a
/// `dream.toml` in the current directory. A malformed file is a loud usage
/// error (operator-facing dev tooling: fail fast with a clear diagnostic).
fn load_dream_toml(explicit: Option<&Path>) -> Result<DreamToml, DaemonError> {
    let path = match explicit {
        Some(p) => Some(p.to_path_buf()),
        None => {
            let default = PathBuf::from("dream.toml");
            default.is_file().then_some(default)
        }
    };
    match path {
        Some(p) => {
            let text = std::fs::read_to_string(&p)
                .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", p.display())))?;
            DreamToml::parse(&text).map_err(|e| DaemonError::usage(format!("{}: {e}", p.display())))
        }
        None => Ok(DreamToml::default()),
    }
}

/// Parse the forward-compat OTP flags (a `--vm-args` file plus any inline
/// trailing `-- -name ...` tokens) and project them through B2's
/// `CliOverrides::from_vm_args`. The inline flags layer over the file (inline
/// wins) at the same CLI precedence rung.
///
/// `vm_args_path` is the effective vm.args path: `args.vm_args` (CLI explicit)
/// or a release-discovered fallback, computed by the caller. Passing `None`
/// means no vm.args file (inline erl_flags only).
fn projected_vm_args(
    args: &DaemonArgs,
    vm_args_path: Option<&Path>,
) -> Result<CliOverrides, DaemonError> {
    let mut overrides = CliOverrides::default();

    if let Some(path) = vm_args_path {
        // Use the recursive reader so -args_file chains inside the file are
        // followed (with cycle detection).
        let parsed = read_vm_args(path)?;
        // Validate -mode before projecting: an unrecognised value is a loud
        // usage error (operator typo must not silently fall back to Interactive).
        validate_mode_flag(&parsed)
            .map_err(|e| DaemonError::usage(format!("vm.args -mode: {e}")))?;
        overrides = CliOverrides::from_vm_args(&parsed);
    }

    if !args.erl_flags.is_empty() {
        // The trailing argv tokens are command-line flags, not a vm.args file:
        // group `-flag val...` runs into the typed model directly (the lossy
        // text round-trip cannot represent values with embedded newlines).
        let parsed = erl_flags_to_vm_args(&args.erl_flags);
        // Validate -mode in the inline flags too.
        validate_mode_flag(&parsed)
            .map_err(|e| DaemonError::usage(format!("erl flags -mode: {e}")))?;
        // Inline flags win over the file: project then merge over.
        overrides = CliOverrides::from_vm_args(&parsed).merge_over(overrides);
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
fn read_vm_args(path: &Path) -> Result<erly_config::VmArgs, DaemonError> {
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    read_vm_args_recursive(path, &mut seen)
}

fn read_vm_args_recursive(
    path: &Path,
    seen: &mut std::collections::HashSet<PathBuf>,
) -> Result<erly_config::VmArgs, DaemonError> {
    use erly_config::{VmArgs, VmFlag, parse_vm_args};

    // Canonicalise so symlinks and `..` segments don't fool the cycle check.
    let canonical = path
        .canonicalize()
        .map_err(|e| DaemonError::usage(format!("cannot resolve {}: {e}", path.display())))?;

    if !seen.insert(canonical.clone()) {
        return Err(DaemonError::usage(format!(
            "-args_file cycle detected: {} is already in the include chain (canonical: {})",
            path.display(),
            canonical.display()
        )));
    }

    let bytes = std::fs::read(path)
        .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", path.display())))?;
    let parsed = parse_vm_args(&bytes)
        .map_err(|e| DaemonError::usage(format!("{}: {e}", path.display())))?;

    // Splice in any nested -args_file directives at the point they appear.
    let mut flags: Vec<VmFlag> = Vec::new();

    for flag in parsed.flags {
        if flag.name == "-args_file" {
            // The first argument is the nested file path.
            let nested_path_str = flag.args.first().ok_or_else(|| {
                DaemonError::usage(format!(
                    "{}: -args_file requires a path argument (line {})",
                    path.display(),
                    flag.line
                ))
            })?;
            let nested_path = PathBuf::from(nested_path_str);

            let nested = read_vm_args_recursive(&nested_path, seen)?;
            flags.extend(nested.flags);
        } else {
            flags.push(flag);
        }
    }

    // Remove the canonical path from `seen` after processing so it can be
    // included again at a different point in the tree (OTP's behaviour;
    // only *recursive* cycles are an error, not diamond-shaped includes).
    seen.remove(&canonical);

    Ok(VmArgs { flags })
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
fn erl_flags_to_vm_args(tokens: &[String]) -> erly_config::VmArgs {
    use erly_config::{VmArgs, VmFlag};

    let mut flags: Vec<VmFlag> = Vec::new();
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
            // an ordinary init flag.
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
        }
        // A leading value with no preceding flag is ignored (malformed input;
        // OTP has no place to put it either).
    }
    VmArgs { flags }
}

/// Build a [`DistTlsConfig`] from B2's parsed [`DistTlsParams`].
///
/// This is the C5 seam: B2 carries the cert/key/CA PEM paths + verify posture
/// forward as plain data (it does not depend on `dreamvm-distribution`), and
/// the daemon -- an L9 consumer that legitimately depends on both -- constructs
/// the transport config here and threads it into `DreamNode::with_tls`.
fn build_tls_config(params: &DistTlsParams) -> DistTlsConfig {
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
fn resolve_missing_cookie(mode: CookieMode) -> Result<String, DaemonError> {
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
                "no ~/.erlang.cookie found; proceeding with empty cookie -- \
                 distribution will reject all connections from peers with a real cookie set \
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
fn resolve_bad_perm_cookie(mode: u32, cookie_mode: CookieMode) -> Result<String, DaemonError> {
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

/// Warn loudly if the resolved distribution cookie is empty.
///
/// An empty cookie means distribution authentication is effectively disabled:
/// DREAM will accept any connection from any peer, and connect to any peer
/// regardless of their cookie. This is a security hazard for any networked
/// deployment and an operational footgun even in development (spurious cluster
/// formation with unrelated nodes on the same LAN).
///
/// Called unconditionally after cookie resolution in `run_node`, regardless of
/// how the empty cookie was reached. This covers:
///
///   - Explicit `--cookie ""` / `DREAM_COOKIE=""` / `dream.toml cookie = ""`
///     (the `Some(explicit)` arm of the resolution match does not warn).
///   - `cookie_mode = warn_if_missing` with no `~/.erlang.cookie` present
///     (`resolve_missing_cookie` already emits a specific warning; this one
///     fires as a second, louder post-resolution signal).
///
/// OTP's `auth.erl:get_cookie/0` never returns an empty string in normal
/// operation: it either returns the cookie atom from `-setcookie`, the one
/// read from `~/.erlang.cookie`, or the `nocookie` atom (when `-nocookie` is
/// passed). DREAM maps `nocookie` to the empty string internally; this warning
/// makes that mapping visible to the operator.
///
/// Returns `true` if a warning was emitted (used by unit tests to verify the
/// code path is taken without log capture).
fn warn_if_empty_cookie(cookie: &str) -> bool {
    if cookie.is_empty() {
        tracing::warn!(
            "distribution cookie is empty -- authentication is open; \
             any peer can connect regardless of their cookie. \
             Supply --cookie, set DREAM_COOKIE, add 'cookie = \"...\"' to dream.toml, \
             or ensure ~/.erlang.cookie exists and is readable."
        );
        true
    } else {
        false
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
fn print_banner(config: &VmConfig) {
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
async fn acquire_epmd(mode: EpmdMode, epmd_addr: SocketAddr) -> Result<EpmdLease, DaemonError> {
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
fn start_custom_epmd(command: &str) -> Result<(), DaemonError> {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SchedulerCounts {
    total: usize,
    online: usize,
}

/// Resolve the effective BEAM scheduler counts (`+S N:M`) for the
/// non-distributed daemon.
///
/// Precedence (highest wins):
/// 1. An explicit `+S` value on the command line.
/// 2. The `DREAM_SCHEDULERS` environment variable (an integer).
/// 3. The production default: `std::thread::available_parallelism()` (CPU
///    cores), matching C BEAM. If the OS cannot report parallelism, fall
///    back to 1.
///
/// A zero half selects its host default and a negative half subtracts from that
/// default. The resolved values must be in `1..=1024`, with online <= total;
/// invalid topology is a startup usage error rather than a silent clamp.
///
/// ## Test-build pin (fork-bomb guard)
///
/// At the production default (cores), a full `cargo test --workspace` would
/// boot ~90 daemon-spawn test binaries CONCURRENTLY, each a cores-thread VM ->
/// thousands of threads -> the test host SIGKILLs them (exit 144, OOM/CPU cap).
/// The cross-scheduler correctness paths only need N>1, not N=cores, so for a
/// DEBUG build (which is what `cargo test` spawns -- production daemons are
/// release builds) with neither `+S` nor `DREAM_SCHEDULERS` set, the default is
/// pinned to a MODEST `DEBUG_TEST_PIN` (2). This still exercises the
/// cross-scheduler routing the K-A 5/5b/5c/5d fixes target, without the
/// fork-bomb. It does NOT change the production (release) default, which stays
/// N=cores.
///
/// The reporting guard test needs to observe the real cores default, so
/// it sets `DREAM_SCHEDULERS_NO_TEST_PIN=1` to opt OUT of the debug pin (the
/// pin is the ONLY thing that env disables; the explicit-`+S` and
/// `DREAM_SCHEDULERS` precedence is unaffected).
fn resolve_scheduler_counts(
    scheduler_count: Option<i32>,
    scheduler_online_count: Option<i32>,
) -> Result<SchedulerCounts, DaemonError> {
    /// Modest N>1 default for unconfigured DEBUG (test) builds: enough to
    /// exercise the cross-scheduler paths, small enough to not fork-bomb a
    /// concurrent `cargo test --workspace`.
    const DEBUG_TEST_PIN: usize = 2;

    let env_count = std::env::var("DREAM_SCHEDULERS")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok());
    // Debug builds (cargo test) pin to a modest N>1 unless the caller opts out
    // -- the guard test sets DREAM_SCHEDULERS_NO_TEST_PIN to see the real
    // cores default. Release (production) builds always use cores.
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

    let total = resolve_half("scheduler", total_spec)?;
    // OTP's bare `+S N` keeps the current/default online count, capped by the
    // new total. An explicit M (including zero or a negative offset) resolves
    // independently against the host's default online count.
    let online = match scheduler_online_count {
        Some(spec) => resolve_half("online scheduler", Some(spec))?,
        None => host_default.min(total),
    };
    if online > total {
        return Err(DaemonError::usage(format!(
            "+S: online scheduler count ({online}) cannot exceed total schedulers ({total})"
        )));
    }

    Ok(SchedulerCounts { total, online })
}

fn build_beam_environment(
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
fn expose_self_tool_commands(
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
    dreamvm_host_runtime::install_child_commands(environment, &policy, mode == BeamEnvMode::Inherit)
        .map_err(|error| error.to_string())
}

fn validate_beam_environment_assignments(assignments: &[String]) -> Result<(), DaemonError> {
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

/// Resolve the cookie used by one statically named configured node.
///
/// This is shared by the ordinary post-boot distribution start and the narrow
/// `-master` pre-boot start. Both paths must authenticate with the same cookie
/// because the boot-time file/user connection becomes the long-running
/// distribution service.
fn resolve_configured_cookie(config: &VmConfig) -> Result<String, DaemonError> {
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
    warn_if_empty_cookie(&cookie);
    Ok(cookie)
}

/// Publish the resolved EPMD port through `init:get_argument(epmd_port)`.
fn seed_epmd_port_init_arg(scheduler: &mut Scheduler, epmd_addr: SocketAddr) {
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

/// Start the configured native transport for a statically named node.
///
/// Ordinary named launches call this after the OTP boot, preserving their
/// established ordering. A valid `-master` launch calls the same helper before
/// the boot script because OTP's `file_server` and `user_sup` synchronously RPC
/// to the master while `kernel` starts. The returned runtime is retained and
/// reused by the normal sync/start/serve phases; no second transport is built.
#[cfg(feature = "term-heap-kernel-migration")]
fn install_selected_pg_runtime(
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

async fn start_static_configured_distribution(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    config: &VmConfig,
    node_name: &str,
) -> Result<DistributionRuntime, DaemonError> {
    let cookie = resolve_configured_cookie(config)?;
    let vm_regs = scheduler.vm_registries();
    dreamvm_bif_erlang::lifecycle::seed_default_cookie(&vm_regs, &cookie);
    dreamvm_bif_erlang::lifecycle::seed_node_alive(&vm_regs, true);
    dreamvm_bif_erlang::lifecycle::seed_live_node(&vm_regs, node_name);
    // The name domain this incarnation is actually running under, so
    // `net_kernel:longnames/0` and `net_kernel:get_state/0` agree. See
    // `lifecycle::seed_node_name_domain`.
    dreamvm_bif_erlang::lifecycle::seed_node_name_domain(
        &vm_regs,
        Some(config.node_name_mode.is_long()),
    );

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

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(node_name)
            .map_err(|error| DaemonError::usage(format!("invalid node configuration: {error}")))?,
        &cookie,
        scheduler.arc_atom_table(),
        epmd_addr,
        scheduler.vm_identity_domain().clone(),
    )
    .map_err(|error| DaemonError::usage(format!("invalid node configuration: {error}")))?
    .with_io_accounting(scheduler.io_accounting())
    .with_visibility(true)
    .with_erl_dist_port(config.dist.erl_dist_port)
    .with_epmd_module(Some(config.dist.effective_epmd_module()))
    .with_native_callback_handle(scheduler.native_callback_handle())
    .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit())
    // Outgoing handshakes read the VM cookie store at dial time, so
    // `erlang:set_cookie/{1,2}` reaches the wire (OTP's `auth:get_cookie(Node)`
    // per handshake) instead of being pinned to the boot cookie.
    .with_cookie_resolver(Arc::new(dreamvm_node::VmCookieResolver::new(Arc::clone(
        &vm_regs,
    ))));
    if let Some(tls_params) = &config.dist.tls {
        node = node.with_tls(build_tls_config(tls_params));
    }

    install_native_net_kernel_host(scheduler, node_name, config.node_name_mode.is_long());

    let port = config
        .dist
        .erl_dist_port
        .or(args.listen_port)
        .or(config.dist.port_range.map(|(low, _)| low))
        .unwrap_or(0);
    let listen_addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listen_result = if node.uses_custom_epmd_module() && config.dist.erl_dist_port.is_none() {
        pump_scheduler_until(scheduler, node.listen(listen_addr)).await
    } else {
        node.listen(listen_addr).await
    };
    let bound =
        listen_result.map_err(|error| DaemonError::load(format!("dist listen failed: {error}")))?;
    let creation = node.node_creation();
    dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, creation);
    #[cfg(feature = "term-heap-kernel-migration")]
    install_selected_pg_runtime(scheduler, &mut node)?;

    if config.dist.erl_dist_port.is_some() {
        daemon_note!(
            "dreamvm daemon: {node_name} listening on dist port {bound} \
             (ERL_DIST_PORT={port}; EPMD bypassed -- peers connect directly)"
        );
    } else {
        let epmd_kind = if epmd
            .as_ref()
            .is_some_and(|lease| lease.ownership() == EpmdOwnership::Embedded)
        {
            "embedded EPMD"
        } else {
            "external EPMD"
        };
        daemon_note!(
            "dreamvm daemon: {node_name} listening on dist port {bound}, \
             registered with {epmd_kind} at {epmd_addr}"
        );
    }

    Ok(DistributionRuntime::new(node, epmd))
}

async fn start_dynamic_remsh_distribution(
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
    let mut node = DreamNode::dynamic_with_epmd_in_domain(
        host,
        &cookie,
        scheduler.arc_atom_table(),
        configured_epmd_addr,
        scheduler.vm_identity_domain().clone(),
    )
    .map_err(|error| DaemonError::usage(format!("invalid dynamic node configuration: {error}")))?
    .with_io_accounting(scheduler.io_accounting())
    .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit());
    if let Some(tls_params) = &config.dist.tls {
        node = node.with_tls(build_tls_config(tls_params));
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
    dreamvm_bif_erlang::lifecycle::seed_default_cookie(&vm_regs, &cookie);
    dreamvm_bif_erlang::lifecycle::seed_node_alive(&vm_regs, true);
    dreamvm_bif_erlang::lifecycle::seed_dynamic_node_name(&vm_regs, true);
    dreamvm_bif_erlang::lifecycle::seed_live_node(&vm_regs, &node_name);
    dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, creation);
    // A peer-named remote-shell client takes its name domain from the target,
    // not from its own flags. Keep the init-flag fallback rather than seeding
    // an unmeasured long-name answer here.
    install_native_net_kernel_host(scheduler, &node_name, false);
    #[cfg(feature = "term-heap-kernel-migration")]
    install_selected_pg_runtime(scheduler, &mut node)?;
    daemon_note!(
        "dreamvm daemon: remote shell connected to {target} as hidden dynamic node {node_name}"
    );
    Ok((DistributionRuntime::new(node, None), node_name))
}

/// Boot the scheduler + node and run the lifecycle until a shutdown signal.
async fn run_node(
    args: DaemonArgs,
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
        // qualified from the kernel hostname alone and booted `n@mizu`, which
        // is not even a qualified name -- a short host part under the long
        // domain.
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
        Some(dreamvm_jit_cranelift::native_code_service_factory().build(plan))
    });
    let mut scheduler = match native_code_service {
        Some(service) => Scheduler::with_environment_and_native_code_service(
            atom_table,
            bif_table,
            environment,
            service,
        ),
        None => Scheduler::with_environment(atom_table, bif_table, environment),
    };
    scheduler.configure_blocking_pool_size(Some(BLOCKING_POOL_SIZE));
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
    let mut env_tuples = collect_daemon_env_tuples(&args, release_layout.as_ref())?;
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
    configure_code_path(&mut scheduler, &args, &config, effective_vm_args, &bundle)?;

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
    let mut deferred_remsh = configure_init_args(
        &mut scheduler,
        &args,
        effective_vm_args,
        may_own_native_dist,
        config.node.as_ref().map(|_| config.node_name_mode),
    )?;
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

    // L3: wire `kernel, error_logger_format_depth` from the effective sys.config
    // into the `dreamvm-logging` backend so `error_logger:get_format_depth/0`
    // reports the configured value (the BIF applies OTP's `max(10, _)` clamp).
    // `None` keeps the OTP default `unlimited`.
    // OTP source: `lib/kernel/src/error_logger.erl::get_format_depth/0`.
    let raw_format_depth = extract_format_depth_config(&args, release_layout.as_ref());
    let format_depth = raw_format_depth
        .as_ref()
        .map(|value| dreamvm_etf::etf_to_dream(value, scheduler.atom_table()))
        .transpose()
        .map_err(|error| {
            DaemonError::load(format!(
                "cannot import kernel.error_logger_format_depth: {error}"
            ))
        })?;
    scheduler
        .vm_settings()
        .set_format_depth_term(format_depth.as_ref());
    if let Some(value) = raw_format_depth {
        tracing::info!(
            error_logger_format_depth = ?value,
            "error_logger_format_depth configured from sys.config"
        );
    }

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

    if let Some(ref command) = config.heart_command {
        tracing::info!(
            heart_command = %command,
            "HEART_COMMAND read at startup; heart watchdog support is not implemented yet"
        );
    }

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
        tokio::spawn(async move {
            if let Err(e) = serve_health_probe(bind_addr, ready_clone).await {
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
        tokio::spawn(async move {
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
    if args.shell && args.eval_erlangrc {
        scheduler.arm_interactive_init_started_gate();
    }

    // v0.8 (the reachability unblock): install the native child-spawn seam, which
    // is what makes `dreamvm:spawn_native/2,3` -- and so every native-process
    // substrate behind it (the gen_server / supervisor / async / thread homes) --
    // reachable from BEAM code running in THIS daemon. Without it the substrates
    // exist only for the Rust embedding API's own in-process Scheduler, and an
    // Elixir app deployed here cannot put a Rust process in its supervision tree
    // at all. The BIF answers `{error, notsup}` when this install has not run.
    //
    // It MUST precede `run_boot_script` / `run_start_apps`, and that ordering is
    // load-bearing rather than tidy: an application's supervision tree is started
    // BY those calls, and a native child spec (`{:dreamvm, :spawn_native, ...}`)
    // is evaluated during the supervisor's own init. Installed after them, the
    // seam exists but every supervised native child has already failed with
    // `notsup` and taken its application down with it -- which is precisely what
    // the Tokenboard acceptance demo hit. Supervision from the Elixir tree is the
    // seam's PRIMARY consumer, so "installed at boot" has to mean "installed
    // before BEAM code runs", not merely "before the daemon serves traffic".
    //
    // Unlike the native HOSTS installed further below (file_server_2, erpc, io,
    // code_server, global), this install spawns no process and registers no name
    // it only sets an `Arc<dyn NativeSpawner>` hook on ProcessState, so
    // it has no dependency on the kernel applications being up and nothing to
    // gain from waiting.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    dreamvm_host_runtime::install_native_spawner(
        &mut scheduler,
        &tokio::runtime::Handle::current(),
    );

    // OTP's `-master` boot is distribution-dependent before `kernel` can
    // finish. `kernel:init/1` deliberately starts its master-mode file server
    // after the distribution children, then both `file_server` and `user_sup`
    // synchronously call `rpc:call(Master, erlang, whereis, ...)`. DREAM owns
    // the transport natively (the `-name`/`-sname` trigger is withheld from
    // OTP), so bring up that configured transport now and retain it through the
    // ordinary post-boot serve path. Each synchronous boot-executor batch
    // attaches the progress hook that services it before every scheduler slot.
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
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut node_name = config.node.clone().or_else(|| {
        dynamic_host
            .as_ref()
            .map(|host| format!("undefined@{host}"))
    });
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let node_name = config.node.clone().or_else(|| {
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
        Some(distribution)
    } else {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            if let (Some(host), Some(target)) = (dynamic_host.as_deref(), dynamic_target.as_deref())
            {
                let (distribution, assigned_name) =
                    start_dynamic_remsh_distribution(&mut scheduler, &config, host, target).await?;
                node_name = Some(assigned_name);
                Some(distribution)
            } else if let Some(name) = node_name.as_deref() {
                if config.dist.erl_dist_port.is_none()
                    && config.dist.effective_epmd_module() != "erl_epmd"
                {
                    return Err(DaemonError::usage(format!(
                        "selected pg startup with custom BEAM epmd_module {} is not \
                         supported: pg must bind its final node identity before the \
                         OTP boot script can invoke pg; use erl_epmd or ERL_DIST_PORT",
                        config.dist.effective_epmd_module()
                    )));
                }
                Some(
                    start_static_configured_distribution(&mut scheduler, &args, &config, name)
                        .await?,
                )
            } else {
                None
            }
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            None
        }
    };

    // `init` first, because every application master started below decides once
    // and for all what to relay its io_requests to and never revisits it. See
    // `register_init_relay`.
    register_init_relay(&mut scheduler, early_distribution.as_mut())?;

    // ADR 0012: the OTP path is canonical. Drive the `.boot`-script executor
    // when a boot file is configured; otherwise continue with lazy-load-only.
    let boot_script_ran = args.boot.is_some();
    run_boot_script(
        &mut scheduler,
        &args,
        &config,
        &env_tuples,
        &bundle,
        early_distribution.as_mut(),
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
    // post-`wait_sync_nodes` call below). On a non-distributed node this list is
    // always empty and boot is byte-identical to the pre-R5b path.
    let deferred_distributed_apps = run_start_apps(
        &mut scheduler,
        &args,
        &config,
        boot_script_ran,
        &env_tuples,
        native_dist_owns,
        early_distribution.as_mut(),
    )?;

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
    // reads the `user` entry, which was never touched. The condition repeats
    // `configure_init_args`' -- an operator's OWN `-nouser` must survive, and
    // only the appended occurrence is popped.
    if defers_custom_user_start(custom_user_mod(&scheduler).as_deref()) {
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
    // Seed the configured cookie (`-setcookie` / `ERL_COOKIE` / `dream.toml`)
    // into the cookie store now, BEFORE the shim runs, so an on-demand
    // `net_kernel:start` from a boot-eval expression authenticates with it --
    // matching OTP, which remembers `-setcookie` and applies it when
    // `net_kernel:start` brings distribution up. This does NOT change
    // `erlang:get_cookie/0`, which still returns `nocookie` until `is_alive`
    // flips (it is gated on `is_alive_override`), so a pre-dist node is
    // unchanged. Only when explicitly configured; absent, the on-demand bring-up
    // falls back to `~/.erlang.cookie` (then a minted default), matching a
    // cookieless node. Idempotent with the daemon's own cookie seed on the
    // distributed path (same value).
    if let Some(explicit_cookie) = config.cookie.as_deref() {
        dreamvm_bif_erlang::lifecycle::seed_default_cookie(
            &scheduler.vm_registries(),
            explicit_cookie,
        );
    }

    // .erlang startup file: OTP's default boot script evaluates
    // `{apply, {c, erlangrc, []}}` during `do_boot`, BEFORE `init:start_em/1`
    // runs the `-s`/`-eval`/`-run` MFAs. Mirror that ordering here -- dispatch
    // `c:erlangrc/0` NOW, before the erl-shim below, so a `-eval` MFA observes
    // any state `.erlang` set. Gated on `eval_erlangrc` (set only by the
    // `dreamvm erl` default-boot path -- see the field doc): the OTP-tool
    // launchers and explicit-`-boot` runs own their own erlangrc decision. The
    // distributed path runs this before the deferred concurrent shim too;
    // `.erlang` does not depend on distribution.
    if args.eval_erlangrc {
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
            scheduler.complete_interactive_init_started_gate();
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
    let scheduler_counts = resolve_scheduler_counts(
        config.scheduler.scheduler_count,
        config.scheduler.scheduler_online_count,
    )?;
    let (scheduler, shim_exit, shim_siblings) = if !native_dist_owns {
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
        shim_siblings.shutdown();
        boot_sigterm_watch.abort();
        return Ok(exit_code);
    }

    // OTP `-user <Mod>`: start `<Mod>:start/0` as the `user` process now -- after
    // the early kernel-io bring-up and the erl-shim flags, so a custom user
    // process that opens a `{fd, 0, 1}` control port (peer's stdio io_server)
    // has its handshake write flushed by the upcoming serve loop. The default
    // `dreamvm_user_io` `user` was already registered in
    // `register_kernel_io_processes`; this runs only for a non-default `-user`.
    //
    // ONLY on the non-distributed path. A DEFAULT-DISTRIBUTION peer child
    // (`peer:start(#{name => ...})` with no `connection` option) runs its
    // `-user peer` process through a SYNCHRONOUS `gen_server:call(OriginProcess,
    // {starting, node()})` over dist -- which cannot complete until the daemon
    // serve loop (`run_until_signal`) is live to dial the origin (the call's
    // `monitor` parks a BEAM-triggered connect), flush the gen_call send, and
    // deliver the reply. Pumping it to completion here, before dist is even
    // bound, deadlocks (the origin observes `{'EXIT', timeout}`). On the
    // distributed path the start is therefore DEFERRED and spawned concurrently
    // with the serve loop below (`spawn_custom_user_process_concurrent`, after
    // the dist listener + sync_nodes barrier). The non-distributed standard_io
    // peer (`peer:start(#{connection => standard_io})`, no node name) has no
    // dist dependency, so it stays on the byte-identical synchronous path here.
    if !native_dist_owns && let Some(user_mod) = custom_user_mod(&scheduler) {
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

    // K-C C-1: install the erpc spawn-request host as an INERT, registered
    // presence. It is supervised + driven but wires NOTHING onto the scheduler's
    // dist drain, so inbound `erpc:call` (a `DOP_SPAWN_REQUEST` of
    // `erpc:execute_call/4`) keeps being served BEAM-natively -- the host cannot
    // intercept-and-fail any MFA. See `install_erpc_host`.
    install_native_erpc_host(&mut scheduler);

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
        // Arc<Environment>; the distributed path stays N=1 (the DistInboxRouter
        // N-shard fan-out is the documented follow-on). See ADR 0014 /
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
    #[cfg(feature = "term-heap-kernel-migration")]
    let _ = node_name;

    // K-A: the distributed path stays N=1 (the shim was run single-threaded, so
    // `shim_siblings` is inert here). Wind it down explicitly so the binding is
    // consumed on this path too -- a no-op for the empty handle.
    #[cfg(feature = "test-observability")]
    shim_siblings.shutdown(&mut Vec::new());
    #[cfg(not(feature = "test-observability"))]
    shim_siblings.shutdown();

    // B-DIST: qualify a bare node name (`-sname x` / a short `--name x`) into the
    // `name@host` form the native `DreamNode` requires. OTP's `net_kernel`
    // qualifies a short `-sname` name with the local short hostname and a long
    // `-name` name with the FQDN (`lib/kernel/src/net_kernel.erl::create_name/3`
    // via `inet:gethostname/0`). The daemon's `--name dnode@host` path is already
    // fully qualified, so this is a no-op there; only the erl-mode `-sname`/short
    // path needs it. A name that already contains `@` is left untouched.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let node_name = if node_name.contains('@') {
        node_name
    } else {
        let host = local_hostname_for_node(config.node_name_mode);
        let qualified = format!("{node_name}@{host}");
        daemon_note!("dreamvm daemon: qualified node name {node_name} -> {qualified}");
        qualified
    };

    #[cfg(feature = "term-heap-kernel-migration")]
    let mut distribution = early_distribution
        .take()
        .expect("selected named startup installs distribution before BEAM boot");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut distribution = if let Some(distribution) = early_distribution.take() {
        debug_assert!(!dynamic_remsh, "-master selects an explicit user relay");
        distribution
    } else if let (Some(host), Some(target)) = (dynamic_host.as_deref(), dynamic_target.as_deref())
    {
        let (distribution, _assigned_name) =
            start_dynamic_remsh_distribution(&mut scheduler, &config, host, target).await?;
        distribution
    } else {
        start_static_configured_distribution(&mut scheduler, &args, &config, &node_name).await?
    };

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

    // kernel sync_nodes (#co-3): block until mandatory peers are connected (or
    // timeout fires). This mirrors `kernel_config:sync_nodes/0` in OTP
    // (`lib/kernel/src/kernel_config.erl`, lines 96-158, OTP 27): the kernel
    // application reads `sync_nodes_mandatory` + `sync_nodes_optional` +
    // `sync_nodes_timeout` from its env and blocks `kernel_config:init/1`
    // until the mandatory peers are visible or the timeout fires with
    // `{error, {mandatory_nodes_down, Nodes}}`. DREAM mirrors this in Rust
    // at the daemon boot path, after the dist listener is bound so the node
    // is reachable (peers dialling us can connect during the wait).
    let sync = extract_sync_nodes_config(&args, release_layout.as_ref())?;
    wait_sync_nodes(distribution.node_mut(), &mut scheduler, &sync).await?;

    // R5b: post-barrier distributed-application placement.
    //
    // The `sync_nodes` barrier above has connected the mandatory peers, so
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
    // Push the connected-peer snapshot into the BIF-layer node pool FIRST: the
    // poll loop that normally keeps it fresh (`update_node_pool` in
    // `run_until_signal`) has not started yet, so without this push `nodes()`
    // would read an empty pool and `find_start_node` would mis-elect every node
    // as its own primary -- exactly the bug R5b fixes. The barrier guarantees
    // the mandatory peers are connected, so this snapshot is the agreed
    // membership the placement decision must read.
    if !deferred_distributed_apps.is_empty() {
        dreamvm_bif_erlang::lifecycle::update_node_pool_on(
            &scheduler.vm_registries(),
            distribution
                .node()
                .nodes_with_ids_and_creations()
                .into_iter()
                .map(|(name, id, creation)| (name.to_string(), id, creation))
                .collect(),
            distribution
                .node()
                .nodes_hidden_with_ids_and_creations()
                .into_iter()
                .map(|(name, id, creation)| (name.to_string(), id, creation))
                .collect(),
        );
    }
    run_deferred_distributed_apps(
        &mut scheduler,
        &deferred_distributed_apps,
        Some(&mut distribution),
    )?;

    // OTP `-user <Mod>` on the DISTRIBUTED path: spawn `<Mod>:start/0` NOW, to
    // run concurrently with the serve loop below. Deferred from the early
    // (pre-dist) boot point because a default-dist peer child's
    // `gen_server:call(OriginProcess, {starting, node()})` needs the serve loop
    // live to complete (see the `config.node.is_none()` guard at the synchronous
    // call site). Spawned (not pumped to completion) so the boot driver returns
    // immediately and `run_until_signal` -- which the very next line enters --
    // drives the `-user` process alongside the dist receive loop, the
    // BEAM-triggered connect drain, and the pending-dist-send flush. The dist
    // listener is bound and the sync_nodes barrier has run by here, so the
    // child's connect-back has a reachable origin the instant the serve loop
    // services its parked connect request.
    if !matches!(deferred_remsh.as_ref(), Some(DeferredRemoteShell::Iex(_)))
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
        scheduler
            .ets_registry()
            .write()
            .expect("ets registry lock poisoned")
            .set_max_tables(limit);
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

/// Seed `.app` env then application configuration into the scheduler's
/// `ac_tab` at boot order (the B2 ingestion consumer). Malformed input is a
/// loud startup error with its file path or descriptor spelling.
///
/// ## Ordered stacking (OTP `-config` / `-configfd` parity)
///
/// OTP's `erl` accepts multiple files and inherited descriptors. The
/// application controller flattens both flag types from `init:get_arguments/0`
/// and merges them in source order. DREAM mirrors this: later sources override
/// earlier ones per application key.
///
/// Source order (within rung 2), lowest to highest precedence (ETS last-wins):
/// 0. Release-discovered `sys.config` (lowest -- only when no `--sys-config`
///    given and a layout was found).
/// 1. `--sys-config` paths, in the order they appear on the command line.
/// 2. `-config PATH...` and `-configfd FD...` entries from `--vm-args` and
///    trailing `erl_flags`, preserving their interleaved source order.
///
/// Collect application-environment tuples from all configured sources.
///
/// Returns `Vec<EnvTuple>` in lowest-to-highest precedence order:
///
/// 1. `.app` env defaults (rung 1, from `--boot-app` files).
/// 2. Release-discovered `sys.config` (source 0, lowest sys.config precedence).
/// 3. Explicit `--sys-config` files (source 1).
/// 4. Ordered `-config` and `-configfd` entries from the effective `vm.args`.
/// 5. Application environment entries from the effective `vm.args`.
/// 6. Application environment entries from inline `erl_flags` (highest).
///
/// No ETS writes. The tuples are handed to `run_start_apps`, which emits one
/// `BootInstruction::Apply(ets:insert(ac_tab, {{env, App, Key}, Val}))` per
/// tuple, placed AFTER the `kernelProcess(application_controller, ...)` boot
/// instruction so the real OTP AC's `init/2` creates `ac_tab` first.
///
/// OTP references:
/// - `application_controller.erl:544` -- `ets:new(ac_tab, ...)` in `init/2`.
/// - `application_controller.erl:927` -- `set_env_l/2` writes env after AC starts.
#[derive(Debug)]
enum SysConfigSource {
    File(PathBuf),
    ConfigFd { spelling: String, descriptor: i32 },
}

const CONFIG_FD_MAX_BYTES: usize = 128 * 1024 * 1024;
const CONFIG_FD_WARNING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(20);

fn otp_config_path(raw: &str) -> PathBuf {
    if raw.ends_with(".config") {
        PathBuf::from(raw)
    } else {
        PathBuf::from(format!("{raw}.config"))
    }
}

fn parse_config_descriptor(spelling: &str) -> Result<i32, DaemonError> {
    let digit_count = spelling.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, suffix) = spelling.split_at(digit_count);
    if digits.is_empty() {
        return Err(DaemonError::exception(format!(
            "-configfd {spelling}: incorrect file descriptor format; expected FD or FD.config"
        )));
    }
    if !suffix.is_empty() && suffix != ".config" {
        return Err(DaemonError::exception(format!(
            "-configfd {spelling}: cannot parse file descriptor type {suffix}"
        )));
    }
    digits.parse::<i32>().map_err(|_| {
        DaemonError::exception(format!(
            "-configfd {spelling}: file descriptor is outside the platform range"
        ))
    })
}

fn append_vm_config_sources(
    sources: &mut Vec<SysConfigSource>,
    parsed: &erly_config::VmArgs,
) -> Result<(), DaemonError> {
    for flag in &parsed.flags {
        match flag.name.as_str() {
            "-config" => {
                for path in &flag.args {
                    sources.push(SysConfigSource::File(otp_config_path(path)));
                }
            }
            "-configfd" => {
                if flag.args.is_empty() {
                    return Err(DaemonError::exception(
                        "-configfd requires at least one file descriptor",
                    ));
                }
                for spelling in &flag.args {
                    sources.push(SysConfigSource::ConfigFd {
                        spelling: spelling.clone(),
                        descriptor: parse_config_descriptor(spelling)?,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn daemon_sys_config_sources(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Vec<SysConfigSource>, DaemonError> {
    let mut sources = Vec::new();

    if args.sys_config.is_empty()
        && let Some(layout) = release_layout
    {
        sources.push(SysConfigSource::File(layout.sys_config.clone()));
    }
    sources.extend(args.sys_config.iter().cloned().map(SysConfigSource::File));

    let effective_vm_args = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.map(|layout| layout.vm_args.as_path()));
    if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        append_vm_config_sources(&mut sources, &parsed)?;
    }
    if !args.erl_flags.is_empty() {
        append_vm_config_sources(&mut sources, &erl_flags_to_vm_args(&args.erl_flags))?;
    }

    Ok(sources)
}

#[cfg(unix)]
fn read_config_descriptor(descriptor: i32) -> Result<Vec<u8>, DaemonError> {
    use std::io::{Read, Seek, SeekFrom};

    // Linux resolves /proc/self/fd/N to the underlying regular file but opens
    // it with a fresh file description at offset zero. OTP reads the inherited
    // descriptor at its current offset, so remember that offset before making
    // the safe duplicate below. Pipes and sockets are not seekable and do not
    // need this adjustment.
    #[cfg(target_os = "linux")]
    let inherited_position = std::fs::read_to_string(format!("/proc/self/fdinfo/{descriptor}"))
        .ok()
        .and_then(|info| {
            info.lines().find_map(|line| {
                line.strip_prefix("pos:")
                    .and_then(|value| value.trim().parse::<u64>().ok())
            })
        });
    #[cfg(not(target_os = "linux"))]
    let inherited_position = None;

    let proc_path = PathBuf::from(format!("/proc/self/fd/{descriptor}"));
    let dev_path = PathBuf::from(format!("/dev/fd/{descriptor}"));
    let duplicate = std::fs::File::open(&proc_path).or_else(|_| std::fs::File::open(&dev_path));
    let mut duplicate = match duplicate {
        Ok(file) => file,
        Err(error) => {
            let _ = nix::unistd::close(descriptor);
            return Err(DaemonError::exception(format!(
                "-configfd {descriptor}: could not read from file descriptor: {error}"
            )));
        }
    };
    if duplicate
        .metadata()
        .is_ok_and(|metadata| metadata.is_file())
        && let Some(position) = inherited_position
        && let Err(error) = duplicate.seek(SeekFrom::Start(position))
    {
        drop(duplicate);
        let _ = nix::unistd::close(descriptor);
        return Err(DaemonError::exception(format!(
            "-configfd {descriptor}: could not preserve inherited file offset: {error}"
        )));
    }

    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::Builder::new()
        .name(format!("dreamvm-configfd-{descriptor}"))
        .spawn(move || {
            let mut duplicate = duplicate;
            let mut bytes = Vec::new();
            let mut chunk = [0_u8; 1024];
            let result = loop {
                if bytes.len() > CONFIG_FD_MAX_BYTES {
                    break Err(format!(
                        "maximum configuration size of {CONFIG_FD_MAX_BYTES} bytes exceeded"
                    ));
                }
                match duplicate.read(&mut chunk) {
                    Ok(0) => break Ok(bytes),
                    Ok(read) => bytes.extend_from_slice(&chunk[..read]),
                    Err(error) => break Err(error.to_string()),
                }
            };
            drop(duplicate);
            let result = match nix::unistd::close(descriptor) {
                Ok(()) => result,
                Err(error) => Err(error.to_string()),
            };
            let _ = sender.send(result);
        })
        .map_err(|error| {
            let _ = nix::unistd::close(descriptor);
            DaemonError::exception(format!(
                "-configfd {descriptor}: could not start descriptor reader: {error}"
            ))
        })?;

    let result = loop {
        match receiver.recv_timeout(CONFIG_FD_WARNING_INTERVAL) {
            Ok(result) => break result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                eprintln!(
                    "warning: slow -configfd descriptor {descriptor}; DREAM will continue \
                     reading until EOF"
                );
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                break Err("configuration descriptor reader stopped unexpectedly".to_owned());
            }
        }
    };
    let _ = reader.join();
    result.map_err(|error| {
        DaemonError::exception(format!(
            "-configfd {descriptor}: could not read from file descriptor: {error}"
        ))
    })
}

#[cfg(not(unix))]
fn read_config_descriptor(descriptor: i32) -> Result<Vec<u8>, DaemonError> {
    Err(DaemonError::usage(format!(
        "-configfd {descriptor} is not supported on this platform"
    )))
}

fn read_sys_config_include(
    raw: &str,
    base_dir: &Path,
    embedded: Option<&dreamvm_code_server::EmbeddedArchive>,
) -> std::io::Result<Vec<u8>> {
    let relative = otp_config_path(raw);
    let preferred = base_dir.join(&relative);
    if let Some(archive) = embedded
        && let Some(bytes) = archive.read_file(&preferred)
    {
        return Ok(bytes);
    }
    if preferred.exists() {
        return std::fs::read(preferred);
    }
    std::fs::read(relative)
}

fn parse_loaded_sys_config(
    bytes: &[u8],
    display: String,
    include_dir: &Path,
    embedded: Option<&dreamvm_code_server::EmbeddedArchive>,
    descriptor: Option<i32>,
) -> Result<LoadedSysConfig, DaemonError> {
    let descriptor_source = descriptor.is_some();
    let config = erly_config::parse_sys_config(bytes).map_err(|error| {
        let message = format!("{display}: {error}");
        if descriptor_source {
            DaemonError::exception(message)
        } else {
            DaemonError::usage(message)
        }
    })?;
    let configfd_cache = descriptor.map(|fd| (fd, sys_config_to_etf(&config)));
    let config = config
        .resolved_with(|path| read_sys_config_include(path, include_dir, embedded))
        .map_err(|error| {
            let message = format!("{display}: {error}");
            if descriptor_source {
                DaemonError::exception(message)
            } else {
                DaemonError::usage(message)
            }
        })?;
    Ok(LoadedSysConfig {
        display,
        config,
        configfd_cache,
    })
}

fn sys_config_to_etf(config: &erly_config::SysConfig) -> erly_etf::Term {
    use erly_config::SysConfigEntry;
    use erly_etf::Term;

    let entries = config
        .entries
        .iter()
        .map(|entry| match entry {
            SysConfigEntry::App { name, env } => {
                let env = env
                    .iter()
                    .map(|(key, value)| Term::Tuple(vec![Term::Atom(key.clone()), value.clone()]))
                    .collect();
                Term::Tuple(vec![
                    Term::Atom(name.clone()),
                    Term::List {
                        elements: env,
                        tail: Box::new(Term::Nil),
                    },
                ])
            }
            SysConfigEntry::Include { path } => Term::List {
                elements: path.chars().map(|ch| Term::Integer(ch as i32)).collect(),
                tail: Box::new(Term::Nil),
            },
        })
        .collect();
    Term::List {
        elements: entries,
        tail: Box::new(Term::Nil),
    }
}

fn configfd_boot_context(
    args: &DaemonArgs,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<(PathBuf, Option<dreamvm_code_server::EmbeddedArchive>), DaemonError> {
    if let Some(path) = args.boot.as_deref()
        && path.is_file()
    {
        return Ok((
            path.parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            None,
        ));
    }

    let otp = resolve_otp_source(args, bundle)?;
    let raw = args
        .boot
        .as_deref()
        .and_then(Path::to_str)
        .unwrap_or("start");
    let boot = resolve_boot_value(raw, &otp).ok_or_else(|| {
        DaemonError::exception(format!(
            "-configfd: cannot resolve boot script {raw:?} for relative include paths"
        ))
    })?;
    let dir = boot
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let embedded = match otp {
        OtpSource::Embedded(archive) => Some(archive),
        OtpSource::OnDisk(_) => None,
    };
    Ok((dir, embedded))
}

fn load_daemon_sys_configs(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<Vec<LoadedSysConfig>, DaemonError> {
    let sources = daemon_sys_config_sources(args, release_layout)?;
    let needs_descriptor = sources
        .iter()
        .any(|source| matches!(source, SysConfigSource::ConfigFd { .. }));
    let (descriptor_include_dir, embedded) = if needs_descriptor {
        let (dir, embedded) = configfd_boot_context(args, bundle)?;
        (Some(dir), embedded)
    } else {
        (None, None)
    };
    let mut descriptor_cache = std::collections::HashMap::<i32, Vec<u8>>::new();
    let mut loaded = Vec::with_capacity(sources.len());

    for source in sources {
        match source {
            SysConfigSource::File(path) => {
                let bytes = std::fs::read(&path).map_err(|error| {
                    DaemonError::usage(format!("cannot read {}: {error}", path.display()))
                })?;
                let include_dir = path.parent().unwrap_or_else(|| Path::new("."));
                loaded.push(parse_loaded_sys_config(
                    &bytes,
                    path.display().to_string(),
                    include_dir,
                    None,
                    None,
                )?);
            }
            SysConfigSource::ConfigFd {
                spelling,
                descriptor,
            } => {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    descriptor_cache.entry(descriptor)
                {
                    entry.insert(read_config_descriptor(descriptor)?);
                }
                let bytes = descriptor_cache
                    .get(&descriptor)
                    .expect("descriptor bytes inserted above");
                loaded.push(parse_loaded_sys_config(
                    bytes,
                    format!("configuration from file descriptor {spelling}"),
                    descriptor_include_dir
                        .as_deref()
                        .expect("descriptor sources have a boot directory"),
                    embedded.as_ref(),
                    Some(descriptor),
                )?);
            }
        }
    }
    Ok(loaded)
}

fn load_unprepared_file_sys_configs(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Vec<LoadedSysConfig>, DaemonError> {
    let mut loaded = Vec::new();
    for source in daemon_sys_config_sources(args, release_layout)? {
        let SysConfigSource::File(path) = source else {
            return Err(DaemonError::exception(
                "internal error: -configfd was not prepared before configuration use",
            ));
        };
        let bytes = std::fs::read(&path).map_err(|error| {
            DaemonError::usage(format!("cannot read {}: {error}", path.display()))
        })?;
        let include_dir = path.parent().unwrap_or_else(|| Path::new("."));
        loaded.push(parse_loaded_sys_config(
            &bytes,
            path.display().to_string(),
            include_dir,
            None,
            None,
        )?);
    }
    Ok(loaded)
}

fn collect_daemon_env_tuples(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Vec<EnvTuple>, DaemonError> {
    let mut tuples: Vec<EnvTuple> = Vec::new();

    // Rung 1: `.app` env defaults (lowest precedence for their app/key).
    for app_path in &args.boot_app {
        let bytes = std::fs::read(app_path)
            .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", app_path.display())))?;
        let app = erly_app_resource::from_source_bytes(&bytes)
            .map_err(|e| DaemonError::usage(format!("{}: {e}", app_path.display())))?;
        tuples.extend(collect_env_tuples_from_app(&app));
    }

    let fallback;
    let configs = if let Some(configs) = args.loaded_sys_config.as_deref() {
        configs
    } else {
        fallback = load_unprepared_file_sys_configs(args, release_layout)?;
        &fallback
    };
    for loaded in configs {
        tuples.extend(collect_env_tuples_from_sys_config(&loaded.config));
    }

    let effective_vm_args = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.map(|layout| layout.vm_args.as_path()));
    if let Some(path) = effective_vm_args {
        let parsed = read_vm_args(path)?;
        tuples.extend(collect_command_env_tuples(
            &parsed,
            &path.display().to_string(),
        )?);
    }
    if !args.erl_flags.is_empty() {
        tuples.extend(collect_command_env_tuples(
            &erl_flags_to_vm_args(&args.erl_flags),
            "inline Erlang flags",
        )?);
    }

    Ok(tuples)
}

/// Convert `-Application Key Value` arguments into environment tuples.
///
/// OTP's `application_controller:get_cmd_env/1` parses keys and values as
/// Erlang terms. Later occurrences of an application flag override earlier
/// occurrences, while the first repeated key within one occurrence wins.
/// Reversing each occurrence before appending gives the `ac_tab` seed stream
/// those semantics because its set-table inserts are last-wins.
fn collect_command_env_tuples(
    args: &erly_config::VmArgs,
    display: &str,
) -> Result<Vec<EnvTuple>, DaemonError> {
    let mut tuples = Vec::new();

    for flag in &args.flags {
        let Some(app) = flag.name.strip_prefix('-').filter(|name| !name.is_empty()) else {
            continue;
        };

        // Unknown init flags are application names. Kernel and stdlib are the
        // standard application flags that also belong to the known launcher
        // surface. Other recognized launcher flags retain their own argument
        // grammar and must not be parsed eagerly as environment terms.
        if !matches!(app, "kernel" | "stdlib") && compat_flag_support(&flag.name).is_some() {
            continue;
        }

        let mut occurrence = Vec::new();
        for pair in flag.args.chunks_exact(2) {
            let key = parse_command_env_term(app, "key", &pair[0], display)?;
            let value = parse_command_env_term(app, "value", &pair[1], display)?;
            occurrence.push((app.to_owned(), key, value));
        }
        occurrence.reverse();
        tuples.extend(occurrence);
    }

    Ok(tuples)
}

fn parse_command_env_term(
    app: &str,
    role: &str,
    raw: &str,
    display: &str,
) -> Result<erly_etf::Term, DaemonError> {
    let source = format!("{raw}.");
    erly_erl_term::parse_term(source.as_bytes()).map_err(|error| {
        DaemonError::usage(format!(
            "{display}: invalid -{app} application environment {role} {raw:?}: {error}"
        ))
    })
}

/// Assemble the runtime code search path (D1b) and install it on the scheduler.
///
/// The precedence BEAM uses (`code_server.erl::add_loader_path/2`, ADR
/// 0010) is `-pa` ++ `ERL_LIBS`(`*/ebin`) ++ `dream.toml [code] paths` ++
/// `-pz`. `-pa`/`-pz` come from the forward-compat OTP flags + `--vm-args`
/// file; `ERL_LIBS` from the environment; the file-level `[code] paths` from
/// the resolved `VmConfig`. With the path set, a cross-module call into a
/// not-yet-loaded module resolves its `.beam` on disk via the auto-load hook
/// (`error_handler:undefined_function/3` -> `code:ensure_loaded/1`).
fn configure_code_path(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    config: &VmConfig,
    effective_vm_args: Option<&Path>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{CodePath, CodePathSources, vm_args_code_dirs};

    // -pa / -pz from a --vm-args file and/or inline forward-compat flags
    // (inline appended after the file, preserving each flag's source order).
    // `effective_vm_args` is `args.vm_args` (CLI) or the release-discovered
    // vm.args (fallback), computed in `run_node`.
    let mut pa: Vec<PathBuf> = Vec::new();
    let mut pz: Vec<PathBuf> = Vec::new();

    if let Some(path) = effective_vm_args {
        // read_vm_args follows any nested -args_file directives with cycle
        // detection, so the code-path assembly sees the fully-expanded flag set.
        let parsed = read_vm_args(path)?;
        let dirs = vm_args_code_dirs(&parsed);
        pa.extend(dirs.pa);
        pz.extend(dirs.pz);
    }
    if !args.erl_flags.is_empty() {
        let parsed = erl_flags_to_vm_args(&args.erl_flags);
        let dirs = vm_args_code_dirs(&parsed);
        pa.extend(dirs.pa);
        pz.extend(dirs.pz);
    }

    let sources = CodePathSources {
        pa,
        // `-pz` is held out of the source assembly and appended strictly last
        // below, AFTER the discovered/embedded OTP kernel/stdlib ebins and `.`.
        // OTP's `code_server:add_pa_pz/3` (`lib/kernel/src/code_server.erl`
        // 608-616) appends `-pz` onto the tail of the fully-built path, so a
        // `-pz` dir can never shadow a kernel/stdlib module. Feeding `-pz`
        // through `from_sources` here would place it ahead of the OTP ebins
        // that are pushed onto `entries` further down -- letting a `-pz`
        // `global.beam` stub shadow the real `kernel` `global` and wedge
        // kernel boot (`undef` on `global:start_link/0`).
        pz: Vec::new(),
        library_dirs: Vec::new(),
        erl_libs: std::env::var_os("ERL_LIBS"),
        dream_toml_paths: config.code_paths.clone(),
        // Boot-script `{path,...}` dirs are applied at boot by
        // `BootExecutor::apply_path_directives` (which expands `$ROOT`/`$<Var>`
        // via erly's `resolve_path`), matching OTP's `init.erl::eval_script`
        // ordering; they are not pre-seeded here.
        boot_paths: Vec::new(),
    };
    let mut path = CodePath::from_sources(&sources);
    bundle.applications().append_code_paths(&mut path);
    let mut entries: Vec<PathBuf> = path.get_path().to_vec();

    // Interactive-shell mode boots the real OTP user_drv/group/shell
    // stack, so kernel + stdlib must be loadable. A named `-boot` (CB-0:
    // e.g. the `erlc` launcher's `-boot no_dot_erlang`) likewise needs the
    // OTP stdlib/compiler ebins -- the boot script primLoads kernel/stdlib
    // and `erl_compile`/`compile` resolve on-demand from the same tree.
    // When no configured source put an OTP tree on the path, discover one
    // (DREAM_OTP_ROOT, else query the `erl` on PATH for code:root_dir()) so
    // `dreamvm erl` / `erlc` work without -pa plumbing. Discovered OTP ebins
    // go AFTER user-supplied dirs, matching erl's "-pa prepends to the
    // standard path" semantics.
    // The Elixir launchers (`elixir`/`iex`, CB-3) inject `-boot no_dot_erlang`
    // so the `application_controller` is up before
    // `application:ensure_all_started(elixir)` runs; that boot also satisfies
    // `needs_otp_libs` here, so kernel/stdlib join the path. Elixir's sibling
    // app ebins (eex/iex/logger/mix/...) are then added by `elixir:start/2` via
    // `code:add_pathsa/2` once `-elixir_root` is honoured (init:get_argument).
    //
    // `!erl_flags.is_empty()` widens the gate to cover `dreamvm erl -noshell
    // -eval '...'` with no `-pa`/`-boot`: such a run is shell=false yet still
    // needs kernel/stdlib so `io:format`/`-eval` resolve. (Empirically: without
    // this, `-noshell -eval 'io:format(...)'` resolved no `io` module and
    // printed nothing.) A bare `dreamvm daemon` with no erl_flags keeps the
    // old config-only behaviour.
    // Resolve the runtime's OTP source independently from whether its ordinary
    // library dirs need appending to this invocation's code path. ERTS
    // preloaded modules are current before any BEAM admission even for a
    // headless daemon, and a caller-provided kernel ebin must not suppress that
    // boot publication.
    let mut embedded_otp: Option<dreamvm_code_server::EmbeddedArchive> = None;
    let mut otp_lib_ebins: Option<Vec<PathBuf>> = None;
    // An assembled application needs the selected OTP archive even when the
    // daemon has no shell, explicit boot script, or forwarded Erlang flags.
    // Its application metadata can name kernel/stdlib dependencies, and the
    // synthetic application-controller boot reads `kernel.app` from this path.
    // A minimal application bundle still carries no OTP paths.
    let needs_otp_libs = args.shell
        || args.boot.is_some()
        || !args.erl_flags.is_empty()
        || (bundle.has_otp() && !bundle.applications().is_empty());
    let configured_otp_source =
        args.otp_root.is_some() || std::env::var_os("DREAM_OTP_ROOT").is_some() || bundle.has_otp();
    let otp_source = if configured_otp_source {
        Some(resolve_otp_source(args, bundle)?)
    } else if let Some(root) = entries
        .iter()
        .find(|path| is_app_ebin(path, "kernel"))
        .and_then(|path| path.parent())
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
    {
        Some(OtpSource::OnDisk(root))
    } else if needs_otp_libs {
        // A shell, boot script, forwarded Erlang flags, or assembled
        // application needs a runtime source when this executable carries no
        // OTP archive and no existing kernel ebin identifies one. Reuse the
        // resolver's actionable missing-source diagnostic.
        Some(resolve_otp_source(args, bundle)?)
    } else {
        None
    };
    if let Some(otp_source) = otp_source {
        let ebins = match otp_source {
            OtpSource::OnDisk(root) => {
                let ebins = otp_lib_ebins_on_disk(&root).ok_or_else(|| {
                    DaemonError::usage(format!(
                        "OTP root {} has no lib/*/ebin dirs",
                        root.display()
                    ))
                })?;
                // Tracing keeps the REPL tty / `-noshell -eval` stdout clean;
                // `DREAM_LOG=info` recovers it.
                tracing::info!(root = %root.display(), "using OTP libs from on-disk install");
                ebins
            }
            OtpSource::Embedded(embedded) => {
                let ebins = embedded.lib_ebin_dirs();
                tracing::info!(
                    blob_bytes = embedded.blob_len(),
                    app_ebins = ebins.len(),
                    "using embedded OTP set (no on-disk install)"
                );
                embedded_otp = Some(embedded);
                ebins
            }
        };
        otp_lib_ebins = Some(ebins);
    }

    if needs_otp_libs && !entries.iter().any(|p| is_app_ebin(p, "kernel")) {
        let ebins = otp_lib_ebins
            .as_ref()
            .ok_or_else(|| DaemonError::usage("the selected OTP source has no lib/*/ebin dirs"))?;
        for ebin in ebins {
            if !entries.contains(ebin) {
                entries.push(ebin.clone());
            }
        }
    }

    // An Elixir runtime profile makes the language's applications available to
    // every entry point, including `dreamvm erl`. Elixir modules compiled into
    // an assembled application may call `Application`, `Enum`, or another
    // standard Elixir module even when the executable was not invoked through
    // the `elixir` launcher. The launcher adds the same paths through `-pa`, but
    // relying on that would leave ordinary Erlang-style entry points unable to
    // autoload the embedded Elixir modules.
    append_embedded_elixir_paths(&mut entries, bundle);

    // The current working directory `"."` is the final entry of OTP's default
    // code path: `code_server.erl:111` seeds `UserLibPaths ++ Paths ++ ["."]`.
    // It is what lets an `erl`/`escript`/`erlc` invocation load a `.beam` that
    // sits next to the script (or in the launch directory) on first reference,
    // *including the dynamic `apply(Mod, Fun, Args)` / `Mod:Fun(...)` paths*
    // that auto-load through the code server. Without it `code:which/1` returns
    // `non_existing` for a cwd module and the call raises `undef` -- a Gate-1
    // divergence from C BEAM (surfaced by a megaco MG<->MGC session whose user
    // callback module lives in the launch dir). It is the relative string `"."`
    // verbatim (so `code:which/1` yields `"./mod.beam"`, matching OTP); it is
    // resolved against the live cwd at lookup time, never canonicalized.
    if !entries.iter().any(|p| p.as_os_str() == ".") {
        entries.push(PathBuf::from("."));
    }

    // `-pz` is appended strictly LAST, after every boot/lib ebin and `.`,
    // matching OTP's `code_server:add_pa_pz/3` (`lib/kernel/src/code_server.erl`
    // 608-616): `get_path()` == `[-pa] ++ [kernel/stdlib ebins, lib ebins, "."]
    // ++ [-pz]`. A dir already present (e.g. also given via `-pa`) keeps its
    // earlier, higher-precedence position -- OTP's `do_add(last, ...)`
    // (code_server.erl 758-767) leaves an existing entry in place.
    for dir in pz {
        if !entries.contains(&dir) {
            entries.push(dir);
        }
    }

    let initial_otp_code_path_ebins = otp_lib_ebins
        .as_ref()
        .map(|ebins| {
            ebins
                .iter()
                .filter(|ebin| entries.contains(ebin))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    if !entries.is_empty() {
        scheduler.code_path_mut().set_path(entries);
        daemon_note!(
            "dreamvm daemon: code path = {} ebin dir(s) (on-demand loading enabled)",
            scheduler.code_path().get_path().len()
        );
    }

    // The runtime bundle is the sole implicit archive authority. Register its
    // selected application/runtime archives after path precedence is complete.
    bundle.register_archives(&mut scheduler.code_path_mut());

    // Sticky-dir and preloaded-module initialisation for OTP lib dirs.
    //
    // Retain DREAM's existing startup policy that flags ordinary modules in
    // the selected initial OTP source dirs. This keeps `code:is_sticky(lists)`
    // true after `lists` loads from that source. OTP 29 applies a narrower
    // interactive policy in `code.erl::maybe_stick_dirs/1`; changing DREAM's
    // established ordinary-module policy is outside this preload cut.
    //
    // The erts ebin (`erts-*/ebin`) is the source for ERTS preloaded modules
    // (`erlang`, `init`, `prim_file`, `prim_inet`, ...). OTP makes their
    // executable wrapper bodies current before the code server starts. DREAM
    // lowers and publishes the same complete cohort here, before any BEAM
    // admission, while native BIF and intercept precedence remains unchanged.
    //
    // OTP source: `lib/kernel/src/code_server.erl::init/3` (preloaded sticky
    // classification) + `erts/preloaded/src/` (the installed cohort).
    if let Some(otp_lib_ebins) = otp_lib_ebins {
        init_otp_sticky_and_preloaded(
            scheduler,
            &otp_lib_ebins,
            &initial_otp_code_path_ebins,
            embedded_otp.as_ref(),
        )?;
    }

    Ok(())
}

fn append_embedded_elixir_paths(
    entries: &mut Vec<PathBuf>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) {
    let Some(elixir) = bundle.elixir_archive() else {
        return;
    };
    for ebin in elixir.lib_ebin_dirs() {
        if !entries.contains(&ebin) {
            entries.push(ebin);
        }
    }
}

/// Mark initial-path OTP modules sticky and activate the `erts-*` ERTS
/// preloaded cohort before BEAM admission.
///
/// Called from `configure_code_path` whenever the runtime selects an OTP
/// source. `otp_lib_ebins` identifies that source independently of code-path
/// population, so the ERTS cohort is also activated for headless invocations.
/// `initial_otp_code_path_ebins` is the subset actually installed on this
/// invocation's initial path; only its ordinary modules retain DREAM's
/// existing startup sticky policy. OTP's `primLoad` establishes the executable
/// preloaded cohort at boot and `code_server.erl::init/3` records those names
/// sticky.
///
/// OTP source: `lib/kernel/src/code_server.erl::init/3` (preloaded sticky
/// classification) + `erts/preloaded/src/` (preloaded module sources, OTP 29).
fn init_otp_sticky_and_preloaded(
    scheduler: &mut dreamvm_sched::Scheduler,
    otp_lib_ebins: &[PathBuf],
    initial_otp_code_path_ebins: &[PathBuf],
    embedded: Option<&dreamvm_code_server::EmbeddedArchive>,
) -> Result<(), DaemonError> {
    let mut preloaded = Vec::new();
    let mut ordinary_sticky = Vec::new();
    let mut saw_erts_ebin = false;
    for ebin_dir in otp_lib_ebins {
        // Identify the erts ebin by its parent directory name (`erts-<vsn>`).
        let is_erts = ebin_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with("erts-"))
            .unwrap_or(false);
        saw_erts_ebin |= is_erts;
        if !is_erts && !initial_otp_code_path_ebins.contains(ebin_dir) {
            continue;
        }

        // Enumerate module stems from the embedded blob for a virtual embedded
        // dir, else from the on-disk directory.
        let mut stems: Vec<String> = match embedded {
            Some(e) if e.owns(ebin_dir) => e.module_stems_in_dir(ebin_dir),
            _ => match std::fs::read_dir(ebin_dir) {
                Ok(dir_entries) => {
                    let mut stems = Vec::new();
                    for entry in dir_entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(error) if is_erts => {
                                return Err(DaemonError::load(format!(
                                    "failed to enumerate ERTS preloaded directory {}: {error}",
                                    ebin_dir.display()
                                )));
                            }
                            Err(_) => continue,
                        };
                        let path = entry.path();
                        if path.extension().and_then(|s| s.to_str()) != Some("beam") {
                            continue;
                        }
                        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                            if is_erts {
                                return Err(DaemonError::load(format!(
                                    "ERTS preloaded path {} has no UTF-8 module stem",
                                    path.display()
                                )));
                            }
                            continue;
                        };
                        stems.push(stem.to_owned());
                    }
                    stems
                }
                Err(error) if is_erts => {
                    return Err(DaemonError::load(format!(
                        "failed to read ERTS preloaded directory {}: {error}",
                        ebin_dir.display()
                    )));
                }
                Err(_) => continue,
            },
        };
        stems.sort_unstable();

        for stem in stems {
            let atom = match erly_symbols::Atom::from_utf8(stem.as_bytes()) {
                Ok(atom) => atom,
                Err(_) if is_erts => {
                    return Err(DaemonError::load(format!(
                        "ERTS preloaded file {stem}.beam has an invalid module atom"
                    )));
                }
                Err(_) => continue,
            };
            if is_erts {
                let bytes = match embedded {
                    Some(archive) if archive.owns(ebin_dir) => {
                        archive.read_module_bytes(ebin_dir, &stem).ok_or_else(|| {
                            DaemonError::load(format!(
                                "embedded OTP is missing preloaded module {stem}.beam"
                            ))
                        })?
                    }
                    _ => {
                        let path = ebin_dir.join(format!("{stem}.beam"));
                        std::fs::read(&path).map_err(|error| {
                            DaemonError::load(format!(
                                "failed to read preloaded module {}: {error}",
                                path.display()
                            ))
                        })?
                    }
                };
                let module = dreamvm_loader::parse_beam(&bytes).map_err(|error| {
                    DaemonError::load(format!(
                        "failed to parse preloaded module {stem}.beam: {error}"
                    ))
                })?;
                if module.name != atom {
                    return Err(DaemonError::load(format!(
                        "preloaded file {stem}.beam declares module {}",
                        module.name.as_str()
                    )));
                }
                if module.loaded_info().on_load.is_some() {
                    return Err(DaemonError::load(format!(
                        "ERTS preloaded module {stem} unexpectedly declares on_load"
                    )));
                }
                preloaded.push(module);
            } else if initial_otp_code_path_ebins.contains(ebin_dir) {
                // Every ordinary module in an OTP lib dir is sticky. ERTS
                // modules receive the same flag from preloaded registration
                // after the complete source cohort has lowered successfully.
                ordinary_sticky.push(atom);
            }
        }
    }

    if !saw_erts_ebin {
        return Err(DaemonError::load(
            "OTP library path has no erts-*/ebin preloaded-module source",
        ));
    }
    if preloaded.is_empty() {
        return Err(DaemonError::load(
            "OTP erts ebin contains no preloaded .beam modules",
        ));
    }
    preloaded.sort_by(|left, right| left.name.as_str().cmp(right.name.as_str()));
    if let Some(duplicate) = preloaded
        .windows(2)
        .find(|pair| pair[0].name == pair[1].name)
        .map(|pair| pair[0].name.clone())
    {
        return Err(DaemonError::load(format!(
            "ERTS preloaded cohort repeats module {duplicate}"
        )));
    }
    scheduler
        .activate_preloaded_module_batch(preloaded)
        .map_err(|error| match error {
            dreamvm_sched::PreloadedModuleBatchActivationError::Registration { module, retry } => {
                DaemonError::preloaded_activation(module, retry)
            }
            error => {
                DaemonError::load(format!("failed to activate ERTS preloaded cohort: {error}"))
            }
        })?;
    for module in ordinary_sticky {
        if let Err(retry) = scheduler.code_server().stick_module(module.clone()) {
            return Err(DaemonError::preloaded_activation(module, retry));
        }
    }
    Ok(())
}

/// True when `path` is an ebin dir of the named OTP application, i.e.
/// `.../<app>-<vsn>/ebin` or `.../<app>/ebin`.
fn is_app_ebin(path: &Path, app: &str) -> bool {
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

/// Where the runtime sources OTP from: an on-disk install or the
/// build-time-embedded set.
///
/// Resolution precedence (see [`resolve_otp_source`]):
///
/// | `--otp-root` / env / config | bundle OTP | source               |
/// |-----------------------------|------------|----------------------|
/// | a path                      | (either)   | `OnDisk(path)`       |
/// | `auto`                      | (either)   | `OnDisk(discovered)` |
/// | unset, `DREAM_OTP_ROOT` set | (either)   | `OnDisk(env path)`   |
/// | unset                       | present    | `Embedded`           |
/// | unset                       | absent     | resolution fails     |
#[derive(Clone)]
enum OtpSource {
    /// An on-disk OTP install root (today's behaviour): an explicit
    /// `--otp-root <path>` / `DREAM_OTP_ROOT`, or the `auto` discovery result.
    OnDisk(PathBuf),
    /// The build-time-embedded OTP set. Served from the in-memory blob; the
    /// virtual root is [`dreamvm_code_server::EMBEDDED_OTP_ROOT`].
    Embedded(dreamvm_code_server::EmbeddedArchive),
}

/// Resolve which OTP the runtime should use, per the precedence in
/// [`OtpSource`]. Returns a usage error only in the no-embedded + no-root case.
///
/// `--otp-root` (a path) and `DREAM_OTP_ROOT` are on-disk overrides;
/// `--otp-root auto` opts into the legacy mise/system discovery
/// ([`discover_otp_root_auto`]); an unset root with OTP in the runtime bundle
/// uses that immutable archive; an unset root without it is a hard error.
fn resolve_otp_source(
    args: &DaemonArgs,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    resolve_otp_source_opt(args.otp_root.as_deref(), bundle)
}

/// [`resolve_otp_source`] over a bare `--otp-root` value rather than the whole
/// `DaemonArgs`, so the `run` subcommand -- which has no `--otp-root` flag but
/// must honour `DREAM_OTP_ROOT` + the embedded set the same way -- can reuse the
/// identical precedence instead of forking a second copy.
fn resolve_otp_source_opt(
    otp_root: Option<&str>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    // 1. Explicit `--otp-root`.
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

    // 2. DREAM_OTP_ROOT env (an on-disk path).
    if let Ok(root) = std::env::var("DREAM_OTP_ROOT") {
        let p = PathBuf::from(&root);
        if p.is_dir() {
            return Ok(OtpSource::OnDisk(p));
        }
        return Err(DaemonError::usage(format!(
            "DREAM_OTP_ROOT is set but is not a directory: {root}"
        )));
    }

    // 3. Unset root: prefer the embedded set if this build carries one.
    if let Some(embedded) = implicit_otp_source(bundle) {
        return Ok(OtpSource::Embedded(embedded));
    }

    // 4. Unset root, no embedded OTP: hard error with actionable guidance.
    Err(DaemonError::usage(
        "this build has no embedded OTP; set DREAM_OTP_ROOT=<path>, pass \
         --otp-root <path>, or pass --otp-root auto to discover an OTP install \
         via the `erl` on PATH"
            .to_string(),
    ))
}

fn implicit_otp_source(
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Option<dreamvm_code_server::EmbeddedArchive> {
    bundle.otp_archive().cloned()
}

/// Locate an OTP installation's `lib/*/ebin` dirs for interactive-shell
/// mode. Returns `(root, ebins)` or `None` when no usable install is
/// found. Only consults on-disk installs (the embedded set enumerates its own
/// virtual ebin dirs via `EmbeddedArchive::lib_ebin_dirs`).
fn otp_lib_ebins_on_disk(root: &Path) -> Option<Vec<PathBuf>> {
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

/// Append the OTP lib `ebin` dirs (kernel, stdlib, and the rest of the set) to
/// `code_path` for the `run` subcommand's default code path, honouring the
/// `DREAM_OTP_ROOT` / embedded-OTP precedence -- the same OTP resolution the
/// daemon / `erl` paths use (minus the `--otp-root` flag, which `run` does not
/// have).
///
/// This is what lets `dreamvm run` resolve a pure-Erlang stdlib call
/// (`lists:foldl/3`, `lists:duplicate/2`, ...) through the scheduler's auto-load
/// hook without an explicit `--pa <otp>/lib/stdlib/ebin`. The native higher-order
/// BIFs (`lists:sort/2`, `usort/2`, `merge/3`, `filtermap/2`, ...) already
/// dispatch without a `.beam`; every other stdlib function needs its `.beam`
/// on the path.
///
/// Discovered ebins are appended AFTER any user-supplied `-pa` / `ERL_LIBS` /
/// `dream.toml` dirs (OTP's "`-pa` prepends to the standard path" order) and
/// de-duplicated by `add_paths`, so an explicit `--pa <stdlib>/ebin` still wins.
/// If the code path already carries an OTP tree (a user-supplied `kernel` ebin),
/// or this build has neither an embedded OTP nor a `DREAM_OTP_ROOT`, the path is
/// left untouched (the prior behaviour).
pub(crate) fn augment_run_code_path_with_otp_libs(
    code_path: &mut dreamvm_code_server::CodePath,
    bundle: &dreamvm_code_server::RuntimeBundle,
) {
    // A user-supplied OTP tree (`--pa .../kernel/ebin`) already satisfies the
    // stdlib lookup; do not double-add. Mirrors the daemon's `is_app_ebin`
    // "kernel" guard in `configure_code_path`.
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
            // Register the blob so the virtual `<EMBEDDED_OTP_ROOT>/lib/...`
            // entries resolve their bytes from memory (as the daemon does).
            code_path.add_embedded_archive(embedded);
        }
        // No embedded OTP and no `DREAM_OTP_ROOT`: run with only the user path,
        // exactly as `run` behaved before this discovery was wired in.
        Err(_) => {}
    }
}

/// The legacy mise/system OTP discovery: ask the `erl` on PATH for
/// `code:root_dir()`. Opt-in via `--otp-root auto` (no longer the silent
/// default -- embedded OTP is preferred when no root is given).
///
/// The PATH query handles every install method uniformly (system
/// package, kerl, mise shims) without hardcoding version-manager
/// layouts. Two guards handle `erl` resolving back to DREAM itself: skip
/// candidates whose canonical path is the current executable, and set the
/// `DREAMVM_OTP_DISCOVERY` marker so a copied or hard-linked compatibility
/// entry exits immediately instead of booting a daemon.
fn discover_otp_root_auto() -> Option<PathBuf> {
    let me = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    for erl in path_candidates("erl") {
        if let (Ok(resolved), Some(me)) = (erl.canonicalize(), me.as_ref())
            && resolved == *me
        {
            // `erl` on PATH is this very binary. Keep
            // scanning for the real OTP install behind the compat PATH entry.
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

/// Minimal PATH lookup (std has no `which`): executable files named `name` in
/// PATH order.
fn path_candidates(name: &str) -> Vec<PathBuf> {
    let Some(path_var) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .filter(|candidate| candidate.is_file())
        .collect()
}

/// Return `true` if the flag token stream contains any scripting-mode entry
/// (`-eval`, `-run`, `-s`, or terminal `-S`) before `-extra`. Used by the CB-Gleam boot
/// injection in the OTP-tool launcher to decide whether kernel/AC is needed.
fn erl_flags_has_eval_or_run(tokens: &[String]) -> bool {
    tokens
        .iter()
        .take_while(|t| t.as_str() != "-extra")
        .any(|t| matches!(t.as_str(), "-eval" | "-run" | "-s" | "-S" | "++S"))
}

/// True when the flag stream installs a custom `-user <Mod>` process (before
/// `-extra`; post-`-extra` tokens are plain args, not flags). OTP's `peer`
/// self-spawn re-execs the emulator with `-user peer`, and the Elixir family
/// passes `-user elixir`; a custom user replaces DREAM's default non-interactive
/// `dreamvm_user_io`. Used by the OTP-tool launcher to suppress `$HOME/.erlang`
/// evaluation on those launchers -- peer children and custom-user launchers
/// keep the historical no-erlangrc / unconditional-`started` behaviour.
fn erl_flags_have_custom_user(tokens: &[String]) -> bool {
    tokens
        .iter()
        .take_while(|t| !matches!(t.as_str(), "-extra" | "++S"))
        .any(|t| t.as_str() == "-user")
}

/// True when the flag stream installs OTP's `peer` as the custom user process.
///
/// `peer:command_line/2` (`lib/stdlib/src/peer.erl`) is the only producer of
/// this pair: it assembles `NameArg ++ CmdOpts ++ ["-detached",
/// "-peer_detached", "-user", "peer", "-origin", Base64]` (or the shorter
/// `["-user", "peer"]` for a `standard_io` connection). `lib.rs`'s
/// `is_peer_self_spawn` recognises a peer child by the same pair.
///
/// Scanning stops at `-extra` / `++S`: past either, tokens are program
/// arguments rather than launcher flags.
fn erl_flags_have_peer_user(tokens: &[String]) -> bool {
    let flags = &tokens[..tokens
        .iter()
        .position(|token| matches!(token.as_str(), "-extra" | "++S"))
        .unwrap_or(tokens.len())];
    flags
        .windows(2)
        .any(|pair| pair[0] == "-user" && pair[1] == PEER_USER_MODULE)
}

/// The `-user` value a `peer` child carries, and the one custom user DREAM
/// starts in place of `user_sup`. See [`defers_custom_user_start`].
const PEER_USER_MODULE: &str = "peer";

/// KA-5 / CB-Gleam: prepend `-boot no_dot_erlang` to a scripting-mode `erl`
/// invocation that would otherwise run with no boot script and thus no live
/// `application_controller`.
///
/// OTP's `erl` always boots from a `.boot` script (`start.boot` by default),
/// which starts `kernel` and registers the real `application_controller`
/// gen_server. A scripted run (`-eval Expr`, `-run M F`, `-s M F`) therefore
/// has a live AC -- so `application:ensure_all_started/1`,
/// `application:get_env/2,3`, and `sys:get_state(application_controller)` all
/// answer. DREAM's lazy-load path has no boot script and never starts AC, so
/// the same scripted run wedges on `gen_server:call(application_controller, ...)`
/// with `{noproc, ...}`. Matching OTP means injecting a boot script for these
/// invocations.
///
/// `no_dot_erlang` is chosen (over `start`/`start_clean`) because it starts
/// kernel + AC *without* evaluating `.erlang` -- the correct behaviour for a
/// scripting-mode run, and the same boot the Elixir family already uses.
///
/// The injection is suppressed when a boot script is already in play, by EITHER
/// route:
///   - an explicit `-boot <value>` inside the `erl_flags` token stream
///     (e.g. Gleam's escript form `-boot start_clean -run escript start`), or
///   - `clap_boot_present`, the `--boot FILE` clap flag the `dreamvm daemon` /
///     `dreamvm erl` subcommands parse into `DaemonArgs::boot` separately from the
///     trailing `erl_flags`.
///
/// Both the basename-`erl` launcher and the `dreamvm erl` subcommand call this so
/// the real AC boots identically on every scripted
/// `erl` path -- the asymmetry KA-5 closed was the subcommand bypassing it.
///
/// # Why `-user peer` is a second trigger
///
/// `peer:command_line/2` (`lib/stdlib/src/peer.erl`) assembles
/// `NameArg ++ CmdOpts ++ ["-detached", "-peer_detached", "-user", "peer",
/// "-origin", Base64]` and never a scripting flag, so nothing in a peer child's
/// argv used to ask for a boot script. The child came up with no
/// `application_controller` and no `kernel_sup` -- no `rex`, no `inet_db`, no
/// `logger`, no `global_group` -- and every distributed corpus suite was
/// measuring its peer's boot rather than its own subject. OTP's `erl` boots a
/// `.boot` script unconditionally, so an OTP peer always has `kernel`.
///
/// This trigger is `-user peer` rather than `-user` in general because a
/// booting `kernel` brings `user_sup` with it, and `user_sup` applying
/// `<Mod>:start/0` is a SECOND application on top of DREAM's own
/// (`start_custom_user_process`). `peer` is the module DREAM keeps `user_sup`
/// away from (see [`defers_custom_user_start`]); the other custom-user
/// launchers -- the Elixir family -- pass `-boot no_dot_erlang` themselves, so
/// they never reach this branch and their start ordering is left alone.
pub(crate) fn inject_scripted_boot(erl_flags: Vec<String>, clap_boot_present: bool) -> Vec<String> {
    let already_booted = clap_boot_present || extract_boot_flag(&erl_flags).is_some();
    let needs_kernel =
        erl_flags_has_eval_or_run(&erl_flags) || erl_flags_have_peer_user(&erl_flags);
    if !already_booted && needs_kernel {
        let mut with_boot = vec!["-boot".to_string(), "no_dot_erlang".to_string()];
        with_boot.extend(erl_flags);
        with_boot
    } else {
        erl_flags
    }
}

/// Return the value of the last `-boot <value>` flag in the token stream, or
/// `None` when no `-boot` appears. Scanning stops at `-extra`: tokens after it
/// are plain arguments, not flags (`init.erl::parse_boot_args/1`). The last
/// occurrence wins, matching OTP's single-boot-script rule.
pub(crate) fn extract_boot_flag(tokens: &[String]) -> Option<String> {
    let mut value = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-boot" => {
                value = tokens.get(i + 1).cloned();
                i += 2;
            }
            _ => i += 1,
        }
    }
    value
}

/// Collect every `-boot_var Var Dir` binding in the token stream as a flat
/// `[Var, Dir, Var, Dir, ...]` list (the same shape clap's `--boot-var`
/// `num_args = 2` `Append` produces, so both paths feed `run_boot_script`
/// identically). Scanning stops at `-extra` (post-`-extra` tokens are plain
/// args, not flags). An incomplete trailing `-boot_var` with no value is
/// dropped.
///
/// OTP reference: `erts/preloaded/src/init.erl::get_boot_vars/2` folds each
/// `-boot_var Var Dir` into the boot-var map consulted by `fix_path/2`.
pub(crate) fn extract_boot_var_flags(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-boot_var" => {
                if let (Some(var), Some(dir)) = (tokens.get(i + 1), tokens.get(i + 2)) {
                    out.push(var.clone());
                    out.push(dir.clone());
                }
                i += 3;
            }
            _ => i += 1,
        }
    }
    out
}

/// CB-0: resolve a `-boot` value to a concrete `.boot` file path, mirroring
/// OTP's `init.erl::get_boot/2` resolution so a *named* boot
/// (`-boot start_clean`, `-boot no_dot_erlang`) finds the `.boot` file in the
/// install layout the way the real emulator does. The Class-A launchers
/// (`erlc`, `escript`, `dialyzer`, `typer`) all pass `-boot` by basename and
/// rely on this.
///
/// OTP reference (`erts/preloaded/src/init.erl::get_boot/2`):
///
/// ```erlang
/// BootFile = case BootFile0 of
///     "$ROOT/" ++ BootFile1 -> Root ++ "/bin/" ++ BootFile1 ++ ".boot";
///     _ -> BootFile0 ++ ".boot"
/// end,
/// case get_boot(BootFile) of                 % try as-given (+ ".boot")
///     {ok, CmdList} -> CmdList;
///     not_found ->                            % fall back to $ROOT/bin
///         BootF = Root ++ "/bin/" ++ BootFile,
///         ...
/// ```
///
/// So the resolution order for a value `V` is:
///   1. `$ROOT/`-prefixed: rewrite to `<root>/bin/<rest>.boot`.
///   2. `<V>.boot` relative to the current working directory (the as-given
///      case -- an explicit relative/absolute name).
///   3. `<root>/bin/<V>.boot` (the named-boot fallback OTP ships
///      `start`/`start_clean`/`no_dot_erlang`/`start_sasl` under).
///
/// `otp` selects where `$ROOT`-relative and named boots resolve: an on-disk
/// install (today's behaviour) or the embedded set (a virtual
/// `<EMBEDDED_OTP_ROOT>/bin/<name>.boot` path, whose bytes
/// [`run_boot_script`] reads from the in-memory blob).
///
/// An explicit existing `.boot` path (`--boot /path/to/start.boot`) short-
/// circuits at step 2 unchanged, preserving the prior `--boot FILE` behaviour.
fn resolve_boot_value(value: &str, otp: &OtpSource) -> Option<PathBuf> {
    // Case 1: explicit "$ROOT/<rest>" -> <root>/bin/<rest>.boot.
    if let Some(rest) = value.strip_prefix("$ROOT/") {
        return resolve_named_boot(rest, otp);
    }

    // Case 2: as-given. Append ".boot" unless the value already carries it,
    // and accept it if it exists relative to the CWD (or as an absolute path).
    let as_given = if value.ends_with(".boot") {
        PathBuf::from(value)
    } else {
        PathBuf::from(format!("{value}.boot"))
    };
    if as_given.is_file() {
        return Some(as_given);
    }

    // Case 3: named-boot fallback under <root>/bin. OTP appends ".boot" to the
    // (already-".boot"-stripped) name; we strip a trailing ".boot" first so a
    // value of either form resolves identically.
    let base = value.strip_suffix(".boot").unwrap_or(value);
    resolve_named_boot(base, otp)
}

/// Resolve a named boot (`no_dot_erlang`, `start_clean`, ...) to a concrete
/// `.boot` path under `<root>/bin`, for either OTP source.
///
/// For an on-disk root the path is checked against the filesystem. For the
/// embedded set the path is a *virtual* `<EMBEDDED_OTP_ROOT>/bin/<name>.boot`,
/// accepted only when the embedded blob actually carries that boot file; the
/// virtual `bin/` parent lets `derive_boot_root_dir` infer `$ROOT` so the boot
/// script's `{path, ["$ROOT/lib/..."]}` directives expand to the embedded lib
/// ebins. `base` may be ".boot"-suffixed or not.
fn resolve_named_boot(base: &str, otp: &OtpSource) -> Option<PathBuf> {
    let base = base.strip_suffix(".boot").unwrap_or(base);
    let rel = format!("bin/{base}.boot");
    match otp {
        OtpSource::OnDisk(root) => {
            let candidate = root.join(&rel);
            candidate.is_file().then_some(candidate)
        }
        OtpSource::Embedded(embedded) => {
            let virtual_path = Path::new(dreamvm_code_server::EMBEDDED_OTP_ROOT).join(&rel);
            embedded
                .read_file(&virtual_path)
                .is_some()
                .then_some(virtual_path)
        }
    }
}

/// Plumb the parsed `--vm-args` file + inline `-flag value` tokens into the
/// scheduler so the `init:get_argument/1` dispatch intercept (dreamvm-interp)
/// can answer real flags rather than OTP's "flag not set" `error` for every
/// key. Same sources `configure_code_path` reads -- we parse them once per
/// boot but the cost is negligible (a few-line `vm.args` file plus an argv
/// re-shape) and keeps the two surfaces (code path + init args) in lockstep.
///
/// The flag name is stored with its leading `-`/`+` stripped so the lookup
/// key matches OTP's `init:get_argument(progname)` shape.
///
/// ## Synthesised `-progname`
///
/// `-progname` is **always injected** (from `std::env::current_exe()`, with a
/// "dreamvm" fallback) unless the operator already supplied it via `--vm-args`
/// or the trailing `erl_flags`. OTP's `erlexec` always adds `-progname
/// <path>` before any user flags; without it, `init:get_argument(progname)`
/// returns `error` and `peer.erl::exec/0` falls through to `default_erts()`
/// which tries to spawn a child via `erlexec` (which does not exist in a
/// DREAM deployment).
///
/// Reference: `erts/etc/common/erlexec.c::setup` (the `add_Eargs("-progname")`
/// block) and `lib/stdlib/src/peer.erl::exec/0`.
///
/// ## `-heart`
///
/// `-heart` is forwarded to `init_args` on Unix. OTP's
/// `heart.erl::check_start_heart/0` reads `init:get_argument(heart)` at
/// startup and, when the flag is present, runs
/// `open_port({spawn, "heart -pid <ospid> ..."}, [{packet, 2}])`. DREAM ships
/// that program as a compatibility entry on the VM-owned `PATH`, so the real
/// `heart.beam` starts, beats a real watchdog, and that watchdog executes
/// `HEART_COMMAND` if the beats stop.
///
/// Off Unix the flag is withheld. `heart` reboots by signalling the VM and
/// running a shell command, neither of which DREAM implements there, so
/// `check_start_heart` throws `no_heart` and OTP takes its "not configured"
/// path rather than registering a watchdog that cannot watch.
///
/// B-DIST: resolve the host part for qualifying a bare `-sname`/`-name` node
/// name into the `name@host` form the native `DreamNode` requires.
///
/// OTP's `net_kernel` qualifies a short `-sname` name with the local *short*
/// hostname and a long `-name` name with the host's *fully-qualified* domain
/// name, both derived from `inet:gethostname/0` (`gethostname(2)`) plus, for
/// long names, the resolver's domain (`lib/kernel/src/net_kernel.erl` /
/// `inet_config`). DREAM mirrors the short-name case exactly; the long-name
/// case uses the full kernel hostname (no `inet`-driver resolver is wired in
/// the native dist path, so the box's `/proc` hostname is the resolvable
/// identity). The short-name case truncates that value at the first dot,
/// matching `inet_config:set_hostname/1`.
///
/// Source precedence for the hostname (each matching the short-name case):
/// 1. `/proc/sys/kernel/hostname` -- the Linux kernel's live hostname, exactly
///    what `gethostname(2)` (and thus `inet:gethostname/0`) returns.
/// 2. `$HOSTNAME` -- the shell-exported fallback when `/proc` is unreadable.
/// 3. `"localhost"` -- a last-resort sentinel so a node always gets a valid
///    `name@host` rather than failing to start.
///
/// The leading whitespace/newline `/proc` appends is trimmed.
/// The host part for a bare node name, or the error OTP refuses it with.
///
/// `net_kernel:create_hostpart/2` builds this from `inet_db:gethostname()` and,
/// under long names, `inet_db:res_option(domain)`. DREAM has to answer before
/// the VM exists -- the native `DreamNode` is constructed with a fully
/// qualified name -- so the resolver view comes from
/// `dreamvm_bif_inet::resolver_identity`, which replicates `inet_config`'s own
/// derivation (hostname split, `resolv.conf`'s `domain` line, then the Linux
/// canonical-name recovery) from the same inputs and the same
/// `ERL_INET_ETC_DIR` override.
///
/// The rules themselves live in `dreamvm-config` beside the explicit-host
/// clauses of the same OTP function, so both halves of `create_hostpart/2` stay
/// together.
///
/// `"localhost"` remains the last-resort hostname for a box whose kernel
/// hostname is unreadable, matching what this path has always done; it does not
/// invent a domain, so the long arm still refuses there exactly as OTP does.
fn host_part_for_bare_name(
    mode: NodeNameMode,
) -> Result<String, dreamvm_config::BareNameHostError> {
    let identity = dreamvm_bif_inet::resolver_identity();
    let hostname = shell_hostname_fallback(identity.hostname);
    dreamvm_config::bare_name_host_part(&hostname, &identity.domain, mode)
}

/// `$HOSTNAME` then `"localhost"`, for a box whose kernel hostname is
/// unreadable. `inet_config` has no such fallback -- it takes `"nohost"` and
/// refuses -- but DREAM has always preferred naming the node over failing to
/// start, and a hostname this path invents is still subject to the long arm's
/// domain requirement.
fn shell_hostname_fallback(hostname: String) -> String {
    let shell = std::env::var_os("HOSTNAME")
        .map(|hostname| hostname.to_string_lossy().trim().to_string())
        .filter(|hostname| !hostname.is_empty());
    hostname_or_fallback(hostname, shell)
}

/// The pure half of [`shell_hostname_fallback`], so the precedence is testable
/// without mutating the process environment.
///
/// `$HOSTNAME` is shortened at the first dot the way `inet_db:gethostname/0`
/// reports the kernel hostname, because that variable commonly carries an FQDN
/// and the long arm appends the resolver domain to whatever it is given.
fn hostname_or_fallback(hostname: String, shell_hostname: Option<String>) -> String {
    if !hostname.is_empty() && hostname != "nohost" {
        return hostname;
    }
    shell_hostname
        .map(|hostname| match hostname.split_once('.') {
            Some((short, _)) => short.to_owned(),
            None => hostname,
        })
        .unwrap_or_else(|| "localhost".to_owned())
}

/// The infallible host part used to qualify a REMSH TARGET and the runtime
/// `net_kernel:start/1` name, neither of which is this node's own boot-time
/// name and neither of which OTP refuses through `create_hostpart/2`.
///
/// A long-name box with no resolver domain has no qualified host to offer, so
/// this keeps the bare hostname there rather than failing a remote-shell
/// address the operator can always spell out in full.
fn local_hostname_for_node(mode: NodeNameMode) -> String {
    let identity = dreamvm_bif_inet::resolver_identity();
    let hostname = shell_hostname_fallback(identity.hostname);
    let host_part = dreamvm_config::bare_name_host_part(&hostname, &identity.domain, mode);
    host_part.unwrap_or(hostname)
}

/// Reference: `lib/kernel/src/heart.erl::check_start_heart/0`.
///
/// ## `-name` / `-sname` withheld when DREAM owns distribution (B-DIST)
///
/// `native_dist_owns` is `true` whenever DREAM is going to bring up its own
/// native Rust distribution (the `SupervisedNetKernelHost`/`DreamNode` acceptor
/// plus EPMD registration in `run_node`), which is exactly when a node name
/// resolved (`config.node.is_some()`). In that case the `-name`/`-sname` flags
/// (and the now-orphaned `-proto_dist`) are withheld from `init_args`.
///
/// OTP's `kernel_sup` runs `erl_distribution:start_link/0`, which does
/// `do_start_link([{sname,shortnames},{name,longnames}])` -- reading
/// `init:get_argument(sname)` then `(name)`. When neither is present it returns
/// `ignore`, so the whole `net_sup` tree (auth, the epmd client, and crucially
/// `net_kernel`) is never started. `net_kernel:init/1` is what calls
/// `prim_inet:open/3` -- which DREAM deliberately stubs to `{error, eafnosupport}`
/// (a kernel `on_load` stub, since DREAM serves sockets natively, not via the
/// `inet` port driver). Leaving `-sname` in the init args therefore boots OTP's
/// `net_kernel`, which hits that stub, fails with `nodistribution`, and crashes
/// the kernel application before any distributed tool (Common Test, any
/// `-sname`/`-name` launcher) runs.
///
/// Withholding the flags mirrors exactly what the `daemon --name` path already
/// does implicitly: a `--name`/`--sname` clap flag is threaded into
/// `config.node` (and the native `DreamNode`) but NEVER reaches the BEAM init
/// args, so OTP's `erl_distribution:start_link/0` returns `ignore` and DREAM's
/// native distribution is the sole transport. `erlang:is_alive/0`, `node/0`,
/// and EPMD registration are answered by the native path (`seed_node_alive`,
/// `seed_live_node`, `DreamNode::with_epmd` in `run_node`), so the observable
/// boot state (alive, correct node name, EPMD-registered) matches OTP.
///
/// References: `lib/kernel/src/erl_distribution.erl:37-38,110-132` (the
/// `init:get_argument(sname|name)` -> `ignore` path),
/// `lib/kernel/src/net_kernel.erl` (`prim_inet:open` via `inet_tcp_dist`).
#[derive(Clone, Debug, Eq, PartialEq)]
enum DeferredRemoteShell {
    Erlang(String),
    Iex(String),
}

/// Whether the effective Erlang arguments request an interactive remote shell.
///
/// This pre-scan lets the daemon reserve native distribution before
/// `configure_init_args` runs even when no explicit `-name`/`-sname` was given.
/// `configure_init_args` remains the authority on whether shell-control flags
/// permit deferral; this only answers whether a `-remsh TARGET` candidate exists.
fn has_erl_remsh_arg(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<bool, DaemonError> {
    if !args.shell {
        return Ok(false);
    }

    if let Some(path) = effective_vm_args
        && read_vm_args(path)?.flags.iter().any(|flag| {
            flag.name.trim_start_matches(['-', '+']) == "remsh" && !flag.args.is_empty()
        })
    {
        return Ok(true);
    }

    Ok(erl_flags_to_vm_args(&args.erl_flags)
        .flags
        .iter()
        .any(|flag| flag.name.trim_start_matches(['-', '+']) == "remsh" && !flag.args.is_empty()))
}

/// The name DREAM was invoked as, for `init:get_argument(progname)`.
///
/// `argv[0]`'s basename, matching OTP's launcher exactly: `erl.src.src` exports
/// `PROGNAME="${0##*/}"`, and `erlexec.c` falls back to the literal `"erl"`.
///
/// Deliberately NOT `std::env::current_exe()`, which resolves symlinks. DREAM
/// ships multi-call `erl` / `erlc` / `escript` / `elixir` / `mix` entries that
/// dispatch on `argv[0]`, so resolving the link would report `dreamvm` for
/// every one of them and lose the distinction OTP's own rule preserves.
fn invoked_program_name() -> String {
    // `erlexec.c::get_parameters` reads PROGNAME from the environment before
    // anything else; the `erl` script is simply what usually exports it. Any
    // launcher can therefore name the program, and honouring it here is what
    // lets a wrapper present itself the way OTP's own wrappers do.
    if let Some(name) = std::env::var_os("PROGNAME") {
        let name = name.to_string_lossy().into_owned();
        if !name.is_empty() {
            return name;
        }
    }
    std::env::args_os()
        .next()
        .map(std::path::PathBuf::from)
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "dreamvm".to_owned())
}

fn configure_init_args(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    native_dist_owns: bool,
    node_name_mode: Option<NodeNameMode>,
) -> Result<Option<DeferredRemoteShell>, DaemonError> {
    let mut heart_seen = false;
    let mut pairs: Vec<(String, Vec<String>)> = Vec::new();

    // B-DIST: when DREAM owns native distribution, withhold the dist-trigger
    // flags from the OTP init args so `erl_distribution:start_link/0` returns
    // `ignore` and OTP's `net_kernel` (which hits the deliberate `prim_inet`
    // `eafnosupport` stub) never starts. The node name still reaches the native
    // path via `config.node`. See the function-level doc for the full rationale
    // and OTP references. `-proto_dist` is only meaningful alongside a node name,
    // so it is withheld in lockstep -- a lone `-proto_dist` would otherwise be a
    // dead flag once the dist trigger is removed.
    let withhold_dist_flag =
        |name: &str| native_dist_owns && matches!(name, "-name" | "-sname" | "-proto_dist");
    // Plain arguments from `-extra` occurrences, accumulated in source order.
    //
    // OTP semantics (`init.erl:parse_boot_args/1`): when `-extra` is
    // encountered, all remaining tokens (from that occurrence onward) become
    // plain args. Multiple `-extra` occurrences accumulate their tokens in
    // order (init.erl docs :115-139). DREAM mirrors this: each `-extra`
    // flag's `args` vector is appended to `plain_args`; the flag itself is
    // NOT placed into `pairs` (it is not a named argument -- `init.erl:824`
    // shows it maps to `Args`, not `Flags`).
    let mut plain_args: Vec<String> = Vec::new();

    if let Some(path) = effective_vm_args {
        // read_vm_args expands nested -args_file chains so init:get_argument/1
        // sees all flags from the full include tree, not just the top-level file.
        let parsed = read_vm_args(path)?;
        for flag in &parsed.flags {
            if flag.name == "-heart" {
                heart_seen = true;
                if cfg!(unix) {
                    pairs.push((flag.name.clone(), flag.args.clone()));
                }
            } else if flag.name == "-extra" {
                plain_args.extend(flag.args.iter().cloned());
            } else if withhold_dist_flag(&flag.name) {
                // B-DIST: dropped so OTP's net_kernel does not start.
            } else {
                pairs.push((flag.name.clone(), flag.args.clone()));
            }
        }
    }
    if !args.erl_flags.is_empty() {
        for flag in &erl_flags_to_vm_args(&args.erl_flags).flags {
            if flag.name == "-heart" {
                heart_seen = true;
                if cfg!(unix) {
                    pairs.push((flag.name.clone(), flag.args.clone()));
                }
            } else if flag.name == "-extra" {
                plain_args.extend(flag.args.iter().cloned());
            } else if withhold_dist_flag(&flag.name) {
                // B-DIST: dropped so OTP's net_kernel does not start.
            } else {
                let name = if flag.name == "++S" {
                    "-S".to_owned()
                } else {
                    flag.name.clone()
                };
                pairs.push((name, flag.args.clone()));
            }
        }
    }

    // The watchdog is a Unix capability. Off Unix the flag is withheld, and an
    // operator who asked for auto-restart must be told they did not get it.
    if heart_seen && !cfg!(unix) {
        tracing::warn!(
            "-heart flag received; the heart watchdog is only supported on Unix, so \
             auto-restart is disabled for this session. Use the platform's own service \
             restart policy instead."
        );
    }

    // Forward `RELEASE_*` env vars as init_args flags so OTP and user code can
    // read them via `init:get_argument(release_vsn)` etc.  mix/Elixir release
    // boot scripts export these before starting the node; they are part of the
    // standard OTP release environment contract.  The flag name is stored
    // without a leading `-` to match OTP's `init.erl get_argument/1` convention
    // (OTP stores flags as atoms without the dash -- `init.erl:391`).
    let release_vars: &[(&str, &str)] = &[
        ("RELEASE_VSN", "-release_vsn"),
        ("RELEASE_ROOT", "-release_root"),
        ("RELEASE_TMP", "-release_tmp"),
        ("RELEASE_PROG", "-release_prog"),
        ("RELEASE_COMMAND", "-release_command"),
        ("RELEASE_DISTRIBUTION", "-release_distribution"),
        ("RELEASE_NODE", "-release_node"),
    ];
    for (env_var, flag_name) in release_vars {
        if let Ok(val) = std::env::var(env_var)
            && !val.is_empty()
        {
            pairs.push((flag_name.to_string(), vec![val]));
        }
    }

    // Synthesise `-progname <path>` when the operator has not already supplied
    // it via vm.args / erl_flags. OTP's erlexec always injects this flag before
    // any user flags (`erlexec.c::setup`, line ~1156); without it,
    // `init:get_argument(progname)` returns the atom `error` and peer.erl falls
    // through to `default_erts()` (spawning a child via `erlexec` that does not
    // exist in a DREAM deployment).
    //
    // The value is the BASENAME of the running binary, not its path. OTP's
    // launcher is explicit about this: `erts/etc/unix/erl.src.src` exports
    // `PROGNAME="${0##*/}"`, and `erlexec.c` falls back to the literal `"erl"`
    // (`DEFAULT_PROGNAME`) when the variable is unset -- so `progname` is a
    // program *name* on every OTP path, never a filesystem path.
    //
    // DREAM used to pass the absolute `current_exe()` here, which broke any
    // consumer that compares the value rather than merely executing it.
    // `argparse:format_help/2` drops the leading command-path element only
    // when it equals `progname`, so an absolute path made it descend into a
    // command named after the launcher and raise `{badkey, "erl"}` where OTP
    // rendered usage text. `peer.erl` is unaffected: `exec/0` resolves the
    // value through `os:find_executable/1`, which is a PATH lookup for a bare
    // name and the identity for a path -- a name is what it was written for.
    //
    // If `current_exe()` fails (rare, platform-dependent), fall back to
    // "dreamvm", the same shape as OTP's own `DEFAULT_PROGNAME` sentinel.
    //
    // OTP reference: `erts/etc/common/erlexec.c::setup` (add_Eargs("-progname")
    // followed by add_Eargs(progname)); `erts/etc/unix/erl.src.src`;
    // `lib/stdlib/src/peer.erl::exec/0` for how `{ok, [[Prog]]}` is consumed.
    let progname_already_set = pairs
        .iter()
        .any(|(name, _)| name == "-progname" || name == "progname");
    if !progname_already_set {
        pairs.insert(0, ("-progname".to_string(), vec![invoked_program_name()]));
    }

    // Synthesise `-home <$HOME>` when the operator has not already supplied it.
    // OTP's erlexec always injects `-home` from the `HOME` environment variable
    // before any user flags (`erts/etc/common/erlexec.c::setup`, the
    // `add_Eargs("-home")` / `get_home()` block). Tools read it back via
    // `init:get_argument(home)`: rebar3's `rebar_dir:home_dir/0` does
    // `{ok, [[Home]]} = init:get_argument(home)` (a hard match), so without the
    // flag the call `badmatch`es on `error` and rebar3 aborts during
    // `init_config/0`. `filename:basedir/2` and `c:erlangrc/0` read it too.
    // Absent `HOME`, OTP leaves `home` unset; we mirror that by injecting
    // nothing rather than a sentinel.
    let home_already_set = pairs
        .iter()
        .any(|(name, _)| name == "-home" || name == "home");
    if !home_already_set && let Some(home) = std::env::var_os("HOME") {
        pairs.insert(
            1,
            (
                "-home".to_string(),
                vec![home.to_string_lossy().into_owned()],
            ),
        );
    }

    // A remote shell cannot connect while the synchronous boot executor owns
    // the scheduler because DREAM's native distribution transport is serviced
    // by the later daemon loop. Erlang names its target in the `-remsh` init
    // argument. IEx takes a separate route: `-user elixir` calls `iex:shell/0`,
    // which reads `--remsh` from the plain arguments after `-extra`.
    //
    // Start the real user_drv in a temporary no-shell mode for either shape,
    // then hand it the appropriate shell specification once distribution is
    // ready. Other explicit user/shell-control flags retain OTP source order.
    let explicit_user_mode = pairs.iter().any(|(name, _)| {
        matches!(
            name.trim_start_matches(['-', '+']),
            "user" | "nouser" | "noshell" | "noinput" | "oldshell" | "master"
        )
    });
    let erl_remsh = (native_dist_owns && args.shell && !explicit_user_mode)
        .then(|| {
            pairs
                .iter()
                .find(|(name, _)| name.trim_start_matches(['-', '+']) == "remsh")
                .and_then(|(_, values)| values.first())
                .cloned()
        })
        .flatten()
        .map(DeferredRemoteShell::Erlang);

    let effective_user_is_elixir = pairs
        .iter()
        .rev()
        .find_map(|(name, values)| match name.trim_start_matches(['-', '+']) {
            "user" => Some(values.first().is_some_and(|value| value == "elixir")),
            "nouser" | "noshell" | "noinput" | "oldshell" | "master" => Some(false),
            _ => None,
        })
        .unwrap_or(false);
    let iex_remsh = (native_dist_owns
        && effective_user_is_elixir
        && plain_args.iter().any(|argument| argument == "+iex"))
    .then(|| {
        plain_args
            .windows(2)
            .find(|arguments| arguments[0] == "--remsh")
            .map(|arguments| arguments[1].clone())
    })
    .flatten()
    .map(DeferredRemoteShell::Iex);

    let deferred_remsh = iex_remsh.or(erl_remsh);
    if deferred_remsh.is_some() {
        // Appended last because user_sup uses last matching shell-control flag.
        pairs.push(("-noshell".to_owned(), Vec::new()));
    }

    // Keep `-user peer` away from `user_sup` for the duration of the boot
    // script: DREAM applies `peer:start/0` itself, later.
    //
    // OTP's `kernel_sup` orders its children `[..., InetDb | DistChildren] ++
    // ... ++ [SigSrv | Peer] ++ [User, ...]` (`lib/kernel/src/kernel.erl`), so
    // by the time `user_sup` runs, `erl_distribution` has already brought
    // distribution up. DREAM owns distribution NATIVELY and binds it long after
    // the boot script, which inverts that order. A `peer:start_link/1` child
    // (`-user peer`) makes a synchronous `gen_server:call(OriginProcess,
    // {starting, node()})` inside `peer:start/0`
    // (`lib/stdlib/src/peer.erl::start_peer_channel_handler/0`), so applying it
    // from `user_sup:start_user/3` during the boot script parks forever: no
    // serve loop exists to dial the origin, flush the send, or deliver the
    // reply, and `peer:start/0`'s `catch _:_ -> erlang:halt(1)` turns the
    // timeout into a dead child.
    //
    // Suppressing it here restores OTP's *relative* order -- distribution
    // before the user process -- with DREAM's native transport in place of
    // `net_sup`: `spawn_custom_user_process_concurrent` runs the apply after
    // the dist listener is bound and the sync_nodes barrier has passed, and
    // `start_custom_user_process` does it inline on the non-distributed path.
    //
    // It also removes a double-start. With a boot script in play, `user_sup`
    // and DREAM's own start EACH applied `peer:start/0`, and the second
    // `register(user, RelayPid)` raises `badarg` into that same `halt(1)`.
    //
    // `-nouser` (not "drop the `user` entry") is the right suppressor because
    // `user_sup:check_flags/3` folds last-match-wins over
    // `init:get_arguments/0` and defaults to `{user_drv, start, []}`: dropping
    // the entry would start `user_drv`, which registers `user` and collides
    // with DREAM's start just the same. `{nouser, []}` makes `user_sup:init/1`
    // return `ignore`, leaving the name free.
    let custom_user = pairs
        .iter()
        .find(|(name, _)| name.trim_start_matches(['-', '+']) == "user")
        .and_then(|(_, values)| values.first())
        .map(String::as_str);
    if defers_custom_user_start(custom_user) {
        pairs.push(("-nouser".to_owned(), Vec::new()));
    }

    let config_descriptors = args
        .loaded_sys_config
        .iter()
        .flatten()
        .filter_map(|loaded| loaded.configfd_cache.clone());
    let init_args = dreamvm_sched::InitArgs::from_pairs(pairs)
        .with_plain_arguments(plain_args)
        .with_interactive_shell(args.shell)
        .with_node_name_mode(node_name_mode)
        .with_config_descriptors(config_descriptors);
    scheduler.set_init_args(init_args);
    Ok(deferred_remsh)
}

/// Resolve `init:script_name/0` before BEAM code reaches a scheduler thread.
///
/// This follows the same named-boot search as [`run_boot_script`], including
/// the default `$ROOT/bin/start.boot` path when no explicit boot flag exists.
fn seed_init_script_name(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<(), DaemonError> {
    let otp = resolve_otp_source(args, bundle)?;
    let requested = args.boot.as_deref().unwrap_or_else(|| Path::new("start"));
    let script_name = if requested.is_file() {
        requested.to_path_buf()
    } else {
        resolve_boot_value(&requested.to_string_lossy(), &otp).ok_or_else(|| {
            DaemonError::usage(format!(
                "cannot resolve init script name {:?}: no such .boot file",
                requested.display()
            ))
        })?
    };

    let current = Arc::clone(&*scheduler.init_args());
    let updated = current
        .as_ref()
        .clone()
        .with_script_name(script_name.to_string_lossy().into_owned());
    scheduler.set_init_args(updated);
    Ok(())
}

/// Execute the OTP erl-shim flags (`-s`, `-run`, `-eval`) that were passed on
/// the command line or in the `--vm-args` file. These are OTP's "start own
/// processes" and "evaluate expression" boot instructions, analogous to the
/// `{s, ...}` / `{run, ...}` / `{eval, ...}` instructions OTP's `init.erl`
/// extracts from `parse_boot_args/1` and executes after the boot script.
///
/// ## Source order
///
/// OTP processes all three flag types in the order they appear on the command
/// line (init.erl § "Processes specified with -s or -run are finally started").
/// DREAM preserves that order: flags from `--vm-args` come first (the file
/// rung), then the inline `erl_flags` tokens.
///
/// ## Flags handled
///
/// | Flag                   | Action                                            |
/// |------------------------|---------------------------------------------------|
/// | `-s M`                 | `Apply(M, start, [])`                             |
/// | `-s M F`               | `Apply(M, F, [[]])`  (empty list, OTP convention) |
/// | `-s M F A1 A2 ...`     | `Apply(M, F, [[A1, A2, ...]])` (args as atom-list)|
/// | `-run M`               | `Apply(M, start, [])`                             |
/// | `-run M F`             | `Apply(M, F, [])`    (no args, OTP convention)    |
/// | `-run M F A1 A2 ...`   | `Apply(M, F, [A1, A2, ...])` (args as strings)    |
/// | `-noshell`             | No-op here (already in InitArgs; daemon has no    |
/// |                        | interactive shell to suppress).                    |
/// | `-eval Expr`           | `Apply(dreamvm_boot_driver, eval, [ExprBinary])`  |
///
/// ## `-eval`
///
/// `-eval Expr` is dispatched as
/// `Apply(dreamvm_boot_driver, eval, [ExprBinary])`. The helper runs the OTP
/// scan+parse+eval pipeline and re-raises failures like `init:start_it/1`;
/// `erl_eval:eval_str/1` cannot be used because it converts failures to an
/// ordinary `{error, String}` return that boot-script apply semantics discard.
/// `-eval` is also recorded in `init_args` so `init:get_argument(eval)`
/// answers correctly. See `run_erl_shim_inner` for the dispatch.
///
/// ## Interpreter execution
///
/// The dispatch mechanism is the same `BootExecutor::run` that `run_start_apps`
/// uses. `-s`, `-run`, and `-eval` always execute through the embedded BEAM
/// interpreter; a boot-executor failure fails the launch rather than skipping
/// a requested action.
///
/// Bound for dynamic-distribution worker activation and applied quiescence.
///
/// The bridge applies the same bound independently to endpoint acknowledgements
/// and the VM-wide scheduler fence. The CLI owner never waits indefinitely for
/// a worker which has stopped driving control work.
const DYNAMIC_DIST_TRANSITION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const DYNAMIC_DIST_PRIMARY_SLOT_QUANTUM: usize = 64;

struct DynamicDistPrimaryCadence {
    slots_until_check: usize,
}

impl DynamicDistPrimaryCadence {
    fn new() -> Self {
        Self {
            slots_until_check: 0,
        }
    }

    fn check_due(&self) -> bool {
        self.slots_until_check == 0
    }

    fn complete_primary_slot(&mut self) {
        self.slots_until_check = if self.slots_until_check == 0 {
            DYNAMIC_DIST_PRIMARY_SLOT_QUANTUM - 1
        } else {
            self.slots_until_check - 1
        };
    }
}

/// Owner-visible state for the dormant dynamic-distribution worker lane.
///
/// Worker loops distinguish a normal non-distributed VM, activation commands,
/// active serving, quiescence, and terminal teardown.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DynamicDistWorkerPhase {
    Dormant = 0,
    Activating = 1,
    Running = 2,
    Quiescing = 3,
    Terminal = 4,
}

impl DynamicDistWorkerPhase {
    fn from_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Dormant,
            1 => Self::Activating,
            2 => Self::Running,
            3 => Self::Quiescing,
            4 => Self::Terminal,
            _ => unreachable!("dynamic distribution worker phase is private and validated"),
        }
    }
}

/// CLI-owned control for the dynamic worker bridge.
///
/// The sibling-thread owner retains one clone for its lifetime. An activated
/// [`OnDemandDist`] retains another so network teardown cannot outrun worker
/// quiescence and the final primary drain.
#[derive(Clone)]
struct DynamicDistWorkers {
    bridge: DistributionWorkerBridge,
    phase: Arc<std::sync::atomic::AtomicU8>,
    endpoint_notifies: Arc<Vec<Arc<tokio::sync::Notify>>>,
}

impl DynamicDistWorkers {
    fn phase(&self) -> DynamicDistWorkerPhase {
        DynamicDistWorkerPhase::from_raw(self.phase.load(std::sync::atomic::Ordering::Acquire))
    }

    fn set_phase(&self, phase: DynamicDistWorkerPhase) {
        self.phase
            .store(phase as u8, std::sync::atomic::Ordering::Release);
        self.wake_endpoints();
    }

    fn begin_activation(&self) -> Result<(), String> {
        self.phase
            .compare_exchange(
                DynamicDistWorkerPhase::Dormant as u8,
                DynamicDistWorkerPhase::Activating as u8,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map(|_| self.wake_endpoints())
            .map_err(|raw| {
                format!(
                    "dynamic distribution worker lane is {:?}, not dormant",
                    DynamicDistWorkerPhase::from_raw(raw)
                )
            })
    }

    fn restore_dormant(&self) {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Activating);
        self.set_phase(DynamicDistWorkerPhase::Dormant);
    }

    async fn activate(
        &self,
        runtime: &mut DistributionRuntime,
        primary: &mut Scheduler,
    ) -> Result<(), String> {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Activating);
        let transition = self
            .bridge
            .activate(runtime, primary)
            .map_err(|error| format!("distribution worker activation failed: {error}"))?;
        let outcome = loop {
            if let Some(outcome) = transition.try_wait() {
                break outcome
                    .map_err(|error| format!("distribution worker activation failed: {error}"))?;
            }
            // Activation endpoints install identity before publishing their
            // first scheduler-owned operation batch. A full bounded FIFO
            // retains that batch and deliberately delays the endpoint ack.
            // Make capacity while polling the transition, but do not run a
            // BEAM slot until every sibling has acknowledged the live
            // identity and capability.
            runtime
                .drive_dynamic_worker_ops(primary)
                .await
                .map_err(|error| format!("distribution worker activation drain failed: {error}"))?;
            tokio::task::yield_now().await;
        };
        match outcome {
            DistributionWorkerTransitionOutcome::Activated(_) => {
                self.set_phase(DynamicDistWorkerPhase::Running);
                Ok(())
            }
            DistributionWorkerTransitionOutcome::Quiesced(_) => {
                Err("distribution worker activation returned quiescence".to_owned())
            }
            DistributionWorkerTransitionOutcome::IncarnationReset(_) => {
                Err("distribution worker activation returned incarnation reset".to_owned())
            }
        }
    }

    fn begin_quiescence(&self) -> Result<dreamvm_node::DistributionWorkerTransition, String> {
        self.phase
            .compare_exchange(
                DynamicDistWorkerPhase::Running as u8,
                DynamicDistWorkerPhase::Quiescing as u8,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map_err(|raw| {
                format!(
                    "dynamic distribution worker lane is {:?}, not running",
                    DynamicDistWorkerPhase::from_raw(raw)
                )
            })?;
        self.wake_endpoints();
        self.bridge
            .quiesce()
            .map_err(|error| format!("distribution worker quiescence failed: {error}"))
    }

    fn finish_quiescence_terminal(&self) {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Quiescing);
        self.set_phase(DynamicDistWorkerPhase::Terminal);
    }

    fn finish_stop(&self) {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Quiescing);
        self.set_phase(DynamicDistWorkerPhase::Dormant);
    }

    fn begin_incarnation_reset(
        &self,
    ) -> Result<dreamvm_node::DistributionWorkerTransition, String> {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Quiescing);
        self.bridge
            .reset_incarnation()
            .map_err(|error| format!("distribution worker incarnation reset failed: {error}"))
    }

    fn fail_terminal(&self) {
        self.set_phase(DynamicDistWorkerPhase::Terminal);
    }

    fn wake_endpoints(&self) {
        for notify in self.endpoint_notifies.iter() {
            notify.notify_one();
        }
    }
}

/// The N-1 sibling scheduler threads assembled before synchronous `-eval`,
/// `-run`, or `-s` execution at `+S N`.
///
/// The threads keep the final scheduler topology and cross-scheduler control
/// lanes live across the boot-to-serving transition. They are wound down only
/// at final shutdown by [`ShimSiblings::shutdown`].
///
/// Inert (all fields empty) at `N == 1`, on the distributed path, or when the
/// shim requested halt (the siblings were already torn down).
struct ShimSiblings {
    /// Stop flag shared with every sibling thread (set to wind them down).
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Each sibling's cross-scheduler inbox notify, poked on shutdown so a sibling
    /// parked in `park_for_io` wakes immediately and observes `stop`.
    inbox_notifies: Vec<std::sync::Arc<tokio::sync::Notify>>,
    /// The running sibling thread join handles.
    handles: Vec<std::thread::JoinHandle<StoppedRuntimeObservation>>,
    /// Dynamic-distribution bridge for the exact scheduler set these threads
    /// own. Absent at `N == 1`.
    dynamic_dist: Option<DynamicDistWorkers>,
}

impl ShimSiblings {
    /// An inert handle (no siblings) -- the N=1 / dist / halt case.
    fn none() -> Self {
        ShimSiblings {
            stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inbox_notifies: Vec::new(),
            handles: Vec::new(),
            dynamic_dist: None,
        }
    }

    /// Whether any sibling threads are running.
    fn is_active(&self) -> bool {
        !self.handles.is_empty()
    }

    fn dynamic_dist(&self) -> Option<&DynamicDistWorkers> {
        self.dynamic_dist.as_ref()
    }

    /// Wind the sibling threads down: set `stop`, poke every inbox notify so a
    /// parked sibling wakes and returns, then join (bounded -- a genuinely wedged
    /// sibling must not hang shutdown, so on the deadline we detach and let process
    /// exit reap it).
    fn shutdown(
        self,
        #[cfg(feature = "test-observability")] observations: &mut Vec<StoppedRuntimeObservation>,
    ) {
        use std::sync::atomic::Ordering;
        if let Some(dynamic_dist) = &self.dynamic_dist {
            debug_assert!(matches!(
                dynamic_dist.phase(),
                DynamicDistWorkerPhase::Dormant | DynamicDistWorkerPhase::Terminal
            ));
            dynamic_dist.set_phase(DynamicDistWorkerPhase::Terminal);
        }
        self.stop.store(true, Ordering::Relaxed);
        for n in &self.inbox_notifies {
            n.notify_one();
        }
        let join_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        for h in self.handles {
            while !h.is_finished() && std::time::Instant::now() < join_deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if h.is_finished() {
                #[cfg(feature = "test-observability")]
                if let Ok(observation) = h.join() {
                    observations.push(observation);
                }
                #[cfg(not(feature = "test-observability"))]
                let _ = h.join();
            }
        }
    }
}

/// Run the OTP erl-shim flags with the final N-thread topology already live.
///
/// The shim drives the primary scheduler synchronously until the eval/run driver
/// process reaches a terminal state. At `N > 1` the sibling schedulers and their
/// control lanes already run on their final OS threads, so the boot-to-serving
/// handoff never rebuilds the topology.
///
/// At `N <= 1` it is byte-identical to a bare `run_erl_shim_flags` call: no
/// siblings are created and an inert handle is returned.
fn run_erl_shim_flags_scaled(
    mut scheduler: Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    scheduler_counts: SchedulerCounts,
    on_demand_dist: &mut Option<OnDemandDist>,
) -> Result<(Scheduler, Option<u8>, ShimSiblings), DaemonError> {
    use dreamvm_sched::{RunResult, SchedulerSet};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let n = scheduler_counts.total;
    if n <= 1 {
        // Single-scheduler: no siblings to spawn -- byte-identical to the
        // pre-K-A synchronous shim path.
        let exit = run_erl_shim_flags(
            &mut scheduler,
            args,
            effective_vm_args,
            on_demand_dist,
            None,
        )?;
        return Ok((scheduler, exit, ShimSiblings::none()));
    }

    // Build one owned set so the worker bridge, scheduler routes, endpoint
    // assignments, and primary ReplyScope all come from the same assembly
    // object.
    let set = SchedulerSet::build_with_online(scheduler, n, scheduler_counts.online);
    let (bridge, endpoints) = DistributionWorkerBridge::new(&set, DYNAMIC_DIST_TRANSITION_TIMEOUT);
    let mut schedulers = set.into_schedulers();
    let mut scheduler = schedulers.remove(0);
    let siblings = schedulers;

    // Drive each sibling on its own OS thread, entered into the live tokio runtime
    // so `park_for_io_public`'s `block_on(sleep)` has a reactor. The thread loops
    // over scheduler work and parks while its fixed resident set is idle.
    let stop = Arc::new(AtomicBool::new(false));
    let handle = tokio::runtime::Handle::current();
    let inbox_notifies: Vec<Arc<tokio::sync::Notify>> = siblings
        .iter()
        .map(|s| s.scheduler_inbox_notify())
        .collect();
    let endpoint_notifies = Arc::new(inbox_notifies.clone());
    let dynamic_dist = DynamicDistWorkers {
        bridge,
        phase: Arc::new(std::sync::atomic::AtomicU8::new(
            DynamicDistWorkerPhase::Dormant as u8,
        )),
        endpoint_notifies,
    };
    let handles: Vec<std::thread::JoinHandle<StoppedRuntimeObservation>> = siblings
        .into_iter()
        .zip(endpoints)
        .enumerate()
        .map(|(i, (mut sib, mut endpoint))| {
            let stop_sib = Arc::clone(&stop);
            let handle = handle.clone();
            let dynamic_dist = dynamic_dist.clone();
            std::thread::Builder::new()
                .name(format!("dreamvm-scheduler-{}", i + 2))
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn(move || {
                    let _guard = handle.enter();
                    // #158: pin this scheduler thread to its assigned logical CPU
                    // when a bind type (`+stbt` / `+sbt`) is set. Sibling `i` is
                    // scheduler `i + 2` (the primary is 1). No-op when unbound.
                    dreamvm_sched::affinity::bind_current_scheduler_thread(i + 2);
                    loop {
                        if forced_scheduler_stop_requested(&stop_sib, &sib) {
                            break;
                        }
                        // The distribution phase is a bounded VM transition
                        // fence, not a `schedulers_online` drive gate. During
                        // activation or quiescence the primary actively drains
                        // retained worker batches, and the bridge either reaches
                        // its next phase within the transition timeout or fails
                        // the VM closed. `Terminal` is entered only after final
                        // quiescence or immediately before fail-closed exit.
                        let phase = dynamic_dist.phase();
                        let mut run_ordinary_slot = match phase {
                            DynamicDistWorkerPhase::Dormant => true,
                            DynamicDistWorkerPhase::Terminal => false,
                            DynamicDistWorkerPhase::Activating
                            | DynamicDistWorkerPhase::Running
                            | DynamicDistWorkerPhase::Quiescing => {
                                match endpoint.drive(&mut sib) {
                                    Ok(DistributionWorkerEndpointDrive::Ready) => {
                                        phase == DynamicDistWorkerPhase::Running
                                            || (phase == DynamicDistWorkerPhase::Quiescing
                                                && endpoint.is_active())
                                    }
                                    Ok(DistributionWorkerEndpointDrive::Backpressured) => false,
                                    Err(error) => {
                                        dynamic_dist.fail_terminal();
                                        fail_closed_dynamic_distribution(format!(
                                            "scheduler {} could not drive its distribution endpoint: {error}",
                                            i + 2
                                        ));
                                    }
                                }
                            }
                        };
                        if !run_ordinary_slot {
                            // No alternate loop owns this scheduler. Pausing here
                            // is safe only because the primary makes bounded
                            // transition or FIFO progress while this endpoint
                            // retains no newly generated ordinary work.
                            sib.park_for_io_public(10);
                            continue;
                        }
                        // Pinned residency requires one complete local slot on
                        // every physical worker. `schedulers_online` remains
                        // reporting state until complete owner transfer exists.
                        let result = sib.run_one();
                        if phase != DynamicDistWorkerPhase::Dormant {
                            match endpoint.drive(&mut sib) {
                                Ok(DistributionWorkerEndpointDrive::Ready) => {}
                                Ok(DistributionWorkerEndpointDrive::Backpressured) => {
                                    run_ordinary_slot = false;
                                }
                                Err(error) => {
                                    dynamic_dist.fail_terminal();
                                    fail_closed_dynamic_distribution(format!(
                                        "scheduler {} could not publish distribution work: {error}",
                                        i + 2
                                    ));
                                }
                            }
                        }
                        if !run_ordinary_slot {
                            sib.park_for_io_public(10);
                            continue;
                        }
                        match result {
                            RunResult::ProcessCapacityWait(wait) => {
                                sib.park_for_process_capacity(wait);
                            }
                            #[cfg(feature = "term-heap-kernel-migration")]
                            RunResult::ResidentActionWait(_) => {
                                sib.park_for_io_public(10);
                            }
                            RunResult::Drained => {
                                if forced_scheduler_stop_requested(&stop_sib, &sib) {
                                    break;
                                }
                                sib.park_for_io_public(10);
                            }
                            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_)
                                if dynamic_dist.phase() == DynamicDistWorkerPhase::Dormant =>
                            {
                                break;
                            }
                            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {}
                            _ => {}
                        }
                    }
                    stopped_runtime_observation(&sib)
                })
                .expect("spawn sibling scheduler thread")
        })
        .collect();

    let shim_siblings = ShimSiblings {
        stop,
        inbox_notifies,
        handles,
        dynamic_dist: Some(dynamic_dist),
    };

    // Run the shim synchronously on the primary while the final sibling topology
    // remains available for routed control work.
    let exit = run_erl_shim_flags(
        &mut scheduler,
        args,
        effective_vm_args,
        on_demand_dist,
        shim_siblings.dynamic_dist(),
    )?;

    // Keep siblings alive after a halt result. An active dynamic node still
    // owes worker quiescence and its final primary drain before teardown.
    Ok((scheduler, exit, shim_siblings))
}

/// Run the OTP erl-shim flags (`-s`, `-run`, `-S`, `-eval`) that were collected.
///
/// Returns `Ok(None)` on normal completion, `Ok(Some(exit_code))` when
/// `erlang:halt/0,1,2` or `init:stop/0,1` was called during execution (the
/// caller must exit with that OS code), or `Err(DaemonError)` on failure.
fn run_erl_shim_flags(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    on_demand_dist: &mut Option<OnDemandDist>,
    dynamic_dist: Option<&DynamicDistWorkers>,
) -> Result<Option<u8>, DaemonError> {
    let s_entries = collect_shim_entries(args, effective_vm_args)?;
    if s_entries.is_empty() {
        return Ok(None);
    }
    run_erl_shim_inner(scheduler, &s_entries, on_demand_dist, dynamic_dist)
}

/// Collect the ordered stream of `-s` / `-run` / `-S` / `-eval` / `-noshell` flags from
/// both sources (vm.args file first, then inline `erl_flags`), preserving
/// inter-flag order. Shared by the synchronous shim ([`run_erl_shim_flags`], the
/// non-distributed path) and the deferred distributed runner
/// ([`spawn_erl_shim_flags_concurrent`], the distributed path).
fn collect_shim_entries(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<Vec<(String, Vec<String>)>, DaemonError> {
    let mut s_entries: Vec<(String, Vec<String>)> = Vec::new(); // (kind, raw_args)

    if let Some(path) = effective_vm_args {
        // Expand -args_file chains so nested includes are processed in order.
        let parsed = read_vm_args(path)?;
        for flag in &parsed.flags {
            if matches!(
                flag.name.as_str(),
                "-s" | "-run" | "-S" | "-eval" | "-noshell"
            ) {
                s_entries.push((flag.name.clone(), flag.args.clone()));
            }
        }
    }
    if !args.erl_flags.is_empty() {
        for flag in &erl_flags_to_vm_args(&args.erl_flags).flags {
            if matches!(
                flag.name.as_str(),
                "-s" | "-run" | "++S" | "-eval" | "-noshell"
            ) {
                let kind = if flag.name == "++S" { "-S" } else { &flag.name };
                s_entries.push((kind.to_owned(), flag.args.clone()));
            }
        }
    }

    Ok(s_entries)
}

/// Execute the collected `-s`/`-run`/`-S`/`-eval`/`-noshell` entries.
///
/// Returns `Ok(None)` when all entries ran without requesting a halt,
/// or `Ok(Some(exit_code))` when `erlang:halt` / `init:stop` fired during
/// execution (the caller must exit the process with that OS code).
///
/// ## `-eval` implementation
///
/// `-eval Expr` is dispatched as
/// `Apply(dreamvm_boot_driver, eval, [ExprBinary])`. The embedded helper mirrors
/// OTP `init:start_it/1`: it scans, parses, and evaluates directly so an
/// exception propagates out of the boot apply instead of being converted to
/// the successful `{error, String}` return of `erl_eval:eval_str/1`.
///
/// ## Halt propagation
///
/// If any of the dispatched expressions calls `erlang:halt/0,1,2` or
/// `init:stop/0,1`, the scheduler surfaces `RunResult::HaltRequested(code)`.
/// The BootExecutor converts this to `BootExecError::HaltRequested(code)`,
/// which this function converts to `Ok(Some(os_exit_code))`. The caller must
/// exit the process with that code rather than continuing to the idle/serve loop.
///
/// OTP reference: `init.erl::start_em/1` + `start_it/1` (the OTP equivalents
/// of this function); `erts/preloaded/src/init.erl` lines 1539-1590.
fn run_erl_shim_inner(
    scheduler: &mut Scheduler,
    entries: &[(String, Vec<String>)],
    on_demand_dist: &mut Option<OnDemandDist>,
    dynamic_dist: Option<&DynamicDistWorkers>,
) -> Result<Option<u8>, DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::{BootExecError, BootExecutor};

    let mfas = shim_entries_to_mfas(entries)?;
    if mfas.is_empty() {
        return Ok(None);
    }

    // Each entry is dispatched as a synchronous `Apply(M, F, Args)` on the boot
    // driver process: the driver runs them in source order, inline, exactly as
    // OTP's `init:start_em/1` evaluates each shim entry to completion before the
    // next. (The distributed path uses `spawn_erl_shim_flags_concurrent` instead,
    // which wraps each in `erlang:spawn/3` so the serve loop drives them.)
    let instructions: Vec<BootInstruction> = mfas
        .into_iter()
        .map(|(module, function, args)| {
            BootInstruction::Apply(ApplyEntry {
                module,
                function,
                args,
            })
        })
        .collect();

    let script = BootScript {
        name: "erl_shim_flags".into(),
        version: "1.0".into(),
        instructions,
    };

    // Install the on-demand `net_kernel:start` drain hook so a boot-eval
    // expression that calls `net_kernel:start/1,2` directly (the boot driver
    // traps inline) brings distribution up + resolves rather than hanging. The
    // hook captures `on_demand_dist` (handed back to the idle/serve loop so a
    // non-halting `-noshell` node keeps distribution) and the runtime handle
    // (the bring-up is async). On the daemon's own boot directives this code is
    // never reached -- only the `-eval`/`-s`/`-run` shim installs the hook.
    let handle = tokio::runtime::Handle::current();
    let net_kernel_start_queue = scheduler.net_kernel_start_queue();
    let net_kernel_stop_queue = scheduler.net_kernel_stop_queue();
    let mut idle_hook = move |sched: &mut Scheduler| {
        pump_on_demand_dist_boot(
            sched,
            on_demand_dist,
            dynamic_dist,
            &handle,
            &net_kernel_start_queue,
            &net_kernel_stop_queue,
        )
    };

    match BootExecutor::new(scheduler)
        .with_idle_hook(&mut idle_hook)
        .run(&script)
    {
        Ok(()) => Ok(None),
        Err(BootExecError::HaltRequested(code)) => {
            // halt() / init:stop() was called during shim execution. This is
            // the normal exit path for `erl -noshell -eval 'halt().'` and
            // `erl -noshell -s init stop`. Map to the OS exit code and return
            // to the caller so it can exit the process cleanly without entering
            // the idle/serve loop.
            //
            // OTP correspondence: init.erl's `start_em` loop runs the exprs
            // then the system halts because `init:stop` sends `{stop, stop}`
            // to init, which calls `do_stop` -> `erl_prim_loader:stop` -> OS
            // exit. DREAM's halt-drain path surfaces the exit code here.
            let os_code = halt_code_for_exit(code);
            daemon_enote!(
                "dreamvm daemon: halt requested during erl shim (code={code}, os={os_code})"
            );
            Ok(Some(os_code))
        }
        Err(e @ BootExecError::NodeTerminated(_)) => {
            // A non-`temporary` application's top process crashed mid-script and
            // the OTP `application_controller` (the `kernel` pid) stopped,
            // taking the node down. OTP's `init:terminate` -> `init:crash`
            // prints `Kernel pid terminated (application_controller) (Reason)`
            // and halts with OS exit code 1. Reproduce that observable here so
            // `dreamvm escript` / `dreamvm erl -run ...` match OTP, rather than
            // surfacing the generic boot-load error (exit 3) with a raw Rust
            // debug dump of the reason term.
            //
            // `BootExecError::NodeTerminated`'s Display already renders the full
            // `Kernel pid terminated (application_controller) (Reason)` line, so
            // print it verbatim. This is a node-halting event, not a launcher
            // usage error, so it goes to stderr unconditionally (OTP always
            // prints this line; the generic `error: ...` wrapper below would
            // mislabel it).
            //
            // OTP source: `erts/preloaded/src/init.erl::terminate/3` ->
            // `crash("Kernel pid terminated", [Name, Reason])` ->
            // `halt(halt_string(...))` (OS status 1).
            eprintln!("{e}");
            Ok(Some(1))
        }
        Err(
            ref e @ BootExecError::ApplyFailed {
                ref module,
                ref function,
                arity,
                ..
            },
        ) if module == "dreamvm_boot_driver" && function == "eval" && arity == 1 => {
            // OTP's init process re-raises an unhandled `-eval` exception and
            // terminates the emulator with status 1. The BEAM helper has
            // already printed the `Error! Failed to eval` diagnostic; keep the
            // launcher from wrapping this node-level failure as a usage/load
            // error with its generic exit status.
            daemon_enote!("dreamvm daemon: {e}");
            Ok(Some(1))
        }
        Err(e) => Err(DaemonError::load(format!("erl shim flag: {e}"))),
    }
}

/// Convert the collected `-s`/`-run`/`-S`/`-eval`/`-noshell` entries into the ordered
/// `(module, function, args)` MFAs they dispatch. `-noshell` produces nothing
/// (it is a flag, not an MFA). Shared by the synchronous shim
/// ([`run_erl_shim_inner`], which wraps each in `Apply(M, F, Args)`) and the
/// deferred distributed runner ([`spawn_erl_shim_flags_concurrent`], which
/// gives the ordered applies to one tracked boot driver), so the `-eval`
/// dot-terminator handling and the `-s`/`-run` argument shaping live in one
/// place.
fn shim_entries_to_mfas(entries: &[(String, Vec<String>)]) -> Result<Vec<ShimMfa>, DaemonError> {
    let mut mfas = Vec::new();

    for (flag, raw_args) in entries {
        match flag.as_str() {
            "-noshell" => {
                // No-op: already recorded in InitArgs; the daemon has no
                // interactive shell to suppress. `init:get_argument(noshell)`
                // answers `{ok, [[]]}` via the InitArgs the configure_init_args
                // pass already stored.
            }
            "-eval" => {
                // Dispatch through the embedded boot driver's direct evaluator.
                //
                // OTP reference: init.erl::start_it({eval, Bin}) calls
                //   erl_scan:string(Str) + erl_parse:parse_exprs(Tokens)
                //   -> erl_eval:exprs(Expr, erl_eval:new_bindings()).
                //
                // Unlike `erl_eval:eval_str/1`, which catches evaluation
                // exceptions and returns `{error, String}`, the helper follows
                // init and re-raises. That distinction is what makes an
                // unhandled `-eval` terminate the node with status 1.
                //
                // The expression string is joined from the raw_args tokens
                // (OTP's fold_eval_args accumulates multiple -eval tokens into
                // one expression; the parser has already done this for us via
                // the vm_args/erl_flags parse, so each entry here carries the
                // full expression for one -eval flag).
                //
                // Preserve the original expression bytes. The BEAM helper
                // performs OTP's token-level optional-dot insertion after
                // scanning; changing the binary here would also change the
                // exact `Error! Failed to eval:` diagnostic on failure.
                let expr = raw_args.join(" ");
                let expr_atom = erly_symbols::Atom::from_utf8(b"dreamvm_boot_driver")
                    .expect("dreamvm_boot_driver atom is ascii");
                let eval_atom = erly_symbols::Atom::from_utf8(b"eval").expect("eval atom is ascii");
                mfas.push((
                    expr_atom,
                    eval_atom,
                    vec![erly_etf::Term::Binary(expr.into_bytes())],
                ));
            }
            "-s" => {
                // -s M [F [A1 A2 ...]] -- M:F(ArgsAsList)
                // OTP: init.erl run_args_to_mfa / bs2as -> atoms.
                // With zero args: -s M -> M:start([])
                // With one arg:   -s M F -> M:F([])
                // With 2+ args:   -s M F A1 A2 -> M:F([[A1, A2]])
                mfas.extend(s_flag_to_mfa(raw_args)?);
            }
            "-run" => {
                // -run M [F [A1 A2 ...]] -- M:F(A1, A2, ...)
                // OTP: init.erl run_args_to_mfa / bs2ss -> charlist strings.
                // With zero args: -run M -> M:start()
                // With one arg:   -run M F -> M:F()
                // With 2+ args:   -run M F A1 A2 -> M:F([A1, A2]) as charlists
                mfas.extend(run_flag_to_mfa(raw_args)?);
            }
            "-S" => {
                // Command-line -S consumes the rest of argv and always calls
                // the selected function with one list of string arguments,
                // including an empty list when only M or M:F was supplied.
                mfas.push(terminal_s_flag_to_mfa(raw_args)?);
            }
            _ => {}
        }
    }

    Ok(mfas)
}

/// Spawn the deferred `-eval`/`-s`/`-run` shim MFAs on the DISTRIBUTED path, to
/// run CONCURRENTLY with the daemon serve loop (`run_until_signal`).
///
/// # Why concurrent, and why deferred to here
///
/// OTP brings `net_kernel` up from `-name`/`-sname` as part of kernel-app start,
/// BEFORE `init` runs any `-eval`/`-s`/`-run` MFA
/// (`erts/preloaded/src/init.erl::do_boot/3` runs the boot script, then
/// `start_em/1` runs the shim entries). DREAM brings native distribution up in
/// `run_node`'s dist block (qualify name -> `install_native_net_kernel_host` ->
/// `seed_node_alive(true)` -> bind the dist listener -> `wait_sync_nodes`); the
/// synchronous shim ([`run_erl_shim_flags`]) runs only on the non-distributed
/// path. On the distributed path the MFAs are dispatched HERE -- after that whole
/// block -- so an MFA observes `is_alive() = true`, `whereis(net_kernel) =/=
/// undefined`, and a `net_kernel:connect_node/1` that actually dials (the serve
/// loop services the parked connect), matching OTP.
///
/// One `dreamvm_boot_driver:run/1` process receives the complete apply script
/// and runs it alongside the serve loop. This keeps distribution available to
/// an MFA that parks on node work while preserving `init:start_em/1`'s strict
/// source ordering: each entry returns before the next starts. The runner
/// inherits the outer boot driver's `user` group leader, so `io:format` reaches
/// stdout exactly as it does on the synchronous path. A `halt()`/`init:stop`
/// surfaces through `run_until_signal`'s `HaltRequested` branch and exits the
/// process.
fn spawn_erl_shim_flags_concurrent(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<Option<dreamvm_term::Pid>, DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;

    let entries = collect_shim_entries(args, effective_vm_args)?;
    let mfas = shim_entries_to_mfas(&entries)?;
    if mfas.is_empty() {
        return Ok(None);
    }

    // Start one ordered boot-driver runner without pumping it. The serve loop
    // drives it alongside distribution and tracks its exact pid, so a fatal
    // apply cannot disappear as an unobserved worker exception.
    //
    // Running the entries through `dreamvm_boot_driver` is load-bearing: its
    // `handle_apply` calls `apply(M, F, Args)`, exactly like the synchronous
    // shim. The interp's
    // call-dispatch intercepts (`dispatch_init` for `init:stop/0,1` and
    // `init:reboot/0`, and the other module intercepts) fire only on the
    // call/`apply` dispatch path. A bare spawned `M:F` entry would bypass them.
    // The single runner also preserves OTP's strict inter-entry ordering; in
    // particular ct_run's trailing `-s erlang halt` cannot overtake
    // `ct_run:script_start/0` and discard its help output.
    let instructions = mfas
        .into_iter()
        .map(|(module, function, args)| {
            BootInstruction::Apply(ApplyEntry {
                module,
                function,
                args,
            })
        })
        .collect();

    let script = BootScript {
        name: "erl_shim_flags_spawn".into(),
        version: "1.0".into(),
        instructions,
    };

    let runner = BootExecutor::start_concurrent(scheduler, &script)
        .map_err(|e| DaemonError::load(format!("erl shim flag spawn: {e}")))?;

    daemon_note!(
        "dreamvm daemon: ordered erl-shim flags (-eval/-s/-run) started with dist serve loop"
    );
    Ok(Some(runner))
}

/// Build the MFA OTP builds for a `-s M [F [A1 A2...]]` entry.
///
/// OTP `init.erl::run_args_to_mfa/1` semantics (verified against OTP source):
///
/// ```erlang
/// run_args_to_mfa([M])         -> {b2a(M), start, []};      %% arity-0 call
/// run_args_to_mfa([M, F])      -> {b2a(M), b2a(F), []};     %% arity-0 call
/// run_args_to_mfa([M, F | A])  -> {b2a(M), b2a(F), [A]}.    %% arity-1 call, [atoms]
/// ```
///
/// The `map(bs2as/1, Args)` step converts each element in the outer args list
/// from binary to atom; for arity-0 calls `Args = []` so `map` is a no-op.
/// For arity-1 calls `Args = [[A1, A2, ...]]` so after `bs2as` conversion:
/// `apply(M, F, [[atom(A1), atom(A2), ...]])` -- a single atom-list argument.
///
/// - `-s M`         -> `apply(M, start, [])` i.e. `M:start()`    (arity 0)
/// - `-s M F`       -> `apply(M, F,     [])` i.e. `M:F()`        (arity 0)
/// - `-s M F A1...` -> `apply(M, F, [[atom(A1), ...]])` i.e. `M:F([atom(A1), ...])` (arity 1)
fn s_flag_to_mfa(raw_args: &[String]) -> Result<Option<ShimMfa>, DaemonError> {
    use erly_etf::Term as EtfTerm;

    // `-s` with no tokens emits nothing. OTP's
    // `run_args_to_start_instructions([], _)` returns `[]`, so there is no
    // `{apply, M, F, A}` instruction for `init:start_em/1` to run.
    if raw_args.is_empty() {
        return Ok(None);
    }

    let module = shim_atom("-s", &raw_args[0])?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-s", name)?,
        None => erly_symbols::Atom::from_utf8(b"start").expect("static atom"),
    };

    // Extra args beyond M and F.
    let extra: &[String] = raw_args.get(2..).unwrap_or(&[]);

    if extra.is_empty() {
        // `-s M` and `-s M F`: arity-0 call -- no arguments at all.
        // OTP: run_args_to_mfa([M]) -> {M, start, []}
        //      run_args_to_mfa([M, F]) -> {M, F, []}
        // apply(M, F, []) dispatches M:F() with arity 0.
        Ok(Some((module, function, vec![])))
    } else {
        // `-s M F A1 A2...`: arity-1 call with a single atom-list argument.
        // OTP: run_args_to_mfa([M, F | A]) -> {M, F, [A]}
        //      then map(bs2as/1, [A]) = [bs2as(A)] = [[atom(A1), atom(A2), ...]]
        // apply(M, F, [[atom(A1), ...]]) dispatches M:F([atom(A1), ...]) with arity 1.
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

/// One `{Module, Function, Args}` shim entry, ready for `BootInstruction::Apply`.
type ShimMfa = (erly_symbols::Atom, erly_symbols::Atom, Vec<erly_etf::Term>);

/// Convert one `-s` / `-S` command-line token into an atom, or report why not.
///
/// OTP converts these tokens with `init:b2a/1`, which is `list_to_atom/1`:
/// a token longer than the 255-character atom limit raises `system_limit`
/// inside `init:parse_boot_args/4` and the node never finishes booting.
/// Dropping the token instead would hand `M:F/1` a short argument list and run
/// the wrong call, so DREAM refuses the boot and names the token.
fn shim_atom(flag: &str, token: &str) -> Result<erly_symbols::Atom, DaemonError> {
    erly_symbols::Atom::from_utf8(token.as_bytes()).map_err(|error| {
        DaemonError::usage(format!(
            "{flag} argument {token:?} is not a valid atom: {error}"
        ))
    })
}

/// Build the MFA OTP builds for a `-run M [F [A1 A2...]]` entry.
///
/// OTP `init.erl::bs2ss/1` converts each argument to a charlist string:
/// - `-run M`         -> `M:start()`        (no args at all)
/// - `-run M F`       -> `M:F()`            (no args at all)
/// - `-run M F A1...` -> `M:F([A1, A2, ...])` (args as charlist list)
///
/// Reference: `init.erl::run_args_to_mfa/1` with `bs2ss/1`.
fn run_flag_to_mfa(raw_args: &[String]) -> Result<Option<ShimMfa>, DaemonError> {
    use erly_etf::Term as EtfTerm;

    // As for `-s`: no tokens means no instruction
    // (`run_args_to_start_instructions([], _) -> []`).
    if raw_args.is_empty() {
        return Ok(None);
    }

    let module = shim_atom("-run", &raw_args[0])?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-run", name)?,
        None => erly_symbols::Atom::from_utf8(b"start").expect("static atom"),
    };

    // For `-run M F A1 A2 ...` the args are passed as a list of charlists.
    // For `-run M` / `-run M F`, there are no args (OTP calls M:start() / M:F()).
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

fn etf_charlist(value: &str) -> erly_etf::Term {
    use erly_etf::Term as EtfTerm;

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

/// Build the terminal command-line `-S M [F [A1 A2...]]` MFA.
///
/// Unlike `-run`, `-S` consumes every remaining argv token and always calls
/// the selected function with one list of strings. With no explicit arguments
/// that list is empty: `-S M F` invokes `M:F([])`, not `M:F()`.
///
/// `-S` with no module at all is a usage error. OTP's `init:run_args_to_mfa/1`
/// has an explicit `[]` clause that prints "The -S option must be followed by
/// at least a module to start" and calls `halt()`. The erlexec frontend path
/// answers that shape before the VM is assembled (see
/// [`terminal_s_missing_module`], which reproduces OTP's message and exit
/// status). A `-S` reaching here came from a `vm.args` file, which the
/// frontend check does not read, so it is reported as a startup usage error
/// with the same diagnostic.
fn terminal_s_flag_to_mfa(raw_args: &[String]) -> Result<ShimMfa, DaemonError> {
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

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

/// Evaluate the OTP per-user startup file `$HOME/.erlang` on the lazy-load boot
/// path, matching OTP's default `erl`.
///
/// OTP's default boot script ends with `{apply, {c, erlangrc, []}}`, evaluated
/// by `init` during `do_boot` -- BEFORE `init:start_em/1` runs the
/// `-s`/`-eval`/`-run` command-line MFAs. `c:erlangrc/0` searches `$HOME` (then
/// the user-config basedir) and, for each `.erlang` it finds, opens it and
/// evaluates every term via `file:path_eval/2` -> `erl_eval:exprs/2`. An absent
/// file returns `{error, enoent}` silently; a parse/eval error is logged via
/// `error_logger` but does not abort boot (`lib/stdlib/src/c.erl::erlangrc/0` +
/// `f_p_e/2`).
///
/// DREAM's bare `daemon`/`erl` lazy-load path (no `--boot`) is the
/// OTP-default-`erl` equivalent, so it dispatches the same `c:erlangrc/0` here.
/// The stdlib `c`/`file`/`erl_eval` chain lazy-loads from the (embedded) code
/// path on first call through the interpreter's `error_handler` auto-load hook
/// -- the same mechanism the `-eval` shim relies on for `erl_eval` (see
/// [`run_erl_shim_inner`]).
///
/// The caller gates this on `!boot_script_ran`: a real OTP `.boot` already ends
/// with the erlangrc apply (run via `BootExecutor::run` inside `run_boot_script`),
/// and `-boot no_dot_erlang` (the Elixir family / erlc / escript) deliberately
/// omits it -- both cases set `--boot`, so this hook must not double-fire.
///
/// As in OTP, the boot driver's `handle_apply/3` discards the applied
/// return value (mirroring `init.erl::eval_script`), so the common absent-file
/// `{error, enoent}` is a no-op. Only a raised exception surfaces as a
/// `BootExecError`, which we log and swallow -- `.erlang` evaluation is never
/// allowed to abort boot.
fn read_erlang_startup_file(
    scheduler: &mut Scheduler,
    boot_distribution: Option<&mut DistributionRuntime>,
) {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use erly_symbols::Atom;

    let script = BootScript {
        name: "erlang_rc".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"c").expect("c atom is ascii"),
            function: Atom::from_utf8(b"erlangrc").expect("erlangrc atom is ascii"),
            args: vec![],
        })],
    };

    if let Err(e) = run_boot_executor_with_distribution(scheduler, &script, boot_distribution) {
        tracing::warn!(
            "$HOME/.erlang evaluation via c:erlangrc/0 failed (non-fatal, boot continues): {e}"
        );
    }
}

/// Apply cgroup v2 memory-limit-aware default caps for max_processes.
///
/// Only takes effect when the operator has NOT explicitly supplied `+P` in
/// `vm.args` or the inline erl_flags -- an explicit flag wins (highest
/// precedence). When the cgroup limit is absent or cannot be read, this is a
/// no-op (the scheduler keeps its built-in OTP defaults).
///
/// OTP 26+ applies the same scaling in
/// `erts/lib_src/common/erl_misc_utils.c` for `+P`.
fn apply_cgroup_advisory_defaults(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    memory_limit: Option<dreamvm_config::MemoryLimit>,
) -> Result<(), DaemonError> {
    use dreamvm_config::{advisory_max_processes, parse_vm_flags};

    // Check whether an explicit +P was supplied. Atom selection has already
    // happened before scheduler construction.
    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();
    if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        collected_flags.extend(parsed.flags);
    }
    if !args.erl_flags.is_empty() {
        collected_flags.extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }
    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    // Explicit +P already applied in configure_vm_flags; skip advisory.
    if vm_flags.max_processes.is_some() {
        return Ok(());
    }

    // Log what we found so operators can see the limit at startup.
    match memory_limit {
        Some(dreamvm_config::MemoryLimit::Bytes(b)) => {
            tracing::info!(
                memory_max_bytes = b,
                "cgroup v2 memory limit detected; applying advisory resource defaults"
            );
        }
        Some(dreamvm_config::MemoryLimit::Unlimited) => {
            tracing::debug!("cgroup v2 memory.max = max (no limit); using OTP defaults");
        }
        None => {
            tracing::debug!(
                "cgroup v2 memory limit not available (non-Linux, no cgroup v2, or read denied); \
                 using OTP defaults"
            );
        }
    }

    // Apply the advisory max_processes cap when the limit warrants it.
    let advisory = advisory_max_processes(memory_limit);
    if advisory < 1_048_576 {
        scheduler.set_max_processes(advisory);
        tracing::info!(
            max_processes = advisory,
            "cgroup advisory: max_processes capped for container memory limit"
        );
    }

    Ok(())
}

/// Extract the `+A N` async-thread count from the daemon args before the tokio
/// runtime is constructed.
///
/// This must run before `tokio::runtime::Builder::build()` because
/// `worker_threads` is a constructor argument, not a runtime-reconfiguration
/// API. The full VmFlags application (including logging and scheduler wiring)
/// happens later in `configure_vm_flags` once the scheduler is live; this
/// function only extracts the single value needed at runtime-construction time.
///
/// Returns `None` when `+A` is absent (tokio picks its own default).
fn extract_async_threads(args: &DaemonArgs, effective_vm_args: Option<&Path>) -> Option<u32> {
    use dreamvm_config::parse_vm_flags;

    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();

    if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        collected_flags.extend(parsed.flags);
    }
    if !args.erl_flags.is_empty() {
        collected_flags.extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }

    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    vm_flags.async_threads
}

/// Extract the `+t N` atom-table size from the daemon args before the scheduler
/// is constructed.
///
/// `+t` must be parsed pre-boot so [`configured_atom_table`] can receive the
/// operator-supplied cap. OTP's `erl_init.c::process_runtime_flags` sets
/// `atom_table_size` before `erts_atom_table_init` is called; DREAM mirrors this
/// by extracting `+t` before scheduler construction.
///
/// Returns `None` when `+t` is absent (use `AtomTable::default()`).
fn extract_atom_table_size(args: &DaemonArgs, effective_vm_args: Option<&Path>) -> Option<u64> {
    use dreamvm_config::parse_vm_flags;

    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();

    if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        collected_flags.extend(parsed.flags);
    }
    if !args.erl_flags.is_empty() {
        collected_flags.extend(erl_flags_to_vm_args(&args.erl_flags).flags);
    }

    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, _) = parse_vm_flags(&synthetic);
    vm_flags.atom_table_size
}

/// Immutable resource decisions made before the VM and scheduler are built.
struct VmResourceSnapshot {
    atom_table: AtomTable,
    memory_limit: Option<dreamvm_config::MemoryLimit>,
}

/// Builds the VM atom table from an explicit `+t` value or the cgroup advisory.
///
/// OTP rejects values below `MIN_ATOM_TABLE_SIZE` instead of silently changing
/// them. DREAM follows that startup contract and additionally rejects values
/// which do not fit its 24-bit immediate atom representation.
fn configured_atom_table(
    requested: Option<u64>,
    memory_limit: Option<dreamvm_config::MemoryLimit>,
) -> Result<AtomTable, DaemonError> {
    let requested =
        requested.unwrap_or_else(|| dreamvm_config::advisory_atom_table_size(memory_limit));
    let capacity = u32::try_from(requested).map_err(|_| invalid_atom_table_size(requested))?;
    let limit = AtomLimit::new(capacity).map_err(|_| invalid_atom_table_size(requested))?;
    Ok(AtomTable::with_limit(limit))
}

fn invalid_atom_table_size(requested: u64) -> DaemonError {
    DaemonError::usage(format!(
        "bad atom table size {requested}; expected {}..={}",
        AtomLimit::MIN,
        AtomLimit::MAX,
    ))
}

/// Parse `+`-prefixed VM-capacity flags from the `--vm-args` file and inline
/// erl_flags tokens, then apply what the scheduler honours today.
///
/// Design: warn-and-continue on unrecognised `+` flags. An operator typo in
/// `vm.args` (`+PP` instead of `+P`) must not kill a running node; it must be
/// visible. `tracing::warn!` emits a structured log line at the level most
/// operators monitor, and the node keeps starting.
///
/// Subsystem wiring status per flag:
///
/// | Flag       | Wired today?                                               |
/// |------------|------------------------------------------------------------|
/// | `+P`       | Yes. Wires into the shared ProcessState admission limit.  |
/// | `+Q`       | Yes. Wires into `PortTable::set_max_ports`.                |
/// | `+S`       | Yes. Selects the runtime BEAM scheduler count.             |
/// | `+t`       | Yes. Wired at scheduler construction via `extract_atom_table_size`. |
/// | `+A`       | Yes. Wired at runtime construction in `run_inner`.         |
/// | `+zdbbl`   | Yes. Wires into `set_dist_buf_busy_limit`.                 |
/// | `+Bd/i/c`  | No. Logged; Ctrl-C handler shape fixed at v0.5.            |
/// | `+W`       | Yes. Sets the legacy `error_logger` warning map.           |
fn configure_vm_flags(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<(), DaemonError> {
    use dreamvm_config::{parse_vm_flags_checked, report_unrecognized_vm_flags};

    let mut collected_flags: Vec<erly_config::VmFlag> = Vec::new();

    if let Some(path) = effective_vm_args {
        // Expand nested -args_file chains so all +flags from the full tree are
        // visible to parse_vm_flags (same expansion every other vm.args reader
        // uses above).
        let parsed = read_vm_args(path)?;
        collected_flags.extend(parsed.flags);
    }
    if !args.erl_flags.is_empty() {
        collected_flags.extend(inline_runtime_vm_flags(&args.erl_flags));
    }

    let synthetic = erly_config::VmArgs {
        flags: collected_flags,
    };
    let (vm_flags, unknown) = parse_vm_flags_checked(&synthetic)
        .map_err(|error| DaemonError::usage(error.to_string()))?;
    let settings = scheduler.vm_settings();

    // Warn (or fail in strict mode) on unrecognised `+` flags before applying.
    // In normal mode each unknown flag is logged at WARN and the node keeps
    // starting; with DREAM_STRICT_VM_FLAGS=1 the first unknown flag is a hard
    // error so operator typos are caught before the node starts.
    report_unrecognized_vm_flags(&unknown).map_err(|e| DaemonError::usage(e.to_string()))?;

    // `+S`: scheduler count wins over `dream.toml [scheduler] schedulers` when
    // supplied on the command line (the highest-precedence source). It flows into
    // `config.scheduler.scheduler_count` (see `vm_config.rs`), which the
    // non-distributed serve path turns into an N-thread `SchedulerSet`
    // (`drive_scheduler_until_signal`). Logged here at the parse point for
    // operator visibility; the actual N-thread spawn happens later.
    if let Some(n) = vm_flags.schedulers {
        tracing::info!(
            schedulers = n,
            schedulers_online = ?vm_flags.schedulers_online,
            "+S: BEAM scheduler startup counts set"
        );
    } else if let Some(n) = vm_flags.schedulers_online {
        tracing::info!(
            schedulers_online = n,
            "+S: initial online scheduler count set"
        );
    }

    // +P: wire into the ProcessState admission limit.
    // OTP source: `erl_process.c::create_process` checks `erts_max_processes`.
    if let Some(n) = vm_flags.max_processes {
        let limit = n.min(u32::MAX as u64) as u32;
        scheduler.set_max_processes(limit);
        tracing::info!(max_processes = limit, "+P: process limit set");
    }
    // +Q: wire into the PortTable limit.
    // OTP source: `io.c::erts_init_io` sets `port_tab_size` from the +Q value.
    if let Some(n) = vm_flags.max_ports {
        let limit = n.min(u32::MAX as u64) as u32;
        scheduler.port_table_mut().set_max_ports(limit);
        tracing::info!(max_ports = limit, "+Q: port-table limit set");
    }
    // +t: the atom-table cap is wired at scheduler-construction time in
    // `run_node` via `extract_atom_table_size` (before scheduler construction).
    // Log here to confirm the value was received; the actual cap was already
    // applied at boot.
    if let Some(n) = vm_flags.atom_table_size {
        tracing::debug!(
            atom_table_size = n,
            "+t: atom table cap was applied at scheduler construction (extract_atom_table_size)"
        );
    }
    // +A: the tokio worker thread count is wired at runtime-construction time
    // in `run_inner` (before `block_on`); log here to confirm the value was
    // received and applied.
    if let Some(n) = vm_flags.async_threads {
        let clamped = n.clamp(1, 1024);
        tracing::info!(
            async_threads = clamped,
            "+A: tokio worker thread count (applied at runtime construction)"
        );
    }
    // +e: wire into the ETS registry limit.
    if let Some(n) = vm_flags.max_tables {
        scheduler
            .ets_registry()
            .write()
            .expect("ets registry lock poisoned")
            .set_max_tables(n);
        tracing::info!(max_tables = n, "+e: ETS table limit set");
    }

    // +zdbbl: stored in bytes in VmFlags (parse_vm_flags multiplied by 1024).
    // Threaded into the scheduler's SchedulerInfo so system_info returns it.
    if let Some(n) = vm_flags.dist_buf_busy_limit {
        scheduler.set_dist_buf_busy_limit(n);
        tracing::info!(
            dist_buf_busy_limit_bytes = n,
            "+zdbbl: dist buffer busy limit set"
        );
    }
    if let Some(mode) = vm_flags.break_mode {
        tracing::info!(
            mode = ?mode,
            "+Bd/+Bi/+Bc flag accepted; Ctrl-C handler shape is fixed at v0.5"
        );
    }
    // +W w|i|e: the `error_logger` warning-map mode, read back by
    // `error_logger:warning_map/0` (and consulted by
    // `error_logger:maybe_map_warnings/3` to remap warning reports to
    // error/info). OTP source: `erl_init.c::erl_start` `case 'W'` ->
    // `erts_error_logger_warnings`; `erl_bif_info.c::error_logger_warning_map_0`.
    if let Some(w) = vm_flags.warning_map {
        use dreamvm_config::WarningMap;
        let mode = match w {
            WarningMap::Warning => dreamvm_resources::vm_settings::WarningMapMode::Warning,
            WarningMap::Info => dreamvm_resources::vm_settings::WarningMapMode::Info,
            WarningMap::Error => dreamvm_resources::vm_settings::WarningMapMode::Error,
        };
        settings.set_warning_map(mode);
        tracing::info!(warning_map = ?w, "+W: error_logger warning-map mode set");
    }

    // +fnl / +fnu[wie] / +fna[wie]: install the filename encoding the
    // boot path resolved, so `file:native_name_encoding/0` reports it.
    //
    // OTP resolves the request to a concrete encoding in
    // `erts_init_sys_common_misc`: `l` -> latin1, `u` -> utf8, `a`/no-flag ->
    // a locale probe (utf8 on a UTF-8 locale, else latin1). DREAM installs the
    // concrete value for `+fnl`/`+fnu` and leaves the override unset for `+fna`
    // and the no-flag case, so the BIF's locale probe runs -- byte-identical to
    // OTP's `ERL_FILENAME_UNKNOWN` auto path.
    match vm_flags.filename_encoding {
        Some(dreamvm_config::FilenameEncoding::Latin1) => {
            settings.set_native_name_encoding(Some(
                dreamvm_resources::vm_settings::NativeNameEncoding::Latin1,
            ));
            tracing::info!("+fnl: filename encoding set to latin1");
        }
        Some(dreamvm_config::FilenameEncoding::Utf8) => {
            settings.set_native_name_encoding(Some(
                dreamvm_resources::vm_settings::NativeNameEncoding::Utf8,
            ));
            tracing::info!("+fnu: filename encoding set to utf8");
        }
        Some(dreamvm_config::FilenameEncoding::Auto) => {
            // Leave the override unset: native_name_encoding/0 falls back to the
            // locale probe, OTP's ERL_FILENAME_UNKNOWN auto resolution.
            settings.set_native_name_encoding(None);
            tracing::info!("+fna: filename encoding auto (locale-detected)");
        }
        None => {}
    }

    // The `w|i|e` warning-mode suffix on `+fnu`/`+fna` governs how a filename
    // that cannot be decoded under the active encoding is surfaced by
    // `file:list_dir/1`: `w`/`i` skip the entry (the OTP default), `e` fails the
    // whole call with `{error, {no_translation, RawName}}`. OTP bakes it into an
    // ERTS static at boot (`erl_init.c` `warning_type`); DREAM installs it into
    // `dreamvm-bif-file`, where `list_dir` rendering reads it. `+fnl` and the
    // no-flag case carry no mode (None) -> the warn-and-skip default is
    // unchanged.
    match vm_flags.filename_warning_mode {
        Some(dreamvm_config::FilenameWarningMode::Warning) => {
            settings.set_filename_warning_mode(Some(
                dreamvm_resources::vm_settings::FilenameWarningMode::Warning,
            ));
            tracing::info!("+fn.w: filename warning mode set to warning (skip)");
        }
        Some(dreamvm_config::FilenameWarningMode::Ignore) => {
            settings.set_filename_warning_mode(Some(
                dreamvm_resources::vm_settings::FilenameWarningMode::Ignore,
            ));
            tracing::info!("+fn.i: filename warning mode set to ignore (silent skip)");
        }
        Some(dreamvm_config::FilenameWarningMode::Error) => {
            settings.set_filename_warning_mode(Some(
                dreamvm_resources::vm_settings::FilenameWarningMode::Error,
            ));
            tracing::info!("+fn.e: filename warning mode set to error (no_translation)");
        }
        None => {}
    }

    // +pc latin1|unicode: install the node-wide printable-character range so
    // `io:printable_range/0` reports it and the `~tp`/`~tP` string-vs-list
    // heuristic honours it. OTP fixes this once at boot (`erl_init.c`) and
    // defaults to latin1; with no `+pc` flag the global stays latin1, so plain
    // `~p` output (logs, crash reports) is byte-for-byte OTP-faithful.
    match vm_flags.printable_range {
        Some(dreamvm_config::PrintableRange::Unicode) => {
            settings.set_printable_range(dreamvm_resources::vm_settings::PrintableRange::Unicode);
            tracing::info!("+pc unicode: printable range set to unicode");
        }
        Some(dreamvm_config::PrintableRange::Latin1) => {
            settings.set_printable_range(dreamvm_resources::vm_settings::PrintableRange::Latin1);
            tracing::info!("+pc latin1: printable range set to latin1");
        }
        None => {}
    }

    // +C no_time_warp|single_time_warp|multi_time_warp: install the node's
    // time-warp mode so `erlang:system_info(time_warp_mode)` reports it and the
    // coupled `time_offset` / `tolerant_timeofday` reads follow (derived in
    // dreamvm-interp). Absent (None) leaves the OTP 29 default in place
    // (multi_time_warp). OTP source: `erl_init.c::early_init` parses `+C` into
    // the time-offset mode; there is no runtime `system_flag` counterpart.
    if let Some(mode) = vm_flags.time_warp_mode {
        // The name is already validated by parse_vm_flags (a bad `+C` value went
        // to the unknown list), so the setter always accepts it here.
        let name = mode.as_atom_name();
        dreamvm_process::set_time_warp_mode(name);
        tracing::info!(time_warp_mode = name, "+C: time-warp mode set");
    }

    // standard_io / standard_error default encoding: OTP 29 defaults the device
    // to `unicode` when the host's *installed* LC_CTYPE locale has a UTF-8
    // codeset, else `latin1` (`prim_tty:unicode/1` -> setlocale + nl_langinfo).
    // This is independent of `+fnl`/`+fnu` (the filename-encoding flag above);
    // it keys purely off the live locale codeset. Probe it once at boot and
    // install the resolved default so `io:getopts(standard_io)` and the
    // `~ts`/`io:put_chars` down-coding path match C BEAM. The probe is safe (it
    // shells `locale charmap`, which drives the same glibc setlocale path);
    // when the probe is unavailable the default stays `latin1` (the OTP value
    // for the POSIX / no-locale case).
    let stdio_unicode = host_locale_codeset_is_utf8();
    // (1) Rust BIF-intercept fast path (io:format/1,2 to a self-GL, getopts
    //     defaults computed Rust-side).
    settings.set_stdio_encoding(if stdio_unicode {
        dreamvm_resources::vm_settings::StdioEncoding::Unicode
    } else {
        dreamvm_resources::vm_settings::StdioEncoding::Latin1
    });
    // (2) The no-TTY `dreamvm_user_io` server (the `-noshell` standard_io /
    //     standard_error / user server) reads its default encoding from this
    //     persistent_term at start -- the same Rust->Erlang boot seam the loader
    //     config uses (`dreamvm_sched::ensure_prim_loader_config`).
    //     `latin1`/`unicode` atoms.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    seed_stdio_default_encoding(scheduler, stdio_unicode);
    tracing::info!(
        unicode = stdio_unicode,
        "standard_io/standard_error default encoding resolved from host locale codeset"
    );

    // v0.6 backlog: remaining VmFlags fields not yet fully wired:
    //   +Q -> port-table max-capacity constructor arg
    //   +S -> scheduler thread count (pool construction)
    //   +Bd/i/c -> SIGINT handler installation at daemon startup
    //   +W -> port warning mode on PortTable
    // (NOTE: +t is wired -- applied pre-boot by extract_atom_table_size)
    Ok(())
}

/// Return the inline flags that belong to the VM runtime itself.
///
/// The launcher rewrites terminal `-S` to `++S` so later erlexec-compatible
/// passes can distinguish it from the scheduler-count `+S` flag. Its module
/// and arguments are init actions, not VM settings, so do not feed that
/// private marker to the generic `+`-flag validator. Flags read from an actual
/// `vm.args` file are intentionally left alone: a literal `++S` there remains
/// an operator-visible unknown flag.
fn inline_runtime_vm_flags(tokens: &[String]) -> Vec<erly_config::VmFlag> {
    erl_flags_to_vm_args(tokens)
        .flags
        .into_iter()
        .filter(|flag| flag.name != "++S")
        .collect()
}

/// Probe whether the host's active locale codeset is UTF-8, mirroring OTP's
/// `prim_tty:unicode/1` gate (`setlocale(LC_CTYPE, "") + nl_langinfo(CODESET)`).
///
/// `dreamvm-cli` is `#![forbid(unsafe_code)]`, so it cannot call libc directly.
/// Instead it shells the POSIX `locale charmap` utility, which performs exactly
/// that glibc query: it returns the codeset of the *installed* locale resolved
/// from `LC_ALL`/`LC_CTYPE`/`LANG`. The installed check is what distinguishes a
/// valid `C.UTF-8` (-> `UTF-8`) from a named-but-uninstalled `en_US.UTF-8`
/// (-> the C codeset `ANSI_X3.4-1968`, with a warning on stderr) -- matching
/// OTP, which keys off `setlocale` succeeding rather than the `LANG` string.
///
/// Returns `false` (latin1 default) when `locale` is absent or the codeset is
/// not UTF-8 -- the conservative OTP value for the POSIX / no-locale case.
fn host_locale_codeset_is_utf8() -> bool {
    let Ok(out) = std::process::Command::new("locale").arg("charmap").output() else {
        // `locale` not on PATH (e.g. a minimal musl container): default latin1.
        return false;
    };
    let codeset = String::from_utf8_lossy(&out.stdout);
    let codeset = codeset.trim().to_ascii_uppercase();
    // glibc reports `UTF-8`; be lenient about the hyphen for other libcs.
    codeset == "UTF-8" || codeset == "UTF8"
}

/// Seed `persistent_term:put({dreamvm_user_io, encoding}, latin1 | unicode)` so
/// the no-TTY `dreamvm_user_io` server picks the boot-resolved locale
/// default for its `?DEFAULT_OPTS` `{encoding, _}` entry at `start/0`. Mirrors
/// [`dreamvm_sched::ensure_prim_loader_config`]'s Rust-to-Erlang boot seam; the
/// io_server reads it
/// with `persistent_term:get({dreamvm_user_io, encoding}, latin1)`, so an unset
/// key (older boot path / unit harness) keeps the conservative `latin1` default.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn seed_stdio_default_encoding(scheduler: &mut Scheduler, unicode: bool) {
    use dreamvm_term::Term;

    let intern = |s: &str| {
        scheduler
            .atom_table()
            .intern(s)
            .expect("atom table cap exceeded interning stdio encoding atom")
    };
    let key = Term::tuple(vec![
        Term::atom_indexed(intern("dreamvm_user_io")),
        Term::atom_indexed(intern("encoding")),
    ]);
    let value = Term::atom_indexed(intern(if unicode { "unicode" } else { "latin1" }));
    scheduler.persistent_term_table().put(key, value);
}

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
/// applied. The `kernel:sync_nodes_*` keys are skipped (DREAM's Rust
/// `wait_sync_nodes` barrier owns them; seeding them would make an
/// eagerly-started `kernel` run a second, crashing barrier).
fn env_seed_instructions(
    env_tuples: &[EnvTuple],
) -> Result<Vec<dreamvm_code_server::BootInstruction>, DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction};
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    let is_kernel_sync_node = |app_name: &str, key: &EtfTerm| {
        app_name == "kernel"
            && matches!(key, EtfTerm::Atom(a)
                if matches!(a.as_str(),
                    "sync_nodes_mandatory" | "sync_nodes_optional" | "sync_nodes_timeout"))
    };

    let mut out = Vec::new();
    for (app_name, key_etf, val_etf) in env_tuples {
        if is_kernel_sync_node(app_name, key_etf) {
            continue;
        }
        let ac_tab_atom = EtfTerm::Atom(Atom::from_utf8(b"ac_tab").expect("static atom"));
        let env_tuple = EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::from_utf8(b"env").expect("static atom")),
            EtfTerm::Atom(Atom::from_utf8(app_name.as_bytes()).map_err(|e| {
                DaemonError::usage(format!("invalid app name in env tuple {app_name:?}: {e}"))
            })?),
            key_etf.clone(),
        ]);
        let object = EtfTerm::Tuple(vec![env_tuple, val_etf.clone()]);
        out.push(BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"ets").expect("static atom"),
            function: Atom::from_utf8(b"insert").expect("static atom"),
            args: vec![ac_tab_atom, object],
        }));
    }
    if let Some(level) = logger_level_from_env_tuples(env_tuples) {
        out.push(logger_primary_level_instruction(level));
    }
    Ok(out)
}

fn logger_level_from_env_tuples(env_tuples: &[EnvTuple]) -> Option<erly_symbols::Atom> {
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

fn logger_primary_level_instruction(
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
fn splice_env_seed_after_ac(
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

/// Run one synchronous boot-executor batch while keeping an already-connected
/// master distribution runtime live.
///
/// Ordinary launches pass `None` and retain the executor's historical drive
/// loop byte-for-byte. `erl -master` passes the one retained runtime through
/// every synchronous pre-serve boot batch; its hook performs one nonblocking
/// distribution cycle before each bounded scheduler slot.
fn run_boot_executor_with_distribution(
    scheduler: &mut Scheduler,
    script: &dreamvm_code_server::BootScript,
    boot_distribution: Option<&mut DistributionRuntime>,
) -> Result<(), dreamvm_sched::BootExecError> {
    let executor = dreamvm_sched::BootExecutor::new(scheduler);
    let Some(distribution) = boot_distribution else {
        return executor.run(script);
    };

    let runtime = tokio::runtime::Handle::current();
    let mut progress_hook = move |scheduler: &mut Scheduler| {
        tokio::task::block_in_place(|| {
            runtime.block_on(serve_master_distribution_boot_step(distribution, scheduler));
        });
    };
    executor.with_progress_hook(&mut progress_hook).run(script)
}

fn run_boot_script(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    _config: &VmConfig,
    env_tuples: &[EnvTuple],
    bundle: &dreamvm_code_server::RuntimeBundle,
    boot_distribution: Option<&mut DistributionRuntime>,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::parse_boot_script;

    // BOOT-ORDER GUARD (v0.8 E5 Stage 1b): the native spawner MUST be installed
    // before ANY BEAM code runs. A supervised native child (`{:dreamvm,
    // :spawn_native, [...]}` in an Elixir tree) is evaluated during the
    // supervisor's own init, which happens inside this function -- so an
    // installer placed after it (as the seam originally was, sitting with the
    // other native hosts ~200 lines below) makes EVERY supervised native child
    // fail `notsup`, while every unit test that drives `Scheduler` directly
    // still passes. Assert the invariant here rather than trusting comment
    // discipline: "installed at boot" has to mean "installed before BEAM code
    // runs."
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    debug_assert!(
        scheduler.has_native_spawner(),
        "install_native_spawner must run BEFORE run_boot_script -- a supervised \
         native child is evaluated during its supervisor's init and would fail \
         `notsup`"
    );
    use dreamvm_sched::BootExecutor;

    let Some(raw) = &args.boot else {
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

    let mut executor = BootExecutor::new(scheduler);
    if let Some(root) = root_dir {
        executor = executor.with_root_dir(root);
    }
    // Thread `--boot-var VAR VALUE` pairs into the executor so `{path,Dirs}`
    // directives that reference `$VAR` (notably `$RELEASE_LIB` for an embedded
    // mix/rebar3 release) resolve. clap captures the flag as a flat `[VAR,
    // VALUE, VAR, VALUE, ...]` list (`num_args = 2`, `Append`); pair them up.
    let boot_vars: Vec<(String, std::path::PathBuf)> = args
        .boot_var
        .chunks_exact(2)
        .map(|pair| (pair[0].clone(), std::path::PathBuf::from(&pair[1])))
        .collect();
    if !boot_vars.is_empty() {
        executor = executor.with_boot_vars(boot_vars);
    }
    let result = if let Some(distribution) = boot_distribution {
        let runtime = tokio::runtime::Handle::current();
        let mut progress_hook = move |scheduler: &mut Scheduler| {
            tokio::task::block_in_place(|| {
                runtime.block_on(serve_master_distribution_boot_step(distribution, scheduler));
            });
        };
        executor.with_progress_hook(&mut progress_hook).run(&script)
    } else {
        executor.run(&script)
    };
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
fn derive_boot_root_dir(boot_path: &std::path::Path) -> Option<std::path::PathBuf> {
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
fn run_start_apps(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    config: &VmConfig,
    boot_script_ran: bool,
    env_tuples: &[EnvTuple],
    is_distributed: bool,
    boot_distribution: Option<&mut DistributionRuntime>,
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
    // `wait_sync_nodes` connects the peers, so dist_ac's `find_start_node` reads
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

    // R5b: kernel is the universal OTP base -- it is always the first app
    // started (OTP's default `.boot` starts it before anything else). When the
    // only configured start_apps are distributed (so the eager `apps` list is
    // now empty), kernel still must be brought fully up in THIS pre-barrier pass
    // so the daemon is a live, kernel-running node by the time it dials peers:
    // the deferred distributed app's `ensure_all_started` would otherwise pull
    // kernel in post-barrier, racing the native `file_server_2` install
    // (`{already_started, file_server_2}` crashes kernel). Adding kernel here is
    // idempotent on every other path (it is already first when listed, and
    // `ensure_all_started(kernel)` is a no-op once kernel is running). It is
    // gated on having deferred distributed apps so a plain non-distributed boot
    // with no start_apps stays byte-identical (no synthetic kernel start).
    if !deferred.is_empty() && !apps.iter().any(|a| a == "kernel") {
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
    let prepend_kernel_process = if boot_script_ran {
        // A real `.boot` script already started AC; do not double-start.
        false
    } else {
        match kernel_app_keys_from_code_path(&scheduler.code_path(), &atoms) {
            Ok(keys) => {
                let packed = pack_app_descriptor_etf("kernel", &keys, &atoms);
                instructions.push(BootInstruction::KernelProcess(KernelProcessEntry {
                    name: Atom::from_utf8(b"application_controller").expect("static atom"),
                    module: Atom::from_utf8(b"application_controller").expect("static atom"),
                    function: Atom::from_utf8(b"start").expect("static atom"),
                    args: vec![packed],
                }));
                true
            }
            Err(e) => {
                tracing::info!(
                    "kernel.app not on code path ({e}); skipping synthetic \
                     kernelProcess(application_controller). Set `--vm-args` / \
                     `-pa $OTP/lib/kernel-VSN/ebin` to enable the OTP-AC boot."
                );
                false
            }
        }
    };
    let _ = prepend_kernel_process;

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
    // DREAM implements the `sync_nodes` barrier in Rust (`wait_sync_nodes`,
    // driven from `extract_sync_nodes_config`), NOT via OTP's `kernel_config`
    // child. If these keys were seeded into the env an eagerly-started kernel
    // reads, `kernel_config:init/1` would run a SECOND barrier at kernel-start
    // time -- before DREAM's listener + dial loop are up -- and crash with
    // `{mandatory_nodes_down, _}`. So they are never seeded into ac_tab; the
    // daemon's Rust barrier is the single source of truth.
    // OTP refs: `lib/kernel/src/kernel_config.erl` (the barrier we replace).
    let is_kernel_sync_node = |app_name: &str, key: &EtfTerm| {
        app_name == "kernel"
            && matches!(key, EtfTerm::Atom(a)
                if matches!(a.as_str(),
                    "sync_nodes_mandatory" | "sync_nodes_optional" | "sync_nodes_timeout"))
    };
    let emit_env_insert = |instructions: &mut Vec<BootInstruction>,
                           app_name: &str,
                           key_etf: &EtfTerm,
                           val_etf: &EtfTerm|
     -> Result<(), DaemonError> {
        let ac_tab_atom = EtfTerm::Atom(Atom::from_utf8(b"ac_tab").expect("static atom"));
        let env_tuple = EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::from_utf8(b"env").expect("static atom")),
            EtfTerm::Atom(Atom::from_utf8(app_name.as_bytes()).map_err(|e| {
                DaemonError::usage(format!("invalid app name in env tuple {app_name:?}: {e}"))
            })?),
            key_etf.clone(),
        ]);
        let object = EtfTerm::Tuple(vec![env_tuple, val_etf.clone()]);
        instructions.push(BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"ets").expect("static atom"),
            function: Atom::from_utf8(b"insert").expect("static atom"),
            args: vec![ac_tab_atom, object],
        }));
        Ok(())
    };

    let has_distributed = !boot_script_ran
        && env_tuples
            .iter()
            .any(|(app, key, _)| is_kernel_distributed(app, key));

    // Seed all NON-distributed env up-front, EXCEPT: the `kernel:distributed`
    // key is held back (when we control the dist_ac start ordering) and the
    // `kernel:sync_nodes_*` keys are NEVER seeded (DREAM's Rust barrier owns
    // them -- seeding them would make an eagerly-started kernel run a second,
    // crashing barrier).
    for (app_name, key_etf, val_etf) in env_tuples {
        if is_kernel_sync_node(app_name, key_etf) {
            continue;
        }
        if has_distributed && is_kernel_distributed(app_name, key_etf) {
            continue;
        }
        emit_env_insert(&mut instructions, app_name, key_etf, val_etf)?;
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
            module: Atom::from_utf8(b"application").expect("static atom"),
            function: Atom::from_utf8(b"ensure_all_started").expect("static atom"),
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
                emit_env_insert(&mut instructions, app_name, key_etf, val_etf)?;
            }
        }
        instructions.push(BootInstruction::KernelProcess(KernelProcessEntry {
            name: Atom::from_utf8(b"dist_ac").expect("static atom"),
            module: Atom::from_utf8(b"dreamvm_dist_ac").expect("static atom"),
            function: Atom::from_utf8(b"start_link").expect("static atom"),
            args: vec![],
        }));
    }

    // Start the `net_kernel` surrogate when the daemon runs distributed.
    //
    // B-DIST background: DREAM withholds `-name`/`-sname` from the OTP init
    // args so `erl_distribution:start_link/0` returns `ignore` and OTP's real
    // `net_kernel` gen_server never starts. The consequence is that pure-OTP
    // code targeting the registered name `net_kernel` directly -- notably
    // `net_adm:ping/1` -- finds no process and returns `pang` even for live
    // peers, a BEAM-compat regression.
    //
    // `dreamvm_net_kernel:start_link/0` registers under that name and replies
    // `yes` to the single call OTP peers send (`{is_auth, CallerNode}`). All
    // other calls and casts are handled with stub responses so no message is
    // dropped silently.
    //
    // Why AFTER dist_ac: the shim must be up before the dist listener binds so
    // incoming `is_auth` queries from peers that connect immediately can be
    // answered. It is placed last in the boot-instruction list so that kernel
    // and any user apps are fully started first, matching OTP's ordering
    // (kernel.erl brings up the full `net_sup` tree -- auth, net_adm process,
    // net_kernel -- inside the kernel application start, after kernel_sup starts
    // all other children).
    //
    // OTP references:
    //   `lib/kernel/src/net_adm.erl:101`    -- `ping/1` sends `{is_auth, node()}`
    //   `lib/kernel/src/net_kernel.erl:1229` -- `handle_call({is_auth, ...}) -> yes`
    if is_distributed && !boot_script_ran {
        instructions.push(BootInstruction::KernelProcess(KernelProcessEntry {
            name: Atom::from_utf8(b"net_kernel").expect("static atom"),
            module: Atom::from_utf8(b"dreamvm_net_kernel").expect("static atom"),
            function: Atom::from_utf8(b"start_link").expect("static atom"),
            args: vec![],
        }));
    }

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

    run_boot_executor_with_distribution(scheduler, &script, boot_distribution)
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
fn run_deferred_distributed_apps(
    scheduler: &mut Scheduler,
    apps: &[String],
    boot_distribution: Option<&mut DistributionRuntime>,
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
            module: Atom::from_utf8(b"application").expect("static atom"),
            function: Atom::from_utf8(b"ensure_all_started").expect("static atom"),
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

    run_boot_executor_with_distribution(scheduler, &script, boot_distribution)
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
fn distributed_app_names(env_tuples: &[EnvTuple]) -> Vec<String> {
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
fn register_init_relay(
    scheduler: &mut Scheduler,
    boot_distribution: Option<&mut DistributionRuntime>,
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

    run_boot_executor_with_distribution(scheduler, &script, boot_distribution)
        .map_err(|e| DaemonError::load(format!("init relay bring-up: {e}")))
}

/// Register the kernel I/O processes used before user startup.
///
/// Dispatches `dreamvm_user_io:ensure_kernel_io/0` through the boot executor.
/// That function spawns + registers a lightweight io_server under
/// `standard_error` (routing output to host stderr) and, when no `user` is yet
/// registered, under `user` (routing to host stdout), plus a minimal
/// `user_drv`-shaped responder (when no `user_drv` is yet registered) that
/// answers `shell:start_interactive/1`'s raw-mode probe with OTP's
/// `{error, enotsup}` / `ok` instead of the `noproc` crash a missing `user_drv`
/// would cause (the path `etop:start/1` exercises). All three are `whereis`
/// guarded so the call is idempotent.
///
/// # Why this exists
///
/// Non-interactive launch modes still need live `user` and `standard_error`
/// names because tools such as `erlc`, `escript`, and Elixir's I/O setup route
/// ordinary io_server requests through them. `dreamvm_user_io` supplies that
/// no-TTY protocol. Interactive launch modes start OTP's full
/// `user_drv`/`group` stack over DREAM's native `prim_tty` implementation.
fn register_kernel_io_processes(
    scheduler: &mut Scheduler,
    boot_distribution: Option<&mut DistributionRuntime>,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use erly_symbols::Atom;

    // OTP's `-user <Mod>` boot flag selects the user-process module:
    // `user_sup:check_flags/3` maps `{user, [User]}` -> `{list_to_atom(User),
    // start, []}` and `start_user/3` does `apply(Mod, start, [])`
    // (lib/kernel/src/user_sup.erl). A common case is `peer:start/0`:
    // `peer:start(#{connection => standard_io})` re-execs this binary with
    // `-user peer` so the child's `user` process is peer's stdio control
    // io_server (it reads the fd0 control stream and writes `{started, node()}`
    // back to the origin). DREAM's default non-interactive `user` is
    // `dreamvm_user_io`;
    // honour a custom, loadable `-user <Mod>` by yielding the `user` slot to it.
    //
    // `init_args().get("user")` is `Some([["peer"]])` for `-user peer` and
    // `None` for a default boot (the `dreamvm_user_io` default is a get_argument
    // intercept fallback, not a real init-args flag). The default and the
    // explicit `-user dreamvm_user_io` cases both stay on the byte-identical
    // `ensure_kernel_io/0` path.
    let user_mod: Option<String> = custom_user_mod(scheduler);

    // For a custom `-user <Mod>` the `user` slot is left free here and filled
    // later by `start_custom_user_process` (post-shim): the custom user process
    // (peer's stdio control io_server) opens a `{fd, 0, 1}` port whose handshake
    // write only reaches fd1 from the post-boot scheduler-drive context, not
    // from this early kernel-io boot script.
    let function: &[u8] = if user_mod.is_some() {
        b"ensure_kernel_io_no_user"
    } else {
        b"ensure_kernel_io"
    };

    let script = BootScript {
        name: "kernel_io".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"dreamvm_user_io").expect("static atom"),
            function: Atom::from_utf8(function).expect("static atom"),
            args: vec![],
        })],
    };

    run_boot_executor_with_distribution(scheduler, &script, boot_distribution)
        .map_err(|e| DaemonError::load(format!("kernel IO bring-up: {e}")))?;

    match user_mod.as_deref() {
        Some(module) => daemon_note!(
            "dreamvm daemon: kernel IO tree registered (standard_error + user_drv; \
             user deferred to {module}:start/0 per -user flag)"
        ),
        None => daemon_note!(
            "dreamvm daemon: kernel IO tree registered (standard_error + user + user_drv)"
        ),
    }
    Ok(())
}

/// Honour OTP's `-user <Mod>` boot flag by applying `<Mod>:start/0` as the
/// `user` process, AFTER the early kernel-io bring-up and the erl-shim flags.
///
/// OTP's `user_sup:check_flags/3` maps `{user, [User]}` -> `{list_to_atom(User),
/// start, []}` and `start_user/3` does `apply(Mod, start, [])`
/// (`lib/kernel/src/user_sup.erl:124,105`). The headline case is `-user peer`:
/// `peer:start(#{connection => standard_io})` re-execs this binary with
/// `-user peer`, and `peer:start/0` spawns the stdio control io_server, registers
/// it as `user`, and writes `{started, node()}` back to the origin over a
/// `open_port({fd, 0, 1})` port (`lib/stdlib/src/peer.erl:1361,1441`).
///
/// # Why post-shim, not in `register_kernel_io_processes`
///
/// This runs at the same boot point as the `-eval`/`-s`/`-run` shim apply, after
/// the early kernel-io bring-up: a quiet user process (peer parks in `receive`
/// the instant its handshake is out) needs the boot driver kept alive long
/// enough for its io_server to register `user` and issue the handshake write --
/// `start_user_process/1` does that settle. The bytes reach fd1 via the
/// `{fd, 0, 1}` port write's flush (`Port::write`, `dreamvm-port`); without that
/// flush the lone handshake sat in `tokio::io::stdout()`'s buffer and the origin
/// timed out.
///
/// `peer:start/0` wraps its body in `catch _:_ -> erlang:halt(1)`, so a failure
/// to bring up the control channel halts the child loudly (the origin's
/// `peer:start/1` then surfaces it). The apply returning the channel-handler pid
/// is the success path; any boot-script error is surfaced as a daemon load error.
///
/// The apply is dispatched through `dreamvm_user_io:start_user_process/1`, which
/// applies `<Mod>:start/0` and then keeps the boot driver alive (short timer
/// ticks) until the spawned user process has registered `user` and had a slot to
/// issue its startup handshake write. See `start_user_process/1`.
fn start_custom_user_process(scheduler: &mut Scheduler, user_mod: &str) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;
    use erly_symbols::Atom;

    let mod_atom = Atom::from_utf8(user_mod.as_bytes())
        .map_err(|_| DaemonError::load("-user <Mod> start: atom table exhausted"))?;

    let script = BootScript {
        name: "user_process".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"dreamvm_user_io").expect("static atom"),
            function: Atom::from_utf8(b"start_user_process").expect("static atom"),
            args: vec![erly_etf::Term::Atom(mod_atom)],
        })],
    };

    BootExecutor::new(scheduler)
        .run(&script)
        .map_err(|e| DaemonError::load(format!("-user {user_mod} start: {e}")))?;

    daemon_note!("dreamvm daemon: user process started via {user_mod}:start/0 (-user flag)");
    Ok(())
}

/// Honour OTP's `-user <Mod>` boot flag on the DISTRIBUTED path by SPAWNING
/// `<Mod>:start/0` as a free-running BEAM process that the daemon serve loop
/// (`run_until_signal`) drives concurrently with the dist receive loop -- as
/// opposed to [`start_custom_user_process`], which pumps it to completion inline
/// on the boot driver.
///
/// # Why a concurrent spawn (the boot-concurrency fix)
///
/// A DEFAULT-DISTRIBUTION peer child (`peer:start(#{name => ...})` with no
/// `connection` option) re-execs this binary with `-user peer -origin
/// <Base64OriginPid>`. Its `peer:start/0` dist branch makes a SYNCHRONOUS
/// `gen_server:call(OriginProcess, {starting, node()})` over Erlang
/// distribution (`lib/stdlib/src/peer.erl::start_peer_channel_handler/0`, the
/// `{ok, [[Base64EncProc]]}` clause). Completing that call requires the daemon
/// serve loop to be live: the call's `monitor(OriginProcess)` parks a
/// BEAM-triggered connect request that `drain_beam_connect_requests` dials, the
/// gen_call message rides a `pending_dist_send` that `flush_pending_dist_sends`
/// flushes, and the `ok` reply arrives over `DreamNode::poll_all`. Driving the
/// `-user` process to completion BEFORE that loop starts (the
/// `start_custom_user_process` path) deadlocks -- none of those legs runs -- and
/// the origin's `peer:start_link/1` surfaces `{'EXIT', timeout}`.
///
/// Spawning instead leaves `dreamvm_user_io:start_user_process/1` (which applies
/// `<Mod>:start/0` and settles `user`) running in its own process. The boot
/// driver issues the `erlang:spawn/3` and returns; the spawned process is left
/// runnable for the immediately-following `run_until_signal` to drive. The
/// `erlang:spawn/3` indirection (rather than `Scheduler::spawn`) keeps the exact
/// auto-load + process-setup path `start_user_process` already exercises.
///
/// Used only on the distributed path; the non-distributed standard_io peer stays
/// on the synchronous [`start_custom_user_process`] path (no dist dependency).
fn spawn_custom_user_process_concurrent(
    scheduler: &mut Scheduler,
    user_mod: &str,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;
    use erly_symbols::Atom;

    let mod_atom = Atom::from_utf8(user_mod.as_bytes())
        .map_err(|_| DaemonError::load("-user <Mod> start: atom table exhausted"))?;

    // `erlang:spawn(dreamvm_user_io, start_user_process, [Mod])`: the boot
    // driver applies this inline, the spawn returns a pid immediately, and the
    // driver exits -- leaving `start_user_process(Mod)` runnable in its own
    // process for the serve loop to drive.
    let script = BootScript {
        name: "user_process_spawn".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"erlang").expect("static atom"),
            function: Atom::from_utf8(b"spawn").expect("static atom"),
            args: vec![
                erly_etf::Term::Atom(Atom::from_utf8(b"dreamvm_user_io").expect("static atom")),
                erly_etf::Term::Atom(Atom::from_utf8(b"start_user_process").expect("static atom")),
                erly_etf::Term::List {
                    elements: vec![erly_etf::Term::Atom(mod_atom)],
                    tail: Box::new(erly_etf::Term::Nil),
                },
            ],
        })],
    };

    BootExecutor::new(scheduler)
        .run(&script)
        .map_err(|e| DaemonError::load(format!("-user {user_mod} spawn: {e}")))?;

    daemon_note!(
        "dreamvm daemon: user process spawned via {user_mod}:start/0 \
         (-user flag, concurrent with dist serve loop)"
    );
    Ok(())
}

/// Start an OTP remote shell after DREAM's native distribution transport is
/// ready to service the connection.
///
/// The boot-time `user_drv` is already alive in no-shell mode. Spawning the
/// `start_shell/1` call leaves its synchronous `gen_statem:call` runnable in a
/// BEAM process while the daemon enters `run_until_signal`; that loop drains
/// the resulting native connect request and carries the remote group protocol.
fn spawn_remote_shell_concurrent(
    scheduler: &mut Scheduler,
    shell: &DeferredRemoteShell,
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;
    use erly_symbols::Atom;

    let atom = |name: &'static [u8]| Atom::from_utf8(name).expect("static atom");
    let (target, module, function, arguments) = match shell {
        DeferredRemoteShell::Erlang(target) => {
            let target_charlist = erly_etf::Term::List {
                elements: target
                    .chars()
                    .map(|codepoint| {
                        let codepoint = codepoint as u32;
                        if codepoint <= u8::MAX as u32 {
                            erly_etf::Term::SmallInteger(codepoint as u8)
                        } else {
                            erly_etf::Term::Integer(codepoint as i32)
                        }
                    })
                    .collect(),
                tail: Box::new(erly_etf::Term::Nil),
            };
            let args = erly_etf::Term::Map(vec![(
                erly_etf::Term::Atom(atom(b"initial_shell")),
                erly_etf::Term::Tuple(vec![erly_etf::Term::Atom(atom(b"remote")), target_charlist]),
            )]);
            (target, atom(b"user_drv"), atom(b"start_shell"), vec![args])
        }
        DeferredRemoteShell::Iex(target) => (
            target,
            atom(b"dreamvm_user_io"),
            atom(b"start_iex_shell"),
            Vec::new(),
        ),
    };
    let script = BootScript {
        name: "remsh_spawn".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom(b"erlang"),
            function: atom(b"spawn"),
            args: vec![
                erly_etf::Term::Atom(module),
                erly_etf::Term::Atom(function),
                erly_etf::Term::List {
                    elements: arguments,
                    tail: Box::new(erly_etf::Term::Nil),
                },
            ],
        })],
    };

    BootExecutor::new(scheduler)
        .run(&script)
        .map_err(|e| DaemonError::load(format!("remote shell {target} spawn: {e}")))?;
    Ok(())
}

/// Remove the temporary `-noshell` inserted by `configure_init_args` after
/// user_sup has consumed it. The deferred-remsh condition excludes an
/// operator-supplied shell-control flag, so every `noshell` entry here is the
/// implementation-only one.
fn clear_deferred_remsh_noshell(scheduler: &mut Scheduler) {
    pop_boot_only_init_flag(scheduler, "noshell");
}

/// Whether DREAM, rather than the booted `user_sup`, applies `<Mod>:start/0`
/// for a custom `-user <Mod>` -- and therefore whether `configure_init_args`
/// appends the boot-only `-nouser` that keeps `user_sup` off it.
///
/// Only `peer` takes this route, because `peer:start/0` is the one custom user
/// that BLOCKS on machinery DREAM has not started yet: a synchronous
/// `gen_server:call(OriginProcess, {starting, node()})` over distribution,
/// which DREAM binds long after the boot script. `spawn_custom_user_process_concurrent`
/// runs it once the serve loop can carry that call, and
/// `start_custom_user_process` does it inline for a `standard_io` peer, which
/// has no dist dependency.
///
/// The Elixir family also passes a custom `-user`, and is deliberately NOT
/// deferred. `elixir:start/0` does not block on anything DREAM defers, and its
/// launchers order the rest of the Elixir CLI around `user_sup` having already
/// run: suppressing it there left `iex -S mix` with no `user` and no output.
/// Those launchers pass `-boot no_dot_erlang` themselves, so `user_sup` starts
/// their user process exactly as OTP does.
fn defers_custom_user_start(custom_user_mod: Option<&str>) -> bool {
    custom_user_mod == Some(PEER_USER_MODULE)
}

/// Remove the temporary `-nouser` inserted by `configure_init_args` to keep a
/// custom `-user <Mod>` away from `user_sup` while the boot script ran.
///
/// Dropping it here (before any `-eval`/`-s`/`-run` MFA and before the deferred
/// `<Mod>:start/0`) restores the flag set the operator actually supplied, so
/// `init:get_arguments/0` reports `{user, [Mod]}` with no `{nouser, []}` -- what
/// `peer:start_peer_channel_handler/0` filters on when it hands a non-detached
/// peer's flags back to `user_sup:init/1`.
fn clear_deferred_user_nouser(scheduler: &mut Scheduler) {
    pop_boot_only_init_flag(scheduler, "nouser");
}

/// Drop the last occurrence of an implementation-only init flag from both the
/// keyed and the ordered views, so `init:get_argument/1` and
/// `init:get_arguments/0` agree that it is gone.
fn pop_boot_only_init_flag(scheduler: &mut Scheduler, flag: &str) {
    let current = Arc::clone(&*scheduler.init_args());
    let mut flags = current.flags.clone();
    if let Some(values) = flags.get_mut(flag) {
        values.pop();
        if values.is_empty() {
            flags.remove(flag);
        }
    }
    let mut ordered_flags = current.ordered_flags.clone();
    if let Some(index) = ordered_flags.iter().rposition(|(name, _)| name == flag) {
        ordered_flags.remove(index);
    }
    let mut updated = current.as_ref().clone();
    updated.flags = flags;
    updated.ordered_flags = ordered_flags;
    scheduler.set_init_args(updated);
}

/// Read the custom `-user <Mod>` flag (non-default) from the scheduler's init
/// args, if present. `None` for a default boot or an explicit
/// `-user dreamvm_user_io` (both stay on the built-in non-interactive path).
fn custom_user_mod(scheduler: &Scheduler) -> Option<String> {
    scheduler
        .init_args()
        .get("user")
        .and_then(|occ| occ.first())
        .and_then(|vals| vals.first())
        .filter(|m| m.as_str() != "dreamvm_user_io")
        .cloned()
}

/// Install a live native `file_server_2` host (ADR 0015 C3) iff OTP's own
/// `file_server` is NOT already serving it.
///
/// # The reconciliation (coexist via no-collide guard)
///
/// `file_server_2` has TWO possible providers in a DREAM daemon:
///
/// 1. **OTP's `file_server`** -- when `kernel` boots (a `--boot` script or the
///    synthetic `application_controller` + `ensure_all_started(kernel)` path),
///    `kernel_sup`'s `{file_server, start_link, []}` child
///    (`lib/kernel/src/kernel.erl`) registers `file_server_2` and serves the
///    full gen_server protocol -- including `{open, Name, Modes}` ->
///    `file_io_server` Pid, which the native host does NOT yet implement. This
///    is the front door on every kernel-booting run (proven by
///    `crates/dreamvm/tests/file_io_server_probe.rs`).
///
/// 2. **The native `SupervisedFileHost`** -- erly's Rust `FileHost` over the
///    scheduler's NodeSubstrate and resident-operation boundary. Serves the whole-file / stat /
///    dir surface; the streaming `{open, ...}` device is a separate erly-side
///    lane.
///
/// Installing the native host under `file_server_2` while OTP's `file_server`
/// already holds the name would `HostOp::Register` a duplicate (the supervisor
/// pid loses to OTP's already-bound name) AND, worse, give callers a server
/// that hangs on `{open, ...}` -- a regression on a working boot. So this
/// helper is a **no-collide guard**: it resolves `file_server_2` first and only
/// installs the native host when the name is unbound (the bare-VM path: a
/// `dreamvm` run with no kernel boot, e.g. a minimal app or a `--start` of an app
/// that uses `file_server_2` without pulling in `kernel`).
///
/// The clean end state -- the native host as the sole front door, retiring both
/// OTP's `file_server` boot child and the interp's `dispatch_file_bif`
/// intercept together -- is a deliberate, sequenced swap tracked in the Chain A
/// backlog, not this chunk (it would regress the working `prim_file` and
/// `file_io_server` paths if done piecemeal). This guard is the smallest safe
/// wiring that gives a real bare-VM `dreamvm` run a live `file_server_2`.
///
/// # Why this point in boot
///
/// Called after `run_start_apps` (kernel/AC boot is complete) and
/// `run_erl_shim_flags`, so any `kernel_sup` `file_server` registration has
/// already drained into the shared name registry and `ProcessServices` sees
/// it. This runs inside the boot-SIGTERM-watchdog window (before the
/// orderly-drain handoff), which is correct: a SIGTERM here exits immediately,
/// the boot-phase semantics.
///
/// # Root + write surface
///
/// The native host is rooted at `/` and write-enabled (`read_only: false`) so
/// it matches OTP's `file_server`, which is NOT sandboxed and serves writes.
/// `FileRoot` strips a leading `/` and resolves relative to root, so root `/`
/// gives the full-filesystem view a BEAM `file_server_2` provides.
fn install_native_file_server_2(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_file_server_2;
    use dreamvm_term::AtomIndex;
    use erly_file_host_core::{FileHostConfig, FileRoot};
    use erly_symbols::Atom;

    let name = match Atom::from_utf8(b"file_server_2") {
        Ok(a) => a,
        // `from_utf8` of a static ASCII byte string only fails on an exhausted
        // atom table; if that happens the node is already in deep trouble and
        // the file host is the least of its problems -- skip silently.
        Err(_) => return,
    };
    let name_index = AtomIndex::pack(name, 0, 0);

    // No-collide guard: if OTP's kernel_sup file_server (or any process)
    // already holds `file_server_2`, it is the front door, so do not install.
    if scheduler
        .process_services()
        .whereis_name(&name_index)
        .is_some()
    {
        tracing::info!(
            "file_server_2 already registered (OTP file_server or a prior \
             install); native host not installed"
        );
        return;
    }

    // Bare-VM path: nothing registered file_server_2. Install the native host
    // so a `dreamvm` run that reaches it (without booting kernel) has a live
    // server instead of a `noproc`.
    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_file_server_2(
        scheduler,
        FileRoot::new(std::path::PathBuf::from("/")),
        FileHostConfig { read_only: false },
        &runtime,
    ) else {
        tracing::warn!("native file_server_2 host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so the name resolves on the very next caller
    // (run_start_apps' BootExecutor has already returned, so nothing else will
    // pump a slot before the serve loop starts).
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed native file_server_2 host (bare-VM path; \
         supervisor {supervisor_pid:?})"
    );
}

/// Install the erpc spawn-request host (K-C C-1) as an INERT, registered presence.
///
/// # Why inert -- the fall-through contract
///
/// Inbound `erpc:call(Node, M, F, A)` lowers to a `DOP_SPAWN_REQUEST` of
/// `erpc:execute_call/4`, which DREAM already serves BEAM-natively (the
/// scheduler's inbound-spawn drain applies the MFA as loaded bytecode -- the full
/// `rpc`/`erpc` surface round-trips today). [`install_erpc_host`] spawns the host
/// supervised + driven but wires NOTHING onto the dist drain, so the BEAM-native
/// path stays the front door for every MFA: the host cannot intercept-and-fail.
/// The returned [`ErpcHostHandle`] is intentionally dropped here -- it is the
/// producer a FUTURE scheduler-side forward would hold; until that lands, no
/// inbound request reaches the host, which is exactly the safe inert state.
///
/// # Why this point in boot
///
/// Same window as `install_native_file_server_2`: after `run_start_apps`, inside
/// the boot-SIGTERM-watchdog window. The host spawns a `RustProcess`; running one
/// scheduler slot settles it.
fn install_native_erpc_host(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_erpc_host;

    let runtime = tokio::runtime::Handle::current();
    let Ok((supervisor_pid, _handle)) = install_erpc_host(scheduler, &runtime) else {
        tracing::warn!("native erpc host skipped: VM process limit reached");
        return;
    };

    // Settle the RustProcess spawn so the supervisor is live in the table.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed inert erpc host (BEAM-native erpc:call \
         fall-through preserved; supervisor {supervisor_pid:?})"
    );
}

/// Install the group-leader io device (K-C C-2) as an ADDITIVE, non-rerouting
/// presence.
///
/// # Why additive -- the no-reroute contract
///
/// [`install_io_host`] registers `group_leader` discovery-only (the erly `IoHost`
/// doc: it does NOT route any process's I/O; OTP resolves I/O through the
/// per-process `group_leader()` BIF, not this registered name) and renders to a
/// `DiscardSink`, so no process's GL field changes and the device produces no
/// host-fd output. The daemon's existing output paths -- the `io_format` fast
/// path and the `user`/`standard_error` kernel IO tree the logger writes through
/// -- are untouched, so the logger formatter/runtime diffs stay green.
///
/// # Why this point in boot
///
/// Same window as the file/erpc installs: after `run_start_apps`, inside the
/// boot-SIGTERM-watchdog window. Running one scheduler slot drains the
/// `HostOp::Register` so `whereis(group_leader)` resolves the supervisor pid.
fn install_native_io_host(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_io_host;

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_io_host(scheduler, &runtime) else {
        tracing::warn!("native io host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `group_leader` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed additive io device (group_leader discovery-only, \
         discard sink; supervisor {supervisor_pid:?})"
    );
}

/// Install the `code_server` query host (K-C C-4a) as an ADDITIVE, registered
/// presence.
///
/// # Why ADDITIVE
///
/// The host answers the `get_object_code` / `all_loaded` gen_server protocol
/// from a point-in-time snapshot of DREAM's loaded modules. Dynamic loading
/// and purge operations remain on the existing BIF-side `CodeServer` (ADR 0010)
/// front door -- this host is the gen_server *query* facade.
///
/// No-collide guard: if `code_server` is already registered (e.g. OTP's own
/// `kernel_sup` `code_server` child on a real `.boot` run), the host is skipped
/// silently -- installing under the same name would double-register.
///
/// # Why this point in boot
///
/// Same window as the file/erpc/io installs: after `run_start_apps`, inside the
/// boot-SIGTERM-watchdog window. Running one scheduler slot drains the
/// `HostOp::Register` so `whereis(code_server)` resolves immediately.
fn install_native_code_host(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_code_host;
    use dreamvm_term::AtomIndex;
    use erly_symbols::Atom;

    let name = match Atom::from_utf8(b"code_server") {
        Ok(a) => a,
        Err(_) => return,
    };
    let name_index = AtomIndex::pack(name, 0, 0);

    // No-collide guard: skip if OTP's code_server (or any prior install) holds
    // the name. Installing twice would double-register and destabilise a
    // working boot.
    if scheduler
        .process_services()
        .whereis_name(&name_index)
        .is_some()
    {
        tracing::info!("code_server already registered; native code query host not installed");
        return;
    }

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_code_host(scheduler, &runtime) else {
        tracing::warn!("native code host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `code_server` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed additive code_server query host (get_object_code / \
         all_loaded; supervisor {supervisor_pid:?})"
    );
}

/// Install the `global_name_server` local-registry host (K-C C-4b) as an
/// ADDITIVE, registered presence.
///
/// # Why ADDITIVE
///
/// The host registers `global_name_server` and answers the local-node OTP
/// registry protocol (`register` / `unregister` / `whereis_name` / `send`).
/// The cluster-wide distributed-lock protocol is not served (the erly core
/// defers it; see `global_host.rs` module doc). Wiring the query hatch gives
/// the host's `where/1` liveness gate an authoritative registered-name read.
///
/// No-collide guard: if `global_name_server` is already registered (e.g. by a
/// real OTP `global` application), skip because installing twice is
/// destabilising.
///
/// # Why this point in boot
///
/// Same window as the other C-4 installs: after `run_start_apps`, before the
/// boot-SIGTERM-watchdog abort. One scheduler slot settles the registration.
fn install_native_global_host(scheduler: &mut Scheduler) {
    use dreamvm_host_runtime::install_global_host;
    use dreamvm_term::AtomIndex;
    use erly_symbols::Atom;

    let name = match Atom::from_utf8(b"global_name_server") {
        Ok(a) => a,
        Err(_) => return,
    };
    let name_index = AtomIndex::pack(name, 0, 0);

    // No-collide guard: skip if a prior install or OTP's global application
    // already registered the name.
    if scheduler
        .process_services()
        .whereis_name(&name_index)
        .is_some()
    {
        tracing::info!(
            "global_name_server already registered; native global registry host not installed"
        );
        return;
    }

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) = install_global_host(scheduler, &runtime) else {
        tracing::warn!("native global host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `global_name_server` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed additive global_name_server registry host \
         (local-node registry; supervisor {supervisor_pid:?})"
    );
}

/// Install the `net_kernel` query host (K-C C-4c) on the distributed path,
/// guarded by a no-collide check against the existing `dreamvm_net_kernel` BEAM
/// shim.
///
/// # No-collide contract
///
/// When `is_distributed && !boot_script_ran`, `run_start_apps` already started
/// `dreamvm_net_kernel:start_link/0` as a `KernelProcess` boot instruction,
/// which registers `net_kernel`. In that case the Rust host is NOT installed
/// (the shim answers `{is_auth, ...}` and the host would be a redundant second
/// process). If `boot_script_ran` (real OTP `.boot`), OTP's real `net_kernel`
/// gen_server is registered instead. The same guard applies.
///
/// On boot paths where neither ran (non-distributed bare-VM, tests with no
/// kernel), `net_kernel` is unregistered and we install the Rust host.
///
/// # Why this point in boot
///
/// After node_name is qualified (so we have a valid name to pass) and after
/// `run_start_apps` (so the BEAM shim is settled if it runs), but still inside
/// the boot-SIGTERM-watchdog window. One scheduler slot settles the name bind.
fn install_native_net_kernel_host(scheduler: &mut Scheduler, node_name_str: &str, longnames: bool) {
    use dreamvm_host_runtime::install_net_kernel_host;
    use dreamvm_term::AtomIndex;
    use erly_symbols::Atom;

    let name = match Atom::from_utf8(b"net_kernel") {
        Ok(a) => a,
        Err(_) => return,
    };
    let name_index = AtomIndex::pack(name.clone(), 0, 0);

    // No-collide guard: if the dreamvm_net_kernel BEAM shim (or OTP's real
    // net_kernel) already registered the name. The shim is the
    // authoritative front door for `{is_auth, ...}` on the distributed path.
    if scheduler
        .process_services()
        .whereis_name(&name_index)
        .is_some()
    {
        tracing::info!(
            "net_kernel already registered (dreamvm_net_kernel shim or OTP); \
             native net_kernel host not installed"
        );
        return;
    }

    let node_name_atom = match Atom::from_utf8(node_name_str.as_bytes()) {
        Ok(a) => a,
        Err(_) => {
            tracing::warn!(
                "net_kernel host install: node name '{node_name_str}' is not a valid atom; skipped"
            );
            return;
        }
    };

    // OTP default net_ticktime is 60 seconds (net_kernel.erl TICK_TIME constant).
    // DREAM does not (yet) parse the `[kernel, {net_ticktime, T}]` sys.config
    // tuple here; 60 is the correct default for the vast majority of deployments.
    let net_ticktime: u32 = 60;

    let runtime = tokio::runtime::Handle::current();
    let Ok(supervisor_pid) =
        install_net_kernel_host(scheduler, node_name_atom, net_ticktime, longnames, &runtime)
    else {
        tracing::warn!("native net_kernel host skipped: VM process limit reached");
        return;
    };

    // Drain the HostOp::Register so `net_kernel` resolves to the supervisor.
    let _ = scheduler.run_one();

    daemon_note!(
        "dreamvm daemon: installed net_kernel query host \
         (nodename={node_name_str}, longnames={longnames}; supervisor {supervisor_pid:?})"
    );
}

/// Extract the `sync_nodes_*` configuration from the effective `sys.config`
/// sources (same precedence as `collect_daemon_env_tuples` -- last source wins for
/// overlapping keys).
///
/// Returns an empty [`SyncNodesConfig`] when no sys.config files are
/// configured or none contain a `kernel` section with the three keys.
///
/// Called from `run_node` after the env table is seeded so the same file
/// sources are used for both seeding and sync-node extraction.
///
/// An invalid `sync_nodes_timeout` (non-integer / `<= 0`) or a non-list
/// `sync_nodes_mandatory` / `sync_nodes_optional` fails the daemon loud with
/// a `badopt` error, mirroring OTP's `kernel_config` throw when the kernel
/// application starts (`lib/kernel/src/kernel_config.erl::get_sync_timeout/0`
/// and friends). DREAM surfaces it here -- the boot-time consumption point --
/// rather than silently coercing the bad value to infinity / an empty list.
fn extract_sync_nodes_config(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<SyncNodesConfig, DaemonError> {
    let fallback;
    let configs = if let Some(configs) = args.loaded_sys_config.as_deref() {
        configs
    } else {
        fallback = load_unprepared_file_sys_configs(args, release_layout)?;
        &fallback
    };

    // Fold all sources in their original order. The shared prepared values
    // ensure descriptors are not read twice and every consumer sees the same
    // include expansion and precedence.
    let mut result = SyncNodesConfig::default();
    for loaded in configs {
        // A malformed sync_nodes_* value is a hard boot error, not a skip: OTP
        // throws `{error, {badopt, ...}}` when the kernel application starts,
        // so DREAM fails the daemon loud here rather than silently coercing.
        let extracted = extract_kernel_sync_nodes(&loaded.config).map_err(|e| {
            DaemonError::usage(format!(
                "invalid kernel sync_nodes configuration in {}: {e}",
                loaded.display
            ))
        })?;
        // Last-wins: a file that explicitly sets a field overrides prior files.
        if !extracted.optional.is_empty() {
            result.optional = extracted.optional;
        }
        if !extracted.mandatory.is_empty() {
            result.mandatory = extracted.mandatory;
        }
        if extracted.timeout_ms.is_some() {
            result.timeout_ms = extracted.timeout_ms;
        }
    }

    Ok(result)
}

/// Extract the `kernel` `error_logger_format_depth` value from the effective
/// `sys.config` sources and push it into the `dreamvm-logging` backend so the
/// `error_logger:get_format_depth/0` BIF reports the configured depth.
///
/// Uses the same sys.config source precedence as `collect_daemon_env_tuples`
/// and `extract_sync_nodes_config` (release-discovered first, then explicit
/// `--sys-config`, then `-config` entries from vm.args / erl_flags), so the
/// depth seen by the BIF matches the env the application controller seeds.
/// Last-wins: a later file's `error_logger_format_depth` overrides earlier ones.
///
/// Returns `None` when no sys.config configures the key. Configured terms are
/// preserved exactly; `get_format_depth/0` later clamps integers, recognizes
/// `unlimited`, or raises `case_clause` for an invalid value. An unreadable or
/// unparseable file is skipped here because `collect_daemon_env_tuples` already
/// surfaced that error.
///
/// ## OTP reference
///
/// `lib/kernel/src/error_logger.erl::get_format_depth/0`.
fn extract_format_depth_config(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Option<erly_etf::Term> {
    use dreamvm_config::extract_kernel_format_depth;

    let fallback;
    let configs = if let Some(configs) = args.loaded_sys_config.as_deref() {
        configs
    } else {
        fallback = load_unprepared_file_sys_configs(args, release_layout).ok()?;
        &fallback
    };

    // Last-wins: walk every source and keep the last one that sets the key.
    let mut depth = None;
    for loaded in configs {
        if let Some(value) = extract_kernel_format_depth(&loaded.config) {
            depth = Some(value);
        }
    }
    depth
}

/// Wait for `sync_nodes_mandatory` and attempt `sync_nodes_optional` nodes
/// before the node enters its serve loop.
///
/// This mirrors the `kernel_config:sync_nodes/0` +  `wait_nodes/2` logic in
/// OTP, implemented in Rust at the daemon boot path. The OTP implementation
/// is in `lib/kernel/src/kernel_config.erl` (lines 96-158 in OTP 27):
///
/// - For each mandatory + optional node: attempt `node.connect(peer)`.
///   The connect is best-effort (OTP calls `net_adm:ping`); an immediate
///   failure just means the peer is not yet up and we wait.
/// - Poll `node.nodes_connected()` until all mandatory nodes are visible
///   or the timeout fires.
/// - Timeout with mandatory nodes still missing: log and return
///   `sync_error` (OTP exits with `{error, {mandatory_nodes_down, Nodes}}`).
/// - Optional nodes missing at timeout: log and continue (OTP: `ok`).
///
/// ## OTP reference
///
/// `lib/kernel/src/kernel_config.erl::sync_nodes/0` and `wait_nodes/2`
/// (OTP 27, lines 96-158).  The poll interval is not specified by OTP
/// (it uses a `receive ... after Timeout` pattern that blocks until the
/// next nodeup signal); DREAM polls on a 250 ms cadence.
/// Drive `fut` to completion while pumping the scheduler, for a boot-path
/// coordinator operation that awaits a native-callback-into-BEAM result (a
/// custom `epmd_module`'s `register_node/3` etc., applied on the VM).
///
/// The applied MFA is a real BEAM process: its result one-shot only fires when
/// `scheduler.run_one()` routes the transient applier's exit. This boot point
/// runs BEFORE the serve loop, so nothing else pumps the scheduler. This helper
/// interleaves bounded `run_one` bursts -- wrapped in `block_in_place` so the
/// tokio reactor keeps advancing the future's own network I/O and the one-shot
/// send lands -- with polls of `fut` until it resolves. It never blocks a
/// scheduler thread (`run_one` is the cooperative slot driver; the await is off
/// the scheduler), honouring the resilience discipline.
///
/// Only the custom-`epmd_module` path uses this; the default registration is
/// pure Rust I/O and awaits directly.
async fn pump_scheduler_until<F>(scheduler: &mut Scheduler, fut: F) -> F::Output
where
    F: std::future::Future,
{
    tokio::pin!(fut);
    loop {
        tokio::task::block_in_place(|| {
            for _ in 0..256 {
                match scheduler.run_one() {
                    dreamvm_sched::RunResult::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait);
                        break;
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    dreamvm_sched::RunResult::ResidentActionWait(_) => {
                        scheduler.park_for_io_public(10);
                        break;
                    }
                    dreamvm_sched::RunResult::Drained => break,
                    _ => {}
                }
            }
        });
        tokio::select! {
            biased;
            out = &mut fut => return out,
            _ = tokio::time::sleep(std::time::Duration::from_millis(1)) => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServeRunObservation {
    Drained,
    ProcessCapacityWait(dreamvm_sched::ProcessCapacityWait),
    #[cfg(feature = "term-heap-kernel-migration")]
    ResidentActionWait,
    Continue,
    Stop(u8),
}

/// Apply the serve loop's terminal-result policy to every scheduler drive
/// point, including custom-EPMD callback pumps.
fn observe_serve_run_result(
    result: dreamvm_sched::RunResult,
    shim_runner: &mut Option<dreamvm_term::Pid>,
) -> ServeRunObservation {
    use dreamvm_sched::RunResult;

    match result {
        RunResult::ProcessCapacityWait(wait) => ServeRunObservation::ProcessCapacityWait(wait),
        #[cfg(feature = "term-heap-kernel-migration")]
        RunResult::ResidentActionWait(_) => ServeRunObservation::ResidentActionWait,
        RunResult::Drained => ServeRunObservation::Drained,
        RunResult::NodeTerminated(reason) => {
            daemon_enote!("dreamvm daemon: node terminated: {reason:?}");
            ServeRunObservation::Stop(1)
        }
        RunResult::HaltRequested(code) => {
            let os_code = halt_code_for_exit(code);
            daemon_enote!("dreamvm daemon: halt requested (init exit code={code}, os={os_code})");
            ServeRunObservation::Stop(os_code)
        }
        RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, _)
            if shim_runner.as_ref() == Some(&pid) =>
        {
            *shim_runner = None;
            ServeRunObservation::Continue
        }
        RunResult::Exited(pid, reason, _) if shim_runner.as_ref() == Some(&pid) => {
            daemon_enote!("dreamvm daemon: distributed erl-shim runner exited: {reason:?}");
            ServeRunObservation::Stop(1)
        }
        RunResult::Exception(pid, error) if shim_runner.as_ref() == Some(&pid) => {
            daemon_enote!("dreamvm daemon: distributed erl-shim runner failed: {error:?}");
            ServeRunObservation::Stop(1)
        }
        _ => ServeRunObservation::Continue,
    }
}

/// Custom-EPMD scheduler pump that forwards every terminal serve-loop result.
async fn pump_scheduler_until_tracked<F>(
    scheduler: &mut Scheduler,
    shim_runner: &mut Option<dreamvm_term::Pid>,
    fut: F,
) -> Result<F::Output, u8>
where
    F: std::future::Future,
{
    tokio::pin!(fut);
    loop {
        let stop_code = tokio::task::block_in_place(|| {
            for _ in 0..256 {
                match observe_serve_run_result(scheduler.run_one(), shim_runner) {
                    ServeRunObservation::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait);
                        break;
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    ServeRunObservation::ResidentActionWait => {
                        scheduler.park_for_io_public(10);
                        break;
                    }
                    ServeRunObservation::Drained => break,
                    ServeRunObservation::Continue => {}
                    ServeRunObservation::Stop(code) => return Some(code),
                }
            }
            None
        });
        if let Some(code) = stop_code {
            return Err(code);
        }
        tokio::select! {
            biased;
            out = &mut fut => return Ok(out),
            _ = tokio::time::sleep(std::time::Duration::from_millis(1)) => {}
        }
    }
}

/// Wrap an outbound-dial future in [`pump_scheduler_until`] WHEN the node
/// resolves peers through a custom `epmd_module`'s BEAM callbacks
/// ([`DreamNode::dials_via_epmd_module`]); otherwise await it directly.
///
/// A custom-`epmd_module` dial applies `address_please/3` / `port_please/2` as
/// real BEAM processes across the native-callback boundary, and those replies
/// only land while the scheduler runs. The boot listen path already pumps
/// around its `node.listen` future; every outbound dial that happens AFTER boot
/// -- inside the serve loop (`run_until_signal`) or the `sync_nodes` barrier
/// (`wait_sync_nodes`) -- needs the same wrapper, because the awaiting call site
/// is itself what would otherwise drive the scheduler, so a bare `.await`
/// deadlocks (the dial waits on a callback reply that waits on the scheduler
/// that waits on the dial to return). The default `erl_epmd` / `ERL_DIST_PORT`
/// dial is pure Rust I/O and takes the unchanged direct-await path (zero
/// behaviour change). `pump` is [`DreamNode::dials_via_epmd_module`], evaluated
/// by the caller BEFORE the dial future borrows the node.
async fn maybe_pump_dial<F: std::future::Future>(
    pump: bool,
    scheduler: &mut Scheduler,
    fut: F,
) -> F::Output {
    if pump {
        pump_scheduler_until(scheduler, fut).await
    } else {
        fut.await
    }
}

/// Serve-loop variant of [`maybe_pump_dial`] that cannot swallow a tracked
/// startup runner's exit or a VM-wide halt while executing BEAM EPMD callbacks.
async fn maybe_pump_dial_tracked<F: std::future::Future>(
    pump: bool,
    scheduler: &mut Scheduler,
    shim_runner: &mut Option<dreamvm_term::Pid>,
    fut: F,
) -> Result<F::Output, u8> {
    if pump {
        pump_scheduler_until_tracked(scheduler, shim_runner, fut).await
    } else {
        Ok(fut.await)
    }
}

async fn wait_sync_nodes(
    node: &mut DreamNode,
    scheduler: &mut Scheduler,
    sync: &SyncNodesConfig,
) -> Result<(), DaemonError> {
    use std::time::{Duration, Instant};

    // Nothing to do when both lists are empty (the common case).
    if sync.mandatory.is_empty() && sync.optional.is_empty() {
        return Ok(());
    }

    let mandatory = sync
        .mandatory
        .iter()
        .map(|name| {
            NodeName::parse(name)
                .map_err(|e| DaemonError::usage(format!("invalid mandatory node {name:?}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let optional = sync
        .optional
        .iter()
        .map(|name| {
            NodeName::parse(name)
                .map_err(|e| DaemonError::usage(format!("invalid optional node {name:?}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let timeout = sync.timeout_ms.map(Duration::from_millis);

    // Log the wait so operators know why the node is not entering the
    // serve loop immediately.
    tracing::info!(
        mandatory = ?sync.mandatory,
        optional = ?sync.optional,
        timeout_ms = ?sync.timeout_ms,
        "sync_nodes: waiting for cluster peers before entering serve loop \
         (OTP kernel_config:wait_nodes/2 equivalent)"
    );
    if !sync.mandatory.is_empty() {
        daemon_note!(
            "dreamvm daemon: sync_nodes: waiting for mandatory peers {:?} (timeout: {}ms)",
            sync.mandatory,
            sync.timeout_ms
                .map(|ms| ms.to_string())
                .unwrap_or_else(|| "infinity".to_owned()),
        );
    }
    if !sync.optional.is_empty() {
        daemon_note!(
            "dreamvm daemon: sync_nodes: attempting optional peers {:?} (best-effort)",
            sync.optional,
        );
    }

    // Attempt to connect to all nodes (mandatory + optional) up-front.
    // OTP's `wait_nodes` calls `net_adm:ping` for each; failures are expected
    // at this point (the peer may not be up yet). We ignore errors here and
    // rely on the poll loop to observe when connections succeed.
    for peer in mandatory.iter().chain(optional.iter()) {
        // A custom-`epmd_module` node resolves the peer's port through BEAM
        // callbacks; pump the scheduler around the dial so those applies resolve
        // (the barrier runs before the serve loop, so nothing else drives them).
        let pump = node.dials_via_epmd_module();
        if let Err(e) = maybe_pump_dial(pump, scheduler, node.connect(peer)).await {
            tracing::debug!(peer = %peer, err = %e, "sync_nodes: initial connect attempt failed (will retry)");
        }
    }

    let poll_interval = Duration::from_millis(250);
    let deadline = timeout.map(|t| Instant::now() + t);

    // Bounded inbound-accept budget per poll iteration. The barrier runs BEFORE
    // `run_until_signal` starts driving the node, so nothing else is running the
    // acceptor: when two daemons each list the other as a mandatory peer, both
    // sit in this loop dialing outbound. Without draining inbound handshakes
    // here, neither node's responder side ever runs and both time out
    // (mandatory_nodes_down) even though the peer is up and reachable. Accepting
    // inbound peers each iteration lets the mutual dist handshake complete.
    //
    // OTP analogue: `net_kernel`'s acceptor (`inet_tcp_dist:accept/1`) is already
    // alive when `kernel_config:sync_nodes/0` runs, so inbound connects complete
    // throughout the barrier wait. DREAM brings the acceptor up lazily in the
    // serve loop, so the barrier must pump it explicitly.
    let accept_idle = Duration::from_millis(50);

    loop {
        // Drain any inbound dist handshakes that arrived (the peer dialing us).
        // Bounded by `accept_idle` so the loop stays responsive; errors are
        // best-effort (a half-open dial is retried by the peer).
        if node.is_listening()
            && let Err(e) = node.accept_loop(None, Some(accept_idle)).await
        {
            tracing::debug!(err = %e, "sync_nodes: inbound accept attempt failed (will retry)");
        }

        // Check which mandatory nodes are now in the pool.
        let connected = node.nodes_connected();
        let missing_mandatory: Vec<&NodeName> = mandatory
            .iter()
            .filter(|m| !connected.contains(m))
            .collect();

        if missing_mandatory.is_empty() {
            // All mandatory nodes are visible -- report optionals and return.
            let missing_optional: Vec<&NodeName> =
                optional.iter().filter(|o| !connected.contains(o)).collect();
            if !missing_optional.is_empty() {
                tracing::info!(
                    missing = ?missing_optional,
                    "sync_nodes: optional peers not connected (continuing anyway)"
                );
                daemon_note!(
                    "dreamvm daemon: sync_nodes: optional peers not connected (continuing): \
                     {missing_optional:?}"
                );
            }
            tracing::info!("sync_nodes: mandatory nodes satisfied; entering serve loop");
            daemon_note!(
                "dreamvm daemon: sync_nodes: mandatory peers connected; entering serve loop"
            );
            return Ok(());
        }

        // Check for timeout expiry.
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            // Timeout with mandatory nodes still missing: sync_error.
            // OTP: `{error, {mandatory_nodes_down, Mandatory}}` propagates
            // to kernel_config:init/1 which stops the kernel application.
            eprintln!(
                "dreamvm daemon: sync_nodes: timeout waiting for mandatory peers \
                 {missing_mandatory:?} -- aborting boot (sync_error)"
            );
            tracing::error!(
                missing = ?missing_mandatory,
                "sync_nodes: timeout -- mandatory nodes unreachable; boot aborted \
                 (OTP: {{error, {{mandatory_nodes_down, Nodes}}}})"
            );
            return Err(DaemonError::load(format!(
                "sync_nodes timeout: mandatory peers {:?} did not connect within {}ms",
                missing_mandatory,
                sync.timeout_ms.unwrap_or(0),
            )));
        }

        // Retry connect for still-missing nodes (OTP's ping loop retries once
        // per nodeup event; we poll on a fixed interval instead).
        for peer in &missing_mandatory {
            if let Err(e) = node.connect(peer).await {
                tracing::debug!(peer = %peer, err = %e, "sync_nodes: retry connect (peer not yet reachable)");
            }
        }

        tokio::time::sleep(poll_interval).await;
    }
}

/// Drive a non-distributed scheduler-only loop until shutdown.
///
/// Returns the OS exit code: 0 for clean SIGTERM/SIGINT shutdown or
/// `init:stop(0)`, N for `init:stop(N)`, 1 for `init:reboot/0` or
/// `NodeTerminated` (application crash).
///
/// Used by the dist-less single-daemon configuration: the Phase 6.3
/// substrate-gap bisection harness uses this to rule out dist as a
/// confounder.
///
/// `run_node_on_scheduler_thread` gives the node a dedicated non-Tokio thread
/// before its scheduler is constructed. This function keeps driving the primary
/// scheduler inline on that same thread while a Tokio worker task coordinates
/// signals and the shutdown deadline. Tokio's I/O workers therefore remain free,
/// and a fiber first-polled by a synchronous boot action never crosses threads.
fn forced_scheduler_stop_requested(
    stop: &std::sync::atomic::AtomicBool,
    scheduler: &Scheduler,
) -> bool {
    let requested = stop.load(std::sync::atomic::Ordering::Acquire);
    if requested {
        // A forced stop is itself a VM-wide shutdown decision. Seal through
        // the same authority as orderly teardown before a stop-first loop exit
        // can bypass the begin-teardown branch.
        scheduler.begin_vm_shutdown();
    }
    requested
}

async fn drive_scheduler_until_signal(
    scheduler: Scheduler,
    scheduler_counts: SchedulerCounts,
    shutdown_time_ms: Option<u64>,
    shim_siblings: ShimSiblings,
    boot_on_demand_dist: Option<OnDemandDist>,
    shutdown_signals: ShutdownSignals,
) -> u8 {
    use dreamvm_sched::{RunResult, SchedulerSet};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    // K-A: the `-eval`/`-run`/`-s` shim may have ALREADY built + spawned the N-1
    // sibling threads and wired this primary before the synchronous shim. Keep
    // those exact threads alive into the serve loop. Rebuilding the set here
    // would replace the routing topology already owned by running siblings.
    let n = scheduler_counts.total;
    let reused_siblings = shim_siblings.is_active();
    let dynamic_dist_workers = shim_siblings.dynamic_dist().cloned();

    // Multi-scheduler R6: build the N-scheduler set over the booted primary's
    // shared Arc<Environment>. At N=1 (the default) the set holds just the
    // primary, installs no cross-scheduler outbox, and leaves the runtime count
    // at 1 -- the drive loop below is byte-identical to the pre-R6 single thread.
    // At N>1 the set wires the cross-scheduler routing registry and sets the
    // runtime count to N, and we spawn one OS thread per scheduler: the primary
    // (index 0, holding the AC + boot fixtures) drives the authoritative
    // shutdown/halt handshake below; the siblings run a minimal run_one loop and
    // wind down via the shared halt cell (R5) + the stop flag.
    let (mut scheduler, siblings): (Scheduler, Vec<Scheduler>) = if reused_siblings {
        // The shim already built, wired, and spawned the siblings. Their handles
        // remain in `shim_siblings`, so no fresh siblings are returned here.
        (scheduler, Vec::new())
    } else {
        let mut set_schedulers =
            SchedulerSet::build_with_online(scheduler, n, scheduler_counts.online)
                .into_schedulers();
        let primary = set_schedulers.remove(0); // primary = index 0
        (primary, set_schedulers) // siblings = the remaining N-1 (empty at N=1)
    };

    // Publish the scheduler's authoritative-read query sender so the SIGINT
    // break handler can round-trip the state-dump info keys (`p`/`i`/`l`/`d`/
    // `D`/`k`) to the scheduler thread (it cannot read the live tables
    // directly under ADR 0014). Set before the serve loop starts so a Ctrl+C
    // racing the handoff still finds a live sender. See `handle_break_signal`.
    set_break_query_sender(scheduler.substrate_query_sender());

    // -1 means "no halt requested yet"; i32 because HaltRequested carries i32.
    let halt_code = Arc::new(AtomicI32::new(i32::MIN));
    let halt_code_drive = Arc::clone(&halt_code);

    // Phase control:
    //   `begin_teardown` -- set by the async side after SIGTERM/SIGINT is received;
    //                       the scheduler loop calls `begin_shutdown_drain()` once
    //                       then keeps running to drain application teardown trees.
    //   `drive_done`     -- set by the scheduler loop when it exits for ANY reason
    //                       (clean drain, halt, node-terminated). The async side
    //                       polls this to detect completion.
    //   `stop_drive`     -- set after the teardown deadline expires; the drive
    //                       thread exits unconditionally on the next iteration.
    let begin_teardown = Arc::new(AtomicBool::new(false));
    let begin_teardown_drive = Arc::clone(&begin_teardown);
    let drive_done = Arc::new(AtomicBool::new(false));
    let drive_done_signal = Arc::clone(&drive_done);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_drive = Arc::clone(&stop);
    let handle = tokio::runtime::Handle::current();

    // The scheduler loop may override the deadline via the `kernel` env's
    // `shutdown_timeout` key (read inside `apply_kernel_shutdown_hooks`).
    // It communicates the effective deadline back to the async waiter via
    // this atomic: `u64::MAX` means "no override yet / use CLI value".
    //
    // OTP: `application_controller:terminate/2` reads
    // `application:get_env(kernel, shutdown_timeout)` and uses it as the
    // per-app drain timeout (`application_controller.erl:1271`).  DREAM
    // applies it here to the overall drain deadline when no `-shutdown_time`
    // CLI value was provided, giving operators equivalent control via the
    // kernel env.
    let effective_timeout_ms = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let effective_timeout_ms_drive = Arc::clone(&effective_timeout_ms);

    // `run_node_on_scheduler_thread` gives this loop a 32 MiB stack. Debug-build
    // interpreter recursion through apply_fun (Phoenix.Logger /
    // Inspect.Algebra) can exhaust a default thread stack.
    let net_kernel_start_queue = scheduler.net_kernel_start_queue();
    let net_kernel_stop_queue = scheduler.net_kernel_stop_queue();
    #[cfg(feature = "test-observability")]
    let code_service_observation = scheduler.code_service_observation();
    let drive_scheduler = move || {
        let _guard = handle.enter();
        // #158: this thread drives the primary scheduler (scheduler 1). Pin
        // it to its assigned logical CPU when a bind type (`+stbt` / `+sbt`)
        // is set; no-op when unbound.
        dreamvm_sched::affinity::bind_current_scheduler_thread(1);

        // Track whether we have already delivered teardown signals so we
        // call `begin_shutdown_drain` exactly once.
        let mut teardown_started = false;
        let mut dynamic_dist_cadence = DynamicDistPrimaryCadence::new();

        // On-demand distribution. `None` until a BEAM `net_kernel:start`
        // brings it up; `Some` thereafter for the process lifetime. While
        // `None` the activation drain below is an empty-Vec no-op, so the
        // reduction batch stays byte-identical for code that never starts
        // distribution. Seeded from `boot_on_demand_dist` when a synchronous
        // boot-eval `net_kernel:start` already brought distribution up before
        // this loop took over -- the hand-off that keeps a non-halting
        // `-noshell` node distributed (matching OTP).
        let mut on_demand: Option<OnDemandDist> = boot_on_demand_dist;

        let finish =
            |code: Option<i32>, on_demand: &mut Option<OnDemandDist>, scheduler: &mut Scheduler| {
                if let Some(distribution) = on_demand.take() {
                    finish_on_demand_dist(distribution, scheduler, &handle);
                }
                if let Some(c) = code {
                    halt_code_drive.store(c, Ordering::Relaxed);
                }
                drive_done_signal.store(true, Ordering::Release);
            };

        'drive: loop {
            if forced_scheduler_stop_requested(&stop_drive, &scheduler) {
                finish(None, &mut on_demand, &mut scheduler);
                break 'drive;
            }
            // Teardown phase: apply kernel env hooks once, then deliver
            // shutdown signals to app masters.  Hooks run before
            // `begin_shutdown_drain` so `shutdown_func` fires first (OTP
            // `application_controller:terminate/2` order) and the
            // effective deadline is published before the outer async
            // waiter reads it.
            if begin_teardown_drive.load(Ordering::Relaxed) && !teardown_started {
                // The async owner has accepted a signal for the whole VM.
                // Seal VM-wide publication before any scheduler-local drain;
                // sibling wind-down remains local cleanup under this decision.
                scheduler.begin_vm_shutdown();
                if let Some(distribution) = on_demand.as_mut() {
                    handle.block_on(distribution.begin_shutdown());
                }
                let mut effective_ms = shutdown_time_ms;
                scheduler.apply_kernel_shutdown_hooks(&mut effective_ms);
                // Publish the (possibly overridden) deadline so the async
                // waiter can enforce it.  Use `u64::MAX - 1` to distinguish
                // "infinity explicitly confirmed" from "not yet written".
                let published = effective_ms.unwrap_or(u64::MAX - 1);
                effective_timeout_ms_drive.store(published, Ordering::Release);
                scheduler.begin_shutdown_drain();
                teardown_started = true;
            }
            // Drain pending `net_kernel:start` requests (usually empty --
            // one Mutex lock + mem::take of an empty Vec) and, once active,
            // drive one distribution serving step. None-guarded by
            // construction: code that never calls `net_kernel:start` leaves
            // the drain empty and `on_demand` None, so this whole block is
            // inert and the reduction batch below is byte-identical. This
            // adds an inert branch to the NON-daemon drive loop; it does NOT
            // touch the daemon serve loop (`run_until_signal`).
            drain_on_demand_stop_requests(
                &mut scheduler,
                &mut on_demand,
                &handle,
                &net_kernel_stop_queue,
            );
            for req in dreamvm_bif_erlang::drain_net_kernel_start_requests(&net_kernel_start_queue)
            {
                if on_demand.is_some() {
                    // Already distributed: the intercept's whereis guard
                    // normally returns already_started synchronously; this is
                    // a belt-and-braces race guard so the caller never hangs.
                    let _ = req.reply.send(Err("already_started".to_owned()));
                    continue;
                }
                match handle.block_on(bring_up_on_demand_dist(
                    &mut scheduler,
                    &req,
                    dynamic_dist_workers.as_ref(),
                    &handle,
                )) {
                    Ok((dist, pid)) => {
                        on_demand = Some(dist);
                        let _ = req.reply.send(Ok(pid));
                    }
                    Err(e) => {
                        let _ = req.reply.send(Err(e));
                    }
                }
            }
            if let Some(dist) = on_demand.as_mut() {
                // Listener and peer-pool service follow the ordinary outer
                // drive-loop cadence. In particular, an idle primary breaks
                // the slot batch below and services network ownership again
                // on the next outer pass instead of waiting for 64 slots.
                handle.block_on(service_inbound_listener(&mut dist.runtime));
                handle.block_on(drive_on_demand_dist_owner_step(dist, &mut scheduler));
                handle.block_on(service_inbound_listener(&mut dist.runtime));
            }
            for _ in 0..1024 {
                if forced_scheduler_stop_requested(&stop_drive, &scheduler) {
                    finish(None, &mut on_demand, &mut scheduler);
                    break 'drive;
                }
                if dynamic_dist_cadence.check_due()
                    && let Some(dist) = on_demand.as_mut()
                {
                    // The worker FIFO drains at most 64 batches here, and the
                    // run_one below always gives the primary a scheduler slot
                    // before another worker drain.
                    handle.block_on(drain_on_demand_dist_workers(dist, &mut scheduler));
                }
                let result = scheduler.run_one();
                dynamic_dist_cadence.complete_primary_slot();
                match result {
                    RunResult::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait);
                        break;
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    RunResult::ResidentActionWait(_) => {
                        scheduler.park_for_io_public(10);
                        break;
                    }
                    RunResult::Drained => {
                        // Primary-local runnable work is empty. Teardown is
                        // complete only after the shared live-set watch proves
                        // that sibling-owned application masters also exited.
                        if teardown_started && cli_graceful_shutdown_complete(&mut scheduler) {
                            finish(None, &mut on_demand, &mut scheduler);
                            break 'drive;
                        }
                        // Idle with live work parked (e.g. a process blocked
                        // in `receive` awaiting a socket packet): PARK instead
                        // of busy-respinning the outer loop. Without this the
                        // primary drive thread pegs its core at 100% spinning
                        // `run_one`, starving the tokio reader tasks that read
                        // bytes off sockets and push them into the
                        // socket-delivery channel -- so under load the kex
                        // packet never lands in the channel and the ssh
                        // handshake stalls until the connect timeout.
                        //
                        // Park for I/O with a 10 ms cap, mirroring the sibling
                        // drive loop's `park_for_io_public(10)` on Drained. The
                        // park now selects on `socket_delivery_notify` (the arm
                        // wired into `do_park_for_io`), so a reader pushing a
                        // delivery wakes it promptly and the next `run_one`
                        // drains it. The 10 ms cap bounds re-checking
                        // `stop`/`begin_teardown` (so SIGTERM teardown stays
                        // responsive even when a long receive-timer is pending)
                        // and bounds receive-timer firing: `run_one` calls
                        // `expire_timers` at slot entry, so a `receive ... after
                        // T` fires within 10 ms of T -- the same precision the
                        // sibling loop already accepts. We deliberately do NOT
                        // use the unbounded timer-park here: a fully-idle node
                        // with a multi-second timer must still observe an
                        // external `stop` within the cap, which an unbounded
                        // timer-park (deaf to the stop flag) would not.
                        scheduler.park_for_io_public(10);
                        break;
                    }
                    RunResult::NodeTerminated(reason) => {
                        // Operational notice: an app crash triggered node
                        // termination.  Route through daemon_enote! so
                        // shell mode stays quiet by default (recoverable
                        // via DREAM_LOG=info); daemon operators see it on
                        // stderr as before.  OTP's erl prints nothing for
                        // this event on the interactive tty.
                        daemon_enote!("dreamvm daemon: node terminated: {reason:?}");
                        finish(Some(1), &mut on_demand, &mut scheduler);
                        break 'drive;
                    }
                    RunResult::HaltRequested(code) => {
                        let os_code = halt_code_for_exit(code);
                        // Shell mode: `q().` halts on every clean exit;
                        // OTP's erl prints nothing here.
                        daemon_enote!(
                            "dreamvm daemon: halt requested (init exit code={code}, os={os_code})"
                        );
                        finish(Some(os_code as i32), &mut on_demand, &mut scheduler);
                        break 'drive;
                    }
                    _ => {}
                }
            }
        }
        stopped_runtime_observation(&scheduler)
    };

    // Multi-scheduler R6: spawn one OS thread per SIBLING scheduler (none at
    // N=1). Each runs a minimal run_one loop, entered into the same tokio
    // runtime, with a BEAM_INTERP_STACK_SIZE stack -- the generalisation of the
    // single primary thread above. A sibling drains its cross-scheduler inbox
    // every slot (inside run_one), so cross-thread sends/signals to processes it
    // owns are delivered; it parks on `park_for_io` (which now also wakes on the
    // cross-scheduler inbox notify) when idle. Shutdown: a sibling exits when
    // `stop` is set OR the shared halt cell (R5) is published (its run_one poll
    // arms a local HaltDrain and surfaces HaltRequested). The primary thread
    // remains the authoritative shutdown/halt coordinator (it holds the AC);
    // siblings are detached like the primary (a wedged sibling must not hang
    // shutdown -- process exit reaps them).
    // Capture each sibling's inbox notify before its `Scheduler` moves into its
    // thread. On shutdown we poke these so a sibling parked in `park_for_io`'s
    // `block_on(tokio::time::sleep)` wakes immediately, re-checks `stop`, and
    // returns -- BEFORE the tokio runtime is dropped at the end of this stack.
    // Without the poke a sibling can still be inside that `block_on` when the
    // runtime's time driver shuts down, which makes the `sleep` poll panic with
    // "A Tokio 1.x context was found, but it is being shutdown" (one panic per
    // sibling, N-1 at `+S N`). The panics are teardown-only (the daemon is
    // already exiting) but write a crashdump each, so we wake-then-join cleanly.
    let sibling_inbox_notifies: Vec<Arc<tokio::sync::Notify>> = siblings
        .iter()
        .map(|s| s.scheduler_inbox_notify())
        .collect();
    let sibling_handles: Vec<std::thread::JoinHandle<StoppedRuntimeObservation>> = siblings
        .into_iter()
        .enumerate()
        .map(|(i, mut sib)| {
            let stop_sib = Arc::clone(&stop);
            let handle = tokio::runtime::Handle::current();
            std::thread::Builder::new()
                .name(format!("dreamvm-scheduler-{}", i + 2))
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn(move || {
                    let _guard = handle.enter();
                    // #158: pin this scheduler thread to its assigned logical CPU
                    // when a bind type (`+stbt` / `+sbt`) is set. Sibling `i` is
                    // scheduler `i + 2` (the primary is 1). No-op when unbound.
                    dreamvm_sched::affinity::bind_current_scheduler_thread(i + 2);
                    loop {
                        if forced_scheduler_stop_requested(&stop_sib, &sib) {
                            break;
                        }
                        // Pinned residency requires one complete local slot on
                        // every physical worker. `schedulers_online` remains
                        // reporting state until complete owner transfer exists.
                        match sib.run_one() {
                            RunResult::ProcessCapacityWait(wait) => {
                                sib.park_for_process_capacity(wait);
                            }
                            #[cfg(feature = "term-heap-kernel-migration")]
                            RunResult::ResidentActionWait(_) => {
                                sib.park_for_io_public(10);
                            }
                            // Drained: no runnable work. Park briefly waiting for
                            // a cross-scheduler signal or a stop. The bounded park
                            // is the wakeup backstop (a missed poke costs one
                            // interval, never a hang).
                            RunResult::Drained => {
                                if forced_scheduler_stop_requested(&stop_sib, &sib) {
                                    break;
                                }
                                sib.park_for_io_public(10);
                            }
                            // A sibling that observes the shared halt winds down.
                            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {
                                break;
                            }
                            _ => {}
                        }
                    }
                    stopped_runtime_observation(&sib)
                })
                .expect("spawn sibling scheduler drive thread")
        })
        .collect();

    let stop_shutdown = Arc::clone(&stop);
    let shutdown_task = tokio::spawn(async move {
        let mut shutdown_signals = shutdown_signals;

        // Wake on either a shutdown signal OR the scheduler loop finishing on
        // its own. The second arm covers `RunResult::HaltRequested` (the
        // shell's `q().` -> `init:stop/0` path) and `NodeTerminated`: without
        // it, a halt left the process alive until an external SIGTERM arrived
        // -- the REPL printed "halt requested" and hung. OTP correspondence:
        // `init:stop/0` terminates the emulator without any external signal.
        let shutdown_signal = tokio::select! {
            _ = shutdown_signals.recv() => true,
            _ = async {
                loop {
                    if drive_done.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
                }
            } => false,
        };
        if shutdown_signal {
            arm_forced_shutdown_signal(shutdown_signals);
        }

        // Drain pre-step: emit STOPPING=1 on $NOTIFY_SOCKET so systemd records the
        // pre-stop state before the -shutdown_time grace period begins.  No-op when
        // NOTIFY_SOCKET is unset (not under systemd).
        sd_notify_stopping();

        // Signal the scheduler loop to begin the teardown drain phase.
        begin_teardown.store(true, Ordering::Relaxed);

        // Wait for the scheduler loop to complete the teardown drain, bounded by
        // the effective deadline (CLI `-shutdown_time` or kernel env
        // `shutdown_timeout`, whichever the drive thread publishes first).
        //
        // OTP reference: `init.erl:shutdown_timer/1` reads the `-shutdown_time`
        // flag (defaulting to `infinity` when absent) and delivers `{Timer, timeout}`
        // to force-kill apps that did not respond to the shutdown signal in time.
        // When unset we wait indefinitely (matching the OTP `infinity` default).

        // Poll briefly for the scheduler loop to publish its effective deadline (set
        // inside `apply_kernel_shutdown_hooks`).  In practice this is
        // near-instantaneous; the poll is a backstop for the tiny window where
        // the async side wakes before the scheduler loop has written it.
        //
        // Use `tokio::time::sleep(...).await` rather than `std::thread::sleep` so
        // we yield cooperatively back to the tokio runtime instead of blocking the
        // worker thread for the whole sleep interval.
        let effective_deadline_ms: Option<u64> = {
            let mut published = u64::MAX;
            for _ in 0..100 {
                published = effective_timeout_ms.load(Ordering::Acquire);
                if published != u64::MAX {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            // `u64::MAX` = not yet written (the loop has not hit teardown yet,
            // unlikely given signal ordering, so fall back to CLI value).
            // `u64::MAX - 1` = "infinity" (no deadline from either source).
            match published {
                u64::MAX => shutdown_time_ms,
                x if x == u64::MAX - 1 => None,
                x => Some(x),
            }
        };
        let timeout_ms = effective_deadline_ms.unwrap_or(0);
        if timeout_ms > 0 {
            let deadline = tokio::time::Duration::from_millis(timeout_ms);
            let timed_out = tokio::time::timeout(deadline, async {
                // Poll for the scheduler loop to finish. The coordinator runs on
                // a Tokio worker while that loop owns the node thread.
                loop {
                    if drive_done.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
                }
            })
            .await;

            if timed_out.is_err() {
                // Deadline expired before the drain completed -- force-stop the
                // scheduler loop and proceed to hard exit, matching OTP's
                // `{init, shutdown_timeout}` behaviour (`init.erl:1049`).
                tracing::warn!(
                    shutdown_time_ms = timeout_ms,
                    "shutdown_time deadline expired; forcing hard exit \
                 (applications did not stop within {}ms)",
                    timeout_ms
                );
                stop_shutdown.store(true, Ordering::Relaxed);

                // A responsive scheduler observes `stop` on its next slot and
                // unwinds on this same thread. A BIF wedged inside one slot cannot
                // do that. The old split-thread lifecycle detached that scheduler
                // and let return-from-main reap it; now the scheduler thread owns
                // the whole node lifecycle, so preserve the hard-deadline contract
                // explicitly after a short unwind allowance.
                for _ in 0..100 {
                    if drive_done.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
                if !drive_done.load(Ordering::Acquire) {
                    daemon_enote!(
                        "dreamvm daemon: scheduler did not stop after shutdown deadline; forcing exit"
                    );
                    dreamvm_bif_erlang::prim_tty::force_restore_tty();
                    dreamvm_resources::process_exit::exit(EXIT_SUCCESS as i32);
                }
            }
        } else {
            // No deadline: wait for the scheduler loop to finish the teardown drain.
            // This matches OTP's `infinity` default for `-shutdown_time`.
            loop {
                if drive_done.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
            }
        }
    });

    // The scheduler was constructed and booted on this thread. Keep it here for
    // the serve phase while the task above handles signals and deadlines on a
    // Tokio worker. When the loop returns, every fiber is dropped on the same
    // thread that first polled it.
    #[cfg(feature = "test-observability")]
    let primary_observation = tokio::task::block_in_place(drive_scheduler);
    #[cfg(not(feature = "test-observability"))]
    tokio::task::block_in_place(drive_scheduler);
    shutdown_task
        .await
        .expect("scheduler shutdown coordinator task must not panic");

    #[cfg(feature = "test-observability")]
    let mut runtime_observations = vec![primary_observation];

    // Wind the sibling drive threads down (R6, none at N=1) BEFORE the tokio
    // runtime is dropped at the end of this stack. Set `stop`, then poke every
    // sibling's inbox notify so any sibling parked in
    // `park_for_io`'s `block_on(tokio::time::sleep)` wakes immediately and
    // returns instead of being caught inside that `block_on` when the runtime's
    // time driver shuts down (the teardown panic). Then join with a short bound:
    // a sibling that wakes returns within a slot; a genuinely wedged sibling (in
    // a runaway BIF) must not hang shutdown, so after the bound we stop waiting
    // and let process exit reap it -- the original detach posture, now only for
    // the wedged case rather than the common one.
    stop.store(true, Ordering::Relaxed);
    for n in &sibling_inbox_notifies {
        n.notify_one();
    }
    let join_deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    for h in sibling_handles {
        // Poll for the sibling to finish within the bound (cheap `is_finished`
        // checks; a woken sibling returns within a slot). A genuinely wedged
        // sibling (runaway BIF) must NOT hang shutdown, so once the deadline
        // passes we detach by dropping the handle (process exit reaps it) rather
        // than calling the blocking `join()`.
        while !h.is_finished() && std::time::Instant::now() < join_deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if h.is_finished() {
            #[cfg(feature = "test-observability")]
            if let Ok(observation) = h.join() {
                runtime_observations.push(observation);
            }
            #[cfg(not(feature = "test-observability"))]
            let _ = h.join();
        }
        // else: drop(h) detaches -- left for process-exit reaping.
    }

    // K-A: wind down the shim-spawned siblings (the REUSE path). These ran the
    // `-eval`/`-run`/`-s` compute children and kept running into the serve loop;
    // tear them down with the same wake-then-bounded-join discipline (and BEFORE
    // the tokio runtime is dropped). Inert (empty handles) on the BUILD / N=1 / dist
    // paths -- there `shim_siblings` was already wound down or never populated.
    #[cfg(feature = "test-observability")]
    shim_siblings.shutdown(&mut runtime_observations);
    #[cfg(not(feature = "test-observability"))]
    shim_siblings.shutdown();

    #[cfg(feature = "test-observability")]
    {
        if let Some(code_service) =
            crate::runtime_observation::take_complete_stopped_code_service_observation(
                n,
                &runtime_observations,
                code_service_observation,
            )
        {
            crate::runtime_observation::write_if_requested(n, &runtime_observations, code_service);
        }
    }

    // Return the exit code recorded by the scheduler loop, or 0 for clean signal.
    let stored = halt_code.load(Ordering::Relaxed);
    if stored == i32::MIN {
        EXIT_SUCCESS // clean SIGTERM/SIGINT
    } else {
        stored as u8
    }
}

/// Map an `init:stop/reboot` code to an OS exit code.
///
/// - `>= 0`: use directly as the OS exit code (capped to u8 range by Rust's
///   `ExitCode::from(u8)` in the caller).
/// - `-1` (reboot sentinel): exit with code 1 so heart / systemd restarts
///   the node.
fn halt_code_for_exit(code: i32) -> u8 {
    if code < 0 {
        1 // reboot sentinel -> exit 1 (restart signal for heart/systemd)
    } else {
        code as u8
    }
}

/// Whether every application process covered by graceful shutdown has exited.
///
/// A primary-local `Drained` result is insufficient at N>1 because a fixed
/// sibling owner can still hold an application master. The scheduler's watch
/// reads the VM-wide live set against the controller's exact master snapshot.
fn cli_graceful_shutdown_complete(scheduler: &mut Scheduler) -> bool {
    !scheduler.graceful_shutdown_pending()
}

/// Deliver shutdown signals to every running application master, then drive
/// the scheduler until the drain completes or the `-shutdown_time` deadline
/// expires.
///
/// Called from both the distributed and non-distributed shutdown paths after
/// a clean SIGTERM/SIGINT is received.  For the non-distributed path the
/// scheduler is owned by the drive thread, so only `run_until_signal` (the
/// distributed path) calls this directly; the non-distributed path uses the
/// `begin_teardown` / `stop_drive` atomic handshake instead.
///
/// # OTP correspondence
///
/// `init.erl:shutdown_pids/4` sets a deadline from the `-shutdown_time` flag
/// (default: `infinity`) via `shutdown_timer/1`, then calls `shutdown/4`
/// which walks each kernel process and drives `shutdown_loop` waiting for
/// `{'EXIT', Pid, _}`.  When `{Timer, timeout}` fires instead, `throw(timeout)`
/// propagates and `kill_all_pids` force-kills every surviving process.
/// (`init.erl:981-987`, `1043-1050`).
fn drain_on_signal_shutdown(scheduler: &mut Scheduler, mut shutdown_time_ms: Option<u64>) {
    use dreamvm_sched::RunResult;
    use std::time::{Duration, Instant};

    // This function is entered only after the runtime owner accepts a clean
    // signal for the whole VM. Seal publication before applying hooks or
    // delivering scheduler-local teardown work.
    scheduler.begin_vm_shutdown();

    // Apply kernel env hooks: run shutdown_func (if configured) and update the
    // deadline from shutdown_timeout (if set and no CLI value was provided).
    //
    // OTP reference: `application_controller:terminate/2` (lines 1264-1280,
    // `lib/kernel/src/application_controller.erl`) reads
    // `application:get_env(kernel, shutdown_func)` and calls `catch M:F(Reason)`,
    // then reads `application:get_env(kernel, shutdown_timeout)` and uses it
    // as the per-app drain timeout.
    scheduler.apply_kernel_shutdown_hooks(&mut shutdown_time_ms);

    // Enqueue shutdown signals to all running application masters.  This is a
    // no-op when no applications are running (e.g. non-distributed mode with
    // no `--start` flag); the drain loop below returns when primary-local work
    // is drained and the shared application-master watch is empty.
    scheduler.begin_shutdown_drain();

    if scheduler.is_resident_store_empty() && cli_graceful_shutdown_complete(scheduler) {
        return; // nothing to drain
    }

    let deadline: Option<Instant> = shutdown_time_ms
        .filter(|&ms| ms > 0)
        .map(|ms| Instant::now() + Duration::from_millis(ms));

    loop {
        // Check deadline before each batch.
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            tracing::warn!(
                shutdown_time_ms = shutdown_time_ms.unwrap_or(0),
                "shutdown_time deadline expired; forcing hard exit \
                 (applications did not stop within {}ms)",
                shutdown_time_ms.unwrap_or(0)
            );
            return;
        }

        let mut batch_drained = false;
        for _ in 0..1024 {
            match scheduler.run_one() {
                RunResult::ProcessCapacityWait(wait) => {
                    scheduler.park_for_process_capacity(wait);
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::ResidentActionWait(_) => {
                    scheduler.park_for_io_public(10);
                    break;
                }
                RunResult::Drained => {
                    // Primary-local work is empty. A sibling application
                    // master may still be waiting on its own timer or ingress,
                    // so only the shared live-set watch can finish teardown.
                    batch_drained = cli_graceful_shutdown_complete(scheduler);
                    break;
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => return,
                _ => {}
            }
        }
        if batch_drained {
            return;
        }
        scheduler.park_for_io_public(1);
    }
}

/// Drive the unified single-scheduler node loop until a shutdown signal fires.
///
/// This is the event-driven node loop, not a polled tick: it interleaves BEAM
/// reductions (`scheduler.run_one`) with tokio dist accept/poll and the async-IO
/// completion path (socket readers + blocking-BIF trap driver tasks), without
/// busy-spinning when everything is idle.
///
/// Each iteration:
///  1. Drives the scheduler for a bounded batch of slots so BEAM processes make
///     progress (run reductions while runnable). `run_one` drains completed
///     blocking-BIF traps (K1), socket deliveries (A7), and fires timers (A4)
///     at the top of every slot, so async-IO completions are picked up here.
///  2. Drives the [`DistributionRuntime`]'s listener task. A handshake,
///     including TLS, runs to completion outside the scheduler budget and then
///     folds back into the single-threaded peer pool.
///  3. Polls every peer once, routing incoming dist traffic into ProcessState
///     and the resident Store. **This is also where the dist net-tick fires** (erly's
///     `poll_events` services ticks + the dead-peer deadline every call), so it
///     runs every iteration regardless of inbound traffic -- see the idle-wait
///     note below.
///  4. On a coarse timer, re-dials any
///     configured seed not currently in the pool, so a dropped mesh link heals
///     (the distributed-Elixir reconnect pattern). The boot dial happens once
///     before the loop.
///  5. Chooses how long to wait before the next iteration: when BEAM work
///     remains runnable (the batch did not drain) OR a blocking-BIF trap is
///     in flight, it yields briefly so trap/socket completions and reductions
///     interleave at low latency; when the node is genuinely idle (all
///     processes parked, no traps pending) it waits a full dist-poll tick.
///
/// # Net-tick on a fully-idle node (steady-state invariant)
///
/// Under Phoenix the steady state is FULLY IDLE: every BEAM process parked on
/// `accept`/`recv`, zero inbound traffic. The dist net-tick (~60s heartbeat that
/// stops peers declaring nodedown) is driven by `poll_all`. The idle wait below
/// is 50ms -- far under `net_ticktime / tick_intensity` (~15s) -- and the loop
/// ALWAYS wakes from it to run `poll_all` (the `sleep(wait)` arm fires on the
/// timer; it is never gated on socket readiness). So three idle nodes keep
/// ticking and stay connected. Do not make `poll_all`/the tick event-driven on
/// inbound readiness, or idle nodes would spuriously nodedown each other.
///
/// The first SIGTERM/SIGINT leaves the loop for an orderly drain. Before that
/// drain begins, [`arm_forced_shutdown_signal`] makes a second signal terminate
/// immediately: a single signal means "drain", while insisting twice means
/// "stop now".
/// Returns the OS exit code: 0 for clean signal, 1 for application crash or
/// reboot, N for `init:stop(N)`.
async fn run_until_signal(
    distribution: &mut DistributionRuntime,
    scheduler: &mut Scheduler,
    seeds: &[NodeName],
    shutdown_time_ms: Option<u64>,
    mut shutdown_signals: ShutdownSignals,
    mut shim_runner: Option<dreamvm_term::Pid>,
) -> u8 {
    use std::time::{Duration, Instant};

    // Bound the number of reduction slots driven per loop iteration so the dist
    // poll + shutdown check stay responsive even under a busy BEAM workload. A
    // batch this size is many reductions (each slot is a full LatencyPolicy
    // budget) yet returns control to the I/O legs promptly.
    //
    // The batch is sized large because the active-path yield is `yield_now`
    // (zero-delay), not a `sleep`: small batches would funnel the entire VM
    // through one cooperative-yield per ~hundred reductions, capping
    // throughput at the timer-wheel resolution. A real Phoenix request needs
    // millions of reductions, so the batch size matters.
    const SLOT_BATCH: usize = 4096;
    // Idle backstop used ONLY when there are zero connected peers (task #5
    // chunk 5).
    //
    // Scheduler wake signals unblock the idle select for internally-produced
    // events (a completed trap, a host reply, the receive timer, or a finished
    // module preparation) the moment they land.
    // But it does NOT cover raw INBOUND dist frames: it is fired only by
    // `poll_all` itself after a read, so a frame arriving on a peer socket while
    // the select is parked wakes nothing. With peers connected the idle arm
    // therefore re-polls on `idle_repoll` (below); this longer backstop is for
    // the genuinely peerless single node, which has no socket to poll and just
    // needs a coarse re-check (it still wakes promptly on shutdown / accept /
    // an internal notify).
    let idle_timeout = Duration::from_secs(5);
    // Idle re-poll cadence when peers ARE connected. Bounds how long an inbound
    // dist frame can sit unread in a peer's socket buffer while this loop is
    // parked idle. Matches `DreamNode::poll_all`'s per-peer read window so a
    // re-poll always reads whatever a peer has already delivered. See the
    // `idle_wait` comment in the loop's idle arm for the full rationale.
    let idle_repoll = Duration::from_millis(50);
    // Dist-inbox wake signal. Exposed by the scheduler (layer 7) so
    // `dreamvm-resources` (layer 5) stays sans-IO per ADR 0002.
    let dist_notify = scheduler.dist_inbox_notify();
    // General scheduler-inbox wake signal. Cross-scheduler messages and
    // off-thread module preparation both use this edge. The latter matters on
    // a peerless distributed node: without it, each autoload continuation can
    // wait for the five-second idle backstop before the scheduler applies the
    // prepared module.
    let scheduler_notify = scheduler.scheduler_inbox_notify();
    // Active-mode socket-delivery wake signal. A socket reader task that pushes
    // a `SocketMessage` (an `{active, once|true|N}` delivery to a parked
    // `receive {tcp, S, _}`) fires this so the idle select drains the delivery
    // promptly instead of waiting out the idle re-poll -- the wakeup seam that
    // unblocks timing-sensitive `{active, once}` protocols (ssh handshakes).
    // Mirrors `dist_notify`; same layer placement rationale (ADR 0002).
    let socket_notify = scheduler.socket_delivery_notify();
    // Seed reconnect cadence: re-dial dropped seeds on this interval. Coarse --
    // reconnect is a healing background concern, not a latency-critical path.
    // Comfortably under the net-tick interval so a healed link re-ticks promptly.
    let reconnect_interval = Duration::from_secs(2);

    // Last-seen dist poll error -- used to dedupe the warning print so a
    // peer continuously emitting the same close_notify-missing error
    // (acceptance-test teardown SIGTERMs the daemons; peers see dozens of
    // identical "peer closed connection without sending TLS close_notify"
    // messages) doesn't pollute the test output. We still print every
    // distinct error.
    let mut last_dist_warning: Option<String> = None;

    // Exit code to propagate when the loop exits for a reason other than
    // clean SIGTERM/SIGINT. `None` = clean signal (exit 0).
    let mut forced_exit_code: Option<u8> = None;

    // Dial configured seeds once on boot, announcing both the seeds reached and
    // those still unavailable. The periodic sweep retries them quietly.
    if !seeds.is_empty() {
        // Custom-`epmd_module` seeds resolve via BEAM callbacks; pump the
        // scheduler around the dial (see `maybe_pump_dial`). Default dials await
        // directly, unchanged.
        let pump = distribution.node().dials_via_epmd_module();
        match maybe_pump_dial_tracked(
            pump,
            scheduler,
            &mut shim_runner,
            distribution.node_mut().dial_seeds(seeds),
        )
        .await
        {
            Ok(outcome) => {
                for name in &outcome.connected {
                    daemon_note!("dreamvm daemon: connected to seed {name}");
                }
                for (name, err) in &outcome.failed {
                    daemon_note!(
                        "dreamvm daemon: seed {name} not yet reachable (will retry): {err}"
                    );
                }
            }
            Err(code) => forced_exit_code = Some(code),
        }
    }
    let mut next_reconnect = Instant::now() + reconnect_interval;

    while forced_exit_code.is_none() {
        // 1. Drive a bounded batch of BEAM reductions. Stop early on Drained
        //    (nothing runnable), NodeTerminated (a permanent/transient app's
        //    master died -> the start-type policy takes the node down), or
        //    HaltRequested (init:stop/{0,1} or init:reboot/0 was called).
        //
        // Wrapped in `block_in_place` because the batch is pure synchronous
        // code on a tokio worker thread. Without the hint, the worker hangs
        // onto its IO-driver slice across the batch, starving the spawned
        // trap-driver tasks: `tls_listener_accept`, `gen_tcp:recv/send`, and
        // every other K1 trap that depends on mio readiness firing on time.
        // With the hint, tokio promotes a backup worker, the IO driver keeps
        // ticking, and trap futures complete promptly.
        let (drained, stop_code) = tokio::task::block_in_place(|| {
            let mut drained = false;
            let mut stop_code: Option<u8> = None;
            for _ in 0..SLOT_BATCH {
                match observe_serve_run_result(scheduler.run_one(), &mut shim_runner) {
                    ServeRunObservation::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait);
                        break;
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    ServeRunObservation::ResidentActionWait => {
                        scheduler.park_for_io_public(10);
                        break;
                    }
                    ServeRunObservation::Drained => {
                        drained = true;
                        break;
                    }
                    ServeRunObservation::Stop(code) => {
                        stop_code = Some(code);
                        break;
                    }
                    ServeRunObservation::Continue => {}
                }
                // Eager dist-link/unlink flush. A link/unlink BIF can only park
                // a `PendingDistLink` / `PendingDistUnlink` (the BIF layer is 6,
                // below the node at 9, so it has no connection handle). Break
                // out of the batch the moment one is parked so the post-batch
                // flush emits the `DOP_LINK` / `DOP_UNLINK_ID` this iteration,
                // not up to `SLOT_BATCH` slots later. Combined with the
                // links-before-sends flush order below, this gets the
                // `DOP_LINK` onto the n1->n2 wire ahead of any same-batch RPC
                // reply, matching OTP's in-BIF enqueue + port-task schedule
                // (`erts_dsig_send_link`, dist.c:1453, from `link_opt`,
                // bif.c:371). Without it the `DOP_LINK` can still be sitting in
                // the outbound buffer when a kill over a separate connection
                // arrives at the peer, so the target dies unlinked and no
                // reverse `DOP_EXIT` is sent. The check is two `Vec::is_empty`
                // reads; link/unlink BIFs are rare, so the early break costs at
                // most one slot of batch throughput.
                if scheduler.dist_outbox().has_pending_relationship_work() {
                    break;
                }
            }
            (drained, stop_code)
        });
        if let Some(code) = stop_code {
            forced_exit_code = Some(code);
            break;
        }

        service_inbound_listener(distribution).await;

        // Route scheduler-owned distribution work through the reusable node
        // drive step. Transport errors are non-fatal: one failed peer must not
        // stop the VM.
        match distribution
            .node_mut()
            .drive_scheduler_once(scheduler)
            .await
        {
            Err(error) => {
                let message = error.to_string();
                if last_dist_warning.as_ref() != Some(&message) {
                    eprintln!("warning: dist poll error: {message}");
                    last_dist_warning = Some(message);
                }
            }
            Ok(events) => {
                last_dist_warning = None;
                if events > 0 {
                    dist_notify.notify_one();
                }
            }
        }
        // A BEAM-side `Listen(false)` request is applied by the node drive
        // step. Reconcile it before waiting so a detached listener task cannot
        // keep accepting after the node has stopped.
        service_inbound_listener(distribution).await;
        // Periodically re-dial any seed not in the pool.
        //    Also re-dial any previously-connected non-seed peer that dropped
        //    (auto-reconnect after `net_tick_timeout` or clean disconnect).
        //    Newly-connected peers are announced; failed dials stay quiet (an
        //    unreachable peer during bring-up retries on the next sweep).
        if Instant::now() >= next_reconnect {
            // Custom-`epmd_module` re-dials resolve via BEAM callbacks; pump the
            // scheduler around them (see `maybe_pump_dial`). Default dials await
            // directly, unchanged.
            let pump = distribution.node().dials_via_epmd_module();
            let quarantined = scheduler.dist_spawn_cleanup_quarantined_peers();
            let eligible_seeds: Vec<_> = seeds
                .iter()
                .filter(|seed| !quarantined.contains(*seed))
                .cloned()
                .collect();
            if !eligible_seeds.is_empty() {
                let outcome = match maybe_pump_dial_tracked(
                    pump,
                    scheduler,
                    &mut shim_runner,
                    distribution.node_mut().dial_seeds(&eligible_seeds),
                )
                .await
                {
                    Ok(outcome) => outcome,
                    Err(code) => {
                        forced_exit_code = Some(code);
                        break;
                    }
                };
                for name in &outcome.connected {
                    daemon_note!("dreamvm daemon: connected to seed {name}");
                }
            }
            // Reconnect previously-connected non-seed peers (growing backoff
            // per peer, so a permanently-dead one is not re-dialed every sweep).
            let dropped = match maybe_pump_dial_tracked(
                pump,
                scheduler,
                &mut shim_runner,
                distribution
                    .node_mut()
                    .reconnect_dropped_excluding(Instant::now(), &quarantined),
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(code) => {
                    forced_exit_code = Some(code);
                    break;
                }
            };
            for name in &dropped.connected {
                daemon_note!("dreamvm daemon: reconnected to {name}");
            }
            next_reconnect = Instant::now() + reconnect_interval;
        }

        // 5. Choose the wait. When BEAM still has runnable work or a blocking
        //    BIF is parked awaiting its driver task, cooperatively yield to
        //    the tokio runtime (no delay) so socket reader + trap driver
        //    tasks make progress between reduction batches. Otherwise the
        //    node is idle: block on the dist-poll tick (or the shutdown
        //    signal / a completed inbound handshake), not a spin.
        //
        // The zero-delay yield (vs. the prior `sleep(1ms)` active-wait) lifts
        // the per-iteration timer ceiling -- a busy request handler used to
        // funnel ~64 reductions per millisecond into a 1ms timer wakeup,
        // capping throughput at ~64k reductions/sec regardless of how fast
        // the scheduler ran. Phoenix request handling needs millions of
        // reductions per request, so the timer cap turned every GET into a
        // ~minutes operation that never completed inside the test budget.
        let busy = !drained || scheduler.has_pollable_traps();
        if busy {
            // 1ms sleep: gives the tokio IO driver a real wakeup
            // window so spawned trap futures get polled and mio
            // readiness fires before the next reduction batch.
            // `yield_now` alone (zero-delay) re-schedules this task
            // immediately, leaving the IO driver unrun.
            tokio::select! {
                biased;
                _ = shutdown_signals.recv() => break,
                _ = distribution.wait_listener_ready(), if distribution.listener_is_running() => {}
                _ = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        } else {
            // Idle: no runnable BEAM work and no in-flight traps.
            // Wake on (in priority order):
            //   1. Shutdown signal -- break out of the loop.
            //   2. Completed inbound handshake -- reattach acceptor.
            //   3. Dist-inbox notify -- an internal dist/host/timer producer
            //      pushed events; loop immediately so run_one drains them.
            //   4. Scheduler-inbox notify -- cross-scheduler work or an
            //      off-thread module preparation completed; loop immediately
            //      so run_one applies it.
            //   5. Socket-delivery notify -- a socket reader task pushed an
            //      active-mode `SocketMessage` (an `{active, once|true|N}`
            //      delivery to a parked `receive {tcp, S, _}`); loop immediately
            //      so deliver_async_io_messages drains it. Unlike a raw inbound
            //      dist frame (arm 5's concern), this IS event-driven: the reader
            //      fires the notify the moment it buffers a read, so a parked
            //      idle scheduler does not wait out the re-poll -- the fix for
            //      the `{active, once}` stall that blocked ssh handshakes.
            //   6. Idle re-poll deadline -- the wait that bounds how long an
            //      INBOUND dist frame can sit unread in a peer's socket buffer.
            //
            // Why arm 3 is NOT enough for inbound frames: `dist_notify` is
            // fired only by `poll_all` itself (after it reads n>0 events). A raw
            // frame arriving on a peer socket while this select is parked wakes
            // NOTHING -- the bytes sit in the kernel buffer until the next
            // `poll_all`, and `poll_events` is not cancel-safe so it cannot be a
            // select arm. So when peers are connected the re-poll deadline must
            // stay at the dist poll window (50ms), matching the pre-"wake on
            // push" idle-poll cadence; otherwise a `gen_server:multi_call` /
            // `global:set_lock` round-trip stalls up to `idle_timeout` PER HOP
            // (two hops blew past the 8s RPC budget -> `global:register_name`
            // timed out, breaking cross-node `global` convergence).
            //
            // With zero connected peers there is nothing to poll, so the longer
            // `idle_timeout` backstop is used to keep a quiescent single node
            // from spinning (it still wakes promptly on arm 1/2/3).
            let idle_wait = if distribution.node().nodes_connected().is_empty() {
                idle_timeout
            } else {
                idle_repoll
            };
            tokio::select! {
                biased;
                _ = shutdown_signals.recv() => break,
                _ = distribution.wait_listener_ready(), if distribution.listener_is_running() => {}
                _ = dist_notify.notified() => {}
                _ = scheduler_notify.notified() => {}
                _ = socket_notify.notified() => {}
                _ = tokio::time::sleep(idle_wait) => {}
            }
        }
    }

    // Tokio retains its process-wide signal handler after the first stream is
    // dropped. Explicitly listen for the operator's second TERM/INT before any
    // teardown step that could block.
    if forced_exit_code.is_none() {
        arm_forced_shutdown_signal(shutdown_signals);
    }

    // Stop the listener before the scheduler drain. A pending accept is
    // cancelled and joined, so an idle node cannot hang here waiting for a peer
    // that may never arrive. Existing peer connections retain the registered
    // node identity through the grace period.
    if forced_exit_code.is_none() {
        distribution.begin_shutdown().await;
        tracing::info!("drain: dist listener closed; refusing new inbound connections");
    } else {
        distribution.abort_listener();
    }

    // Drain pre-step 2: emit STOPPING=1 on $NOTIFY_SOCKET so systemd records
    // the pre-stop state before the -shutdown_time grace period begins.  A
    // no-op when NOTIFY_SOCKET is unset (not under systemd).
    if forced_exit_code.is_none() {
        sd_notify_stopping();
    }

    // Graceful teardown drain (SIGTERM/SIGINT path only).
    //
    // When the loop exited because of a clean shutdown signal (not a
    // HaltRequested/NodeTerminated that already ran its own teardown sweep),
    // deliver shutdown signals to every running application master and then
    // drive the scheduler until the drain completes or the `-shutdown_time`
    // deadline expires.
    //
    // OTP reference: `init.erl:shutdown_pids/4` calls `shutdown_timer/1` to
    // set a deadline from the `-shutdown_time` flag (default: `infinity`),
    // then drives the drain loop and force-kills any app that did not exit
    // within the deadline (`init.erl:1048-1050`).
    if forced_exit_code.is_none() {
        // Use block_in_place so the tokio IO driver keeps ticking during
        // the teardown drain (same pattern as the main BEAM batch above).
        // Without it, a stubborn app's BIF trap futures could not progress.
        tokio::task::block_in_place(|| drain_on_signal_shutdown(scheduler, shutdown_time_ms));
    }

    forced_exit_code.unwrap_or(EXIT_SUCCESS)
}

/// Settle a completed inbound handshake without blocking on an active one.
///
/// Returns whether a handshake actually settled. The boot idle hook reports
/// progress from this answer, and "the listener had nothing for us" is not
/// progress.
async fn service_inbound_listener(distribution: &mut DistributionRuntime) -> bool {
    match distribution.service_listener().await {
        Some(InboundListenerEvent::Accepted(peer)) => {
            daemon_note!("dreamvm daemon: accepted inbound peer {peer}");
            true
        }
        Some(InboundListenerEvent::Rejected(error)) => {
            eprintln!("warning: inbound handshake failed: {error}");
            true
        }
        Some(InboundListenerEvent::TaskFailed(error)) => {
            eprintln!("error: inbound-accept task did not complete cleanly: {error}");
            true
        }
        Some(InboundListenerEvent::Stopped) | None => false,
    }
}

// ---------------------------------------------------------------------------
// On-demand distribution via `net_kernel:start/1,2`
// ---------------------------------------------------------------------------

/// On-demand distribution state brought up by a BEAM `net_kernel:start` call.
///
/// Held by `drive_scheduler_until_signal` for the rest of the process lifetime
/// once a `net_kernel:start` activates it. The network runtime remains the sole
/// owner of the node, listener, peers, and EPMD lease. At `+S N` the optional
/// worker control belongs to the exact scheduler set which booted the VM.
struct OnDemandDist {
    runtime: DistributionRuntime,
    workers: Option<DynamicDistWorkers>,
    net_kernel_pid: dreamvm_term::Pid,
    net_kernel_lifecycle: dreamvm_host_runtime::NetKernelHostLifecycle,
    listener_stopped: bool,
}

impl OnDemandDist {
    async fn begin_shutdown(&mut self) {
        if !self.listener_stopped {
            self.runtime.begin_shutdown().await;
            self.listener_stopped = true;
        }
    }
}

/// Terminate the VM if dynamic distribution fails after identity publication.
///
/// Returning an ordinary error would leave BEAM code running with a registered
/// `net_kernel`, a public live identity, or a worker alias which no longer
/// describes the network owner.
fn fail_closed_dynamic_distribution(message: String) -> ! {
    daemon_enote!("dreamvm daemon: fatal dynamic distribution state: {message}");
    dreamvm_bif_erlang::prim_tty::force_restore_tty();
    dreamvm_resources::process_exit::exit(1)
}

fn fail_closed_on_demand_dist(
    mut distribution: OnDemandDist,
    handle: &tokio::runtime::Handle,
    message: String,
) -> ! {
    if let Some(workers) = &distribution.workers {
        workers.fail_terminal();
    }
    handle.block_on(distribution.begin_shutdown());
    handle.block_on(distribution.runtime.finish_shutdown());
    fail_closed_dynamic_distribution(message)
}

/// Quiesce sibling endpoints, drain their final operations, then release the
/// network runtime.
fn finish_on_demand_dist(
    mut distribution: OnDemandDist,
    scheduler: &mut Scheduler,
    handle: &tokio::runtime::Handle,
) {
    use dreamvm_sched::RunResult;

    handle.block_on(distribution.begin_shutdown());
    let Some(workers) = distribution.workers.clone() else {
        handle.block_on(distribution.runtime.finish_shutdown());
        return;
    };

    let transition = match workers.begin_quiescence() {
        Ok(transition) => transition,
        Err(error) => fail_closed_on_demand_dist(distribution, handle, error),
    };
    loop {
        match transition.try_wait() {
            Some(Ok(DistributionWorkerTransitionOutcome::Quiesced(_))) => break,
            Some(Ok(DistributionWorkerTransitionOutcome::Activated(_))) => {
                fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    "distribution worker quiescence returned activation".to_owned(),
                );
            }
            Some(Ok(DistributionWorkerTransitionOutcome::IncarnationReset(_))) => {
                fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    "distribution worker quiescence returned incarnation reset".to_owned(),
                );
            }
            Some(Err(error)) => {
                fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    format!("distribution worker quiescence failed: {error}"),
                );
            }
            None => {
                // The primary must apply its fence while sibling endpoints
                // publish their own final batches. A worker may be retaining
                // one final batch behind a full bounded FIFO, so make room
                // before the unconditional primary slot. Repeating the loop
                // therefore always places a primary boundary between drains.
                if let Err(error) =
                    handle.block_on(distribution.runtime.drive_dynamic_worker_ops(scheduler))
                {
                    fail_closed_on_demand_dist(
                        distribution,
                        handle,
                        format!("distribution worker quiescence drain failed: {error}"),
                    );
                }
                match scheduler.run_one() {
                    RunResult::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait);
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    RunResult::ResidentActionWait(_) => {
                        scheduler.park_for_io_public(10);
                    }
                    RunResult::Drained => std::thread::yield_now(),
                    _ => {}
                }
            }
        }
    }

    match handle.block_on(distribution.runtime.drain_quiesced_worker_ops(scheduler)) {
        Ok(_) => workers.finish_quiescence_terminal(),
        Err(error) => fail_closed_on_demand_dist(
            distribution,
            handle,
            format!("final distribution worker drain failed: {error}"),
        ),
    }
    handle.block_on(distribution.runtime.finish_shutdown());
}

/// Stop one restartable on-demand distribution incarnation.
///
/// Listener admission is the irreversible commit point. Any later ownership
/// failure terminates the VM rather than resuming BEAM code with partially
/// reset peers, aliases, or identity.
fn stop_on_demand_dist(
    mut distribution: OnDemandDist,
    scheduler: &mut Scheduler,
    handle: &tokio::runtime::Handle,
) {
    handle.block_on(distribution.begin_shutdown());

    if let Some(workers) = distribution.workers.clone() {
        let transition = match workers.begin_quiescence() {
            Ok(transition) => transition,
            Err(error) => fail_closed_on_demand_dist(distribution, handle, error),
        };
        loop {
            match transition.try_wait() {
                Some(Ok(DistributionWorkerTransitionOutcome::Quiesced(_))) => break,
                Some(Ok(outcome)) => fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    format!("distribution worker quiescence returned {outcome:?}"),
                ),
                Some(Err(error)) => fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    format!("distribution worker quiescence failed: {error}"),
                ),
                None => {
                    if let Err(error) =
                        handle.block_on(distribution.runtime.drive_dynamic_worker_ops(scheduler))
                    {
                        fail_closed_on_demand_dist(
                            distribution,
                            handle,
                            format!("distribution worker quiescence drain failed: {error}"),
                        );
                    }
                    match scheduler.run_one() {
                        dreamvm_sched::RunResult::ProcessCapacityWait(wait) => {
                            scheduler.park_for_process_capacity(wait);
                        }
                        #[cfg(feature = "term-heap-kernel-migration")]
                        dreamvm_sched::RunResult::ResidentActionWait(_) => {
                            scheduler.park_for_io_public(10);
                        }
                        dreamvm_sched::RunResult::Drained => std::thread::yield_now(),
                        _ => {}
                    }
                }
            }
        }
        if let Err(error) =
            handle.block_on(distribution.runtime.drain_quiesced_worker_ops(scheduler))
        {
            fail_closed_on_demand_dist(
                distribution,
                handle,
                format!("final distribution worker drain failed: {error}"),
            );
        }
    }

    // No ordinary primary or sibling BEAM slot can run after this point. Give
    // every primary-origin output class one final old-incarnation drive before
    // task admission closes and peers are reported down.
    if let Err(error) = handle.block_on(
        distribution
            .runtime
            .node_mut()
            .drive_scheduler_boot_once(scheduler),
    ) {
        fail_closed_on_demand_dist(
            distribution,
            handle,
            format!("final primary distribution drain failed: {error}"),
        );
    }

    let vm_regs = scheduler.vm_registries();
    if handle
        .block_on(tokio::time::timeout(
            std::time::Duration::from_secs(5),
            distribution.net_kernel_lifecycle.stop(),
        ))
        .is_err()
    {
        fail_closed_on_demand_dist(
            distribution,
            handle,
            "native net_kernel task fence timed out".to_owned(),
        );
    }
    let _ = vm_regs.connect_state.reset_distribution_incarnation();
    let _ = dreamvm_bif_erlang::lifecycle::drain_disconnect_requests_on(&vm_regs);
    let _ = dreamvm_bif_erlang::lifecycle::drain_node_flag_changes_on(&vm_regs);

    let peer_inbox = scheduler.dist_inbox_sender();
    let peers = distribution.runtime.node().nodes_connected();
    for peer in peers {
        handle.block_on(
            distribution
                .runtime
                .node_mut()
                .disconnect_and_fanout(&peer, &peer_inbox),
        );
    }
    scheduler.reset_distribution_incarnation();
    // The lifecycle fence above guarantees that every cancellation reply is
    // now queued. Keep its native sender resident until the scheduler applies
    // those final effects, then retire the old net_kernel incarnation.
    scheduler.terminate_process(
        &distribution.net_kernel_pid,
        dreamvm_process::ExitReason::Normal,
    );

    if let Some(workers) = distribution.workers.clone() {
        let transition = match workers.begin_incarnation_reset() {
            Ok(transition) => transition,
            Err(error) => fail_closed_on_demand_dist(distribution, handle, error),
        };
        loop {
            match transition.try_wait() {
                Some(Ok(DistributionWorkerTransitionOutcome::IncarnationReset(_))) => break,
                Some(Ok(outcome)) => fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    format!("distribution worker incarnation reset returned {outcome:?}"),
                ),
                Some(Err(error)) => fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    format!("distribution worker incarnation reset failed: {error}"),
                ),
                None => std::thread::yield_now(),
            }
        }
    }

    dreamvm_bif_erlang::lifecycle::reset_distribution_incarnation(&vm_regs);
    handle.block_on(distribution.runtime.finish_shutdown());
    if let Some(workers) = &distribution.workers {
        workers.finish_stop();
    }
}

/// Resolve the cookie for an on-demand `net_kernel:start` (no daemon config to
/// consult). Mirrors OTP `net_kernel`/`auth`: read `~/.erlang.cookie` if
/// present, otherwise mint the auto-generated default (`auth:init_cookie`).
/// An unwritable cookie file falls back to an empty cookie (open auth) -- the
/// same degraded posture the daemon warns about; a started-but-cookieless node
/// is still more useful than a hard failure here.
fn resolve_on_demand_cookie() -> String {
    erly_cookie::ensure_default()
        .map(|c| c.as_atom().as_str().to_owned())
        .unwrap_or_default()
}

/// Bring DREAM's own distribution up on-demand for a `net_kernel:start` request.
///
/// Runs the daemon's exact bring-up sequence (`run_node`), minus the daemon-only
/// concerns (seeds, TLS, sys.config): qualify the name, resolve a cookie, embed
/// EPMD, build + bind the listener on an ephemeral port, activate the shared
/// VM identity domain, seed the BIF-observable state in the daemon's order,
/// install the
/// `net_kernel` query host, and drain its registration so `whereis(net_kernel)`
/// resolves. Returns the live `OnDemandDist` plus the `net_kernel` supervisor
/// pid (the `{ok, Pid}` the trapped caller resolves with).
///
/// Locally minted identities retain their Internal provenance across this
/// transition. Their canonical node and creation follow the domain snapshot
/// committed by `DreamNode`; no value-based rewrite or PID-generator mutation
/// is involved.
async fn bring_up_on_demand_dist(
    scheduler: &mut Scheduler,
    req: &dreamvm_bif_erlang::NetKernelStartReq,
    dynamic_dist: Option<&DynamicDistWorkers>,
    handle: &tokio::runtime::Handle,
) -> Result<(OnDemandDist, dreamvm_term::Pid), String> {
    use dreamvm_host_runtime::install_net_kernel_host_with_lifecycle;
    use erly_symbols::Atom;

    // `erl -no_epmd` deliberately omits OTP's EPMD client. The launcher
    // accepts that mode while the VM remains unnamed, but a later
    // `net_kernel:start` must not quietly activate DREAM's EPMD-backed native
    // transport. An alternative carrier can replace this refusal when DREAM
    // has one; until then `nodistribution` is the public failure atom.
    if scheduler.init_args().get("no_epmd").is_some() {
        return Err("nodistribution".to_owned());
    }

    // Qualify a bare node name with the local hostname (OTP
    // `net_kernel:create_name/3`). An explicit `name@host` is used verbatim.
    let node_name = if req.name.contains('@') {
        req.name.clone()
    } else {
        format!(
            "{}@{}",
            req.name,
            local_hostname_for_node(NodeNameMode::Short)
        )
    };

    // Prefer a cookie already seeded into this scheduler's store -- the
    // configured `-setcookie` / `ERL_COOKIE` / `dream.toml` value, seeded at boot
    // before the shim ran. OTP's `net_kernel:start` remembers the configured
    // cookie and authenticates with it; mirror that. Fall back to
    // `~/.erlang.cookie` (then a minted default) for a node started without an
    // explicit cookie. Read from the scheduler's `Arc<VmRegistries>` directly
    // (not the thread-current VM): this runs on the boot-pump thread, where the
    // thread-current VM is not reliably the scheduler's.
    let seeded_cookie =
        dreamvm_bif_erlang::lifecycle::get_default_cookie_for(&scheduler.vm_registries());
    let cookie = if seeded_cookie.is_empty() {
        resolve_on_demand_cookie()
    } else {
        seeded_cookie
    };

    // EPMD: standard 127.0.0.1:4369, overridable via the OTP-standard
    // `ERL_EPMD_PORT` env (honoured by real `epmd`/`erl`, and what the
    // cbeam_peer differential uses to isolate a private epmd). Embed our own
    // (Auto: reuse an external epmd if one already answers, else bind
    // in-process) so the bring-up is self-contained -- the same posture the
    // daemon uses.
    let epmd_port: u16 = std::env::var("ERL_EPMD_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4369);
    let configured_epmd_addr = SocketAddr::from(([127, 0, 0, 1], epmd_port));
    let epmd = acquire_epmd(EpmdMode::Auto, configured_epmd_addr)
        .await
        .map_err(|e| format!("epmd bring-up failed: {e:?}"))?;
    let epmd_addr = epmd.address();

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(&node_name).map_err(|e| format!("invalid node configuration: {e}"))?,
        &cookie,
        scheduler.arc_atom_table(),
        epmd_addr,
        scheduler.vm_identity_domain().clone(),
    )
    .map_err(|e| format!("invalid node configuration: {e}"))?
    .with_io_accounting(scheduler.io_accounting())
    .with_visibility(true)
    // Honour the resolved `+zdbbl` limit on the on-demand distribution
    // bring-up path too (task #105).
    .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit())
    // The tick time the caller asked `net_kernel:start` for, so the wire tick
    // matches what `net_kernel:get_net_ticktime/0` reports. Milliseconds, not
    // seconds: OTP's tick time is already rounded to a whole multiple of the
    // tick intensity by this point and need not be a whole number of seconds.
    .with_net_ticktime(std::time::Duration::from_millis(req.opts.net_ticktime_ms))
    // Outgoing handshakes read the VM cookie store at dial time, so
    // `erlang:set_cookie/{1,2}` reaches the wire.
    .with_cookie_resolver(Arc::new(dreamvm_node::VmCookieResolver::new(
        scheduler.vm_registries(),
    )));

    // Listener and EPMD acquisition happen before any scheduler-visible
    // identity or `net_kernel` registration. A bind failure therefore leaves
    // the VM dormant.
    let listen_addr = SocketAddr::from(([0, 0, 0, 0], 0));
    node.listen(listen_addr)
        .await
        .map_err(|e| format!("dist listen failed: {e}"))?;

    let creation = node.node_creation();
    let mut runtime = DistributionRuntime::new(node, Some(epmd));
    if dynamic_dist.is_some()
        && let Err(error) = runtime.bind_dynamic_workers(scheduler)
    {
        runtime.finish_shutdown().await;
        fail_closed_dynamic_distribution(format!(
            "dynamic distribution runtime did not bind to its scheduler set: {error}"
        ));
    }

    let name_atom = Atom::from_utf8(node_name.as_bytes())
        .map_err(|_| format!("node name '{node_name}' is not a valid atom"))?;

    // During activation sibling schedulers drive bridge commands but no
    // ordinary BEAM slots. Host installation is the final recoverable step.
    if let Some(workers) = dynamic_dist
        && let Err(error) = workers.begin_activation()
    {
        runtime.finish_shutdown().await;
        fail_closed_dynamic_distribution(error);
    }
    let (supervisor_pid, net_kernel_lifecycle) = match install_net_kernel_host_with_lifecycle(
        scheduler,
        name_atom.clone(),
        req.opts.net_ticktime_ms,
        req.opts.longnames,
        handle,
    ) {
        Ok(installed) => installed,
        Err(error) => {
            if let Some(workers) = dynamic_dist {
                workers.restore_dormant();
            }
            runtime.finish_shutdown().await;
            return Err(format!("net_kernel host install failed: {error}"));
        }
    };

    // Host installation succeeded. The listener already committed the exact
    // shared identity before it became accept-capable; publish the remaining
    // BEAM-visible registries before applying the queued registration.
    let vm_regs = scheduler.vm_registries();
    dreamvm_bif_erlang::lifecycle::seed_default_cookie(&vm_regs, &cookie);
    dreamvm_bif_erlang::lifecycle::seed_node_alive(&vm_regs, true);
    dreamvm_bif_erlang::lifecycle::seed_live_node(&vm_regs, &node_name);
    dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, creation);
    // The name domain the CALLER asked for. Without this a node made
    // distributed at runtime has no `-name`/`-sname` to read back, so
    // `net_kernel:longnames/0` would answer `ignored` for a live node and
    // `slave:start/3,5` would `exit(not_alive)` (`lib/stdlib/src/slave.erl`).
    dreamvm_bif_erlang::lifecycle::seed_node_name_domain(&vm_regs, Some(req.opts.longnames));
    // `dist_listen` / `hidden`, when the caller stated them. An absent option
    // leaves this node's boot-derived flag alone, matching OTP's fallback to
    // the `-dist_listen` / `-hidden` command-line arguments.
    dreamvm_bif_erlang::lifecycle::apply_net_kernel_start_node_flags(&vm_regs, &req.opts);
    let _ = scheduler.run_one();

    // The start reply is held until every worker installs the live capability
    // and shared identity. Any failure after publication is terminal.
    if let Some(workers) = dynamic_dist
        && let Err(error) = workers.activate(&mut runtime, scheduler).await
    {
        workers.fail_terminal();
        runtime.begin_shutdown().await;
        runtime.finish_shutdown().await;
        fail_closed_dynamic_distribution(error);
    }
    dreamvm_bif_erlang::lifecycle::seed_dynamic_distribution_stop_allowed(&vm_regs, true);

    daemon_note!(
        "dreamvm daemon: net_kernel:start brought up distribution \
         (node={node_name}, longnames={}, supervisor {supervisor_pid:?})",
        req.opts.longnames
    );

    Ok((
        OnDemandDist {
            runtime,
            workers: dynamic_dist.cloned(),
            net_kernel_pid: supervisor_pid.clone(),
            net_kernel_lifecycle,
            listener_stopped: false,
        },
        supervisor_pid,
    ))
}

fn drain_on_demand_stop_requests(
    scheduler: &mut Scheduler,
    on_demand: &mut Option<OnDemandDist>,
    handle: &tokio::runtime::Handle,
    queue: &dreamvm_bif_erlang::NetKernelStopQueue,
) -> bool {
    let requests = dreamvm_bif_erlang::drain_net_kernel_stop_requests(queue);
    if requests.is_empty() {
        return false;
    }
    for request in requests {
        if let Some(distribution) = on_demand.take() {
            stop_on_demand_dist(distribution, scheduler, handle);
            let _ = request.reply.send(Ok(()));
        } else {
            let _ = request
                .reply
                .send(Err(dreamvm_bif_erlang::NetKernelStopError::NotFound));
        }
    }
    true
}

/// Pump on-demand `net_kernel:start` work from the SYNCHRONOUS boot pump
/// ([`dreamvm_sched::BootExecutor`]'s drain hook), used by the non-daemon
/// `dreamvm erl` path so a `net_kernel:start/1,2` issued from a boot-eval
/// expression (`-eval`/`-s`/`-run`/escript) does not hang.
///
/// Mirrors the daemon serve loop's inline drain (`drive_scheduler_until_signal`,
/// the request drain plus distribution/listener steps) but
/// wraps the async bring-up/serve in [`tokio::task::block_in_place`]: this runs on
/// the `runtime.block_on(run_node(..))` thread (the boot pump is synchronous,
/// inside the outer `block_on`), where a bare `handle.block_on` would panic
/// (runtime-within-runtime). `block_in_place` hands the worker back to the tokio
/// pool while we block on the bounded bring-up (epmd register + listener bind) and
/// per-step serve, so the IO driver keeps ticking on the other worker threads.
///
/// Returns `true` when it drove any work (a request was answered, a peer
/// handshake settled, a worker batch drained, or a node step moved something),
/// so the [`dreamvm_sched::BootIdleHook`] caller naps and re-drives `run_one` to
/// resume the now-resolvable trap; `false` when there was nothing to do, so the
/// boot driver's own idle handling -- timers above all -- runs unchanged.
///
/// The answer preempts every later branch of that handling, including the one
/// that sleeps to a pending `receive ... after` deadline, so an idle node must
/// report `false`. Claiming progress merely because distribution is up turns
/// every such sleep into a poll.
fn pump_on_demand_dist_boot(
    scheduler: &mut Scheduler,
    on_demand: &mut Option<OnDemandDist>,
    dynamic_dist: Option<&DynamicDistWorkers>,
    handle: &tokio::runtime::Handle,
    net_kernel_start_queue: &dreamvm_bif_erlang::NetKernelStartQueue,
    net_kernel_stop_queue: &dreamvm_bif_erlang::NetKernelStopQueue,
) -> bool {
    let mut progressed = false;
    if !net_kernel_stop_queue.is_empty() {
        progressed |= tokio::task::block_in_place(|| {
            drain_on_demand_stop_requests(scheduler, on_demand, handle, net_kernel_stop_queue)
        });
    }
    for req in dreamvm_bif_erlang::drain_net_kernel_start_requests(net_kernel_start_queue) {
        if on_demand.is_some() {
            // Already distributed: the intercept's whereis guard normally
            // answers `already_started` synchronously; this is a belt-and-braces
            // race guard so the caller never hangs.
            let _ = req.reply.send(Err("already_started".to_owned()));
            progressed = true;
            continue;
        }
        let result = tokio::task::block_in_place(|| {
            handle.block_on(bring_up_on_demand_dist(
                scheduler,
                &req,
                dynamic_dist,
                handle,
            ))
        });
        match result {
            Ok((dist, pid)) => {
                *on_demand = Some(dist);
                let _ = req.reply.send(Ok(pid));
            }
            Err(e) => {
                let _ = req.reply.send(Err(e));
            }
        }
        progressed = true;
    }
    if let Some(dist) = on_demand.as_mut() {
        progressed |= tokio::task::block_in_place(|| {
            let mut moved = handle.block_on(service_inbound_listener(&mut dist.runtime));
            moved |= handle.block_on(drain_on_demand_dist_workers(dist, scheduler));
            moved |= handle.block_on(drive_on_demand_dist_boot_step(dist, scheduler));
            moved |= handle.block_on(service_inbound_listener(&mut dist.runtime));
            moved
        });
    }
    progressed
}

/// Drain one bounded batch of sibling scheduler operations.
///
/// Returns whether the batch moved anything; an empty drain is not progress.
async fn drain_on_demand_dist_workers(dist: &mut OnDemandDist, scheduler: &mut Scheduler) -> bool {
    if dist.workers.is_some() {
        match dist.runtime.drive_dynamic_worker_ops(scheduler).await {
            Ok(drained) if drained > 0 => {
                tracing::debug!(
                    drained,
                    "drove active dynamic distribution worker operations"
                );
                return true;
            }
            Ok(_) => return false,
            Err(error) => {
                if let Some(workers) = &dist.workers {
                    workers.fail_terminal();
                }
                dist.runtime.abort_listener();
                fail_closed_dynamic_distribution(format!(
                    "active distribution worker drain failed: {error}"
                ));
            }
        }
    }
    false
}

/// Drive one network-owner step for a node started by `net_kernel`, at the
/// ORDINARY serve cadence.
///
/// The reusable node step owns scheduler routing and peer polling. The listener
/// driver owns the off-scheduler handshake task for this node.
///
/// The node step keeps its full peer-read window when the scheduler is idle,
/// shortens it while work or a trap needs another loop, and caps it at the
/// nearest timer deadline. The boot idle hook has the opposite need and calls
/// [`drive_on_demand_dist_boot_step`] with a zero-duration read instead.
///
/// Returns whether the step moved anything: a peer event routed into the
/// scheduler, or a poll failure worth another slot.
///
async fn drive_on_demand_dist_owner_step(
    dist: &mut OnDemandDist,
    scheduler: &mut Scheduler,
) -> bool {
    report_on_demand_dist_step(
        dist.runtime
            .node_mut()
            .drive_scheduler_once(scheduler)
            .await,
    )
}

/// Drive one network-owner step for a node started by `net_kernel`, WITHOUT
/// waiting on a quiet peer read.
///
/// Same step as [`drive_on_demand_dist_owner_step`], but with the zero-duration
/// read window, for the same reason `serve_master_distribution_boot_step` uses
/// it: the boot idle hook runs on every drained trip through the boot executor,
/// so an ordinary 50 ms read here is paid per trip rather than once per idle
/// period. The transport still performs its tick and dead-peer checks before
/// the bounded read, so a connection driven only from here stays net-tick-alive.
///
/// This costs nothing when the pool is empty -- the concurrent gather over zero
/// peers returns at once -- so the split only shows up once the node has an
/// idle connected peer, which is exactly when a boot-eval program is most
/// likely to be waiting on one.
///
/// A quiet node returns `false` so the hook does not report progress it did not
/// make; the answer preempts the boot driver's own idle handling, timers above
/// all, so claiming progress would turn every `receive ... after` sleep into a
/// poll.
async fn drive_on_demand_dist_boot_step(
    dist: &mut OnDemandDist,
    scheduler: &mut Scheduler,
) -> bool {
    report_on_demand_dist_step(
        dist.runtime
            .node_mut()
            .drive_scheduler_boot_once(scheduler)
            .await,
    )
}

/// Translate one on-demand node step into the progress answer both cadences
/// report.
///
/// A poll failure counts as progress: it is worth another slot rather than a
/// nap, because the failure handling itself is work the caller should come back
/// for.
fn report_on_demand_dist_step(result: Result<usize, dreamvm_node::NodeCoordError>) -> bool {
    match result {
        Ok(routed) => routed > 0,
        Err(error) => {
            tracing::debug!(%error, "on-demand distribution poll failed");
            true
        }
    }
}

/// Drive one nonblocking distribution step for an `erl -master` child boot.
///
/// The progress hook calls this before every scheduler slot, so its peer read
/// must not inherit the ordinary 50 ms wait and multiply startup latency.
async fn serve_master_distribution_boot_step(
    dist: &mut DistributionRuntime,
    scheduler: &mut Scheduler,
) {
    service_inbound_listener(dist).await;

    if let Err(error) = dist.node_mut().drive_scheduler_boot_once(scheduler).await {
        tracing::debug!(%error, "master boot distribution poll failed");
    }

    service_inbound_listener(dist).await;
}

/// Persistent SIGTERM/SIGINT receivers for the orderly-shutdown trigger.
///
/// Interactive-shell exception: when SIGINT arrives while a raw interactive tty
/// REPL is up ([`dreamvm_bif_erlang::prim_tty::raw_tty_active`] -- `dreamvm erl`,
/// `iex`, an Elixir `-user` shell), it does NOT resolve this future. Instead it
/// raises the ERTS break handler (the `BREAK:` menu) the way OTP does -- the
/// menu's `c`ontinue returns to the prompt (so we keep waiting), and its
/// `a`bort halts the VM directly (the process exits inside the handler, so this
/// receiver keeps waiting). SIGTERM always resolves (a daemon-style shutdown),
/// matching OTP where Ctrl+C is a break but SIGTERM still terminates the node.
///
/// The raw-tty check is made when the signal arrives, not up front: the tty is
/// not put into raw mode until `user_drv` starts well after boot, so the
/// routing decision must be dynamic. When no raw tty is up (daemon, `-noshell`
/// pipe, non-tty), SIGINT resolves and drives the orderly drain exactly as
/// before.
///
/// The streams are created before the boot watchdog is aborted and then kept
/// for the whole serve loop. This closes both signal-loss windows: the boot to
/// serve handoff and the repeated cancellation of a short-lived signal future
/// by the serve loop's polling timer.
#[cfg(unix)]
struct ShutdownSignals {
    term: Option<tokio::signal::unix::Signal>,
    intr: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl ShutdownSignals {
    fn new() -> Self {
        use tokio::signal::unix::{SignalKind, signal};

        Self {
            term: signal(SignalKind::terminate()).ok(),
            intr: signal(SignalKind::interrupt()).ok(),
        }
    }

    async fn recv(&mut self) {
        enum Received {
            Terminate,
            Interrupt,
        }

        loop {
            let received = match (&mut self.term, &mut self.intr) {
                (Some(term), Some(intr)) => tokio::select! {
                    _ = term.recv() => Received::Terminate,
                    _ = intr.recv() => Received::Interrupt,
                },
                (Some(term), None) => {
                    term.recv().await;
                    Received::Terminate
                }
                (None, Some(intr)) => {
                    intr.recv().await;
                    Received::Interrupt
                }
                (None, None) => {
                    let _ = tokio::signal::ctrl_c().await;
                    Received::Interrupt
                }
            };

            match received {
                Received::Terminate => return,
                Received::Interrupt => {
                    if dreamvm_bif_erlang::prim_tty::raw_tty_active() {
                        // The menu performs synchronous tty reads and scheduler
                        // query round-trips. Mark that blocking section so a
                        // single-worker runtime supplies a replacement worker
                        // for the scheduler's idle-park timers and I/O tasks.
                        tokio::task::block_in_place(handle_break_signal);
                    } else {
                        return;
                    }
                }
            }
        }
    }

    /// Receive the next termination signal without interactive Ctrl-C routing.
    /// Once shutdown has begun, either TERM or INT means "stop now".
    async fn recv_forced(&mut self) -> i32 {
        match (&mut self.term, &mut self.intr) {
            (Some(term), Some(intr)) => tokio::select! {
                _ = term.recv() => 143,
                _ = intr.recv() => 130,
            },
            (Some(term), None) => {
                term.recv().await;
                143
            }
            (None, Some(intr)) => {
                intr.recv().await;
                130
            }
            (None, None) => {
                let _ = tokio::signal::ctrl_c().await;
                130
            }
        }
    }
}

#[cfg(not(unix))]
struct ShutdownSignals;

#[cfg(not(unix))]
impl ShutdownSignals {
    fn new() -> Self {
        Self
    }

    async fn recv(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }

    async fn recv_forced(&mut self) -> i32 {
        let _ = tokio::signal::ctrl_c().await;
        1
    }
}

/// After graceful shutdown has started, make a second termination signal an
/// immediate operator override.
///
/// Tokio keeps its process-wide Unix signal handler installed after a
/// [`Signal`](tokio::signal::unix::Signal) stream is dropped, so merely leaving
/// [`ShutdownSignals::recv`] does not restore the operating system's default
/// disposition. Move the persistent streams into a task that consumes the next
/// signal and terminates the process explicitly; re-registering here would add
/// another signal-loss window.
fn arm_forced_shutdown_signal(mut signals: ShutdownSignals) {
    tokio::spawn(async move {
        let code = signals.recv_forced().await;
        daemon_enote!("dreamvm daemon: second shutdown signal -- forcing exit");
        dreamvm_bif_erlang::prim_tty::force_restore_tty();
        dreamvm_resources::process_exit::exit(code);
    });
}

/// The scheduler's [`dreamvm_sched::SubstrateQuery`] sender, published by
/// [`drive_scheduler_until_signal`] once the primary scheduler is built.
///
/// The break handler runs on the tokio SIGINT task, which does not own the
/// ProcessState, ResidentStore, code server, or ETS registry (ADR 0014). To render the
/// state-dump info keys it round-trips a `SubstrateQuery::BreakInfo` to the
/// scheduler thread over this sender and blocks on the reply -- the same
/// authoritative-read hatch the global host's liveness reads use (ADR 0015
/// C10). `None` until the scheduler is up (a Ctrl+C during early boot finds no
/// sender and the info keys reprint the menu, never wedging).
static BREAK_QUERY_TX: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::mpsc::Sender<dreamvm_sched::SubstrateQuery>>>,
> = std::sync::OnceLock::new();

/// Publish the scheduler query sender for the break handler. Called once per
/// boot from [`drive_scheduler_until_signal`].
fn set_break_query_sender(tx: std::sync::mpsc::Sender<dreamvm_sched::SubstrateQuery>) {
    let slot = BREAK_QUERY_TX.get_or_init(|| std::sync::Mutex::new(None));
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
}

/// Render a break-menu state dump by round-tripping a query to the scheduler.
/// Returns `None` if no scheduler sender is published yet or the scheduler does
/// not answer within the query bound -- the handler then reprints the menu
/// rather than rendering nothing, so the key is never silently swallowed.
#[cfg(unix)]
fn break_info(kind: dreamvm_sched::BreakInfoKind) -> Option<String> {
    let slot = BREAK_QUERY_TX.get()?;
    let tx = slot.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
    dreamvm_sched::query_break_info(&tx, kind)
}

/// One key read from the break tty: a byte, end-of-input, or the wall-clock
/// bound elapsed (also stands in for a hard read error). See [`read_break_key`].
#[cfg(unix)]
enum BreakKey {
    /// A keystroke byte the break dispatch acts on.
    Byte(u8),
    /// EOF on stdin (Ctrl+D in cooked mode / closed pty): OTP's `sys_get_key`
    /// returns <= 0 -> `erts_exit(0)`.
    Eof,
    /// No key arrived within the bound, or a hard read error. The caller treats
    /// this as `c`ontinue so a wedged terminal cannot strand the VM (OTP blocks
    /// forever here; DREAM bounds it).
    Timeout,
}

/// Read ONE key from the break tty, honouring the O_NONBLOCK reader.
///
/// The tty is in VMIN=1 raw mode, but `tty_init` set O_NONBLOCK on stdin for the
/// async reader, so a `read` may return EAGAIN before the keystroke lands. Poll
/// for readiness with a short backoff, bounded by `deadline` so a wedged terminal
/// cannot hang the handler. Shared by the top-level break menu and the `k`
/// process-killer sub-loop so both honour the exact same read semantics.
#[cfg(unix)]
fn read_break_key(deadline: std::time::Instant) -> BreakKey {
    use rustix::stdio::stdin;
    loop {
        if std::time::Instant::now() >= deadline {
            return BreakKey::Timeout;
        }
        let mut byte = [0u8; 1];
        match rustix::io::read(stdin(), &mut byte) {
            Ok(0) => return BreakKey::Eof,
            Ok(_) => return BreakKey::Byte(byte[0]),
            Err(rustix::io::Errno::AGAIN) | Err(rustix::io::Errno::INTR) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            // Hard read error: treat as continue rather than strand the VM.
            Err(_) => return BreakKey::Timeout,
        }
    }
}

/// Fetch the process-killer listing by round-tripping a query to the scheduler.
/// `None` if no scheduler sender is published yet or it did not answer in the
/// bound -- the `k` sub-loop then just returns to the shell.
#[cfg(unix)]
fn break_process_killer_list() -> Option<Vec<dreamvm_sched::ProcessKillEntry>> {
    let slot = BREAK_QUERY_TX.get()?;
    let tx = slot.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
    dreamvm_sched::query_process_killer_list(&tx)
}

/// Deliver a `kill` exit signal to `pid` by round-tripping a query to the
/// scheduler. `false` if no scheduler sender is published, it did not answer, or
/// the target was already dead.
#[cfg(unix)]
fn break_kill_process(pid: dreamvm_term::Pid) -> bool {
    let Some(slot) = BREAK_QUERY_TX.get() else {
        return false;
    };
    let Some(tx) = slot.lock().unwrap_or_else(|p| p.into_inner()).clone() else {
        return false;
    };
    dreamvm_sched::query_kill_process(&tx, pid)
}

/// Drive the interactive `k` process-killer sub-loop -- DREAM's equivalent of
/// `erts/emulator/beam/break.c::process_killer`.
///
/// OTP prints a "Process Information" header, then walks the process table
/// newest-first and, per process, prints its `print_process_info` block, the
/// `(k)ill (n)ext (r)eturn:` prompt, and reads ONE key: `k` sends a `kill` exit
/// signal (`am_kill` from init) and advances, `n` advances, anything else
/// returns to the shell; EOF exits the VM.
///
/// DREAM cannot run that read on the scheduler thread (the keystrokes arrive
/// here, on the SIGINT/break-handler thread, ADR 0014), so the scheduler hands
/// this handler the whole listing up front (one [`dreamvm_sched::ProcessKillEntry`]
/// per process, each carrying its resolved pid + pre-rendered info block) via a
/// `SubstrateQuery::ProcessKillerList` round-trip, and a `k` keypress routes back
/// through a `SubstrateQuery::KillProcess` for that pid. `\n` is cooked to `\r\n`
/// for the raw tty exactly as the info-key dumps are.
#[cfg(unix)]
fn run_process_killer(write: &dyn Fn(&[u8]), deadline: std::time::Instant) {
    let Some(entries) = break_process_killer_list() else {
        // No scheduler up / no answer: nothing to walk, back to the shell.
        return;
    };
    // OTP header (`erts_printf("\n\nProcess Information\n\n")` + the divider),
    // cooked for the raw tty.
    write(b"\r\n\r\nProcess Information\r\n\r\n");
    write(b"--------------------------------------------------\r\n");
    for entry in entries {
        write(entry.info.replace('\n', "\r\n").as_bytes());
        write(b"(k)ill (n)ext (r)eturn:\r\n");
        match read_break_key(deadline) {
            // `k`: kill the shown process, then advance to the next (OTP's
            // `case 'k': ...; break;` falls out of the switch into the walk).
            BreakKey::Byte(b'k') => {
                let _ = break_kill_process(entry.pid);
            }
            // `n`: advance without killing.
            BreakKey::Byte(b'n') => continue,
            // EOF: OTP `sys_get_key` <= 0 -> `erts_exit(0)`.
            BreakKey::Eof => halt_from_break(0),
            // `r` / any other key / the bound elapsing: OTP `default: return;`
            // -- leave the killer and return to the shell.
            _ => return,
        }
    }
}

/// Render the ERTS `BREAK:` menu, read ONE key, and dispatch it -- DREAM's
/// equivalent of `erts/emulator/beam/break.c::do_break`. OTP routes SIGINT to
/// this handler (not to the shell process); the menu lets the user abort,
/// continue, or inspect the VM.
///
/// Called only in interactive-shell mode (see [`ShutdownSignals::recv`]). The tty
/// is in raw mode (VMIN=1) owned by `user_drv`'s `prim_tty` reader; we set the
/// break-active gate (`prim_tty::set_break_active`) around the read so the BEAM
/// reader yields and does not steal the menu keystroke -- the analogue of OTP
/// blocking thread progress during `do_break`.
///
/// Dispatch (matching OTP `do_break`):
///   `a` / `q` / `*`  -> halt the VM, exit code 0 (abort)
///   `A`              -> halt with crash-dump request (exit code 1 here; a full
///                       crash dump is the documented follow-up)
///   `c`              -> continue: return to the shell
///   `v`              -> print the emulator version, return to the shell
///   `p`/`i`/`l`/`d`/`D`/`k` -> render the live-state dump, return to the shell
///   `\n`             -> reprint nothing, read again (OTP loops on newline)
///   any other key    -> reprint the menu and read again
///
/// `v` (version) is static -- it needs no live VM state, so it renders here in
/// the signal path exactly as OTP's `do_break` does. The state-dump info keys
/// (`p`/`i`/`l`/`d`/`D`/`k`) all walk live VM state (residents, code server,
/// node, ETS) that this handler does not hold: it runs in the SIGINT path with
/// the BEAM scheduler running on its own thread (ADR 0014). They round-trip a
/// [`dreamvm_sched::SubstrateQuery::BreakInfo`] to the scheduler thread over the
/// authoritative-read hatch (the same primitive the global host's liveness
/// reads use, ADR 0015 C10); the scheduler renders the OTP `break.c` layout
/// from DREAM's real tables (`Scheduler::render_break_info`) and replies. The
/// absolute numbers are DREAM-native (heap words, code sizes, table counts) --
/// the `statistics(io)` posture, documented at the renderer. An unrecognised
/// key falls through to OTP's "Invalid option" reprint, so those keys are never
/// silently swallowed -- they reprint the menu rather than acting as code.
#[cfg(unix)]
fn handle_break_signal() {
    use rustix::stdio::stdout;

    // OTP's `do_break` clears the screen below the cursor on a tty (the shell's
    // tab-completion may have written there) then prints the help. We mirror the
    // observed OTP byte stream: leading `\r\n`, `ESC [ J` (clear-to-end), the
    // two help lines with CR-LF endings.
    const MENU: &[u8] = b"\r\n\x1b[JBREAK: (a)bort (A)bort with dump (c)ontinue (p)roc info (i)nfo\r\n       (l)oaded (v)ersion (k)ill (D)b-tables (d)istribution\r\n";

    // Gate the BEAM tty reader for the duration of the menu so it cannot consume
    // the abort keystroke (OTP blocks thread progress; we set a flag the
    // `prim_tty` reader honours).
    dreamvm_bif_erlang::prim_tty::set_break_active(true);

    // Second-Ctrl+C-exits, OTP-faithful. OTP's break runs with the terminal in
    // cooked mode (ISIG on), so a second Ctrl+C delivers SIGINT to the signal
    // dispatcher thread; `break_requested()` sees the flag still set (we are
    // inside `do_break`) and calls `erts_exit(ERTS_INTR_EXIT)`, which maps to
    // `exit(0)`. DREAM reads the break synchronously on this tokio signal task,
    // so the main SIGINT stream cannot observe a second Ctrl+C while we are in
    // the read loop. We mirror OTP with a sibling task: a fresh SIGINT stream
    // (tokio broadcasts a signal to every stream) that exits the moment a second
    // Ctrl+C arrives. It is aborted on the continue path so a later, separate
    // Ctrl+C re-opens the menu instead of exiting. Created AFTER the first
    // Ctrl+C was consumed, so it waits for the NEXT delivery, not the one that
    // opened the menu.
    let second_intr_watch = tokio::runtime::Handle::try_current().ok().map(|h| {
        h.spawn(async {
            use tokio::signal::unix::{SignalKind, signal};
            if let Ok(mut intr) = signal(SignalKind::interrupt()) {
                let _ = intr.recv().await;
                halt_from_break(0);
            }
        })
    });

    let write_all = |bytes: &[u8]| {
        let mut rest = bytes;
        while !rest.is_empty() {
            match rustix::io::write(stdout(), rest) {
                Ok(0) => break,
                Ok(n) => rest = &rest[n..],
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
    };

    write_all(MENU);

    // Read one key at a time and dispatch, bounded so a wedged terminal cannot
    // hang the handler (see `read_break_key`).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let key = match read_break_key(deadline) {
            // No key within the bound / hard read error: behave as `c`ontinue
            // (do not strand the VM). Clear the gate and return to the shell.
            BreakKey::Timeout => break,
            // EOF on stdin: OTP's `sys_get_key` returns <= 0 -> `erts_exit(0)`.
            BreakKey::Eof => halt_from_break(0),
            BreakKey::Byte(key) => key,
        };
        match key {
            // a / q / * -> abort (halt the VM, exit 0).
            b'a' | b'q' | b'*' => halt_from_break(0),
            // Ctrl+D -> exit. OTP runs `do_break` with the terminal reset to
            // its initial COOKED mode (`erts_do_break_handling` ->
            // `tcsetattr(.., erl_sys_initial_tty_mode)`), so Ctrl+D is the
            // canonical VEOF: `read` returns 0, `sys_get_key` returns <= 0,
            // and `do_break` calls `erts_exit(0)`. DREAM reads the break in
            // RAW mode (VMIN=1), so Ctrl+D arrives as the byte 0x04 rather
            // than as EOF; we map it to the same exit so the user-visible
            // behaviour matches (pressing Ctrl+D at the break prompt quits).
            0x04 => halt_from_break(0),
            // A -> abort with crash dump. A full dump is a follow-up; halt
            // with a non-zero code so the abort-with-dump request is visible.
            b'A' => {
                write_all(b"Crash dump requested by user\r\n");
                halt_from_break(1);
            }
            // c -> continue: return to the shell.
            b'c' => break,
            // m -> return to the shell with no output. A hidden key: OTP
            // `do_break`'s `case 'm': return;` accepts it silently (it is not
            // listed in the menu helpstring). Without this arm DREAM would
            // reject `m` as "Invalid option", diverging from OTP.
            b'm' => break,
            // v -> emulator version. OTP `do_break` prints
            // `Erlang (BEAM) emulator version <ERTS_VSN>\n` (EMULATOR="BEAM",
            // ERLANG_VERSION = the ERTS version = `system_info(version)`) and
            // `return;`s to the shell. We source the version from the same
            // single point as `system_info(version)` so the two never drift.
            b'v' => {
                write_all(
                    format!(
                        "Erlang (BEAM) emulator version {}\n",
                        dreamvm_interp::pinned_erts_version()
                    )
                    .as_bytes(),
                );
                break;
            }
            // k -> interactive process killer. OTP `do_break`'s `case 'k':
            // process_killer(); return;` drives a per-process `(k)ill (n)ext
            // (r)eturn:` navigation and returns to the shell. DREAM drives the
            // same sub-loop here over the tty, routing each kill back to the
            // scheduler (see `run_process_killer`), then returns to the shell.
            b'k' => {
                run_process_killer(&write_all, deadline);
                break;
            }
            // State-dump info keys. OTP `do_break` renders each from live VM
            // state and `return;`s to the shell. DREAM cannot read the live
            // tables on this SIGINT thread (ADR 0014), so it round-trips a
            // `SubstrateQuery::BreakInfo` to the scheduler (see `break_info`)
            // and writes the rendered dump, cooking `\n` -> `\r\n` for the
            // raw tty. A `None` result (no scheduler up yet / it did not
            // answer in the bound) falls back to reprinting the menu so the
            // key is never silently swallowed.
            // `o` (port info) is a hidden key like `m`: accepted by
            // `do_break` (`case 'o': port_info(...); return;`) but not shown
            // in the helpstring.
            key @ (b'p' | b'i' | b'l' | b'd' | b'D' | b'o') => {
                use dreamvm_sched::BreakInfoKind;
                let kind = match key {
                    b'p' => BreakInfoKind::ProcInfo,
                    b'i' => BreakInfoKind::SystemInfo,
                    b'l' => BreakInfoKind::Loaded,
                    b'd' => BreakInfoKind::Distribution,
                    b'D' => BreakInfoKind::DbTables,
                    // The outer pattern restricts `key` to the info keys above
                    // plus `o` (port info).
                    _ => BreakInfoKind::PortInfo,
                };
                match break_info(kind) {
                    Some(text) => {
                        write_all(text.replace('\n', "\r\n").as_bytes());
                        break;
                    }
                    None => {
                        write_all(MENU);
                    }
                }
            }
            // newline: OTP loops without reprinting.
            b'\n' | b'\r' => continue,
            // Anything else: OTP reprints "Invalid option" + the menu.
            other => {
                let msg = format!(
                    "Invalid option '{}'. Please enter one of the following:\r\n",
                    other as char
                );
                write_all(msg.as_bytes());
                write_all(MENU);
            }
        }
    }

    // Continue path: stop watching for a second Ctrl+C (a later, independent
    // Ctrl+C must re-open the menu, not exit) and release the reader gate so the
    // shell resumes normally.
    if let Some(watch) = second_intr_watch {
        watch.abort();
    }
    dreamvm_bif_erlang::prim_tty::set_break_active(false);
}

/// Halt the VM from the break handler. Clears the break gate, then exits the
/// process with `code` -- OTP's `do_break` calls `erts_exit`, which terminates
/// the emulator immediately (no orderly app drain; the user asked to abort).
#[cfg(unix)]
fn halt_from_break(code: i32) -> ! {
    dreamvm_bif_erlang::prim_tty::set_break_active(false);
    // OTP's `do_break` resets the terminal to its initial cooked mode before
    // `erts_exit`. `process::exit` skips `ShellState`'s Drop, so restore the
    // tty explicitly here (our `sys_tty_reset`) -- otherwise abort/Ctrl+D/EOF
    // from the break menu strand the terminal in raw mode.
    dreamvm_bif_erlang::prim_tty::force_restore_tty();
    dreamvm_resources::process_exit::exit(code);
}
// ---------------------------------------------------------------------------
// OOM (allocator error) hook
// ---------------------------------------------------------------------------

/// Process-global crashdump path snapshot for the OOM hook.
///
/// `std::alloc::set_alloc_error_hook` takes a bare `fn(Layout)` -- no
/// closure captures. We store the crashdump path and dump-seconds cap in
/// process-global statics so the hook can read them without capturing env.
///
/// `OnceLock` ensures the path is written exactly once at daemon startup and
/// is readable from the hook without a lock (after the first `get` succeeds).
/// A `None` result means "no explicit path configured; fall back to the
/// `ERL_CRASH_DUMP` env / default `erl_crash.dump`".
///
/// OTP reference: `erts/emulator/beam/erl_alloc.c::erts_alloc_error` writes
/// to the crashdump path on allocation failure.
static OOM_CRASHDUMP_PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Dump-seconds cap for the OOM hook (seconds; 0 = no cap).
static OOM_DUMP_SECONDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Crashdump format for the OOM hook: 0 = Both, 1 = Cbor, 2 = Text.
/// Matches the discriminants of [`dreamvm_config::CrashdumpFormat`].
static OOM_DUMP_FORMAT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// VM-owned state made available to the process-wide panic hook after the
/// scheduler has been constructed.
#[derive(Default)]
struct PanicCapture {
    logging_backend: std::sync::OnceLock<Arc<dreamvm_logging::Backend>>,
    crashdump: std::sync::OnceLock<dreamvm_sched::CrashDumpHandle>,
}

/// Install the allocator error hook that writes a crashdump before OOM abort.
///
/// # Stability gap
///
/// `std::alloc::set_alloc_error_hook` is tracked by Rust issue #51245 and
/// remains UNSTABLE as of Rust 1.92. This function conditionally compiles the
/// hook body behind `#[cfg(feature = "oom-hook")]`. Without the feature (the
/// stable default), this function is a no-op: OOM kills the process with the
/// standard "memory allocation of N bytes failed" message and no crashdump.
///
/// To enable the hook, add `oom-hook` to the feature set and compile with a
/// toolchain that has `#![feature(alloc_error_hook)]` available (nightly, or
/// stable once the feature lands).
///
/// See `docs/process/backlog.md` (`OOM`) for the recorded gap.
fn install_oom_hook(
    path: Option<&std::path::Path>,
    dump_seconds: Option<u64>,
    format: dreamvm_config::CrashdumpFormat,
) {
    // Store the path (written once; OnceLock ignores subsequent set calls if
    // already initialised, which is the safe behaviour in tests that call this
    // function multiple times).
    if let Some(p) = path {
        let _ = OOM_CRASHDUMP_PATH.set(p.to_string_lossy().into_owned());
    }
    if let Some(s) = dump_seconds {
        OOM_DUMP_SECONDS.store(s, std::sync::atomic::Ordering::Release);
    }
    // Encode the format as a u8: 0 = Both, 1 = Cbor, 2 = Text.
    let fmt_byte: u8 = match format {
        dreamvm_config::CrashdumpFormat::Both => 0,
        dreamvm_config::CrashdumpFormat::Cbor => 1,
        dreamvm_config::CrashdumpFormat::Text => 2,
    };
    OOM_DUMP_FORMAT.store(fmt_byte, std::sync::atomic::Ordering::Release);

    #[cfg(feature = "oom-hook")]
    {
        std::alloc::set_alloc_error_hook(oom_hook_fn);
    }

    #[cfg(not(feature = "oom-hook"))]
    {
        // Stable Rust: the hook API is unstable. Log a note at trace level so
        // a curious operator can see the gap without alarming normal deployments.
        tracing::trace!(
            "OOM crashdump hook not installed (requires `oom-hook` feature + nightly Rust \
             or stable once rust-lang/rust#51245 lands); OOM will abort without a crashdump"
        );
    }
}

/// The bare-function OOM hook body.
///
/// Called by the allocator on allocation failure BEFORE abort(). Must not
/// assume the heap is usable; best-effort write to stderr and crashdump.
///
/// Only compiled when the `oom-hook` feature is enabled (requires the
/// `alloc_error_hook` nightly feature).
#[cfg(feature = "oom-hook")]
fn oom_hook_fn(layout: std::alloc::Layout) {
    use std::io::Write;
    // Best-effort stderr write. `write!` to stderr does not allocate for
    // short literal formats; the format string is a fixed byte slice.
    let _ = write!(
        std::io::stderr(),
        "dreamvm daemon: VM aborted: out of memory; \
         layout=size:{} align:{}\n",
        layout.size(),
        layout.align()
    );

    // Read the path from the process-global OnceLock (written once at startup).
    let path: Option<&std::path::Path> = OOM_CRASHDUMP_PATH
        .get()
        .map(|s| std::path::Path::new(s.as_str()));
    let dump_seconds_raw = OOM_DUMP_SECONDS.load(std::sync::atomic::Ordering::Acquire);
    let dump_seconds = if dump_seconds_raw == 0 {
        None
    } else {
        Some(dump_seconds_raw)
    };
    let dump_format = match OOM_DUMP_FORMAT.load(std::sync::atomic::Ordering::Acquire) {
        1 => dreamvm_config::CrashdumpFormat::Cbor,
        2 => dreamvm_config::CrashdumpFormat::Text,
        _ => dreamvm_config::CrashdumpFormat::Both,
    };

    // Best-effort crashdump (ring-buffer only; scheduler/node not accessible).
    write_crashdump_now(
        "VM aborted: out of memory",
        None, // cooperative capture may allocate and is not OOM-safe
        None, // node not safely accessible from OOM hook
        None, // no allocation-safe VM backend handle is available here
        path,
        dump_seconds,
        dump_format,
    );

    // Panic: this triggers the existing panic hook (which also writes a
    // crashdump) and propagates to abort(). std calls abort() after the
    // hook regardless of whether it panics or returns.
    panic!(
        "VM aborted: out of memory (size={}, align={})",
        layout.size(),
        layout.align()
    );
}

// ---------------------------------------------------------------------------
// Crashdump capture helper
// ---------------------------------------------------------------------------

/// The daemon panic hook's P6 / P5 gate, factored out so it is unit-testable.
///
/// Returns `None` when the panic is about to be caught + isolated by a
/// synchronous native dispatch `catch_unwind` -- a `#[bif]` body or
/// `RustProcessHost::drive`, which hold a `dreamvm_resources::CaughtDispatch`
/// guard on the panicking thread. The hook then does nothing: no crash dump, no
/// stderr banner, no tty reset. This is P6: a caught + isolated panic must not
/// overwrite the crash dump or spam a PANIC banner meant for a genuine VM crash.
///
/// Returns `Some(reason)` for a genuine uncaught crash. On that real-crash path a
/// backtrace is *force*-captured (P5, `dreamvm_logging::capture_crash_backtrace`
/// gated on `!in_caught_dispatch()`, which is always `true` here) and appended to
/// the reason, so the operator gets a stack trace in the dump and on stderr.
///
/// The production hook and its test both call this, so the test exercises the
/// real gate rather than a copy.
fn daemon_crash_reason(payload: &str) -> Option<String> {
    // P6.
    if dreamvm_resources::in_caught_dispatch() {
        return None;
    }
    // P5: force a backtrace only on the genuine crash path.
    let reason =
        match dreamvm_logging::capture_crash_backtrace(!dreamvm_resources::in_caught_dispatch()) {
            Some(backtrace) => format!("Rust panic: {payload}\n{backtrace}"),
            None => format!("Rust panic: {payload}"),
        };
    Some(reason)
}

/// Return OTP's `Calling Thread` label for the thread performing capture.
///
/// DREAM's runtime owners name scheduler threads consistently. Translate those
/// names to OTP's `scheduler:N` form and retain any other host thread name as
/// observed. An unnamed thread falls back to Rust's real thread id rather than
/// pretending the primary scheduler caused the dump.
fn crashdump_calling_thread() -> String {
    let current = std::thread::current();
    match current.name() {
        Some("dreamvm-scheduler") => "scheduler:1".to_string(),
        Some(name) => name
            .strip_prefix("dreamvm-scheduler-")
            .and_then(|suffix| suffix.parse::<u32>().ok())
            .filter(|id| *id > 0)
            .map(|id| format!("scheduler:{id}"))
            .unwrap_or_else(|| name.to_string()),
        None => format!("{:?}", current.id()),
    }
}

/// Write a crashdump to the path resolved from `ERL_CRASH_DUMP` / `dream.toml
/// [crashdump] path` / the default `erl_crash.dump`.
///
/// Called from:
/// - The SIGUSR1 handler (live-diagnosis dump without stopping the VM).
/// - The panic hook (dump-on-Rust-panic).
///
/// The `slogan` describes the reason (e.g. `"Received SIGUSR1"`,
/// `"Rust panic"`). The cooperative `crashdump_handle` is optional because a
/// very early fault may happen before VM construction. The `node` argument is
/// also optional: a None means distribution state is unavailable.
///
/// `format` controls which file(s) are written:
///
/// - [`CrashdumpFormat::Cbor`]: write only the DREAM CBOR dump at `path`.
/// - [`CrashdumpFormat::Text`]: write only the OTP-compatible text dump at
///   `erl_crash.dump` (same directory as `path`, or cwd for the default).
///   The text file name is always `erl_crash.dump`; `crashdump_viewer`
///   expects this name by convention.
/// - [`CrashdumpFormat::Both`] (the default): write both side-by-side.
///
/// `erl_crash_dump_seconds` caps the write budget. `0` means uncapped
/// (the OTP default is 30 seconds; `0` in DREAM's env-rung means "no cap"
/// per OTP's `ERL_CRASH_DUMP_SECONDS=0` -> infinite). When `> 0`, the write
/// is abandoned after that many seconds (a hard truncation like OTP's
/// SIGALRM approach) -- implemented here as a blocking write within a
/// tokio-free context, so we use a `std::time` deadline check between
/// operations rather than a signal-based alarm.
///
/// # Safety
///
/// This is not invoked from an OS signal handler directly. SIGUSR1 is converted
/// into a Tokio task wakeup first; panic capture calls it on the panicking
/// thread. Capture and encoding allocate, so the allocator-error hook retains
/// its smaller ring-only path.
pub fn write_crashdump_now(
    slogan: &str,
    crashdump_handle: Option<&dreamvm_sched::CrashDumpHandle>,
    node: Option<&dreamvm_node::DreamNode>,
    logging_backend: Option<&dreamvm_logging::Backend>,
    crashdump_path: Option<&std::path::Path>,
    erl_crash_dump_seconds: Option<u64>,
    format: dreamvm_config::CrashdumpFormat,
) {
    let deadline = erl_crash_dump_seconds.and_then(|s| {
        if s == 0 {
            None
        } else {
            Some(std::time::Instant::now() + std::time::Duration::from_secs(s))
        }
    });

    // Resolve the requested output path: env rung beats dream.toml rung beats
    // the OTP-compatible default.
    let requested_path: std::path::PathBuf = std::env::var("ERL_CRASH_DUMP")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| crashdump_path.map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("erl_crash.dump"));

    // Derive the OTP text path: always named `erl_crash.dump` in the same
    // directory as the requested file. In `Both` mode, disambiguate a requested
    // `erl_crash.dump` path by adding `.cbor` to the CBOR file. Without this,
    // the second write silently overwrites the text dump produced by the first.
    let text_path: std::path::PathBuf = requested_path
        .parent()
        .map(|dir| dir.join("erl_crash.dump"))
        .unwrap_or_else(|| std::path::PathBuf::from("erl_crash.dump"));
    let cbor_path = if format.write_text() && format.write_cbor() && requested_path == text_path {
        let mut name = requested_path.as_os_str().to_os_string();
        name.push(".cbor");
        std::path::PathBuf::from(name)
    } else {
        requested_path
    };

    // Timestamp (ISO-8601-ish; no external time crate needed).
    let created = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("{secs}")
    };

    let mut dump = dreamvm_logging::CrashDump::new(
        slogan,
        created,
        format!("DREAM {} [dream-vm] [64-bit]", env!("CARGO_PKG_VERSION")),
    );
    dump.triggering_thread = Some(crashdump_calling_thread());

    // Recent logs belong to the explicitly selected VM. A host-only crash
    // before scheduler construction has no VM ring to capture.
    if let Some(backend) = logging_backend {
        dump.capture_recent_log_from(backend);
    }

    // Native build manifest (E3 crash forensics): fold dreamvm:build_info/0 into
    // the dump so the fault report is self-describing about its native surface.
    // The registry lives at layer 5 and is reachable here (not from
    // dreamvm-logging), so the section is populated at the capture site like
    // every other. A plain downloadable binary reports `generated => false`.
    dump.build_info = Some(match dreamvm_resources::build_info() {
        Some(bi) => dreamvm_logging::crashdump::BuildInfoSection {
            generated: true,
            runtime_profile: Some(bi.runtime_profile.clone()),
            otp_archive_sha256: bi.otp_archive_sha256.clone(),
            elixir_archive_sha256: bi.elixir_archive_sha256.clone(),
            rust_target: Some(bi.rust_target.clone()),
            manifest_sha256: Some(bi.manifest_sha256.clone()),
            lockfile_sha256: Some(bi.lockfile_sha256.clone()),
            applications: bi
                .applications
                .iter()
                .map(
                    |application| dreamvm_logging::crashdump::ApplicationBuildEntry {
                        name: application.name.clone(),
                        version: application.version.clone(),
                        sha256: application.sha256.clone(),
                    },
                )
                .collect(),
            application_bundle_sha256: bi.application_bundle_sha256.clone(),
            natives: bi
                .natives
                .iter()
                .map(|nc| dreamvm_logging::crashdump::NativeCrateEntry {
                    name: nc.name.clone(),
                    source: nc.source.clone(),
                    rustler_shim: nc.rustler_shim,
                })
                .collect(),
        },
        None => dreamvm_logging::crashdump::BuildInfoSection {
            generated: false,
            runtime_profile: None,
            otp_archive_sha256: None,
            elixir_archive_sha256: None,
            rust_target: None,
            manifest_sha256: None,
            lockfile_sha256: None,
            applications: Vec::new(),
            application_bundle_sha256: None,
            natives: Vec::new(),
        },
    });

    // Check deadline before heavier introspection.
    if deadline
        .map(|d| std::time::Instant::now() >= d)
        .unwrap_or(false)
    {
        eprintln!("dreamvm: ERL_CRASH_DUMP_SECONDS budget expired before process snapshot");
    } else if let Some(handle) = crashdump_handle {
        let faulting_scheduler = dump
            .triggering_thread
            .as_deref()
            .and_then(|thread| thread.strip_prefix("scheduler:"))
            .and_then(|id| id.parse().ok());
        handle.fill_crashdump(&mut dump, deadline, faulting_scheduler);
    }

    // Node / distribution section.
    if deadline
        .map(|d| std::time::Instant::now() >= d)
        .unwrap_or(false)
    {
        eprintln!("dreamvm: ERL_CRASH_DUMP_SECONDS budget expired before node snapshot");
    } else if let Some(n) = node {
        let (name, creation, peers) = n.node_crashdump_info();
        dump.node = Some(dreamvm_logging::crashdump::NodeInfo {
            name,
            creation,
            peers: peers
                .into_iter()
                .map(
                    |(pname, vis, pcreation)| dreamvm_logging::crashdump::PeerInfo {
                        name: pname,
                        visibility: vis,
                        creation: pcreation,
                    },
                )
                .collect(),
        });
    }

    // --- OTP text emit ---
    // In `Both` mode the paths above are guaranteed to be distinct.
    if format.write_text() {
        match std::fs::File::create(&text_path) {
            Ok(file) => {
                let mut w = std::io::BufWriter::new(file);
                match dreamvm_logging::emit_text(&dump, &mut w) {
                    Ok(()) => eprintln!(
                        "dreamvm: OTP text crashdump written to {}",
                        text_path.display()
                    ),
                    Err(e) => eprintln!("dreamvm: OTP text crashdump write failed: {e}"),
                }
            }
            Err(e) => eprintln!(
                "dreamvm: cannot create OTP text crashdump {}: {e}",
                text_path.display()
            ),
        }
    }

    // --- CBOR emit ---
    if format.write_cbor() {
        let file = match std::fs::File::create(&cbor_path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!(
                    "dreamvm: cannot create CBOR crashdump {}: {e}",
                    cbor_path.display()
                );
                return;
            }
        };
        match dreamvm_logging::write_crashdump(&dump, std::io::BufWriter::new(file)) {
            Ok(()) => eprintln!(
                "dreamvm: CBOR crashdump written to {} ({} processes, {} ETS tables)",
                cbor_path.display(),
                dump.processes.len(),
                dump.ets_tables.len()
            ),
            Err(e) => eprintln!("dreamvm: CBOR crashdump write failed: {e}"),
        }
    }
}

// ---------------------------------------------------------------------------
// SIGUSR1 / SIGUSR2 / SIGHUP signal handling
// ---------------------------------------------------------------------------

/// Reopen stderr (fd 2) on the same path it currently points to.
///
/// This is the SIGHUP log-fd reopen operation for the "rename-and-create"
/// logrotate strategy. When logrotate renames `/var/log/dream.log` and creates
/// a fresh file at the same path, the daemon's open fd 2 still refers to the
/// renamed (old) inode. On SIGHUP the daemon must:
///
/// 1. Resolve the current path of fd 2 via `/proc/self/fd/2` (Linux).
/// 2. Open that path afresh (`O_WRONLY | O_CREAT | O_APPEND`).
/// 3. `dup2(2)` the new fd onto fd 2 so every existing `eprintln!` /
///    `tracing` write goes to the new inode without any subscriber rebuild.
///
/// ## Platform behaviour
///
/// - **Linux**: full fd reopen via `/proc/self/fd/2` symlink resolution +
///   `rustix::stdio::dup2_stderr`. Returns `Ok(true)` on success.
/// - **Other Unix**: flush-only (the `/proc` symlink is Linux-specific).
///   Returns `Ok(false)` to signal that the reopen was not performed.
///
/// ## Fallbacks
///
/// - fd 2 is a terminal or pipe (not a file): flush-only, returns `Ok(false)`.
/// - The resolved path cannot be opened (e.g. logrotate has not yet created
///   the new file): returns `Err(e)` -- the caller logs the error and
///   continues; the old fd remains open and the daemon keeps writing to the
///   renamed file until the next SIGHUP.
///
/// ## OTP comparison
///
/// OTP does not have an equivalent -- `logger_disk_log_h` implements its own
/// in-process rotation. This is a DREAM-side operator UX feature for standard
/// Unix logrotate deployments.
#[cfg(unix)]
fn reopen_stderr_log_fd() -> std::io::Result<bool> {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::stdio::dup2_stderr;

    // Resolve the current path of fd 2 via /proc/self/fd/2 (Linux only).
    #[cfg(target_os = "linux")]
    let log_path = {
        let link = std::fs::read_link("/proc/self/fd/2")?;
        // /proc/self/fd/2 points to "socket:[12345]" or "pipe:[12345]" for
        // non-file fds. Only proceed if the path looks like an absolute file.
        if !link.is_absolute() {
            return Ok(false);
        }
        // Also skip if the path starts with "socket:" or "pipe:" (non-file).
        let s = link.to_string_lossy();
        if s.starts_with("socket:") || s.starts_with("pipe:") || s.starts_with("anon_inode:") {
            return Ok(false);
        }
        link
    };
    #[cfg(not(target_os = "linux"))]
    {
        // /proc/self/fd/2 is Linux-specific; other Unix platforms fall through
        // to flush-only. (macOS has /dev/fd/2 but it aliases stdin/stdout/stderr
        // and cannot be used to resolve the underlying path.)
        return Ok(false);
    }

    // Flush stderr before swapping the fd so any buffered output lands on the
    // old file, not lost.
    {
        use std::io::Write as _;
        let _ = std::io::stderr().flush();
    }

    // Open the new file at the resolved path. logrotate has already created
    // the fresh file at this point (it runs `create` before sending SIGHUP).
    let new_fd = open(
        log_path.as_os_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
        Mode::from_raw_mode(0o644),
    )?;

    // dup2 the new fd onto fd 2. After this call, fd 2 refers to the new
    // inode. The old fd (new_fd) is dropped here, closing it -- the kernel
    // keeps the new inode open via fd 2.
    dup2_stderr(new_fd).map_err(std::io::Error::from)?;

    Ok(true)
}

/// Install OS-level signal handlers for the daemon's lifetime.
///
/// Called once after the scheduler is up but before the drive loop. Spawns
/// background tokio tasks that handle:
///
/// - **SIGUSR1** -- write a crashdump to `$ERL_CRASH_DUMP` without stopping
///   the VM. Each scheduler contributes from an ownership-safe slot boundary.
///   The capture is best-effort rather than stop-the-world: a scheduler that
///   cannot respond before the deadline is omitted.
///
/// - **SIGUSR2** -- the `heart` binary uses SIGUSR2 for VM communication
///   (`erts/emulator/sys/unix/sys.c`, `os_signal_handler`: sets
///   `SIGFLG_USR2`). DREAM has no `heart` support, so the signal is logged
///   and ignored. Installing a no-op handler rather than leaving the default
///   disposition keeps SIGUSR2 from terminating the process.
///
/// - **SIGHUP** -- `logrotate postrotate` sends SIGHUP to ask the process to
///   reopen its log file. DREAM implements full fd reopen for the common
///   "rename-and-create" rotation strategy: on SIGHUP the daemon resolves
///   the current path of fd 2 via `/proc/self/fd/2`, opens a fresh fd on
///   that path, and `dup2`s it onto fd 2 so all existing writers see the
///   new inode with no subscriber rebuild. See [`reopen_stderr_log_fd`] for
///   details. `copytruncate` and systemd journal remain supported too.
#[cfg(unix)]
pub fn install_signal_handlers(
    crashdump_path: Option<std::path::PathBuf>,
    erl_crash_dump_seconds: Option<u64>,
    crashdump_format: dreamvm_config::CrashdumpFormat,
    logging_backend: Arc<dreamvm_logging::Backend>,
    crashdump_handle: dreamvm_sched::CrashDumpHandle,
) {
    use tokio::signal::unix::{SignalKind, signal};

    // SIGUSR1: live crashdump without stopping.
    let path_usr1 = crashdump_path.clone();
    let secs_usr1 = erl_crash_dump_seconds;
    tokio::spawn(async move {
        let mut stream = match signal(SignalKind::user_defined1()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGUSR1 handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            tracing::info!("SIGUSR1 received -- writing crashdump (no VM stop)");
            // Scheduler-local sections are requested through the cooperative
            // owner lane. Shared registries are read without waiting on their
            // locks, so live diagnosis cannot wedge the VM.
            write_crashdump_now(
                "Received SIGUSR1",
                Some(&crashdump_handle),
                None, // node similarly
                Some(&logging_backend),
                path_usr1.as_deref(),
                secs_usr1,
                crashdump_format,
            );
        }
    });

    // SIGUSR2: heart protocol noop.
    tokio::spawn(async move {
        let mut stream = match signal(SignalKind::user_defined2()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGUSR2 handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            // OTP uses SIGUSR2 for the heart keep-alive protocol
            // (erts/emulator/sys/unix/sys.c: SIGFLG_USR2 -> heart_cmd).
            // DREAM does not implement heart(1) yet; log and ignore.
            // TODO(v0.6): wire the heart protocol when heart support lands.
            tracing::info!(
                "SIGUSR2 received (heart protocol signal) -- \
                 heart is not supported, ignoring"
            );
        }
    });

    // SIGHUP: log-file fd reopen for logrotate rename-and-create.
    tokio::spawn(async move {
        let mut stream = match signal(SignalKind::hangup()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGHUP handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            // Full fd reopen for the "rename-and-create" logrotate strategy:
            // logrotate renames the old log file and creates a fresh one at
            // the same path, then sends SIGHUP. reopen_stderr_log_fd() resolves
            // the path of fd 2 via /proc/self/fd/2, opens the new file, and
            // dup2s it onto fd 2 so tracing/eprintln! writes go to the new
            // inode immediately. copytruncate and systemd journal are also
            // supported (no reopen needed for either).
            match reopen_stderr_log_fd() {
                Ok(true) => {
                    tracing::info!(
                        "SIGHUP received -- stderr fd reopened on new log file \
                         (rename-and-create logrotate)"
                    );
                }
                Ok(false) => {
                    // fd 2 is not a regular file (terminal, pipe, socket) or we
                    // are not on Linux: flush only.
                    let _ = {
                        use std::io::Write as _;
                        std::io::stderr().flush()
                    };
                    tracing::info!(
                        "SIGHUP received -- stderr flushed; \
                         fd reopen skipped (fd 2 is not a named file, \
                         or not on Linux)"
                    );
                }
                Err(e) => {
                    // Reopen failed (e.g. logrotate's new file not yet
                    // created, permissions changed). Keep the old fd open
                    // and warn; the daemon continues writing to the renamed
                    // file until the next SIGHUP.
                    tracing::warn!(
                        "SIGHUP received -- stderr fd reopen failed: {e}; \
                         continuing on old fd"
                    );
                }
            }
        }
    });
}

/// No-op stub on non-unix platforms.
#[cfg(not(unix))]
pub fn install_signal_handlers(
    _crashdump_path: Option<std::path::PathBuf>,
    _erl_crash_dump_seconds: Option<u64>,
    _crashdump_format: dreamvm_config::CrashdumpFormat,
    _logging_backend: Arc<dreamvm_logging::Backend>,
    _crashdump_handle: dreamvm_sched::CrashDumpHandle,
) {
}

// ---------------------------------------------------------------------------
// sd_notify / NOTIFY_SOCKET readiness signal
// ---------------------------------------------------------------------------

/// Send a single `sd_notify(3)` datagram to the Unix socket named by
/// `socket_path` (the resolved value of `$NOTIFY_SOCKET`).
///
/// Returns silently on success or transport error (no-op semantics: a daemon
/// not running under systemd must never fail to start or stop because
/// `sd_notify` could not connect).
///
/// This is the shared low-level send primitive; callers resolve the socket
/// path from `$NOTIFY_SOCKET` and dispatch the right payload (`READY=1\n`,
/// `STOPPING=1\n`, etc.).
///
/// # Why a helper (not inlined)
///
/// Extracting the send step makes the protocol layer unit-testable without
/// unsafe env-var manipulation: tests pass a known socket path directly,
/// avoiding the Rust 2024 `unsafe { set_var }` requirement.
#[cfg(unix)]
fn sd_notify_send(socket_path: &str, payload: &[u8], label: &str) {
    use std::os::unix::net::UnixDatagram;

    let sock = match UnixDatagram::unbound() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("sd_notify: cannot create Unix datagram socket: {e}");
            return;
        }
    };
    let result = if let Some(name) = socket_path.strip_prefix('@') {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;

            std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
                .and_then(|address| sock.send_to_addr(payload, &address))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = name;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "abstract Unix sockets are only available on Linux",
            ))
        }
    } else {
        sock.send_to(payload, socket_path)
    };

    match result {
        Ok(_) => tracing::info!("sd_notify: {label} sent to {socket_path}"),
        Err(e) => tracing::warn!("sd_notify: send to {socket_path} failed: {e}"),
    }
}

/// Emit `READY=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
///
/// Called once after OTP boot completes and all start_apps have started.
/// Required for `Type=notify` systemd units. The HTTP readiness probe changes
/// state at the same point through its own [`ReadyFlag`].
///
/// If `NOTIFY_SOCKET` is unset or the send fails, the call is a silent no-op
/// (a daemon not running under systemd must not fail to start because
/// `sd_notify` could not connect).
///
/// ## Wire protocol
///
/// `sd_notify(3)` sends a datagram to the Unix socket path in
/// `NOTIFY_SOCKET`. The payload is a newline-separated list of variable
/// assignments. `READY=1` tells systemd the service is fully initialised.
///
/// We implement this directly (no external `sd-notify` crate) to keep the
/// dep surface minimal: it is 10 lines of stdlib code.
///
/// ## Reference
///
/// `man 3 sd_notify` (systemd.io) -- the `READY=1` notification.
pub fn sd_notify_ready() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var("NOTIFY_SOCKET") {
            Ok(p) if !p.is_empty() => p,
            _ => return, // not under systemd
        };
        sd_notify_send(&socket_path, b"READY=1\n", "READY=1");
    }
    #[cfg(not(unix))]
    {
        // No NOTIFY_SOCKET on non-unix; silent no-op.
    }
}

/// Emit `STOPPING=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
///
/// Called when the daemon begins its graceful shutdown sequence, before the
/// `-shutdown_time` grace period starts.  Required by `Type=notify` systemd
/// units so systemd records the pre-stop state and can enforce its own
/// `TimeoutStopSec`.
///
/// If `NOTIFY_SOCKET` is unset or the send fails, the call is a silent no-op
/// (a daemon not running under systemd must not fail to shut down because
/// `sd_notify` could not connect).
///
/// ## Reference
///
/// `man 3 sd_notify` (systemd.io) -- the `STOPPING=1` notification.
/// `man 5 systemd.service` -- `Type=notify` + `TimeoutStopSec`.
pub fn sd_notify_stopping() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var("NOTIFY_SOCKET") {
            Ok(p) if !p.is_empty() => p,
            _ => return, // not under systemd
        };
        sd_notify_send(&socket_path, b"STOPPING=1\n", "STOPPING=1");
    }
    #[cfg(not(unix))]
    {
        // No NOTIFY_SOCKET on non-unix; silent no-op.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_distribution::PeerVerifyMode;

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn forced_sibling_stop_seals_the_vm_domain_before_worker_drop() {
        use dreamvm_term::{TermPublicationPhase, VmIdentityRuntimeOwner};
        use std::sync::atomic::{AtomicBool, Ordering};

        let set = dreamvm_sched::SchedulerSet::build(
            Scheduler::new(
                dreamvm_atom_table::AtomTable::default(),
                dreamvm_bif_erlang::BifTable::new(),
            ),
            3,
        );
        let retained_environment = set.primary().arc_environment();
        let identity = set.primary().vm_identity_domain().clone();
        let retained_identity_owner = VmIdentityRuntimeOwner::new(identity.clone());
        let mut schedulers = set.into_schedulers();
        let primary = schedulers.remove(0);
        let observing_sibling = schedulers.remove(0);
        let remaining_sibling = schedulers.remove(0);
        assert!(schedulers.is_empty());

        // Prove sibling lease admission works before the race. The replacement
        // then retires, leaving exactly the three scheduler-set leases live.
        drop(remaining_sibling.new_sibling(dreamvm_sched::SchedulerId(4)));
        let open = retained_environment.term_domain_lifecycle_snapshot();
        assert_eq!(open.phase, TermPublicationPhase::Open);
        assert_eq!(open.leases_acquired, 4);
        assert_eq!(open.leases_released, 1);
        assert_eq!(open.active_leases, 3);

        // Reproduce the old stop-first ordering deterministically: the signal
        // has requested teardown, but the deadline publisher sets stop before
        // this responsive sibling reaches another scheduler slot.
        let begin_teardown = AtomicBool::new(true);
        let stop = std::sync::Arc::new(AtomicBool::new(true));
        assert!(begin_teardown.load(Ordering::Relaxed));
        let observer_stop = std::sync::Arc::clone(&stop);
        let (sealed_tx, sealed_rx) = std::sync::mpsc::sync_channel(0);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(0);
        let observer = std::thread::spawn(move || {
            assert!(forced_scheduler_stop_requested(
                &observer_stop,
                &observing_sibling
            ));
            sealed_tx
                .send(())
                .expect("publish sibling seal observation");
            release_rx.recv().expect("release observing sibling");
            drop(observing_sibling);
        });
        sealed_rx.recv().expect("observe sibling seal");

        let closing = retained_environment.term_domain_lifecycle_snapshot();
        assert_eq!(closing.phase, TermPublicationPhase::Closing);
        assert_eq!(closing.close_transitions, 1);
        assert_eq!(closing.leases_acquired, 4);
        assert_eq!(closing.leases_released, 1);
        assert_eq!(closing.active_leases, 3);
        assert_eq!(closing.terminalizations, 0);

        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            remaining_sibling.new_sibling(dreamvm_sched::SchedulerId(4))
        }));
        let rejection = match rejected {
            Ok(_) => panic!("forced-stop observation must seal fresh scheduler lease admission"),
            Err(rejection) => rejection,
        };
        let message = rejection
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| rejection.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic");
        assert!(
            message.contains("scheduler siblings are constructed only while the VM domain is open"),
            "term-domain admission must reject the post-seal sibling: {message}"
        );
        let after_rejection = retained_environment.term_domain_lifecycle_snapshot();
        assert_eq!(after_rejection.phase, TermPublicationPhase::Closing);
        assert_eq!(after_rejection.leases_acquired, 4);
        assert_eq!(after_rejection.leases_released, 1);
        assert_eq!(after_rejection.active_leases, 3);

        release_tx.send(()).expect("release observing sibling");
        observer.join().expect("observing sibling joins");
        let after_observer_drop = retained_environment.term_domain_lifecycle_snapshot();
        assert_eq!(after_observer_drop.phase, TermPublicationPhase::Closing);
        assert_eq!(after_observer_drop.leases_released, 2);
        assert_eq!(after_observer_drop.active_leases, 2);

        drop(primary);
        let final_sibling = retained_environment.term_domain_lifecycle_snapshot();
        assert_eq!(final_sibling.phase, TermPublicationPhase::Closing);
        assert_eq!(final_sibling.active_leases, 1);
        assert!(
            identity.accepts_local_identity(),
            "the final sibling and retained owner keep identity live"
        );
        drop(remaining_sibling);
        let terminal = retained_environment.term_domain_lifecycle_snapshot();
        assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(terminal.leases_acquired, 4);
        assert_eq!(terminal.leases_released, 4);
        assert_eq!(terminal.active_leases, 0);
        assert_eq!(terminal.close_transitions, 1);
        assert_eq!(terminal.terminalizations, 1);
        assert!(
            identity.accepts_local_identity(),
            "term terminalizes before retained identity runtime ownership"
        );

        drop(retained_identity_owner);
        assert!(!identity.accepts_local_identity());
        drop(retained_environment);
    }

    #[test]
    fn saturated_dynamic_owner_guarantees_primary_progress_between_drains() {
        let mut cadence = DynamicDistPrimaryCadence::new();
        let mut backlog = 129usize;
        let mut primary_slots = 0usize;
        let mut drain_slots = Vec::new();

        for _ in 0..2048 {
            if cadence.check_due() {
                backlog = backlog.saturating_sub(64);
                drain_slots.push(primary_slots);
            }
            // This is the same unconditional boundary which follows the
            // production drain before the cadence can become due again.
            primary_slots += 1;
            cadence.complete_primary_slot();
        }

        assert_eq!(&drain_slots[..3], &[0, 64, 128]);
        assert!(
            drain_slots.windows(2).all(|pair| pair[1] - pair[0] == 64),
            "a saturated worker FIFO must not cause consecutive drain batches"
        );
        assert_eq!(backlog, 0);
        assert!(primary_slots > 1024);
    }

    /// Test-only native child used to prove that synchronous boot actions drive
    /// fiber bodies, rather than merely receiving the daemon's old pre-move
    /// acknowledgement. The first receive acknowledges init; consuming the
    /// message then lets the body exit normally so BEAM can observe `DOWN`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    struct BootActionFiber;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    impl dreamvm_host_runtime::NativeFiber for BootActionFiber {
        fn run(
            fiber: &mut dreamvm_host_runtime::Fiber<'_>,
            _node: dreamvm_host_runtime::Node,
            _init_args: erly_etf::Term,
        ) -> Result<(), dreamvm_process::ExitReason> {
            let _ = fiber.recv::<erly_symbols::Atom>();
            Ok(())
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    dreamvm_host_runtime::register_native_fiber!(boot_action_fiber, BootActionFiber);

    /// Serialises the process-global `std::panic::set_hook` swap so P6 hook tests
    /// do not race each other (the hook is process-wide).
    static PANIC_HOOK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn explicit_minimal_bundle_hides_default_feature_archives() {
        assert!(
            crate::embedded_otp::embedded_otp().is_some(),
            "regression must run in the default-feature CLI test binary"
        );
        assert!(
            crate::embedded_elixir::embedded_elixir().is_some(),
            "regression must run in the default-feature CLI test binary"
        );

        let minimal = dreamvm_code_server::RuntimeBundle::minimal(
            dreamvm_code_server::ApplicationBundle::empty(),
        );
        assert!(implicit_otp_source(&minimal).is_none());
        assert!(!minimal.has_elixir());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn synchronous_boot_actions_can_wait_for_a_native_fiber_body() {
        let fixture_dir = dreamvm_test_fixtures::fixture_path("boot_action_native_fiber")
            .parent()
            .expect("fixture path has a parent")
            .to_string_lossy()
            .into_owned();
        let cases = [
            (
                "-eval",
                vec![
                    "-noshell".to_owned(),
                    "-eval".to_owned(),
                    concat!(
                        "{ok,Pid}=dreamvm:spawn_native(boot_action_fiber,[],boot_action_fiber),",
                        "Ref=erlang:monitor(process,Pid),",
                        "Pid ! finish,",
                        "receive {'DOWN',Ref,process,Pid,normal} -> halt(0) ",
                        "after 1000 -> halt(17) end."
                    )
                    .to_owned(),
                ],
            ),
            (
                "-s",
                vec![
                    "-noshell".to_owned(),
                    "-pa".to_owned(),
                    fixture_dir.clone(),
                    "-s".to_owned(),
                    "boot_action_native_fiber".to_owned(),
                    "run".to_owned(),
                ],
            ),
            (
                "-run",
                vec![
                    "-noshell".to_owned(),
                    "-pa".to_owned(),
                    fixture_dir,
                    "-run".to_owned(),
                    "boot_action_native_fiber".to_owned(),
                    "run".to_owned(),
                ],
            ),
        ];

        for (front, erl_flags) in cases {
            let mut args = bare_daemon_args();
            args.beam_env = BeamEnvMode::Empty;
            args.erl_flags = erl_flags;

            let mut config = VmConfig::default();
            config.scheduler.scheduler_count = Some(1);
            let bundle = crate::compiled_runtime_bundle(
                dreamvm_code_server::RuntimeProfile::Elixir,
                dreamvm_code_server::ApplicationBundle::empty(),
            )
            .expect("the default CLI test binary carries the OTP runtime");
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("test runtime builds");
            let panic_capture = Arc::new(PanicCapture::default());

            let result = run_node_on_scheduler_thread(
                runtime,
                args,
                config,
                None,
                panic_capture,
                RuntimeComposition {
                    bundle,
                    native_text_plan_input: None,
                },
                VmResourceSnapshot {
                    atom_table: AtomTable::default(),
                    memory_limit: None,
                },
            )
            .unwrap_or_else(|error| panic!("{front} node boot failed: {}", error.message));

            assert_eq!(
                result, 0,
                "{front} boot action timed out waiting for the native fiber body"
            );
        }
    }

    #[test]
    fn elixir_profile_adds_embedded_language_paths_for_erl_entry_points() {
        let bundle = crate::compiled_runtime_bundle(
            dreamvm_code_server::RuntimeProfile::Elixir,
            dreamvm_code_server::ApplicationBundle::empty(),
        )
        .expect("default CLI test features carry the Elixir runtime");
        let mut entries = vec![PathBuf::from("/user/ebin")];

        append_embedded_elixir_paths(&mut entries, &bundle);
        append_embedded_elixir_paths(&mut entries, &bundle);

        let application_ebin =
            PathBuf::from(dreamvm_code_server::EMBEDDED_ELIXIR_ROOT).join("lib/elixir/ebin");
        assert_eq!(
            entries
                .iter()
                .filter(|path| **path == application_ebin)
                .count(),
            1,
            "Elixir.Application must be autoloadable exactly once"
        );
        assert_eq!(entries.first().unwrap(), &PathBuf::from("/user/ebin"));
    }

    /// P6 (the bar): the daemon panic hook must SKIP the crashdump path for a
    /// panic that is caught + isolated by a synchronous native dispatch
    /// catch_unwind (a `#[bif]` body / `RustProcessHost::drive` holding a
    /// `CaughtDispatch` guard), and STILL write it for a genuine uncaught crash.
    ///
    /// This drives the REAL gate (`daemon_crash_reason`, which the production hook
    /// calls) from a REAL `std::panic::set_hook`, triggering REAL panics through
    /// `catch_unwind` -- once with a live `CaughtDispatch` guard (mirroring a
    /// caught BIF-body panic) and once without. The hook records, per panic,
    /// whether it would have written a crashdump; the caught panic must record
    /// `false` (skipped) and the uncaught one `true` (dumped).
    #[test]
    fn daemon_panic_hook_skips_crashdump_for_caught_dispatch_and_dumps_for_real_crash() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use std::sync::{Arc, Mutex};

        let _serial = PANIC_HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // `true` == the hook proceeded to write a crashdump; `false` == it skipped
        // (P6 gate returned `None`). Only our two known panics are recorded.
        let dumped: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        let dumped_in_hook = Arc::clone(&dumped);

        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .unwrap_or("<non-string panic payload>");
            if payload == "p6-caught-bif-panic" || payload == "p6-real-uncaught-crash" {
                // The exact gate the production hook uses. `is_some()` == would dump.
                dumped_in_hook
                    .lock()
                    .unwrap()
                    .push(daemon_crash_reason(payload).is_some());
            }
        }));

        // (a) A panic caught + isolated: a `CaughtDispatch` guard is live and the
        //     panic is swallowed by `catch_unwind`, mirroring a #[bif] body panic
        //     the interp dispatch guard wraps. The hook runs on the panicking
        //     thread WITH the guard live -> must skip the crashdump.
        let caught = {
            let _guard = dreamvm_resources::CaughtDispatch::new();
            catch_unwind(AssertUnwindSafe(|| panic!("p6-caught-bif-panic")))
        };
        assert!(
            caught.is_err(),
            "the caught panic was isolated by catch_unwind"
        );

        // (b) A genuine uncaught panic: no guard live -> the hook must write the
        //     crashdump (real-crash path preserved).
        let real = catch_unwind(AssertUnwindSafe(|| panic!("p6-real-uncaught-crash")));
        assert!(real.is_err());

        std::panic::set_hook(prev);

        let outcomes = dumped.lock().unwrap().clone();
        assert_eq!(
            outcomes,
            vec![false, true],
            "caught + isolated panic -> no crashdump (P6 gate skips); \
             uncaught panic -> crashdump written"
        );
    }

    /// P5 wiring: `daemon_crash_reason` appends a force-captured backtrace on the
    /// real-crash path, and returns `None` (no dump, no backtrace cost) under a
    /// `CaughtDispatch` guard.
    #[test]
    fn daemon_crash_reason_gates_on_the_caught_dispatch_guard() {
        let _serial = PANIC_HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // Real-crash path: Some(reason) carrying the payload + a backtrace.
        let reason = daemon_crash_reason("boom").expect("real crash writes a reason");
        assert!(reason.starts_with("Rust panic: boom"));
        assert!(
            reason.lines().count() > 1,
            "a force-captured backtrace is appended on the real-crash path (P5)"
        );

        // Caught-dispatch path: None (skip entirely).
        let _guard = dreamvm_resources::CaughtDispatch::new();
        assert!(
            daemon_crash_reason("boom").is_none(),
            "a caught + isolated panic skips the crashdump reason (P6)"
        );
    }

    // GAP-13: a relative `-pa`/`-pz` wedged code_server boot because
    // `erl_prim_loader:get_loader_config/0` (`persistent_term:get(erl_prim_loader)`)
    // raised `badarg` -- the loader config was only seeded on the `--boot` path,
    // not the lazy-load path. The seed must install `{efile, undefined}` so the
    // OTP `erl_prim_loader.beam` answers `get_loader_config/0` in every boot mode.
    #[test]
    fn ensure_prim_loader_config_installs_efile_undefined() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_bif_erlang::BifTable;
        use dreamvm_sched::Scheduler;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        use dreamvm_term::Term;

        let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());

        // Pre-condition: the loader-config persistent_term is absent, exactly
        // the lazy-load state that made `get_loader_config/0` raise `badarg`.
        let key_atom = scheduler
            .atom_table()
            .intern("erl_prim_loader")
            .expect("intern erl_prim_loader");
        #[cfg(feature = "term-heap-kernel-migration")]
        let key = dreamvm_term::OwnedTerm::portable_atom(key_atom.atom().clone());
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let key = Term::atom_indexed(key_atom);
        #[cfg(feature = "term-heap-kernel-migration")]
        let absent = scheduler
            .persistent_term_table()
            .lookup(key.clone())
            .expect("selected loader key lookup")
            .is_none();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let absent = scheduler.persistent_term_table().get(&key).is_none();
        assert!(
            absent,
            "loader config should be unseeded before ensure_prim_loader_config"
        );

        dreamvm_sched::ensure_prim_loader_config(&scheduler)
            .expect("the fixed loader config must be constructible");

        // Post-condition: persistent_term holds `{efile, undefined}`, the value
        // C BEAM's `start_efile/1` installs before `init`/`code_server` run.
        let efile = scheduler
            .atom_table()
            .intern("efile")
            .expect("intern efile");
        let undefined = scheduler
            .atom_table()
            .intern("undefined")
            .expect("intern undefined");
        let expected = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(efile.atom().clone()),
            erly_etf::Term::Atom(undefined.atom().clone()),
        ]);
        #[cfg(feature = "term-heap-kernel-migration")]
        let got = dreamvm_etf::owned_to_etf(
            scheduler
                .persistent_term_table()
                .lookup(key)
                .expect("selected loader key lookup")
                .expect("loader config must be seeded"),
        )
        .expect("selected loader config projects to ETF");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let got = dreamvm_etf::dream_to_etf(
            &scheduler
                .persistent_term_table()
                .get(&key)
                .expect("loader config must be seeded"),
        )
        .expect("loader config projects to ETF");
        assert_eq!(
            got, expected,
            "seed must install {{efile, undefined}} (OTP set_loader_config value)"
        );
    }

    // The standard_io / standard_error default encoding the no-TTY
    // `dreamvm_user_io` io_server reads at start must be seeded into
    // `persistent_term:put({dreamvm_user_io, encoding}, latin1 | unicode)` from
    // the boot-resolved host locale codeset. `unicode=true` installs `unicode`;
    // `false` installs `latin1` (the conservative POSIX / no-locale value).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn seed_stdio_default_encoding_installs_resolved_atom() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_bif_erlang::BifTable;
        use dreamvm_sched::Scheduler;
        use dreamvm_term::Term;

        for (unicode, expect_atom) in [(true, "unicode"), (false, "latin1")] {
            let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
            let key = Term::tuple(vec![
                Term::atom_indexed(
                    scheduler
                        .atom_table()
                        .intern("dreamvm_user_io")
                        .expect("intern dreamvm_user_io"),
                ),
                Term::atom_indexed(
                    scheduler
                        .atom_table()
                        .intern("encoding")
                        .expect("intern encoding"),
                ),
            ]);
            assert!(
                scheduler.persistent_term_table().get(&key).is_none(),
                "stdio encoding pt should be unseeded before seed_stdio_default_encoding"
            );

            seed_stdio_default_encoding(&mut scheduler, unicode);

            let expected = Term::atom_indexed(
                scheduler
                    .atom_table()
                    .intern(expect_atom)
                    .expect("intern atom"),
            );
            let got = scheduler
                .persistent_term_table()
                .get(&key)
                .expect("stdio encoding must be seeded");
            assert_eq!(
                got, expected,
                "seed must install the {expect_atom} atom for unicode={unicode}"
            );
        }
    }

    #[test]
    fn erl_flags_reshape_into_vm_args_flags() {
        let tokens = vec![
            "-name".to_string(),
            "n@h".to_string(),
            "-setcookie".to_string(),
            "c".to_string(),
            "-proto_dist".to_string(),
            "inet_tls".to_string(),
        ];
        let parsed = erl_flags_to_vm_args(&tokens);
        let shape: Vec<(&str, &[String])> = parsed
            .flags
            .iter()
            .map(|f| (f.name.as_str(), f.args.as_slice()))
            .collect();
        assert_eq!(
            shape,
            vec![
                ("-name", &["n@h".to_string()][..]),
                ("-setcookie", &["c".to_string()][..]),
                ("-proto_dist", &["inet_tls".to_string()][..]),
            ]
        );
    }

    // -- CB-0: -boot flag extraction --

    fn toks(s: &[&str]) -> Vec<String> {
        s.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn extract_boot_flag_finds_named_boot() {
        // The shape the erlc launcher emits: `-boot no_dot_erlang ... -extra`.
        let flags = toks(&[
            "-noinput",
            "-mode",
            "minimal",
            "-boot",
            "no_dot_erlang",
            "-s",
            "erl_compile",
            "compile_cmdline",
            "-extra",
            "foo.erl",
        ]);
        assert_eq!(extract_boot_flag(&flags), Some("no_dot_erlang".to_string()));
    }

    #[test]
    fn extract_boot_flag_absent_is_none() {
        assert_eq!(extract_boot_flag(&toks(&["-noshell", "-pa", "ebin"])), None);
    }

    #[test]
    fn extract_boot_flag_last_wins() {
        // OTP runs a single boot script; the last -boot wins.
        let flags = toks(&["-boot", "start", "-boot", "start_clean"]);
        assert_eq!(extract_boot_flag(&flags), Some("start_clean".to_string()));
    }

    #[test]
    fn extract_boot_flag_ignores_boot_after_extra() {
        // Tokens after -extra are plain args, not flags (init.erl
        // parse_boot_args/1). A `-boot` there is a user argument.
        let flags = toks(&["-extra", "-boot", "not_a_real_boot"]);
        assert_eq!(extract_boot_flag(&flags), None);
    }

    // -- custom `-user` detection (erl-symlink erlangrc suppression) --

    #[test]
    fn custom_user_detected_for_peer_self_spawn() {
        // OTP's `peer` re-execs `erl` with a trailing `-user peer` pair; the
        // erl-symlink launcher must NOT evaluate `$HOME/.erlang` for it.
        assert!(erl_flags_have_custom_user(&toks(&["-user", "peer"])));
        assert!(erl_flags_have_custom_user(&toks(&[
            "-sname", "peer42", "-user", "peer"
        ])));
        // The Elixir family passes `-user elixir` too.
        assert!(erl_flags_have_custom_user(&toks(&[
            "-noshell", "-user", "elixir", "+iex"
        ])));
    }

    #[test]
    fn no_custom_user_for_plain_and_noshell_erl() {
        // A bare interactive `erl` and a `-noshell -eval` scripting run carry no
        // `-user`, so both DO evaluate `$HOME/.erlang` (the default-boot path).
        assert!(!erl_flags_have_custom_user(&toks(&[])));
        assert!(!erl_flags_have_custom_user(&toks(&[
            "-noshell",
            "-eval",
            "io:format(\"hi~n\")"
        ])));
    }

    #[test]
    fn custom_user_after_extra_is_a_plain_arg() {
        // Post-`-extra` tokens are plain args, not flags: a `-user` there does
        // not install a custom user process, so it must not suppress erlangrc.
        assert!(!erl_flags_have_custom_user(&toks(&[
            "-extra", "-user", "peer"
        ])));
    }

    // -- `-user peer`: the peer child's boot script and user-start owner --

    #[test]
    fn peer_child_flags_get_a_boot_script() {
        // `peer:command_line/2` emits no scripting flag, so nothing else in a
        // peer child's argv asks for a boot. Without one the child has no
        // `kernel`: no `rex`, no `inet_db`, no `logger`.
        let flags = toks(&[
            "-sname",
            "ctp_1",
            "-detached",
            "-peer_detached",
            "-user",
            "peer",
            "-origin",
            "g2gCZA",
        ]);
        let booted = inject_scripted_boot(flags, false);
        assert_eq!(&booted[..2], &["-boot".to_string(), "no_dot_erlang".into()]);
    }

    #[test]
    fn a_non_peer_custom_user_does_not_gain_a_boot_script() {
        // The Elixir family passes its own `-boot no_dot_erlang`; injecting one
        // for every `-user` would also add a boot (and so a second
        // `<Mod>:start/0` from `user_sup`) to launchers that have neither.
        let flags = toks(&["-noshell", "-user", "elixir"]);
        assert_eq!(inject_scripted_boot(flags.clone(), false), flags);
    }

    #[test]
    fn an_explicit_boot_still_wins_for_a_peer_child() {
        let flags = toks(&["-boot", "start_clean", "-user", "peer"]);
        assert_eq!(inject_scripted_boot(flags.clone(), false), flags);
        assert_eq!(
            inject_scripted_boot(
                toks(&["-user", "peer"]),
                /* clap_boot_present = */ true
            ),
            toks(&["-user", "peer"])
        );
    }

    #[test]
    fn peer_user_after_extra_is_a_plain_arg() {
        // Same rule as every other flag scan: past `-extra` the tokens belong
        // to the program, so this is not a peer child.
        assert!(!erl_flags_have_peer_user(&toks(&[
            "-extra", "-user", "peer"
        ])));
        assert!(erl_flags_have_peer_user(&toks(&[
            "-user", "peer", "-extra"
        ])));
    }

    #[test]
    fn only_peer_takes_the_user_start_away_from_user_sup() {
        // `peer:start/0` blocks on distribution DREAM has not bound yet, so
        // DREAM starts it. Every other custom user stays on `user_sup`, which
        // is what `iex -S mix` depends on.
        assert!(defers_custom_user_start(Some("peer")));
        assert!(!defers_custom_user_start(Some("elixir")));
        assert!(!defers_custom_user_start(Some("dreamvm_user_io")));
        assert!(!defers_custom_user_start(None));
    }

    // -- -boot_var Var Dir extraction (init.erl::get_boot_vars/2) --

    #[test]
    fn extract_boot_var_flags_collects_pairs() {
        // The embedded-release shape: `-boot_var RELEASE_LIB <lib>` plus a
        // second binding. Collected as a flat [Var, Dir, Var, Dir] list, the
        // same shape clap's `--boot-var` num_args=2 Append produces.
        let flags = toks(&[
            "-boot",
            "start",
            "-boot_var",
            "RELEASE_LIB",
            "/rel/lib",
            "-boot_var",
            "OTHER",
            "/other",
        ]);
        assert_eq!(
            extract_boot_var_flags(&flags),
            vec![
                "RELEASE_LIB".to_string(),
                "/rel/lib".to_string(),
                "OTHER".to_string(),
                "/other".to_string(),
            ]
        );
    }

    #[test]
    fn extract_boot_var_flags_absent_is_empty() {
        assert!(extract_boot_var_flags(&toks(&["-boot", "start"])).is_empty());
    }

    #[test]
    fn extract_boot_var_flags_stops_at_extra() {
        // A `-boot_var` after `-extra` is a plain user argument, not a flag.
        let flags = toks(&["-extra", "-boot_var", "RELEASE_LIB", "/rel/lib"]);
        assert!(extract_boot_var_flags(&flags).is_empty());
    }

    #[test]
    fn extract_boot_var_flags_drops_incomplete_trailing() {
        // A `-boot_var` with no value at the tail is dropped (no panic).
        let flags = toks(&["-boot_var", "RELEASE_LIB"]);
        assert!(extract_boot_var_flags(&flags).is_empty());
    }

    #[test]
    fn boot_var_is_init_state_not_application_environment() {
        let args = erl_flags_to_vm_args(&flags(&["-boot_var", "RELEASE_LIB", "/release/lib"]));

        check_compat_flag_support(
            "elixir",
            &flags(&["-boot_var", "RELEASE_LIB", "/release/lib"]),
        )
        .expect("OTP's boot variable flag is supported");
        assert!(
            collect_command_env_tuples(&args, "generated Mix release")
                .expect("the uppercase boot variable is not parsed as an Erlang term")
                .is_empty(),
            "-boot_var belongs to init and must not seed an application environment"
        );
    }

    // -- env-seed splice into the release boot script --

    #[test]
    fn splice_env_seed_lands_after_application_controller() {
        use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
        use erly_symbols::Atom;

        let ac = BootInstruction::KernelProcess(KernelProcessEntry {
            name: Atom::from_utf8(b"application_controller").unwrap(),
            module: Atom::from_utf8(b"application_controller").unwrap(),
            function: Atom::from_utf8(b"start").unwrap(),
            args: vec![],
        });
        let config_provider = BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"Elixir.Config.Provider").unwrap(),
            function: Atom::from_utf8(b"boot").unwrap(),
            args: vec![],
        });
        let mut script = BootScript {
            name: "test".into(),
            version: "1".into(),
            instructions: vec![ac, config_provider],
        };

        let env_tuples: Vec<EnvTuple> = vec![(
            "relprobe".to_string(),
            erly_etf::Term::Atom(Atom::from_utf8(b"greeting").unwrap()),
            erly_etf::Term::Atom(Atom::from_utf8(b"hi").unwrap()),
        )];
        let seed = env_seed_instructions(&env_tuples).unwrap();
        assert_eq!(seed.len(), 1, "one env tuple -> one ets:insert directive");

        let spliced = splice_env_seed_after_ac(&mut script, seed);
        assert!(spliced, "the AC kernelProcess directive is present");

        // Order: AC kernelProcess, THEN env seed (ets:insert), THEN
        // Config.Provider:boot -- the seed must precede the provider read.
        assert!(matches!(&script.instructions[0],
                BootInstruction::KernelProcess(e) if e.name.as_str() == "application_controller"));
        assert!(matches!(
            &script.instructions[1],
            BootInstruction::Apply(e)
                if e.module.as_str() == "ets" && e.function.as_str() == "insert"
        ));
        assert!(matches!(
            &script.instructions[2],
            BootInstruction::Apply(e) if e.module.as_str() == "Elixir.Config.Provider"
        ));
    }

    #[test]
    fn env_seed_applies_logger_level_after_environment_insert() {
        use dreamvm_code_server::BootInstruction;
        use erly_symbols::Atom;

        let env_tuples: Vec<EnvTuple> = vec![(
            "kernel".to_owned(),
            erly_etf::Term::Atom(Atom::from_utf8(b"logger_level").unwrap()),
            erly_etf::Term::Atom(Atom::from_utf8(b"warning").unwrap()),
        )];
        let seed = env_seed_instructions(&env_tuples).unwrap();

        assert!(matches!(
            &seed[0],
            BootInstruction::Apply(e)
                if e.module.as_str() == "ets" && e.function.as_str() == "insert"
        ));
        assert!(matches!(
            &seed[1],
            BootInstruction::Apply(e)
                if e.module.as_str() == "logger"
                    && e.function.as_str() == "set_primary_config"
                    && matches!(e.args.as_slice(), [
                        erly_etf::Term::Atom(key),
                        erly_etf::Term::Atom(level)
                    ] if key.as_str() == "level" && level.as_str() == "warning")
        ));
    }

    #[test]
    fn splice_env_seed_noop_without_application_controller() {
        use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
        use erly_symbols::Atom;

        // A boot script that never starts the AC has no `ac_tab` to seed; the
        // splice must be a no-op rather than inserting orphan `ets:insert`s.
        let mut script = BootScript {
            name: "test".into(),
            version: "1".into(),
            instructions: vec![BootInstruction::Apply(ApplyEntry {
                module: Atom::from_utf8(b"io").unwrap(),
                function: Atom::from_utf8(b"format").unwrap(),
                args: vec![],
            })],
        };
        let env_tuples: Vec<EnvTuple> = vec![(
            "relprobe".to_string(),
            erly_etf::Term::Atom(Atom::from_utf8(b"k").unwrap()),
            erly_etf::Term::Atom(Atom::from_utf8(b"v").unwrap()),
        )];
        let seed = env_seed_instructions(&env_tuples).unwrap();
        assert!(!splice_env_seed_after_ac(&mut script, seed));
        assert_eq!(script.instructions.len(), 1, "no seed inserted");
    }

    // -- CB-0: -boot value resolution (init.erl::get_boot/2) --

    #[test]
    fn resolve_boot_value_explicit_existing_path_with_dot_boot() {
        // An explicit `.boot` file on disk resolves to itself (the prior
        // `--boot FILE` behaviour, preserved). Uses an absolute path so the
        // test needs neither a CWD change nor DREAM_OTP_ROOT.
        let tmp = tempfile::TempDir::new().unwrap();
        let boot = tmp.path().join("custom.boot");
        std::fs::write(&boot, b"").unwrap();
        // Case 2 (existing CWD/absolute file) does not consult the OTP source.
        let otp = OtpSource::OnDisk(PathBuf::from("/nonexistent-otp-root"));
        let resolved = resolve_boot_value(boot.to_str().unwrap(), &otp);
        assert_eq!(resolved.as_deref(), Some(boot.as_path()));
    }

    #[test]
    fn resolve_boot_value_appends_dot_boot_to_absolute_name() {
        // A name without `.boot`: the resolver appends it (init.erl's
        // `BootFile0 ++ ".boot"`). Absolute so it hits step 2 deterministically.
        let tmp = tempfile::TempDir::new().unwrap();
        let boot = tmp.path().join("start_clean.boot");
        std::fs::write(&boot, b"").unwrap();
        let name = tmp.path().join("start_clean");
        let otp = OtpSource::OnDisk(PathBuf::from("/nonexistent-otp-root"));
        let resolved = resolve_boot_value(name.to_str().unwrap(), &otp);
        assert_eq!(resolved.as_deref(), Some(boot.as_path()));
    }

    #[test]
    fn resolve_boot_value_missing_unrooted_name_is_none() {
        // A bare name with no matching file and no boot file under the chosen
        // root yields None (the caller turns this into a usage error). The name
        // is chosen not to exist relative to any plausible CWD.
        let otp = OtpSource::OnDisk(PathBuf::from("/nonexistent-otp-root"));
        assert_eq!(
            resolve_boot_value("dreamvm_cb0_definitely_missing_boot_xyz", &otp),
            None
        );
    }

    #[test]
    fn erl_flags_handle_valueless_and_multi_value_flags() {
        let tokens = vec![
            "-noshell".to_string(),
            "-pa".to_string(),
            "a/ebin".to_string(),
            "b/ebin".to_string(),
        ];
        let parsed = erl_flags_to_vm_args(&tokens);
        assert_eq!(parsed.flags.len(), 2);
        assert_eq!(parsed.flags[0].name, "-noshell");
        assert!(parsed.flags[0].args.is_empty());
        assert_eq!(parsed.flags[1].name, "-pa");
        assert_eq!(parsed.flags[1].args, vec!["a/ebin", "b/ebin"]);
    }

    #[test]
    fn erl_flags_reshape_preserves_eval_string_literals() {
        let expr = r#"io:format("ok~n"), halt()."#.to_string();
        let tokens = vec!["-eval".to_string(), expr.clone()];
        let parsed = erl_flags_to_vm_args(&tokens);

        assert_eq!(parsed.flags[0].name, "-eval");
        assert_eq!(parsed.flags[0].args, vec![expr]);
    }

    #[test]
    fn eval_shim_uses_exception_propagating_boot_driver_helper() {
        let mfas =
            shim_entries_to_mfas(&[("-eval".to_string(), vec!["erlang:error(oops)".to_string()])])
                .expect("eval shim builds");
        assert_eq!(mfas.len(), 1);
        let (module, function, args) = &mfas[0];
        assert_eq!(module.as_str(), "dreamvm_boot_driver");
        assert_eq!(function.as_str(), "eval");
        assert_eq!(
            args,
            &[erly_etf::Term::Binary(b"erlang:error(oops)".to_vec())]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tracked_epmd_pump_forwards_shim_error_and_halt() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
        use dreamvm_sched::{BootExecutor, Scheduler};
        use erly_symbols::Atom;

        let atom = |name: &'static [u8]| Atom::from_utf8(name).expect("static atom");
        let cases = [
            (atom(b"error"), vec![erly_etf::Term::Atom(atom(b"oops"))], 1),
            (atom(b"halt"), Vec::new(), 0),
        ];

        for (function, args, expected_code) in cases {
            let mut scheduler = Scheduler::new(AtomTable::default(), crate::build_bif_table());
            let script = BootScript {
                name: "tracked_epmd_pump".into(),
                version: "1.0".into(),
                instructions: vec![BootInstruction::Apply(ApplyEntry {
                    module: atom(b"erlang"),
                    function,
                    args,
                })],
            };
            let mut runner = Some(
                BootExecutor::start_concurrent(&mut scheduler, &script)
                    .expect("tracked boot driver starts"),
            );
            let observed = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                pump_scheduler_until_tracked(
                    &mut scheduler,
                    &mut runner,
                    std::future::pending::<()>(),
                ),
            )
            .await
            .expect("tracked terminal result must beat pending EPMD future")
            .expect_err("terminal result must stop the EPMD pump");
            assert_eq!(observed, expected_code);
        }
    }

    #[test]
    fn erl_flags_reshape_preserves_spaces_hash_quotes_and_backslash() {
        // The direct structural builder keeps every byte of a value verbatim:
        // no quoting/escaping is applied, so characters the `vm.args` text
        // format would have to escape (spaces, `#`, quotes, backslash) and the
        // empty string survive untouched.
        let value = r#"one two#three'four"five\six"#.to_string();
        let tokens = vec!["-extra".to_string(), value.clone(), "".to_string()];
        let parsed = erl_flags_to_vm_args(&tokens);

        assert_eq!(parsed.flags[0].name, "-extra");
        assert_eq!(parsed.flags[0].args, vec![value, String::new()]);
    }

    /// A value with an embedded newline survives intact -- the bug D1 fixed.
    /// The lossy `vm.args` text round-trip split such a value across two
    /// logical lines and raised `MalformedFlag`; the direct builder keeps it
    /// as a single argument byte-for-byte (`elixir -e $'IO.puts(:a)\nIO.puts(:b)'`).
    #[test]
    fn erl_flags_reshape_preserves_embedded_newline() {
        let value = "IO.puts(:a)\nIO.puts(:b)".to_string();
        let tokens = vec!["-extra".to_string(), "-e".to_string(), value.clone()];
        let parsed = erl_flags_to_vm_args(&tokens);

        assert_eq!(parsed.flags.len(), 1);
        assert_eq!(parsed.flags[0].name, "-extra");
        assert_eq!(parsed.flags[0].args, vec!["-e".to_string(), value]);
    }

    #[test]
    fn leading_value_without_flag_is_dropped() {
        let tokens = vec!["stray".to_string(), "-name".to_string(), "n@h".to_string()];
        let parsed = erl_flags_to_vm_args(&tokens);
        assert_eq!(parsed.flags.len(), 1);
        assert_eq!(parsed.flags[0].name, "-name");
        assert_eq!(parsed.flags[0].args, vec!["n@h"]);
    }

    /// `-extra` ends flag recognition: every later token -- flag-shaped or
    /// not -- stays on the `-extra` flag's args, so the downstream `-extra` arm
    /// in `configure_init_args` routes them all into plain args. Real OTP
    /// treats `erl -extra -noshell` as a shell boot with one plain arg.
    #[test]
    fn extra_terminates_flag_recognition_in_reshape() {
        let tokens = vec![
            "-name".to_string(),
            "n@h".to_string(),
            "-extra".to_string(),
            "-noshell".to_string(),
            "plain".to_string(),
        ];
        let parsed = erl_flags_to_vm_args(&tokens);
        assert_eq!(parsed.flags.len(), 2);
        assert_eq!(parsed.flags[0].name, "-name");
        assert_eq!(parsed.flags[0].args, vec!["n@h"]);
        assert_eq!(parsed.flags[1].name, "-extra");
        assert_eq!(parsed.flags[1].args, vec!["-noshell", "plain"]);
    }

    #[test]
    fn tls_params_mutual_builds_mutual_auth_config() {
        // Smoke: the C5 seam maps the verify posture onto the right constructor.
        // (The PEM files need not exist; construction is lazy until a handshake.)
        let params = DistTlsParams {
            cert: PathBuf::from("c.pem"),
            key: PathBuf::from("k.pem"),
            ca: PathBuf::from("ca.pem"),
            verify: DistTlsVerify::MutualAuth,
        };
        let cfg = build_tls_config(&params);
        assert_eq!(cfg.mode(), PeerVerifyMode::MutualAuth);
    }

    #[test]
    fn tls_params_server_builds_server_auth_config() {
        let params = DistTlsParams {
            cert: PathBuf::from("c.pem"),
            key: PathBuf::from("k.pem"),
            ca: PathBuf::from("ca.pem"),
            verify: DistTlsVerify::ServerAuth,
        };
        let cfg = build_tls_config(&params);
        assert_eq!(cfg.mode(), PeerVerifyMode::ServerAuth);
    }

    // -- read_vm_args: -args_file chaining + cycle detection -----------------

    #[test]
    fn args_file_chaining_splices_nested_flags() {
        // Write a root file that includes a child via -args_file.
        let dir = tempfile::tempdir().expect("tempdir");
        let child = dir.path().join("child.args");
        let root = dir.path().join("root.args");
        std::fs::write(&child, "-setcookie child_cookie\n").unwrap();
        std::fs::write(
            &root,
            format!(
                "-name root@host\n-args_file {}\n-mode embedded\n",
                child.display()
            ),
        )
        .unwrap();

        let parsed =
            read_vm_args(&root).unwrap_or_else(|e| panic!("read_vm_args failed: {}", e.message));
        let names: Vec<&str> = parsed.flags.iter().map(|f| f.name.as_str()).collect();
        // -name, -setcookie (from child), -mode -- in that order.
        assert_eq!(names, ["-name", "-setcookie", "-mode"]);
        assert_eq!(parsed.flags[1].args, vec!["child_cookie".to_string()]);
    }

    #[test]
    fn args_file_relative_nested_path_uses_process_working_directory() {
        let cwd = std::env::current_dir().expect("current directory");
        let dir = tempfile::Builder::new()
            .prefix("dreamvm-cli-args-cwd-")
            .tempdir_in(&cwd)
            .expect("tempdir in cwd");
        let child = dir.path().join("child.args");
        std::fs::write(&child, "-setcookie cwd_cookie\n").unwrap();
        let nested_dir = dir.path().join("nested");
        std::fs::create_dir(&nested_dir).unwrap();
        let root = nested_dir.join("root.args");
        let relative_child = child.strip_prefix(&cwd).expect("child below cwd");
        std::fs::write(&root, format!("-args_file {}\n", relative_child.display())).unwrap();

        let parsed =
            read_vm_args(&root).unwrap_or_else(|error| panic!("read failed: {}", error.message));
        assert_eq!(parsed.flags.len(), 1);
        assert_eq!(parsed.flags[0].name, "-setcookie");
        assert_eq!(parsed.flags[0].args, ["cwd_cookie"]);
    }

    #[test]
    fn args_file_cycle_is_a_loud_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("cycle.args");
        std::fs::write(&file, format!("-noshell\n-args_file {}\n", file.display())).unwrap();
        let err = read_vm_args(&file).unwrap_err();
        assert!(
            err.message.contains("cycle"),
            "expected cycle error, got: {}",
            err.message
        );
    }

    #[test]
    fn args_file_missing_nested_path_is_a_loud_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("root.args");
        std::fs::write(&root, "-args_file /nonexistent/path/to/file.args\n").unwrap();
        let err = read_vm_args(&root).unwrap_err();
        assert!(
            err.message.contains("cannot") || err.message.contains("No such"),
            "expected an IO error, got: {}",
            err.message
        );
    }

    #[test]
    fn args_file_missing_path_arg_is_a_loud_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("root.args");
        // -args_file with no argument is a usage error.
        std::fs::write(&root, "-args_file\n").unwrap();
        let err = read_vm_args(&root).unwrap_err();
        assert!(
            err.message.contains("-args_file requires"),
            "expected usage error, got: {}",
            err.message
        );
    }

    // -----------------------------------------------------------------------
    // expand_args_file_in_erl_flags: command-line -args_file expansion
    // -----------------------------------------------------------------------

    /// A command-line `-args_file <path>` token in `erl_flags` must be expanded
    /// (file flags spliced in at the token's position) before the shell decision
    /// and before init_args recording.
    ///
    /// This is the failing test for the gap surfaced in the 2026-06-11 erl-shim
    /// review: a `-noshell` inside a file referenced by a command-line
    /// `-args_file` was invisible to `erl_shim_wants_shell`.
    ///
    /// OTP reference: `erlexec.c::initial_argv_massage` -- the command-line
    /// `-args_file` token is replaced by the file's flags at that position
    /// before any further processing.
    #[test]
    fn erl_flags_args_file_noshell_in_file_suppresses_shell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args_file = dir.path().join("suppress.args");
        std::fs::write(&args_file, "-noshell\n").unwrap();

        // Before the fix, erl_shim_wants_shell sees only ["-args_file", path]
        // and returns `true` (no explicit -noshell token visible).
        // After the fix, the file is expanded first; shell is suppressed.
        let flags = vec![
            "-args_file".to_string(),
            args_file.to_string_lossy().into_owned(),
        ];
        let expanded = expand_args_file_in_erl_flags(flags)
            .unwrap_or_else(|e| panic!("expansion failed: {}", e.message));
        assert!(
            !erl_shim_wants_shell(&expanded),
            "shell must be suppressed when -noshell is inside a command-line -args_file"
        );
    }

    /// Splice order: flags before `-args_file`, then the file's flags, then
    /// flags after. This matches OTP `erlexec.c::initial_argv_massage`.
    #[test]
    fn erl_flags_args_file_splice_order_matches_otp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args_file = dir.path().join("middle.args");
        std::fs::write(&args_file, "-setcookie mid\n").unwrap();

        let flags = vec![
            "-name".to_string(),
            "before@host".to_string(),
            "-args_file".to_string(),
            args_file.to_string_lossy().into_owned(),
            "-mode".to_string(),
            "embedded".to_string(),
        ];
        let expanded = expand_args_file_in_erl_flags(flags)
            .unwrap_or_else(|e| panic!("expansion failed: {}", e.message));
        // Expected: -name before@host | -setcookie mid | -mode embedded
        assert_eq!(
            expanded,
            vec![
                "-name",
                "before@host",
                "-setcookie",
                "mid",
                "-mode",
                "embedded"
            ],
            "splice order must place file flags at the -args_file token's position"
        );
    }

    /// Nested `-args_file` inside a referenced file chains (reuses the existing
    /// recursive reader).
    #[test]
    fn erl_flags_args_file_nested_chains() {
        let dir = tempfile::tempdir().expect("tempdir");
        let inner = dir.path().join("inner.args");
        let outer = dir.path().join("outer.args");
        std::fs::write(&inner, "-setcookie inner\n").unwrap();
        std::fs::write(
            &outer,
            format!("-args_file {}\n-mode minimal\n", inner.display()),
        )
        .unwrap();

        let flags = vec![
            "-args_file".to_string(),
            outer.to_string_lossy().into_owned(),
        ];
        let expanded = expand_args_file_in_erl_flags(flags)
            .unwrap_or_else(|e| panic!("expansion failed: {}", e.message));
        // Expected: -setcookie inner | -mode minimal
        assert_eq!(
            expanded,
            vec!["-setcookie", "inner", "-mode", "minimal"],
            "nested -args_file inside a command-line-referenced file must chain"
        );
    }

    /// A missing file referenced from the command-line `-args_file` is a loud
    /// usage error (DaemonError::usage), not a silent skip.
    #[test]
    fn erl_flags_args_file_missing_file_is_usage_error() {
        let flags = vec![
            "-args_file".to_string(),
            "/nonexistent/path/to/file.args".to_string(),
        ];
        let err = expand_args_file_in_erl_flags(flags).unwrap_err();
        assert!(
            err.message.contains("cannot") || err.message.contains("No such"),
            "expected an IO error, got: {}",
            err.message
        );
    }

    #[test]
    fn erlexec_environment_sources_keep_order_and_collect_extra_tails() {
        let massaged = massage_erlexec_args(
            flags(&["-order", "command", "-extra", "command-extra"]),
            [
                Some("-order aflags -extra aflags-extra".to_owned()),
                Some("-order flags -extra flags-extra".to_owned()),
                Some("-order zflags -extra zflags-extra".to_owned()),
            ],
        )
        .expect("massage erlexec sources");

        assert_eq!(
            massaged,
            flags(&[
                "-order",
                "aflags",
                "--",
                "-order",
                "command",
                "--",
                "--",
                "-order",
                "flags",
                "--",
                "-order",
                "zflags",
                "--",
                "-extra",
                "aflags-extra",
                "command-extra",
                "flags-extra",
                "zflags-extra",
            ])
        );
    }

    #[test]
    fn erlexec_args_file_extra_joins_the_owning_source_order() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let args_file = directory.path().join("environment.args");
        std::fs::write(
            &args_file,
            "-order file # args-file comment\n-extra 'file extra'\n",
        )
        .expect("write args file");

        let massaged = massage_erlexec_args(
            flags(&["-order", "command"]),
            [
                Some(format!(
                    "-order aflags -args_file {} -order after",
                    args_file.display()
                )),
                None,
                None,
            ],
        )
        .expect("expand environment args file");

        assert_eq!(
            massaged,
            flags(&[
                "-order",
                "aflags",
                "-order",
                "file",
                "-order",
                "after",
                "--",
                "-order",
                "command",
                "--",
                "-extra",
                "file extra",
            ])
        );
    }

    #[test]
    fn erlexec_command_s_does_not_turn_environment_s_into_a_terminal() {
        let massaged = massage_erlexec_args(
            flags(&["-S", "command_mod", "main", "--", "-arg"]),
            [
                Some("-S environment_flag".to_owned()),
                Some("-order flags".to_owned()),
                None,
            ],
        )
        .expect("massage command-line -S");
        let (normalized, rewritten) = normalize_erlexec_mode_flags_inner(massaged, false);

        assert!(rewritten);
        assert_eq!(
            normalized,
            flags(&[
                "-S",
                "environment_flag",
                "--",
                "--",
                "--",
                "-order",
                "flags",
                "--",
                "-noshell",
                "++S",
                "command_mod",
                "main",
                "\\--",
                "-arg",
            ])
        );
    }

    #[test]
    fn erlexec_environment_args_file_cannot_borrow_the_command_line() {
        let error = massage_erlexec_args(
            flags(&["not-a-filename"]),
            [Some("-args_file".to_owned()), None, None],
        )
        .expect_err("source boundary must reject a missing filename");
        assert!(
            error.message.contains("cannot open --"),
            "the source separator must become the rejected filename: {}",
            error.message
        );
    }

    #[test]
    fn known_unsupported_flag_from_environment_reaches_the_classifier() {
        let massaged = massage_erlexec_args(
            flags(&["custom_dist", "-noshell"]),
            [Some("-no_epmd -proto_dist".to_owned()), None, None],
        )
        .expect("massage environment flag");
        let error = check_compat_flag_support("erl", &massaged)
            .expect_err("environment flag must not bypass compatibility checks");
        assert!(error.message.contains("'-proto_dist' requires a protocol"));
    }

    // -----------------------------------------------------------------------
    // #oom-1 -- OOM alloc error hook (unit-level smoke).
    //
    // The hook itself is not unit-testable without actually triggering OOM
    // (which would kill the test process). Instead we verify:
    //
    // 1. The crashdump codepath the hook calls (`write_crashdump_now` with
    //    ring-only capture, no scheduler/node) completes without panicking
    //    when written to a temp file.
    //
    // 2. `std::alloc::set_alloc_error_hook` can be called with a no-op closure
    //    and then reset to the default, confirming the API is available and the
    //    registration compiles (stable since Rust 1.68).
    //
    // OTP reference: `erts/emulator/beam/erl_alloc.c::erts_alloc_error`.
    // -----------------------------------------------------------------------

    /// The crashdump ring-only path used by the OOM hook completes cleanly.
    ///
    /// This exercises the code path that `set_alloc_error_hook` calls on OOM:
    /// `write_crashdump_now` with no scheduler/node (ring-buffer-only snapshot).
    #[test]
    fn oom_hook_crashdump_ring_only_path_does_not_panic() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dump_path = dir.path().join("oom_test.dump");

        // This is what the OOM hook calls: ring-only snapshot, no scheduler/node.
        write_crashdump_now(
            "test: OOM hook smoke (ring-only)",
            None,
            None,
            None,
            Some(&dump_path),
            None, // no time cap
            dreamvm_config::CrashdumpFormat::Both,
        );

        // The dump file must exist and contain some bytes (CBOR envelope).
        let meta = std::fs::metadata(&dump_path)
            .expect("crashdump file must be created by write_crashdump_now");
        assert!(
            meta.len() > 0,
            "crashdump file is empty; write_crashdump_now failed silently"
        );
    }

    #[test]
    fn both_crashdump_formats_do_not_overwrite_the_otp_text_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let text_path = dir.path().join("erl_crash.dump");
        let cbor_path = dir.path().join("erl_crash.dump.cbor");

        write_crashdump_now(
            "both formats",
            None,
            None,
            None,
            Some(&text_path),
            None,
            dreamvm_config::CrashdumpFormat::Both,
        );

        let text = std::fs::read_to_string(&text_path)
            .expect("both mode must preserve the OTP text crashdump");
        assert!(text.starts_with("=erl_crash_dump:"), "{text}");
        let cbor = dreamvm_logging::read_crashdump(
            std::fs::File::open(&cbor_path)
                .expect("both mode must write CBOR beside the OTP text crashdump"),
        )
        .expect("read CBOR crashdump");
        assert_eq!(cbor.slogan, "both formats");
    }

    #[test]
    fn crashdump_calling_thread_uses_real_scheduler_and_host_thread_names() {
        let scheduler = std::thread::Builder::new()
            .name("dreamvm-scheduler-7".to_string())
            .spawn(crashdump_calling_thread)
            .expect("spawn named scheduler thread")
            .join()
            .expect("join named scheduler thread");
        assert_eq!(scheduler, "scheduler:7");

        let host = std::thread::Builder::new()
            .name("application-worker".to_string())
            .spawn(crashdump_calling_thread)
            .expect("spawn named host thread")
            .join()
            .expect("join named host thread");
        assert_eq!(host, "application-worker");
    }

    #[test]
    fn crashdump_uses_the_explicit_vm_logging_backend() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dump_path = dir.path().join("selected.cbor");
        let selected = dreamvm_logging::Backend::default();
        let other = dreamvm_logging::Backend::default();
        selected.emit(dreamvm_logging::LogEvent::new(
            dreamvm_logging::Level::Error,
            "selected marker",
            Vec::new(),
        ));
        other.emit(dreamvm_logging::LogEvent::new(
            dreamvm_logging::Level::Error,
            "other marker",
            Vec::new(),
        ));

        write_crashdump_now(
            "selected backend",
            None,
            None,
            Some(&selected),
            Some(&dump_path),
            None,
            dreamvm_config::CrashdumpFormat::Cbor,
        );

        let dump = dreamvm_logging::read_crashdump(
            std::fs::File::open(&dump_path).expect("open crashdump"),
        )
        .expect("read crashdump");
        assert_eq!(dump.recent_log.len(), 1);
        assert_eq!(dump.recent_log[0].message, "selected marker");
    }

    #[test]
    fn crashdump_writer_uses_the_vm_wide_scheduler_handle() {
        let set = dreamvm_sched::SchedulerSet::build(
            dreamvm_sched::Scheduler::new(
                AtomTable::default(),
                dreamvm_bif_erlang::BifTable::new(),
            ),
            2,
        );
        let handle = set.primary().crashdump_handle();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let workers: Vec<_> = set
            .into_schedulers()
            .into_iter()
            .map(|mut scheduler| {
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    while !forced_scheduler_stop_requested(&stop, &scheduler) {
                        let _ = scheduler.run_one();
                        std::thread::yield_now();
                    }
                })
            })
            .collect();
        let dir = tempfile::tempdir().expect("tempdir");
        let dump_path = dir.path().join("vm-wide.cbor");

        write_crashdump_now(
            "vm-wide capture",
            Some(&handle),
            None,
            None,
            Some(&dump_path),
            Some(1),
            dreamvm_config::CrashdumpFormat::Cbor,
        );

        stop.store(true, std::sync::atomic::Ordering::Release);
        for worker in workers {
            worker.join().expect("scheduler worker joins");
        }
        let dump = dreamvm_logging::read_crashdump(
            std::fs::File::open(&dump_path).expect("open crashdump"),
        )
        .expect("read crashdump");
        assert_eq!(
            dump.schedulers
                .iter()
                .map(|scheduler| scheduler.id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    /// `install_oom_hook` is callable with a path and does not panic.
    ///
    /// On stable Rust (the `oom-hook` feature off), `install_oom_hook` is a
    /// no-op beyond storing the path. On nightly with `oom-hook` enabled it
    /// also registers the bare-function hook. Either way the call must not
    /// panic or produce any side-effect visible to the test harness.
    ///
    /// This test also exercises the path-storage logic: after calling
    /// `install_oom_hook` with a non-null path, the global static is set.
    #[test]
    fn oom_hook_install_does_not_panic() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dump_path = dir.path().join("oom_hook_test.dump");

        // Must not panic on stable or nightly.
        install_oom_hook(
            Some(&dump_path),
            Some(30),
            dreamvm_config::CrashdumpFormat::Both,
        );

        // The global OnceLock must now hold a value (path was set).
        // Note: if this test runs after another test that also called
        // install_oom_hook, the OnceLock already has a value (set-once
        // semantics). We only assert the lock is initialised, not the value.
        assert!(
            OOM_CRASHDUMP_PATH.get().is_some(),
            "OOM_CRASHDUMP_PATH must be set after install_oom_hook with a path"
        );
    }

    // -- resolve_bad_perm_cookie: per-mode behavior for wrong Unix permissions --
    //
    // These tests exercise the routing logic of `resolve_bad_perm_cookie` without
    // mutating the process-global HOME (which would require unsafe {set_var(..)}
    // blocked by the workspace `unsafe_code = "forbid"` lint).
    //
    // For the warn modes (auto_mint, warn_if_missing), the function reads the
    // cookie via `erly_cookie::read_default_ignore_perms`, which derives the
    // path from $HOME. In CI (and dev) that path exists; if it does not, the
    // function returns a path-resolution error rather than the cookie -- the
    // test accepts either a non-empty value or an Err from a missing HOME path.
    //
    // erly-cookie tests cover `read_from_path_ignore_perms` directly (including
    // the mode-0644 -> reads-anyway case) without the unsafe-code restriction.

    /// `fail_if_missing` with any bad-permission mode: refuse to start with a
    /// usage-class exit code and a message that mentions the problem.
    #[cfg(unix)]
    #[test]
    fn resolve_bad_perm_cookie_fail_if_missing_returns_error() {
        let result = resolve_bad_perm_cookie(0o644, CookieMode::FailIfMissing);
        assert!(
            result.is_err(),
            "fail_if_missing must return an error for bad permissions"
        );
        let err = result.unwrap_err();
        assert_eq!(
            err.code,
            crate::EXIT_USAGE,
            "bad-perm fail must be a usage-class exit"
        );
        assert!(
            err.message.contains("wrong access permissions"),
            "error message must describe the problem, got: {:?}",
            err.message
        );
        // The mode is reported in the message so the operator knows what to fix.
        assert!(
            err.message.contains("0o644"),
            "error message must include the bad mode, got: {:?}",
            err.message
        );
    }

    /// `auto_mint` does not return an error for bad permissions; it warns and
    /// tries to continue. If the cookie file exists (common in CI), we get a
    /// non-empty string back. If $HOME is unset / cookie absent, we may get
    /// a path-resolution error from `read_default_ignore_perms` -- that is a
    /// different code path (missing-file, not bad-perms) and is acceptable
    /// here: the point is we did NOT hard-fail with a usage error that matches
    /// `fail_if_missing`'s error signature.
    #[cfg(unix)]
    #[test]
    fn resolve_bad_perm_cookie_auto_mint_does_not_fail_like_fail_if_missing() {
        let result = resolve_bad_perm_cookie(0o644, CookieMode::AutoMint);
        // On error: must NOT be the "wrong access permissions / refusing to start"
        // message that fail_if_missing produces (it would be a NotFound-derived
        // message at most).
        if let Err(ref err) = result {
            assert!(
                !err.message.contains("refusing to start"),
                "auto_mint must not refuse to start for bad perms, got: {:?}",
                err.message
            );
        }
    }

    /// `warn_if_missing` does not return a fail-if-missing-style error.
    #[cfg(unix)]
    #[test]
    fn resolve_bad_perm_cookie_warn_if_missing_does_not_fail_like_fail_if_missing() {
        let result = resolve_bad_perm_cookie(0o666, CookieMode::WarnIfMissing);
        if let Err(ref err) = result {
            assert!(
                !err.message.contains("refusing to start"),
                "warn_if_missing must not refuse to start for bad perms, got: {:?}",
                err.message
            );
        }
    }

    /// Helper: write `content` to a new temp file with the given mode and return
    /// the `NamedTempFile`. Calls `read_from_path` and `read_from_path_ignore_perms`
    /// directly (no HOME manipulation needed).
    #[cfg(unix)]
    fn make_cookie_file_with_mode(content: &[u8], mode: u32) -> tempfile::NamedTempFile {
        use std::os::unix::fs::PermissionsExt;
        let mut f = tempfile::NamedTempFile::new().expect("create temp file");
        std::io::Write::write_all(&mut f, content).expect("write content");
        std::fs::set_permissions(f.path(), std::fs::Permissions::from_mode(mode))
            .expect("set permissions");
        f
    }

    /// Mode `0o600` is owner-only: `read_from_path` accepts it cleanly.
    #[cfg(unix)]
    #[test]
    fn cookie_mode_0600_is_accepted_by_erly_cookie() {
        let f = make_cookie_file_with_mode(b"GOODCOOKIE", 0o600);
        let result = erly_cookie::read_from_path(f.path());
        assert!(
            result.is_ok(),
            "mode 0600 must be accepted by erly-cookie, got: {result:?}"
        );
    }

    /// Mode `0o700` is owner-only (`& 0o077 == 0`): accepted.
    #[cfg(unix)]
    #[test]
    fn cookie_mode_0700_is_accepted_by_erly_cookie() {
        let f = make_cookie_file_with_mode(b"EXECCOOKIE", 0o700);
        let result = erly_cookie::read_from_path(f.path());
        assert!(
            result.is_ok(),
            "mode 0700 (owner-only, no group/other bits) must be accepted, got: {result:?}"
        );
    }

    /// Mode `0o666` triggers `BadPermissions` from `read_from_path`.
    #[cfg(unix)]
    #[test]
    fn cookie_mode_0666_triggers_bad_permissions() {
        let f = make_cookie_file_with_mode(b"BADCOOKIE", 0o666);
        let result = erly_cookie::read_from_path(f.path());
        assert!(
            matches!(result, Err(erly_cookie::CookieError::BadPermissions { .. })),
            "mode 0666 must trigger BadPermissions, got: {result:?}"
        );
    }

    /// `read_from_path_ignore_perms` reads a mode-0644 file successfully where
    /// `read_from_path` would refuse it. This is the erly-cookie surface that
    /// `resolve_bad_perm_cookie` uses for warn-and-continue.
    #[cfg(unix)]
    #[test]
    fn read_from_path_ignore_perms_reads_bad_mode_file() {
        let f = make_cookie_file_with_mode(b"PERMCOOKIE", 0o644);
        // Normal path refuses it.
        assert!(
            matches!(
                erly_cookie::read_from_path(f.path()),
                Err(erly_cookie::CookieError::BadPermissions { .. })
            ),
            "0o644 must fail with read_from_path"
        );
        // Ignore-perms path succeeds.
        let cookie = erly_cookie::read_from_path_ignore_perms(f.path())
            .expect("read_from_path_ignore_perms must succeed on 0o644");
        assert_eq!(cookie.as_atom().as_str(), "PERMCOOKIE");
    }

    // -- cookie auto-read precedence (#103) ------------------------------------
    //
    // These three tests confirm the end-to-end cookie resolution contract:
    //
    //  1. When `~/.erlang.cookie` exists with correct permissions (mode 0600),
    //     `erly_cookie::read_from_path` returns its exact content -- the same
    //     function `read_default()` calls internally before `run_node` uses
    //     the result.  No minting happens.
    //
    //  2. When the file is absent and `cookie_mode = auto_mint`,
    //     `resolve_missing_cookie` calls `erly_cookie::ensure_default()`, which
    //     itself tries to read before creating.  The result is a non-empty,
    //     freshly-minted cookie (or the existing one if `ensure_default` finds
    //     it between our `read_default` call and its own read attempt -- correct
    //     TOCTOU behaviour).
    //
    //  3. When the file is absent and `cookie_mode = warn_if_missing`,
    //     `resolve_missing_cookie` emits a tracing WARN and returns the
    //     empty-string sentinel without creating anything.
    //
    // HOME-manipulation tests (which require `unsafe { set_var }`) cannot live
    // here because the workspace `forbid(unsafe_code)` lint is in force.
    // The `erly-cookie` crate's `home_dependent_entry_points` test exercises
    // the full two-tier `read_default` path (HOME, XDG fallback, ensure_default)
    // in one serialised, safe block.  These tests validate the DREAM-cli-level
    // wiring above that layer.

    /// `~/.erlang.cookie` exists with mode 0600: `read_from_path` returns the
    /// exact content without minting.  This is the happy path that `read_default`
    /// follows, which `run_node` calls before ever reaching `resolve_missing_cookie`.
    #[cfg(unix)]
    #[test]
    fn cookie_read_precedence_mode_0600_returns_file_content() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("create tempdir");
        let path = dir.path().join(".erlang.cookie");
        // Write a known cookie value with OTP-compatible permissions.
        std::fs::write(&path, b"KNOWNVALUE").expect("write cookie");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("set mode 0600");

        // This is exactly what `read_default()` calls internally.
        let cookie = erly_cookie::read_from_path(&path).expect("mode 0600 cookie must be readable");
        assert_eq!(
            cookie.as_atom().as_str(),
            "KNOWNVALUE",
            "read_from_path must return the file content verbatim"
        );
    }

    /// `~/.erlang.cookie` missing, `cookie_mode = auto_mint`: mints a new
    /// cookie via `ensure_default`, which itself does a read-before-create.
    /// The result is non-empty -- either freshly minted or an existing file
    /// `ensure_default` found on its own read attempt.
    #[test]
    fn cookie_read_precedence_auto_mint_missing_mints_new_cookie() {
        // `resolve_missing_cookie(AutoMint)` calls `erly_cookie::ensure_default()`,
        // which reads first then mints if absent.  On a system with a writable
        // HOME this always returns a non-empty cookie.
        let result = resolve_missing_cookie(CookieMode::AutoMint);
        let cookie = result.unwrap_or_else(|e| {
            panic!(
                "auto_mint must succeed on a system with a writable HOME: {}",
                e.message
            )
        });
        assert!(
            !cookie.is_empty(),
            "auto_mint must return a non-empty cookie (minted or pre-existing)"
        );
    }

    /// `~/.erlang.cookie` missing, `cookie_mode = warn_if_missing`: emits a
    /// WARN and returns the empty-string sentinel without writing any file.
    #[test]
    fn cookie_read_precedence_warn_if_missing_returns_empty_sentinel() {
        let result = resolve_missing_cookie(CookieMode::WarnIfMissing);
        let cookie =
            result.unwrap_or_else(|e| panic!("warn_if_missing must not fail: {}", e.message));
        assert_eq!(
            cookie, "",
            "warn_if_missing must return the empty-string sentinel, not mint a cookie"
        );
    }

    // -- resolve_missing_cookie: each mode produces the expected outcome ------

    /// `auto_mint`: writes (or reuses) `~/.erlang.cookie` and returns a
    /// non-empty string. `erly_cookie::ensure_default` is idempotent -- it
    /// reuses an existing cookie if one is present, so calling this in the
    /// test suite is safe even in CI. The only observable side-effect is that
    /// `~/.erlang.cookie` may be created (which OTP itself would create on
    /// first `erl` invocation in the same environment).
    #[test]
    fn resolve_missing_cookie_auto_mint_returns_non_empty_cookie() {
        let result = resolve_missing_cookie(CookieMode::AutoMint);
        let cookie = result.unwrap_or_else(|e| {
            panic!(
                "auto_mint must succeed on a system with a writable HOME: {}",
                e.message
            )
        });
        assert!(
            !cookie.is_empty(),
            "auto_mint must return a non-empty cookie, got empty"
        );
    }

    /// `warn_if_missing`: returns an empty string without minting or writing
    /// anything.
    #[test]
    fn resolve_missing_cookie_warn_if_missing_returns_empty_string() {
        let result = resolve_missing_cookie(CookieMode::WarnIfMissing);
        let cookie =
            result.unwrap_or_else(|e| panic!("warn_if_missing must not fail: {}", e.message));
        assert_eq!(
            cookie, "",
            "warn_if_missing must return the empty-string sentinel"
        );
    }

    /// `fail_if_missing`: returns a [`DaemonError`] with a meaningful message.
    #[test]
    fn resolve_missing_cookie_fail_if_missing_returns_error() {
        let result = resolve_missing_cookie(CookieMode::FailIfMissing);
        assert!(result.is_err(), "fail_if_missing must return an error");
        let err = result.unwrap_err();
        assert!(
            err.message.contains("fail_if_missing"),
            "error message must mention the mode, got: {:?}",
            err.message
        );
        // The error is a usage-class exit (EXIT_USAGE = 2).
        assert_eq!(err.code, crate::EXIT_USAGE);
    }

    // -- warn_if_empty_cookie --------------------------------------------------
    //
    // `warn_if_empty_cookie` cannot capture the tracing event in a unit test
    // without pulling in `tracing-subscriber` as a dev-dep (which the crate does
    // not currently have).  We test the contract -- returns true iff cookie is
    // empty -- which is sufficient to prove the warning branch is reachable and
    // that non-empty cookies do not trigger it.

    /// Empty string triggers the warning and returns `true`.
    #[test]
    fn warn_if_empty_cookie_returns_true_for_empty() {
        assert!(
            warn_if_empty_cookie(""),
            "empty cookie must trigger the warning"
        );
    }

    /// Non-empty cookie does not trigger the warning.
    #[test]
    fn warn_if_empty_cookie_returns_false_for_non_empty() {
        assert!(
            !warn_if_empty_cookie("SECRETCOOKIE"),
            "non-empty cookie must not trigger the warning"
        );
    }

    /// A cookie with only whitespace is still non-empty (erly-cookie's
    /// `validate_cookie_bytes` allows space in the body range 0x20..=0x7E).
    /// The empty-cookie guard fires only on a zero-length string, not on a
    /// whitespace-only one; that is intentional: the erly-cookie crate already
    /// rejects empty files via `CookieError::EmptyCookie` before we ever reach
    /// this check.
    #[test]
    fn warn_if_empty_cookie_returns_false_for_whitespace_only() {
        assert!(
            !warn_if_empty_cookie("   "),
            "whitespace-only cookie is not the empty-string sentinel"
        );
    }

    // -- configure_init_args: progname synthesis ---------------------------------

    /// Helper: construct a bare-minimum `DaemonArgs` with no flags set.
    fn bare_daemon_args() -> DaemonArgs {
        DaemonArgs {
            config: None,
            name: None,
            cookie: None,
            log_level: None,
            beam_env: BeamEnvMode::Inherit,
            beam_env_set: Vec::new(),
            release_root: None,
            otp_root: None,
            vm_args: None,
            sys_config: Vec::new(),
            boot_app: Vec::new(),
            boot: None,
            boot_var: Vec::new(),
            start: Vec::new(),
            listen_port: None,
            epmd_address: None,
            epmd_mode: None,
            epmd_start_command: None,
            shutdown_time: None,
            healthz_addr: None,
            check: false,
            shell: false,
            eval_erlangrc: false,
            loaded_sys_config: None,
            crashdump_format: None,
            erl_flags: Vec::new(),
            erlexec_prepared: false,
        }
    }

    #[test]
    fn seed_init_script_name_caches_the_default_boot_path() {
        let otp = tempfile::TempDir::new().unwrap();
        let bin = otp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let start = bin.join("start.boot");
        std::fs::write(&start, b"").unwrap();

        let mut args = bare_daemon_args();
        args.otp_root = Some(otp.path().to_string_lossy().into_owned());
        let bundle = dreamvm_code_server::RuntimeBundle::minimal(
            dreamvm_code_server::ApplicationBundle::empty(),
        );
        let mut scheduler = test_scheduler();

        seed_init_script_name(&mut scheduler, &args, &bundle).unwrap();

        assert_eq!(
            scheduler.init_args().script_name(),
            Some(start.to_string_lossy().as_ref())
        );
    }

    #[tokio::test]
    async fn static_distribution_publishes_the_registered_creation() {
        let node_name = "static_identity@127.0.0.1";
        let args = bare_daemon_args();
        let mut config = VmConfig {
            node: Some(node_name.to_owned()),
            cookie: Some("static_identity_cookie".to_owned()),
            ..VmConfig::default()
        };
        config.dist.epmd = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
        config.dist.epmd_mode = EpmdMode::Embedded;
        let mut scheduler = Scheduler::new(AtomTable::default(), crate::build_bif_table());
        let before_activation = scheduler.eval_handle();

        assert_eq!(
            before_activation
                .vm_identity_domain()
                .wire_identity()
                .creation(),
            0
        );
        let distribution =
            start_static_configured_distribution(&mut scheduler, &args, &config, node_name)
                .await
                .expect("static distribution starts against a private EPMD");
        let registered_creation = distribution.node().node_creation();

        assert_ne!(
            registered_creation, 0,
            "the private EPMD assigns a live creation"
        );
        assert_eq!(
            before_activation
                .vm_identity_domain()
                .wire_identity()
                .node()
                .as_str(),
            node_name
        );
        assert_eq!(
            before_activation
                .vm_identity_domain()
                .wire_identity()
                .creation(),
            registered_creation,
            "the statically configured activation must replace boot creation 0"
        );

        distribution.finish_shutdown().await;
        assert_eq!(
            before_activation
                .vm_identity_domain()
                .wire_identity()
                .node()
                .as_str(),
            "nonode@nohost",
            "full static shutdown returns the still-running scheduler domain to dormant"
        );
        assert_eq!(
            before_activation
                .vm_identity_domain()
                .wire_identity()
                .creation(),
            0
        );
    }

    #[tokio::test]
    async fn static_distribution_bind_failure_keeps_the_prior_snapshot() {
        let node_name = "static_failure@127.0.0.1";
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("reserve a distribution port");
        let occupied_port = listener.local_addr().expect("reserved address").port();
        let args = bare_daemon_args();
        let mut config = VmConfig {
            node: Some(node_name.to_owned()),
            cookie: Some("static_failure_cookie".to_owned()),
            ..VmConfig::default()
        };
        config.dist.erl_dist_port = Some(occupied_port);
        let mut scheduler = Scheduler::new(AtomTable::default(), crate::build_bif_table());
        let before_activation = scheduler.eval_handle().vm_identity_domain().wire_identity();

        let error =
            match start_static_configured_distribution(&mut scheduler, &args, &config, node_name)
                .await
            {
                Ok(distribution) => {
                    distribution.finish_shutdown().await;
                    panic!("an occupied fixed distribution port must reject activation");
                }
                Err(error) => error,
            };

        assert!(error.message.contains("dist listen failed"));
        assert_eq!(
            scheduler.eval_handle().vm_identity_domain().wire_identity(),
            before_activation,
            "a failed static activation must not publish a new snapshot"
        );
    }

    #[tokio::test]
    async fn rejected_on_demand_start_keeps_preexisting_handles_dormant() {
        let mut scheduler = test_scheduler();
        scheduler.set_init_args(dreamvm_interp::InitArgs::from_pairs([(
            "no_epmd",
            Vec::<String>::new(),
        )]));
        let before_activation = scheduler.eval_handle();
        let prior = before_activation.vm_identity_domain().wire_identity();
        let (reply, _reply_rx) = tokio::sync::oneshot::channel();
        let request = dreamvm_bif_erlang::NetKernelStartReq {
            name: "rejected".to_owned(),
            opts: dreamvm_bif_erlang::NetKernelStartOpts {
                longnames: false,
                ..Default::default()
            },
            reply,
        };

        let error = match bring_up_on_demand_dist(
            &mut scheduler,
            &request,
            None,
            &tokio::runtime::Handle::current(),
        )
        .await
        {
            Ok((distribution, _)) => {
                distribution.runtime.finish_shutdown().await;
                panic!("-no_epmd rejects the EPMD-backed on-demand carrier");
            }
            Err(error) => error,
        };

        assert_eq!(error, "nodistribution");
        assert_eq!(
            before_activation.vm_identity_domain().wire_identity(),
            prior,
            "a rejected on-demand activation must not mutate retained handles"
        );
    }

    #[test]
    fn release_layout_supplies_the_generated_launcher_defaults() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let version_dir = root.join("releases/1.2.3");
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::create_dir_all(&version_dir).unwrap();
        let boot = version_dir.join("start.boot");
        let sys_config = version_dir.join("sys.config");
        let vm_args = version_dir.join("vm.args");
        std::fs::write(&boot, b"").unwrap();
        std::fs::write(&sys_config, b"[]").unwrap();
        std::fs::write(&vm_args, b"").unwrap();
        let layout = crate::release_layout::ReleaseLayout {
            release_root: root.to_path_buf(),
            release_vsn: "1.2.3".to_owned(),
            release_name: "myapp".to_owned(),
            sys_config,
            vm_args,
            boot: boot.clone(),
        };
        let mut args = bare_daemon_args();
        args.beam_env = BeamEnvMode::Empty;

        apply_release_layout_defaults(&mut args, &layout);

        assert_eq!(args.boot.as_deref(), Some(boot.as_path()));
        assert_eq!(
            args.boot_var,
            vec![
                "RELEASE_LIB".to_owned(),
                root.join("lib").to_string_lossy().into_owned()
            ]
        );
        assert!(
            args.beam_env_set
                .contains(&format!("RELEASE_ROOT={}", root.to_string_lossy()))
        );
        assert!(args.beam_env_set.contains(&format!(
            "RELEASE_SYS_CONFIG={}",
            version_dir.join("sys").to_string_lossy()
        )));

        let config = VmConfig {
            node: Some("myapp@host".to_owned()),
            cookie: Some("secret".to_owned()),
            ..VmConfig::default()
        };
        apply_resolved_release_environment(&mut args, &layout, &config);
        assert!(args.beam_env_set.contains(&"RELEASE_NAME=myapp".to_owned()));
        assert!(
            args.beam_env_set
                .contains(&"RELEASE_NODE=myapp@host".to_owned())
        );
        assert!(
            args.beam_env_set
                .contains(&"RELEASE_COOKIE=secret".to_owned())
        );
    }

    #[test]
    fn release_layout_does_not_replace_explicit_launcher_settings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let version_dir = root.join("releases/1.2.3");
        std::fs::create_dir_all(&version_dir).unwrap();
        let layout = crate::release_layout::ReleaseLayout {
            release_root: root.to_path_buf(),
            release_vsn: "1.2.3".to_owned(),
            release_name: "myapp".to_owned(),
            sys_config: version_dir.join("sys.config"),
            vm_args: version_dir.join("vm.args"),
            boot: version_dir.join("start.boot"),
        };
        let mut args = bare_daemon_args();
        args.beam_env = BeamEnvMode::Empty;
        args.boot = Some(root.join("custom.boot"));
        args.boot_var = vec!["RELEASE_LIB".to_owned(), "/custom/lib".to_owned()];
        args.beam_env_set = vec!["RELEASE_ROOT=/custom/root".to_owned()];

        apply_release_layout_defaults(&mut args, &layout);

        assert_eq!(args.boot, Some(root.join("custom.boot")));
        assert_eq!(
            args.boot_var,
            vec!["RELEASE_LIB".to_owned(), "/custom/lib".to_owned()]
        );
        let release_roots = args
            .beam_env_set
            .iter()
            .filter(|value| value.starts_with("RELEASE_ROOT="))
            .collect::<Vec<_>>();
        assert_eq!(release_roots.len(), 1);
        assert_eq!(release_roots[0], "RELEASE_ROOT=/custom/root");
    }

    #[test]
    fn release_runtime_config_reports_an_unwritable_release_tmp() {
        let tmp = tempfile::TempDir::new().unwrap();
        let version_dir = tmp.path().join("releases/1.2.3");
        std::fs::create_dir_all(&version_dir).unwrap();
        let sys_config = version_dir.join("sys.config");
        std::fs::write(
            &sys_config,
            b"%% RUNTIME_CONFIG=true\n[{myapp, [{port, 8080}]}].",
        )
        .unwrap();
        let blocked = tmp.path().join("not-a-directory");
        std::fs::write(&blocked, b"occupied").unwrap();
        let layout = crate::release_layout::ReleaseLayout {
            release_root: tmp.path().to_path_buf(),
            release_vsn: "1.2.3".to_owned(),
            release_name: "myapp".to_owned(),
            sys_config,
            vm_args: version_dir.join("vm.args"),
            boot: version_dir.join("start.boot"),
        };
        let mut args = bare_daemon_args();
        args.beam_env = BeamEnvMode::Empty;
        args.beam_env_set = vec![format!("RELEASE_TMP={}", blocked.display())];

        let error = prepare_release_runtime_config(&mut args, &layout)
            .expect_err("a regular file cannot serve as RELEASE_TMP");
        assert!(error.message.contains("RELEASE_TMP"));
        assert!(error.message.contains("writable directory"));
        assert!(error.message.contains(&blocked.display().to_string()));
    }

    #[test]
    fn beam_environment_policy_builds_a_curated_vm_table() {
        let environment = build_beam_environment(
            BeamEnvMode::Empty,
            &["MODE=dev".into(), "TOKEN=a=b".into(), "MODE=test".into()],
        )
        .expect("valid CLI environment");

        assert_eq!(environment.snapshot().len(), 2);
        assert_eq!(
            environment.get("MODE").as_deref(),
            Some(std::ffi::OsStr::new("test"))
        );
        assert_eq!(
            environment.get("TOKEN").as_deref(),
            Some(std::ffi::OsStr::new("a=b"))
        );
        assert_eq!(environment.get("PATH"), None);
    }

    #[test]
    fn beam_environment_policy_reports_malformed_assignments() {
        let missing_equals = build_beam_environment(BeamEnvMode::Empty, &["MODE".into()])
            .expect_err("assignment without '=' must fail");
        assert!(missing_equals.message.contains("NAME=VALUE"));

        let empty_name = build_beam_environment(BeamEnvMode::Empty, &["=value".into()])
            .expect_err("empty variable name must fail");
        assert!(empty_name.message.contains("non-empty"));
    }

    #[test]
    fn inherited_environment_without_home_keeps_self_tools_usable() {
        let environment = dreamvm_resources::env_store::EnvStore::from_pairs([
            ("PATH", "/usr/local/bin:/usr/bin"),
            ("MODE", "test"),
        ]);

        let guard = expose_self_tool_commands(&environment, BeamEnvMode::Inherit)
            .expect("inherited VM must prepare its child-tool entry points")
            .expect("missing HOME must retain a private runtime directory");
        let path = environment.get("PATH").expect("PATH must remain set");
        let first = std::env::split_paths(&path)
            .next()
            .expect("PATH must contain the private tool directory");
        let elixir = first.join("elixir");
        assert_eq!(
            elixir.file_name().and_then(|name| name.to_str()),
            Some("elixir")
        );
        assert!(elixir.canonicalize().is_ok());

        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        for name in crate::link_cmd::COMPAT_BASENAMES {
            assert_eq!(first.join(name).canonicalize().unwrap(), executable);
        }
        assert_eq!(
            environment.get("HOME").as_deref(),
            Some(guard.path().join("home").as_os_str())
        );
        assert_eq!(
            environment.get("MODE").as_deref(),
            Some(std::ffi::OsStr::new("test"))
        );
    }

    #[test]
    fn empty_environment_uses_a_private_self_tool_path() {
        let explicit_path = tempfile::TempDir::new().unwrap();
        let environment = build_beam_environment(
            BeamEnvMode::Empty,
            &[
                "EXPLICIT=kept".into(),
                format!("PATH={}", explicit_path.path().display()),
            ],
        )
        .unwrap();

        let guard = expose_self_tool_commands(&environment, BeamEnvMode::Empty)
            .expect("hermetic VM must prepare its child-tool entry points")
            .expect("hermetic VM must use a private tool directory");
        let paths: Vec<_> = std::env::split_paths(&environment.get("PATH").unwrap()).collect();
        let tool_path = guard.path().join("bin");
        assert_eq!(paths, [tool_path.as_path(), explicit_path.path()]);
        assert_eq!(
            environment.get("EXPLICIT").as_deref(),
            Some(std::ffi::OsStr::new("kept"))
        );
        assert_eq!(
            environment.get("HOME").as_deref(),
            Some(guard.path().join("home").as_os_str())
        );

        let mut actual: Vec<_> = std::fs::read_dir(&tool_path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        actual.sort();
        // The compat basenames PLUS the launcher's own name, which is what OTP
        // resolves when it re-execs the emulator through `progname`. Under
        // `cargo test` that name is the test binary rather than `dreamvm`, so
        // it is read from the same source the installer uses instead of being
        // hardcoded.
        let mut expected: Vec<_> = crate::link_cmd::COMPAT_BASENAMES
            .iter()
            .map(std::ffi::OsString::from)
            .collect();
        let launcher = std::ffi::OsString::from(invoked_program_name());
        if !expected.contains(&launcher) {
            expected.push(launcher.clone());
        }
        expected.sort();
        assert_eq!(actual, expected);
        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        for name in crate::link_cmd::COMPAT_BASENAMES {
            assert_eq!(tool_path.join(name).canonicalize().unwrap(), executable);
        }
        // The launcher entry must reach the same executable, or
        // `os:find_executable(progname)` resolves to something else.
        assert_eq!(
            tool_path.join(&launcher).canonicalize().unwrap(),
            executable,
            "the launcher's own basename must start this executable"
        );
    }

    #[test]
    fn either_environment_mode_preserves_an_explicit_home() {
        for mode in [BeamEnvMode::Inherit, BeamEnvMode::Empty] {
            let explicit_home = tempfile::TempDir::new().unwrap();
            let environment =
                build_beam_environment(mode, &[format!("HOME={}", explicit_home.path().display())])
                    .unwrap();

            let _guard = expose_self_tool_commands(&environment, mode)
                .expect("VM must prepare its child-tool entry points");
            assert_eq!(
                environment.get("HOME").as_deref(),
                Some(explicit_home.path().as_os_str())
            );
        }
    }

    /// Helper: build a minimal Scheduler for testing `configure_init_args`.
    fn test_scheduler() -> dreamvm_sched::Scheduler {
        dreamvm_sched::Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            crate::build_bif_table(),
        )
    }

    #[test]
    fn disk_erts_preloaded_cohort_is_exact_current_dispatch_before_admission() {
        let Some(root) = discover_otp_root_auto() else {
            eprintln!("skip: pinned OTP installation is unavailable");
            return;
        };
        let ebins = otp_lib_ebins_on_disk(&root).expect("pinned OTP has library ebins");
        let erts_ebin = ebins
            .iter()
            .find(|path| {
                path.parent()
                    .and_then(Path::file_name)
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|name| name.starts_with("erts-"))
            })
            .expect("pinned OTP has one ERTS preloaded ebin");
        let mut names = std::fs::read_dir(erts_ebin)
            .expect("read pinned ERTS ebin")
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                (path.extension().and_then(std::ffi::OsStr::to_str) == Some("beam"))
                    .then(|| {
                        erly_symbols::Atom::from_utf8(path.file_stem()?.to_str()?.as_bytes()).ok()
                    })
                    .flatten()
            })
            .collect::<Vec<_>>();
        names.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        assert!(!names.is_empty(), "pinned ERTS preload cohort is nonempty");

        let mut scheduler = test_scheduler();
        init_otp_sticky_and_preloaded(&mut scheduler, &ebins, &ebins, None)
            .expect("the pinned ERTS preload cohort activates before admission");

        for name in &names {
            let index = scheduler
                .atom_table()
                .existing(name.as_str())
                .expect("preloaded activation admits the module atom");
            let server = scheduler.code_server();
            assert!(server.is_preloaded(name), "{name} is reporting-preloaded");
            assert!(server.is_flagged_sticky(name), "{name} is flagged sticky");
            assert!(server.is_sticky(name), "{name} is loaded and sticky");
            assert!(server.is_curr_loaded(name), "{name} is physically current");
            assert!(matches!(
                server.source_path(name),
                Some(dreamvm_code_server::LoadedFilename::Atom(source)) if source == "preloaded"
            ));
            let callable = server
                .acquire_current_for_dispatch(name)
                .expect("every preloaded wrapper is callable current");
            drop(server);
            let dispatch = scheduler
                .acquire_current_dispatch_module(&index)
                .expect("every preloaded wrapper is scheduler dispatch current");
            assert!(std::sync::Arc::ptr_eq(&callable, &dispatch));
        }

        let lists = erly_symbols::Atom::from_utf8(b"lists").expect("static atom");
        let lists_index = scheduler
            .atom_table()
            .existing("lists")
            .expect("sticky-dir enumeration admits the lists atom");
        let server = scheduler.code_server();
        assert!(server.is_flagged_sticky(&lists));
        assert!(!server.is_preloaded(&lists));
        assert!(!server.is_curr_loaded(&lists));
        drop(server);
        assert!(
            scheduler
                .acquire_current_dispatch_module(&lists_index)
                .is_none()
        );
    }

    #[cfg(feature = "embedded-otp")]
    #[test]
    fn headless_otp_bundle_preloads_erts_without_installing_stdlib_paths() {
        let otp = crate::embedded_otp::embedded_otp_zip()
            .expect("the embedded-otp feature supplies the pinned archive");
        let bundle = dreamvm_code_server::RuntimeBundle::otp(
            otp,
            dreamvm_code_server::ApplicationBundle::empty(),
        )
        .expect("the build-validated embedded OTP archive remains valid");
        let mut scheduler = test_scheduler();

        configure_code_path(
            &mut scheduler,
            &bare_daemon_args(),
            &VmConfig::default(),
            None,
            &bundle,
        )
        .expect("a headless OTP bundle eagerly activates its ERTS cohort");

        assert!(
            !scheduler
                .code_path()
                .get_path()
                .iter()
                .any(|path| is_app_ebin(path, "kernel") || is_app_ebin(path, "stdlib")),
            "headless preload selection must not install ordinary OTP library paths"
        );
        let erlang = erly_symbols::Atom::from_utf8(b"erlang").expect("static atom");
        let erlang_index = scheduler
            .atom_table()
            .existing("erlang")
            .expect("headless preload activation admits erlang");
        let lists = erly_symbols::Atom::from_utf8(b"lists").expect("static atom");
        let server = scheduler.code_server();
        assert!(server.is_preloaded(&erlang));
        assert!(server.is_curr_loaded(&erlang));
        assert!(server.is_sticky(&erlang));
        assert!(!server.is_flagged_sticky(&lists));
        let callable = server
            .acquire_current_for_dispatch(&erlang)
            .expect("headless erlang wrapper is callable current");
        drop(server);
        let dispatch = scheduler
            .acquire_current_dispatch_module(&erlang_index)
            .expect("headless erlang wrapper is dispatch current");
        assert!(std::sync::Arc::ptr_eq(&callable, &dispatch));
    }

    #[test]
    fn preseeded_kernel_path_does_not_suppress_erts_preload_or_expand_stdlib() {
        if std::env::var_os("DREAM_OTP_ROOT").is_some() {
            eprintln!("skip: DREAM_OTP_ROOT explicitly selects an OTP runtime");
            return;
        }
        let Some(root) = discover_otp_root_auto() else {
            eprintln!("skip: pinned OTP installation is unavailable");
            return;
        };
        let ebins = otp_lib_ebins_on_disk(&root).expect("pinned OTP has library ebins");
        let kernel = ebins
            .iter()
            .find(|path| is_app_ebin(path, "kernel"))
            .expect("pinned OTP has a kernel ebin")
            .clone();
        let config = VmConfig {
            code_paths: vec![kernel.clone()],
            ..VmConfig::default()
        };
        let bundle = dreamvm_code_server::RuntimeBundle::minimal(
            dreamvm_code_server::ApplicationBundle::empty(),
        );
        let mut scheduler = test_scheduler();

        configure_code_path(&mut scheduler, &bare_daemon_args(), &config, None, &bundle)
            .expect("the preseeded kernel path identifies its sibling ERTS preload source");

        let path = scheduler.code_path();
        assert!(path.get_path().contains(&kernel));
        assert!(
            !path
                .get_path()
                .iter()
                .any(|entry| is_app_ebin(entry, "stdlib")),
            "preload source selection must not expand a headless configured code path"
        );
        drop(path);
        let erlang = erly_symbols::Atom::from_utf8(b"erlang").expect("static atom");
        let server = scheduler.code_server();
        assert!(server.is_preloaded(&erlang));
        assert!(server.is_curr_loaded(&erlang));
    }

    #[test]
    fn headless_minimal_bundle_does_not_fabricate_erts_preloaded_code() {
        if std::env::var_os("DREAM_OTP_ROOT").is_some() {
            eprintln!("skip: DREAM_OTP_ROOT explicitly selects an OTP runtime");
            return;
        }
        let bundle = dreamvm_code_server::RuntimeBundle::minimal(
            dreamvm_code_server::ApplicationBundle::empty(),
        );
        let mut scheduler = test_scheduler();

        configure_code_path(
            &mut scheduler,
            &bare_daemon_args(),
            &VmConfig::default(),
            None,
            &bundle,
        )
        .expect("a native-only headless runtime needs no OTP source");

        let erlang = erly_symbols::Atom::from_utf8(b"erlang").expect("static atom");
        let server = scheduler.code_server();
        assert!(!server.is_preloaded(&erlang));
        assert!(!server.is_curr_loaded(&erlang));
    }

    /// `configure_init_args` always seeds `progname` when no `-progname` flag
    /// was supplied by the operator, and the value is a bare program NAME
    /// rather than a path.
    ///
    /// OTP contract: `init:get_argument(progname)` returns `{ok, [[Name]]}`
    /// where `Name` is the program that started the Erlang system. OTP's
    /// launcher sets it from `PROGNAME="${0##*/}"`
    /// (`erts/etc/unix/erl.src.src`) and defaults to the literal `"erl"`
    /// (`DEFAULT_PROGNAME` in `erlexec.c`), so it is never a filesystem path.
    /// Consumers rely on that: `argparse:format_help/2` compares it against the
    /// head of the command path, and emitting a path there raised
    /// `{badkey, _}` where OTP rendered usage text.
    ///
    /// Without the injection, `peer.erl::exec/0` gets `error` and falls through
    /// to `default_erts()`, which tries to spawn via `erlexec` -- absent in
    /// DREAM. A name still satisfies it, because `exec/0` resolves through
    /// `os:find_executable/1`.
    ///
    /// Reference: `erts/etc/common/erlexec.c` (add_Eargs("-progname")),
    /// `erts/etc/unix/erl.src.src`, `lib/stdlib/src/peer.erl::exec/0`.
    #[test]
    fn configure_init_args_seeds_progname_when_absent() {
        let args = bare_daemon_args();
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();
        let occurrences = init_args
            .get("progname")
            .expect("progname must be present after configure_init_args");

        // Exactly one occurrence (the synthetic entry).
        assert_eq!(
            occurrences.len(),
            1,
            "expected exactly one progname occurrence, got {}",
            occurrences.len()
        );

        // The occurrence must have exactly one value -- the path.
        let values = &occurrences[0];
        assert_eq!(
            values.len(),
            1,
            "progname occurrence must have exactly one value, got {:?}",
            values
        );

        // A program NAME, never a path: OTP's launcher passes the basename of
        // argv[0], and consumers compare the value rather than only executing
        // it.
        let progname = &values[0];
        assert!(
            !progname.is_empty(),
            "progname value must not be empty, got empty string"
        );
        assert!(
            !progname.contains(std::path::MAIN_SEPARATOR),
            "progname must be a bare program name, got {progname:?}"
        );
    }

    // -- configure_init_args: interactive-shell flag wiring -------------------
    //
    // The `--shell` boolean on `DaemonArgs` flows through to
    // `InitArgs::interactive_shell`, which is the substrate switch the
    // `init:get_argument(user)` arm checks in `dreamvm-interp`; see
    // `docs/design/observability/interactive-erl-shell.md`.

    /// `--shell` off (the default): `InitArgs::interactive_shell` is false,
    /// selecting the default no-TTY `dreamvm_user_io` process.
    #[test]
    fn configure_init_args_interactive_shell_off_by_default() {
        let args = bare_daemon_args();
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        assert!(
            !sched.init_args().interactive_shell,
            "InitArgs::interactive_shell must default to false"
        );
    }

    /// `--shell` on: `InitArgs::interactive_shell` is true so the
    /// `init:get_argument(user)` arm drops the `dreamvm_user_io` injection
    /// and `user_sup` falls through to `{user_drv, start, []}`.
    #[test]
    fn configure_init_args_interactive_shell_on_when_args_shell_set() {
        let mut args = bare_daemon_args();
        args.shell = true;
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        assert!(
            sched.init_args().interactive_shell,
            "InitArgs::interactive_shell must be true after --shell is supplied"
        );
    }

    // -- erl_shim_wants_shell: OTP's shell-unless-suppressed default ----------

    fn flags(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(|t| t.to_string()).collect()
    }

    /// The resolver already reports the hostname short (`inet_db:gethostname/0`
    /// splits at the first dot), so the fallback only fires when there is no
    /// hostname at all -- and it must shorten `$HOSTNAME` the same way, since
    /// that variable commonly carries an FQDN.
    #[test]
    fn the_shell_hostname_fallback_only_fires_without_a_resolver_hostname() {
        let shell = || Some("shell.example.test".to_owned());
        assert_eq!(hostname_or_fallback("host".to_owned(), shell()), "host");
        // `inet_config:set_hostname({ok,[]})` names an unreadable hostname
        // "nohost"; that is the sentinel, not a real host to name a node after.
        assert_eq!(hostname_or_fallback("nohost".to_owned(), shell()), "shell");
        assert_eq!(hostname_or_fallback(String::new(), shell()), "shell");
        assert_eq!(hostname_or_fallback(String::new(), None), "localhost");
    }

    #[test]
    fn resolve_config_selects_sname_for_mixed_inline_node_flags_in_either_order() {
        for tokens in [
            &["-name", "long@host", "-sname", "short"][..],
            &["-sname", "short", "-name", "long@host"][..],
        ] {
            let mut args = bare_daemon_args();
            args.erl_flags = flags(tokens);

            let config = resolve_config(&args, None).expect("inline flags resolve");
            assert_eq!(config.node.as_deref(), Some("short"));
            assert_eq!(config.node_name_mode, NodeNameMode::Short);
        }
    }

    #[test]
    fn resolve_config_preserves_name_mode_from_vm_args_only() {
        for (line, expected_node, expected_mode) in [
            ("-name long\n", "long", NodeNameMode::Long),
            ("-sname short\n", "short", NodeNameMode::Short),
        ] {
            let tmp = tempfile::TempDir::new().unwrap();
            let vm_args = tmp.path().join("vm.args");
            std::fs::write(&vm_args, line).unwrap();
            let mut args = bare_daemon_args();
            args.vm_args = Some(vm_args);

            let config = resolve_config(&args, None).expect("vm.args resolves");
            assert_eq!(config.node.as_deref(), Some(expected_node));
            assert_eq!(config.node_name_mode, expected_mode);
        }
    }

    // -- configure_init_args: B-DIST dist-flag withholding --------------------
    //
    // When DREAM owns native distribution (`native_dist_owns = true`, i.e. a
    // node name resolved), `-name`/`-sname`/`-proto_dist` must NOT reach the OTP
    // init args -- otherwise `erl_distribution:start_link/0` reads
    // `init:get_argument(sname|name)`, starts OTP's `net_kernel`, and that hits
    // the deliberate `prim_inet` `eafnosupport` stub, crashing the kernel app.
    // See `configure_init_args`'s doc + `erl_distribution.erl:37-38,110-132`.

    /// With `native_dist_owns = true`, the `-sname` flag is withheld from the
    /// init args so OTP's `erl_distribution:start_link/0` returns `ignore` and
    /// `net_kernel` never starts.
    #[test]
    fn configure_init_args_withholds_sname_when_native_dist_owns() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&["-sname", "dreamtest", "-proto_dist", "inet_tcp"]);
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, true, Some(NodeNameMode::Short))
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();
        assert!(
            init_args.get("sname").is_none(),
            "-sname must be withheld from init args when DREAM owns native dist"
        );
        assert!(
            init_args.get("proto_dist").is_none(),
            "-proto_dist must be withheld in lockstep with the dist trigger"
        );
        assert_eq!(init_args.node_name_mode(), Some(NodeNameMode::Short));
    }

    /// With `native_dist_owns = true`, a long `-name` is withheld the same way.
    #[test]
    fn configure_init_args_withholds_name_when_native_dist_owns() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&["-name", "dreamtest@127.0.0.1"]);
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, true, Some(NodeNameMode::Long))
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        assert!(
            sched.init_args().get("name").is_none(),
            "-name must be withheld from init args when DREAM owns native dist"
        );
        assert_eq!(sched.init_args().node_name_mode(), Some(NodeNameMode::Long));
    }

    /// With `native_dist_owns = false` (no node name -- non-distributed boot),
    /// `-sname` is left untouched in the init args so behaviour is unchanged for
    /// any path that does not bring up native distribution.
    #[test]
    fn configure_init_args_keeps_sname_when_native_dist_not_owned() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&["-sname", "dreamtest"]);
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();
        let occ = init_args
            .get("sname")
            .expect("-sname must be preserved when DREAM does not own native dist");
        assert_eq!(occ[0], vec!["dreamtest".to_string()]);
    }

    /// Bare `erl` (no flags) opens a shell, exactly like OTP.
    #[test]
    fn erl_shim_bare_invocation_wants_shell() {
        assert!(erl_shim_wants_shell(&[]));
    }

    #[test]
    fn terminal_init_halt_prevents_shell_release() {
        assert!(erl_shim_halts_before_shell(&flags(&[
            "-s",
            "ct_run",
            "script_start",
            "-s",
            "erlang",
            "halt",
            "-help",
        ])));
        assert!(!erl_shim_halts_before_shell(&flags(&[
            "-s",
            "ct_run",
            "script_start",
            "-help",
        ])));
        assert!(!erl_shim_halts_before_shell(&flags(&[
            "-extra", "-s", "erlang", "halt",
        ])));
    }

    /// `dreamvm erl` computes its shell flag from `erl_shim_wants_shell` so the
    /// `Command::Erl` arm in main.rs no longer hardcodes `shell = true`. Bare
    /// `dreamvm erl` keeps the REPL on; `dreamvm erl -noshell ...` defers to the
    /// flag-derived decision (off) so the no-TTY latin1 stdio server is
    /// installed instead of the interactive UTF-8 `user_drv`. Guards the
    /// `-noshell` ~ts down-code fix without an OTP install.
    #[test]
    fn dream_erl_arm_shell_flag_follows_suppressors() {
        // The `dreamvm erl` arm computes `args.shell || erl_shim_wants_shell(flags)`;
        // args.shell defaults false, so the flag scan decides. Bare `dreamvm erl`:
        // shell on.
        assert!(erl_shim_wants_shell(&[]));
        // `dreamvm erl -noshell -eval '...'`: shell off.
        assert!(!erl_shim_wants_shell(&flags(&["-noshell", "-eval", "ok"])));
        // `dreamvm erl -noinput`: shell off.
        assert!(!erl_shim_wants_shell(&flags(&["-noinput"])));
    }

    /// Distribution flags alone do not suppress the shell:
    /// `erl -sname fred` is still interactive in OTP.
    #[test]
    fn erl_shim_distribution_flags_keep_shell() {
        assert!(erl_shim_wants_shell(&flags(&[
            "-sname",
            "fred",
            "-setcookie",
            "biscuits"
        ])));
    }

    /// Each user_sup-recognised suppressor (at its matching arity) turns
    /// the shell off, plus the flags erlexec rewrites into `-noshell`.
    #[test]
    fn erl_shim_suppressor_flags_disable_shell() {
        let suppressors: &[&[&str]] = &[
            &["-noshell"],
            &["-noinput"],
            &["-nouser"],
            &["-detached"],
            &["-user", "elixir"],
            &["-master", "n@h"],
            &["-make"],
            &["-compile", "mod.erl"],
            &["-S", "escript", "main"],
            &["-configfd", "0"],
        ];
        for tokens in suppressors {
            assert!(
                !erl_shim_wants_shell(&flags(tokens)),
                "{tokens:?} must suppress the interactive shell"
            );
        }
    }

    /// `user_sup:check_flags/3` clauses match at exact arity only:
    /// a suppressor that picked up unexpected value tokens falls through
    /// to the interactive default. Verified against real OTP 29:
    /// `erl -noshell foo` and bare `erl -user` both open a shell.
    #[test]
    fn erl_shim_arity_mismatched_suppressors_keep_shell() {
        let non_suppressors: &[&[&str]] = &[
            &["-noshell", "foo"],
            &["-user"],
            &["-user", "a", "b"],
            &["-master"],
            &["-configfd", "1"],
        ];
        for tokens in non_suppressors {
            assert!(
                erl_shim_wants_shell(&flags(tokens)),
                "{tokens:?} must NOT suppress the shell (arity mismatch falls through)"
            );
        }
    }

    /// `-env` is consumed by erlexec before `init` sees the flag stream. Its
    /// values are positional, so a dash-prefixed value is still a value.
    /// Verified against real OTP 29: `erl -env FOO -noshell` opens a shell.
    #[test]
    fn erl_shim_env_consumes_dash_looking_value() {
        assert!(erl_shim_wants_shell(&flags(&["-env", "FOO", "-noshell"])));
        assert!(!erl_shim_wants_shell(&flags(&[
            "-env", "FOO", "bar", "-noshell"
        ])));
    }

    /// Unknown erlexec flags do not consume a following plain token in the
    /// launcher's scan, so later shell suppressors remain visible.
    #[test]
    fn erl_shim_unknown_flag_does_not_consume_later_suppressor() {
        assert!(!erl_shim_wants_shell(&flags(&[
            "-myflag", "value", "-noshell"
        ])));
    }

    /// Bare known `+` flags consume their next token positionally. Glued or
    /// already-valued forms leave a following suppressor visible.
    #[test]
    fn erl_shim_plus_flag_positional_value_consumption() {
        assert!(erl_shim_wants_shell(&flags(&["+A", "-noshell"])));
        assert!(!erl_shim_wants_shell(&flags(&["+A", "1", "-noshell"])));
        assert!(!erl_shim_wants_shell(&flags(&["+A1", "-noshell"])));
        assert!(!erl_shim_wants_shell(&flags(&["+B", "-noshell"])));
        assert!(!erl_shim_wants_shell(&flags(&["+B", "d", "-noshell"])));
    }

    /// The fold is last-match-wins: `-oldshell` after `-noshell`
    /// re-selects an interactive shell (verified against real OTP 29) --
    /// unless `-detached` appears anywhere, which gates the `-oldshell`
    /// clause off entirely.
    #[test]
    fn erl_shim_last_match_wins_and_detached_gates_oldshell() {
        assert!(erl_shim_wants_shell(&flags(&["-noshell", "-oldshell"])));
        assert!(!erl_shim_wants_shell(&flags(&["-oldshell", "-noshell"])));
        assert!(!erl_shim_wants_shell(&flags(&[
            "-noshell",
            "-oldshell",
            "-detached"
        ])));
        assert!(erl_shim_wants_shell(&flags(&[
            "-noshell",
            "-env",
            "FOO",
            "-detached",
            "-oldshell"
        ])));
        assert!(erl_shim_wants_shell(&flags(&[
            "-noshell",
            "+A",
            "-detached",
            "-oldshell"
        ])));
    }

    /// The Elixir-family invocations run without the Erlang shell: `elixir`
    /// injects
    /// `-noshell`, and `iex` adds `-user elixir` on top.
    #[test]
    fn erl_shim_elixir_and_iex_invocations_disable_shell() {
        // bin/elixir line ~229: erl -noshell -elixir_root ... -pa ...
        assert!(!erl_shim_wants_shell(&flags(&[
            "-noshell",
            "-elixir_root",
            "/lib",
            "-pa",
            "/lib/elixir/ebin"
        ])));
        // bin/iex: elixir --no-halt --erl "-user elixir" +iex
        assert!(!erl_shim_wants_shell(&flags(&[
            "-noshell", "-user", "elixir", "+iex"
        ])));
    }

    /// `-extra` terminates flag scanning: a `-noshell` token after it is a
    /// plain argument for `init:get_plain_arguments/0`, not a flag.
    #[test]
    fn erl_shim_extra_terminates_flag_scan() {
        assert!(erl_shim_wants_shell(&flags(&["-extra", "-noshell"])));
    }

    /// `-oldshell` is still an interactive shell in OTP; it must not
    /// suppress.
    #[test]
    fn erl_shim_oldshell_keeps_shell() {
        assert!(erl_shim_wants_shell(&flags(&["-oldshell"])));
    }

    #[test]
    fn scheduler_counts_resolve_total_online_and_bare_forms() {
        assert_eq!(
            resolve_scheduler_counts(Some(8), Some(3)).unwrap(),
            SchedulerCounts {
                total: 8,
                online: 3
            }
        );

        let host = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1);
        assert_eq!(
            resolve_scheduler_counts(Some(4), None).unwrap(),
            SchedulerCounts {
                total: 4,
                online: host.min(4)
            },
            "bare +S N keeps the default online count capped by N"
        );
        assert_eq!(
            resolve_scheduler_counts(Some(0), Some(0)).unwrap(),
            SchedulerCounts {
                total: host,
                online: host
            },
            "zero resets each half to its host default"
        );
        if host > 1 {
            assert_eq!(
                resolve_scheduler_counts(Some(-1), Some(-1)).unwrap(),
                SchedulerCounts {
                    total: host - 1,
                    online: host - 1
                }
            );
        }
    }

    #[test]
    fn scheduler_counts_reject_invalid_topologies() {
        assert!(resolve_scheduler_counts(Some(2), Some(3)).is_err());
        assert!(resolve_scheduler_counts(Some(1025), Some(1)).is_err());
        assert!(resolve_scheduler_counts(Some(1), Some(2)).is_err());
    }

    // CB-4f: compat flag support classes.

    #[test]
    fn compat_support_accepts_environment_flag() {
        check_compat_flag_support("erl", &flags(&["-env", "FOO", "bar", "-noshell"]))
            .expect("-env is implemented by the launcher");
    }

    #[test]
    fn erlexec_frontend_flags_are_consumed_before_extra() {
        let frontend = extract_erlexec_frontend_flags(flags(&[
            "-env", "MODE", "first", "-noshell", "-env", "MODE", "second", "-extra", "-env",
            "PLAIN", "value",
        ]))
        .expect("valid environment flags");

        assert_eq!(frontend.environment, ["MODE=first", "MODE=second"]);
        assert_eq!(
            frontend.flags,
            flags(&["-noshell", "-extra", "-env", "PLAIN", "value"])
        );
        assert_eq!(frontend.epmd_mode, None);
    }

    #[test]
    fn erl_environment_flag_requires_two_values() {
        assert!(extract_erlexec_frontend_flags(flags(&["-env", "MODE"])).is_err());
        let frontend = extract_erlexec_frontend_flags(flags(&["-env", "MODE", "--"]))
            .expect("erlexec accepts a dash-looking positional value");
        assert!(frontend.flags.is_empty());
        assert_eq!(frontend.environment, flags(&["MODE=--"]));
        assert_eq!(frontend.epmd_mode, None);
    }

    #[test]
    fn compat_support_names_the_calling_tool() {
        let err = check_compat_flag_support("elixir", &flags(&["-emu_type"]))
            .expect_err("-emu_type requires a positional value");
        assert_eq!(
            err.message,
            "dream: elixir: flag '-emu_type' requires a value"
        );
    }

    #[test]
    fn canonical_emulator_selection_is_consumed_before_init() {
        let current_type = dreamvm_interp::compiled_emulator_type();
        let tokens = flags(&[
            "-emu_type",
            current_type,
            "-noshell",
            "-emu_flavor",
            "smp",
            "-eval",
            "halt().",
        ]);
        check_compat_flag_support("erl", &tokens)
            .expect("DREAM's current SMP emulator selection is available");
        let frontend = extract_erlexec_frontend_flags(tokens).expect("selection is valid");
        assert_eq!(
            frontend.flags,
            flags(&["-noshell", "-eval", "halt()."]),
            "erlexec-only flags must not leak into init:get_arguments/0"
        );
        assert!(frontend.environment.is_empty());
        assert_eq!(frontend.epmd_mode, None);
    }

    #[test]
    fn emulator_selection_is_last_wins_and_rejects_unavailable_variants() {
        let current_type = dreamvm_interp::compiled_emulator_type();
        let unavailable_type = if current_type == "debug" {
            "opt"
        } else {
            "debug"
        };
        check_compat_flag_support(
            "erl",
            &flags(&["-emu_type", unavailable_type, "-emu_type", current_type]),
        )
        .expect("the final emulator type selects the available binary");

        let error = check_compat_flag_support("erl", &flags(&["-emu_flavor", "jit"]))
            .expect_err("DREAM does not ship a separate beam.jit-style executable");
        assert_eq!(
            error.message,
            format!(
                "dream: erl: emulator variant '-emu_type {current_type} -emu_flavor jit' \
                 is unavailable; DREAM provides '-emu_type {current_type} -emu_flavor smp'"
            )
        );
    }

    #[test]
    fn start_epmd_is_consumed_and_last_boolean_wins() {
        let tokens = flags(&[
            "-start_epmd",
            "false",
            "-noshell",
            "-start_epmd",
            "true",
            "-extra",
            "-start_epmd",
            "false",
        ]);
        check_compat_flag_support("erl", &tokens).expect("lowercase booleans are supported");
        let frontend = extract_erlexec_frontend_flags(tokens).expect("selection is valid");
        assert_eq!(frontend.epmd_mode, Some("auto"));
        assert_eq!(frontend.epmd_start_command, None);
        assert_eq!(
            frontend.flags,
            flags(&["-noshell", "-extra", "-start_epmd", "false"])
        );

        let error = check_compat_flag_support("erl", &flags(&["-start_epmd", "yes"]))
            .expect_err("OTP accepts only lowercase true and false");
        assert_eq!(
            error.message,
            "dream: erl: flag '-start_epmd' expects true or false, got 'yes'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn custom_epmd_command_is_consumed_and_last_value_wins() {
        let tokens = flags(&[
            "-epmd",
            "first --daemon",
            "-noshell",
            "-epmd",
            "second --daemon",
            "-extra",
            "-epmd",
            "plain-value",
        ]);
        check_compat_flag_support("erl", &tokens)
            .expect("Unix erlexec-compatible custom EPMD startup is supported");
        let frontend = extract_erlexec_frontend_flags(tokens).expect("commands are valid");
        assert_eq!(
            frontend.epmd_start_command.as_deref(),
            Some("second --daemon")
        );
        assert_eq!(frontend.epmd_mode, None);
        assert_eq!(
            frontend.flags,
            flags(&["-noshell", "-extra", "-epmd", "plain-value"]),
            "launcher options after -extra are application arguments"
        );

        let error = check_compat_flag_support("erl", &flags(&["-epmd"]))
            .expect_err("-epmd requires one command string");
        assert_eq!(error.message, "dream: erl: flag '-epmd' requires a command");
    }

    #[test]
    fn make_mode_rewrites_at_its_position_and_ignores_the_rest() {
        let (tokens, rewritten) = normalize_erlexec_mode_flags(flags(&[
            "-env",
            "MODE",
            "build",
            "-make",
            "-eval",
            "io:format(\"must not run~n\")",
            "-extra",
            "ignored",
        ]));

        assert!(rewritten);
        assert_eq!(
            tokens,
            flags(&[
                "-env",
                "MODE",
                "build",
                "-noshell",
                "-noinput",
                "-s",
                "make",
                "all_or_nothing",
                "-s",
                "erlang",
                "halt",
            ])
        );
        check_compat_flag_support("erl", &flags(&["-make"]))
            .expect("the implemented launcher mode is classified as supported");
    }

    #[test]
    fn compile_mode_rewrites_at_its_position_and_keeps_later_arguments() {
        let (tokens, rewritten) = normalize_erlexec_mode_flags(flags(&[
            "-env",
            "MODE",
            "build",
            "-compile",
            "-o",
            "ebin",
            "alpha.erl",
        ]));

        assert!(rewritten);
        assert_eq!(
            tokens,
            flags(&[
                "-env",
                "MODE",
                "build",
                "-noshell",
                "-noinput",
                "-s",
                "c",
                "lc_batch",
                "-o",
                "ebin",
                "alpha.erl",
            ])
        );
        check_compat_flag_support("erl", &flags(&["-compile"]))
            .expect("the implemented launcher mode is classified as supported");
    }

    #[test]
    fn man_mode_keeps_external_viewer_arguments_verbatim() {
        let tokens = flags(&[
            "-noshell",
            "-man",
            "lists",
            "-make",
            "-compile",
            "-master",
            "+J",
            "--long-option",
        ]);
        assert_eq!(
            normalize_erlexec_mode_flags(tokens.clone()),
            (tokens.clone(), false),
            "launcher-looking tokens after -man belong to the external viewer"
        );
        check_compat_flag_support("erl", &tokens)
            .expect("-man is implemented at the erlexec boundary");

        let value = flags(&["+A", "-man", "-noshell"]);
        assert_eq!(
            normalize_erlexec_mode_flags(value.clone()),
            (value, false),
            "-man used as another launcher's positional value is not a mode"
        );
    }

    #[test]
    fn terminal_s_mode_suppresses_the_shell_and_consumes_the_rest() {
        let (tokens, rewritten) = normalize_erlexec_mode_flags(flags(&[
            "-pa", "ebin", "-S", "runner", "main", "one", "--", "-two",
        ]));

        assert!(rewritten);
        assert_eq!(
            tokens,
            flags(&[
                "-pa", "ebin", "-noshell", "++S", "runner", "main", "one", "--", "-two",
            ])
        );
        let frontend = extract_erlexec_frontend_flags(tokens.clone()).expect("valid -S mode");
        let parsed = erl_flags_to_vm_args(&frontend.flags);
        let terminal = parsed.flags.last().expect("terminal -S flag");
        assert_eq!(terminal.name, "++S");
        assert_eq!(
            terminal.args,
            flags(&["runner", "main", "one", "--", "-two"])
        );
        assert!(!terminal_s_missing_module(&tokens));
        assert!(terminal_s_missing_module(&flags(&["-noshell", "++S"])));
        check_compat_flag_support("erl", &flags(&["-S", "runner"]))
            .expect("the implemented launcher mode is classified as supported");
    }

    #[test]
    fn run_flag_mfa_receives_charlist_arguments() {
        let (module, function, args) = run_flag_to_mfa(&flags(&["runner", "main", "one", "€!"]))
            .expect("valid tokens")
            .expect("a non-empty -run entry yields an MFA");
        assert_eq!(module.as_str(), "runner");
        assert_eq!(function.as_str(), "main");
        assert_eq!(
            args,
            vec![erly_etf::Term::List {
                elements: vec![
                    erly_etf::Term::List {
                        elements: b"one"
                            .iter()
                            .copied()
                            .map(erly_etf::Term::SmallInteger)
                            .collect(),
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                    erly_etf::Term::List {
                        elements: vec![
                            erly_etf::Term::Integer(0x20ac),
                            erly_etf::Term::SmallInteger(b'!'),
                        ],
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                ],
                tail: Box::new(erly_etf::Term::Nil),
            }]
        );

        let (_, _, args) = run_flag_to_mfa(&flags(&["runner", "main"]))
            .expect("valid tokens")
            .expect("a non-empty -run entry yields an MFA");
        assert!(args.is_empty());
    }

    #[test]
    fn terminal_s_mfa_always_receives_one_string_list() {
        let (module, function, args) =
            terminal_s_flag_to_mfa(&flags(&["runner", "main", "one", "--", "-two"]))
                .expect("valid tokens");
        assert_eq!(module.as_str(), "runner");
        assert_eq!(function.as_str(), "main");
        assert_eq!(
            args,
            vec![erly_etf::Term::List {
                elements: vec![
                    erly_etf::Term::List {
                        elements: b"one"
                            .iter()
                            .copied()
                            .map(erly_etf::Term::SmallInteger)
                            .collect(),
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                    erly_etf::Term::List {
                        elements: b"--"
                            .iter()
                            .copied()
                            .map(erly_etf::Term::SmallInteger)
                            .collect(),
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                    erly_etf::Term::List {
                        elements: b"-two"
                            .iter()
                            .copied()
                            .map(erly_etf::Term::SmallInteger)
                            .collect(),
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                ],
                tail: Box::new(erly_etf::Term::Nil),
            }]
        );

        let (_, _, args) =
            terminal_s_flag_to_mfa(&flags(&["runner", "main"])).expect("valid tokens");
        assert_eq!(
            args,
            vec![erly_etf::Term::List {
                elements: vec![],
                tail: Box::new(erly_etf::Term::Nil),
            }]
        );
    }

    #[test]
    fn terminal_s_mfa_preserves_unicode_codepoints() {
        let (_, _, args) =
            terminal_s_flag_to_mfa(&flags(&["runner", "main", "€!"])).expect("valid tokens");
        assert_eq!(
            args,
            vec![erly_etf::Term::List {
                elements: vec![erly_etf::Term::List {
                    elements: vec![
                        erly_etf::Term::Integer(0x20ac),
                        erly_etf::Term::SmallInteger(b'!'),
                    ],
                    tail: Box::new(erly_etf::Term::Nil),
                }],
                tail: Box::new(erly_etf::Term::Nil),
            }]
        );
    }

    /// An argument token that cannot become an atom fails the boot rather than
    /// disappearing from the call.
    ///
    /// OTP converts every `-s` token with `init:b2a/1` (`list_to_atom/1`),
    /// which raises `system_limit` past the 255-character cap and takes the
    /// node down inside `init:parse_boot_args/4`. Silently dropping the token
    /// would call `M:F/1` with a shorter list than the operator wrote.
    #[test]
    fn an_over_long_s_token_is_refused_rather_than_dropped() {
        let long = "a".repeat(256);
        let error = s_flag_to_mfa(&flags(&["runner", "main", "one", &long]))
            .expect_err("an over-long token is not a valid atom");
        assert_eq!(error.code, EXIT_USAGE);
        assert!(
            error.message.contains("is not a valid atom"),
            "message names the rejection: {}",
            error.message
        );

        // The same rule covers the module and function positions.
        assert!(s_flag_to_mfa(&flags(&[&long])).is_err());
        assert!(s_flag_to_mfa(&flags(&["runner", &long])).is_err());
        assert!(run_flag_to_mfa(&flags(&[&long])).is_err());
        assert!(terminal_s_flag_to_mfa(&flags(&[&long])).is_err());
    }

    /// `-s` / `-run` with no tokens emit no instruction at all.
    ///
    /// OTP's `init:run_args_to_start_instructions([], _)` returns `[]`, so
    /// there is nothing for `init:start_em/1` to apply. Defaulting to
    /// `undefined:start()` would boot the node into an `undef` crash.
    #[test]
    fn a_bare_s_or_run_flag_contributes_no_mfa() {
        assert!(
            s_flag_to_mfa(&flags(&[]))
                .expect("no tokens is not an error")
                .is_none()
        );
        assert!(
            run_flag_to_mfa(&flags(&[]))
                .expect("no tokens is not an error")
                .is_none()
        );
        assert!(
            shim_entries_to_mfas(&[("-s".to_string(), Vec::new())])
                .expect("no tokens is not an error")
                .is_empty()
        );
    }

    /// `-S` with no module is OTP's one `run_args_to_mfa([])` clause: a
    /// diagnostic, not a call. The erlexec frontend answers it earlier; an
    /// entry arriving from a `vm.args` file is reported here.
    #[test]
    fn a_bare_terminal_s_flag_reports_otps_diagnostic() {
        let error = terminal_s_flag_to_mfa(&flags(&[])).expect_err("-S needs a module");
        assert_eq!(error.code, EXIT_USAGE);
        assert!(
            error
                .message
                .contains("must be followed by at least a module to start"),
            "message mirrors OTP's: {}",
            error.message
        );
    }

    #[test]
    fn a_later_make_mode_still_ignores_the_rest_after_compile_rewrite() {
        assert_eq!(
            normalize_erlexec_mode_flags(flags(&[
                "-compile",
                "alpha.erl",
                "-make",
                "-eval",
                "ignored",
            ])),
            (
                flags(&[
                    "-noshell",
                    "-noinput",
                    "-s",
                    "c",
                    "lc_batch",
                    "alpha.erl",
                    "-noshell",
                    "-noinput",
                    "-s",
                    "make",
                    "all_or_nothing",
                    "-s",
                    "erlang",
                    "halt",
                ]),
                true,
            )
        );
    }

    #[test]
    fn make_mode_respects_erlexec_values_and_extra_boundary() {
        let positional = flags(&["+A", "-make", "-noshell"]);
        assert_eq!(
            normalize_erlexec_mode_flags(positional.clone()),
            (positional, false),
            "-make is the positional value of +A here"
        );

        let positional = flags(&["+A", "-compile", "-noshell"]);
        assert_eq!(
            normalize_erlexec_mode_flags(positional.clone()),
            (positional, false),
            "-compile is the positional value of +A here"
        );

        let positional = flags(&["+A", "-S", "-noshell"]);
        assert_eq!(
            normalize_erlexec_mode_flags(positional.clone()),
            (positional, false),
            "-S is the positional value of +A here"
        );

        let plain = flags(&["-extra", "-make"]);
        assert_eq!(
            normalize_erlexec_mode_flags(plain.clone()),
            (plain, false),
            "tokens after -extra belong to the program"
        );
    }

    #[test]
    fn compat_support_unknown_flags_stay_otp_faithful() {
        check_compat_flag_support("erl", &flags(&["-myflag", "value", "+ZZunknown", "x"]))
            .expect("unrecognised flags pass through to the existing OTP-compatible paths");
    }

    #[test]
    fn compat_support_stops_at_extra() {
        check_compat_flag_support("escript", &flags(&["-extra", "-env", "FOO", "bar"]))
            .expect("tokens after -extra are plain arguments, not launcher flags");
    }

    #[test]
    fn compat_support_respects_erlexec_value_skipping() {
        check_compat_flag_support("erl", &flags(&["-name", "-env", "-noshell"]))
            .expect("-env is a node-name value here, not a flag");
        check_compat_flag_support("erl", &flags(&["+A", "-detached", "-oldshell"]))
            .expect("-detached is a +A value here, not a flag");
    }

    #[test]
    fn compat_support_accepts_supported_and_passthrough_flags() {
        check_compat_flag_support(
            "erl",
            &flags(&[
                "+P",
                "32768",
                "+B",
                "-noshell",
                "-boot",
                "start_clean",
                "-pa",
                "ebin",
                "-eval",
                "halt().",
                "-heart",
            ]),
        )
        .expect("supported/passthrough flags must not raise");
    }

    #[cfg(unix)]
    #[test]
    fn compat_support_accepts_all_configfd_values_as_one_flag() {
        check_compat_flag_support("erl", &flags(&["-configfd", "3", "4.config", "-noshell"]))
            .expect("every descriptor belongs to the supported -configfd flag");
        assert_eq!(
            erlexec_value_skip(&flags(&["-configfd", "3", "4.config", "-noshell"]), 0),
            2
        );
    }

    #[test]
    fn configfd_parser_accepts_only_otp_descriptor_spellings() {
        assert_eq!(parse_config_descriptor("3").unwrap(), 3);
        assert_eq!(parse_config_descriptor("3.config").unwrap(), 3);
        assert!(parse_config_descriptor("invalid").is_err());
        assert!(parse_config_descriptor("3.bad").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn configfd_reader_consumes_and_closes_inherited_descriptor() {
        use std::os::fd::IntoRawFd;

        let (reader, writer) = rustix::pipe::pipe().expect("create configuration pipe");
        rustix::io::write(&writer, b"[{kernel, [{logger_level, warning}]}].")
            .expect("write configuration pipe");
        drop(writer);
        let descriptor = reader.into_raw_fd();
        #[cfg(target_os = "linux")]
        let original_target = std::fs::read_link(format!("/proc/self/fd/{descriptor}"))
            .expect("identify inherited configuration pipe");

        let bytes = read_config_descriptor(descriptor).expect("read configuration descriptor");
        assert_eq!(bytes, b"[{kernel, [{logger_level, warning}]}].");
        #[cfg(target_os = "linux")]
        // Another parallel test may reuse the numeric descriptor immediately.
        // If that happened, prove it no longer names this pipe rather than
        // requiring the number itself to remain absent from `/proc/self/fd`.
        if let Ok(current_target) = std::fs::read_link(format!("/proc/self/fd/{descriptor}")) {
            assert_ne!(
                current_target, original_target,
                "-configfd must release the inherited pipe after reaching EOF"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn configfd_reader_preserves_an_inherited_regular_file_offset() {
        use std::io::{Seek, SeekFrom};
        use std::os::fd::IntoRawFd;

        let mut file = tempfile::tempfile().expect("create configuration file");
        std::io::Write::write_all(&mut file, b"skip[{kernel, [{logger_level, warning}]}].")
            .expect("write configuration file");
        file.seek(SeekFrom::Start(4))
            .expect("position inherited descriptor");
        let descriptor = file.into_raw_fd();

        let bytes = read_config_descriptor(descriptor).expect("read from inherited offset");
        assert_eq!(bytes, b"[{kernel, [{logger_level, warning}]}].");
    }

    #[test]
    fn compat_support_accepts_rebar3_escript_scheduler_flags() {
        check_compat_flag_support("escript", &flags(&["+sbtu", "+A1", "-noshell"]))
            .expect("rebar3 escript header scheduler flags must not raise");
    }

    #[test]
    fn compat_support_accepts_glued_numeric_vm_flags() {
        check_compat_flag_support(
            "erl",
            &flags(&["+A0", "+P65536", "+Q1024", "+S1:1", "+t1048576"]),
        )
        .expect("valid glued numeric VM flags must not raise");
    }

    #[test]
    fn compat_support_accepts_glued_enum_vm_flags() {
        check_compat_flag_support(
            "erl",
            &flags(&[
                "+pclatin1",
                "+pcunicode",
                "+Cno_time_warp",
                "+Csingle_time_warp",
                "+Cmulti_time_warp",
            ]),
        )
        .expect("valid glued enum VM flags must not raise");
    }

    #[test]
    fn compat_support_accepts_glued_warning_map_flags() {
        check_compat_flag_support("erl", &flags(&["+Ww", "+We", "+Wi"]))
            .expect("valid glued warning-map flags must not raise");
    }

    #[test]
    fn compat_support_split_sbt_consumes_value_positionally() {
        check_compat_flag_support("erl", &flags(&["+sbt", "-detached", "-noshell"]))
            .expect("-detached is a +sbt value here, not a flag");
    }

    #[test]
    fn compat_support_raises_known_glued_plus_forms_we_do_not_parse() {
        let err = check_compat_flag_support("erl", &flags(&["+sbtx"]))
            .expect_err("invalid glued +sbt values remain a recognised gap");
        assert_eq!(err.message, "dream: erl: flag '+sbtx' not yet supported");

        let err = check_compat_flag_support("erl", &flags(&["+Ax"]))
            .expect_err("invalid glued +A values remain a recognised gap");
        assert_eq!(err.message, "dream: erl: flag '+Ax' not yet supported");
    }

    /// `-smp auto`/`-smp enable`/`-smpenable`/`-smpauto` are recognised erlexec
    /// no-ops on an always-SMP VM; they must classify as passthrough (not fall
    /// through as "unknown") and not raise. The mode word is consumed
    /// positionally so a trailing `-noshell` is still seen as its own flag.
    #[test]
    fn compat_support_accepts_smp_no_op_forms() {
        check_compat_flag_support("erl", &flags(&["-smp", "auto", "-noshell"]))
            .expect("`-smp auto` is a recognised no-op, not a gap");
        check_compat_flag_support("erl", &flags(&["-smp", "enable"]))
            .expect("`-smp enable` is a recognised no-op");
        check_compat_flag_support("erl", &flags(&["-smpenable", "-smpauto"]))
            .expect("`-smpenable`/`-smpauto` are recognised no-ops");
    }

    /// `-smp` consumes its mode word positionally (erlexec.c:498-519): the
    /// following `auto`/`enable`/`disable` token is part of the flag, but any
    /// other token (here `-noshell`) is left for the next flag. The shell
    /// decision must still see the trailing `-noshell`.
    #[test]
    fn smp_mode_word_consumed_positionally() {
        // `auto` is consumed, so `-noshell` is seen -> shell suppressed.
        assert!(!erl_shim_wants_shell(&flags(&["-smp", "auto", "-noshell"])));
        // bare `-smp` with no mode word: the next token is NOT consumed.
        assert!(!erl_shim_wants_shell(&flags(&["-smp", "-noshell"])));
    }

    /// `-smpdisable` (and `-smp disable`) is a flag OTP 29 itself rejects with
    /// `usage_notsup` ("Use \"+S 1\" instead."). DREAM is always SMP, so the
    /// matching response is the same loud refusal -- raise and record.
    #[test]
    fn compat_support_raises_smpdisable() {
        let err = check_compat_flag_support("erl", &flags(&["-smpdisable"]))
            .expect_err("-smpdisable is rejected by OTP too; DREAM raises faithfully");
        assert_eq!(
            err.message,
            "dream: erl: flag '-smpdisable' not yet supported"
        );
    }

    /// The two-token spelling `-smp disable` is the same OTP usage error as
    /// `-smpdisable`; the per-token classifier (which treats `disable` as
    /// `-smp`'s consumed mode word) must still catch the pair. Reported under
    /// the OTP-visible `-smp disable` name.
    #[test]
    fn compat_support_raises_smp_disable_two_token_form() {
        let err = check_compat_flag_support("erl", &flags(&["-smp", "disable", "-noshell"]))
            .expect_err("`-smp disable` is the two-token usage error OTP rejects");
        assert_eq!(
            err.message,
            "dream: erl: flag '-smp disable' not yet supported"
        );
    }

    /// `-nohup` is an erlexec no-op DREAM can accept. `-no_epmd` is also valid
    /// while the VM remains unnamed, but a named node still needs an alternative
    /// carrier that owns discovery and registration.
    #[test]
    fn compat_support_accepts_unnamed_no_epmd_and_rejects_named_use() {
        check_compat_flag_support("erl", &flags(&["-nohup", "-noshell"]))
            .expect("-nohup is a recognised passthrough flag");
        let error = check_compat_flag_support("erl", &flags(&["-no_epmd", "-noshell"]))
            .expect_err("OTP requires an alternative carrier with -no_epmd");
        assert_eq!(
            error.message,
            "dream: erl: flag '-no_epmd' requires '-proto_dist PROTOCOL'"
        );
        let error = check_compat_flag_support("erl", &flags(&["-no_epmd", "-proto_dist"]))
            .expect_err("-proto_dist retains erlexec's positional arity");
        assert_eq!(
            error.message,
            "dream: erl: flag '-proto_dist' requires a protocol"
        );
        check_compat_flag_support(
            "erl",
            &flags(&["-no_epmd", "-proto_dist", "custom_dist", "-noshell"]),
        )
        .expect("OTP accepts EPMD-less flags while the VM remains unnamed");

        let error = check_compat_flag_support(
            "erl",
            &flags(&["-no_epmd", "-proto_dist", "custom_dist", "-sname", "named"]),
        )
        .expect_err("DREAM has no EPMD-less named distribution transport yet");
        assert_eq!(
            error.message,
            "dream: erl: flag '-no_epmd' for a named node requires an alternative distribution \
             carrier; DREAM's native distribution currently uses EPMD"
        );
    }

    #[test]
    fn compat_support_accepts_master_for_the_boot_time_relay_path() {
        check_compat_flag_support(
            "erl",
            &flags(&["-sname", "child", "-master", "master@host", "-noshell"]),
        )
        .expect("-master is backed by configured pre-boot distribution");
    }

    /// `-detached` is a recognised passthrough flag: erlexec runs the VM in the
    /// background detached from the terminal and injects `-noshell -noinput`.
    /// DREAM owns its own process lifecycle and honours the no-shell intent via
    /// `erl_shim_wants_shell` (`-detached` forces no-shell/no-input), so the
    /// matching response is to accept it, not refuse it. The peer-node
    /// default-distribution path spawns the child with `-detached -peer_detached`.
    #[test]
    fn compat_support_accepts_detached() {
        check_compat_flag_support("erl", &flags(&["-detached", "-noshell"]))
            .expect("-detached is a recognised passthrough flag");
        // ... and it still suppresses the shell (erlexec rewrites it to
        // -noshell -noinput; user_sup's keymember(detached, ...) gate).
        assert!(
            !erl_shim_wants_shell(&flags(&["-detached"])),
            "-detached must run without a shell or input"
        );
    }

    // CB-4f (Elixir follow-up): Elixir/iex/mix CLI flag classification. The
    // arities mirror `bin/elixir`'s C/S argument scanner; see
    // `check_elixir_cli_flag_support`.

    /// The copy-class flags (`-e`, `-r`, `--no-halt`, `+iex`, `--rpc-eval`, ...)
    /// are forwarded verbatim to the `:elixir` CLI DREAM consumes (ADR 0012):
    /// passthrough, never a raise. The value tokens are consumed positionally so
    /// a dash-looking value (`-e "-x"`) does not re-trip the scanner.
    #[test]
    fn elixir_cli_passthrough_flags_do_not_raise() {
        check_elixir_cli_flag_support(
            "elixir",
            &flags(&[
                "--no-halt",
                "-e",
                "IO.puts(:ok)",
                "-r",
                "foo.exs",
                "--rpc-eval",
                "n@h",
                ":erlang.node()",
                "+iex",
                "--color",
            ]),
        )
        .expect("recognised copy-class Elixir flags forward to the :elixir CLI");
    }

    /// The shift-class flags that translate to an `erl` flag DREAM honours
    /// (`--name`/`--sname`/`--cookie`/`--erl`/`--hidden`/`--vm-args`/`--boot`/
    /// `--boot-var`) classify as supported.
    #[test]
    fn elixir_cli_supported_erl_translations_do_not_raise() {
        check_elixir_cli_flag_support(
            "elixir",
            &flags(&[
                "--name",
                "n@h",
                "--cookie",
                "secret",
                "--erl",
                "-kernel inet_dist_listen_min 9100",
                "--hidden",
                "--boot-var",
                "RELEASE",
                "/rel",
            ]),
        )
        .expect("Elixir flags that translate to honoured erl flags are supported");
    }

    /// `--pipe-to PIPEDIR LOGDIR` is consumed by the launcher supervisor and
    /// remains a supported shift-class option in the defensive classifier.
    #[test]
    fn elixir_cli_accepts_pipe_to() {
        check_elixir_cli_flag_support("elixir", &flags(&["--pipe-to", "/p", "/l"]))
            .expect("the launcher consumes --pipe-to before VM assembly");
    }

    /// `-S SCRIPT` is not in `bin/elixir`'s case list -- it falls to the `*)`
    /// branch which breaks the scan, copying the script + its args verbatim.
    /// The classifier must stop at `-S`: the task tail is the Elixir CLI's job,
    /// never a gap (the scoped per-task follow-up). A `--pipe-to` AFTER the
    /// script tail must therefore NOT raise.
    #[test]
    fn elixir_cli_stops_at_script_tail() {
        // A normal -S script tail ends the scan before its arguments.
        check_elixir_cli_flag_support(
            "elixir",
            &flags(&["-S", "project_tool", "deps.get", "--pipe-to"]),
        )
        .expect("-S ends the Elixir-level scan; the script tail is not classified");
        // DREAM's direct Mix tail ends at `--` for the same reason.
        check_elixir_cli_flag_support(
            "mix",
            &flags(&["-e", "Mix.CLI.main()", "--", "deps.get", "--pipe-to"]),
        )
        .expect("-- ends the Elixir-level scan; the Mix task tail is not classified");
        // A bare script path likewise ends the scan.
        check_elixir_cli_flag_support("elixir", &flags(&["script.exs", "--pipe-to"]))
            .expect("the script path ends the scan; its args are not classified");
    }

    /// The iex assembler injects `--no-halt +iex` ahead of the user args; both
    /// are passthrough, so classifying the post-`-extra` slice for iex is a
    /// no-op up to the user's real flags.
    #[test]
    fn elixir_cli_iex_injected_prefix_is_passthrough() {
        check_elixir_cli_flag_support("iex", &flags(&["--no-halt", "+iex", "--dot-iex", "my.exs"]))
            .expect("iex's injected --no-halt +iex prefix is passthrough");
    }

    /// An empty user-arg tail (bare `elixir`/`iex`) classifies cleanly.
    #[test]
    fn elixir_cli_empty_tail_is_ok() {
        check_elixir_cli_flag_support("elixir", &flags(&[])).expect("no user flags is not a gap");
    }

    /// A truncated trailing flag (missing its value) must not panic; bin/elixir
    /// likewise just stops at end-of-argv.
    #[test]
    fn elixir_cli_truncated_trailing_flag_does_not_panic() {
        check_elixir_cli_flag_support("elixir", &flags(&["-e"]))
            .expect("a value-less trailing -e is forwarded, not a gap");
        check_elixir_cli_flag_support("elixir", &flags(&["--rpc-eval", "n@h"]))
            .expect("a truncated --rpc-eval is forwarded, not a panic");
    }

    // The DREAM_COMPAT_REPORT recorded-gap side effect is covered end-to-end in
    // `integration.rs` (the env-var sink requires a real subprocess; the unit
    // crate is `#![forbid(unsafe_code)]`, so it cannot `set_var` the global env).

    /// `configure_init_args` seeds the real running binary's name, not a
    /// placeholder and not a path. In a test binary `std::env::current_exe()`
    /// resolves to the harness executable, so the value is its file name; the
    /// "dreamvm" sentinel covers the platforms where `current_exe()` fails.
    ///
    /// The no-separator half is the contract that matters. OTP's launcher
    /// exports `PROGNAME="${0##*/}"` and `erlexec.c` defaults to `"erl"`, so
    /// consumers that *compare* the value -- `argparse:format_help/2` against
    /// the command path head -- only work against a bare name.
    #[test]
    fn configure_init_args_progname_is_a_bare_program_name() {
        let args = bare_daemon_args();
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();
        let progname = &init_args.get("progname").unwrap()[0][0];

        assert!(
            !std::path::Path::new(progname.as_str()).is_absolute(),
            "progname must not be a path, got {progname:?}"
        );
        assert!(
            !progname.contains(std::path::MAIN_SEPARATOR),
            "progname must be a bare program name, got {progname:?}"
        );
        assert_eq!(
            progname,
            &invoked_program_name(),
            "progname must be the name DREAM was invoked as (argv[0] basename)"
        );
    }

    #[test]
    fn configure_init_args_forwards_connect_all_to_global() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&["-connect_all", "false"]);
        let mut scheduler = test_scheduler();

        configure_init_args(&mut scheduler, &args, None, false, None)
            .unwrap_or_else(|error| panic!("configure_init_args failed: {}", error.message));

        assert_eq!(
            scheduler.init_args().get("connect_all"),
            Some(&vec![vec!["false".to_owned()]])
        );
    }

    /// When the operator supplies `-progname` via `erl_flags`, `configure_init_args`
    /// does NOT inject a second synthetic entry -- the operator-supplied value
    /// stands alone.
    ///
    /// OTP's `peer.erl::exec/0` matches `{ok, [[Prog]]}` (one occurrence with
    /// one value); two occurrences produce `{ok, [[A], [B]]}` which falls
    /// through the match to `default_erts()`. This test guards that invariant.
    #[test]
    fn configure_init_args_does_not_duplicate_operator_supplied_progname() {
        let mut args = bare_daemon_args();
        // Simulate `-progname my_runner` on the command line.
        args.erl_flags = vec!["-progname".to_string(), "my_runner".to_string()];
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();
        let occurrences = init_args
            .get("progname")
            .expect("progname must be present when operator supplied it");

        // Exactly one occurrence: the operator-supplied value.
        assert_eq!(
            occurrences.len(),
            1,
            "operator-supplied progname must not be duplicated, got {} occurrences",
            occurrences.len()
        );
        assert_eq!(
            occurrences[0],
            vec!["my_runner".to_string()],
            "operator-supplied progname value must be preserved"
        );
    }

    // -- configure_init_args: -remsh boot ordering ------------------------------
    //
    // `-remsh n@host` in `erl_flags` flows through to `init_args` unchanged.
    // On the *target* node (DREAM) the flag is a no-op: distribution and the
    // `user` kernel process are already up, so the remsh client's connection
    // is accepted without any special handling. But `init:get_argument(remsh)`
    // must answer `{ok, [["n@host"]]}` in case any OTP code inside the running
    // node reads it (e.g. OTP's `user_drv.erl` on a node that happens to be
    // both client and target -- an edge case, but the wire should be correct).
    //
    // OTP authority: `lib/kernel/src/user_drv.erl::start/0` reads
    // `init:get_argument(remsh)` to decide whether to start a remote shell
    // on the *client* side. The target node has no such reader; storing the
    // flag correctly is a correctness-by-construction property, not an
    // active behaviour change.

    /// `-remsh n@host` in `erl_flags` is forwarded to `init_args` so that
    /// `init:get_argument(remsh)` answers `{ok, [["n@host"]]}`.
    #[test]
    fn configure_init_args_remsh_flag_flows_to_init_args() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec!["-remsh".to_string(), "target@host".to_string()];
        let mut sched = test_scheduler();

        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();
        let occurrences = init_args
            .get("remsh")
            .expect("remsh must be in init_args after -remsh target@host in erl_flags");

        // One occurrence with one value: the node name charlist.
        assert_eq!(
            occurrences.len(),
            1,
            "expected exactly one -remsh occurrence, got {}",
            occurrences.len()
        );
        assert_eq!(
            occurrences[0],
            vec!["target@host".to_string()],
            "-remsh value must be stored verbatim (OTP charlist semantics)"
        );
    }

    /// Native distribution cannot service a remote-shell connection until the
    /// daemon serve loop starts. Interactive `-remsh` boots therefore start
    /// user_drv in temporary no-shell mode and return the target for the later
    /// concurrent handoff.
    #[test]
    fn configure_init_args_defers_remsh_until_native_distribution_is_ready() {
        let mut args = bare_daemon_args();
        args.shell = true;
        args.erl_flags = vec!["-remsh".to_owned(), "target@host".to_owned()];
        let mut sched = test_scheduler();

        let deferred = configure_init_args(&mut sched, &args, None, true, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        assert_eq!(
            deferred,
            Some(DeferredRemoteShell::Erlang("target@host".to_owned()))
        );
        assert_eq!(sched.init_args().get("noshell"), Some(&vec![Vec::new()]));

        clear_deferred_remsh_noshell(&mut sched);
        assert!(sched.init_args().get("noshell").is_none());
        assert_eq!(
            sched.init_args().get("remsh"),
            Some(&vec![vec!["target@host".to_owned()]])
        );
    }

    /// An explicit shell-control flag keeps OTP's source-order semantics. DREAM
    /// does not reinterpret an operator's `-noshell -remsh` combination.
    #[test]
    fn configure_init_args_does_not_defer_explicit_noshell_remsh() {
        let mut args = bare_daemon_args();
        args.shell = true;
        args.erl_flags = vec![
            "-noshell".to_owned(),
            "-remsh".to_owned(),
            "target@host".to_owned(),
        ];
        let mut sched = test_scheduler();

        let deferred = configure_init_args(&mut sched, &args, None, true, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        assert_eq!(deferred, None);
        assert_eq!(sched.init_args().get("noshell"), Some(&vec![Vec::new()]));
    }

    /// IEx reads `--remsh` from the plain arguments returned by
    /// `init:get_plain_arguments/0`. Its `-user elixir` startup must be held in
    /// no-shell mode until native distribution can service the connection.
    #[test]
    fn configure_init_args_defers_iex_remsh_plain_argument() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec![
            "-noshell".to_owned(),
            "-user".to_owned(),
            "elixir".to_owned(),
            "-extra".to_owned(),
            "--no-halt".to_owned(),
            "+iex".to_owned(),
            "--remsh".to_owned(),
            "target@host".to_owned(),
        ];
        let mut sched = test_scheduler();

        let deferred = configure_init_args(&mut sched, &args, None, true, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        assert_eq!(
            deferred,
            Some(DeferredRemoteShell::Iex("target@host".to_owned()))
        );
        assert_eq!(
            sched.init_args().get("noshell"),
            Some(&vec![Vec::new(), Vec::new()])
        );

        clear_deferred_remsh_noshell(&mut sched);
        assert_eq!(sched.init_args().get("noshell"), Some(&vec![Vec::new()]));
        assert_eq!(
            sched.init_args().plain_arguments,
            vec!["--no-halt", "+iex", "--remsh", "target@host"]
        );
    }

    // -- configure_init_args: -extra / plain_arguments routing ------------------
    //
    // OTP: `-extra token...` causes all following tokens to become plain
    // arguments returned by `init:get_plain_arguments/0`.  The flag itself is
    // NOT stored as a named flag in `init_args.flags`; its tokens are stored
    // in `init_args.plain_arguments` instead.
    //
    // These tests guard the `configure_init_args` routing so the B1 intercept
    // in `dispatch_init` always finds the right data.

    /// `-extra /path/script arg1` stored in `erl_flags` routes to
    /// `plain_arguments`, not to the named-flags map.
    #[test]
    fn configure_init_args_routes_extra_to_plain_arguments() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec![
            "-extra".to_string(),
            "/path/to/script.escript".to_string(),
            "arg1".to_string(),
        ];
        let mut sched = test_scheduler();
        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();

        // Must appear in plain_arguments.
        assert_eq!(
            init_args.plain_arguments,
            vec!["/path/to/script.escript".to_string(), "arg1".to_string()],
            "-extra tokens must be stored in plain_arguments in source order"
        );

        // Must NOT appear as a named flag.
        assert!(
            init_args.get("extra").is_none(),
            "-extra must not appear as a named flag in init_args.flags"
        );
    }

    /// When no `-extra` flag is given, `plain_arguments` must be empty.
    #[test]
    fn configure_init_args_plain_arguments_empty_when_no_extra_flag() {
        let args = bare_daemon_args();
        let mut sched = test_scheduler();
        configure_init_args(&mut sched, &args, None, false, None)
            .unwrap_or_else(|e| panic!("configure_init_args failed: {}", e.message));

        let init_args = sched.init_args();
        assert!(
            init_args.plain_arguments.is_empty(),
            "plain_arguments must be empty when -extra was not supplied"
        );
    }

    // -- collect_daemon_env_tuples: sys.config stacking and precedence ---------
    //
    // These tests verify that `collect_daemon_env_tuples` returns tuples in
    // source order (lowest-to-highest precedence). The ordering contract is
    // critical: `run_start_apps` emits one `Apply(ets:insert(ac_tab, ...))`
    // per tuple in sequence, and `ets:insert` on a set table is last-wins for
    // duplicate keys, so the final value for an (app, key) pair is whichever
    // tuple appears *last* in the Vec for that pair.

    /// Helper: look up the *last* value for `(app, key)` in the tuple vec,
    /// extracting the integer value when the val is an ETF SmallInteger.
    fn last_int_for(tuples: &[EnvTuple], app: &str, key: &str) -> Option<i64> {
        use erly_etf::Term as EtfTerm;
        tuples
            .iter()
            .rev()
            .find(|(a, k, _)| a == app && matches!(k, EtfTerm::Atom(at) if at.as_str() == key))
            .and_then(|(_, _, v)| match v {
                EtfTerm::SmallInteger(n) => Some(*n as i64),
                EtfTerm::Integer(n) => Some(*n as i64),
                _ => None,
            })
    }

    /// Single --sys-config: one tuple per key is present.
    #[test]
    fn collect_env_single_sys_config_produces_tuples() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg_path = dir.path().join("a.config");
        std::fs::write(&cfg_path, b"[{myapp, [{port, 8080}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![cfg_path];

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|e| panic!("collect_daemon_env_tuples failed: {}", e.message));

        assert_eq!(
            last_int_for(&tuples, "myapp", "port"),
            Some(8080),
            "expected port=8080 in tuple list"
        );
    }

    #[test]
    fn sys_config_logger_level_is_a_last_wins_compatibility_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first.config");
        let second = dir.path().join("second.config");
        std::fs::write(&first, b"[{kernel, [{logger_level, warning}]}].").unwrap();
        std::fs::write(&second, b"[{kernel, [{logger_level, debug}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![first, second];
        assert_eq!(
            effective_sys_config_logger_level(&args, None).unwrap(),
            Some("debug".to_owned())
        );
    }

    #[test]
    fn invalid_sys_config_logger_level_is_a_usage_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("invalid.config");
        std::fs::write(&config, b"[{kernel, [{logger_level, 42}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![config];
        let error = effective_sys_config_logger_level(&args, None).unwrap_err();
        assert!(error.message.contains("kernel.logger_level"));
        assert!(error.message.contains("got SmallInteger(42)"));
    }

    #[test]
    fn command_logger_level_uses_otp_application_environment_precedence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("sys.config");
        let vm_args = dir.path().join("vm.args");
        std::fs::write(&config, b"[{kernel, [{logger_level, warning}]}].").unwrap();
        std::fs::write(
            &vm_args,
            b"-kernel logger_level notice logger_level debug\n\
              -kernel logger_level info\n",
        )
        .unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![config];
        args.vm_args = Some(vm_args.clone());
        args.erl_flags = vec![
            "-kernel".to_owned(),
            "logger_level".to_owned(),
            "debug".to_owned(),
        ];

        assert_eq!(
            effective_otp_logger_level(&args, None, Some(&vm_args)).unwrap(),
            Some("debug".to_owned())
        );

        args.erl_flags.clear();
        assert_eq!(
            effective_otp_logger_level(&args, None, Some(&vm_args)).unwrap(),
            Some("info".to_owned()),
            "later -kernel occurrences win, while the first repeated key within one occurrence wins"
        );
    }

    #[test]
    fn invalid_command_logger_level_is_a_usage_error() {
        let parsed = erl_flags_to_vm_args(&[
            "-kernel".to_owned(),
            "logger_level".to_owned(),
            "42".to_owned(),
        ]);
        let error = command_logger_level(&parsed, "test flags").unwrap_err();
        assert!(error.message.contains("-kernel logger_level"));
        assert!(error.message.contains("got SmallInteger(42)"));
    }

    /// Two --sys-config files with overlapping keys: later file appears last
    /// in the tuple list (and will win at ets:insert time).
    #[test]
    fn collect_env_two_configs_later_appears_last() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first.config");
        let second = dir.path().join("second.config");
        std::fs::write(&first, b"[{kernel, [{net_ticktime, 30}]}].").unwrap();
        std::fs::write(&second, b"[{kernel, [{net_ticktime, 60}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![first, second];

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|e| panic!("collect_daemon_env_tuples failed: {}", e.message));

        // The last occurrence of (kernel, net_ticktime) must be 60 (from second.config).
        assert_eq!(
            last_int_for(&tuples, "kernel", "net_ticktime"),
            Some(60),
            "later --sys-config must appear last in tuple list for overlapping keys"
        );
    }

    /// Three --sys-config files with disjoint env: all keys appear.
    #[test]
    fn collect_env_three_configs_disjoint_all_present() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.config");
        let b = dir.path().join("b.config");
        let c = dir.path().join("c.config");
        std::fs::write(&a, b"[{appa, [{x, 1}]}].").unwrap();
        std::fs::write(&b, b"[{appb, [{y, 2}]}].").unwrap();
        std::fs::write(&c, b"[{appc, [{z, 3}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![a, b, c];

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|e| panic!("collect_daemon_env_tuples failed: {}", e.message));

        assert_eq!(
            last_int_for(&tuples, "appa", "x"),
            Some(1),
            "appa.x from first file"
        );
        assert_eq!(
            last_int_for(&tuples, "appb", "y"),
            Some(2),
            "appb.y from second file"
        );
        assert_eq!(
            last_int_for(&tuples, "appc", "z"),
            Some(3),
            "appc.z from third file"
        );
    }

    #[test]
    fn collect_env_command_line_overrides_vm_args_and_sys_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("sys.config");
        let vm_args = dir.path().join("vm.args");
        std::fs::write(&config, b"[{myapp, [{port, 1000}]}].").unwrap();
        std::fs::write(&vm_args, b"-myapp port 2000\n").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![config];
        args.vm_args = Some(vm_args);
        args.erl_flags = flags(&["-myapp", "port", "3000"]);

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|error| panic!("collect_daemon_env_tuples failed: {}", error.message));
        assert_eq!(last_int_for(&tuples, "myapp", "port"), Some(3000));
    }

    #[test]
    fn collect_env_first_duplicate_key_within_occurrence_wins() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&["-myapp", "port", "2000", "port", "3000"]);

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|error| panic!("collect_daemon_env_tuples failed: {}", error.message));
        assert_eq!(last_int_for(&tuples, "myapp", "port"), Some(2000));
    }

    #[test]
    fn collect_env_includes_known_kernel_application_flag() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&["-kernel", "logger_level", "debug"]);

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|error| panic!("collect_daemon_env_tuples failed: {}", error.message));
        assert!(tuples.iter().any(|(app, key, value)| {
            app == "kernel"
                && matches!(key, erly_etf::Term::Atom(atom) if atom.as_str() == "logger_level")
                && matches!(value, erly_etf::Term::Atom(atom) if atom.as_str() == "debug")
        }));
    }

    #[test]
    fn collect_env_excludes_peer_origin_address_payload() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&[
            "-user",
            "peer",
            "-origin",
            "::1,127.0.0.1,fe80::a40d:1dff:fe72:e902,10.74.0.19",
            "33755",
        ]);

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|error| panic!("collect_daemon_env_tuples failed: {}", error.message));
        assert!(tuples.is_empty());
    }

    #[test]
    fn collect_env_later_application_flag_occurrence_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let vm_args = dir.path().join("vm.args");
        std::fs::write(
            &vm_args,
            b"-myapp port 1000\n-myapp port 2000 nested {ok,[1,2]}\n",
        )
        .unwrap();

        let mut args = bare_daemon_args();
        args.vm_args = Some(vm_args);
        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|error| panic!("collect_daemon_env_tuples failed: {}", error.message));
        assert_eq!(last_int_for(&tuples, "myapp", "port"), Some(2000));
        assert!(tuples.iter().any(|(app, key, value)| {
            app == "myapp"
                && matches!(key, erly_etf::Term::Atom(atom) if atom.as_str() == "nested")
                && matches!(value, erly_etf::Term::Tuple(elements) if elements.len() == 2)
        }));
    }

    #[test]
    fn collect_env_rejects_invalid_application_environment_terms() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&["-myapp", "port", "not/a/term"]);

        let error = collect_daemon_env_tuples(&args, None).unwrap_err();
        assert!(error.message.contains("-myapp"));
        assert!(error.message.contains("not/a/term"));
    }

    /// -config in erl_flags is appended after --sys-config, so its tuples
    /// appear later in the list (last-wins at ets:insert time).
    #[test]
    fn collect_env_erl_flags_config_appended_after_sys_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let explicit = dir.path().join("explicit.config");
        let via_flag = dir.path().join("via_flag.config");
        // explicit sets port=1000; via_flag overrides it to 2000.
        std::fs::write(&explicit, b"[{myapp, [{port, 1000}]}].").unwrap();
        std::fs::write(&via_flag, b"[{myapp, [{port, 2000}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![explicit];
        args.erl_flags = vec![
            "-config".to_string(),
            via_flag.to_str().unwrap().to_string(),
        ];

        let tuples = collect_daemon_env_tuples(&args, None)
            .unwrap_or_else(|e| panic!("collect_daemon_env_tuples failed: {}", e.message));

        // The -config via erl_flags is appended last, so its value (2000) appears
        // last in the tuple list and wins at ets:insert time.
        assert_eq!(
            last_int_for(&tuples, "myapp", "port"),
            Some(2000),
            "-config via erl_flags must appear last in tuple list for overlapping keys"
        );
    }

    #[test]
    fn config_sources_preserve_interleaved_file_and_descriptor_order() {
        let mut args = bare_daemon_args();
        args.erl_flags = flags(&[
            "-config",
            "first",
            "second.config",
            "-configfd",
            "3",
            "4.config",
            "-config",
            "last",
        ]);

        let sources = daemon_sys_config_sources(&args, None).expect("valid sources");
        let rendered = sources
            .iter()
            .map(|source| match source {
                SysConfigSource::File(path) => format!("file:{}", path.display()),
                SysConfigSource::ConfigFd { spelling, .. } => format!("fd:{spelling}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rendered,
            [
                "file:first.config",
                "file:second.config",
                "fd:3",
                "fd:4.config",
                "file:last.config",
            ]
        );
    }

    #[test]
    fn collect_env_resolves_otp_string_include_relative_to_parent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("root.config");
        let child = dir.path().join("child.config");
        std::fs::write(&root, b"[\"child\", {myapp, [{port, 1000}]}].").unwrap();
        std::fs::write(&child, b"[{myapp, [{port, 2000}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![root];
        let tuples = collect_daemon_env_tuples(&args, None).expect("included config loads");
        assert_eq!(last_int_for(&tuples, "myapp", "port"), Some(1000));
    }

    /// A missing path in the middle of a stack is a loud usage error.
    ///
    /// OTP note: `application_controller:check_conf_sys/4` accumulates file
    /// errors and logs them without halting (kernel/src/application_controller.erl
    /// `check_conf_sys/4` pattern clause for `{error, ...}`).  DREAM diverges
    /// intentionally: a missing config file at startup is an operator mistake
    /// that should fail loudly rather than silently produce a partially-configured
    /// node.  The error message includes the missing path so the operator can
    /// identify the problem immediately.
    #[test]
    fn collect_env_missing_middle_path_is_loud_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first.config");
        let missing = dir.path().join("does_not_exist.config");
        let third = dir.path().join("third.config");
        std::fs::write(&first, b"[{myapp, [{port, 1}]}].").unwrap();
        // `missing` is intentionally not created.
        std::fs::write(&third, b"[{myapp, [{port, 3}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![first, missing.clone(), third];

        let result = collect_daemon_env_tuples(&args, None);

        assert!(
            result.is_err(),
            "collect_daemon_env_tuples must return an error when a path does not exist"
        );
        let msg = result.unwrap_err().message;
        assert!(
            msg.contains(missing.to_str().unwrap()),
            "error message must name the missing path; got: {msg}"
        );
    }

    /// A malformed (unparseable) sys.config is a loud usage error. This is the
    /// gate the `--check` health probe now runs (it calls
    /// `collect_daemon_env_tuples` before exiting 0), so a daemon that would
    /// crash on boot reading a broken sys.config fails the health gate instead
    /// of passing it and then dying on launch.
    #[test]
    fn collect_env_malformed_sys_config_is_loud_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bad = dir.path().join("bad.config");
        // Truncated term: not a valid Erlang config (no closing bracket / dot).
        std::fs::write(&bad, b"[{myapp, [{port, 8080}").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![bad.clone()];

        let result = collect_daemon_env_tuples(&args, None);

        assert!(
            result.is_err(),
            "collect_daemon_env_tuples must return an error for a malformed sys.config"
        );
        let msg = result.unwrap_err().message;
        assert!(
            msg.contains(bad.to_str().unwrap()),
            "error message must name the malformed path; got: {msg}"
        );
    }

    // -- run_start_apps: user-supplied app name validation --------------------
    //
    // OTP atom names must be valid UTF-8 and at most 255 bytes. A user-supplied
    // `--start <app>` or `dream.toml [boot] start_apps` entry that violates
    // either constraint must produce a loud usage error instead of panicking.

    /// A `--start` app name that exceeds OTP's 255-byte atom limit must produce
    /// a `DaemonError` with a descriptive message -- not a panic.
    ///
    /// OTP reference: `erts/emulator/beam/atom.c::erts_atom_put` rejects atoms
    /// longer than 255 bytes (MAX_ATOM_CHARACTERS). DREAM mirrors this via
    /// `erly_symbols::Atom::from_utf8`.
    #[test]
    fn run_start_apps_too_long_app_name_returns_usage_error() {
        let mut args = bare_daemon_args();
        // 256-byte name: one byte over the OTP atom limit.
        let long_name = "a".repeat(256);
        args.start = vec![long_name.clone()];

        let mut sched = test_scheduler();
        let config = dreamvm_config::VmConfig::default();

        let result = run_start_apps(&mut sched, &args, &config, false, &[], false, None);

        assert!(
            result.is_err(),
            "run_start_apps must return an error for a 256-byte app name, not panic"
        );
        let err = result.unwrap_err();
        assert_eq!(
            err.code,
            crate::EXIT_USAGE,
            "too-long app name must produce a usage error (EXIT_USAGE)"
        );
        assert!(
            err.message.contains(&long_name) || err.message.contains("256"),
            "error message must identify the bad app name; got: {:?}",
            err.message
        );
    }

    // -- configure_vm_flags end-to-end scheduler wiring -----------------------
    //
    // These tests pin that configure_vm_flags actually reaches into the
    // scheduler subsystems, not just that the flags parse. They use inline
    // erl_flags (the `--` passthrough surface) to supply vm.args-equivalent
    // tokens without needing a tempfile.
    //
    // OTP refs:
    //   +P -> erlexec.c passes -P N to beam.smp; erl_process.c create_process checks max
    //   +Q -> erlexec.c passes -Q N; not yet wired (v0.6 target)
    //   +S -> erlexec.c passes -S N:M; multi-scheduler v0.6 target
    //   +zdbbl -> erl_init.c erts_dist_buf_busy_limit = new_limit*1024
    //   +Bd/i/c -> erl_init.c break_requested handler installation
    //   +W -> erl_init.c erts_port_tab_create_entries warning mode
    //   +t -> erl_init.c atom_table_size (pre-boot only)
    //   +A -> erlexec.c async_threads; DREAM maps to tokio workers

    /// `+P N` via inline erl_flags wires through to the VM admission limit.
    ///
    /// OTP source: `erts/etc/common/erlexec.c` passes `-P N` to `beam.smp`;
    /// `erts/emulator/beam/erl_process.c::create_process` checks `erts_max_processes`.
    #[test]
    fn configure_vm_flags_plus_p_sets_process_limit() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec!["+P".to_string(), "32768".to_string()];
        let mut sched = test_scheduler();

        configure_vm_flags(&mut sched, &args, None)
            .unwrap_or_else(|e| panic!("configure_vm_flags failed: {}", e.message));

        assert_eq!(
            sched.max_processes(),
            32_768,
            "+P 32768 must wire into the VM process limit"
        );
    }

    /// `+P` absent leaves the VM process limit at its built-in OTP default.
    #[test]
    fn configure_vm_flags_plus_p_absent_leaves_default() {
        let args = bare_daemon_args();
        let mut sched = test_scheduler();
        let before = sched.max_processes();

        configure_vm_flags(&mut sched, &args, None)
            .unwrap_or_else(|e| panic!("configure_vm_flags failed: {}", e.message));

        assert_eq!(
            sched.max_processes(),
            before,
            "+P absent must not change the VM process limit"
        );
    }

    /// `+C <mode>` via inline erl_flags installs the node's time-warp mode into
    /// the shared `dreamvm_process` cell that `system_info(time_warp_mode)` reads.
    ///
    /// OTP source: `erl_init.c::early_init` parses `+C` into the time-offset mode
    /// (default `multi_time_warp`). This single test owns the process-global cell
    /// and restores the default, so it does not leak into sibling tests.
    #[test]
    fn configure_vm_flags_plus_c_sets_time_warp_mode() {
        for (flag, expected) in [
            ("no_time_warp", "no_time_warp"),
            ("single_time_warp", "single_time_warp"),
            ("multi_time_warp", "multi_time_warp"),
        ] {
            let mut args = bare_daemon_args();
            args.erl_flags = vec!["+C".to_string(), flag.to_string()];
            let mut sched = test_scheduler();

            configure_vm_flags(&mut sched, &args, None)
                .unwrap_or_else(|e| panic!("configure_vm_flags failed: {}", e.message));

            assert_eq!(
                dreamvm_process::time_warp_mode_atom_name(),
                expected,
                "+C {flag} must install the time-warp mode"
            );
        }

        // Absent leaves the stored mode unchanged (the last value set above).
        let args = bare_daemon_args();
        let mut sched = test_scheduler();
        configure_vm_flags(&mut sched, &args, None)
            .unwrap_or_else(|e| panic!("configure_vm_flags failed: {}", e.message));
        assert_eq!(
            dreamvm_process::time_warp_mode_atom_name(),
            "multi_time_warp",
            "+C absent must not change the stored mode"
        );

        // Restore the OTP default so we do not leak into sibling tests.
        dreamvm_process::set_time_warp_mode("multi_time_warp");
    }

    /// `+C` is classified `Supported`, not `RaiseNotYet` -- a real OTP release's
    /// `+C <mode>` must not be rejected at the compat gate.
    #[test]
    fn compat_flag_support_plus_c_is_supported() {
        assert_eq!(
            compat_flag_support("+C"),
            Some(CompatFlagSupport::Supported),
            "+C must be Supported so `erl +C <mode>` boots"
        );
        // And the mode token is consumed as its value (arity 1), so the classifier
        // does not treat `multi_time_warp` as a stray flag.
        check_compat_flag_support("erl", &["+C".to_string(), "multi_time_warp".to_string()])
            .expect("`+C multi_time_warp` must pass the compat gate");
    }

    /// Recognized capacity flags with invalid values fail startup even when
    /// unknown forward-compatible flags remain warn-and-continue.
    #[test]
    fn configure_vm_flags_rejects_invalid_capacity_values() {
        for (flag, value) in [
            ("+P", "9999999999"),
            ("+Q", "1023"),
            ("+zdbbl", "0"),
            ("+zdbbl", "2097152"),
        ] {
            let mut args = bare_daemon_args();
            args.erl_flags = vec![flag.to_owned(), value.to_owned()];
            let mut scheduler = test_scheduler();

            let error = configure_vm_flags(&mut scheduler, &args, None)
                .expect_err("recognized invalid capacity flag must fail startup");
            assert!(
                error.message.contains(flag) && error.message.contains(value),
                "unexpected error for {flag} {value}: {}",
                error.message
            );
        }
    }

    #[test]
    fn resolved_file_capacity_limits_reach_runtime_registries() {
        let file = DreamToml::parse("[scheduler]\nmax_processes = 32768\nmax_ets_tables = 16384\n")
            .expect("valid configuration");
        let config = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        let mut scheduler = test_scheduler();

        apply_resolved_capacity_limits(&mut scheduler, &config).expect("resolved limits apply");

        assert_eq!(scheduler.max_processes(), 32_768);
        assert_eq!(
            scheduler
                .ets_registry()
                .read()
                .expect("ETS registry lock")
                .max_tables(),
            16_384
        );
    }

    /// `+zdbbl N` (KB) wires through to the scheduler's dist buffer busy limit
    /// (bytes = N * 1024).
    ///
    /// OTP source: `erts/emulator/beam/erl_init.c`
    /// `erts_dist_buf_busy_limit = new_limit * 1024`.
    #[test]
    fn configure_vm_flags_plus_zdbbl_sets_scheduler_limit_in_bytes() {
        let mut args = bare_daemon_args();
        // +zdbbl 2048 -> 2048 * 1024 = 2 097 152 bytes.
        args.erl_flags = vec!["+zdbbl".to_string(), "2048".to_string()];
        let mut sched = test_scheduler();

        configure_vm_flags(&mut sched, &args, None)
            .unwrap_or_else(|e| panic!("configure_vm_flags failed: {}", e.message));

        assert_eq!(
            sched.dist_buf_busy_limit(),
            2048 * 1024,
            "+zdbbl 2048 must store 2048 * 1024 bytes in the scheduler"
        );
    }

    /// `+zdbbl` absent leaves the scheduler at the OTP default (1 048 576 bytes).
    ///
    /// OTP default: `ERTS_DE_BUSY_LIMIT` in
    /// `erts/emulator/beam/dist.h` = 1 048 576 bytes (1 024 KB).
    #[test]
    fn configure_vm_flags_plus_zdbbl_absent_leaves_otp_default() {
        let args = bare_daemon_args();
        let mut sched = test_scheduler();

        configure_vm_flags(&mut sched, &args, None)
            .unwrap_or_else(|e| panic!("configure_vm_flags failed: {}", e.message));

        assert_eq!(
            sched.dist_buf_busy_limit(),
            1_048_576,
            "+zdbbl absent must leave dist_buf_busy_limit at OTP default 1 048 576 bytes"
        );
    }

    /// `+Q`, `+S`, `+t`, `+Bd`/`+Bi`/`+Bc`, `+W` are parsed and
    /// accepted without error; they are stored-only at v0.5 (subsystems not
    /// yet exposed or multi-scheduler pending). The scheduler must not be
    /// left in an error state when any of these appear in erl_flags.
    ///
    /// OTP refs: `erlexec.c` for -Q/-S/-B/-W; `erl_init.c` for atom_table_size.
    #[test]
    fn configure_vm_flags_stored_only_flags_succeed_without_error() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec![
            "+Q".to_string(),
            "65536".to_string(),
            "+S".to_string(),
            "8".to_string(),
            "+t".to_string(),
            "2097152".to_string(),
            "+Bd".to_string(),
            "+W".to_string(),
            "w".to_string(),
        ];
        let mut sched = test_scheduler();

        // All of these are parsed-and-stored; none produces a DaemonError.
        configure_vm_flags(&mut sched, &args, None).unwrap_or_else(|e| {
            panic!(
                "configure_vm_flags must not error on stored-only flags: {}",
                e.message
            )
        });

        // The process-admission limit is unaffected (only +P touches it).
        let default_sched = test_scheduler();
        assert_eq!(
            sched.max_processes(),
            default_sched.max_processes(),
            "stored-only flags must not alter the process-admission limit"
        );
    }

    /// `+fnl` wires through `configure_vm_flags` to the filename-encoding
    /// override, so `file:native_name_encoding/0` reports `latin1`.
    ///
    /// OTP: `erl_init.c` `case 'f':` maps `+fnl` to `ERL_FILENAME_LATIN1`;
    /// `file_native_name_encoding_0` (erl_unicode.c) then returns `am_latin1`.
    /// The selected build checks the same VM setting consumed by its lexical
    /// BIF; the legacy build drives its registered callback directly.
    #[test]
    fn configure_vm_flags_plus_fnl_sets_native_name_encoding_latin1() {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        use dreamvm_error::NativeOutcome;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        use dreamvm_term::ReprView;

        fn report(sched: &Scheduler) -> &'static str {
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                use dreamvm_resources::vm_settings::NativeNameEncoding;
                match sched.vm_settings().native_name_encoding() {
                    Some(NativeNameEncoding::Latin1) => "latin1",
                    Some(NativeNameEncoding::Utf8) => "utf8",
                    None => panic!("filename encoding override was not installed"),
                }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let _ = sched;
                let bif = dreamvm_bif_file::BIF_REGISTRY
                    .iter()
                    .find(|e| {
                        e.module == "file" && e.function == "native_name_encoding" && e.arity == 0
                    })
                    .expect("native_name_encoding/0 registered");
                match (bif.func)(&[]) {
                    NativeOutcome::Return(t) => match t.view() {
                        ReprView::Atom(a) if a.atom().as_str() == "latin1" => "latin1",
                        ReprView::Atom(a) if a.atom().as_str() == "utf8" => "utf8",
                        other => panic!("expected encoding atom, got {other:?}"),
                    },
                    _ => panic!("expected a Term"),
                }
            }
        }

        let mut args = bare_daemon_args();
        args.erl_flags = vec!["+fnl".to_string()];
        let mut sched = test_scheduler();
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(
            dreamvm_bif_erlang::BIF_REGISTRY.iter().any(|entry| {
                entry.module == "file"
                    && entry.function == "native_name_encoding"
                    && entry.arity == 0
            }),
            "selected file:native_name_encoding/0 provider must be linked"
        );
        dreamvm_bif_erlang::set_current_vm(sched.vm_registries());
        configure_vm_flags(&mut sched, &args, None).expect("+fnl must apply cleanly");
        assert_eq!(
            report(&sched),
            "latin1",
            "+fnl must make the BIF report latin1"
        );

        // Precedence: a later +fnu wins, and clearing restores the default.
        let mut args = bare_daemon_args();
        args.erl_flags = vec!["+fnu".to_string()];
        configure_vm_flags(&mut sched, &args, None).expect("+fnu must apply cleanly");
        assert_eq!(report(&sched), "utf8", "+fnu must make the BIF report utf8");

        dreamvm_bif_erlang::clear_current_vm();
    }

    /// L3: a `sys.config` setting `error_logger_format_depth` drives the boot
    /// wiring (`extract_format_depth_config` + per-VM settings seed)
    /// so the registered `error_logger:get_format_depth/0` BIF reports the
    /// configured (clamped) value instead of the OTP default `unlimited`.
    ///
    /// OTP: `error_logger:get_format_depth/0` reads
    /// `application:get_env(kernel, error_logger_format_depth, unlimited)` and
    /// returns `max(10, Depth)`; DREAM seeds the depth into the VM settings
    /// at boot and the BIF applies the clamp. This drives the real BIF through
    /// its registry after the boot wiring runs.
    #[test]
    fn sys_config_error_logger_format_depth_wires_to_get_format_depth_bif() {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        use dreamvm_error::NativeOutcome;
        use dreamvm_term::ReprView;

        // Read the selected BIF body directly; the legacy build retains its
        // registry callback path. Both consume the boot-seeded VM setting.
        let report = || {
            #[cfg(feature = "term-heap-kernel-migration")]
            let value = dreamvm_logging::bifs::bif_error_logger_get_format_depth_0_inner()
                .expect("get_format_depth/0 body succeeds");
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let value = {
                let bif = dreamvm_logging::BIF_REGISTRY
                    .iter()
                    .find(|e| {
                        e.module == "error_logger"
                            && e.function == "get_format_depth"
                            && e.arity == 0
                    })
                    .expect("get_format_depth/0 registered");
                match (bif.func)(&[]) {
                    NativeOutcome::Return(value) => value,
                    _ => panic!("expected a Term"),
                }
            };
            match value.view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                ReprView::Int(n) => n.to_string(),
                other => panic!("expected atom or integer, got {other:?}"),
            }
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let cfg_path = dir.path().join("depth.config");
        std::fs::write(&cfg_path, b"[{kernel, [{error_logger_format_depth, 30}]}].").unwrap();

        let mut args = bare_daemon_args();
        args.sys_config = vec![cfg_path];
        let sched = test_scheduler();
        let settings = sched.vm_settings();
        dreamvm_bif_erlang::set_current_vm(sched.vm_registries());
        let install = |raw: Option<erly_etf::Term>| {
            let value = raw
                .as_ref()
                .map(|term| dreamvm_etf::etf_to_dream(term, sched.atom_table()))
                .transpose()
                .unwrap();
            settings.set_format_depth_term(value.as_ref());
        };

        // Boot wiring: extract from sys.config + push into the backend.
        let depth = extract_format_depth_config(&args, None);
        assert_eq!(
            depth,
            Some(erly_etf::Term::SmallInteger(30)),
            "config value must be extracted"
        );
        install(depth);
        assert_eq!(
            report(),
            "30",
            "BIF must report the configured depth (>=10)"
        );

        // A value below the OTP floor is clamped to 10 by the BIF.
        let cfg_lo = dir.path().join("lo.config");
        std::fs::write(&cfg_lo, b"[{kernel, [{error_logger_format_depth, 3}]}].").unwrap();
        let mut args_lo = bare_daemon_args();
        args_lo.sys_config = vec![cfg_lo];
        install(extract_format_depth_config(&args_lo, None));
        assert_eq!(report(), "10", "depth below 10 must clamp to the OTP floor");

        // No setting -> backend default `unlimited`.
        let args_none = bare_daemon_args();
        install(extract_format_depth_config(&args_none, None));
        assert_eq!(
            report(),
            "unlimited",
            "absent error_logger_format_depth must leave the OTP default"
        );

        dreamvm_bif_erlang::clear_current_vm();
    }

    /// Unknown `+` flags produce a warn-and-continue (not an error) from
    /// `configure_vm_flags` in normal mode.
    ///
    /// OTP: `erlexec.c` emits `fprintf(stderr, ...)` on some unknown flags;
    /// this is DREAM's equivalent -- warn, don't crash.
    #[test]
    fn configure_vm_flags_unknown_plus_flag_warns_not_errors() {
        let mut args = bare_daemon_args();
        // +ZZunknown is not a recognised flag; must warn, not error.
        args.erl_flags = vec!["+ZZunknown".to_string(), "99".to_string()];
        let mut sched = test_scheduler();

        let result = configure_vm_flags(&mut sched, &args, None);
        assert!(
            result.is_ok(),
            "unknown +flag in normal mode must warn-and-continue (Ok), not error: {}",
            result.err().map(|e| e.message).unwrap_or_default()
        );
    }

    #[test]
    fn inline_runtime_flags_consume_the_terminal_s_marker_only() {
        let parsed = inline_runtime_vm_flags(&flags(&[
            "+ZZunknown",
            "99",
            "-noshell",
            "++S",
            "runner",
            "main",
        ]));

        assert!(parsed.iter().any(|flag| flag.name == "+ZZunknown"));
        assert!(parsed.iter().all(|flag| flag.name != "++S"));
    }

    /// `extract_async_threads` returns the `+A N` value from inline erl_flags.
    ///
    /// OTP: `erlexec.c` maps `+A N` to `-async_threads N` before forking beam.smp;
    /// DREAM maps it to tokio's worker_threads at runtime construction.
    #[test]
    fn extract_async_threads_reads_plus_a_from_erl_flags() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec!["+A".to_string(), "16".to_string()];
        assert_eq!(
            extract_async_threads(&args, None),
            Some(16),
            "+A 16 must be extracted from erl_flags"
        );
    }

    #[test]
    fn extract_async_threads_reads_glued_plus_a_from_erl_flags() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec!["+A1".to_string()];
        assert_eq!(
            extract_async_threads(&args, None),
            Some(1),
            "+A1 must be extracted from erl_flags"
        );
    }

    /// `extract_async_threads` returns `None` when `+A` is absent.
    #[test]
    fn extract_async_threads_absent_returns_none() {
        let args = bare_daemon_args();
        assert_eq!(
            extract_async_threads(&args, None),
            None,
            "absent +A must yield None"
        );
    }

    // -- extract_atom_table_size --

    /// `extract_atom_table_size` returns the `+t N` value from inline erl_flags.
    ///
    /// OTP: `erl_init.c::process_runtime_flags` sets `atom_table_size` before
    /// `erts_atom_table_init` is called -- a pre-boot flag.
    /// DREAM mirrors this by extracting `+t` before scheduler construction.
    #[test]
    fn extract_atom_table_size_reads_plus_t_from_erl_flags() {
        let mut args = bare_daemon_args();
        args.erl_flags = vec!["+t".to_string(), "2097152".to_string()];
        assert_eq!(
            extract_atom_table_size(&args, None),
            Some(2_097_152),
            "+t 2097152 must be extracted from erl_flags"
        );
    }

    /// `extract_atom_table_size` returns `None` when `+t` is absent.
    #[test]
    fn extract_atom_table_size_absent_returns_none() {
        let args = bare_daemon_args();
        assert_eq!(
            extract_atom_table_size(&args, None),
            None,
            "absent +t must yield None"
        );
    }

    /// `+t` from a vm.args file is also extracted correctly.
    ///
    /// The pre-boot extraction reads the same vm.args path as the rest of the
    /// vm-flags pipeline, so an operator who puts `+t 4194304` in their
    /// `vm.args` (the release-ops pattern) gets a correctly-sized atom table.
    #[test]
    fn extract_atom_table_size_reads_plus_t_from_vm_args_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let vm_args = dir.path().join("vm.args");
        std::fs::write(&vm_args, "+t 4194304\n").unwrap();

        let args = bare_daemon_args();
        assert_eq!(
            extract_atom_table_size(&args, Some(vm_args.as_path())),
            Some(4_194_304),
            "+t 4194304 in vm.args must be extracted"
        );
    }

    #[test]
    fn configured_atom_table_accepts_the_supported_boundaries() {
        let minimum = configured_atom_table(Some(AtomLimit::MIN.into()), None)
            .expect("OTP's minimum +t value must be accepted");
        assert_eq!(minimum.capacity(), AtomLimit::MIN);

        let maximum = configured_atom_table(Some(AtomLimit::MAX.into()), None)
            .expect("DREAM's maximum +t value must be accepted");
        assert_eq!(maximum.capacity(), AtomLimit::MAX);
    }

    #[test]
    fn configured_atom_table_uses_cgroup_advisory_before_construction() {
        let table = configured_atom_table(
            None,
            Some(dreamvm_config::MemoryLimit::Bytes(128 * 1024 * 1024)),
        )
        .expect("advisory atom limit");
        assert_eq!(table.capacity(), 262_144);

        let explicit = configured_atom_table(
            Some(524_288),
            Some(dreamvm_config::MemoryLimit::Bytes(128 * 1024 * 1024)),
        )
        .expect("explicit +t overrides the cgroup advisory");
        assert_eq!(explicit.capacity(), 524_288);
    }

    #[test]
    fn configured_atom_table_rejects_values_instead_of_clamping_them() {
        for requested in [
            u64::from(AtomLimit::MIN - 1),
            u64::from(AtomLimit::MAX) + 1,
            u64::MAX,
        ] {
            let error = match configured_atom_table(Some(requested), None) {
                Ok(_) => panic!("an unsupported +t value must fail startup"),
                Err(error) => error,
            };
            assert_eq!(error.code, EXIT_USAGE);
            assert_eq!(
                error.message,
                format!(
                    "bad atom table size {requested}; expected {}..={}",
                    AtomLimit::MIN,
                    AtomLimit::MAX,
                )
            );
        }
    }

    // -- extract_sync_nodes_config + wait_sync_nodes (#co-3) -----------------
    //
    // OTP reference: `lib/kernel/src/kernel_config.erl::sync_nodes/0` and
    // `wait_nodes/2` (OTP 27, lines 96-158).

    /// `extract_sync_nodes_config` returns all-empty when no sys.config files
    /// are configured (the common case for a standalone node).
    #[test]
    fn extract_sync_nodes_config_empty_when_no_sys_config() {
        let args = bare_daemon_args();
        let result = extract_sync_nodes_config(&args, None).expect("no sys.config is valid");
        assert!(
            result.optional.is_empty(),
            "optional must be empty with no sys.config"
        );
        assert!(
            result.mandatory.is_empty(),
            "mandatory must be empty with no sys.config"
        );
        assert_eq!(
            result.timeout_ms, None,
            "timeout_ms must be None with no sys.config"
        );
    }

    /// `extract_sync_nodes_config` reads `sync_nodes_optional` and
    /// `sync_nodes_timeout` from a `sys.config` file when provided.
    #[test]
    fn extract_sync_nodes_config_reads_optional_and_timeout_from_sys_config() {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        std::io::Write::write_all(
            &mut f,
            b"[{kernel, [{sync_nodes_optional, ['n1@host', 'n2@host']}, \
               {sync_nodes_timeout, 5000}]}].",
        )
        .expect("write sys.config");

        let mut args = bare_daemon_args();
        args.sys_config = vec![f.path().to_path_buf()];

        let result = extract_sync_nodes_config(&args, None).expect("valid sync_nodes config");
        assert_eq!(
            result.optional,
            vec!["n1@host", "n2@host"],
            "optional nodes must be read from sys.config"
        );
        assert!(
            result.mandatory.is_empty(),
            "mandatory must be empty when only optional is set"
        );
        assert_eq!(
            result.timeout_ms,
            Some(5000),
            "timeout_ms must be read from sys.config"
        );
    }

    /// `extract_sync_nodes_config` reads `sync_nodes_mandatory` from a
    /// sys.config file.
    #[test]
    fn extract_sync_nodes_config_reads_mandatory_from_sys_config() {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        std::io::Write::write_all(
            &mut f,
            b"[{kernel, [{sync_nodes_mandatory, ['peer@cluster']}, \
               {sync_nodes_timeout, 30000}]}].",
        )
        .expect("write sys.config");

        let mut args = bare_daemon_args();
        args.sys_config = vec![f.path().to_path_buf()];

        let result = extract_sync_nodes_config(&args, None).expect("valid sync_nodes config");
        assert_eq!(
            result.mandatory,
            vec!["peer@cluster"],
            "mandatory nodes must be read from sys.config"
        );
        assert!(
            result.optional.is_empty(),
            "optional must be empty when only mandatory is set"
        );
        assert_eq!(result.timeout_ms, Some(30000));
    }

    /// A `sync_nodes_timeout` of `0` must fail the daemon loud at the boot
    /// consumption point, mirroring OTP `kernel_config:get_sync_timeout/0`
    /// which requires `is_integer(T), T > 0` and otherwise throws
    /// `{error, {badopt, {sync_nodes_timeout, 0}}}` when the kernel app starts.
    /// DREAM previously coerced `0` to a no-wait timeout silently.
    #[test]
    fn extract_sync_nodes_config_zero_timeout_is_loud_badopt() {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        std::io::Write::write_all(&mut f, b"[{kernel, [{sync_nodes_timeout, 0}]}].")
            .expect("write sys.config");

        let mut args = bare_daemon_args();
        args.sys_config = vec![f.path().to_path_buf()];

        let err = extract_sync_nodes_config(&args, None)
            .expect_err("a zero sync_nodes_timeout must be a loud badopt, not a silent coercion");
        assert!(
            err.message.contains("badopt") && err.message.contains("sync_nodes_timeout"),
            "diagnostic must name the badopt and the offending key, got: {}",
            err.message
        );
    }

    /// A non-integer, non-`infinity` `sync_nodes_timeout` is a badopt at boot.
    /// OTP ref: `kernel_config:get_sync_timeout/0` final clause.
    #[test]
    fn extract_sync_nodes_config_non_integer_timeout_is_loud_badopt() {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        std::io::Write::write_all(&mut f, b"[{kernel, [{sync_nodes_timeout, soon}]}].")
            .expect("write sys.config");

        let mut args = bare_daemon_args();
        args.sys_config = vec![f.path().to_path_buf()];

        let err = extract_sync_nodes_config(&args, None)
            .expect_err("a non-integer sync_nodes_timeout must be a loud badopt");
        assert!(
            err.message.contains("badopt") && err.message.contains("sync_nodes_timeout"),
            "diagnostic must name the badopt and key, got: {}",
            err.message
        );
    }

    /// A non-list `sync_nodes_mandatory` is a badopt at boot. OTP ref:
    /// `kernel_config:get_sync_mandatory_nodes/0` (`is_list/1` guard).
    #[test]
    fn extract_sync_nodes_config_non_list_mandatory_is_loud_badopt() {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        std::io::Write::write_all(&mut f, b"[{kernel, [{sync_nodes_mandatory, 'n1@host'}]}].")
            .expect("write sys.config");

        let mut args = bare_daemon_args();
        args.sys_config = vec![f.path().to_path_buf()];

        let err = extract_sync_nodes_config(&args, None)
            .expect_err("a non-list sync_nodes_mandatory must be a loud badopt");
        assert!(
            err.message.contains("badopt") && err.message.contains("sync_nodes_mandatory"),
            "diagnostic must name the badopt and key, got: {}",
            err.message
        );
    }

    /// A valid `infinity` timeout + a list mandatory set passes cleanly --
    /// the validation must not reject well-formed config.
    #[test]
    fn extract_sync_nodes_config_infinity_and_list_are_valid() {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        std::io::Write::write_all(
            &mut f,
            b"[{kernel, [{sync_nodes_timeout, infinity}, \
               {sync_nodes_mandatory, ['n1@host']}]}].",
        )
        .expect("write sys.config");

        let mut args = bare_daemon_args();
        args.sys_config = vec![f.path().to_path_buf()];

        let result =
            extract_sync_nodes_config(&args, None).expect("infinity + list config is valid");
        assert_eq!(result.timeout_ms, None, "infinity maps to None");
        assert_eq!(result.mandatory, vec!["n1@host"]);
    }

    /// `wait_sync_nodes` is a no-op and returns `Ok(())` when both lists are
    /// empty (the common case -- no sync_nodes configured).
    ///
    /// This is the fast-path guard in `wait_sync_nodes`; verifying it does not
    /// panic or hang is the baseline correctness check.
    #[tokio::test]
    async fn wait_sync_nodes_noop_when_both_lists_empty() {
        use std::sync::Arc;
        let at = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut node = dreamvm_node::DreamNode::start(
            NodeName::parse("test@localhost").unwrap(),
            "cookie",
            at,
        )
        .expect("DreamNode::start");
        let mut scheduler = dreamvm_sched::Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );

        let sync = dreamvm_config::SyncNodesConfig::default();
        let result = wait_sync_nodes(&mut node, &mut scheduler, &sync).await;
        assert!(
            result.is_ok(),
            "wait_sync_nodes must return Ok(()) when both lists are empty"
        );
    }

    /// `wait_sync_nodes` returns `Ok(())` immediately when the mandatory and
    /// optional lists are both empty -- no polling loop is entered.
    #[tokio::test]
    async fn wait_sync_nodes_returns_ok_immediately_for_empty_config() {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let at = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut node = dreamvm_node::DreamNode::start(
            NodeName::parse("test2@localhost").unwrap(),
            "cookie",
            at,
        )
        .expect("DreamNode::start");
        let mut scheduler = dreamvm_sched::Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );

        let sync = dreamvm_config::SyncNodesConfig::default();
        let start = Instant::now();
        let result = wait_sync_nodes(&mut node, &mut scheduler, &sync).await;
        let elapsed = start.elapsed();

        assert!(result.is_ok(), "must return Ok for empty config");
        assert!(
            elapsed < Duration::from_millis(100),
            "empty sync_nodes must return in <100 ms (no sleep), took {elapsed:?}"
        );
    }

    /// A custom-`epmd_module` node dials a mandatory peer THROUGH the daemon's
    /// `wait_sync_nodes` barrier, a POST-boot outbound dial, and connects with
    /// NO `epmd` contacted. This is the regression guard for the serve-loop /
    /// sync-barrier pump wiring: `wait_sync_nodes` resolves the peer's port by
    /// applying `address_please/3` + `port_please/2` on the VM across the
    /// native-callback boundary, and those replies only land while the scheduler
    /// is pumped. Before the fix nothing drove the scheduler during the barrier's
    /// `node.connect`, so the dial deadlocked and the barrier timed out with
    /// `mandatory_nodes_down`. With `maybe_pump_dial` wrapping the dial it
    /// resolves and the barrier returns `Ok`.
    ///
    /// The nodes carry a BOGUS `epmd` address (`127.0.0.1:1`, nothing listening);
    /// any stray `epmd` dial would fail against it, so a clean connect is the
    /// proof `epmd` was bypassed. Mirrors the node crate's
    /// `custom_epmd_module_dispatch` fixture but drives the ACTUAL daemon
    /// `wait_sync_nodes` code path rather than a hand-rolled pump.
    ///
    /// Skips when the pinned `erlc` is absent (matches the repo's erlc-gated
    /// tests). `multi_thread` flavor is required: the pump uses `block_in_place`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn wait_sync_nodes_dials_custom_epmd_peer_through_barrier() {
        use std::net::{SocketAddr, TcpListener};
        use std::path::{Path, PathBuf};
        use std::process::Command;
        use std::sync::Arc;
        use std::time::Duration;

        use dreamvm_atom_table::AtomTable;
        use dreamvm_bif_erlang::BifTable;
        use dreamvm_ir::{DreamModule, lower};
        use dreamvm_node::DreamNode;
        use dreamvm_sched::Scheduler;

        const COOKIE: &str = "serve_loop_epmd_cookie";
        const BOGUS_EPMD: SocketAddr =
            SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 1);

        fn erlc_path() -> Option<PathBuf> {
            let home = std::env::var_os("HOME")?;
            let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5/bin/erlc");
            erlc.is_file().then_some(erlc)
        }

        let Some(erlc) = erlc_path() else {
            eprintln!("skip: pinned erlc not installed");
            return;
        };

        // Keep an OS-selected port reserved while the fixture is compiled and
        // its nodes are constructed. Fixed per-slot ports collide when two
        // worktrees run this test concurrently. Release the reservation only
        // immediately before starting the listen handoff.
        let port_reservation =
            TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("reserve listener port");
        let port = port_reservation
            .local_addr()
            .expect("reserved listener address")
            .port();

        // A fixed-for-this-run `my_epmd`: listen binds `port`, register_node
        // demands the exact bound port (proving the real port is passed) and
        // assigns creation 42, address_please returns the IP, and port_please
        // returns the reserved port.
        let src = format!(
            "-module(my_epmd).
-export([start_link/0, listen_port_please/2, register_node/3, address_please/3, port_please/2]).
start_link() -> ignore.
listen_port_please(_Name, _Host) -> {{ok, {port}}}.
register_node(_Name, {port}, _Family) -> {{ok, 42}};
register_node(_Name, _OtherPort, _Family) -> {{error, wrong_port}}.
address_please(_Name, _Host, _Family) -> {{ok, {{127,0,0,1}}}}.
port_please(_Name, _Ip) -> {{port, {port}, 6}}.
"
        );

        let dir = tempfile::tempdir().expect("tempdir");

        // Compile my_epmd.beam with the pinned erlc.
        let erl = dir.path().join("my_epmd.erl");
        std::fs::write(&erl, &src).expect("write .erl");
        let status = Command::new(&erlc)
            .arg("-o")
            .arg(dir.path())
            .arg(&erl)
            .status()
            .expect("spawn erlc");
        assert!(status.success(), "erlc failed for my_epmd");
        let beam = std::fs::read(dir.path().join("my_epmd.beam")).expect("read .beam");

        let build_scheduler = |beam: &[u8]| -> Scheduler {
            let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
            let repr = dreamvm_loader::parse_beam(beam).expect("parse .beam");
            let lowered: DreamModule = lower(&repr, &BifTable::new()).expect("lower");
            let _module = sched
                .activate_portable_module(Arc::new(lowered))
                .expect("portable EPMD fixture activates");
            sched
        };

        let build_node = |name: &str, sched: &Scheduler| -> DreamNode {
            DreamNode::with_epmd(
                NodeName::parse(name).unwrap(),
                COOKIE,
                sched.arc_atom_table(),
                BOGUS_EPMD,
            )
            .expect("valid node")
            .with_visibility(true)
            .with_epmd_module(Some("my_epmd"))
            .with_native_callback_handle(sched.native_callback_handle())
        };

        let mut sched_a = build_scheduler(&beam);
        let mut sched_b = build_scheduler(&beam);
        let mut node_a = build_node("sa3@127.0.0.1", &sched_a);
        let mut node_b = build_node("sb3@127.0.0.1", &sched_b);

        // A listens (the pumped boot path, which is the working example we mirror).
        drop(port_reservation);
        let bound = pump_scheduler_until(
            &mut sched_a,
            node_a.listen(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("A.listen via my_epmd");
        assert_eq!(bound, port, "listen_port_please must fix the bind port");

        // B dials A THROUGH the daemon barrier: A is a mandatory sync peer. The
        // barrier's outbound `node.connect` now pumps sched_b so the custom-epmd
        // callbacks resolve. A accepts the inbound handshake concurrently (inbound
        // needs no pump). Without the pump wiring this join would time out.
        let sync = dreamvm_config::SyncNodesConfig {
            mandatory: vec!["sa3@127.0.0.1".to_owned()],
            optional: Vec::new(),
            timeout_ms: Some(10_000),
        };
        let (b_res, a_acc) = tokio::join!(
            wait_sync_nodes(&mut node_b, &mut sched_b, &sync),
            node_a.accept_loop(Some(1), Some(Duration::from_secs(10))),
        );

        b_res.expect("wait_sync_nodes must connect B to the mandatory custom-epmd peer");
        let accepted = a_acc.expect("A.accept_loop");
        assert_eq!(
            accepted,
            vec![NodeName::parse("sb3@127.0.0.1").unwrap()],
            "A must accept B's inbound dial routed through the barrier"
        );
        assert!(
            node_b
                .nodes_connected()
                .contains(&NodeName::parse("sa3@127.0.0.1").unwrap()),
            "B's pool must hold the mandatory peer after the barrier returns"
        );
    }

    // -- reopen_stderr_log_fd ---------------------------------------------------

    /// `reopen_stderr_log_fd` must return `Ok(false)` when fd 2 is not a
    /// regular file (pipe, terminal, socket). In a normal test run stderr is
    /// a pipe or tty, so this exercises the "not a named file" fast-path
    /// without mutating the global fd.
    ///
    /// If this test is run with stderr redirected to a file (e.g. in CI
    /// with `cargo test 2>/tmp/test.log`), the function will return `Ok(true)`
    /// and the assertion is adjusted accordingly. Either outcome is a correct
    /// result.
    #[cfg(unix)]
    #[test]
    fn reopen_stderr_log_fd_does_not_panic_on_non_file_stderr() {
        // Calling reopen_stderr_log_fd does not panic regardless of what fd 2
        // is connected to. The result is Ok(bool) or Err(_); never a panic.
        let result = reopen_stderr_log_fd();
        assert!(
            result.is_ok(),
            "reopen_stderr_log_fd must not return Err when fd 2 is a pipe/tty"
        );
    }

    /// On Linux, verify that `reopen_stderr_log_fd` correctly performs a full
    /// fd-reopen when stderr is redirected to a regular file.
    ///
    /// Strategy: open a tempfile, dup2 it onto a spare fd (NOT fd 2 -- we
    /// don't want to permanently clobber test process stderr), and instead
    /// verify the path-resolution + open mechanics by confirming that the path
    /// we'd resolve for the current fd 2 is an absolute path (or non-file).
    ///
    /// A full round-trip test (dup2-onto-fd-2, rename, reopen, verify write)
    /// requires running the daemon as a subprocess and is covered by the
    /// acceptance harness. The unit test verifies the logical preconditions.
    #[cfg(target_os = "linux")]
    #[test]
    fn reopen_stderr_log_fd_resolves_proc_fd_2_path() {
        // /proc/self/fd/2 must be readable on Linux.
        let link = std::fs::read_link("/proc/self/fd/2");
        assert!(
            link.is_ok(),
            "/proc/self/fd/2 must be readable on Linux: {:?}",
            link
        );
        let path = link.unwrap();
        // In production, stderr is redirected to a log file and /proc/self/fd/2
        // resolves to an absolute path (the file). In test runners stderr is
        // typically a pipe (target `pipe:[N]`) or socket; accept either shape.
        let path_str = path.to_string_lossy();
        let is_pseudo = path_str.starts_with("pipe:")
            || path_str.starts_with("socket:")
            || path_str.starts_with("anon_inode:");
        assert!(
            path.is_absolute() || is_pseudo,
            "/proc/self/fd/2 target must be an absolute path or a pseudo-fd, got: {path:?}"
        );
    }

    // -- sd_notify_send / sd_notify_stopping: STOPPING=1 datagram -------------
    //
    // We test the underlying `sd_notify_send` helper directly with a known
    // socket path rather than routing through `sd_notify_stopping` (which reads
    // NOTIFY_SOCKET from the environment).  This avoids the Rust 2024 `unsafe`
    // requirement for `set_var` / `remove_var` and the inherent process-global-env
    // race across parallel test threads.
    //
    // The production path:
    //   sd_notify_stopping()  ->  env::var("NOTIFY_SOCKET")  ->  sd_notify_send()
    //
    // The interesting logic (create an unbound datagram socket, resolve the
    // Unix address, and send) lives in `sd_notify_send` and is exercised here.

    /// `sd_notify_send` delivers `STOPPING=1\n` to a Unix datagram socket.
    ///
    /// Binds a receiver socket in a tempdir, calls `sd_notify_send` with the
    /// stopping payload, and asserts the received datagram is exactly
    /// "STOPPING=1\n".  This exercises the send primitive that both
    /// `sd_notify_stopping` and `sd_notify_ready` delegate to.
    #[cfg(unix)]
    #[test]
    fn sd_notify_send_delivers_stopping_payload_to_socket() {
        use std::os::unix::net::UnixDatagram;

        let dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = dir.path().join("notify.sock");
        let path_str = socket_path.to_str().expect("socket path must be UTF-8");

        // Bind the receiver.
        let receiver = UnixDatagram::bind(&socket_path).expect("bind receiver socket");
        receiver
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("set recv timeout");

        // Call the underlying helper directly -- no env-var manipulation needed.
        sd_notify_send(path_str, b"STOPPING=1\n", "STOPPING=1");

        // Verify the datagram.
        let mut buf = [0u8; 256];
        let n = receiver
            .recv(&mut buf)
            .expect("must receive a datagram within 5 s");
        let payload = std::str::from_utf8(&buf[..n]).expect("payload must be UTF-8");
        assert_eq!(
            payload, "STOPPING=1\n",
            "sd_notify_send must deliver exactly \"STOPPING=1\\n\", got: {payload:?}"
        );
    }

    /// `sd_notify_send` also delivers `READY=1\n` correctly.
    ///
    /// Verifies the helper is payload-agnostic: the same send path used for
    /// STOPPING=1 delivers READY=1 to the same socket type.
    #[cfg(unix)]
    #[test]
    fn sd_notify_send_delivers_ready_payload_to_socket() {
        use std::os::unix::net::UnixDatagram;

        let dir = tempfile::tempdir().expect("create tempdir");
        let socket_path = dir.path().join("notify_ready.sock");
        let path_str = socket_path.to_str().expect("socket path must be UTF-8");

        let receiver = UnixDatagram::bind(&socket_path).expect("bind receiver socket");
        receiver
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("set recv timeout");

        sd_notify_send(path_str, b"READY=1\n", "READY=1");

        let mut buf = [0u8; 256];
        let n = receiver
            .recv(&mut buf)
            .expect("must receive a datagram within 5 s");
        let payload = std::str::from_utf8(&buf[..n]).expect("payload must be UTF-8");
        assert_eq!(
            payload, "READY=1\n",
            "sd_notify_send must deliver exactly \"READY=1\\n\", got: {payload:?}"
        );
    }

    /// Linux systemd may supply an abstract `NOTIFY_SOCKET`, written as
    /// `@name` in the environment. It uses the same wire payload as a
    /// filesystem-backed socket.
    #[cfg(target_os = "linux")]
    #[test]
    fn sd_notify_send_delivers_to_abstract_socket() {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixDatagram};

        let name = format!("dreamvm-notify-test-{}", std::process::id());
        let address = SocketAddr::from_abstract_name(name.as_bytes())
            .expect("create abstract notify address");
        let receiver = UnixDatagram::bind_addr(&address).expect("bind abstract notify socket");
        receiver
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("set recv timeout");

        sd_notify_send(&format!("@{name}"), b"READY=1\n", "READY=1");

        let mut buf = [0u8; 256];
        let n = receiver
            .recv(&mut buf)
            .expect("must receive an abstract-socket datagram within 5 s");
        assert_eq!(&buf[..n], b"READY=1\n");
    }

    /// `sd_notify_stopping` is a no-op (does not panic) when NOTIFY_SOCKET is unset.
    #[test]
    fn sd_notify_stopping_is_noop_when_notify_socket_unset() {
        // If NOTIFY_SOCKET is set in the outer environment (e.g. by a parent systemd
        // unit running the test suite), the function would send to the real socket.
        // That is harmless but not the no-op path we want to assert; skip instead.
        if std::env::var("NOTIFY_SOCKET").is_ok() {
            return;
        }
        // Must not panic.
        sd_notify_stopping();
    }

    // -- K-C C-4 boot-install proof tests ------------------------------------
    //
    // Each test runs the install function on a fresh bare Scheduler (no OTP boot,
    // no prior `run_start_apps`) and asserts that after the install + one
    // scheduler slot, the OTP registered name resolves to a live pid.
    //
    // The no-collide path (name already registered) is also covered: a second
    // install call must be a silent no-op, not a double-registration.
    //
    // A tokio multi-thread runtime is needed because the install functions call
    // `tokio::runtime::Handle::current()` and the drive tasks spawn tokio futures.

    fn boot_install_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("boot_install_runtime builds")
    }

    fn bare_scheduler() -> dreamvm_sched::Scheduler {
        dreamvm_sched::Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            crate::build_bif_table(),
        )
    }

    #[test]
    fn cli_shutdown_waits_for_a_sibling_owned_application_master() {
        use dreamvm_process::{ExitReason, SpawnOpts};
        use dreamvm_term::Term;

        let mut schedulers =
            dreamvm_sched::SchedulerSet::build(bare_scheduler(), 2).into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let sibling_master = sibling.test_admit_resident(SpawnOpts::default());

        primary.init_otp_ac_tab_ets();
        let atoms = primary.arc_atom_table();
        let caller = primary
            .test_resident_pids()
            .into_iter()
            .next()
            .expect("primary runtime helper");
        let table = Term::atom_indexed(atoms.intern("ac_tab").expect("intern ac_tab"));
        let row_key = Term::tuple2(
            Term::atom_indexed(
                atoms
                    .intern("application_master")
                    .expect("intern application_master"),
            ),
            Term::atom_indexed(
                atoms
                    .intern("cli_shutdown_sibling")
                    .expect("intern application name"),
            ),
        );
        primary
            .ets_registry()
            .read()
            .expect("ETS registry lock")
            .insert(
                &table,
                &caller,
                Term::tuple2(row_key, Term::pid(sibling_master.clone())),
            )
            .expect("insert sibling application master row");

        assert!(
            !cli_graceful_shutdown_complete(&mut primary),
            "primary-local drain must not finish while a sibling master is live"
        );
        sibling.terminate_process(&sibling_master, ExitReason::Kill);
        assert!(
            cli_graceful_shutdown_complete(&mut primary),
            "exact sibling removal must release the CLI shutdown wait"
        );
    }

    fn assert_registered_live(sched: &dreamvm_sched::Scheduler, name: &str) {
        use dreamvm_process::RegName;
        use dreamvm_term::AtomIndex;
        use erly_symbols::Atom;
        let atom = Atom::from_utf8(name.as_bytes()).expect("ascii name");
        let idx = AtomIndex::pack(atom, 0, 0);
        let pid = match sched.process_services().whereis_name(&idx) {
            Some(RegName::Pid(p)) => p,
            other => panic!("{name}: expected a Pid registration after install, got {other:?}"),
        };
        assert!(
            sched.test_contains_resident(&pid),
            "{name} is registered but the supervisor process is not alive"
        );
    }

    /// K-C C-4a proof: `install_native_code_host` registers `code_server` as a
    /// live supervised pid on the bare-VM path (no OTP kernel boot).
    #[test]
    fn kc_c4a_code_host_registers_code_server_on_bare_vm() {
        let rt = boot_install_runtime();
        let _guard = rt.enter();
        let mut sched = bare_scheduler();

        install_native_code_host(&mut sched);

        assert_registered_live(&sched, "code_server");
    }

    /// K-C C-4a no-collide: a second `install_native_code_host` call when
    /// `code_server` is already registered must be a silent no-op -- the
    /// registration count does not change and no process is double-spawned.
    #[test]
    fn kc_c4a_code_host_no_collide_skips_when_already_registered() {
        let rt = boot_install_runtime();
        let _guard = rt.enter();
        let mut sched = bare_scheduler();

        // First install: registers code_server.
        install_native_code_host(&mut sched);
        let first_pid = {
            use dreamvm_process::RegName;
            use dreamvm_term::AtomIndex;
            use erly_symbols::Atom;
            let idx = AtomIndex::pack(Atom::from_utf8(b"code_server").unwrap(), 0, 0);
            match sched.process_services().whereis_name(&idx) {
                Some(RegName::Pid(p)) => p,
                other => panic!("first install must register code_server; got {other:?}"),
            }
        };

        // Second install: must be a no-op (no panic, no new registration).
        install_native_code_host(&mut sched);

        let second_pid = {
            use dreamvm_process::RegName;
            use dreamvm_term::AtomIndex;
            use erly_symbols::Atom;
            let idx = AtomIndex::pack(Atom::from_utf8(b"code_server").unwrap(), 0, 0);
            match sched.process_services().whereis_name(&idx) {
                Some(RegName::Pid(p)) => p,
                other => panic!(
                    "after second install code_server must still be registered; got {other:?}"
                ),
            }
        };

        assert_eq!(
            first_pid, second_pid,
            "no-collide: second install must not replace the existing code_server registration"
        );
    }

    /// K-C C-4b proof: `install_native_global_host` registers `global_name_server`
    /// as a live supervised pid on the bare-VM path.
    #[test]
    fn kc_c4b_global_host_registers_global_name_server_on_bare_vm() {
        let rt = boot_install_runtime();
        let _guard = rt.enter();
        let mut sched = bare_scheduler();

        install_native_global_host(&mut sched);

        assert_registered_live(&sched, "global_name_server");
    }

    /// K-C C-4b no-collide: a second install is a silent no-op.
    #[test]
    fn kc_c4b_global_host_no_collide_skips_when_already_registered() {
        let rt = boot_install_runtime();
        let _guard = rt.enter();
        let mut sched = bare_scheduler();

        install_native_global_host(&mut sched);
        let first_pid = {
            use dreamvm_process::RegName;
            use dreamvm_term::AtomIndex;
            use erly_symbols::Atom;
            let idx = AtomIndex::pack(Atom::from_utf8(b"global_name_server").unwrap(), 0, 0);
            match sched.process_services().whereis_name(&idx) {
                Some(RegName::Pid(p)) => p,
                other => panic!("first install must register global_name_server; got {other:?}"),
            }
        };

        install_native_global_host(&mut sched);

        let second_pid = {
            use dreamvm_process::RegName;
            use dreamvm_term::AtomIndex;
            use erly_symbols::Atom;
            let idx = AtomIndex::pack(Atom::from_utf8(b"global_name_server").unwrap(), 0, 0);
            match sched.process_services().whereis_name(&idx) {
                Some(RegName::Pid(p)) => p,
                other => panic!("second install must not remove global_name_server; got {other:?}"),
            }
        };

        assert_eq!(
            first_pid, second_pid,
            "no-collide: second install must not replace the existing global_name_server registration"
        );
    }

    /// K-C C-4c proof: `install_native_net_kernel_host` registers `net_kernel` as
    /// a live supervised pid on the bare-VM path (no `dreamvm_net_kernel` shim).
    #[test]
    fn kc_c4c_net_kernel_host_registers_net_kernel_on_bare_vm() {
        let rt = boot_install_runtime();
        let _guard = rt.enter();
        let mut sched = bare_scheduler();

        // On the bare-VM path no shim is installed, so net_kernel is unregistered
        // and the Rust host should install successfully.
        install_native_net_kernel_host(&mut sched, "dream@localhost", false);

        assert_registered_live(&sched, "net_kernel");
    }

    /// K-C C-4c no-collide: if `net_kernel` is already registered (simulating the
    /// `dreamvm_net_kernel` BEAM shim having run), the install is a silent no-op.
    #[test]
    fn kc_c4c_net_kernel_host_no_collide_skips_when_already_registered() {
        let rt = boot_install_runtime();
        let _guard = rt.enter();
        let mut sched = bare_scheduler();

        // First call: installs the Rust host.
        install_native_net_kernel_host(&mut sched, "dream@localhost", false);
        let first_pid = {
            use dreamvm_process::RegName;
            use dreamvm_term::AtomIndex;
            use erly_symbols::Atom;
            let idx = AtomIndex::pack(Atom::from_utf8(b"net_kernel").unwrap(), 0, 0);
            match sched.process_services().whereis_name(&idx) {
                Some(RegName::Pid(p)) => p,
                other => panic!("first install must register net_kernel; got {other:?}"),
            }
        };

        // Second call: no-op because net_kernel is already registered.
        install_native_net_kernel_host(&mut sched, "dream@localhost", false);

        let second_pid = {
            use dreamvm_process::RegName;
            use dreamvm_term::AtomIndex;
            use erly_symbols::Atom;
            let idx = AtomIndex::pack(Atom::from_utf8(b"net_kernel").unwrap(), 0, 0);
            match sched.process_services().whereis_name(&idx) {
                Some(RegName::Pid(p)) => p,
                other => panic!("second install must not remove net_kernel; got {other:?}"),
            }
        };

        assert_eq!(
            first_pid, second_pid,
            "no-collide: second install must not replace the existing net_kernel registration"
        );
    }
}
