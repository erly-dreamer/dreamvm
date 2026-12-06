//! The `dreamvm inspect crashdump <file>` subcommand: read a DREAM CBOR crashdump or
//! OTP `erl_crash.dump` text file and print it as pretty JSON for operators.
//!
//! The CBOR model, writer, reader, and JSON render live in
//! `dreamvm_host_runtime::logging::crashdump`.
//! OTP text parsing uses `erly-crashdump` directly so each format retains its
//! native typed projection. [`run`] keeps diagnostics on stderr and writes only
//! the rendered dump to stdout. Atom-table JSON carries decoded atom identity,
//! without OTP's display quotes or escapes.

use std::path::Path;
use std::process::ExitCode;

use dreamvm_host_runtime::logging::crashdump::{
    CrashDumpError, SnapshotTier, crashdump_to_json, query_crashdump_json, read_crashdump,
};

/// Exit 0: dump read and rendered.
const EXIT_SUCCESS: u8 = 0;
/// Exit 2: usage error (file missing / unreadable).
const EXIT_USAGE: u8 = 2;
/// Exit 3: the file is not a valid / compatible DREAM crashdump.
const EXIT_BAD_DUMP: u8 = 3;

/// Arguments for `inspect crashdump` and `inspect crashdump query`.
#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct CrashdumpArgs {
    /// Structured query subcommand (`inspect crashdump query <file> ...`).
    #[command(subcommand)]
    pub command: Option<CrashdumpSubcommand>,
    /// Path to a DREAM CBOR or OTP text crashdump file.
    pub file: Option<std::path::PathBuf>,
}

/// Subcommands under `inspect crashdump`.
#[derive(clap::Subcommand)]
pub enum CrashdumpSubcommand {
    /// Query a DREAM CBOR crashdump by tier (`summary | section | full`) and section filter.
    Query(CrashdumpQueryArgs),
}

/// Arguments for `inspect crashdump query`.
#[derive(clap::Args)]
pub struct CrashdumpQueryArgs {
    /// Path to a DREAM CBOR crashdump or `dreamvm:snapshot/1` file.
    pub file: std::path::PathBuf,
    /// Detail tier: `summary` (bounded item previews), `section`, or `full`.
    #[arg(long, default_value = "summary")]
    pub tier: String,
    /// Section(s) to project (`processes`, `schedulers`, `memory`, `ets`, `modules`, `ports`,
    /// `flight_ring`, `wait_profiles`, `incidents`, `native_actors`, `shadow_stacks`, `recent_log`, `build_info`).
    #[arg(long = "section", value_delimiter = ',')]
    pub sections: Vec<String>,
    /// Optional per-section item limit override.
    #[arg(long = "max-items")]
    pub max_items: Option<usize>,
}

/// Dispatch `inspect crashdump <file>` or `inspect crashdump query ...`.
pub fn dispatch(args: CrashdumpArgs) -> ExitCode {
    if let Some(CrashdumpSubcommand::Query(q)) = args.command {
        return run_query(&q);
    }
    let Some(file) = args.file else {
        eprintln!(
            "error: missing crashdump file path (usage: dreamvm inspect crashdump <FILE> or dreamvm inspect crashdump query <FILE>)"
        );
        return ExitCode::from(EXIT_USAGE);
    };
    run(&file)
}

/// Execute `inspect crashdump query` over a CBOR crashdump or `dreamvm:snapshot/1` artifact.
pub fn run_query(q: &CrashdumpQueryArgs) -> ExitCode {
    let Some(tier) = SnapshotTier::parse(&q.tier) else {
        eprintln!(
            "error: invalid --tier {:?} (expected summary, section, or full)",
            q.tier
        );
        return ExitCode::from(EXIT_USAGE);
    };
    let bytes = match std::fs::read(&q.file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", q.file.display());
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match read_crashdump(bytes.as_slice()) {
        Ok(dump) => {
            println!(
                "{}",
                query_crashdump_json(&dump, tier, &q.sections, q.max_items)
            );
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(e) => {
            eprintln!(
                "error: {} is not a usable DREAM CBOR crashdump: {e}",
                q.file.display()
            );
            ExitCode::from(EXIT_BAD_DUMP)
        }
    }
}

/// Read the crashdump at `path`, validate its format, and print it as pretty
/// JSON on stdout. Diagnostics go to stderr.
pub fn run(path: &Path) -> ExitCode {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", path.display());
            return ExitCode::from(EXIT_USAGE);
        }
    };

    if erly_crashdump::probe(&bytes) {
        return match render_otp_text_dump(&bytes) {
            Ok(json) => {
                println!("{json}");
                ExitCode::from(EXIT_SUCCESS)
            }
            Err(error) => {
                eprintln!(
                    "error: {} is not a usable OTP crashdump: {error}",
                    path.display()
                );
                ExitCode::from(EXIT_BAD_DUMP)
            }
        };
    }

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

fn render_otp_text_dump(bytes: &[u8]) -> Result<String, String> {
    let dump = erly_crashdump::from_bytes(bytes).map_err(|error| error.to_string())?;
    serde_json::to_string_pretty(&dump).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTP_TEXT_DUMP: &[u8] = b"=erl_crash_dump:0.5\n\
Mon Jan  1 00:00:00 2025\n\
Slogan: test crash\n\
System version: Erlang/OTP 29 [erts-16.0]\n\
Taints: \n\
Atoms: 7\n\
Calling Thread: scheduler:1\n\
=no_distribution\n\
=memory\n\
total: 100000\n\
processes: 20000\n\
system: 80000\n\
atom: 1000\n\
binary: 500\n\
code: 5000\n\
ets: 2000\n\
=atoms\n\
nonode@nohost\n\
erlang\n\
init\n\
test\n\
crash\n\
'X'\n\
'\\\\'\n\
=end\n";

    #[test]
    fn otp_text_dump_renders_as_json() {
        let rendered = render_otp_text_dump(OTP_TEXT_DUMP).expect("valid OTP crashdump");
        let json: serde_json::Value = serde_json::from_str(&rendered).expect("JSON output");
        assert_eq!(json["header"]["slogan"], "test crash");
        assert_eq!(json["header"]["atom_count"], 7);
        assert_eq!(json["atoms"]["atoms"][1], "erlang");
    }

    #[test]
    fn real_otp_text_dump_json_preserves_quoted_atom_identity() {
        // Test the inline fixture unconditionally (so packaged tarballs work
        // without sibling crates) and also verify the pinned workspace fixture
        // when running inside the monorepo checkout.
        let workspace_fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../erly-crashdump/tests/fixtures/minimal.dump");
        let dump_bytes = match std::fs::read(&workspace_fixture) {
            Ok(bytes) => std::borrow::Cow::Owned(bytes),
            Err(_) => std::borrow::Cow::Borrowed(OTP_TEXT_DUMP),
        };
        let source = std::str::from_utf8(&dump_bytes).expect("UTF-8 OTP fixture");
        assert!(
            source.contains("\n'X'\n"),
            "fixture must carry a quoted atom"
        );
        assert!(
            source.contains("\n'\\\\'\n"),
            "fixture must carry an escaped-backslash atom"
        );

        let rendered =
            render_otp_text_dump(&dump_bytes).expect("OTP text dump should render as JSON");
        let json: serde_json::Value = serde_json::from_str(&rendered).expect("JSON output");
        let atoms = json["atoms"]["atoms"]
            .as_array()
            .expect("serialized OTP atom table");
        assert!(atoms.iter().any(|atom| atom == "X"));
        assert!(atoms.iter().any(|atom| atom == "\\"));
        assert!(!atoms.iter().any(|atom| atom == "X'"));
        assert!(!atoms.iter().any(|atom| atom == "\\\\'"));
    }
}
