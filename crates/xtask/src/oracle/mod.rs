//! Oracle subcommands: spot-check committed oracles against the pinned OTP.
//!
//! Each oracle generator lives in its own module. Helpers that are genuinely
//! shared across generators live here so per-module code stays minimal.
//!
//! See ADR 0008 for the oracle curation policy.

mod all;
mod application;
mod asn1;
mod bif;
mod code_server;
mod counters;
mod crypto;
mod distribution;
mod ets;
mod exception;
mod gc;
mod interp;
mod jiffy;
mod lists;
mod logger;
mod mailbox;
mod maps;
mod persistent_term;
mod pg;
mod process;
mod trace;
mod zlib;

pub use all::gen_all_oracles;
pub use application::gen_application_oracle;
pub use asn1::gen_asn1_oracle;
pub(crate) use asn1::verify_asn1_oracle;
pub use bif::gen_bif_oracle;
pub use code_server::gen_code_server_oracle;
pub use counters::gen_counters_oracle;
pub use crypto::gen_crypto_oracle;
pub use distribution::gen_distribution_oracle;
pub use ets::gen_ets_oracle;
pub use exception::gen_exception_oracle;
pub use gc::gen_gc_oracle;
pub use interp::gen_interp_oracle;
pub use jiffy::gen_jiffy_oracle;
pub use lists::gen_lists_oracle;
pub use logger::gen_logger_oracle;
pub use mailbox::gen_mailbox_oracle;
pub use maps::gen_maps_oracle;
pub use persistent_term::gen_persistent_term_oracle;
pub use pg::gen_pg_oracle;
pub use process::gen_process_oracle;
pub use trace::{check_trace_oracle, gen_trace_oracle};
pub use zlib::gen_zlib_oracle;

use std::path::{Path, PathBuf};
use std::process::Command;

/// The workspace root from xtask's CARGO_MANIFEST_DIR.
pub(crate) fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or("could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
        .map(|p| p.to_path_buf())
}

/// True if `mise` is on PATH and functional.
///
/// A plain `mise exec -- erlc` with no source args exits non-zero but the
/// spawn itself succeeds if mise is installed. `is_ok()` on the status result
/// checks only that the OS could launch the process, not the exit code.
pub(crate) fn mise_available() -> bool {
    Command::new("mise")
        .args(["exec", "--", "erlc"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Parse the `[tools] erlang = "X.Y"` line from `mise.toml` in the workspace
/// root and return the version string (e.g. `"28.3"`).
///
/// Uses a minimal regex-free parse: look for a line matching
/// `erlang = "<version>"` in the `[tools]` section.
pub(crate) fn read_pinned_otp_version(workspace_root: &Path) -> Result<String, String> {
    let mise_path = workspace_root.join("mise.toml");
    let text = std::fs::read_to_string(&mise_path)
        .map_err(|e| format!("reading {}: {e}", mise_path.display()))?;

    // Parse via toml crate: look for tools.erlang.
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", mise_path.display()))?;

    value
        .get("tools")
        .and_then(|t| t.get("erlang"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| {
            format!(
                "could not find [tools] erlang = \"...\" in {}",
                mise_path.display()
            )
        })
}
