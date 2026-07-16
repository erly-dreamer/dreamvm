//! The `dreamvm crashdump <file>` subcommand: read a DREAM CBOR crashdump and
//! print it as pretty JSON for operator consumption.
//!
//! The CBOR model, writer, reader, and JSON render all live in
//! `dreamvm-logging`, so fault-time writers and this reader share the same
//! schema and version checks. [`run`] keeps diagnostics on stderr and writes
//! only the rendered dump to stdout.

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
