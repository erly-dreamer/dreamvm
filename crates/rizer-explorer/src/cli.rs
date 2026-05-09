//! Top-level CLI entry point: `cli::run`.
//!
//! Accepts argv, stdout, and stderr as parameters so integration tests can
//! drive the CLI in-process without subprocess spawning.

use std::ffi::OsString;
use std::io::Write;

use crate::args::{
    AppCommands, Cli, Commands, EtsCommands, ProcessCommands, SystemCommands, parse,
};

/// Parse helper exposed for integration tests.
///
/// Returns `Ok(Cli)` on success, `Err((code, message))` on parse failure.
pub fn __parse_for_test(argv: &[OsString]) -> Result<Cli, (u8, String)> {
    parse(argv)
}

/// Entry point for the `rizer-explorer` CLI.
///
/// Parses `argv`, dispatches to the appropriate subcommand, and returns the
/// raw exit code as a `u8` (the binary wraps this in `std::process::ExitCode`).
/// Returning a plain integer keeps tests simple: `assert_eq!(code, 0)` rather
/// than reaching for an opaque `ExitCode` wrapper.
///
/// Output is written to `stdout` / `stderr` (not to the actual process
/// stdout/stderr), so tests can capture it cleanly.
pub fn run(argv: &[OsString], stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    let cli = match parse(argv) {
        Ok(c) => c,
        Err((code, msg)) => {
            // clap's help / version text goes to stdout; errors go to stderr.
            if code == 0 {
                write!(stdout, "{msg}").ok();
            } else {
                write!(stderr, "{msg}").ok();
            }
            return code;
        }
    };

    match cli.command {
        Commands::Nodes(args) => crate::nodes::run_nodes(&args, stdout, stderr),

        Commands::Process(sub) => match sub {
            ProcessCommands::List(args) => crate::process::run_list(&args, stdout, stderr),
            ProcessCommands::Info(args) => crate::process::run_info(&args, stdout, stderr),
            ProcessCommands::Registered(args) => {
                crate::process::run_registered(&args, stdout, stderr)
            }
            ProcessCommands::Whereis(args) => crate::process::run_whereis(&args, stdout, stderr),
            ProcessCommands::IsAlive(args) => crate::process::run_is_alive(&args, stdout, stderr),
        },

        Commands::App(sub) => match sub {
            AppCommands::List(args) => crate::app::run_list(&args, stdout, stderr),
            AppCommands::Tree(args) => crate::app::run_tree(&args, stdout, stderr),
            AppCommands::Master(args) => crate::app::run_master(&args, stdout, stderr),
        },

        Commands::Ets(sub) => match sub {
            EtsCommands::List(args) => crate::ets::run_list(&args, stdout, stderr),
            EtsCommands::Info(args) => crate::ets::run_info(&args, stdout, stderr),
        },

        Commands::System(sub) => match sub {
            SystemCommands::Info(args) => crate::system::run_info(&args, stdout, stderr),
            SystemCommands::Memory(args) => crate::system::run_memory(&args, stdout, stderr),
            SystemCommands::Stats(args) => crate::system::run_stats(&args, stdout, stderr),
            SystemCommands::Schedulers(args) => {
                crate::system::run_schedulers(&args, stdout, stderr)
            }
            SystemCommands::Peers(args) => crate::system::run_peers(&args, stdout, stderr),
        },
    }
}
