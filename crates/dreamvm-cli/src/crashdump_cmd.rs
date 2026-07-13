//! The `dreamvm crashdump <file>` subcommand: read a DREAM CBOR crashdump and
//! print it as pretty JSON for operator consumption.
//!
//! ## Z1 wiring seam
//!
//! This module is self-contained so the Z1 CLI-growth chunk (which owns the
//! top-level command enum) can absorb it with a one-line dispatch. Z2 wires the
//! minimum to make `dreamvm crashdump <file>` work today:
//!
//! - a [`CrashdumpArgs`] clap args struct (the `<file>` positional), and
//! - [`run`], which reads + validates the dump and prints JSON, returning the
//!   process [`ExitCode`].
//!
//! Z1 adds one `Crashdump(crashdump_cmd::CrashdumpArgs)` variant to the
//! top-level `Command` enum and one match arm `Command::Crashdump(a) =>
//! crashdump_cmd::run(&a.file)`. When Z1 reshapes the command enum, this module
//! and its arg type move under that umbrella unchanged; nothing else here needs
//! to change. The exit-code constants below mirror `main.rs` so the seam stays
//! consistent until Z1 unifies them.
//!
//! The CBOR model, writer, reader, and JSON render all live in
//! `dreamvm-logging` (`crashdump` module, layer 7) so the write side (a fatal
//! fault inside the VM) and this read side share one schema definition.

use std::path::Path;
use std::process::ExitCode;

use dreamvm_logging::crashdump::{CrashDumpError, crashdump_to_json, read_crashdump};

/// Exit 0: dump read and rendered.
const EXIT_SUCCESS: u8 = 0;
/// Exit 2: usage error (file missing / unreadable).
const EXIT_USAGE: u8 = 2;
/// Exit 3: the file is not a valid / compatible DREAM crashdump.
const EXIT_BAD_DUMP: u8 = 3;

/// Arguments for `dreamvm crashdump`.
///
/// A `clap::Args` (not a top-level `Parser`/`Subcommand`) so Z1 can embed it as
/// a single `Command` variant without restructuring this module.
#[derive(clap::Args)]
pub struct CrashdumpArgs {
    /// Path to a DREAM CBOR crashdump file.
    pub file: std::path::PathBuf,
}

/// Read the crashdump at `path`, validate its magic + schema version, and print
/// it as pretty JSON on stdout. Diagnostics go to stderr.
pub fn run(path: &Path) -> ExitCode {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", path.display());
            return ExitCode::from(EXIT_USAGE);
        }
    };

    match read_crashdump(bytes.as_slice()) {
        Ok(dump) => {
            println!("{}", crashdump_to_json(&dump));
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(e @ (CrashDumpError::BadMagic { .. } | CrashDumpError::UnsupportedVersion { .. })) => {
            eprintln!(
                "error: {} is not a usable DREAM crashdump: {e}",
                path.display()
            );
            ExitCode::from(EXIT_BAD_DUMP)
        }
        Err(e @ CrashDumpError::Decode(_)) => {
            eprintln!("error: {} could not be decoded: {e}", path.display());
            ExitCode::from(EXIT_BAD_DUMP)
        }
    }
}
