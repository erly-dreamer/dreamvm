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
//! What this does NOT do: run DREAM's own test suite or prime the test-only
//! environment (`mix local.rebar`, the Hex fixture cache) -- those are the
//! preflight's job, not regeneration's. epmd IS primed, because
//! `gen-messaging-oracle` boots a real distributed node.
//!
//! It does run the *upstream* conformance suites, because their per-case
//! baselines are recorded artifacts like any other oracle: a bump that left
//! them alone would ship a file claiming the new pin while describing the old
//! release's suites. That makes a bump slower than a pure-projection
//! regeneration, which is the cost of the corpus tier being a recorded oracle
//! rather than a live one.
//!
//! Idempotency caveat: `gen-messaging-oracle` rewrites the transcript ETF,
//! which carries run-varying pids/refs/node-name/connection-id; its bytes
//! change on every regeneration even when the dist protocol has not. The
//! committed transcript is a single representative capture; correctness is
//! checked by the messaging test's stable-protocol-projection comparison,
//! not by byte-equality. Every other generator is byte-stable across runs.

use std::path::Path;
use std::process::Command;

use crate::run_external_preflight_stage;
use crate::run_preflight_stage;
use crate::workspace::workspace_root;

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

    // 4. Test-fixture escript generators -- direct escripts against the pinned OTP
    //    (not xtask subcommands). They generate .oracle files and release artifacts
    //    in dreamvm-test-fixtures.
    run_fixture_escripts(&root)?;

    // 5. Re-resolve the upstream conformance corpora. This is the only stage
    //    that needs the network: it re-derives each corpus tag from
    //    `[canonical]` and rewrites the dereferenced commit. It must precede
    //    the corpus baselines, which are recorded against whatever commit this
    //    lands, and `check-version-stamps`, which fails on a corpus tag that no
    //    longer derives from the pin.
    run_preflight_stage(
        "upstream-corpus refresh",
        &["xtask", "upstream-corpus", "refresh"],
        None,
    )?;

    // 6. Re-record every committed corpus baseline against the refreshed
    //    corpus. Each runs both engines, so this is the slow half of a bump --
    //    but skipping it is what would leave a baseline describing the previous
    //    OTP's suites while claiming the new pin. Classifications are carried
    //    forward by the writer; a divergence that disappeared shows up in the
    //    diff as a case to close a register row for.
    for suite in crate::corpus::baselined_suites(&root)? {
        let qualified = suite.qualified();
        run_preflight_stage(
            &format!("corpus regen {qualified}"),
            &["xtask", "corpus", "regen", &qualified],
            None,
        )?;
    }

    // 7. Confirm nothing is stale. Anything regen missed shows up here as a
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

/// Every test-fixture escript generator under `crates/dreamvm-test-fixtures/sources/`.
/// Alphabetical for stable, reviewable diff.
const FIXTURE_ESCRIPT_GENERATORS: &[&str] = &[
    "dist_exit_link_make_oracle.escript",
    "mnesia_dist_make_oracle.escript",
    "r3_make_relup.escript",
    "r4_make_oracle.escript",
    "r5b_make_oracle.escript",
    "r6_make_oracle.escript",
    "r7_make_oracle.escript",
];

fn run_fixture_escripts(root: &Path) -> Result<(), String> {
    for script_name in FIXTURE_ESCRIPT_GENERATORS {
        let escript = root
            .join("crates/dreamvm-test-fixtures/sources")
            .join(script_name);
        run_external_preflight_stage(
            script_name,
            "mise",
            &["exec", "--", "escript", &escript.to_string_lossy()],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::FIXTURE_ESCRIPT_GENERATORS;
    use super::ORACLE_GENERATORS;

    /// A new `gen-*-oracle` subcommand must be added to `ORACLE_GENERATORS`, or
    /// explicitly named here as one `regen-canonical` runs elsewhere.
    #[test]
    fn every_dispatched_writing_oracle_generator_is_regenerated() {
        const NOT_WRITERS: &[&str] = &["gen-all-oracles", "gen-loader-oracle"];
        let source = include_str!("main.rs");
        let dispatch =
            &source[source.find("fn main()").unwrap()..source.find("fn exit_on_err").unwrap()];
        let mut dispatched: Vec<&str> = dispatch
            .lines()
            .filter_map(|line| line.trim().strip_prefix("Some(\""))
            .filter_map(|rest| rest.split('"').next())
            .filter(|name| name.starts_with("gen-") && name.ends_with("-oracle"))
            .filter(|name| !NOT_WRITERS.contains(name))
            .collect();
        dispatched.sort_unstable();
        assert_eq!(dispatched, ORACLE_GENERATORS);
    }

    /// Every `*_make_*.escript` generator under `crates/dreamvm-test-fixtures/sources/`
    /// must be listed in `FIXTURE_ESCRIPT_GENERATORS` so `regen-canonical` runs it.
    #[test]
    fn every_fixture_make_escript_is_regenerated() {
        let root = crate::workspace::workspace_root().unwrap();
        let sources_dir = root.join("crates/dreamvm-test-fixtures/sources");
        let mut found = Vec::new();
        if let Ok(entries) = std::fs::read_dir(sources_dir) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.contains("_make_")
                    && name.ends_with(".escript")
                {
                    found.push(name.to_string());
                }
            }
        }
        found.sort_unstable();
        let mut expected: Vec<String> = FIXTURE_ESCRIPT_GENERATORS
            .iter()
            .map(|&s| s.to_string())
            .collect();
        expected.sort_unstable();
        assert_eq!(found, expected);
    }
}
