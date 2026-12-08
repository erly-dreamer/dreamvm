//! Deployed runtime entrypoint, OTP/Elixir compatibility launcher, config resolver,
//! and daemon runner for assembled DREAM executables.
//!
//! Application binaries emitted by `dreamvm build` link `dreamvm-runner` rather than
//! the developer workstation CLI (`dreamvm-cli`), keeping `syn`, `proc-macro2`,
//! `ureq`, `tar`, `zip`, `dreamvm-build`, `dreamvm-host-runtime`, and embedded SDK
//! source archives out of deployed executables.
//!
//! ```no_run
//! #[cfg(feature = "cli")]
//! let _ = dreamvm_runner::run_assembled;
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(all(feature = "alloc-mimalloc", feature = "alloc-jemalloc"))]
compile_error!("enable at most one of `alloc-mimalloc` / `alloc-jemalloc`");

#[cfg(all(feature = "global-allocator", feature = "alloc-mimalloc"))]
#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<mimalloc::MiMalloc> =
    dreamvm_alloc::Allocator::from_allocator(mimalloc::MiMalloc);

#[cfg(all(feature = "global-allocator", feature = "alloc-jemalloc"))]
#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<tikv_jemallocator::Jemalloc> =
    dreamvm_alloc::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

#[cfg(all(
    feature = "global-allocator",
    not(any(feature = "alloc-mimalloc", feature = "alloc-jemalloc"))
))]
#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<std::alloc::System> = dreamvm_alloc::Allocator::system();

#[cfg(feature = "beam-std")]
use std::path::{Path, PathBuf};
#[cfg(any(feature = "cli", feature = "beam-std"))]
use std::process::ExitCode;

/// `dreamvm config {check, effective}` validation and 8-rung provenance display.
#[cfg(feature = "cli")]
#[doc(hidden)]
pub mod config_cmd;

/// Exit 0: success; result printed.
pub const EXIT_SUCCESS: u8 = 0;
/// Exit 1: runtime exception in the called function.
pub const EXIT_EXCEPTION: u8 = 1;
/// Exit 2: usage error (bad args, bad MFA syntax, missing file).
pub const EXIT_USAGE: u8 = 2;
/// Exit 3: load error (malformed .beam, missing module or export).
pub const EXIT_LOAD_ERROR: u8 = 3;
/// Exit 4: internal DREAM bug; structured diagnostic on stderr.
pub const EXIT_INTERNAL: u8 = 4;

/// Write a command's result to `out`.
///
/// A closed stdout (`dreamvm config effective | head -1`) surfaces as `EPIPE`,
/// because Rust installs `SIG_IGN` for `SIGPIPE`. A reader that stopped
/// listening is not a command failure, so `BrokenPipe` counts as written. Any
/// other failure is the caller's to report with its own exit status, instead
/// of the panic `print!` raises.
#[cfg(any(
    feature = "cli",
    all(feature = "beam-std", any(feature = "distribution", test))
))]
pub(crate) fn write_report<W: std::io::Write>(out: &mut W, bytes: &[u8]) -> std::io::Result<()> {
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        outcome => outcome,
    }
}

/// [`write_report`] to standard output.
#[cfg(any(feature = "cli", all(feature = "beam-std", feature = "distribution")))]
pub(crate) fn write_stdout_report(bytes: &[u8]) -> std::io::Result<()> {
    write_report(&mut std::io::stdout().lock(), bytes)
}

pub use dreamvm_resources::{ApplicationBuildInfo, BuildInfo, NativeCrate};

/// Verifies that the installed `#[global_allocator]` provider can be observed.
///
/// # Errors
///
/// Returns an error string if the process-global allocator cannot be observed.
pub fn observe_global_allocator() -> Result<(), String> {
    #[cfg(feature = "global-allocator")]
    {
        GLOBAL
            .observe_global()
            .map(|_| ())
            .map_err(|_| "cannot observe the installed allocation provider".to_owned())
    }
    #[cfg(not(feature = "global-allocator"))]
    {
        Ok(())
    }
}

/// Stamp the build provenance for `dreamvm:build_info/0`.
pub fn register_build_info(info: BuildInfo) {
    dreamvm_resources::set_build_info(info);
}

#[cfg(feature = "beam-core")]
pub use dreamvm_core_code::{
    ApplicationBundle, EmbeddedApplication, RuntimeBundle, RuntimeBundleError, RuntimeProfile,
};
#[cfg(feature = "beam-core")]
pub use dreamvm_host_runtime::core_vm::PrevalidatedBootImage;

/// Internal runtime re-exports referenced by `dreamvm build --snapshot`-generated `boot_snapshot.rs`.
#[cfg(feature = "beam-core")]
#[doc(hidden)]
pub mod __snapshot_rt {
    pub use dreamvm_core_code::Insn;
    pub use dreamvm_core_word::RawWord;
    pub use dreamvm_host_runtime::core_vm::{
        AlignedBytes, AlignedInsns, AlignedWords, PrevalidatedBootImage, StaticActorOldSpec,
        StaticBootImageSpec, StaticModuleSpec,
    };
}

/// Internal runtime re-exports referenced by `dreamvm build --codegen aot*`-generated `aot_modules.rs`.
#[cfg(feature = "aot")]
#[doc(hidden)]
pub mod __aot_rt {
    pub use dreamvm_core_jit::{JitModuleEntryFn, StaticNativeArtifact};
}

#[cfg(all(feature = "cli", not(feature = "beam-std")))]
mod minimal_runner {
    use clap::{Parser, Subcommand};
    use std::process::ExitCode;

    use crate::config_cmd;

    #[derive(Parser)]
    #[command(name = "dreamvm", version, about = "DREAM native process runtime")]
    struct MinimalCli {
        #[command(subcommand)]
        command: MinimalCommand,
    }

    #[derive(Subcommand)]
    enum MinimalCommand {
        /// Validate or inspect dreamvm.toml configuration.
        Config(config_cmd::ConfigArgs),
    }

    pub(super) fn run_minimal() -> ExitCode {
        if let Err(msg) = crate::observe_global_allocator() {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
        let cli = MinimalCli::parse();
        match cli.command {
            MinimalCommand::Config(args) => config_cmd::run(args),
        }
    }
}

/// Run an assembled executable built without the BEAM runtime. Only the
/// `config` subcommand exists in such a build; there is no runtime bundle to
/// select.
#[cfg(all(feature = "cli", not(feature = "beam-std")))]
pub fn run_assembled() -> ExitCode {
    minimal_runner::run_minimal()
}

// ===========================================================================
// Full BEAM Runtime Runner (`feature = "beam-std"`, including `mobile-aot` & `server`)
// ===========================================================================

#[cfg(feature = "beam-std")]
mod accounted_future;
#[cfg(all(feature = "cli", feature = "beam-std", feature = "distribution"))]
/// Operator cluster probes (`ping`, `nodes`, `status`, `app-status`, `global-converge`, `rpc`).
#[doc(hidden)]
pub mod cluster_cmd;
#[cfg(feature = "beam-std")]
mod compat_help;
#[cfg(feature = "beam-std")]
pub(crate) mod core_engine;
#[cfg(all(feature = "cli", feature = "beam-std"))]
/// Crashdump inspection (`dreamvm inspect crashdump`).
#[doc(hidden)]
pub mod crashdump_cmd;
#[cfg(feature = "beam-std")]
/// Long-lived node daemon and `erl`-family launcher (`dreamvm daemon` / `erl`).
#[doc(hidden)]
pub mod daemon_cmd;
#[cfg(all(feature = "cli", feature = "beam-std"))]
/// Runtime health and compatibility report (`dreamvm doctor`).
#[doc(hidden)]
pub mod doctor_cmd;
#[cfg(feature = "beam-std")]
pub(crate) mod embedded_elixir;
#[cfg(feature = "beam-std")]
pub(crate) mod embedded_otp;
#[cfg(all(feature = "beam-std", feature = "distribution"))]
mod erl_call_cmd;
#[cfg(feature = "beam-std")]
pub(crate) mod health_probe;
#[cfg(feature = "beam-std")]
mod heart_cmd;
#[cfg(all(feature = "cli", feature = "beam-std"))]
/// Compatibility command link installer (`dreamvm link`).
#[doc(hidden)]
pub mod link_cmd;
#[cfg(all(feature = "beam-std", unix))]
mod pipe_to;
#[cfg(feature = "beam-std")]
pub(crate) mod release_layout;
#[cfg(all(feature = "cli", feature = "beam-std"))]
mod result_format;
#[cfg(all(feature = "cli", feature = "beam-std"))]
/// `run`: packaged-application entry and single-function BEAM calls.
#[doc(hidden)]
pub mod run_cmd;
#[cfg(all(feature = "cli", feature = "beam-std"))]
mod rustler_compatibility;
#[cfg(feature = "beam-std")]
pub mod toolchain;
#[cfg(all(test, feature = "cli", feature = "beam-std"))]
rustler::init!(
    "Elixir.RunnerMacroProbeWithLoad",
    load = rustler_compatibility::tests::macro_probe_load
);

/// `[project] entry` and `start_apps` embedded in an assembled executable.
#[derive(Clone, Copy, Debug)]
pub struct EmbeddedProjectEntry {
    /// `[project] entry` (`module:function/arity`), if configured.
    pub entry: Option<&'static str>,
    /// `[project] start_apps`, started in order before `entry` runs.
    pub start_apps: &'static [&'static str],
}

pub(crate) static EMBEDDED_PROJECT_ENTRY: std::sync::OnceLock<EmbeddedProjectEntry> =
    std::sync::OnceLock::new();

/// Record the project entry `dreamvm build` embedded into this executable.
///
/// `run` with no positional arguments starts these applications and calls
/// the entry function.
pub fn register_project_entry(entry: EmbeddedProjectEntry) {
    let _ = EMBEDDED_PROJECT_ENTRY.set(entry);
}

#[cfg(feature = "beam-std")]
pub use core_engine::DevModeHooks;
#[cfg(all(feature = "beam-std", feature = "aot"))]
pub use core_engine::StaticAotModuleSpec;
#[cfg(all(feature = "cli", feature = "beam-std"))]
pub use run_cmd::{ProjectEntry, RunArgs, RunInvocation, entry_erl_flags, parse_project_entry};

/// Registers workstation `dreamvm dev` callbacks from `dreamvm-cli`.
#[cfg(feature = "beam-std")]
#[doc(hidden)]
pub fn register_dev_mode_hooks(hooks: DevModeHooks) {
    core_engine::set_dev_mode_hooks(hooks);
}

/// Registers linked `.text` AOT module descriptors emitted by `dreamvm build`.
#[cfg(all(feature = "beam-std", feature = "aot"))]
pub fn register_static_aot_modules(specs: &'static [StaticAotModuleSpec]) {
    core_engine::set_static_aot_modules(specs);
}

/// Registers the serialized [`dreamvm_core_word::FrozenAtomBase`] table used by `--no-snapshot` AOT builds.
#[cfg(all(feature = "beam-std", feature = "aot"))]
pub fn register_static_aot_frozen_atoms(bytes: &'static [u8]) {
    core_engine::set_static_aot_frozen_atoms(bytes);
}

/// Returns the embedded OTP archive bytes when `embedded-otp` is enabled.
#[cfg(feature = "beam-std")]
#[doc(hidden)]
#[must_use]
pub fn embedded_otp_zip() -> Option<&'static [u8]> {
    embedded_otp::embedded_otp_zip()
}

/// Returns the embedded Elixir archive bytes when `embedded-elixir` is enabled.
#[cfg(feature = "beam-std")]
#[doc(hidden)]
#[must_use]
pub fn embedded_elixir_zip() -> Option<&'static [u8]> {
    embedded_elixir::embedded_elixir_zip()
}

/// Runs an OTP/Elixir tool entrypoint (`erl`, `iex`, `mix`, etc.) with `bundle`.
#[cfg(feature = "beam-std")]
#[doc(hidden)]
pub fn run_as_erl_tool_with_bundle(
    tool: &'static str,
    erl_flags: Vec<String>,
    bundle: RuntimeBundle,
    elixir_cli_startup: bool,
) -> ExitCode {
    daemon_cmd::run_as_erl_tool_with_bundle(tool, erl_flags, bundle, elixir_cli_startup)
}

#[cfg(feature = "beam-std")]
const OTP_SHIM_NAMES: &[&str] = &["erl"];

#[cfg(feature = "beam-std")]
fn erlc_erl_flags(user_args: Vec<String>) -> Vec<String> {
    let mut flags = vec![
        "-noinput".to_string(),
        "-mode".to_string(),
        "minimal".to_string(),
        "-boot".to_string(),
        "no_dot_erlang".to_string(),
        "-s".to_string(),
        "erl_compile".to_string(),
        "compile_cmdline".to_string(),
        "-extra".to_string(),
    ];
    flags.extend(user_args);
    flags
}

/// The `erl` flags the OTP `escript` launcher builds, or its exit status after
/// a launcher-level error (no script named, or a script that cannot be opened).
#[cfg(feature = "beam-std")]
fn escript_erl_flags(user_args: &[String]) -> Result<Vec<String>, ExitCode> {
    let Some((options, script_path, script_args)) = split_escript_args(user_args) else {
        eprintln!("escript: Missing filename\n");
        return Err(ExitCode::FAILURE);
    };
    let Ok(shebang_args) = parse_shebang_args(std::path::Path::new(&script_path)) else {
        eprintln!("escript: Failed to open file: {script_path}");
        return Err(ExitCode::FAILURE);
    };
    let mut flags = vec![
        "-noshell".to_string(),
        "-boot".to_string(),
        "no_dot_erlang".to_string(),
    ];
    flags.extend(shebang_args);
    flags.extend([
        "-run".to_string(),
        "escript".to_string(),
        "start".to_string(),
    ]);
    flags.extend(options);
    flags.push("-extra".to_string());
    flags.push(script_path);
    flags.extend(script_args);
    Ok(flags)
}

#[cfg(feature = "beam-std")]
fn run_as_escript(user_args: Vec<String>, bundle: RuntimeBundle) -> ExitCode {
    match escript_erl_flags(&user_args) {
        Ok(flags) => daemon_cmd::run_as_erl_tool_with_bundle("escript", flags, bundle, false),
        Err(code) => code,
    }
}

#[cfg(feature = "beam-std")]
fn split_escript_args(user_args: &[String]) -> Option<(Vec<String>, String, Vec<String>)> {
    let mut options = Vec::new();
    let mut i = 0;
    while let Some(arg) = user_args.get(i)
        && arg.starts_with('-')
    {
        options.push(arg.strip_prefix('-').unwrap_or(arg).to_string());
        i += 1;
    }
    let script_path = user_args.get(i)?.clone();
    let script_args = user_args[i + 1..].to_vec();
    Some((options, script_path, script_args))
}

/// The VM options on an escript's `%%!` line, read the way the OTP launcher
/// reads them: the second or third `fgets` of a 1,024-byte buffer, a prefix
/// match on raw bytes, and tokens separated by spaces up to the newline.
///
/// Only a failure to open the script is an error, which the launcher reports
/// as fatal. A read error ends the scan like end of file, as a failed `fgets`
/// does, and leaves the script itself for `escript` to diagnose.
#[cfg(feature = "beam-std")]
fn parse_shebang_args(script_path: &std::path::Path) -> std::io::Result<Vec<String>> {
    use std::io::{BufRead, Read};
    const FGETS_BYTES: u64 = 1023;
    let file = std::fs::File::open(script_path)?;
    let mut reader = std::io::BufReader::new(file);
    for line_no in 0..3 {
        let mut line = Vec::new();
        if (&mut reader)
            .take(FGETS_BYTES)
            .read_until(b'\n', &mut line)
            .unwrap_or(0)
            == 0
        {
            break;
        }
        if line_no == 0 {
            continue;
        }
        if let Some(args) = line.strip_prefix(b"%%!") {
            let args = args.strip_suffix(b"\n").unwrap_or(args);
            return Ok(args
                .split(|&byte| byte == b' ')
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect());
        }
    }
    Ok(Vec::new())
}

#[cfg(all(test, feature = "beam-std"))]
fn elixir_erl_flags(user_args: Vec<String>) -> Vec<String> {
    assemble_elixir_launcher(user_args, true)
}

#[cfg(feature = "beam-std")]
fn try_elixir_erl_flags_for_bundle(
    user_args: Vec<String>,
    bundle: &RuntimeBundle,
) -> Result<Vec<String>, ExitCode> {
    try_assemble_elixir_launcher(user_args, bundle.has_elixir())
}

#[cfg(all(test, feature = "beam-std", feature = "embedded-elixir"))]
fn elixir_erl_flags_for_bundle(user_args: Vec<String>, bundle: &RuntimeBundle) -> Vec<String> {
    assemble_elixir_launcher(user_args, bundle.has_elixir())
}

#[cfg(all(test, feature = "beam-std"))]
fn elixirc_erl_flags(user_args: Vec<String>) -> Vec<String> {
    let mut args = vec!["+elixirc".to_string()];
    args.extend(user_args);
    assemble_elixir_launcher(args, true)
}

#[cfg(feature = "beam-std")]
fn try_elixirc_erl_flags_for_bundle(
    user_args: Vec<String>,
    bundle: &RuntimeBundle,
) -> Result<Vec<String>, ExitCode> {
    let mut args = vec!["+elixirc".to_string()];
    args.extend(user_args);
    try_assemble_elixir_launcher(args, bundle.has_elixir())
}

#[cfg(all(test, feature = "beam-std"))]
fn iex_erl_flags(user_args: Vec<String>) -> Vec<String> {
    let mut args = vec![
        "--no-halt".to_string(),
        "--erl".to_string(),
        "-user elixir".to_string(),
        "+iex".to_string(),
    ];
    args.extend(user_args);
    assemble_elixir_launcher(args, true)
}

/// Assembles `erl` flags for `iex` against `bundle`.
#[cfg(feature = "beam-std")]
#[doc(hidden)]
#[must_use]
pub fn iex_erl_flags_for_bundle(user_args: Vec<String>, bundle: &RuntimeBundle) -> Vec<String> {
    let mut args = vec![
        "--no-halt".to_string(),
        "--erl".to_string(),
        "-user elixir".to_string(),
        "+iex".to_string(),
    ];
    args.extend(user_args);
    assemble_elixir_launcher(args, bundle.has_elixir())
}

#[cfg(feature = "beam-std")]
fn try_iex_erl_flags_for_bundle(
    user_args: Vec<String>,
    bundle: &RuntimeBundle,
) -> Result<Vec<String>, ExitCode> {
    let mut args = vec![
        "--no-halt".to_string(),
        "--erl".to_string(),
        "-user elixir".to_string(),
        "+iex".to_string(),
    ];
    args.extend(user_args);
    try_assemble_elixir_launcher(args, bundle.has_elixir())
}

#[cfg(all(test, feature = "beam-std"))]
fn mix_erl_flags(user_args: Vec<String>) -> Vec<String> {
    assemble_elixir_launcher(direct_mix_cli_args(user_args), true)
}

#[cfg(feature = "beam-std")]
fn try_mix_erl_flags_for_bundle(
    user_args: Vec<String>,
    bundle: &RuntimeBundle,
) -> Result<Vec<String>, ExitCode> {
    try_assemble_elixir_launcher(direct_mix_cli_args(user_args), bundle.has_elixir())
}

#[cfg(feature = "beam-std")]
fn direct_mix_cli_args(user_args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut args = vec![
        "-e".to_string(),
        "Mix.CLI.main()".to_string(),
        "--".to_string(),
    ];
    args.extend(user_args);
    args
}

#[cfg(feature = "beam-std")]
struct ElixirLauncherArgs {
    erl_pre: Vec<String>,
    elixir_post: Vec<String>,
    iex_mode: bool,
}

#[cfg(feature = "beam-std")]
fn parse_elixir_launcher_args(user_args: Vec<String>) -> ElixirLauncherArgs {
    let mut erl_passthrough: Vec<String> = Vec::new();
    let mut erl_set: Vec<String> = Vec::new();
    let mut elixir_post: Vec<String> = Vec::new();
    let mut iex_mode = false;

    let mut i = 0;
    while i < user_args.len() {
        let arg = user_args[i].as_str();
        match arg {
            "+elixirc" | "-v" | "--no-halt" | "--color" | "--no-color" => {
                elixir_post.push(user_args[i].clone());
                i += 1;
            }
            "+iex" => {
                iex_mode = true;
                elixir_post.push(user_args[i].clone());
                i += 1;
            }
            "-e" | "-r" | "-pr" | "-pa" | "-pz" | "--eval" | "--remsh" | "--dot-iex" | "--dbg" => {
                push_copy(&user_args, &mut i, &mut elixir_post, 2);
            }
            "--rpc-eval" => {
                push_copy(&user_args, &mut i, &mut elixir_post, 3);
            }
            "--hidden" => {
                erl_passthrough.push("-hidden".to_string());
                i += 1;
            }
            "--logger-otp-reports" | "--logger-sasl-reports" => {
                let handler = if arg == "--logger-otp-reports" {
                    "handle_otp_reports"
                } else {
                    "handle_sasl_reports"
                };
                if let Some(val) = user_args.get(i + 1)
                    && (val == "true" || val == "false")
                {
                    erl_passthrough.push("-logger".to_string());
                    erl_passthrough.push(handler.to_string());
                    erl_passthrough.push(val.clone());
                }
                i += 2;
            }
            "--erl" => {
                if let Some(switches) = user_args.get(i + 1) {
                    erl_passthrough.extend(switches.split_whitespace().map(str::to_string));
                }
                i += 2;
            }
            "--cookie" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-setcookie", 1);
            }
            "--name" | "--sname" => {
                let flag = arg[1..].to_string();
                push_erl_set(&user_args, &mut i, &mut erl_set, &flag, 1);
            }
            "--erl-config" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-config", 1);
            }
            "--vm-args" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-args_file", 1);
            }
            "--boot" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-boot", 1);
            }
            "--boot-var" => {
                push_erl_set(&user_args, &mut i, &mut erl_set, "-boot_var", 2);
            }
            _ => {
                if arg == "-S" && user_args.get(i + 1).is_some_and(|script| script == "mix") {
                    elixir_post.extend(direct_mix_cli_args(user_args[i + 2..].iter().cloned()));
                } else {
                    elixir_post.extend(user_args[i..].iter().cloned());
                }
                break;
            }
        }
    }

    let mut erl_pre = erl_passthrough;
    erl_pre.extend(erl_set);

    ElixirLauncherArgs {
        erl_pre,
        elixir_post,
        iex_mode,
    }
}

#[cfg(feature = "beam-std")]
fn push_copy(args: &[String], i: &mut usize, dst: &mut Vec<String>, count: usize) {
    let end = (*i + count).min(args.len());
    dst.extend(args[*i..end].iter().cloned());
    *i = end;
}

#[cfg(feature = "beam-std")]
fn push_erl_set(
    args: &[String],
    i: &mut usize,
    dst: &mut Vec<String>,
    flag: &str,
    operands: usize,
) {
    dst.push(flag.to_string());
    let start = *i + 1;
    let end = (start + operands).min(args.len());
    dst.extend(args[start..end].iter().cloned());
    *i = start + operands;
}

#[cfg(feature = "beam-std")]
fn assemble_elixir_launcher(user_args: Vec<String>, has_embedded_elixir: bool) -> Vec<String> {
    let root_flags = elixir_root_flags(has_embedded_elixir).unwrap_or_default();
    assemble_elixir_launcher_with_root_flags(user_args, root_flags)
}

#[cfg(feature = "beam-std")]
fn try_assemble_elixir_launcher(
    user_args: Vec<String>,
    has_embedded_elixir: bool,
) -> Result<Vec<String>, ExitCode> {
    let root_flags = elixir_root_flags(has_embedded_elixir)?;
    Ok(assemble_elixir_launcher_with_root_flags(
        user_args, root_flags,
    ))
}

#[cfg(feature = "beam-std")]
fn assemble_elixir_launcher_with_root_flags(
    user_args: Vec<String>,
    root_flags: Vec<String>,
) -> Vec<String> {
    let parsed = parse_elixir_launcher_args(user_args);
    let user_supplied_boot = parsed.erl_pre.iter().any(|f| f == "-boot");

    let mut flags = vec!["-noshell".to_string()];
    if !user_supplied_boot {
        flags.push("-boot".to_string());
        flags.push("no_dot_erlang".to_string());
    }
    flags.extend(root_flags);
    flags.extend(elixir_erl_options_env());
    if !parsed.iex_mode {
        flags.push("-s".to_string());
        flags.push("elixir".to_string());
        flags.push("start_cli".to_string());
    }
    flags.extend(parsed.erl_pre);
    flags.push("-extra".to_string());
    flags.extend(parsed.elixir_post);
    flags
}

#[cfg(feature = "beam-std")]
fn maybe_launch_pipe_to(tool: &str, user_args: &[String]) -> Option<ExitCode> {
    let request = match extract_pipe_to(user_args) {
        Ok(request) => request?,
        Err(message) => {
            eprintln!("dreamvm: {tool}: {message}");
            return Some(ExitCode::from(EXIT_USAGE));
        }
    };

    #[cfg(unix)]
    {
        Some(pipe_to::launch(
            tool,
            request.pipe_dir,
            request.log_dir,
            request.child_args,
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        eprintln!("dreamvm: {tool}: --pipe-to is only supported on Unix");
        Some(ExitCode::from(EXIT_USAGE))
    }
}

#[cfg(feature = "beam-std")]
#[derive(Debug, Eq, PartialEq)]
struct PipeToRequest {
    pipe_dir: PathBuf,
    log_dir: PathBuf,
    child_args: Vec<String>,
}

#[cfg(feature = "beam-std")]
fn extract_pipe_to(user_args: &[String]) -> Result<Option<PipeToRequest>, &'static str> {
    // The child argv is materialized only once a `--pipe-to` selects detachment.
    let mut child_args: Option<Vec<String>> = None;
    let mut pipe_dirs = None;
    let mut i = 0;

    while i < user_args.len() {
        let arg = user_args[i].as_str();
        let Some(arity) = daemon_cmd::elixir_cli_flag_arity(arg) else {
            if let Some(child_args) = child_args.as_mut() {
                child_args.extend_from_slice(&user_args[i..]);
            }
            break;
        };
        let end = (i + arity).min(user_args.len());

        if arg == "--pipe-to" {
            let Some(pipe_dir) = user_args.get(i + 1) else {
                return Err("--pipe-to requires PIPEDIR and LOGDIR");
            };
            let Some(log_dir) = user_args.get(i + 2) else {
                return Err("--pipe-to requires PIPEDIR and LOGDIR");
            };
            if pipe_dir.starts_with('-') {
                return Err("--pipe-to PIPEDIR cannot be a switch");
            }
            if log_dir.starts_with('-') {
                return Err("--pipe-to LOGDIR cannot be a switch");
            }
            pipe_dirs = Some((PathBuf::from(pipe_dir), PathBuf::from(log_dir)));
            child_args.get_or_insert_with(|| user_args[..i].to_vec());
        } else if let Some(child_args) = child_args.as_mut() {
            child_args.extend_from_slice(&user_args[i..end]);
        }
        i = end;
    }

    Ok(pipe_dirs
        .zip(child_args)
        .map(|((pipe_dir, log_dir), child_args)| PipeToRequest {
            pipe_dir,
            log_dir,
            child_args,
        }))
}

/// The `erl` options in `ELIXIR_ERL_OPTIONS`, split on whitespace. A value
/// that is not valid UTF-8 is currently skipped; the launcher's argument
/// vector cannot carry its native bytes.
#[cfg(feature = "beam-std")]
fn elixir_erl_options_env() -> Vec<String> {
    std::env::var("ELIXIR_ERL_OPTIONS")
        .map(|value| value.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

#[cfg(feature = "beam-std")]
fn elixir_root_flags(has_embedded_elixir: bool) -> Result<Vec<String>, ExitCode> {
    let pair = |lib: &Path| {
        elixir_root_flag_pair(lib).map_err(|message| {
            eprintln!("error: {message}");
            ExitCode::from(EXIT_USAGE)
        })
    };
    if let Some(root) = explicit_env_elixir_root()? {
        return pair(&elixir_root_lib(&root));
    }

    if let Some(root) = configured_manifest_elixir_root()? {
        return pair(&elixir_root_lib(&root));
    }

    if has_embedded_elixir {
        return pair(Path::new(dreamvm_core_code::EMBEDDED_ELIXIR_LIB));
    }

    if let Some(root) = discover_elixir_root_on_path() {
        return pair(&elixir_root_lib(&root));
    }

    eprintln!(
        "error: no Elixir installation found (DREAMVM_ELIXIR_ROOT and [toolchain] elixir_root \
         are unset, no `elixir`/`iex`/`mix` with a lib/elixir/ebin is on PATH, and this build \
         carries no embedded Elixir). Set DREAMVM_ELIXIR_ROOT or [toolchain] elixir_root in \
         dreamvm.toml to an Elixir install root."
    );
    Err(ExitCode::from(EXIT_LOAD_ERROR))
}

#[cfg(feature = "beam-std")]
fn configured_manifest_elixir_root() -> Result<Option<PathBuf>, ExitCode> {
    use dreamvm_host_runtime::config::unified::ConfigRung;

    let (dir, res) = daemon_cmd::config::load_unified_for_runtime(
        None,
        None,
        None,
        dreamvm_host_runtime::config::unified::SubcommandKind::Run,
    )
    .map_err(|err| {
        eprintln!("error: {err}");
        ExitCode::from(EXIT_USAGE)
    })?;
    let is_file = res
        .provenance_of("toolchain.elixir_root")
        .is_some_and(|r| !matches!(r, ConfigRung::Default | ConfigRung::Env(_)));
    if !is_file {
        return Ok(None);
    }
    let Some(raw) = res.effective.toolchain_elixir_root.as_deref() else {
        return Ok(None);
    };
    let p = res.anchor_path("toolchain.elixir_root", raw, &dir);
    if dreamvm_host_runtime::toolchain_discovery::is_valid_elixir_root(&p) {
        return Ok(Some(std::path::absolute(&p).unwrap_or(p)));
    }
    eprintln!(
        "error: [toolchain] elixir_root in dreamvm.toml is not a valid Elixir installation root (missing lib/elixir/ebin): {}",
        p.display()
    );
    Err(ExitCode::from(EXIT_USAGE))
}

#[cfg(feature = "beam-std")]
fn explicit_env_elixir_root() -> Result<Option<PathBuf>, ExitCode> {
    let Some(raw) = std::env::var_os("DREAMVM_ELIXIR_ROOT") else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let p = match raw.into_string() {
        Ok(s) => PathBuf::from(dreamvm_host_runtime::config::substitute_env_vars(&s)),
        Err(non_utf8) => PathBuf::from(non_utf8),
    };
    if dreamvm_host_runtime::toolchain_discovery::is_valid_elixir_root(&p) {
        return Ok(Some(std::path::absolute(&p).unwrap_or(p)));
    }
    eprintln!(
        "error: DREAMVM_ELIXIR_ROOT is not a valid Elixir installation root (missing lib/elixir/ebin): {}",
        p.display()
    );
    Err(ExitCode::from(EXIT_USAGE))
}

/// The `-elixir_root <lib> -pa <lib>/elixir/ebin` pair `bin/elixir` passes to `erl`.
///
/// The launcher's argument vector holds UTF-8 text, so a path that is not
/// valid UTF-8 is refused rather than rewritten into a different path.
#[cfg(feature = "beam-std")]
pub(crate) fn elixir_root_flag_pair(lib: &Path) -> Result<Vec<String>, String> {
    let utf8 = |path: &Path| {
        path.to_str().map(str::to_owned).ok_or_else(|| {
            format!(
                "the Elixir library path {} is not valid UTF-8, which the launcher cannot pass on",
                path.display()
            )
        })
    };
    Ok(vec![
        "-elixir_root".to_string(),
        utf8(lib)?,
        "-pa".to_string(),
        utf8(&lib.join("elixir").join("ebin"))?,
    ])
}

#[cfg(feature = "beam-std")]
fn elixir_root_lib(root: &Path) -> PathBuf {
    root.join("bin").join("..").join("lib")
}

#[cfg(feature = "beam-std")]
fn discover_elixir_root_on_path() -> Option<PathBuf> {
    for name in ["elixir", "iex", "mix"] {
        for bin in daemon_cmd::path_candidates(name) {
            let Ok(real) = bin.canonicalize() else {
                continue;
            };
            if let Some(root) = real.parent().and_then(Path::parent)
                && root.join("lib").join("elixir").join("ebin").is_dir()
            {
                return Some(root.to_path_buf());
            }
        }
    }

    None
}

#[cfg(feature = "beam-std")]
fn ct_run_erl_flags(user_args: Vec<String>) -> Vec<String> {
    // ct_run.c:196-261 starts in short-name mode; `-name` selects long names
    // and `-sname` only replaces the node name, so the mode, once long,
    // survives a later `-sname`.
    let mut node_name = "ct".to_string();
    let mut long_names = false;
    let mut rest: Vec<String> = Vec::new();
    let mut iter = user_args.into_iter();
    #[allow(clippy::while_let_on_iterator)]
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-name" | "-sname" => {
                if let Some(value) = iter.next() {
                    node_name = value;
                    long_names |= arg == "-name";
                } else {
                    rest.push(arg);
                }
            }
            _ => rest.push(arg),
        }
    }
    let node_flag = vec![
        if long_names { "-name" } else { "-sname" }.to_string(),
        node_name,
    ];

    let mut translated: Vec<String> = Vec::new();
    let mut after_erl_args = false;
    for arg in rest {
        if after_erl_args {
            translated.push(arg);
            continue;
        }
        match arg.as_str() {
            "-erl_args" => {
                translated.push("-ct_erl_args".to_string());
                after_erl_args = true;
            }
            "-config" => translated.push("-ct_config".to_string()),
            "-decrypt_key" => translated.push("-ct_decrypt_key".to_string()),
            "-decrypt_file" => translated.push("-ct_decrypt_file".to_string()),
            _ => translated.push(arg),
        }
    }

    let mut flags = node_flag;
    flags.extend([
        "-s".to_string(),
        "ct_run".to_string(),
        "script_start".to_string(),
        "-s".to_string(),
        "erlang".to_string(),
        "halt".to_string(),
    ]);
    flags.extend(translated);
    flags
}

#[cfg(feature = "beam-std")]
fn dialyzer_erl_flags(user_args: Vec<String>) -> Vec<String> {
    tool_run_erl_flags("dialyzer", "plain_cl", user_args)
}

#[cfg(feature = "beam-std")]
fn typer_erl_flags(user_args: Vec<String>) -> Vec<String> {
    tool_run_erl_flags("typer", "start", user_args)
}

#[cfg(feature = "beam-std")]
fn tool_run_erl_flags(module: &str, function: &str, user_args: Vec<String>) -> Vec<String> {
    let want_shell = user_args.iter().any(|a| a == "--shell");
    let forwarded: Vec<String> = user_args.into_iter().filter(|a| a != "--shell").collect();

    let mut flags = Vec::new();
    if !want_shell {
        flags.push("-noinput".to_string());
    }
    flags.extend([
        "-boot".to_string(),
        "no_dot_erlang".to_string(),
        "-run".to_string(),
        module.to_string(),
        function.to_string(),
        "-extra".to_string(),
    ]);
    flags.extend(forwarded);
    flags
}

/// Extracts the exact executable basename from `argv[0]` using platform path rules.
///
/// On Unix, only `/` is a path separator (so `host\erl` is not treated as `erl`),
/// suffixes are never stripped (so `mix.dev` is not hijacked as `mix`), and
/// non-UTF-8 basenames return `None` without panicking. On Windows, a trailing
/// `.exe` suffix is stripped.
#[cfg(feature = "beam-std")]
fn argv0_basename(argv0: &std::ffi::OsStr) -> Option<&str> {
    let name = Path::new(argv0).file_name()?.to_str()?;
    #[cfg(windows)]
    if let Some(stem) = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
    {
        return Some(stem);
    }
    Some(name)
}

/// C `isspace` in the `C` locale: space, `\t`, `\n`, `\v`, `\f` and `\r`.
/// `u8::is_ascii_whitespace` leaves out `\v`, which the C tools this crate
/// mirrors (`sscanf`, `atoi`, `isspace`) skip.
#[cfg(feature = "beam-std")]
pub(crate) const fn is_c_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
const LAUNCHER_OWN_OPTIONS: &[&str] = &["-h", "--help", "-V", "--version"];

/// Whether this process is an OTP discovery probe, which sets the sentinel to
/// exactly `1` and runs `erl`, so a `dreamvm` standing in for `erl` refuses it.
#[cfg(feature = "beam-std")]
fn is_otp_discovery_probe() -> bool {
    std::env::var_os(dreamvm_host_runtime::toolchain_discovery::OTP_DISCOVERY_SENTINEL_ENV)
        .is_some_and(|v| v == "1")
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn is_emulator_self_exec(args: &[String]) -> bool {
    args.first().is_some_and(|first| {
        first.starts_with(['-', '+']) && !LAUNCHER_OWN_OPTIONS.contains(&first.as_str())
    })
}

/// Subcommands provided by `dreamvm-runner` (also flattened into `dreamvm-cli`).
#[cfg(all(feature = "cli", feature = "beam-std"))]
#[derive(clap::Subcommand)]
pub enum RunnerCommand {
    /// Run the packaged application, or call one exported BEAM function.
    Run(RunArgs),
    /// Validate dreamvm.toml and show each setting and where its value came from.
    Config(config_cmd::ConfigArgs),
    /// Inspect BEAM structure or metadata linked into this executable.
    Inspect {
        /// Inspection target.
        #[command(subcommand)]
        what: InspectWhat,
    },
    /// Run DREAM as a long-lived node.
    Daemon(daemon_cmd::DaemonCommand),
    /// Inspect or probe a DREAM cluster.
    #[cfg(feature = "distribution")]
    Cluster(cluster_cmd::ClusterArgs),
    /// Check the local configuration and runtime prerequisites.
    Doctor(doctor_cmd::DoctorArgs),
    /// Start DREAM with an interactive Erlang shell.
    Erl(daemon_cmd::ErlCommand),
    /// Compile Erlang source files.
    Erlc {
        /// Erlang compiler options and source files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run an escript.
    Escript {
        /// The escript path followed by its arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run Common Test suites.
    #[command(name = "ct_run")]
    CtRun {
        /// Common Test options, suite paths, groups, and cases.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Find discrepancies in Erlang code with Dialyzer.
    Dialyzer {
        /// Dialyzer options, applications, source files, and BEAM files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Show or write inferred type specifications with TypEr.
    Typer {
        /// TypEr options and Erlang source files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run Elixir code.
    Elixir {
        /// Elixir options, a script path, and script arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Compile Elixir source files.
    Elixirc {
        /// Elixir compiler options and source files.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Start the interactive Elixir shell.
    Iex {
        /// IEx and Elixir options, such as `-S mix` or `--remsh NAME`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Run a Mix task.
    Mix {
        /// A Mix task followed by its options and arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Create Erlang and Elixir command entries for this executable.
    Link(link_cmd::LinkArgs),
}

/// Targets for `dreamvm inspect`.
#[cfg(all(feature = "cli", feature = "beam-std"))]
#[derive(clap::Subcommand)]
pub enum InspectWhat {
    /// Report the Rustler source-shim surface linked into this executable.
    RustlerCompatibility {
        /// Emit the versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Summarize the chunks of a .beam file (counts, MD5).
    Chunks {
        /// Path to the .beam file.
        beam_file: PathBuf,
    },
    /// Dump the atom table for a .beam file.
    Atoms {
        /// Path to the .beam file.
        beam_file: PathBuf,
    },
    /// Dump the lowered DREAM IR for a function.
    Ir {
        /// Path to the .beam file.
        beam_file: PathBuf,
        /// MFA in `module:function/arity` form (e.g. `factorial:fact/1`).
        mfa: String,
    },
    /// Read a DREAM CBOR or OTP text crashdump and print it as JSON.
    Crashdump(crashdump_cmd::CrashdumpArgs),
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
#[derive(clap::Parser)]
#[command(
    name = "dreamvm",
    version,
    about = "Run BEAM code and native Rust services with DREAM"
)]
struct RunnerCli {
    #[command(subcommand)]
    command: RunnerCommand,
}

/// Root `--help` lines for the runtime commands shared by assembled
/// executables and the workstation CLI, grouped under "Operations & Runtime".
#[cfg(all(feature = "cli", feature = "beam-std"))]
#[doc(hidden)]
#[must_use]
pub fn operations_help_lines() -> String {
    let mut lines = String::from(
        "  daemon    Run DREAM as a long-lived node\n\
         \x20 config    Validate dreamvm.toml or show where each setting comes from\n",
    );
    if cfg!(feature = "distribution") {
        lines.push_str("  cluster   Probe or issue RPC calls against a distributed node\n");
    }
    lines
}

/// Root `--help` section listing the BEAM toolchain compatibility commands.
#[cfg(all(feature = "cli", feature = "beam-std"))]
#[doc(hidden)]
pub const TOOLCHAIN_SHIMS_HELP: &str = "BEAM Toolchain Shims:\n\
\x20 Erlang    erl, erlc, escript, ct_run, dialyzer, typer\n\
\x20 Elixir    elixir, elixirc, iex, mix\n\
\x20 Run `{bin} <tool> --help` for options, or `{bin} link <dir>` for bare names.\n";

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn runner_help_template() -> String {
    format!(
        "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n\
         Application:\n\
         \x20 run       Run the packaged application, or call one BEAM function\n\n\
         Operations & Runtime:\n\
         {ops}\
         \x20 doctor    Check runtime health and prerequisites\n\
         \x20 link      Install erl, iex, mix, and other compatibility entries\n\n\
         Inspection:\n\
         \x20 inspect   Inspect .beam files, crashdumps, and Rustler compatibility\n\n\
         {TOOLCHAIN_SHIMS_HELP}\n\
         Options:\n{{options}}\n",
        ops = operations_help_lines(),
    )
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn parse_runner_cli() -> RunnerCli {
    use clap::{CommandFactory as _, FromArgMatches as _};
    let matches = RunnerCli::command()
        .help_template(runner_help_template())
        .get_matches();
    RunnerCli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
}

/// Default runtime bundle constructed from compiled `embedded-otp` / `embedded-elixir` features.
///
/// # Errors
///
/// Returns a [`RuntimeBundleError`] when the compiled runtime archives fail
/// validation against their matching profile. A build can admit an archive
/// whose application layout the runtime then rejects, so this is a startup
/// failure to report, not an invariant.
#[cfg(feature = "beam-std")]
pub fn try_default_runtime_bundle() -> Result<RuntimeBundle, RuntimeBundleError> {
    let profile = if cfg!(feature = "embedded-elixir") {
        RuntimeProfile::Elixir
    } else if cfg!(feature = "embedded-otp") {
        RuntimeProfile::Otp
    } else {
        RuntimeProfile::Minimal
    };
    compiled_runtime_bundle(profile, ApplicationBundle::empty())
}

/// [`try_default_runtime_bundle`] for callers with no way to report a failure.
///
/// # Panics
///
/// Panics if the compiled runtime archives fail validation against their matching profile.
#[cfg(feature = "beam-std")]
#[must_use]
pub fn default_runtime_bundle() -> RuntimeBundle {
    try_default_runtime_bundle()
        .expect("compiled runtime features must match their selected profile")
}

/// Run an assembled executable using the default runtime bundle.
#[cfg(all(feature = "cli", feature = "beam-std"))]
pub fn run_assembled() -> ExitCode {
    run()
}

/// Run the command-line application using the default runtime bundle.
#[cfg(all(feature = "cli", feature = "beam-std"))]
pub fn run() -> ExitCode {
    run_with_bundle_provider(RuntimeBundleProvider::LazyDefault(None))
}

/// Run an assembled executable with its explicit [`RuntimeBundle`].
#[cfg(all(feature = "cli", feature = "beam-std"))]
pub fn run_with_bundle(bundle: RuntimeBundle) -> ExitCode {
    run_with_bundle_provider(RuntimeBundleProvider::Supplied(bundle))
}

/// Run an assembled executable with its [`RuntimeBundle`] and `.rodata` [`PrevalidatedBootImage`].
#[cfg(all(feature = "cli", feature = "beam-std"))]
pub fn run_with_snapshot(
    bundle: RuntimeBundle,
    snapshot: &'static PrevalidatedBootImage,
) -> ExitCode {
    core_engine::register_static_boot_snapshot(snapshot);
    run_with_bundle(bundle)
}

/// Bind a profile to the runtime archives compiled into this executable.
///
/// # Errors
///
/// Returns a [`RuntimeBundleError`] when the selected profile, archive layout,
/// paths, or size bounds are rejected during bundle construction.
#[cfg(feature = "beam-std")]
pub fn compiled_runtime_bundle(
    profile: RuntimeProfile,
    applications: ApplicationBundle,
) -> Result<RuntimeBundle, RuntimeBundleError> {
    let otp = match profile {
        RuntimeProfile::Minimal => None,
        RuntimeProfile::Otp | RuntimeProfile::Elixir => crate::embedded_otp::embedded_otp(),
    };
    let elixir = (profile == RuntimeProfile::Elixir)
        .then(crate::embedded_elixir::embedded_elixir)
        .flatten();
    RuntimeBundle::from_archives(profile, otp, elixir, applications)
}

/// Dispatch a reserved internal helper or an Erlang/Elixir compatibility tool
/// selected solely by `argv[0]`.
///
/// Any other program name (or a non-UTF-8 `argv[0]` basename) returns `None`
/// without inspecting the remaining arguments or resolving `provider`.
#[cfg(feature = "beam-std")]
pub(crate) fn dispatch_program(provider: &mut RuntimeBundleProvider) -> Option<ExitCode> {
    dispatch_program_args(std::env::args_os(), provider)
}

#[cfg(feature = "beam-std")]
fn lossy_args(args: &[std::ffi::OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// The first of `args` that is not valid UTF-8. The pipe launchers carry their
/// arguments as text, and a path or command rewritten by lossy conversion
/// would name something else, so they refuse such an argument.
#[cfg(feature = "beam-std")]
fn first_non_utf8(args: &[std::ffi::OsString]) -> Option<&std::ffi::OsString> {
    args.iter().find(|arg| arg.to_str().is_none())
}

/// The diagnostic for [`first_non_utf8`], and the exit that follows it.
#[cfg(feature = "beam-std")]
fn refuse_non_utf8(program: &str, arg: &std::ffi::OsStr) -> ExitCode {
    eprintln!(
        "dreamvm: {program}: argument {arg:?} is not valid UTF-8, which this launcher cannot pass on"
    );
    ExitCode::from(EXIT_USAGE)
}

#[cfg(feature = "beam-std")]
fn dispatch_program_args(
    mut raw_args: impl Iterator<Item = std::ffi::OsString>,
    provider: &mut RuntimeBundleProvider,
) -> Option<ExitCode> {
    let argv0 = raw_args.next()?;
    let program = argv0_basename(&argv0)?;

    #[cfg(unix)]
    if matches!(
        program,
        pipe_to::SUPERVISOR_PROGRAM | pipe_to::PTY_EXEC_PROGRAM
    ) {
        let rest: Vec<std::ffi::OsString> = raw_args.collect();
        if let Some(arg) = first_non_utf8(&rest) {
            return Some(refuse_non_utf8(program, arg));
        }
        return pipe_to::run_reserved_program(program, &lossy_args(&rest));
    }

    if !dreamvm_host_runtime::DREAM_COMPAT_COMMANDS.contains(&program) {
        return None;
    }

    let native_args: Vec<std::ffi::OsString> = raw_args.collect();
    let user_args = lossy_args(&native_args);
    if let Some(exit) = compat_help::dispatch_for(program, &user_args) {
        return Some(exit);
    }

    initialize_runtime_support();
    if matches!(program, "run_erl" | "to_erl")
        && let Some(arg) = first_non_utf8(&native_args)
    {
        return Some(refuse_non_utf8(program, arg));
    }
    // `user_args` is a lossy rendering: a detached VM must not be started with
    // directories or arguments that name something else.
    if matches!(program, "elixir" | "elixirc" | "iex")
        && let Some(arg) = first_non_utf8(&native_args)
        && matches!(extract_pipe_to(&user_args), Ok(Some(_)))
    {
        return Some(refuse_non_utf8(program, arg));
    }
    if matches!(program, "elixir" | "elixirc" | "iex")
        && let Some(exit) = maybe_launch_pipe_to(program, &user_args)
    {
        return Some(exit);
    }
    let exit = match program {
        tool if OTP_SHIM_NAMES.contains(&tool) => {
            if is_otp_discovery_probe() {
                eprintln!(
                    "dreamvm: erl on PATH resolves to dreamvm itself; cannot use it for OTP discovery"
                );
                ExitCode::FAILURE
            } else {
                match provider.resolve() {
                    Ok(bundle) => {
                        daemon_cmd::run_as_erl_tool_with_bundle("erl", native_args, bundle, false)
                    }
                    Err(code) => code,
                }
            }
        }
        "erlc" | "escript" | "ct_run" | "dialyzer" | "typer" | "elixir" | "elixirc" | "iex"
        | "mix" => match provider.resolve() {
            Ok(bundle) => dispatch_named_erl_tool(program, user_args, &bundle),
            Err(code) => code,
        },
        #[cfg(unix)]
        "run_erl" => pipe_to::run_run_erl(&argv0, &user_args),
        #[cfg(unix)]
        "to_erl" => pipe_to::run_to_erl(&argv0, &user_args),
        #[cfg(not(unix))]
        "run_erl" | "to_erl" => {
            eprintln!("dreamvm: {program}: this compatibility command is only supported on Unix");
            ExitCode::FAILURE
        }
        "heart" => heart_cmd::run(&user_args),
        #[cfg(feature = "distribution")]
        "erl_call" => erl_call_cmd::run(&argv0.to_string_lossy(), &native_args),
        #[cfg(not(feature = "distribution"))]
        "erl_call" => {
            eprintln!("dreamvm: erl_call requires Cargo feature `distribution`");
            ExitCode::FAILURE
        }
        _ => unreachable!("compatibility command set and dispatcher must agree"),
    };
    Some(exit)
}

#[cfg(feature = "beam-std")]
fn dispatch_named_erl_tool(tool: &str, user_args: Vec<String>, bundle: &RuntimeBundle) -> ExitCode {
    let elixir_cli_startup = daemon_cmd::elixir_cli_startup_eligible(tool, &user_args);
    match tool {
        "erlc" => daemon_cmd::run_as_erl_tool_with_bundle(
            "erlc",
            erlc_erl_flags(user_args),
            bundle.clone(),
            elixir_cli_startup,
        ),
        "escript" => run_as_escript(user_args, bundle.clone()),
        "ct_run" => daemon_cmd::run_as_erl_tool_with_bundle(
            "ct_run",
            ct_run_erl_flags(user_args),
            bundle.without_elixir(),
            elixir_cli_startup,
        ),
        "dialyzer" => daemon_cmd::run_as_erl_tool_with_bundle(
            "dialyzer",
            dialyzer_erl_flags(user_args),
            bundle.clone(),
            elixir_cli_startup,
        ),
        "typer" => daemon_cmd::run_as_erl_tool_with_bundle(
            "typer",
            typer_erl_flags(user_args),
            bundle.clone(),
            elixir_cli_startup,
        ),
        "elixir" => {
            let flags = match try_elixir_erl_flags_for_bundle(user_args, bundle) {
                Ok(f) => f,
                Err(code) => return code,
            };
            daemon_cmd::run_as_erl_tool_with_bundle(
                "elixir",
                flags,
                bundle.clone(),
                elixir_cli_startup,
            )
        }
        "elixirc" => {
            let flags = match try_elixirc_erl_flags_for_bundle(user_args, bundle) {
                Ok(f) => f,
                Err(code) => return code,
            };
            daemon_cmd::run_as_erl_tool_with_bundle(
                "elixirc",
                flags,
                bundle.clone(),
                elixir_cli_startup,
            )
        }
        "iex" => {
            if std::path::Path::new("mix.exs").is_file() {
                core_engine::activate_implicit_mix_iex_if_registered();
            }
            let flags = match try_iex_erl_flags_for_bundle(user_args, bundle) {
                Ok(f) => f,
                Err(code) => return code,
            };
            daemon_cmd::run_as_erl_tool_with_bundle(
                "iex",
                flags,
                bundle.clone(),
                elixir_cli_startup,
            )
        }
        "mix" => {
            let flags = match try_mix_erl_flags_for_bundle(user_args, bundle) {
                Ok(f) => f,
                Err(code) => return code,
            };
            daemon_cmd::run_as_erl_tool_with_bundle(
                "mix",
                flags,
                bundle.clone(),
                elixir_cli_startup,
            )
        }
        _ => unreachable!("unsupported named erl tool: {tool}"),
    }
}

#[cfg(feature = "beam-std")]
fn initialize_runtime_support() {
    static LOG_BRIDGE: std::sync::Once = std::sync::Once::new();
    LOG_BRIDGE.call_once(|| {
        if dreamvm_host_runtime::logging::install_log_bridge(
            dreamvm_host_runtime::logging::DreamLogBridge::for_current_vm(),
        )
        .is_err()
        {
            tracing::debug!("leaving the existing process-global Rust logger installed");
        }
    });
}

/// Lazy or supplied [`RuntimeBundle`] provider shared by `dreamvm-runner` and `dreamvm-cli`.
#[cfg(feature = "beam-std")]
pub enum RuntimeBundleProvider {
    /// Pre-built bundle supplied by an assembled binary.
    Supplied(RuntimeBundle),
    /// Lazily constructed default bundle from embedded runtime archives.
    LazyDefault(Option<RuntimeBundle>),
}

#[cfg(feature = "beam-std")]
impl RuntimeBundleProvider {
    /// Resolves and clones the active [`RuntimeBundle`].
    ///
    /// # Errors
    ///
    /// Returns the [`RuntimeBundleError`] that rejected the compiled default
    /// bundle. A rejected bundle is not cached, so the next call tries again.
    pub fn try_resolve(&mut self) -> Result<RuntimeBundle, RuntimeBundleError> {
        match self {
            Self::Supplied(bundle) => Ok(bundle.clone()),
            Self::LazyDefault(slot) => lazy_bundle(slot, try_default_runtime_bundle),
        }
    }

    /// [`try_resolve`](Self::try_resolve) for a command that cannot start
    /// without a bundle. A rejected default bundle is reported with a one-line
    /// diagnostic and returned as the [`EXIT_INTERNAL`] status, the way every
    /// other startup failure ends, so the caller returns it through its own
    /// cleanup (such as [`with_tty_restore`]) instead of the process exiting
    /// from inside it.
    ///
    /// # Errors
    ///
    /// Returns the exit status to end the command with.
    pub fn resolve(&mut self) -> Result<RuntimeBundle, ExitCode> {
        self.try_resolve().map_err(|error| bundle_rejected(&error))
    }
}

/// Report a rejected compiled bundle and name the status it ends the command
/// with.
#[cfg(feature = "beam-std")]
pub fn bundle_rejected(error: &RuntimeBundleError) -> ExitCode {
    eprintln!("dreamvm: the runtime bundle compiled into this executable is invalid: {error}");
    ExitCode::from(EXIT_INTERNAL)
}

/// The bundle in `slot`, built by `build` on first use. A failed build leaves
/// the slot empty.
#[cfg(feature = "beam-std")]
fn lazy_bundle(
    slot: &mut Option<RuntimeBundle>,
    build: impl FnOnce() -> Result<RuntimeBundle, RuntimeBundleError>,
) -> Result<RuntimeBundle, RuntimeBundleError> {
    if let Some(bundle) = slot {
        return Ok(bundle.clone());
    }
    Ok(slot.insert(build()?).clone())
}

/// Restores terminal state on exit after running `f`.
#[cfg(feature = "beam-std")]
#[doc(hidden)]
pub fn with_tty_restore(f: impl FnOnce() -> ExitCode) -> ExitCode {
    let code = f();
    dreamvm_bif_stdlib::prim_tty::force_restore_tty();
    code
}

/// The `dreamvm` command line's entry, run before Clap parses arguments.
///
/// Runs the embedded toolchain program the executable's name selects, then
/// the command line's own early forms: namespaced tool help, the OTP discovery
/// probe, and a leading emulator flag, which runs `erl`, as OTP's `peer` and
/// `slave` expect when they start a node from a VM whose program name is this
/// executable's. Assembled executables share this entry.
///
/// Returns `Some(exit_code)` when handled early, or `None` when the caller should parse clap CLI args.
#[cfg(all(feature = "cli", feature = "beam-std"))]
#[doc(hidden)]
pub fn dispatch_cli(provider: &mut RuntimeBundleProvider) -> Option<ExitCode> {
    if let Err(msg) = observe_global_allocator() {
        eprintln!("{msg}");
        return Some(ExitCode::FAILURE);
    }

    if let Some(exit) = dispatch_program(provider) {
        return Some(exit);
    }

    let mut raw_args = std::env::args_os();
    let argv0 = raw_args.next();
    let native_args: Vec<std::ffi::OsString> = raw_args.collect();
    let args = lossy_args(&native_args);
    if is_otp_discovery_probe()
        && (is_emulator_self_exec(&args) || args.first().is_some_and(|a| a == "erl"))
    {
        eprintln!(
            "dreamvm: erl on PATH resolves to dreamvm itself; cannot use it for OTP discovery"
        );
        return Some(ExitCode::FAILURE);
    }

    if let Some(basename) = argv0.as_deref().and_then(argv0_basename)
        && let Some(exit) = compat_help::dispatch_for(basename, &args)
    {
        return Some(exit);
    }

    initialize_runtime_support();

    if is_emulator_self_exec(&args) {
        let bundle = match provider.resolve() {
            Ok(bundle) => bundle,
            Err(code) => return Some(code),
        };
        return Some(daemon_cmd::run_as_erl_tool_with_bundle(
            "erl",
            native_args,
            bundle,
            false,
        ));
    }

    None
}

/// Dispatches a parsed [`RunnerCommand`].
#[cfg(all(feature = "cli", feature = "beam-std"))]
pub fn dispatch_runner_command(
    command: RunnerCommand,
    provider: &mut RuntimeBundleProvider,
) -> ExitCode {
    match command {
        RunnerCommand::Run(args) => run_cmd::dispatch(args, provider),
        RunnerCommand::Config(args) => config_cmd::run(args),
        RunnerCommand::Inspect { what } => cmd_inspect(what),
        RunnerCommand::Daemon(args) => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            daemon_cmd::run_with_bundle(args.into_args(), bundle)
        }
        #[cfg(feature = "distribution")]
        RunnerCommand::Cluster(args) => cluster_cmd::run(args),
        RunnerCommand::Doctor(args) => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            doctor_cmd::run(args, &bundle)
        }
        RunnerCommand::Erl(args) => {
            let (args, launch_state) =
                match daemon_cmd::prepare_erl_tool_daemon_args("erl", args.into_args()) {
                    Ok(pair) => pair,
                    Err(code) => return code,
                };
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            daemon_cmd::run_with_bundle_and_launch_state(args, launch_state, bundle)
        }
        RunnerCommand::Erlc { args } => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("erlc", args, &bundle)
        }
        RunnerCommand::Escript { args } => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("escript", args, &bundle)
        }
        RunnerCommand::CtRun { args } => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("ct_run", args, &bundle)
        }
        RunnerCommand::Dialyzer { args } => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("dialyzer", args, &bundle)
        }
        RunnerCommand::Typer { args } => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("typer", args, &bundle)
        }
        RunnerCommand::Elixir { args } => {
            if let Some(exit) = maybe_launch_pipe_to("elixir", &args) {
                return exit;
            }
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("elixir", args, &bundle)
        }
        RunnerCommand::Elixirc { args } => {
            if let Some(exit) = maybe_launch_pipe_to("elixirc", &args) {
                return exit;
            }
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("elixirc", args, &bundle)
        }
        RunnerCommand::Iex { args } => {
            if let Some(exit) = maybe_launch_pipe_to("iex", &args) {
                return exit;
            }
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("iex", args, &bundle)
        }
        RunnerCommand::Mix { args } => {
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            dispatch_named_erl_tool("mix", args, &bundle)
        }
        RunnerCommand::Link(args) => link_cmd::run(&args),
    }
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn run_with_bundle_provider(mut provider: RuntimeBundleProvider) -> ExitCode {
    with_tty_restore(|| {
        if let Some(exit) = dispatch_cli(&mut provider) {
            return exit;
        }
        let cli = parse_runner_cli();
        dispatch_runner_command(cli.command, &mut provider)
    })
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
pub(crate) fn parse_mfa(mfa: &str) -> Result<(String, String, u32), String> {
    let colon_pos = mfa.find(':').ok_or_else(|| {
        format!("MFA {mfa:?}: missing ':' separator (expected module:function/arity)")
    })?;
    let module = &mfa[..colon_pos];
    let rest = &mfa[colon_pos + 1..];

    let slash_pos = rest
        .rfind('/')
        .ok_or_else(|| format!("MFA {mfa:?}: missing '/' separator (expected function/arity)"))?;
    let function = &rest[..slash_pos];
    let arity_str = &rest[slash_pos + 1..];

    if module.is_empty() {
        return Err(format!("MFA {mfa:?}: module name must not be empty"));
    }
    if function.is_empty() {
        return Err(format!("MFA {mfa:?}: function name must not be empty"));
    }

    let arity = arity_str
        .parse::<u8>()
        .map(u32::from)
        .map_err(|_| format!("MFA {mfa:?}: arity {arity_str:?} is not an integer from 0 to 255"))?;

    Ok((module.to_string(), function.to_string(), arity))
}

#[cfg(all(feature = "beam-std", any(feature = "cli", test)))]
fn parse_term_arg(input: &str) -> Result<erly_etf::Term, String> {
    use erly_etf::Term;
    enum Work<'a> {
        Parse(&'a str),
        Finish { tuple: bool, start: usize },
    }
    let resource_error = || "cannot allocate CLI argument parser storage".to_owned();
    let mut work = Vec::new();
    work.try_reserve(1).map_err(|_| resource_error())?;
    work.push(Work::Parse(input));
    let mut values = Vec::new();
    while let Some(item) = work.pop() {
        match item {
            Work::Finish { tuple, start } => {
                let mut elements = Vec::new();
                elements
                    .try_reserve_exact(values.len() - start)
                    .map_err(|_| resource_error())?;
                elements.extend(values.drain(start..));
                let value = if tuple {
                    Term::Tuple(elements)
                } else if elements.is_empty() {
                    Term::Nil
                } else {
                    Term::List {
                        elements,
                        tail: Box::new(Term::Nil),
                    }
                };
                values.try_reserve(1).map_err(|_| resource_error())?;
                values.push(value);
            }
            Work::Parse(source) => {
                let source = source.trim();
                let value = if let Some(integer) = parse_integer_arg(source)? {
                    integer
                } else if (source.starts_with('[') && source.ends_with(']'))
                    || (source.starts_with('{') && source.ends_with('}'))
                {
                    let elements = split_elements(&source[1..source.len() - 1])?;
                    work.try_reserve(elements.len().checked_add(1).ok_or_else(resource_error)?)
                        .map_err(|_| resource_error())?;
                    work.push(Work::Finish {
                        tuple: source.starts_with('{'),
                        start: values.len(),
                    });
                    for element in elements.into_iter().rev() {
                        work.push(Work::Parse(element));
                    }
                    continue;
                } else {
                    let unquoted;
                    let name = if source.starts_with('\'')
                        && source.ends_with('\'')
                        && source.len() >= 2
                    {
                        unquoted = unquote_atom(&source[1..source.len() - 1])?;
                        unquoted.as_str()
                    } else if source.chars().next().is_some_and(char::is_lowercase)
                        && source
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '_' || c == '@')
                    {
                        source
                    } else {
                        return Err(format!(
                            "cannot parse {source:?} as a Term; supported: integers, atoms, lists, tuples"
                        ));
                    };
                    Term::Atom(
                        erly_symbols::Atom::from_utf8(name.as_bytes())
                            .map_err(|error| format!("invalid atom {name:?}: {error}"))?,
                    )
                };
                values.try_reserve(1).map_err(|_| resource_error())?;
                values.push(value);
            }
        }
    }
    values
        .pop()
        .ok_or_else(|| "CLI argument parser produced no value".to_owned())
}

/// Parse an optionally signed decimal integer of any size, or `None` when
/// `source` is not one.
#[cfg(all(feature = "beam-std", any(feature = "cli", test)))]
fn parse_integer_arg(source: &str) -> Result<Option<erly_etf::Term>, String> {
    use erly_etf::{BigInt, Sign, Term};
    let (negative, digits) = match source.as_bytes().first() {
        Some(b'-') => (true, &source[1..]),
        Some(b'+') => (false, &source[1..]),
        _ => (false, source),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    if let Ok(number) = source.parse::<i64>() {
        return Ok(Some(if let Ok(byte) = u8::try_from(number) {
            Term::SmallInteger(byte)
        } else if let Ok(integer) = i32::try_from(number) {
            Term::Integer(integer)
        } else {
            big_term(number < 0, &number.unsigned_abs().to_le_bytes())
        }));
    }
    // Wider than i64: accumulate the little-endian magnitude one digit at a time.
    let mut magnitude: Vec<u8> = Vec::new();
    magnitude
        .try_reserve(digits.len() / 2 + 1)
        .map_err(|_| "cannot allocate CLI argument parser storage".to_owned())?;
    for digit in digits.bytes().map(|b| u16::from(b - b'0')) {
        let mut carry = digit;
        for byte in &mut magnitude {
            let value = u16::from(*byte) * 10 + carry;
            *byte = value as u8;
            carry = value >> 8;
        }
        if carry != 0 {
            magnitude.push(carry as u8);
        }
    }
    return Ok(Some(big_term(negative, &magnitude)));

    fn big_term(negative: bool, little_endian: &[u8]) -> Term {
        let mut digits = little_endian.to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt {
            sign: if negative {
                Sign::Negative
            } else {
                Sign::Positive
            },
            digits,
        })
    }
}

/// Decode the escapes of a single-quoted atom body: `\'` and `\\`.
#[cfg(all(feature = "beam-std", any(feature = "cli", test)))]
fn unquote_atom(inner: &str) -> Result<String, String> {
    let mut name = String::new();
    name.try_reserve(inner.len())
        .map_err(|_| "cannot allocate CLI argument parser storage".to_owned())?;
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            return Err(format!(
                "quoted atom '{inner}' has an unescaped quote; write \\' for a literal quote"
            ));
        }
        if ch != '\\' {
            name.push(ch);
            continue;
        }
        match chars.next() {
            Some(escaped @ ('\'' | '\\')) => name.push(escaped),
            Some(other) => {
                return Err(format!(
                    "unsupported escape `\\{other}` in quoted atom '{inner}'; only \\' and \\\\ are accepted"
                ));
            }
            None => return Err(format!("quoted atom '{inner}' ends with a lone backslash")),
        }
    }
    Ok(name)
}

#[cfg(all(feature = "beam-std", any(feature = "cli", test)))]
fn split_elements(source: &str) -> Result<Vec<&str>, String> {
    let mut elements = Vec::new();
    let mut depth = 0i64;
    let mut start = 0;
    let mut in_quote = false;
    let mut prev_backslash = false;
    for (index, ch) in source.char_indices() {
        if in_quote {
            if ch == '\'' && !prev_backslash {
                in_quote = false;
            }
            prev_backslash = ch == '\\' && !prev_backslash;
            continue;
        }
        match ch {
            '\'' => in_quote = true,
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth -= 1,
            ',' if depth == 0 => {
                elements
                    .try_reserve(1)
                    .map_err(|_| "cannot allocate CLI argument elements")?;
                elements.push(&source[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        prev_backslash = false;
    }
    elements
        .try_reserve(1)
        .map_err(|_| "cannot allocate CLI argument elements")?;
    elements.push(&source[start..]);
    if elements.len() == 1 && elements[0].trim().is_empty() {
        elements.clear();
    } else if elements.iter().any(|element| element.trim().is_empty()) {
        return Err(format!(
            "empty element in container argument `{}`",
            source.trim()
        ));
    }
    Ok(elements)
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn resolve_vm_config(
    manifest: Option<&Path>,
    config: Option<&Path>,
    profile: Option<&str>,
    log_level: Option<String>,
    slice_reductions: Option<String>,
) -> Result<dreamvm_host_runtime::config::VmConfig, String> {
    use dreamvm_host_runtime::config::{
        ManifestSearch, SlicePolicyConfig, SubcommandKind, UnifiedCliOverrides,
        UnifiedEnvOverrides, VmFlags, load_and_resolve_unified,
    };

    let cli = UnifiedCliOverrides {
        profile: profile.map(str::to_owned),
        manifest_path: manifest.map(Path::to_path_buf),
        config_path: config.map(Path::to_path_buf),
        log_level,
        slice_reductions: slice_reductions
            .as_deref()
            .map(SlicePolicyConfig::parse)
            .transpose()
            .map_err(|e| format!("--slice-reductions: {e}"))?,
        ..UnifiedCliOverrides::default()
    };
    let env = UnifiedEnvOverrides::from_process_env().map_err(|error| error.to_string())?;
    let loaded = load_and_resolve_unified(
        Path::new("."),
        ManifestSearch::StartDirOnly,
        SubcommandKind::Run,
        &cli,
        &env,
    )
    .map_err(|error| error.to_string())?;
    let cfg = loaded
        .resolved
        .to_vm_config(&loaded.dir, &VmFlags::default(), None);
    if let Some(raw_otp) = std::env::var_os("DREAMVM_OTP_ROOT").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(&raw_otp);
        if !p.is_dir() {
            return Err(format!(
                "DREAMVM_OTP_ROOT is set but is not a directory: {}",
                p.display()
            ));
        }
        if !dreamvm_host_runtime::toolchain_discovery::is_valid_otp_root(&p) {
            return Err(format!(
                "DREAMVM_OTP_ROOT is not a valid OTP installation root (missing lib/kernel-*/ebin and lib/stdlib-*/ebin): {}",
                p.display()
            ));
        }
    }
    if let Some(ref cfg_otp) = cfg.toolchain_otp_root
        && !dreamvm_host_runtime::toolchain_discovery::is_valid_otp_root(cfg_otp)
    {
        return Err(format!(
            "[toolchain] otp_root in dreamvm.toml is not a valid OTP installation root: {}",
            cfg_otp.display()
        ));
    }
    if dreamvm_host_runtime::logging::Threshold::from_atom_name(&cfg.logging.level).is_none() {
        return Err(format!(
            "log level must be one of emergency|alert|critical|error|warning|notice|info|debug|all|none, got {:?}",
            cfg.logging.level
        ));
    }

    Ok(cfg)
}

#[cfg(feature = "beam-std")]
pub(crate) fn logging_file_target(
    logging: &dreamvm_host_runtime::config::LoggingConfig,
) -> Option<dreamvm_host_runtime::logging::FileTarget> {
    logging
        .file
        .as_ref()
        .map(|path| dreamvm_host_runtime::logging::FileTarget {
            path: path.clone(),
            rotation: logging
                .rotation
                .map(|r| dreamvm_host_runtime::logging::Rotation {
                    max_no_bytes: r.max_no_bytes,
                    max_no_files: r.max_no_files,
                }),
        })
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn resolve_run_target(
    arg: &Path,
    module: &str,
    path: &dreamvm_core_code::CodePath,
) -> Option<(RunTarget, PathBuf)> {
    if arg.is_file() {
        return Some((RunTarget::File, arg.to_path_buf()));
    }
    // A path with directories names a file that is not there; only a bare
    // `name` or `name.beam` is looked up on the code path.
    let label = arg.to_str()?;
    if label.contains(std::path::is_separator) {
        return None;
    }
    let stripped = label.strip_suffix(".beam").unwrap_or(label);
    // A label that is the MFA's module is that module, dots and all.
    let order = if label == module {
        [label, stripped]
    } else {
        [stripped, label]
    };
    order
        .into_iter()
        .find_map(|name| resolve_run_module(name, path))
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn resolve_run_module(
    module_name: &str,
    path: &dreamvm_core_code::CodePath,
) -> Option<(RunTarget, PathBuf)> {
    let atom = erly_symbols::Atom::from_utf8(module_name.as_bytes()).ok()?;
    let resolved = path.which(&atom)?;
    Some((RunTarget::Module(atom), resolved))
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
pub(crate) enum RunTarget {
    File,
    Module(erly_symbols::Atom),
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
pub(crate) struct RunCodeSources {
    pub(crate) pa: Vec<PathBuf>,
    pub(crate) pz: Vec<PathBuf>,
    pub(crate) bundle: RuntimeBundle,
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn cmd_run(
    target: Option<PathBuf>,
    mfa: &str,
    raw_args: &[String],
    code_sources: RunCodeSources,
    manifest: Option<PathBuf>,
    config: Option<PathBuf>,
    profile: Option<String>,
    log_level: Option<String>,
    slice_reductions: Option<String>,
) -> ExitCode {
    let vm_config = match resolve_vm_config(
        manifest.as_deref(),
        config.as_deref(),
        profile.as_deref(),
        log_level,
        slice_reductions,
    ) {
        Ok(cfg) => cfg,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let (module, function, arity) = match parse_mfa(mfa) {
        Ok(triple) => triple,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let mut args = Vec::new();
    if args.try_reserve_exact(raw_args.len()).is_err() {
        eprintln!("error: cannot allocate CLI arguments");
        return ExitCode::from(EXIT_USAGE);
    }
    for raw in raw_args {
        match parse_term_arg(raw) {
            Ok(term) => args.push(term),
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    if u32::try_from(args.len()).ok() != Some(arity) {
        eprintln!(
            "error: MFA specifies arity {arity} but {} argument(s) provided",
            args.len()
        );
        return ExitCode::from(EXIT_USAGE);
    }

    {
        let format = if vm_config.logging.format.eq_ignore_ascii_case("json") {
            dreamvm_host_runtime::logging::Format::Json
        } else {
            dreamvm_host_runtime::logging::Format::Text
        };
        dreamvm_host_runtime::logging::init_with_target(
            format,
            &vm_config.logging.level,
            logging_file_target(&vm_config.logging),
        );
    }

    let boot_args = match daemon_cmd::run_boot_args(
        &code_sources.bundle,
        vm_config.toolchain_otp_root.as_deref(),
        &code_sources.pa,
        &vm_config.code_paths,
        &code_sources.pz,
    ) {
        Ok(boot_args) => boot_args,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(err.exit_code());
        }
    };
    let code_path = match daemon_cmd::run_code_path(
        &code_sources.bundle,
        vm_config.toolchain_otp_root.as_deref(),
        code_sources.pa,
        vm_config.code_paths.clone(),
        code_sources.pz,
    ) {
        Ok(code_path) => code_path,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(err.exit_code());
        }
    };

    let resolved_target = match &target {
        Some(path) => resolve_run_target(path, &module, &code_path),
        None => resolve_run_module(&module, &code_path),
    };
    let Some((run_target, resolved)) = resolved_target else {
        match &target {
            Some(path) if path.exists() => {
                eprintln!("error: not a .beam file: {}", path.display());
            }
            Some(path) => eprintln!(
                "error: {} is neither a file nor a module resolvable on the \
                 code path ({} dir(s) searched)",
                path.display(),
                code_path.len()
            ),
            None => eprintln!(
                "error: module `{module}` is not on the code path ({} dir(s) searched); \
                 add its ebin directory with --pa DIR",
                code_path.len()
            ),
        }
        return ExitCode::from(EXIT_LOAD_ERROR);
    };

    core_engine::run_cmd_on_core_vm(
        &run_target,
        &resolved,
        &module,
        &function,
        arity,
        &args,
        code_path,
        &vm_config,
        &code_sources.bundle,
        boot_args,
        core_engine::default_engine_mode(),
    )
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn cmd_inspect(what: InspectWhat) -> ExitCode {
    match what {
        InspectWhat::RustlerCompatibility { json } => {
            match rustler_compatibility::write_report(json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("error: {error}");
                    ExitCode::from(EXIT_INTERNAL)
                }
            }
        }
        InspectWhat::Chunks { beam_file } => cmd_inspect_chunks(beam_file),
        InspectWhat::Atoms { beam_file } => cmd_inspect_atoms(beam_file),
        InspectWhat::Ir { beam_file, mfa } => cmd_inspect_ir(beam_file, &mfa),
        InspectWhat::Crashdump(args) => crashdump_cmd::dispatch(args),
    }
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn read_beam_file(beam_file: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(beam_file).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("file not found: {}", beam_file.display())
        } else {
            format!("cannot read {}: {error}", beam_file.display())
        }
    })
}

/// Write an inspector's complete output to `out`, reporting a failed write
/// (a closed pipe, a full disk) as an error instead of panicking.
#[cfg(all(feature = "cli", feature = "beam-std"))]
fn write_checked(out: &mut impl std::io::Write, text: &str) -> std::io::Result<()> {
    out.write_all(text.as_bytes())?;
    out.flush()
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn print_report(text: &str) -> ExitCode {
    match write_checked(&mut std::io::stdout().lock(), text) {
        Ok(()) => ExitCode::from(EXIT_SUCCESS),
        Err(error) => {
            eprintln!("error: cannot write output: {error}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}

/// Summarize a parsed container from its chunks alone, so a file that is
/// structurally readable gets a summary even when it would not load.
#[cfg(all(feature = "cli", feature = "beam-std"))]
fn chunk_summary(parsed: &erly_beam::ParsedBeam<'_>) -> Result<String, String> {
    use std::fmt::Write as _;
    let table_error = |error: erly_beam::BeamError| error.to_string();
    let module = parsed.atoms().first().map_or("", |atom| atom.as_str());
    let code = parsed
        .chunk(b"Code")
        .and_then(|chunk| chunk.data.get(16..20).map(<[u8]>::to_vec))
        .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .map(u32::from_be_bytes)
        .ok_or("Code chunk has no function count")?;
    let mut out = String::new();
    let _ = writeln!(out, "Module: {module}");
    let _ = writeln!(
        out,
        "Atoms: {} atoms (AtU8/Atom chunk)",
        parsed.atoms().len()
    );
    let _ = writeln!(out, "Code: {code} functions");
    let _ = writeln!(
        out,
        "ExpT: {} exports",
        parsed.exports().map_err(table_error)?.len()
    );
    let _ = writeln!(
        out,
        "ImpT: {} imports",
        parsed.imports().map_err(table_error)?.len()
    );
    // An empty optional chunk counts as absent, as it does for loading.
    let present = |id: &[u8; 4]| parsed.chunk(id).is_some_and(|chunk| !chunk.data.is_empty());
    if present(b"LocT") {
        let locals = parsed.locals().map_err(table_error)?;
        let _ = writeln!(out, "LocT: {} locals", locals.len());
    }
    if present(b"LitT")
        && let Some(literals) = parsed.literals()
    {
        let literals = literals.map_err(table_error)?;
        let _ = writeln!(out, "LitT: {} literals", literals.len());
    }
    for (id, label) in [(b"Line", "Line"), (b"Attr", "Attr")] {
        if present(id) {
            let _ = writeln!(out, "{label}: present");
        }
    }
    let _ = write!(out, "MD5: ");
    for byte in parsed.module_md5() {
        let _ = write!(out, "{byte:02x}");
    }
    out.push('\n');
    Ok(out)
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn cmd_inspect_chunks(beam_file: PathBuf) -> ExitCode {
    let raw = match read_beam_file(&beam_file) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };
    let summary = erly_beam::ParsedBeam::parse(&raw)
        .map_err(|error| error.to_string())
        .and_then(|parsed| chunk_summary(&parsed));
    match summary {
        Ok(text) => print_report(&text),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
    }
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn cmd_inspect_atoms(beam_file: PathBuf) -> ExitCode {
    use std::fmt::Write as _;
    let raw = match read_beam_file(&beam_file) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };
    match erly_beam::ParsedBeam::parse(&raw) {
        Ok(parsed) => {
            if parsed.atom_encoding() == erly_beam::AtomEncoding::Latin1Obsolete {
                eprintln!("error: obsolete Latin-1 Atom chunk");
                return ExitCode::from(EXIT_LOAD_ERROR);
            }
            let mut out = String::new();
            for (i, atom) in parsed.atoms().iter().enumerate() {
                let _ = writeln!(out, "{}: {}", i + 1, atom.as_str());
            }
            print_report(&out)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
    }
}

#[cfg(all(feature = "cli", feature = "beam-std"))]
fn cmd_inspect_ir(beam_file: PathBuf, mfa: &str) -> ExitCode {
    use std::fmt::Write as _;
    let (module_name, function_name, arity) = match parse_mfa(mfa) {
        Ok(triple) => triple,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let raw = match read_beam_file(&beam_file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    let atoms = dreamvm_core_word::AtomTable::with_bootstrap();
    let module = match dreamvm_core_code::beam_loader::load_beam_module(&raw, &atoms) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e:?}");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    };

    let loaded_name = atoms.resolve(module.name_atom).unwrap_or_default();
    if loaded_name != module_name {
        eprintln!(
            "error: {} defines module `{loaded_name}`, not `{module_name}`",
            beam_file.display()
        );
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    let func = module.functions.iter().find(|f| {
        u32::from(f.arity) == arity
            && atoms
                .resolve(f.fun_atom)
                .is_some_and(|name| name == function_name)
    });

    let Some(func) = func else {
        eprintln!(
            "error: {module_name}:{function_name}/{arity} not found in {}",
            beam_file.display()
        );
        return ExitCode::from(EXIT_LOAD_ERROR);
    };

    let mut out = format!("{module_name}:{function_name}/{arity}:\n");

    let entry_offset = func.entry_pc as usize;
    let next_func_offset = module
        .functions
        .iter()
        .map(|f| f.func_info_pc.min(f.entry_pc) as usize)
        .filter(|&off| off > entry_offset)
        .min()
        .unwrap_or(module.insns.len());

    for (i, insn) in module.insns[entry_offset..next_func_offset]
        .iter()
        .enumerate()
    {
        let _ = writeln!(out, "  {:4}: {insn:?}", entry_offset + i);
    }

    print_report(&out)
}

#[cfg(all(test, feature = "beam-std"))]
mod unit_tests {
    use super::*;

    #[test]
    fn compiled_runtime_uses_raw_archives_for_the_selected_profile() {
        let profile = if cfg!(feature = "embedded-elixir") {
            RuntimeProfile::Elixir
        } else if cfg!(feature = "embedded-otp") {
            RuntimeProfile::Otp
        } else {
            RuntimeProfile::Minimal
        };
        let bundle = compiled_runtime_bundle(profile, ApplicationBundle::empty()).unwrap();
        assert_eq!(bundle.has_otp(), profile != RuntimeProfile::Minimal);

        let minimal =
            compiled_runtime_bundle(RuntimeProfile::Minimal, ApplicationBundle::empty()).unwrap();
        assert!(!minimal.has_otp());
        assert!(!minimal.has_elixir());
    }

    #[test]
    fn elixir_root_flags_carry_the_path_as_given() {
        let lib = Path::new("opt").join("elixir").join("lib");
        let ebin = lib.join("elixir").join("ebin");
        assert_eq!(
            elixir_root_flag_pair(&lib).unwrap(),
            [
                "-elixir_root",
                lib.to_str().unwrap(),
                "-pa",
                ebin.to_str().unwrap()
            ]
        );
    }

    /// The pipe launchers refuse an argument that is not valid UTF-8 rather
    /// than start a supervisor, or a VM, with a path rewritten to another name.
    #[cfg(unix)]
    #[test]
    fn pipe_launchers_refuse_arguments_that_are_not_utf8() {
        use std::os::unix::ffi::OsStringExt as _;
        let mut provider = RuntimeBundleProvider::LazyDefault(None);
        let bad = std::ffi::OsString::from_vec(b"/pipes/\xff/".to_vec());
        for program in ["run_erl", "to_erl", pipe_to::SUPERVISOR_PROGRAM] {
            let args = [std::ffi::OsString::from(program), bad.clone()];
            let exit = dispatch_program_args(args.into_iter(), &mut provider).unwrap();
            assert_eq!(
                format!("{exit:?}"),
                format!("{:?}", ExitCode::from(EXIT_USAGE))
            );
        }
        let args = ["iex", "--pipe-to"].map(std::ffi::OsString::from);
        let args = args.into_iter().chain([bad, "/logs".into()]);
        let exit = dispatch_program_args(args, &mut provider).unwrap();
        assert_eq!(
            format!("{exit:?}"),
            format!("{:?}", ExitCode::from(EXIT_USAGE))
        );
    }

    #[cfg(unix)]
    #[test]
    fn elixir_root_flags_refuse_a_path_they_cannot_carry() {
        use std::os::unix::ffi::OsStrExt as _;
        let lib = Path::new(std::ffi::OsStr::from_bytes(b"/opt/\xffelixir/lib"));
        let error = elixir_root_flag_pair(lib).unwrap_err();
        assert!(error.contains("not valid UTF-8"), "{error}");
    }

    #[test]
    fn argv0_basename_plain_name() {
        assert_eq!(argv0_basename(std::ffi::OsStr::new("erl")), Some("erl"));
    }

    #[test]
    fn argv0_basename_absolute_path() {
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new("/usr/local/bin/erl")),
            Some("erl")
        );
    }

    #[test]
    fn argv0_basename_relative_path() {
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new("../bin/erl")),
            Some("erl")
        );
    }

    #[cfg(unix)]
    #[test]
    fn argv0_basename_uses_unix_path_rules_and_preserves_suffixes() {
        use std::os::unix::ffi::OsStrExt as _;
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new("mix.dev")),
            Some("mix.dev")
        );
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new("/usr/local/bin/mix.dev")),
            Some("mix.dev")
        );
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new("erl.exe")),
            Some("erl.exe")
        );
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new(r"host\erl")),
            Some(r"host\erl")
        );
        assert_eq!(
            argv0_basename(std::ffi::OsStr::from_bytes(b"\xff/erl")),
            Some("erl")
        );
        assert_eq!(
            argv0_basename(std::ffi::OsStr::from_bytes(b"/bin/\xff")),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn argv0_basename_strips_exe_only_on_windows() {
        assert_eq!(argv0_basename(std::ffi::OsStr::new("erl.exe")), Some("erl"));
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new(r"C:\Program Files\DREAM\mix.exe")),
            Some("mix")
        );
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new("mix.dev")),
            Some("mix.dev")
        );
    }

    #[test]
    fn argv0_basename_dreamvm() {
        assert_eq!(
            argv0_basename(std::ffi::OsStr::new("dreamvm")),
            Some("dreamvm")
        );
    }

    #[test]
    fn is_otp_shim_name_erl() {
        assert!(OTP_SHIM_NAMES.contains(&"erl"));
    }

    #[test]
    fn iex_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"iex"));
    }

    #[test]
    fn elixir_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"elixir"));
    }

    #[test]
    fn is_not_otp_shim_name_dreamvm() {
        assert!(!OTP_SHIM_NAMES.contains(&"dreamvm"));
    }

    #[test]
    fn erlc_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"erlc"));
    }

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[cfg(feature = "cli")]
    #[test]
    fn peer_self_spawn_standard_io_routes() {
        assert!(is_emulator_self_exec(&v(&["-user", "peer"])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn peer_self_spawn_with_sname_routes() {
        assert!(is_emulator_self_exec(&v(&[
            "-sname", "peer42", "-user", "peer"
        ])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn peer_self_spawn_distribution_clause_routes() {
        assert!(is_emulator_self_exec(&v(&[
            "-name",
            "peer42@host",
            "-user",
            "peer",
            "-origin",
            "g2g...",
        ])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn slave_mk_cmd_vector_routes() {
        assert!(is_emulator_self_exec(&v(&[
            "-detached",
            "-noinput",
            "-master",
            "master@host",
            "-sname",
            "slave@host",
            "-s",
            "slave",
            "slave_start",
            "master@host",
            "slave_waiter_0",
        ])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn peer_self_spawn_leading_emulator_flag_routes() {
        assert!(is_emulator_self_exec(&v(&["+S1:1", "-user", "peer"])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn leading_emulator_flag_spellings_route() {
        for first in ["+S", "+P", "+K", "+A", "+t", "+MBas", "++S"] {
            assert!(
                is_emulator_self_exec(&v(&[first, "true"])),
                "{first} is an emulator flag and must route to the erl tool"
            );
        }
    }

    #[cfg(feature = "cli")]
    #[test]
    fn daemon_forward_compat_name_does_not_route() {
        assert!(!is_emulator_self_exec(&v(&[
            "daemon",
            "--name",
            "dream_explicit@127.0.0.1",
            "--",
            "-name",
            "dream_fromargs@127.0.0.1",
        ])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn ct_run_vector_does_not_route() {
        assert!(!is_emulator_self_exec(&v(&[
            "ct_run",
            "-sname",
            "ct",
            "-s",
            "ct_run",
            "script_start",
            "-s",
            "erlang",
            "halt",
        ])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn launcher_own_options_do_not_route() {
        for own in LAUNCHER_OWN_OPTIONS {
            assert!(
                !is_emulator_self_exec(&v(&[own])),
                "{own} belongs to the launcher's own CLI, not to the emulator"
            );
        }
    }

    #[cfg(feature = "cli")]
    #[test]
    fn elixir_user_flag_routes() {
        assert!(is_emulator_self_exec(&v(&["-user", "elixir", "+iex"])));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn empty_args_do_not_route() {
        assert!(!is_emulator_self_exec(&[]));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn a_leading_bare_word_stays_a_subcommand() {
        assert!(!is_emulator_self_exec(&v(&["daemon"])));
        assert!(!is_emulator_self_exec(&v(&["not_a_subcommand"])));
    }

    #[cfg(all(feature = "cli", feature = "distribution"))]
    fn parsed_cluster_probe_epmd(subcommand: &str) -> Option<String> {
        use clap::Parser as _;
        let cli = RunnerCli::try_parse_from([
            "dreamvm",
            "cluster",
            subcommand,
            "peer@127.0.0.1",
            "--name",
            "probe@127.0.0.1",
            "--cookie",
            "cookie",
            "--epmd-address",
            "127.0.0.1:54321",
        ])
        .expect("cluster probe args must parse");

        let RunnerCommand::Cluster(args) = cli.command else {
            panic!("expected cluster command");
        };
        match args.what {
            cluster_cmd::ClusterWhat::Ping(p)
            | cluster_cmd::ClusterWhat::Nodes(p)
            | cluster_cmd::ClusterWhat::Status(p) => p.dial.epmd_address,
            other => panic!("expected probe subcommand, got {other:?}"),
        }
    }

    #[cfg(all(feature = "cli", feature = "distribution"))]
    #[test]
    fn cluster_ping_accepts_epmd_address() {
        assert_eq!(
            parsed_cluster_probe_epmd("ping").as_deref(),
            Some("127.0.0.1:54321")
        );
    }

    #[cfg(all(feature = "cli", feature = "distribution"))]
    #[test]
    fn cluster_nodes_accepts_epmd_address() {
        assert_eq!(
            parsed_cluster_probe_epmd("nodes").as_deref(),
            Some("127.0.0.1:54321")
        );
    }

    #[cfg(all(feature = "cli", feature = "distribution"))]
    #[test]
    fn cluster_status_accepts_epmd_address() {
        assert_eq!(
            parsed_cluster_probe_epmd("status").as_deref(),
            Some("127.0.0.1:54321")
        );
    }

    #[test]
    fn erlc_erl_flags_carries_otp_prefix_then_user_args() {
        let flags = erlc_erl_flags(vec!["-o".into(), "out/".into(), "foo.erl".into()]);
        assert_eq!(
            flags,
            vec![
                "-noinput",
                "-mode",
                "minimal",
                "-boot",
                "no_dot_erlang",
                "-s",
                "erl_compile",
                "compile_cmdline",
                "-extra",
                "-o",
                "out/",
                "foo.erl",
            ]
        );
    }

    #[test]
    fn erlc_erl_flags_user_args_after_extra_unmangled() {
        let flags = erlc_erl_flags(vec!["+debug_info".into(), "-I".into(), "inc/".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["+debug_info", "-I", "inc/"]);
    }

    #[test]
    fn erlc_erl_flags_empty_user_args() {
        let flags = erlc_erl_flags(vec![]);
        assert_eq!(flags.last().map(String::as_str), Some("-extra"));
    }

    #[test]
    fn escript_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"escript"));
    }

    /// A script with no `%%!` line, so the launcher adds no VM options.
    fn plain_escript(dir: &tempfile::TempDir) -> String {
        let script = dir.path().join("hello.escript");
        std::fs::write(&script, "#!/usr/bin/env escript\nmain(_) -> ok.\n").unwrap();
        script.to_str().expect("temp path is UTF-8").to_owned()
    }

    #[test]
    fn escript_erl_flags_carries_otp_prefix_then_script_and_args() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = plain_escript(&dir);
        let flags = escript_erl_flags(&v(&[&script, "alpha", "beta"])).unwrap();
        assert_eq!(
            flags,
            vec![
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-run",
                "escript",
                "start",
                "-extra",
                script.as_str(),
                "alpha",
                "beta",
            ]
        );
    }

    #[test]
    fn escript_erl_flags_strips_pre_script_options() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = plain_escript(&dir);
        let flags = escript_erl_flags(&v(&["-s", "--emu", &script, "alpha"])).unwrap();
        let run = flags.iter().position(|f| f == "-run").unwrap();
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(
            &flags[run..extra],
            &["-run", "escript", "start", "s", "-emu"]
        );
        assert_eq!(&flags[extra + 1..], &[script.as_str(), "alpha"]);
    }

    #[test]
    fn split_escript_args_missing_when_only_options() {
        assert!(split_escript_args(&["-h".to_string()]).is_none());
    }

    #[test]
    fn escript_erl_flags_boots_no_dot_erlang_not_noinput() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flags = escript_erl_flags(&v(&[&plain_escript(&dir)])).unwrap();
        assert!(flags.contains(&"-noshell".to_string()));
        assert!(!flags.contains(&"-noinput".to_string()));
        let boot_pos = flags.iter().position(|f| f == "-boot").unwrap();
        assert_eq!(flags[boot_pos + 1], "no_dot_erlang");
    }

    /// The OTP launcher exits 1 before starting a VM when no script is named
    /// or the named script cannot be opened.
    #[test]
    fn escript_launcher_errors_exit_one_before_boot() {
        assert_eq!(escript_erl_flags(&[]), Err(ExitCode::FAILURE));
        assert_eq!(
            escript_erl_flags(&v(&["/no/such/file.escript", "arg"])),
            Err(ExitCode::FAILURE)
        );
    }

    #[test]
    fn parse_shebang_args_extracts_emu_args_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("a.escript");
        std::fs::write(
            &script,
            "#!/usr/bin/env escript\n%%!-escript main real_main +S3\nmain(_) -> ok.\n",
        )
        .unwrap();
        assert_eq!(
            parse_shebang_args(&script).unwrap(),
            vec!["-escript", "main", "real_main", "+S3"]
        );
    }

    #[test]
    fn parse_shebang_args_split_on_spaces_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("a.escript");
        std::fs::write(&script, "#!/usr/bin/env escript\n%%!  -a\tb\u{a0}c   d \n").unwrap();
        assert_eq!(
            parse_shebang_args(&script).unwrap(),
            vec!["-a\tb\u{a0}c", "d"]
        );
    }

    #[test]
    fn parse_shebang_args_follow_the_launcher_read_boundary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("a.escript");
        // A non-UTF-8 comment line does not hide the metadata line after it.
        std::fs::write(
            &script,
            b"#!/usr/bin/env escript\n%% caf\xe9\n%%! -env K v\n",
        )
        .unwrap();
        assert_eq!(parse_shebang_args(&script).unwrap(), vec!["-env", "K", "v"]);
        // A comment longer than one read buffer shifts the metadata line out of range.
        let mut long = b"#!/usr/bin/env escript\n%% ".to_vec();
        long.extend(std::iter::repeat_n(b'x', 1100));
        long.extend_from_slice(b"\n%%! -env K v\n");
        std::fs::write(&script, long).unwrap();
        assert!(parse_shebang_args(&script).unwrap().is_empty());
    }

    #[test]
    fn parse_shebang_args_none_when_no_emu_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("b.escript");
        std::fs::write(&script, "#!/usr/bin/env escript\nmain(_) -> ok.\n").unwrap();
        assert!(parse_shebang_args(&script).unwrap().is_empty());
    }

    #[test]
    fn parse_shebang_args_missing_file_is_an_open_error() {
        assert!(parse_shebang_args(std::path::Path::new("/no/such/file.escript")).is_err());
    }

    #[test]
    fn ct_run_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"ct_run"));
    }

    #[test]
    fn ct_run_erl_flags_default_sname_then_script_start_and_user_args() {
        let flags = ct_run_erl_flags(vec![
            "-dir".into(),
            "suites".into(),
            "-suite".into(),
            "trivial_SUITE".into(),
            "-no_auto_compile".into(),
        ]);
        assert_eq!(
            flags,
            vec![
                "-sname",
                "ct",
                "-s",
                "ct_run",
                "script_start",
                "-s",
                "erlang",
                "halt",
                "-dir",
                "suites",
                "-suite",
                "trivial_SUITE",
                "-no_auto_compile",
            ]
        );
    }

    #[test]
    fn ct_run_erl_flags_renames_config_to_ct_config() {
        let flags = ct_run_erl_flags(vec!["-config".into(), "test.cfg".into()]);
        let pos = flags.iter().position(|f| f == "-ct_config").unwrap();
        assert_eq!(flags[pos + 1], "test.cfg");
        assert!(!flags.iter().any(|f| f == "-config"));
    }

    #[test]
    fn ct_run_erl_flags_renames_decrypt_flags() {
        let flags = ct_run_erl_flags(vec![
            "-decrypt_key".into(),
            "secret".into(),
            "-decrypt_file".into(),
            "key.pem".into(),
        ]);
        let halt = flags.iter().rposition(|f| f == "halt").unwrap();
        assert_eq!(
            &flags[halt + 1..],
            &["-ct_decrypt_key", "secret", "-ct_decrypt_file", "key.pem"]
        );
    }

    #[test]
    fn ct_run_erl_flags_user_sname_overrides_default() {
        let flags = ct_run_erl_flags(vec![
            "-sname".into(),
            "myct".into(),
            "-suite".into(),
            "foo_SUITE".into(),
        ]);
        assert_eq!(&flags[0], "-sname");
        assert_eq!(&flags[1], "myct");
        assert_eq!(flags.iter().filter(|f| *f == "-sname").count(), 1);
        assert!(!flags.iter().any(|f| f == "ct"));
    }

    #[test]
    fn ct_run_erl_flags_user_name_overrides_default() {
        let flags = ct_run_erl_flags(vec!["-name".into(), "ct@host".into()]);
        assert_eq!(&flags[0], "-name");
        assert_eq!(&flags[1], "ct@host");
        assert!(!flags.iter().any(|f| f == "-sname"));
    }

    /// ct_run.c starts in short-name mode, and only `-name` leaves it: a later
    /// `-sname` replaces the node name but keeps the long-name mode.
    #[test]
    fn ct_run_erl_flags_name_mode_follows_ct_run_c() {
        let node = |args: &[&str]| {
            let flags = ct_run_erl_flags(args.iter().map(|a| (*a).to_owned()).collect());
            (flags[0].clone(), flags[1].clone())
        };
        let pair = |mode: &str, name: &str| (mode.to_owned(), name.to_owned());
        assert_eq!(node(&["-sname", "a", "-sname", "b"]), pair("-sname", "b"));
        assert_eq!(node(&["-name", "a", "-sname", "b"]), pair("-name", "b"));
        assert_eq!(node(&["-sname", "a", "-name", "b"]), pair("-name", "b"));
        assert_eq!(node(&["-name", "a", "-name", "b"]), pair("-name", "b"));
        // The name is taken from the tail after `-erl_args` too, and never forwarded.
        let flags = ct_run_erl_flags(
            ["-name", "a", "-erl_args", "-sname", "b"]
                .map(str::to_owned)
                .to_vec(),
        );
        assert_eq!(&flags[..2], ["-name", "b"]);
        assert_eq!(flags.iter().filter(|f| *f == "-sname").count(), 0);
    }

    #[test]
    fn ct_run_erl_flags_erl_args_marker_stops_translation() {
        let flags = ct_run_erl_flags(vec![
            "-suite".into(),
            "foo_SUITE".into(),
            "-erl_args".into(),
            "-config".into(),
            "emu.cfg".into(),
        ]);
        assert!(flags.iter().any(|f| f == "-ct_erl_args"));
        assert!(flags.iter().any(|f| f == "-config"));
        assert!(!flags.iter().any(|f| f == "-ct_config"));
    }

    #[test]
    fn ct_run_erl_flags_no_boot_no_dot_erlang() {
        let flags = ct_run_erl_flags(vec!["-suite".into(), "foo_SUITE".into()]);
        assert!(!flags.iter().any(|f| f == "-boot"));
    }

    #[test]
    fn ct_run_erl_flags_empty_user_args_still_boots_and_halts() {
        let flags = ct_run_erl_flags(vec![]);
        assert_eq!(
            flags,
            vec![
                "-sname",
                "ct",
                "-s",
                "ct_run",
                "script_start",
                "-s",
                "erlang",
                "halt",
            ]
        );
    }

    #[test]
    fn dialyzer_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"dialyzer"));
    }

    #[test]
    fn typer_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"typer"));
    }

    #[test]
    fn dialyzer_erl_flags_carries_otp_prefix_then_user_args() {
        let flags =
            dialyzer_erl_flags(vec!["--plt".into(), "dt.plt".into(), "subject.beam".into()]);
        assert_eq!(
            flags,
            vec![
                "-noinput",
                "-boot",
                "no_dot_erlang",
                "-run",
                "dialyzer",
                "plain_cl",
                "-extra",
                "--plt",
                "dt.plt",
                "subject.beam",
            ]
        );
    }

    #[test]
    fn typer_erl_flags_carries_otp_prefix_then_user_args() {
        let flags = typer_erl_flags(vec!["mod.erl".into()]);
        assert_eq!(
            flags,
            vec![
                "-noinput",
                "-boot",
                "no_dot_erlang",
                "-run",
                "typer",
                "start",
                "-extra",
                "mod.erl",
            ]
        );
    }

    #[test]
    fn dialyzer_shell_flag_drops_noinput_and_is_consumed() {
        let flags = dialyzer_erl_flags(vec!["--shell".into(), "subject.beam".into()]);
        assert!(!flags.contains(&"-noinput".to_string()));
        assert!(!flags.contains(&"--shell".to_string()));
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["subject.beam"]);
    }

    #[test]
    fn typer_shell_flag_drops_noinput_and_is_consumed() {
        let flags = typer_erl_flags(vec!["--shell".into(), "mod.erl".into()]);
        assert!(!flags.contains(&"-noinput".to_string()));
        assert!(!flags.contains(&"--shell".to_string()));
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["mod.erl"]);
    }

    #[test]
    fn dialyzer_erl_flags_boots_no_dot_erlang() {
        let flags = dialyzer_erl_flags(vec!["subject.beam".into()]);
        let boot_pos = flags.iter().position(|f| f == "-boot").unwrap();
        assert_eq!(flags[boot_pos + 1], "no_dot_erlang");
    }

    #[test]
    fn dialyzer_erl_flags_user_args_after_extra_unmangled() {
        let flags =
            dialyzer_erl_flags(vec!["--build_plt".into(), "--apps".into(), "stdlib".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["--build_plt", "--apps", "stdlib"]);
    }

    #[test]
    fn dialyzer_erl_flags_empty_user_args() {
        let flags = dialyzer_erl_flags(vec![]);
        assert_eq!(flags.last().map(String::as_str), Some("-extra"));
    }

    #[test]
    fn elixir_root_lib_keeps_the_bin_dotdot_lib_shape() {
        let lib = elixir_root_lib(Path::new("/opt/elixir"));
        assert_eq!(lib, Path::new("/opt/elixir/bin/../lib"));
        assert_ne!(lib, Path::new("/opt/elixir/lib"));
    }

    #[test]
    fn embedded_elixir_lib_has_the_on_disk_launcher_shape() {
        assert_eq!(
            elixir_root_lib(Path::new(dreamvm_core_code::EMBEDDED_ELIXIR_ROOT)),
            Path::new(dreamvm_core_code::EMBEDDED_ELIXIR_LIB)
        );
    }

    #[test]
    fn elixir_erl_flags_head_is_noshell_no_dot_erlang_boot() {
        let flags = elixir_erl_flags(vec!["-e".into(), "IO.puts(:ok)".into()]);
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
    }

    /// Only meaningful where an Elixir archive is compiled in: the positive
    /// control proves there is a root that could leak.
    #[test]
    #[cfg(feature = "embedded-elixir")]
    fn explicit_minimal_bundle_never_emits_the_compiled_elixir_root() {
        assert!(crate::embedded_elixir::embedded_elixir().is_some());
        let flags = elixir_erl_flags_for_bundle(
            vec!["-e".into(), "IO.puts(:should_not_run)".into()],
            &RuntimeBundle::minimal(ApplicationBundle::empty()),
        );
        assert!(
            flags
                .iter()
                .all(|flag| !flag.contains(dreamvm_core_code::EMBEDDED_ELIXIR_ROOT)),
            "minimal launcher leaked the compiled Elixir archive: {flags:?}"
        );
    }

    #[test]
    fn elixir_erl_flags_dispatches_start_cli() {
        let flags = elixir_erl_flags(vec![]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra - 3..extra], &["-s", "elixir", "start_cli"]);
    }

    #[test]
    fn elixir_erl_flags_user_args_after_extra_unmangled() {
        let flags = elixir_erl_flags(vec!["-e".into(), "IO.puts(:ok)".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["-e", "IO.puts(:ok)"]);
    }

    #[test]
    fn pipe_to_is_extracted_only_from_the_elixir_launcher_prefix() {
        let args = v(&[
            "--name",
            "node@host",
            "--pipe-to",
            "/pipes",
            "/logs",
            "-e",
            "IO.puts(:ok)",
        ]);
        assert_eq!(
            extract_pipe_to(&args).unwrap(),
            Some(PipeToRequest {
                pipe_dir: PathBuf::from("/pipes"),
                log_dir: PathBuf::from("/logs"),
                child_args: v(&["--name", "node@host", "-e", "IO.puts(:ok)"]),
            })
        );

        let script_args = v(&["script.exs", "--pipe-to", "/pipes", "/logs"]);
        assert_eq!(extract_pipe_to(&script_args).unwrap(), None);
        let task_args = v(&["-S", "mix", "--pipe-to", "/pipes", "/logs"]);
        assert_eq!(extract_pipe_to(&task_args).unwrap(), None);
    }

    #[test]
    fn last_pipe_to_request_wins_and_all_launcher_occurrences_are_removed() {
        let args = v(&[
            "--pipe-to",
            "/old-pipes",
            "/old-logs",
            "--pipe-to",
            "/pipes",
            "/logs",
            "--no-halt",
        ]);
        let request = extract_pipe_to(&args).unwrap().unwrap();
        assert_eq!(request.pipe_dir, Path::new("/pipes"));
        assert_eq!(request.log_dir, Path::new("/logs"));
        assert_eq!(request.child_args, v(&["--no-halt"]));
    }

    #[test]
    fn pipe_to_directory_operands_cannot_be_switches() {
        assert_eq!(
            extract_pipe_to(&v(&["--pipe-to", "--bad", "/logs"])),
            Err("--pipe-to PIPEDIR cannot be a switch")
        );
        assert_eq!(
            extract_pipe_to(&v(&["--pipe-to", "/pipes", "--bad"])),
            Err("--pipe-to LOGDIR cannot be a switch")
        );
    }

    #[test]
    fn elixirc_erl_flags_prepends_elixirc_mode_word_after_extra() {
        let flags = elixirc_erl_flags(vec!["-o".into(), "ebin".into(), "foo.ex".into()]);
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra - 3..extra], &["-s", "elixir", "start_cli"]);
        assert_eq!(&flags[extra + 1..], &["+elixirc", "-o", "ebin", "foo.ex"]);
    }

    #[test]
    fn elixirc_erl_flags_is_elixir_flags_with_elixirc_prepended() {
        let args = vec!["-o".into(), "ebin".into(), "foo.ex".into()];
        let via_elixirc = elixirc_erl_flags(args.clone());
        let mut elixir_args = vec!["+elixirc".to_string()];
        elixir_args.extend(args);
        let via_elixir = elixir_erl_flags(elixir_args);
        assert_eq!(via_elixirc, via_elixir);
    }

    #[test]
    fn iex_erl_flags_uses_user_elixir_not_start_cli() {
        let flags = iex_erl_flags(vec![]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        // Exactly one `-user` reaches init, and it selects `elixir`.
        let users: Vec<&[String]> = flags[..extra]
            .windows(2)
            .filter(|w| w[0] == "-user")
            .collect();
        assert_eq!(users, [["-user", "elixir"]]);
        assert!(!flags.windows(3).any(|w| w == ["-s", "elixir", "start_cli"]));
        assert_eq!(&flags[extra + 1..extra + 3], &["--no-halt", "+iex"]);
    }

    #[test]
    fn iex_erl_flags_head_is_noshell_no_dot_erlang_boot() {
        let flags = iex_erl_flags(vec![]);
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
    }

    #[test]
    fn mix_is_not_a_passthrough_shim_name() {
        assert!(!OTP_SHIM_NAMES.contains(&"mix"));
    }

    #[test]
    fn mix_erl_flags_head_is_noshell_no_dot_erlang_boot() {
        let flags = mix_erl_flags(vec!["test".into()]);
        assert_eq!(flags[0], "-noshell");
        assert_eq!(flags[1], "-boot");
        assert_eq!(flags[2], "no_dot_erlang");
    }

    #[test]
    fn mix_erl_flags_dispatches_start_cli() {
        let flags = mix_erl_flags(vec![]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra - 3..extra], &["-s", "elixir", "start_cli"]);
    }

    #[test]
    fn mix_erl_flags_injects_mix_cli_before_user_args() {
        let flags = mix_erl_flags(vec!["test".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(
            &flags[extra + 1..extra + 4],
            &["-e", "Mix.CLI.main()", "--"]
        );
        assert_eq!(flags[extra + 4], "test");
    }

    #[test]
    fn mix_erl_flags_user_args_forwarded_verbatim() {
        let flags = mix_erl_flags(vec!["deps.get".into(), "--force".into()]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(
            &flags[extra + 1..],
            &["-e", "Mix.CLI.main()", "--", "deps.get", "--force"]
        );
    }

    #[test]
    fn mix_erl_flags_empty_user_args() {
        let flags = mix_erl_flags(vec![]);
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        assert_eq!(&flags[extra + 1..], &["-e", "Mix.CLI.main()", "--"]);
    }

    #[test]
    fn mix_erl_flags_matches_elixir_eval_of_mix_cli() {
        let user_args = vec!["compile".to_string(), "--warnings-as-errors".to_string()];
        let via_mix = mix_erl_flags(user_args.clone());
        let mut elixir_args = vec![
            "-e".to_string(),
            "Mix.CLI.main()".to_string(),
            "--".to_string(),
        ];
        elixir_args.extend(user_args);
        let via_elixir = elixir_erl_flags(elixir_args);
        assert_eq!(via_mix, via_elixir);
    }

    /// The user-derived `erl` flags: the tokens between the launcher's dispatch
    /// (`-s elixir start_cli`, or `iex`'s `-user elixir`) and `-extra`. The
    /// fixed head before the dispatch is covered by the `*_head_is_*` tests;
    /// this projection only asserts that the dispatch is not repeated.
    fn erl_pre_of(flags: &[String]) -> Vec<String> {
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        let head = &flags[..extra];
        let start_cli = |w: &[String]| w == ["-s", "elixir", "start_cli"];
        assert!(
            head.windows(3).filter(|w| start_cli(w)).count() <= 1,
            "repeated start_cli dispatch: {flags:?}"
        );
        let dispatch = head.windows(3).position(start_cli);
        let start = match dispatch {
            Some(p) => p + 3,
            None => head
                .windows(2)
                .position(|w| w == ["-user", "elixir"])
                .map(|p| p + 2)
                .unwrap_or(0),
        };
        flags[start..extra].to_vec()
    }

    fn elixir_post_of(flags: &[String]) -> Vec<String> {
        let extra = flags.iter().position(|f| f == "-extra").unwrap();
        flags[extra + 1..].to_vec()
    }

    #[test]
    fn elixir_name_cookie_translate_to_erl_flags_before_extra() {
        let flags = elixir_erl_flags(vec![
            "--name".into(),
            "x@127.0.0.1".into(),
            "--cookie".into(),
            "ck".into(),
            "-e".into(),
            "code".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec!["-name", "x@127.0.0.1", "-setcookie", "ck"]
        );
        assert_eq!(elixir_post_of(&flags), vec!["-e", "code"]);
    }

    #[test]
    fn elixir_sname_translates_and_strips_one_dash() {
        let flags = elixir_erl_flags(vec![
            "--sname".into(),
            "bar".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(erl_pre_of(&flags), vec!["-sname", "bar"]);
        assert_eq!(elixir_post_of(&flags), vec!["-e", "x"]);
    }

    #[test]
    fn elixir_erl_passthrough_precedes_erl_set_bucket() {
        let flags = elixir_erl_flags(vec![
            "--name".into(),
            "x@h".into(),
            "--erl".into(),
            "-proto_dist inet_tcp".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec!["-proto_dist", "inet_tcp", "-name", "x@h"]
        );
    }

    #[test]
    fn elixir_hidden_vmargs_erlconfig_boot_translate() {
        let flags = elixir_erl_flags(vec![
            "--hidden".into(),
            "--vm-args".into(),
            "vm.args".into(),
            "--erl-config".into(),
            "sys.config".into(),
            "--boot".into(),
            "myboot".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec![
                "-hidden",
                "-args_file",
                "vm.args",
                "-config",
                "sys.config",
                "-boot",
                "myboot"
            ]
        );
        assert_eq!(elixir_post_of(&flags), vec!["-e", "x"]);
    }

    #[test]
    fn elixir_boot_var_translates_with_two_operands() {
        let flags = elixir_erl_flags(vec![
            "--boot-var".into(),
            "FOO".into(),
            "/bar".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(erl_pre_of(&flags), vec!["-boot_var", "FOO", "/bar"]);
    }

    #[test]
    fn elixir_logger_reports_translate_only_for_bool() {
        let flags = elixir_erl_flags(vec![
            "--logger-otp-reports".into(),
            "true".into(),
            "--logger-sasl-reports".into(),
            "false".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert_eq!(
            erl_pre_of(&flags),
            vec![
                "-logger",
                "handle_otp_reports",
                "true",
                "-logger",
                "handle_sasl_reports",
                "false"
            ]
        );
        let flags2 = elixir_erl_flags(vec![
            "--logger-otp-reports".into(),
            "maybe".into(),
            "-e".into(),
            "x".into(),
        ]);
        assert!(erl_pre_of(&flags2).is_empty());
    }

    #[test]
    fn elixir_pa_pz_stay_after_extra_not_erl_flags() {
        let flags = elixir_erl_flags(vec![
            "-pa".into(),
            "/p1".into(),
            "-pz".into(),
            "/p2".into(),
            "script.exs".into(),
        ]);
        assert!(erl_pre_of(&flags).is_empty());
        assert_eq!(
            elixir_post_of(&flags),
            vec!["-pa", "/p1", "-pz", "/p2", "script.exs"]
        );
    }

    #[test]
    fn elixir_positional_first_keeps_trailing_flags_after_extra() {
        let flags = elixir_erl_flags(vec!["foo.exs".into(), "--name".into(), "x".into()]);
        assert!(erl_pre_of(&flags).is_empty());
        assert_eq!(elixir_post_of(&flags), vec!["foo.exs", "--name", "x"]);
    }

    #[test]
    fn elixir_user_boot_suppresses_default_no_dot_erlang() {
        let flags = elixir_erl_flags(vec![
            "--boot".into(),
            "myboot".into(),
            "-e".into(),
            "x".into(),
        ]);
        let boots: Vec<&String> = flags
            .iter()
            .enumerate()
            .filter(|(i, f)| *f == "-boot" && i + 1 < flags.len())
            .map(|(i, _)| &flags[i + 1])
            .collect();
        assert_eq!(boots, vec!["myboot"]);
        assert!(!flags.iter().any(|f| f == "no_dot_erlang"));
    }

    #[test]
    fn elixir_erl_boot_also_suppresses_default_no_dot_erlang() {
        let flags = elixir_erl_flags(vec![
            "--erl".into(),
            "-boot mystart".into(),
            "-e".into(),
            "x".into(),
        ]);
        let boots: Vec<&String> = flags
            .windows(2)
            .filter(|w| w[0] == "-boot")
            .map(|w| &w[1])
            .collect();
        assert_eq!(boots, vec!["mystart"]);
        assert!(!flags.iter().any(|f| f == "no_dot_erlang"));
    }

    #[test]
    fn iex_sname_translates_before_extra_keeps_iex_tail() {
        let flags = iex_erl_flags(vec![
            "--sname".into(),
            "x".into(),
            "--cookie".into(),
            "ck".into(),
            "-S".into(),
            "mix".into(),
        ]);
        assert!(!flags.windows(3).any(|w| w == ["-s", "elixir", "start_cli"]));
        assert!(flags.windows(2).any(|w| w == ["-user", "elixir"]));
        assert_eq!(erl_pre_of(&flags), vec!["-sname", "x", "-setcookie", "ck"]);
        assert_eq!(
            elixir_post_of(&flags),
            vec!["--no-halt", "+iex", "-e", "Mix.CLI.main()", "--"]
        );
    }

    #[test]
    fn elixir_s_mix_rewrites_to_the_mix_cli_entry_point() {
        let flags = elixir_erl_flags(vec![
            "--name".into(),
            "build@host".into(),
            "-S".into(),
            "mix".into(),
            "test".into(),
            "--trace".into(),
        ]);

        assert_eq!(erl_pre_of(&flags), vec!["-name", "build@host"]);
        assert_eq!(
            elixir_post_of(&flags),
            vec!["-e", "Mix.CLI.main()", "--", "test", "--trace"]
        );
    }

    #[test]
    fn elixir_s_only_rewrites_the_bare_mix_launcher() {
        let other_script = elixir_erl_flags(vec!["-S".into(), "project_tool".into(), "arg".into()]);
        assert_eq!(
            elixir_post_of(&other_script),
            vec!["-S", "project_tool", "arg"]
        );

        let qualified_mix =
            elixir_erl_flags(vec!["-S".into(), "/opt/tools/mix".into(), "arg".into()]);
        assert_eq!(
            elixir_post_of(&qualified_mix),
            vec!["-S", "/opt/tools/mix", "arg"]
        );

        let after_separator =
            elixir_erl_flags(vec!["--".into(), "-S".into(), "mix".into(), "arg".into()]);
        assert_eq!(
            elixir_post_of(&after_separator),
            vec!["--", "-S", "mix", "arg"]
        );

        let script_argument = elixir_erl_flags(vec![
            "program.exs".into(),
            "-S".into(),
            "mix".into(),
            "arg".into(),
        ]);
        assert_eq!(
            elixir_post_of(&script_argument),
            vec!["program.exs", "-S", "mix", "arg"]
        );
    }

    #[test]
    fn mix_arguments_are_not_reparsed_as_elixir_launcher_flags() {
        let flags = mix_erl_flags(vec!["--name".into(), "x".into(), "compile".into()]);
        assert!(erl_pre_of(&flags).is_empty());
        assert_eq!(
            elixir_post_of(&flags),
            vec!["-e", "Mix.CLI.main()", "--", "--name", "x", "compile"]
        );

        let flags2 = elixir_erl_flags(vec![
            "--name".into(),
            "foo@h".into(),
            "-S".into(),
            "mix".into(),
            "compile".into(),
        ]);
        assert_eq!(erl_pre_of(&flags2), vec!["-name", "foo@h"]);
        assert_eq!(
            elixir_post_of(&flags2),
            vec!["-e", "Mix.CLI.main()", "--", "compile"]
        );
    }

    #[test]
    fn elixirc_name_translates_keeps_elixirc_mode_word() {
        let flags = elixirc_erl_flags(vec!["--name".into(), "x@h".into(), "foo.ex".into()]);
        assert_eq!(erl_pre_of(&flags), vec!["-name", "x@h"]);
        assert_eq!(elixir_post_of(&flags), vec!["+elixirc", "foo.ex"]);
    }

    use erly_etf::Term;

    fn parse_one(s: &str) -> Result<Term, String> {
        parse_term_arg(s)
    }

    /// An underscore or capital starts a variable in Erlang, so a bare word
    /// beginning with one is not an atom (quote it to make one).
    #[test]
    fn parse_bare_variable_shaped_words_are_not_atoms() {
        for word in ["_", "_ignored", "Name", "Ok"] {
            assert!(parse_one(word).is_err(), "{word}");
        }
        assert!(parse_one("ok_name@host").is_ok());
        assert_eq!(
            parse_one("'_ignored'").unwrap(),
            Term::Atom(erly_symbols::Atom::from_utf8(b"_ignored").unwrap())
        );
    }

    #[test]
    fn parse_integer_positive() {
        let t = parse_one("42").unwrap();
        assert_eq!(t, Term::SmallInteger(42));
    }

    #[test]
    fn parse_integer_negative() {
        let t = parse_one("-1").unwrap();
        assert_eq!(t, Term::Integer(-1));
    }

    #[test]
    fn parse_integer_zero() {
        let t = parse_one("0").unwrap();
        assert_eq!(t, Term::SmallInteger(0));
    }

    #[test]
    fn parse_nil() {
        let t = parse_one("[]").unwrap();
        assert_eq!(t, Term::Nil);
    }

    #[test]
    fn parse_list_of_integers() {
        let t = parse_one("[1,2,3]").unwrap();
        let expected = Term::List {
            elements: vec![
                Term::SmallInteger(1),
                Term::SmallInteger(2),
                Term::SmallInteger(3),
            ],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_empty_tuple() {
        let t = parse_one("{}").unwrap();
        assert_eq!(t, Term::Tuple(Vec::new()));
    }

    #[test]
    fn parse_tuple_with_elements() {
        let t = parse_one("{1,2}").unwrap();
        assert_eq!(
            t,
            Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)])
        );
    }

    #[test]
    fn parse_tuple_with_quoted_atom_containing_comma() {
        let t = parse_term_arg("{'a,b'}").unwrap();
        let expected_atom = erly_symbols::Atom::from_utf8(b"a,b").unwrap();
        assert_eq!(t, Term::Tuple(vec![Term::Atom(expected_atom)]));
    }

    #[test]
    fn parse_list_with_quoted_atom_containing_comma() {
        let t = parse_term_arg("['a,b', ok]").unwrap();
        let expected = Term::List {
            elements: vec![
                Term::Atom(erly_symbols::Atom::from_utf8(b"a,b").unwrap()),
                Term::Atom(erly_symbols::Atom::known("ok")),
            ],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_integer_wider_than_i64_is_a_bignum() {
        let big = |sign, digits: &[u8]| {
            Term::BigInt(erly_etf::BigInt {
                sign,
                digits: digits.to_vec(),
            })
        };
        assert_eq!(
            parse_one("18446744073709551616").unwrap(),
            big(erly_etf::Sign::Positive, &[0, 0, 0, 0, 0, 0, 0, 0, 1])
        );
        assert_eq!(
            parse_one("-18446744073709551616").unwrap(),
            big(erly_etf::Sign::Negative, &[0, 0, 0, 0, 0, 0, 0, 0, 1])
        );
        assert_eq!(
            parse_one("0000000000000000000000000000000000007").unwrap(),
            Term::SmallInteger(7)
        );
    }

    #[test]
    fn quoted_atoms_decode_their_escapes() {
        let atom = |name: &str| Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap());
        assert_eq!(parse_one(r"'it\'s'").unwrap(), atom("it's"));
        assert_eq!(parse_one(r"'a\\b'").unwrap(), atom("a\\b"));
        assert!(parse_one(r"'a\nb'").is_err());
        assert!(parse_one("'a'b'").is_err());
        assert!(parse_one(r"'a\'").is_err());
    }

    #[test]
    fn containers_reject_empty_elements_but_accept_blank_interiors() {
        for bad in ["[1,]", "[,1]", "[1,,2]", "{a,}", "[,]"] {
            assert!(parse_one(bad).is_err(), "{bad} must be rejected");
        }
        assert_eq!(parse_one("[ ]").unwrap(), Term::Nil);
        assert_eq!(parse_one("{ }").unwrap(), Term::Tuple(Vec::new()));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn parse_mfa_rejects_arity_beyond_255() {
        assert_eq!(parse_mfa("m:f/255").unwrap().2, 255);
        assert!(parse_mfa("m:f/256").is_err());
    }

    #[cfg(feature = "cli")]
    #[test]
    fn run_target_keeps_dotted_module_names_and_explicit_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("my.mod.beam"), b"").unwrap();
        std::fs::write(dir.path().join("probe.beam.beam"), b"").unwrap();
        std::fs::write(dir.path().join("plain.beam"), b"").unwrap();
        let path = dreamvm_core_code::CodePath::from_sources(&dreamvm_core_code::CodePathSources {
            pa: vec![dir.path().to_path_buf()],
            ..Default::default()
        });
        let resolves = |arg: &str, module: &str| {
            matches!(
                resolve_run_target(Path::new(arg), module, &path),
                Some((RunTarget::Module(_), _))
            )
        };
        assert!(resolves("my.mod", "my.mod"));
        assert!(resolves("my.mod.beam", "my.mod"));
        assert!(resolves("probe.beam", "probe.beam"));
        assert!(resolves("plain.beam", "plain"));
        assert!(resolve_run_target(Path::new("nowhere/my.mod.beam"), "my.mod", &path).is_none());
        assert!(resolve_run_target(Path::new("plain/"), "plain", &path).is_none());
    }

    #[cfg(feature = "cli")]
    #[test]
    fn parse_mfa_valid() {
        let (m, f, a) = parse_mfa("factorial:fact/1").unwrap();
        assert_eq!(m, "factorial");
        assert_eq!(f, "fact");
        assert_eq!(a, 1);
    }

    #[cfg(feature = "cli")]
    #[test]
    fn parse_mfa_missing_colon() {
        assert!(parse_mfa("factorialfact/1").is_err());
    }

    #[cfg(feature = "cli")]
    #[test]
    fn parse_mfa_missing_slash() {
        assert!(parse_mfa("factorial:fact").is_err());
    }

    #[cfg(feature = "cli")]
    #[test]
    fn parse_mfa_bad_arity() {
        assert!(parse_mfa("factorial:fact/xyz").is_err());
    }

    /// Launcher help through an `argv[0]` basename is answered without
    /// building the lazy default runtime bundle.
    #[test]
    fn compat_basename_help_leaves_the_lazy_bundle_unbuilt() {
        let mut provider = RuntimeBundleProvider::LazyDefault(None);
        let args = ["/usr/local/bin/iex", "--help"]
            .into_iter()
            .map(std::ffi::OsString::from);
        assert!(dispatch_program_args(args, &mut provider).is_some());
        assert!(matches!(provider, RuntimeBundleProvider::LazyDefault(None)));

        let not_a_launcher = ["/usr/local/bin/myapp", "--help"]
            .into_iter()
            .map(std::ffi::OsString::from);
        assert!(dispatch_program_args(not_a_launcher, &mut provider).is_none());
        assert!(matches!(provider, RuntimeBundleProvider::LazyDefault(None)));
    }

    #[test]
    fn parse_unquoted_atom_ok() {
        let t = parse_one("ok").unwrap();
        assert_eq!(t, Term::Atom(erly_symbols::Atom::known("ok")));
    }

    #[test]
    fn parse_quoted_atom() {
        let t = parse_one("'My Atom'").unwrap();
        assert_eq!(
            t,
            Term::Atom(erly_symbols::Atom::from_utf8(b"My Atom").unwrap())
        );
    }

    #[test]
    fn atoms_equal_across_calls() {
        assert_eq!(parse_term_arg("ok").unwrap(), parse_term_arg("ok").unwrap());
    }

    #[cfg(feature = "cli")]
    #[test]
    fn root_help_lists_every_runner_command_on_one_screen() {
        use clap::CommandFactory as _;
        let mut command = RunnerCli::command().help_template(runner_help_template());
        let help = command.render_help().to_string();
        for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            let name = sub.get_name();
            assert!(
                help.lines().any(|line| {
                    line.trim_start().starts_with(&format!("{name} "))
                        || line.split([',', ' ']).any(|token| token == name)
                }),
                "root help omits `{name}`:\n{help}"
            );
        }
        assert!(
            help.lines().count() <= 40,
            "root help exceeds one screen:\n{help}"
        );
    }

    #[cfg(feature = "cli")]
    #[test]
    fn inspect_write_failure_is_an_error_not_a_panic() {
        struct Closed;
        impl std::io::Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(write_checked(&mut Closed, "x").is_err());
    }

    /// A buffered writer reports its failure when flushed, not when written.
    #[cfg(feature = "cli")]
    #[test]
    fn inspect_flush_failure_is_an_error_not_a_panic() {
        struct FlushFails;
        impl std::io::Write for FlushFails {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
        }
        let error = write_checked(&mut FlushFails, "x").expect_err("the flush must surface");
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
    }

    #[cfg(feature = "cli")]
    #[test]
    fn chunk_summary_reads_the_container_without_loading_code() {
        let bytes = dreamvm_test_support::fixtures::fixture_bytes("factorial");
        let parsed = erly_beam::ParsedBeam::parse(bytes).unwrap();
        let summary = chunk_summary(&parsed).unwrap();
        assert!(summary.starts_with("Module: factorial\n"), "{summary}");
        assert!(summary.contains("\nExpT: "), "{summary}");
        assert!(summary.lines().last().unwrap().starts_with("MD5: "));
    }

    #[cfg(feature = "cli")]
    #[test]
    fn chunk_summary_ignores_empty_optional_chunks_and_unloadable_code() {
        let bytes = dreamvm_test_support::fixtures::fixture_bytes("factorial");
        let mut chunks = erly_beam::ParsedBeam::parse(bytes).unwrap().to_chunks();
        chunks.retain(|chunk| &chunk.id != b"LocT" && &chunk.id != b"LitT");
        for id in [*b"LocT", *b"LitT"] {
            chunks.push(erly_beam::Chunk {
                id,
                data: Vec::new(),
            });
        }
        let code = chunks
            .iter_mut()
            .find(|chunk| &chunk.id == b"Code")
            .unwrap();
        for byte in &mut code.data[20..] {
            *byte = 0xff;
        }
        let rewritten = erly_beam::encode_chunks(&chunks).unwrap();

        let atoms = dreamvm_core_word::AtomTable::with_bootstrap();
        assert!(
            dreamvm_core_code::beam_loader::load_beam_module(&rewritten, &atoms).is_err(),
            "the rewritten module must fail executable admission"
        );
        let parsed = erly_beam::ParsedBeam::parse(&rewritten).unwrap();
        let summary = chunk_summary(&parsed).unwrap();
        assert!(
            !summary.contains("LocT") && !summary.contains("LitT"),
            "{summary}"
        );
    }

    #[test]
    fn inspect_ir_lowering_retains_portable_function_identity() {
        let atoms = dreamvm_core_word::AtomTable::with_bootstrap();
        let module = dreamvm_core_code::beam_loader::load_beam_module(
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
            &atoms,
        )
        .expect("the fixture lowers into a CodeModule");

        assert_eq!(
            atoms.resolve(module.name_atom).as_deref(),
            Some("factorial")
        );
        assert!(module.functions.iter().any(|function| {
            function.arity == 1 && atoms.resolve(function.fun_atom).as_deref() == Some("fact")
        }));
    }

    #[test]
    fn report_writes_treat_a_closed_pipe_as_written_and_surface_other_failures() {
        struct Failing(std::io::ErrorKind);
        impl std::io::Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut written = Vec::new();
        write_report(&mut written, b"report\n").expect("a healthy writer");
        assert_eq!(written, b"report\n");
        write_report(&mut Failing(std::io::ErrorKind::BrokenPipe), b"x")
            .expect("a reader that went away is not a failure");
        let error = write_report(&mut Failing(std::io::ErrorKind::StorageFull), b"x")
            .expect_err("a full disk is");
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
    }

    #[cfg(feature = "beam-std")]
    #[test]
    fn a_rejected_default_bundle_is_an_error_and_is_not_cached() {
        let rejected = || {
            RuntimeBundle::from_archives(
                RuntimeProfile::Otp,
                None,
                None,
                ApplicationBundle::empty(),
            )
        };
        let mut slot = None;
        assert!(lazy_bundle(&mut slot, rejected).is_err());
        assert!(slot.is_none(), "a failure must not leave a bundle behind");

        let minimal = || {
            RuntimeBundle::from_archives(
                RuntimeProfile::Minimal,
                None,
                None,
                ApplicationBundle::empty(),
            )
        };
        assert!(lazy_bundle(&mut slot, minimal).is_ok());
        assert!(slot.is_some());
        // Once built, the bundle is reused without building again.
        assert!(lazy_bundle(&mut slot, rejected).is_ok());
    }

    /// A rejected bundle comes back to the caller as the internal-error
    /// status, for the caller's cleanup to run, rather than ending the process.
    #[cfg(feature = "beam-std")]
    #[test]
    fn a_rejected_bundle_returns_the_internal_exit_status() {
        let error = RuntimeBundle::from_archives(
            RuntimeProfile::Otp,
            None,
            None,
            ApplicationBundle::empty(),
        )
        .expect_err("an OTP profile with no OTP archive is rejected");
        assert_eq!(
            format!("{:?}", bundle_rejected(&error)),
            format!("{:?}", ExitCode::from(EXIT_INTERNAL))
        );
    }
}
