//! Developer workstation command-line interface for DREAM.
//!
//! `dreamvm` combines the project workflow (`new`, `init`, `run`, `dev`,
//! `test`, `check`, `build`), workstation debugging (`top`, `debug`, `mcp`),
//! and all deployed runtime and compatibility commands (`run`, `config`,
//! `daemon`, `cluster`, `doctor`, `link`, `inspect`, `erl`, `erlc`, `escript`,
//! `ct_run`, `dialyzer`, `typer`, `elixir`, `elixirc`, `iex`, `mix`) provided
//! by [`dreamvm_runner`].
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
    compiled_runtime_bundle, default_runtime_bundle, register_build_info, run_assembled,
};

mod beam_fixtures;
mod bisect_cmd;
mod build_cmd;
mod check_cmd;
mod companion_discovery;
mod companions;
mod debug_cmd;
#[doc(hidden)]
pub mod dev_cmd;
mod incident_cmd;
/// Initialize unified `dreamvm.toml` in an existing project directory (`dreamvm init`).
pub mod init_cmd;
mod lint_cmd;
mod mcp_cmd;
mod mix_cmd;
mod mix_graph;
mod new_cmd;
mod project;
mod run_cmd;
mod test_cmd;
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
    /// Create a native Rust, Erlang, Elixir, or Gleam project.
    New(new_cmd::NewArgs),
    /// Initialize `dreamvm.toml` in an existing Mix, Gleam, rebar3, or Cargo project.
    Init(init_cmd::InitArgs),
    /// Run the interactive polyglot development loop with live BEAM and Rust hot reload.
    Dev(dev_cmd::DevArgs),
    /// Run project tests (pass `--sim` for deterministic multi-node simulation).
    Test(test_cmd::TestArgs),
    /// Validate `dreamvm.toml`, lint native Rust, and verify BEAM specs.
    Check(check_cmd::CheckArgs),
    /// Assemble a self-contained DREAM executable from `dreamvm.toml`.
    Build(build_cmd::BuildArgs),
    /// Inspect live VM processes, schedulers, memory, and grains.
    Top(top_cmd::TopArgs),
    /// Debug over DAP, replay `.sim.cbor`, export incidents, and bisect regressions.
    Debug(debug_cmd::DebugArgs),
    /// Serve the Model Context Protocol (MCP) triage server.
    Mcp(mcp_cmd::McpArgs),
    /// Deployed runtime, configuration, cluster, inspection, and compatibility commands.
    #[command(flatten)]
    Runner(Box<dreamvm_runner::RunnerCommand>),
}

fn help_template() -> String {
    format!(
        "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n\
         Project Workflow:\n\
         \x20 new       Create a native Rust, Erlang, Elixir, or Gleam project\n\
         \x20 init      Initialize dreamvm.toml in an existing project\n\
         \x20 run       Run the current project, or call a single BEAM MFA\n\
         \x20 dev       Run the interactive polyglot loop with live hot reload\n\
         \x20 test      Run project tests (pass --sim for deterministic simulation)\n\
         \x20 check     Validate dreamvm.toml, lint native Rust, and verify BEAM specs\n\
         \x20 build     Assemble a self-contained DREAM executable\n\n\
         Operations & Runtime:\n\
         {ops}\
         \x20 top       Inspect live processes, schedulers, memory, and grains\n\
         \x20 doctor    Check runtime health, prerequisites, and --compat report\n\
         \x20 link      Install erl, iex, mix, and other compatibility entries\n\n\
         Debugging & Inspection:\n\
         \x20 inspect   Inspect .beam files, crashdumps, and Rustler compatibility\n\
         \x20 debug     Debug over DAP, replay .sim.cbor, export incidents, and bisect\n\
         \x20 mcp       Serve the Model Context Protocol (MCP) triage server\n\n\
         {shims}\n\
         Options:\n{{options}}\n",
        ops = dreamvm_runner::operations_help_lines(),
        shims = dreamvm_runner::TOOLCHAIN_SHIMS_HELP,
    )
}

fn parse_cli() -> Cli {
    use clap::{CommandFactory as _, FromArgMatches as _};
    let matches = Cli::command().help_template(help_template()).get_matches();
    Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
}

fn ensure_dev_hooks_registered() {
    static HOOKS: std::sync::Once = std::sync::Once::new();
    HOOKS.call_once(|| {
        dreamvm_runner::register_dev_mode_hooks(dreamvm_runner::DevModeHooks {
            is_active: dev_cmd::is_dev_mode_active,
            has_preloaded_crates: project::has_preloaded_crates,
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
        // Mix decides for itself which crates to load: inherited ones may
        // belong to another project.
        let preloaded = match mix_cmd::MixCommandLine::current() {
            mix_cmd::MixCommandLine::Linked => mix_cmd::prepare_linked(),
            mix_cmd::MixCommandLine::Subcommand => Ok(()),
            mix_cmd::MixCommandLine::Other => {
                project::preload_cdylibs_from_env().map_err(|message| {
                    eprintln!("dreamvm: {message}");
                    ExitCode::from(EXIT_INTERNAL)
                })
            }
        };
        if let Err(exit) = preloaded {
            return exit;
        }
        // Runs a linked `mix`, as it does every linked tool.
        if let Some(exit) = dreamvm_runner::dispatch_cli(&mut provider) {
            return exit;
        }
        let cli = parse_cli();
        match cli.command {
            Command::Init(args) => init_cmd::run(args),
            Command::New(args) => new_cmd::run(args),
            Command::Build(args) => build_cmd::run(args),
            Command::Dev(args) => {
                let bundle = match provider.resolve() {
                    Ok(bundle) => bundle,
                    Err(code) => return code,
                };
                dev_cmd::run(args, bundle)
            }
            Command::Check(args) => check_cmd::run(args),
            Command::Top(args) => top_cmd::run(args),
            Command::Debug(args) => debug_cmd::dispatch(args),
            Command::Mcp(args) => mcp_cmd::dispatch(args),
            Command::Test(args) => test_cmd::run(args),
            Command::Runner(runner_cmd) => match *runner_cmd {
                dreamvm_runner::RunnerCommand::Run(args) => run_cmd::run(args, &mut provider),
                dreamvm_runner::RunnerCommand::Mix { args } => mix_cmd::run(args, &mut provider),
                other => dreamvm_runner::dispatch_runner_command(other, &mut provider),
            },
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_flattens_runner_commands_and_workstation_commands() {
        let init_cli = Cli::try_parse_from(["dreamvm", "init", "--force"]).expect("init parses");
        assert!(matches!(init_cli.command, Command::Init(_)));

        let cfg_cli = Cli::try_parse_from(["dreamvm", "config", "effective", "--json"])
            .expect("config effective parses");
        assert!(matches!(
            cfg_cli.command,
            Command::Runner(ref cmd) if matches!(cmd.as_ref(), dreamvm_runner::RunnerCommand::Config(_))
        ));
    }

    #[test]
    fn root_help_documents_every_command_on_one_screen() {
        use clap::CommandFactory as _;
        let mut command = Cli::command().help_template(help_template());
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

    #[test]
    fn retired_top_level_verbs_are_unrecognized() {
        for verb in ["lint", "crashdump", "incident", "bisect"] {
            let error = Cli::try_parse_from(["dreamvm", verb])
                .err()
                .unwrap_or_else(|| panic!("`{verb}` must not parse"));
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::InvalidSubcommand,
                "{verb}"
            );
        }
    }

    #[test]
    fn dlopen_loading_is_available_in_every_profile() {
        assert_eq!(
            dreamvm_host_runtime::dev_reload::DevReloadRegistry::is_dlopen_available(),
            cfg!(unix)
        );
    }
}
