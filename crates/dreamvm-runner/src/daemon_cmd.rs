//! `dreamvm daemon`: the long-lived `CoreVm` node-runner.

use std::ffi::{OsStr, OsString};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "cli")]
use clap::Args;
#[cfg(feature = "distribution")]
use dreamvm_cluster::{EpmdLease, EpmdStrategy};
#[cfg(feature = "cli")]
use dreamvm_core_code::EmbeddedArchive;
use dreamvm_core_code::RuntimeBundle;
#[cfg(feature = "distribution")]
use dreamvm_host_runtime::config::EpmdMode;
use dreamvm_host_runtime::config::{
    CookieMode, CookieSource, EnvTuple, NodeNameMode, ResolvedDreamConfig, VmConfig,
    collect_env_tuples_from_app, collect_env_tuples_from_sys_config, is_sensitive_field,
    launcher_operand_count, validate_mode_flag,
};
use erly_release::config::SysConfig;

use crate::health_probe::{ReadyFlag, serve as serve_health_probe};
use crate::{EXIT_EXCEPTION, EXIT_LOAD_ERROR, EXIT_SUCCESS, EXIT_USAGE};
use config::{
    apply_release_layout_defaults, apply_resolved_release_environment, build_beam_environment,
    effective_beam_environment_value, erl_flags_to_vm_args, expose_self_tool_commands,
    publish_release_runtime_config, resolve_config, resolve_release_layout, select_release_files,
    validate_beam_environment_assignments,
};
use cookie::print_banner;
#[cfg(unix)]
use cookie::start_custom_epmd;
#[cfg(feature = "distribution")]
use cookie::{acquire_epmd, resolve_configured_cookie};
pub(crate) use core_daemon::path_candidates;
use core_daemon::{
    OtpSource, resolve_otp_source, resolved_async_threads, validate_preboot_vm_flags,
};
#[cfg(feature = "cli")]
use core_daemon::{discover_otp_root_auto, resolve_otp_source_opt};
#[cfg(feature = "cli")]
pub(crate) use core_daemon::{
    elixir_source, halt_code_for_exit, is_kernel_ebin, resolve_run_vm_settings, run_boot_args,
    run_code_path,
};
use dreamvm_host_runtime::config::vm_flag_support as compat_flag_support;
pub(crate) use erlexec::elixir_cli_flag_arity;
use erlexec::{
    LaunchStream, check_compat_flag_support, dispatch_erlexec_man, erl_shim_halts_before_shell,
    erl_shim_wants_shell, extract_erlexec_frontend_flags,
};
#[cfg(feature = "cli")]
use init_args::invoked_program_name;
use init_args::{
    DEFAULT_BOOT_OPERAND, boot_option_operand, effective_boot_operand, explicit_path,
    host_part_for_bare_name, init_path, initial_loader_path, read_boot_file, resolve_named_boot,
    vm_program_name,
};
use signals::{
    BootSigterm, UnreceivedSigterm, daemon_crash_reason, set_boot_sigterm,
    set_otp_boot_dispositions, trap_daemon_operator_signals, trap_interrupt,
};
pub(crate) use signals::{
    route_os_signal, sd_notify_ready, sd_notify_stopping, write_crashdump_now,
    write_fatal_crashdump_now, write_halt_crashdump,
};
use sys_config::{collect_daemon_env_tuples, load_daemon_sys_configs};

const BLOCKING_POOL_SIZE: usize = 512;

static SHELL_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static QUIET_LAUNCHER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn mark_quiet_launcher() {
    QUIET_LAUNCHER.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn notes_quiet() -> bool {
    SHELL_MODE.load(std::sync::atomic::Ordering::Relaxed)
        || QUIET_LAUNCHER.load(std::sync::atomic::Ordering::Relaxed)
}

macro_rules! daemon_note {
    ($($arg:tt)*) => {
        if notes_quiet() {
            tracing::info!($($arg)*);
        } else {
            println!($($arg)*);
        }
    };
}

macro_rules! daemon_enote {
    ($($arg:tt)*) => {
        if notes_quiet() {
            tracing::info!($($arg)*);
        } else {
            eprintln!($($arg)*);
        }
    };
}

mod boot_cache;
mod break_handler;
pub(crate) mod config;
mod cookie;
mod core_daemon;
#[cfg(feature = "distribution")]
mod dist_bringup;
#[cfg(feature = "distribution")]
pub(crate) use dist_bringup::DistBringup;
mod erlexec;
mod eval_cache;
mod guest_args;
mod init_args;
mod logger_env;
mod signals;
pub(crate) use signals::register_live_crashdump_vm;
mod sys_config;

/// Initial environment policy for a CLI-started VM.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum BeamEnvMode {
    /// Snapshot the command's host environment when the VM starts.
    #[default]
    Inherit,
    /// Do not inherit host variables. DREAM adds a private PATH and HOME fallback.
    Empty,
}

/// Internal launch scratchpad mutated during boot, separated from the operator-facing
/// [`DaemonArgs`].
#[derive(Default)]
pub(crate) struct DaemonLaunchState {
    /// Every flag source of the launch, read and not yet applied.
    pub(crate) stream: Option<LaunchStream>,
    pub(crate) release_layout: Option<crate::release_layout::ReleaseLayout>,
    pub(crate) epmd_start_command: Option<String>,
    /// What each `-configfd` descriptor held, for the guest to read again.
    pub(crate) config_descriptors: std::collections::BTreeMap<i32, Arc<[u8]>>,
    /// Whether OTP's own sources give a log level other than the resolved one.
    pub(crate) otp_level_differs: bool,
    shutdown_timeout_ms: Option<u64>,
    /// The launch's application environment.
    pub(crate) env: Vec<EnvTuple>,
    pub(crate) erlexec_prepared: bool,
    pub(crate) elixir_cli_startup: bool,
}

/// `dreamvm daemon`: the shared options, then Erlang runtime flags only after
/// `--`, so a misspelled option is a usage error instead of an Erlang flag.
#[cfg(feature = "cli")]
#[derive(Args)]
pub struct DaemonCommand {
    #[command(flatten)]
    args: DaemonArgs,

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
    #[arg(last = true, value_name = "ERL_FLAGS")]
    erl_flags: Vec<OsString>,
}

#[cfg(feature = "cli")]
impl DaemonCommand {
    /// The parsed options with the Erlang flags after `--`.
    #[must_use]
    pub fn into_args(self) -> DaemonArgs {
        DaemonArgs {
            erl_flags: self.erl_flags,
            ..self.args
        }
    }
}

/// `dreamvm erl`: the shared options, then `erl` emulator flags and arguments,
/// which need no `--` as with `erl` itself.
#[cfg(feature = "cli")]
#[derive(Args)]
pub struct ErlCommand {
    #[command(flatten)]
    args: DaemonArgs,

    /// `erl` emulator flags and arguments.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "ERL_FLAGS"
    )]
    erl_flags: Vec<OsString>,
}

#[cfg(feature = "cli")]
impl ErlCommand {
    /// The parsed options with the trailing `erl` flags.
    #[must_use]
    pub fn into_args(self) -> DaemonArgs {
        DaemonArgs {
            erl_flags: self.erl_flags,
            ..self.args
        }
    }
}

/// Options shared by `dreamvm daemon` and `dreamvm erl`.
///
/// Its `Debug` output redacts cookies and other secrets in flags and variables.
#[derive(Default)]
#[cfg_attr(feature = "cli", derive(Args))]
pub struct DaemonArgs {
    /// Path to a project `dreamvm.toml` manifest (Rung 7 base file; replaces
    /// automatic discovery of `dreamvm.toml` in the current directory).
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "manifest",
            visible_alias = "manifest-path",
            value_name = "FILE"
        )
    )]
    pub manifest: Option<PathBuf>,

    /// Path to an operator runtime configuration overlay (Rung 3; overrides
    /// `DREAMVM_CONFIG` and layers over any discovered or `--manifest` file).
    #[cfg_attr(feature = "cli", arg(long = "config", value_name = "FILE"))]
    pub config: Option<PathBuf>,

    /// Active profile in `dreamvm.toml` (`[profiles.<NAME>]`; overrides `DREAMVM_PROFILE`).
    #[cfg_attr(feature = "cli", arg(long = "profile", value_name = "NAME"))]
    pub profile: Option<String>,

    /// Long node name (`name@host`, like `erl -name`). This overrides
    /// `DREAMVM_NODE`, `dreamvm.toml`, and `-name` or `-sname` in the trailing
    /// Erlang flags.
    #[cfg_attr(
        feature = "cli",
        arg(long = "name", value_name = "NODE", conflicts_with = "sname")
    )]
    pub name: Option<String>,

    /// Short node name (`name` or `name@host` with an undotted host, like
    /// `erl -sname`). Overrides the same sources as `--name`.
    #[cfg_attr(feature = "cli", arg(long = "sname", value_name = "NODE"))]
    pub sname: Option<String>,

    /// Distribution cookie. This overrides `-setcookie` in the trailing Erlang
    /// flags, `DREAMVM_COOKIE`, `ERL_COOKIE`, `dreamvm.toml`, and the release's
    /// own cookie.
    #[cfg_attr(feature = "cli", arg(long = "cookie", value_name = "COOKIE"))]
    pub cookie: Option<String>,

    /// Override the primary log level (`emergency`..`debug`, or `none`/`all`).
    #[cfg_attr(feature = "cli", arg(long = "log-level", value_name = "LEVEL"))]
    pub log_level: Option<String>,

    /// Initial environment visible to BEAM code and programs it starts.
    /// Both modes expose this executable's DREAM language-tool commands.
    /// DREAM supplies a private writable HOME when neither mode provides one.
    #[cfg_attr(
        feature = "cli",
        arg(long = "beam-env", value_enum, default_value_t = BeamEnvMode::Inherit)
    )]
    pub beam_env: BeamEnvMode,

    /// Set one variable in the VM environment after applying --beam-env.
    /// Repeat for additional variables. The first '=' separates name and value.
    /// An explicit PATH follows DREAM's private language-tool directory.
    #[cfg_attr(feature = "cli", arg(long = "beam-env-set", value_name = "NAME=VALUE"))]
    pub beam_env_set: Vec<OsString>,

    /// OTP release root directory.
    #[cfg_attr(feature = "cli", arg(long = "release-root", value_name = "DIR"))]
    pub release_root: Option<PathBuf>,

    /// Select an OTP root. A directory uses that on-disk installation. `auto`
    /// discovers the installation through `erl` on PATH. If omitted, DREAM
    /// uses `DREAMVM_OTP_ROOT`, then the OTP runtime embedded in this executable.
    #[cfg_attr(feature = "cli", arg(long = "otp-root", value_name = "DIR|auto"))]
    pub otp_root: Option<PathBuf>,

    /// Path to an OTP `vm.args` file (`-args_file` equivalent).
    #[cfg_attr(feature = "cli", arg(long = "vm-args", value_name = "FILE"))]
    pub vm_args: Option<PathBuf>,

    /// Path to an OTP `sys.config` file (`-config` equivalent).
    #[cfg_attr(feature = "cli", arg(long = "sys-config", value_name = "FILE"))]
    pub sys_config: Vec<PathBuf>,

    /// Path to a `.app` / `.app.src` resource whose `{env, ...}` defaults seed
    /// the env table first (below `sys.config`). Repeatable.
    #[cfg_attr(feature = "cli", arg(long = "boot-app", value_name = "FILE"))]
    pub boot_app: Vec<PathBuf>,

    /// Path to an OTP `.boot` release script (`-boot` equivalent).
    #[cfg_attr(feature = "cli", arg(long = "boot", value_name = "FILE"))]
    pub boot: Option<PathBuf>,

    /// Bind a variable used by an OTP boot script (`-boot_var VAR VALUE`).
    #[cfg_attr(
        feature = "cli",
        arg(long = "boot-var", value_names = ["VAR", "VALUE"], num_args = 2, action = clap::ArgAction::Append)
    )]
    pub boot_var: Vec<OsString>,

    /// OTP application to start after the boot script.
    #[cfg_attr(feature = "cli", arg(long = "start", value_name = "APP"))]
    pub start: Vec<String>,

    /// Distribution listen port. `0` (the default) binds an ephemeral port.
    #[cfg_attr(feature = "cli", arg(long = "listen-port", value_name = "PORT"))]
    pub listen_port: Option<u16>,

    /// EPMD daemon address (numeric `ip:port`; no hostname resolution).
    #[cfg_attr(feature = "cli", arg(long = "epmd-address", value_name = "ADDR"))]
    pub epmd_address: Option<String>,

    /// EPMD sourcing policy: `auto` (default), `embedded`, `external`,
    /// `private`, or `none`.
    #[cfg_attr(feature = "cli", arg(long = "epmd-mode", value_name = "MODE"))]
    pub epmd_mode: Option<String>,

    /// Maximum milliseconds `init` waits for the shutdown drain before it
    /// forces the remaining processes to terminate (OTP's `-shutdown_time`).
    /// A positive value is passed to `init` and replaces any `-shutdown_time`
    /// in the launch arguments. `0` waits for the drain indefinitely, unlike a
    /// native `-shutdown_time 0`, which starts an immediate timer. When
    /// omitted, the guest flag takes precedence over an explicit
    /// `[vm] shutdown_timeout`. The drain is unbounded if none is set.
    #[cfg_attr(feature = "cli", arg(long = "shutdown-time", value_name = "MS"))]
    pub shutdown_time: Option<u64>,

    /// HTTP health probe bind address (`ip:port`).
    #[cfg_attr(feature = "cli", arg(long = "healthz-addr", value_name = "ADDR"))]
    pub healthz_addr: Option<String>,

    /// Resolve config, init logging, print the banner, parse env-config files,
    /// and exit 0 without binding a socket.
    #[cfg_attr(feature = "cli", arg(long = "check"))]
    pub check: bool,

    /// Boot DREAM as an interactive Erlang shell (`erl`-style REPL).
    #[cfg_attr(feature = "cli", arg(long = "shell"))]
    pub shell: bool,

    /// Crashdump format: `text`, `cbor`, or `both` (the default).
    #[cfg_attr(feature = "cli", arg(long = "crashdump-format", value_name = "FORMAT"))]
    pub crashdump_format: Option<String>,

    /// Scheduler preemption slice reduction budget (`>= 1` or `"cooperative"`).
    #[cfg_attr(
        feature = "cli",
        arg(long = "slice-reductions", value_name = "N|cooperative")
    )]
    pub slice_reductions: Option<String>,

    /// Erlang runtime flags: the arguments after `--` for `dreamvm daemon`, or
    /// every argument after the options for `dreamvm erl`.
    #[cfg_attr(feature = "cli", arg(skip))]
    pub erl_flags: Vec<OsString>,

    /// The parsed flags of the whole launch, once it is prepared.
    #[cfg_attr(feature = "cli", arg(skip))]
    pub(crate) launch_flags: Option<LaunchFlags>,

    /// The release's own `sys.config`, which every other source overrides.
    #[cfg_attr(feature = "cli", arg(skip))]
    pub(crate) release_sys_config: Option<PathBuf>,
}

#[cfg(feature = "cli")]
impl std::fmt::Debug for DaemonCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonCommand")
            .field("args", &self.args)
            .field("erl_flags", &redacted_tokens(&self.erl_flags))
            .finish()
    }
}

#[cfg(feature = "cli")]
impl std::fmt::Debug for ErlCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErlCommand")
            .field("args", &self.args)
            .field("erl_flags", &redacted_tokens(&self.erl_flags))
            .finish()
    }
}

impl std::fmt::Debug for DaemonArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            manifest,
            config,
            profile,
            name,
            sname,
            cookie,
            log_level,
            beam_env,
            beam_env_set,
            release_root,
            otp_root,
            vm_args,
            sys_config,
            boot_app,
            boot,
            boot_var,
            start,
            listen_port,
            epmd_address,
            epmd_mode,
            shutdown_time,
            healthz_addr,
            check,
            shell,
            crashdump_format,
            slice_reductions,
            erl_flags,
            launch_flags,
            release_sys_config,
        } = self;
        f.debug_struct("DaemonArgs")
            .field("manifest", manifest)
            .field("config", config)
            .field("profile", profile)
            .field("name", name)
            .field("sname", sname)
            .field("cookie", &cookie.as_ref().map(|_| REDACTED))
            .field("log_level", log_level)
            .field("beam_env", beam_env)
            .field("beam_env_set", &redacted_assignments(beam_env_set))
            .field("release_root", release_root)
            .field("otp_root", otp_root)
            .field("vm_args", vm_args)
            .field("sys_config", sys_config)
            .field("boot_app", boot_app)
            .field("boot", boot)
            .field("boot_var", boot_var)
            .field("start", start)
            .field("listen_port", listen_port)
            .field("epmd_address", epmd_address)
            .field("epmd_mode", epmd_mode)
            .field("shutdown_time", shutdown_time)
            .field("healthz_addr", healthz_addr)
            .field("check", check)
            .field("shell", shell)
            .field("crashdump_format", crashdump_format)
            .field("slice_reductions", slice_reductions)
            .field("erl_flags", &redacted_tokens(erl_flags))
            .field("launch_flags", launch_flags)
            .field("release_sys_config", release_sys_config)
            .finish()
    }
}

const REDACTED: &str = "<redacted>";

/// `NAME=VALUE` as one native string.
fn assignment(name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> OsString {
    let mut assignment = name.as_ref().to_owned();
    assignment.push("=");
    assignment.push(value);
    assignment
}

/// The name and value of a `NAME=VALUE` assignment, split at the first `=`.
fn split_assignment(assignment: &OsStr) -> Option<(&OsStr, &OsStr)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = assignment.as_bytes();
        let at = bytes.iter().position(|byte| *byte == b'=')?;
        Some((
            OsStr::from_bytes(&bytes[..at]),
            OsStr::from_bytes(&bytes[at + 1..]),
        ))
    }
    #[cfg(not(unix))]
    {
        let (name, value) = assignment.to_str()?.split_once('=')?;
        Some((name.as_ref(), value.as_ref()))
    }
}

/// The value `assignments` gives `name`: the last one wins.
fn assigned_value<'a>(assignments: &'a [OsString], name: &str) -> Option<&'a OsStr> {
    assignments
        .iter()
        .rev()
        .filter_map(|assignment| split_assignment(assignment))
        .find_map(|(key, value)| (key == name).then_some(value))
}

/// `NAME=VALUE` assignments with the values of sensitive names hidden.
fn redacted_assignments(assignments: &[OsString]) -> Vec<String> {
    assignments
        .iter()
        .map(|assignment| match split_assignment(assignment) {
            Some((name, value)) => {
                let name = name.to_string_lossy();
                format!("{name}={}", shown_value(&name, value))
            }
            None => REDACTED.to_owned(),
        })
        .collect()
}

/// The value of the variable `name`, hidden when the name is sensitive.
fn shown_value<'a>(name: &str, value: &'a OsStr) -> std::borrow::Cow<'a, str> {
    if is_sensitive_field(name) {
        REDACTED.into()
    } else {
        value.to_string_lossy()
    }
}

/// `erl` flag tokens for `Debug` output.
///
/// Which flag a token belongs to decides whether it is shown, never its own
/// spelling: a cookie may start with `-`. Shown are the flags `erl` defines, the
/// operands of `+` flags and of `-` flags that hold a name or a path, and `-env`
/// values under a name that is not sensitive. Everything else may be a secret.
fn redacted_tokens(tokens: &[impl AsRef<OsStr>]) -> Vec<String> {
    let mut shown = Vec::with_capacity(tokens.len());
    let mut plain = false;
    while let Some(token) = tokens.get(shown.len()) {
        let index = shown.len();
        let token = token.as_ref().to_string_lossy();
        if matches!(&*token, "-extra" | "-S" | "++S") {
            shown.push(token.into_owned());
            shown.resize(tokens.len(), REDACTED.to_owned());
            break;
        }
        let end = index + 1 + launcher_operand_count(tokens, index);
        let operands = tokens[index + 1..end].iter().map(AsRef::as_ref);
        if token == "--" {
            plain = false;
            shown.push(token.into_owned());
        } else if !token.starts_with(['-', '+']) {
            let word = if plain { &*token } else { REDACTED };
            shown.push(word.to_owned());
        } else if compat_flag_support(&token).is_none() && token != "-args_file" {
            // An application's flag, or a secret that looks like one.
            plain &= token.starts_with('+');
            shown.push(REDACTED.to_owned());
            shown.extend(operands.map(|_| REDACTED.to_owned()));
        } else if token == "-env" {
            plain = false;
            let operands: Vec<&OsStr> = operands.collect();
            shown.push(token.into_owned());
            if let [name, value] = operands[..] {
                let name = name.to_string_lossy();
                shown.push(name.clone().into_owned());
                shown.push(shown_value(&name, value).into_owned());
            } else {
                shown.extend(operands.iter().map(|_| REDACTED.to_owned()));
            }
        } else {
            let emulator = token.starts_with('+');
            if !emulator {
                plain = erly_release::config::flag_operands_are_public(&token);
            }
            let show = emulator || plain;
            shown.push(token.into_owned());
            shown.extend(operands.map(|word| {
                let word = word.to_string_lossy();
                if show { &*word } else { REDACTED }.to_owned()
            }));
        }
    }
    shown
}

/// The flags of one launch, from `vm.args`, the flag variables and the command
/// line together. Its `Debug` output redacts secrets as [`DaemonArgs`] does.
#[derive(Clone)]
pub(crate) struct LaunchFlags {
    pub(super) flags: erly_release::config::VmArgs,
    /// Plain arguments that followed a source's end rather than a flag.
    pub(super) bare: Vec<OsString>,
    /// Arguments after `-extra`.
    pub(super) extra: Vec<OsString>,
    /// Arguments after a command-line `-S`, as written.
    pub(super) terminal_s: Option<Vec<OsString>>,
}

impl std::fmt::Debug for LaunchFlags {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tokens: Vec<&OsStr> = self
            .flags
            .flags
            .iter()
            .flat_map(|flag| {
                std::iter::once(OsStr::new(&flag.name))
                    .chain(flag.args.iter().map(OsString::as_os_str))
            })
            .collect();
        f.debug_struct("LaunchFlags")
            .field("flags", &redacted_tokens(&tokens))
            .field("bare", &self.bare.len())
            .field("extra", &self.extra.len())
            .field("terminal_s", &self.terminal_s.as_ref().map(Vec::len))
            .finish()
    }
}

impl From<LaunchStream> for LaunchFlags {
    fn from(stream: LaunchStream) -> Self {
        let (flags, bare) = erl_flags_to_vm_args(&stream.ordinary);
        Self {
            flags,
            bare,
            extra: stream.extra,
            terminal_s: stream.terminal_s,
        }
    }
}

impl LaunchFlags {
    fn is_empty(&self) -> bool {
        self.flags.flags.is_empty()
            && self.bare.is_empty()
            && self.extra.is_empty()
            && self.terminal_s.is_none()
    }
}

impl DaemonArgs {
    /// The launch's flags. Before the launch is prepared, those of `--vm-args`
    /// and the command line.
    fn launch_flags(&self) -> Result<std::borrow::Cow<'_, LaunchFlags>, DaemonError> {
        use std::borrow::Cow;

        if let Some(flags) = &self.launch_flags {
            return Ok(Cow::Borrowed(flags));
        }
        let stream = LaunchStream::read(self.vm_args.as_deref(), self.erl_flags.clone(), |_| None)?;
        Ok(Cow::Owned(stream.into()))
    }
}

/// Run a daemon with the supplied runtime bundle.
#[cfg(feature = "cli")]
pub(crate) fn run_with_bundle(args: DaemonArgs, bundle: RuntimeBundle) -> std::process::ExitCode {
    run_with_bundle_and_launch_state(args, DaemonLaunchState::default(), bundle)
}

/// Run a daemon with explicit launch state and the supplied runtime bundle.
pub(crate) fn run_with_bundle_and_launch_state(
    args: DaemonArgs,
    launch_state: DaemonLaunchState,
    bundle: RuntimeBundle,
) -> std::process::ExitCode {
    match run_inner(args, launch_state, bundle) {
        Ok(code) => std::process::ExitCode::from(code),
        Err(DaemonError { code, message }) => {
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
        "ERL_OTP29_FLAGS",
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
        let Some(arity) = elixir_cli_flag_arity(tok) else {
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
#[cfg(any(test, feature = "cli"))]
pub(crate) fn prepare_erl_tool_daemon_args(
    tool: &'static str,
    args: DaemonArgs,
) -> Result<(DaemonArgs, DaemonLaunchState), std::process::ExitCode> {
    let elixir_cli_startup = args.vm_args.is_none() && {
        let words: Vec<String> = args
            .erl_flags
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        elixir_cli_startup_eligible(tool, &words)
    };
    prepare_erl_launch(tool, args, elixir_cli_startup)
}

/// Read the launch of an `erl`-family tool, reporting a refusal as `erlexec` does.
fn prepare_erl_launch(
    tool: &'static str,
    args: DaemonArgs,
    elixir_cli_startup: bool,
) -> Result<(DaemonArgs, DaemonLaunchState), std::process::ExitCode> {
    let state = DaemonLaunchState {
        erlexec_prepared: true,
        elixir_cli_startup,
        ..DaemonLaunchState::default()
    };
    let prepared = prepare_launch(Some(tool), args, state).map_err(|error| {
        eprintln!("error: {}", error.message);
        std::process::ExitCode::from(error.code)
    })?;
    mark_quiet_launcher();
    Ok(prepared)
}

/// Read every flag source of a launch, the selected `vm.args` file first.
///
/// `tool` is the `erl`-family tool being started. It also reads the `ERL_*FLAGS`
/// variables, refuses flags DREAM does not support, and decides from the flags
/// whether a shell starts. `dreamvm daemon` does none of these.
fn prepare_launch(
    tool: Option<&str>,
    mut args: DaemonArgs,
    mut state: DaemonLaunchState,
) -> Result<(DaemonArgs, DaemonLaunchState), DaemonError> {
    state.release_layout = resolve_release_layout(&args);
    if let Some(layout) = &state.release_layout {
        select_release_files(&mut args, layout, tool.is_some());
    }
    let command_line = std::mem::take(&mut args.erl_flags);
    let mut stream = LaunchStream::read(args.vm_args.as_deref(), command_line, |name| {
        tool.and_then(|_| std::env::var_os(name))
    })?;
    let rewritten = stream.normalize_modes();
    stream.check_text()?;
    if let Some(tool) = tool {
        check_compat_flag_support(tool, &stream.ordinary)?;
        args.shell = (args.shell || erl_shim_wants_shell(&stream.ordinary))
            && !erl_shim_halts_before_shell(&stream.ordinary);
    } else if rewritten {
        args.shell = false;
    }
    state.stream = Some(stream);
    Ok((args, state))
}

/// Apply the options the launcher consumes itself, and keep the rest as the
/// launch's flags.
fn apply_launch_stream(
    args: &mut DaemonArgs,
    state: &mut DaemonLaunchState,
    mut stream: LaunchStream,
) -> Result<(), DaemonError> {
    let frontend = extract_erlexec_frontend_flags(&stream.ordinary)?;
    stream.ordinary = frontend.flags;
    args.launch_flags = Some(stream.into());
    args.beam_env_set.extend(frontend.environment);
    let custom_epmd = frontend.epmd_start_command;
    if custom_epmd.is_some() && args.epmd_mode.is_some() {
        return Err(DaemonError::usage(
            "erl -epmd cannot be combined with --epmd-mode; choose one EPMD startup policy",
        ));
    }
    if custom_epmd.is_some() {
        args.epmd_mode = Some("external".to_owned());
    } else if args.epmd_mode.is_none() {
        args.epmd_mode = frontend.epmd_mode.map(str::to_owned);
    }
    state.epmd_start_command = custom_epmd.filter(|_| frontend.epmd_mode != Some("external"));
    Ok(())
}

/// Bundle-aware OTP-compat entry point for a named tool (`erl`, `erlc`,
/// `escript`, etc.).
pub(crate) fn run_as_erl_tool_with_bundle(
    tool: &'static str,
    command_line: Vec<impl Into<OsString>>,
    bundle: RuntimeBundle,
    elixir_cli_startup: bool,
) -> std::process::ExitCode {
    let args = DaemonArgs {
        erl_flags: command_line.into_iter().map(Into::into).collect(),
        ..DaemonArgs::default()
    };
    match prepare_erl_launch(tool, args, elixir_cli_startup) {
        Ok((args, launch_state)) => run_with_bundle_and_launch_state(args, launch_state, bundle),
        Err(code) => code,
    }
}

/// OTP `ebin` directories, the embedded OTP archive, and the on-disk OTP root.
#[cfg(feature = "cli")]
type OtpInventory = (Vec<PathBuf>, Option<EmbeddedArchive>, Option<PathBuf>);

/// Discover OTP `ebin` directories (including `erts-*/ebin` when on disk) and optional
/// embedded OTP archive for [`dreamvm_host_runtime::VmIsolate`].
///
/// # Errors
///
/// Returns a load error naming the directory when the selected on-disk root
/// or its `lib` directory cannot be listed, rather than a partial inventory.
#[cfg(feature = "cli")]
pub(crate) fn discover_otp_ebins_for_core_vm(
    otp_root: Option<&Path>,
    config_otp_root: Option<&Path>,
    bundle: &RuntimeBundle,
) -> Result<OtpInventory, DaemonError> {
    let source = resolve_otp_source_opt(otp_root, config_otp_root, bundle)
        .ok()
        .or_else(|| discover_otp_root_auto().map(OtpSource::OnDisk));
    Ok(match source {
        Some(OtpSource::OnDisk(root)) => {
            let mut ebins =
                ebin_dirs_in(&root, |name| name.as_encoded_bytes().starts_with(b"erts-"))?;
            ebins.extend(ebin_dirs_in(&root.join("lib"), |_| true)?);
            (ebins, None, Some(root))
        }
        Some(OtpSource::Embedded(embedded)) => {
            let ebins = embedded.lib_ebin_dirs();
            (ebins, Some(embedded), None)
        }
        None => (Vec::new(), None, None),
    })
}

/// The sorted `<entry>/ebin` directories of the `dir` entries `select` names.
/// Entry names are native, so a library directory whose name is not UTF-8 is
/// listed like any other.
fn ebin_dirs_in(dir: &Path, select: impl Fn(&OsStr) -> bool) -> Result<Vec<PathBuf>, DaemonError> {
    let read_error = |error: std::io::Error| {
        DaemonError::load(format!("cannot list {}: {error}", dir.display()))
    };
    let mut ebins = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        if select(&entry.file_name()) {
            let ebin = entry.path().join("ebin");
            if ebin.is_dir() {
                ebins.push(ebin);
            }
        }
    }
    ebins.sort();
    Ok(ebins)
}

/// A daemon-startup failure: an exit code + a human-readable diagnostic.
#[derive(Debug)]
pub(crate) struct DaemonError {
    code: u8,
    message: String,
}

impl std::fmt::Display for DaemonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DaemonError {}

impl DaemonError {
    #[cfg(any(feature = "cli", test))]
    pub(crate) const fn exit_code(&self) -> u8 {
        self.code
    }
    fn exception(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_EXCEPTION,
            message: message.into(),
        }
    }
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_USAGE,
            message: message.into(),
        }
    }
    /// An emulator `+` flag the VM refuses. `erl` reports these through
    /// `erts_usage` (`erl_init.c`), which exits with status 1.
    fn emulator_flag(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_EXCEPTION,
            message: message.into(),
        }
    }
    fn load(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_LOAD_ERROR,
            message: message.into(),
        }
    }
}

fn run_inner(
    args: DaemonArgs,
    launch_state: DaemonLaunchState,
    bundle: RuntimeBundle,
) -> Result<u8, DaemonError> {
    let (mut args, mut launch_state) = match launch_state.stream {
        Some(_) => (args, launch_state),
        None => prepare_launch(None, args, launch_state)?,
    };
    let stream = launch_state.stream.take().unwrap_or_default();
    if let Some(code) = dispatch_erlexec_man(&stream.ordinary) {
        return Ok(code);
    }
    if stream.terminal_s_missing_module() {
        eprint!(
            "Error! The -S option must be followed by at least a module to start, such as \
             `-S Module` or `-S Module Function` to start with a function.\r\n\r\n"
        );
        return Ok(0);
    }
    apply_launch_stream(&mut args, &mut launch_state, stream)?;

    SHELL_MODE.store(args.shell, std::sync::atomic::Ordering::Relaxed);

    let release_layout = launch_state.release_layout.take();
    if let Some(layout) = release_layout.as_ref() {
        apply_release_layout_defaults(&mut args, layout);
        validate_beam_environment_assignments(&args.beam_env_set)?;
    }

    let sys_configs = load_daemon_sys_configs(&args, &bundle)?;
    launch_state.config_descriptors = sys_configs.descriptors;
    launch_state.env = collect_daemon_env_tuples(&args, &sys_configs.configs)?;

    let config::ResolvedLaunch {
        config,
        otp_level_differs,
        shutdown_timeout_ms,
        ..
    } = resolve_config(
        &args,
        release_layout.as_ref(),
        launch_state.erlexec_prepared,
        &launch_state.env,
    )?;
    launch_state.otp_level_differs = otp_level_differs;
    launch_state.shutdown_timeout_ms = shutdown_timeout_ms;
    if let Some(layout) = release_layout.as_ref() {
        apply_resolved_release_environment(&mut args, layout, &config);
    }
    validate_beam_environment_assignments(&args.beam_env_set)?;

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

    let memory_accounting = dreamvm_alloc::VmAccounting::new();
    #[cfg(feature = "global-allocator")]
    {
        let observation = crate::GLOBAL.observe_global().map_err(|_| {
            DaemonError::exception("cannot observe the installed allocation provider")
        })?;
        memory_accounting.certify_complete_contexts(observation);
    }
    let _boot_accounting = memory_accounting
        .context(dreamvm_alloc::AllocationCategory::Other)
        .enter();
    validate_preboot_vm_flags(&args, &config)?;

    {
        let format = if config.logging.format.eq_ignore_ascii_case("json") {
            dreamvm_host_runtime::logging::Format::Json
        } else {
            dreamvm_host_runtime::logging::Format::Text
        };
        // A quiet launch replaces the configured level with `warn`, so routed
        // notes stay out of the terminal; `DREAMVM_LOG` and `RUST_LOG` still
        // override this fallback.
        let default_directive = if notes_quiet() {
            "warn"
        } else {
            &config.logging.level
        };
        dreamvm_host_runtime::logging::init_with_target(
            format,
            default_directive,
            crate::logging_file_target(&config.logging),
        );
    }

    print_banner(&config);

    if let Some(layout) = &release_layout {
        daemon_note!(
            "dreamvm daemon: release layout: root={} vsn={}",
            layout.release_root.display(),
            layout.release_vsn
        );
        if args.vm_args.as_ref() == Some(&layout.vm_args) {
            daemon_note!(
                "dreamvm daemon: vm.args (release default): {}",
                layout.vm_args.display()
            );
        }
        if args.release_sys_config.as_ref() == Some(&layout.sys_config) {
            daemon_note!(
                "dreamvm daemon: sys.config (release default): {}",
                layout.sys_config.display()
            );
        }
    }

    if args.check {
        println!("dreamvm daemon: config OK (--check), not starting");
        return Ok(EXIT_SUCCESS);
    }

    // Only a VM that starts replaces the process's panic hook: a check leaves
    // the caller's own in place.
    install_fatal_panic_hook(&config.crashdump);

    let _runtime_sys_config = match (&release_layout, sys_configs.release_runtime_config) {
        (Some(layout), Some(contents)) => Some(publish_release_runtime_config(
            &mut args, layout, &contents,
        )?),
        _ => None,
    };

    let is_daemon = !launch_state.erlexec_prepared;
    let async_threads = resolved_async_threads(&args, config.scheduler.async_threads, is_daemon)?;
    let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
    rt_builder.enable_all();
    rt_builder.worker_threads(async_threads);
    tracing::info!(worker_threads = async_threads, "VM async worker count set");
    rt_builder.max_blocking_threads(BLOCKING_POOL_SIZE);

    let runtime = rt_builder
        .build()
        .map_err(|e| DaemonError::load(format!("failed to build tokio runtime: {e}")))?;

    core_daemon::run_node_on_core_vm(
        runtime,
        args,
        launch_state,
        config,
        release_layout,
        bundle,
        crate::core_engine::default_engine_mode(),
    )
}

fn install_fatal_panic_hook(crashdump: &dreamvm_host_runtime::config::CrashdumpConfig) {
    let panic_dump_enabled = crashdump.enabled;
    let panic_dump_path = crashdump.path.clone();
    let panic_dump_seconds = crashdump.dump_seconds;
    let panic_dump_format = crashdump.format;
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
            .unwrap_or("<non-string panic payload>");
        let Some(reason) = daemon_crash_reason(payload) else {
            return;
        };
        let location = info.location().map(|l| format!("{l}")).unwrap_or_default();
        eprintln!("dreamvm daemon: PANIC at {location}: {reason}");

        if panic_dump_enabled {
            write_crashdump_now(
                &reason,
                panic_dump_path.as_deref(),
                panic_dump_seconds,
                panic_dump_format,
            );
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "cli")]
    #[test]
    fn daemon_epmd_mode_help_lists_every_policy() {
        use clap::{CommandFactory, Parser};

        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            daemon: DaemonCommand,
        }

        let help = Cli::command().render_long_help().to_string();
        let policy_help = help
            .split("--epmd-mode")
            .nth(1)
            .unwrap()
            .split("\n      --")
            .next()
            .unwrap();
        for mode in ["auto", "embedded", "external", "private", "none"] {
            assert!(policy_help.contains(mode), "{policy_help}");
        }
    }

    /// A configuration check starts nothing, so it leaves the caller's panic
    /// hook alone; a hook it replaced would keep capturing for a daemon that
    /// never ran. The hook is process-wide, so the test puts back the hook it
    /// found, and should still run alone for the panics it provokes.
    #[test]
    fn a_config_check_leaves_the_callers_panic_hook_installed() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static CALLERS_HOOK_RAN: AtomicBool = AtomicBool::new(false);
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| CALLERS_HOOK_RAN.store(true, Ordering::SeqCst)));
        // `set_hook` panics on a panicking thread, so the body runs under
        // `catch_unwind` and the hook goes back even when an assertion fails.
        let outcome = std::panic::catch_unwind(|| {
            let checked = DaemonArgs {
                check: true,
                ..DaemonArgs::default()
            };
            let exit = run_with_bundle_and_launch_state(
                checked,
                DaemonLaunchState::default(),
                RuntimeBundle::minimal(dreamvm_core_code::ApplicationBundle::empty()),
            );
            assert_eq!(
                format!("{exit:?}"),
                format!("{:?}", std::process::ExitCode::SUCCESS)
            );

            let _ = std::panic::catch_unwind(|| panic!("probe"));
            assert!(CALLERS_HOOK_RAN.load(Ordering::SeqCst));
        });
        drop(std::panic::take_hook());
        std::panic::set_hook(previous);
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn debug_output_hides_secrets_in_options_flags_and_variables() {
        let words = |text: &str| text.split(' ').map(OsString::from).collect::<Vec<_>>();
        let erl_flags = words(
            "-setcookie hunter2 -setcookie peer@h hunter2 -env DB_PASSWORD hunter2 \
             -env API_TOKEN -hunter2 -env MODE -visible-value -noshell \
             -eval erlang:set_cookie(hunter2) -kernel k hunter2 -app secret hunter2 \
             -setcookie -hunter2 hunter2 -pa visible-path +S -1 -- hunter2 -extra hunter2 -pa hunter2",
        );
        let mut args = DaemonArgs {
            cookie: Some("hunter2".to_owned()),
            beam_env_set: words("API_TOKEN=hunter2 MODE=visible-mode hunter2"),
            erl_flags: erl_flags.clone(),
            ..DaemonArgs::default()
        };
        args.launch_flags = Some(args.launch_flags().unwrap().into_owned());
        let shown = format!("{args:?}\n{args:#?}");
        #[cfg(feature = "cli")]
        let shown = {
            let erl = ErlCommand {
                args: DaemonArgs::default(),
                erl_flags: erl_flags.clone(),
            };
            let daemon = DaemonCommand { args, erl_flags };
            format!("{shown}\n{erl:?}\n{daemon:?}")
        };
        assert!(!shown.contains("hunter2"), "{shown}");
        for visible in [
            "visible-mode",
            "visible-path",
            "-visible-value",
            "-setcookie",
            "DB_PASSWORD",
            "\"-1\"",
        ] {
            assert!(shown.contains(visible), "{visible}: {shown}");
        }
    }

    /// A selected root whose `lib` is reachable but which cannot itself be
    /// listed is a load error naming the root, not a partial inventory.
    #[cfg(all(unix, feature = "cli"))]
    #[test]
    fn unlistable_otp_root_is_an_inventory_error() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("otp");
        for app in ["kernel-10.0", "stdlib-7.0"] {
            std::fs::create_dir_all(root.join("lib").join(app).join("ebin")).unwrap();
        }
        let root_text = root.to_str().unwrap().to_owned();
        let bundle = RuntimeBundle::minimal(dreamvm_core_code::ApplicationBundle::default());

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o311)).unwrap();
        let result = discover_otp_ebins_for_core_vm(Some(&root), None, &bundle);
        let listable = std::fs::read_dir(&root).is_ok();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A privileged user can still list the root; only judge the unprivileged case.
        if listable {
            return;
        }
        let Err(error) = result else {
            panic!("an unlistable root must not yield an inventory");
        };
        assert_eq!(error.exit_code(), EXIT_LOAD_ERROR);
        assert!(error.to_string().contains(&root_text), "{error}");
    }

    const REFUSED_PREPARATION_CHILD_ENV: &str = "DREAMVM_RUNNER_TEST_REFUSED_PREPARATION";

    /// A launch whose `-args_file` cannot be read is refused without marking
    /// the process quiet. It runs in a fresh process: quiet mode is global.
    #[test]
    fn refused_launcher_preparation_leaves_quiet_mode_clear() {
        if let Some(missing) = std::env::var_os(REFUSED_PREPARATION_CHILD_ENV) {
            let args = DaemonArgs {
                erl_flags: vec!["-args_file".into(), missing],
                ..DaemonArgs::default()
            };
            assert!(prepare_erl_tool_daemon_args("erl", args).is_err());
            assert!(
                !notes_quiet(),
                "a refused launch must not mark the process quiet"
            );
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "daemon_cmd::tests::refused_launcher_preparation_leaves_quiet_mode_clear",
                "--nocapture",
            ])
            .env(
                REFUSED_PREPARATION_CHILD_ENV,
                dir.path().join("missing.args"),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "the child must run the refused-preparation case"
        );
    }

    const CRASHDUMP_HOOK_CHILD_CASE_ENV: &str = "DREAMVM_RUNNER_TEST_CRASHDUMP_HOOK_CASE";
    const CRASHDUMP_HOOK_CHILD_TOML_ENV: &str = "DREAMVM_RUNNER_TEST_CRASHDUMP_HOOK_TOML";

    fn run_crashdump_hook_probe_subprocess(
        case: &str,
        cfg_path: &std::path::Path,
        envs: &[(&str, &std::ffi::OsStr)],
    ) -> String {
        let output = std::process::Command::new(std::env::current_exe().expect("current test exe"))
            .args([
                "--exact",
                "daemon_cmd::tests::installed_fatal_panic_hook_honors_resolved_crashdump_enabled",
                "--nocapture",
            ])
            .env_remove("ERL_CRASH_DUMP")
            .env_remove("ERL_CRASH_DUMP_SECONDS")
            .env_remove("ERL_CRASH_DUMP_BYTES")
            .envs(envs.iter().copied())
            .env(CRASHDUMP_HOOK_CHILD_CASE_ENV, case)
            .env(CRASHDUMP_HOOK_CHILD_TOML_ENV, cfg_path)
            .output()
            .expect("spawn crashdump hook probe subprocess");
        assert!(
            output.status.success(),
            "crashdump hook subprocess ({case}) failed: status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    #[test]
    fn installed_fatal_panic_hook_honors_resolved_crashdump_enabled() {
        if let Ok(case) = std::env::var(CRASHDUMP_HOOK_CHILD_CASE_ENV) {
            let cfg_path = std::path::PathBuf::from(
                std::env::var_os(CRASHDUMP_HOOK_CHILD_TOML_ENV).expect("child toml path"),
            );
            let args = DaemonArgs {
                config: Some(cfg_path),
                ..DaemonArgs::default()
            };
            let resolved = config::resolve_config(&args, None, false, &[])
                .expect("resolve the crashdump hook child configuration");
            install_fatal_panic_hook(&resolved.config.crashdump);
            let _ = std::panic::catch_unwind(|| panic!("fatal crashdump probe ({case})"));
            return;
        }

        let dir = tempfile::tempdir().expect("tempdir");

        let disabled_dump = dir.path().join("disabled.dump.cbor");
        let disabled_cfg = dir.path().join("disabled.toml");
        std::fs::write(
            &disabled_cfg,
            format!(
                "[observability.crashdump]\nenabled = false\nformat = \"cbor\"\npath = {:?}\n",
                disabled_dump
            ),
        )
        .expect("write disabled dreamvm.toml");
        run_crashdump_hook_probe_subprocess("disabled", &disabled_cfg, &[]);
        assert!(
            !disabled_dump.exists(),
            "installed fatal panic hook must not create crashdump when crashdump.enabled = false"
        );

        let enabled_dump = dir.path().join("enabled.dump.cbor");
        let enabled_cfg = dir.path().join("enabled.toml");
        std::fs::write(
            &enabled_cfg,
            format!(
                "[observability.crashdump]\nenabled = true\nformat = \"cbor\"\npath = {:?}\n",
                enabled_dump
            ),
        )
        .expect("write enabled dreamvm.toml");
        run_crashdump_hook_probe_subprocess("enabled", &enabled_cfg, &[]);
        assert!(
            enabled_dump.exists(),
            "installed fatal panic hook must create crashdump when crashdump.enabled = true"
        );

        let zero_dump = dir.path().join("zero.dump.cbor");
        let zero_cfg = dir.path().join("zero.toml");
        std::fs::write(
            &zero_cfg,
            format!(
                "[observability.crashdump]\ntimeout = 0\nformat = \"cbor\"\npath = {:?}\n",
                zero_dump
            ),
        )
        .expect("write zero-timeout dreamvm.toml");
        run_crashdump_hook_probe_subprocess("zero-timeout", &zero_cfg, &[]);
        assert!(
            !zero_dump.exists(),
            "installed fatal panic hook must not create crashdump when crashdump.timeout = 0"
        );

        // OTP's `ERL_CRASH_DUMP_BYTES` cuts the text dump at the limit and ends
        // it with the size-limit `=abort:` line.
        let limited_dir = dir.path().join("limited");
        std::fs::create_dir(&limited_dir).expect("create limited dump dir");
        let limited_cfg = dir.path().join("limited.toml");
        std::fs::write(
            &limited_cfg,
            format!(
                "[observability.crashdump]\nformat = \"text\"\npath = {:?}\n",
                limited_dir.join("erl_crash.dump")
            ),
        )
        .expect("write byte-limited dreamvm.toml");
        let stderr = run_crashdump_hook_probe_subprocess(
            "byte-limit",
            &limited_cfg,
            &[("ERL_CRASH_DUMP_BYTES", std::ffi::OsStr::new("40"))],
        );
        let limited = std::fs::read(limited_dir.join("erl_crash.dump")).expect("limited dump");
        assert_eq!(
            String::from_utf8_lossy(&limited[40..]),
            "\n=abort:CRASH DUMP SIZE LIMIT REACHED\n"
        );
        assert!(limited.starts_with(b"=erl_crash_dump:0.5\n"));
        assert!(
            stderr.contains("cut at the ERL_CRASH_DUMP_BYTES limit of 40 bytes"),
            "{stderr}"
        );

        // `ERL_CRASH_DUMP` is an OS path: a non-UTF-8 one passes the daemon's
        // configuration and names the dump file.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let native_dump = dir
                .path()
                .join(std::ffi::OsStr::from_bytes(b"native-\xff.dump.cbor"));
            let native_cfg = dir.path().join("native.toml");
            std::fs::write(
                &native_cfg,
                "[observability.crashdump]\nformat = \"cbor\"\n",
            )
            .expect("write native-path dreamvm.toml");
            run_crashdump_hook_probe_subprocess(
                "native-path",
                &native_cfg,
                &[("ERL_CRASH_DUMP", native_dump.as_os_str())],
            );
            assert!(
                native_dump.exists(),
                "dump at the non-UTF-8 ERL_CRASH_DUMP path"
            );
        }

        // A text dump that cannot be written reports the failure, never success.
        #[cfg(target_os = "linux")]
        {
            let full_dir = dir.path().join("full");
            std::fs::create_dir(&full_dir).expect("create full dump dir");
            std::os::unix::fs::symlink("/dev/full", full_dir.join("erl_crash.dump"))
                .expect("link the text dump to /dev/full");
            let full_cfg = dir.path().join("full.toml");
            std::fs::write(
                &full_cfg,
                format!(
                    "[observability.crashdump]\nformat = \"text\"\npath = {:?}\n",
                    full_dir.join("erl_crash.dump")
                ),
            )
            .expect("write /dev/full dreamvm.toml");
            let stderr = run_crashdump_hook_probe_subprocess("dev-full", &full_cfg, &[]);
            assert!(
                stderr.contains("is incomplete: No space left on device"),
                "{stderr}"
            );
            assert!(!stderr.contains("crashdump written"), "{stderr}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn sd_notify_send_does_not_block_when_receiver_queue_is_full() {
        use std::os::unix::net::UnixDatagram;

        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("notify.sock");
        let receiver = UnixDatagram::bind(&sock_path).expect("bind notify receiver");
        let filler = UnixDatagram::unbound().expect("unbound filler");
        filler
            .set_nonblocking(true)
            .expect("set filler nonblocking");
        let chunk = [b'x'; 2048];
        while filler.send_to(&chunk, &sock_path).is_ok() {}

        signals::sd_notify_send(sock_path.as_os_str(), b"READY=1\n", "READY=1");
        drop(receiver);
    }
}
