//! `regen-canonical` -- one-command canonical-tier regeneration (ADR 0039).
//!
//! Orchestrates every committed-oracle/fixture regenerator against the
//! `mise.toml`-pinned toolchain, in dependency order, then runs
//! `check-version-stamps` so a stale stamp fails the run rather than
//! shipping as silent drift. A canonical toolchain bump is then: edit the
//! pin, `mise install`, `cargo xtask regen-canonical`, review the diff,
//! commit. (The matrix tier -- live differential against peer versions --
//! is separate and deferred; this command never touches peers.)
//!
//! What this does NOT do: run the test suite or prime the test-only
//! environment (`mix local.rebar`, the Hex fixture cache) -- those are the
//! preflight's job, not regeneration's. epmd IS primed, because
//! `gen-messaging-oracle` boots a real distributed node.
//!
//! Idempotency caveat: `gen-messaging-oracle` rewrites the transcript ETF,
//! which carries run-varying pids/refs/node-name/connection-id; its bytes
//! change on every regeneration even when the dist protocol has not. The
//! committed transcript is a single representative capture; correctness is
//! checked by the messaging test's stable-protocol-projection comparison,
//! not by byte-equality. Every other generator is byte-stable across runs.

use std::path::Path;
use std::process::Command;

use crate::oracle::workspace_root;
use crate::run_external_preflight_stage;
use crate::run_preflight_stage;

pub fn regen() -> Result<(), String> {
    let root = workspace_root()?;

    // Prime epmd (idempotent). gen-messaging-oracle also self-primes, but
    // start it once up front so a missing daemon is not the first failure.
    let _ = Command::new("epmd").arg("-daemon").status();

    // 1. Fixtures first: oracle generators consume the committed .beam set,
    //    so a fixture change must land before any oracle that projects over it.
    run_preflight_stage("gen-fixtures", &["xtask", "gen-fixtures"], None)?;

    // 2. gen-loader-oracle projects over the .beam fixtures specifically.
    run_preflight_stage("gen-loader-oracle", &["xtask", "gen-loader-oracle"], None)?;

    // 3. The remaining oracle generators. Order among them does not matter;
    //    alphabetical for a stable, reviewable diff.
    for oracle in ORACLE_GENERATORS {
        run_preflight_stage(oracle, &["xtask", oracle], None)?;
    }

    // 4. r4 RELEASES snapshots -- a direct escript against the pinned OTP
    //    (not an xtask command). It writes into dreamvm-test-fixtures; the
    //    crate's `include_bytes!` picks the new bytes up on the next build.
    run_r4_releases_oracle(&root)?;

    // 5. Confirm nothing is stale. Anything regen missed shows up here as a
    //    version-stamp mismatch.
    run_preflight_stage(
        "check-version-stamps",
        &["xtask", "check-version-stamps"],
        None,
    )?;

    eprintln!(
        "regen-canonical: regenerated fixtures + oracles against the pinned \
         toolchain. Review the diff (`git status`) and commit."
    );
    Ok(())
}

/// Every writing oracle generator, in alphabetical order, excluding
/// `gen-fixtures` (run first, above), `gen-loader-oracle` (runs second,
/// after fixtures), and `gen-all-oracles` (a verify-only aggregate, not a
/// writer). Extend this list when a new writing oracle generator lands.
const ORACLE_GENERATORS: &[&str] = &[
    "gen-application-oracle",
    "gen-asn1-oracle",
    "gen-bif-oracle",
    "gen-code-server-oracle",
    "gen-counters-oracle",
    "gen-crypto-oracle",
    "gen-distribution-oracle",
    "gen-ets-oracle",
    "gen-exception-oracle",
    "gen-gc-oracle",
    "gen-interp-oracle",
    "gen-jiffy-oracle",
    "gen-lists-oracle",
    "gen-logger-oracle",
    "gen-maps-oracle",
    "gen-messaging-oracle",
    "gen-persistent-term-oracle",
    "gen-pg-oracle",
    "gen-process-oracle",
    "gen-trace-oracle",
    "gen-zlib-oracle",
    "gen-zstd-oracle",
];

fn run_r4_releases_oracle(root: &Path) -> Result<(), String> {
    let escript = root.join("crates/dreamvm-test-fixtures/sources/r4_make_oracle.escript");
    run_external_preflight_stage(
        "r4 RELEASES oracle",
        "mise",
        &["exec", "--", "escript", &escript.to_string_lossy()],
    )
}
