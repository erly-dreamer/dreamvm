//! Developer workstation command-line interface for DREAM.
//!
//! `dreamvm` combines workstation authoring commands (`init`, `new`, `build`,
//! `dev`, `test`, `debug`, `mcp`, `lint`) with all deployed runtime and
//! compatibility commands (`run`, `config`, `daemon`, `erl`, `erlc`, `escript`,
//! `ct_run`, `dialyzer`, `typer`, `elixir`, `elixirc`, `iex`, `mix`, `doctor`,
//! `cluster`, `crashdump`, `inspect`, `link`) provided by [`dreamvm_runner`].
//!
//! ```no_run
//! let _ = dreamvm_cli::run;
//! ```
//!
//! Assembled executables emitted by `dreamvm build` link [`dreamvm_runner`]
//! directly rather than this workstation crate, keeping `syn`, `proc-macro2`,
//! `ureq`, `tar`, `zip`, `dreamvm-build`, `dreamvm-host-runtime`, and embedded
//! SDK source archives out of deployed binaries.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::process::ExitCode;

use clap::{Parser, Subcommand};

pub use dreamvm_runner::{
    __snapshot_rt, ApplicationBuildInfo, ApplicationBundle, BuildInfo, EXIT_EXCEPTION,
    EXIT_INTERNAL, EXIT_LOAD_ERROR, EXIT_SUCCESS, EXIT_USAGE, EmbeddedApplication, NativeCrate,
    PrevalidatedBootImage, RuntimeBundle, RuntimeBundleError, RuntimeProfile,
    compiled_runtime_bundle, default_runtime_bundle, dispatch_compat_tool_with_bundle,
    register_build_info, run_assembled,
};

mod bisect_cmd;
mod build_cmd;
mod check_cmd;
mod companion_discovery;
mod debug_cmd;
#[doc(hidden)]
pub mod dev_cmd;
mod incident_cmd;
/// Initialize unified `dreamvm.toml` in an existing project directory (`dreamvm init`).
pub mod init_cmd;
mod lint_cmd;
mod mcp_cmd;
mod new_cmd;
mod test_sim_cmd;
mod top_cmd;

#[derive(Parser)]
#[command(
    name = "dreamvm",
    version,
    about = "Run BEAM code and build native + BEAM applications with DREAM"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize `dreamvm.toml` in an existing Mix, Gleam, rebar3, or Cargo project.
    Init(init_cmd::InitArgs),
    /// Create a native, Erlang, Elixir, or Gleam DREAM project.
    New(new_cmd::NewArgs),
    /// Build a self-contained DREAM executable from `dreamvm.toml`.
    Build(build_cmd::BuildArgs),
    /// Run the interactive polyglot development loop with live BEAM and Rust hot-reload.
    Dev(dev_cmd::DevArgs),
    /// Check native Rust code for DREAM-specific mistakes.
    Lint(lint_cmd::LintArgs),
    /// Run static cross-module spec and behaviour verification (`--specs`).
    Check(check_cmd::CheckArgs),
    /// Inspect live VM processes, schedulers, memory, and native `OriginAlloc` usage.
    Top(top_cmd::TopArgs),
    /// Debug BEAM and polyglot Rust processes over DAP, deterministic replay, or scoped interrogation verbs.
    Debug(debug_cmd::DebugArgs),
    /// Export crash-frozen incidents into minimized `.sim.cbor` deterministic simulation fixtures.
    Incident(incident_cmd::IncidentArgs),
    /// Binary-search git commits against a fixed `.sim.cbor` deterministic scenario and seed.
    Bisect(bisect_cmd::BisectArgs),
    /// Serve the 4-surface Model Context Protocol (MCP) triage and operability server.
    Mcp(mcp_cmd::McpArgs),
    /// Run deterministic multi-node simulation suites (`dreamvm test --sim`).
    Test(test_sim_cmd::TestArgs),
    /// Deployed runtime, configuration, cluster, crashdump, and compatibility commands.
    #[command(flatten)]
    Runner(Box<dreamvm_runner::RunnerCommand>),
}

fn ensure_dev_hooks_registered() {
    static HOOKS: std::sync::Once = std::sync::Once::new();
    HOOKS.call_once(|| {
        dreamvm_runner::register_dev_mode_hooks(dreamvm_runner::DevModeHooks {
            is_active: dev_cmd::is_dev_mode_active,
            activate_implicit_mix_iex: dev_cmd::activate_implicit_mix_iex_dev_mode,
            install_on_core_vm: dev_cmd::install_dev_hooks_on_core_vm,
            attach_live_node: dev_cmd::attach_live_node_to_dev_session,
        });
    });
}

/// Run the workstation CLI using the default runtime bundle.
pub fn run() -> ExitCode {
    run_with_bundle_provider(dreamvm_runner::RuntimeBundleProvider::LazyDefault(None))
}

/// Run the workstation CLI with an explicit [`RuntimeBundle`].
pub fn run_with_bundle(bundle: RuntimeBundle) -> ExitCode {
    run_with_bundle_provider(dreamvm_runner::RuntimeBundleProvider::Supplied(bundle))
}

/// Run the workstation CLI with an explicit [`RuntimeBundle`] and `.rodata` [`PrevalidatedBootImage`].
pub fn run_with_snapshot(
    bundle: RuntimeBundle,
    snapshot: &'static PrevalidatedBootImage,
) -> ExitCode {
    ensure_dev_hooks_registered();
    dreamvm_runner::run_with_snapshot(bundle, snapshot)
}

fn run_with_bundle_provider(mut provider: dreamvm_runner::RuntimeBundleProvider) -> ExitCode {
    ensure_dev_hooks_registered();
    dreamvm_runner::with_tty_restore(|| {
        if let Err(msg) = dreamvm_runner::observe_global_allocator() {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
        if let Some(exit) = build_cmd::maybe_run_internal_producer_supervisor() {
            return exit;
        }
        if let Some(exit) = dreamvm_runner::intercept_pre_clap_entry(&mut provider) {
            return exit;
        }
        let cli = Cli::parse();
        match cli.command {
            Command::Init(args) => init_cmd::run(args),
            Command::New(args) => new_cmd::run(args),
            Command::Build(args) => build_cmd::run(args),
            Command::Dev(args) => {
                let bundle = provider.resolve();
                dev_cmd::run(args, bundle)
            }
            Command::Lint(args) => lint_cmd::run(args),
            Command::Check(args) => check_cmd::run(args),
            Command::Top(args) => top_cmd::run(args),
            Command::Debug(args) => debug_cmd::dispatch(args),
            Command::Incident(args) => incident_cmd::dispatch(args),
            Command::Bisect(args) => bisect_cmd::dispatch(args),
            Command::Mcp(args) => mcp_cmd::dispatch(args),
            Command::Test(args) => test_sim_cmd::dispatch(args),
            Command::Runner(runner_cmd) => {
                dreamvm_runner::dispatch_runner_command(*runner_cmd, &mut provider)
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_flattens_runner_commands_and_workstation_commands() {
        let init_cli = Cli::try_parse_from(["dreamvm", "init", "--yes"]).expect("init parses");
        assert!(matches!(init_cli.command, Command::Init(_)));

        let cfg_cli = Cli::try_parse_from(["dreamvm", "config", "effective", "--json"])
            .expect("config effective parses");
        assert!(matches!(
            cfg_cli.command,
            Command::Runner(ref cmd) if matches!(cmd.as_ref(), dreamvm_runner::RunnerCommand::Config(_))
        ));
    }
}
