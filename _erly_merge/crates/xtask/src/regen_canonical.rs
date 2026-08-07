//! `regen-canonical` -- one-command canonical-tier regeneration (ADR 0039).
//!
//! Orchestrates every committed-oracle/fixture regenerator against the
//! `otp-matrix.toml`/`mise.toml`-pinned toolchain, then runs
//! `check-version-stamps` so a stale stamp fails the run rather than
//! shipping as silent drift. A canonical toolchain bump is then: edit
//! `[canonical]`, `mise install`, `cargo xtask regen-canonical`, review the
//! diff, commit.
//!
//! erly is the canonical-pin owner, so this is the primary regenerator;
//! dreamvm carries its own mirror.
//!
//! What this does NOT do: run the test suite or prime the test-only
//! environment -- those are the preflight's job. epmd IS primed, because
//! the distribution oracles (`gen-erldist-oracle`, `gen-epmd-oracle`) boot
//! real distributed nodes.

use std::process::Command;
use std::time::Instant;

use crate::otp_matrix::workspace_root;

pub fn regen() -> Result<(), String> {
    let _root = workspace_root();

    // Prime epmd (idempotent). The distribution oracle generators need a
    // reachable epmd to start `net_kernel`.
    let _ = Command::new("epmd").arg("-daemon").status();

    // 1. Fixtures first: oracle generators may consume committed fixture
    //    bytes (e.g. companion-beams), so a fixture change must land first.
    eprintln!("regen-canonical: fixtures ...");
    for fixture in FIXTURE_GENERATORS {
        run_stage(fixture)?;
    }

    // 2. Oracle generators. Order among them does not matter; alphabetical
    //    for a stable, reviewable diff.
    eprintln!("regen-canonical: oracles ...");
    for oracle in ORACLE_GENERATORS {
        run_stage(oracle)?;
    }

    // 3. Confirm nothing is stale. Anything regen missed shows up here as a
    //    version-stamp mismatch.
    run_stage("check-version-stamps")?;

    eprintln!(
        "regen-canonical: regenerated fixtures + oracles against the pinned \
         toolchain. Review the diff (`git status`) and commit."
    );
    Ok(())
}

fn run_stage(label: &str) -> Result<(), String> {
    let start = Instant::now();
    eprintln!("  {label} ...");
    let status = Command::new("mise")
        .args(["exec", "--", "cargo", "xtask"])
        .arg(label)
        .env_remove("ERLY_OTP_VERSION")
        .env_remove("ERLY_ELIXIR_VERSION")
        .status()
        .map_err(|e| format!("failed to spawn `cargo xtask {label}`: {e}"))?;
    if !status.success() {
        return Err(format!(
            "regen-canonical stage `{label}` failed (exit {})",
            status.code().unwrap_or(-1),
        ));
    }
    eprintln!("  {label} ok ({:.1}s)", start.elapsed().as_secs_f32());
    Ok(())
}

/// Every fixture generator, alphabetical. Extend when a new one lands.
const FIXTURE_GENERATORS: &[&str] = &[
    "gen-app-resource-fixtures",
    "gen-appup-fixtures",
    "gen-behaviours-fixtures",
    "gen-boot-script-fixtures",
    "gen-companion-beams",
    "gen-crashdump-fixtures",
    "gen-dets-fixtures",
    "gen-disk-log-fixtures",
    "gen-gleam-cache-fixtures",
    "gen-release-fixtures",
    "gen-relup-fixtures",
    "gen-trace-events-fixtures",
];

/// Every writing oracle generator, alphabetical. Extend when a new one lands.
const ORACLE_GENERATORS: &[&str] = &[
    "gen-app-runtime-oracle",
    "gen-atom-oracle",
    "gen-beam-disasm-oracle",
    "gen-beam-format-oracle",
    "gen-code-oracle",
    "gen-cookie-oracle",
    "gen-core-erlang-oracle",
    "gen-crashdump-oracle",
    "gen-dets-oracle",
    "gen-disk-log-oracle",
    "gen-ei-print-oracle",
    "gen-ei-term-oracle",
    "gen-elixir-dbgi-oracle",
    "gen-elixir-module-oracle",
    "gen-elixir-spec-oracle",
    "gen-epmd-oracle",
    "gen-erl-ast-oracle",
    "gen-erldist-oracle",
    "gen-erl-term-oracle",
    "gen-etf-oracle",
    "gen-etf-term-order-oracle",
    "gen-file-oracle",
    "gen-gleam-module-oracle",
    "gen-identity-order-oracle",
    "gen-rpc-oracle",
    "gen-spec-oracle",
    "gen-system-info-oracle",
    "gen-trace-events-oracle",
    "gen-types-stdlib",
];
