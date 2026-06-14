//! Oracle subcommands: regenerate / spot-check committed oracles against the
//! pinned OTP.
//!
//! Each oracle generator lives in its own module. Helpers that are genuinely
//! shared across generators live here so per-module code stays minimal.
//!
//! See ADR 0008 (and its "Generator must regenerate" amendment) for the oracle
//! curation policy.
//!
//! # Regenerator inventory + reproducibility state
//!
//! The ADR 0008 amendment requires every Required-tier oracle to have a *full
//! regenerator*: `gen-<name>-oracle` drives the pinned OTP over the entire
//! committed input set and rewrites the oracle from OTP's actual output, with a
//! narrow `curated = true` carve-out for genuinely-non-reproducible entries.
//!
//! Migration to that shape is in progress. Current state:
//!
//! Full regenerators (write the oracle from OTP output; verify mode compares
//! byte-for-byte and is what `gen-all-oracles` runs):
//!   - `gen-asn1-oracle`      (asn1_ber_oracle.toml) -- drives asn1rt_nif.
//!   - `gen-exception-oracle` (exception_oracle.toml) -- drives `erl -noshell`
//!     try/catch over all 10 scenarios; reasons are OTP's exact `~p` output.
//!   - `gen-trace-oracle --write` (trace_oracle.toml) -- captures the live
//!     tracer-message sequence via an embedded escript (audited regeneration).
//!
//! Spot-check generators (drive OTP over a representative subset to confirm the
//! pinned toolchain still produces the committed shapes, but do NOT rewrite the
//! file -- the per-entry values remain hand-captured with OTP citations):
//!   bif, interp, crypto, lists, maps, zlib, counters, process, mailbox, gc,
//!   persistent_term, code_server, ets, pg, application, logger, jiffy.
//!
//!   `gen-bif-oracle`, `gen-interp-oracle` are the two Required-tier generators
//!   still on the spot-check shape; converting them to full regenerators
//!   (driving OTP over their fixture / BIF-call input sets) is the remaining
//!   half of the "Oracle regenerator project" backlog item. `gen-jiffy-oracle`
//!   additionally reads a hardcoded list rather than the committed TOML and
//!   clones unpinned upstream jiffy -- folding it into the committed input set
//!   plus a curated tag for its 6 documented divergences is tracked there too.
//!
//! Hand-curated (no spot-check generator; conformance via integration tests):
//!   - dreamvm-distribution / dreamvm-node -- live-node round-trip; handshake
//!     nonces are non-reproducible (the canonical `curated` carve-out case).
//!
//! When converting a spot-check generator to a full regenerator, follow the
//! asn1 / exception shape: a `build_<name>_oracle_toml` that drives OTP and
//! renders the TOML in memory, a writing `gen_*` wrapper, and a read-only
//! `verify_*` wrapper that `gen-all-oracles` calls so the sweep stays clean.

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
pub(crate) use exception::verify_exception_oracle;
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
