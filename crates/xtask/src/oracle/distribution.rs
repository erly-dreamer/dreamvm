//! `gen-distribution-oracle` subcommand: run the committed ETF round-trip
//! suite that is the reproducible half of the distribution oracle.
//!
//! # Why this is not a static wire-byte oracle
//!
//! ADR 0008's text mentions "captured EPMD / dist byte streams from a real OTP
//! node handshake" for `dreamvm-distribution`.  The transport layer is not
//! reproducible: EPMD port assignment and the handshake challenge nonces differ
//! on every connection, so a committed byte-for-byte wire oracle would assert
//! on noise.  The reproducible behaviour is the ETF term encoding/decoding that
//! rides the connection: the same term encodes to the same bytes every time.
//!
//! This generator therefore runs the committed
//! `dist_fragmentation_wire_format` integration test
//! (`crates/dreamvm-distribution/tests/dist_fragmentation_wire_format.rs`),
//! which asserts the wire framing and ETF encoding match OTP's layout. Live
//! two-node handshake and control-opcode conformance are covered by
//! `crates/dreamvm-distribution/tests/core_dist_e2e.rs`.
//!
//! See ADR 0008 and `docs/crates/dreamvm-distribution.md`.

use std::process::Command;

use super::workspace_root;

/// The integration test that constitutes the reproducible distribution oracle.
const ROUNDTRIP_TEST: &str = "dist_fragmentation_wire_format";

/// Run the committed distribution wire-format suite, the reproducible half of
/// the distribution oracle.
///
/// Needs no pinned OTP: the suite is a pure-Rust differential against the OTP
/// wire-tag and fragmentation layout. Nothing is written; handshake conformance
/// is covered by `core_dist_e2e` because handshake nonces are not reproducible.
pub fn gen_distribution_oracle() -> Result<(), String> {
    let workspace_root = workspace_root()?;

    // Unlike the OTP-backed spot-checks, this oracle does not need `mise`/`erl`:
    // the wire-format suite is a pure-Rust differential against the wire-tag
    // expectations baked into the test (verified against OTP `external.c`).
    let out = Command::new("cargo")
        .current_dir(&workspace_root)
        .args([
            "test",
            "-p",
            "dreamvm-distribution",
            "--test",
            ROUNDTRIP_TEST,
        ])
        .output()
        .map_err(|e| format!("spawning `cargo test --test {ROUNDTRIP_TEST}`: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "distribution wire-format suite failed (exit {}):\n{}\n{}",
            out.status.code().unwrap_or(-1),
            stdout.trim(),
            stderr.trim()
        ));
    }

    eprintln!(
        "gen-distribution-oracle: wire-format suite ({ROUNDTRIP_TEST}) passed -- \
         dist framing and ETF encode/decode match the OTP wire tags."
    );
    eprintln!(
        "gen-distribution-oracle: transport-level handshake conformance is covered \
         by the live-node integration test (tests/core_dist_e2e.rs); a static \
         wire-byte oracle is intentionally not generated because handshake nonces \
         are non-reproducible (see ADR 0008)."
    );
    Ok(())
}
