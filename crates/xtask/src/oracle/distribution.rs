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
//! `etf_cross_version_roundtrip` integration test (the ETF round-trip suite,
//! `crates/dreamvm-distribution/tests/etf_cross_version_roundtrip.rs`), which
//! asserts the term-conv layer encodes to the exact ETF tags OTP uses and
//! round-trips losslessly.  A full wire-level handshake oracle is intentionally
//! NOT faked here; live-node conformance is the `live_node` integration test
//! (gated on `TEST_ERL_SNAME`).
//!
//! See ADR 0008 and `docs/crates/dreamvm-distribution.md`.

use std::process::Command;

use super::workspace_root;

/// The integration test that constitutes the reproducible distribution oracle.
const ROUNDTRIP_TEST: &str = "etf_cross_version_roundtrip";

/// Run the committed ETF round-trip suite, the reproducible half of the
/// distribution oracle.
///
/// Needs no pinned OTP: the suite is a pure-Rust differential against the ETF
/// wire tags. Nothing is written; handshake conformance is intentionally left
/// to the `live_node` integration test because handshake nonces are not
/// reproducible.
pub fn gen_distribution_oracle() -> Result<(), String> {
    let workspace_root = workspace_root()?;

    // Unlike the OTP-backed spot-checks, this oracle does not need `mise`/`erl`:
    // the ETF round-trip suite is a pure-Rust differential against the wire-tag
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
            "distribution ETF round-trip suite failed (exit {}):\n{}\n{}",
            out.status.code().unwrap_or(-1),
            stdout.trim(),
            stderr.trim()
        ));
    }

    eprintln!(
        "gen-distribution-oracle: ETF round-trip suite ({ROUNDTRIP_TEST}) passed -- \
         term encode/decode matches the OTP ETF wire tags."
    );
    eprintln!(
        "gen-distribution-oracle: transport-level handshake conformance is covered \
         by the live-node integration test (tests/live_node.rs, gated on \
         TEST_ERL_SNAME); a static wire-byte oracle is intentionally not \
         generated because handshake nonces are non-reproducible (see ADR 0008)."
    );
    Ok(())
}
