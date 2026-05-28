//! DREAM workspace maintenance commands.
//!
//! Subcommands:
//! - `preflight`          -- run the full local CI sweep.
//! - `check-layers`       -- enforce the layered-architecture rule (ADR 0001).
//! - `gen-fixtures`       -- recompile `.beam` fixtures from sources under
//!   `crates/dreamvm-test-fixtures/sources/` via the mise-pinned OTP toolchain
//!   and write provenance.
//! - `gen-bif-oracle`     -- spot-check the committed BIF oracle against the
//!   pinned OTP and report whether the oracle is still valid. Does not
//!   regenerate the file from scratch; the oracle is curated (see ADR 0008).
//! - `gen-interp-oracle`  -- spot-check the committed interp oracle against
//!   the pinned OTP and report validity. Same regeneration policy as above.
//! - `gen-process-oracle` -- spot-check the committed process-lifecycle oracle
//!   against the pinned OTP. Verifies spawn + is_pid against OTP.
//! - `gen-mailbox-oracle` -- spot-check the committed mailbox oracle against
//!   the pinned OTP. Verifies FIFO self-send ordering against OTP.
//! - `gen-gc-oracle`      -- spot-check the committed GC-stress oracle against
//!   the pinned OTP. Verifies gc_stress:run(500, 0) = 377250 against OTP.
//! - `gen-lists-oracle`   -- spot-check the committed lists:* oracle against
//!   the pinned OTP. Verifies reverse, sort, member spot-checks against OTP.
//! - `gen-maps-oracle`    -- spot-check the committed maps:* oracle against
//!   the pinned OTP.
//! - `gen-persistent-term-oracle` -- spot-check the committed persistent_term:*
//!   oracle against the pinned OTP. Verifies put/get/erase/info spot-checks.
//! - `gen-code-server-oracle` -- spot-check the committed code-server oracle
//!   against the pinned OTP. Verifies ensure_loaded, soft_purge, boot ETF.
//! - `gen-ets-oracle`     -- spot-check the committed ETS oracle against the
//!   pinned OTP. Verifies new/insert/lookup/first/select/bag semantics.
//! - `gen-crypto-oracle`  -- spot-check the committed crypto:hash oracle
//!   against the pinned OTP.
//! - `gen-all-oracles`    -- run every individual gen-X-oracle spot-check and
//!   aggregate results into a single pass/fail report. All OTP-backed oracles
//!   are attempted regardless of earlier failures. Useful for pre-tag
//!   verification (Z4) and CI.
//! - `verify-fixtures`    -- verify that every committed `.erl` source matches
//!   its recorded sha256 in `.provenance.toml`. Read-only; safe for CI.
//!   Reports mismatches (source edited without re-running gen-fixtures).

use std::collections::{HashMap, HashSet};
use std::process::{self, Command};
use std::time::Instant;

use cargo_metadata::{DependencyKind, MetadataCommand};

mod fixtures;
mod oracle;

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("preflight") => exit_on_err(cmd_preflight()),
        Some("check-layers") => exit_on_err(cmd_check_layers()),
        Some("gen-fixtures") => exit_on_err(fixtures::cmd_gen_fixtures()),
        Some("verify-fixtures") => exit_on_err(fixtures::cmd_verify_fixtures()),
        Some("gen-bif-oracle") => exit_on_err(oracle::gen_bif_oracle()),
        Some("gen-interp-oracle") => exit_on_err(oracle::gen_interp_oracle()),
        Some("gen-process-oracle") => exit_on_err(oracle::gen_process_oracle()),
        Some("gen-mailbox-oracle") => exit_on_err(oracle::gen_mailbox_oracle()),
        Some("gen-gc-oracle") => exit_on_err(oracle::gen_gc_oracle()),
        Some("gen-lists-oracle") => exit_on_err(oracle::gen_lists_oracle()),
        Some("gen-maps-oracle") => exit_on_err(oracle::gen_maps_oracle()),
        Some("gen-persistent-term-oracle") => exit_on_err(oracle::gen_persistent_term_oracle()),
        Some("gen-code-server-oracle") => exit_on_err(oracle::gen_code_server_oracle()),
        Some("gen-ets-oracle") => exit_on_err(oracle::gen_ets_oracle()),
        Some("gen-crypto-oracle") => exit_on_err(oracle::gen_crypto_oracle()),
        Some("gen-all-oracles") => exit_on_err(oracle::gen_all_oracles()),
        Some(unknown) => {
            eprintln!("unknown subcommand: {unknown}");
            usage();
            process::exit(1);
        }
        None => {
            usage();
            process::exit(1);
        }
    }
}

fn exit_on_err(result: Result<(), String>) {
    if let Err(e) = result {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn usage() {
    eprintln!("usage: cargo xtask <subcommand>");
    eprintln!();
    eprintln!("subcommands:");
    eprintln!("  preflight         run the full local CI sweep");
    eprintln!("  check-layers      enforce the layered-architecture rule");
    eprintln!("  gen-fixtures      recompile .beam fixtures via the mise-pinned OTP");
    eprintln!("  gen-bif-oracle     spot-check the BIF oracle against pinned OTP");
    eprintln!("  gen-interp-oracle  spot-check the interp oracle against pinned OTP");
    eprintln!("  gen-process-oracle spot-check the process-lifecycle oracle against pinned OTP");
    eprintln!("  gen-mailbox-oracle spot-check the mailbox oracle against pinned OTP");
    eprintln!("  gen-gc-oracle      spot-check the GC-stress oracle against pinned OTP");
    eprintln!("  gen-lists-oracle   spot-check the lists:* oracle against pinned OTP");
    eprintln!("  gen-maps-oracle    spot-check the maps:* oracle against pinned OTP");
    eprintln!(
        "  gen-persistent-term-oracle  spot-check the persistent_term:* oracle against pinned OTP"
    );
    eprintln!("  gen-code-server-oracle      spot-check the code-server oracle against pinned OTP");
    eprintln!("  gen-ets-oracle     spot-check the ETS oracle against pinned OTP");
    eprintln!("  gen-crypto-oracle  spot-check the crypto:hash oracle against pinned OTP");
    eprintln!("  gen-all-oracles    run every gen-X-oracle and aggregate results");
    eprintln!("  verify-fixtures    verify .erl sha256 matches provenance (read-only; CI-safe)");
}

fn cmd_preflight() -> Result<(), String> {
    let stages: &[(&str, &[&str])] = &[
        ("fmt", &["fmt", "--check", "--all"]),
        ("build", &["build", "--workspace"]),
        (
            "clippy",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        ("test", &["test", "--workspace"]),
        ("xtask check-layers", &["xtask", "check-layers"]),
    ];

    let total_start = Instant::now();
    for (label, args) in stages {
        let stage_start = Instant::now();
        eprintln!("preflight: {label} ...");
        let status = Command::new("cargo")
            .args(*args)
            .status()
            .map_err(|e| format!("failed to spawn cargo for stage `{label}`: {e}"))?;
        if !status.success() {
            return Err(format!(
                "stage `{label}` failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
        eprintln!(
            "preflight: {label} ok ({:.1}s)",
            stage_start.elapsed().as_secs_f32()
        );
    }
    eprintln!(
        "preflight: all required gates green ({:.1}s total)",
        total_start.elapsed().as_secs_f32()
    );
    Ok(())
}

/// The DREAM layer map.
///
/// Layer numbers follow the v0.1 dependency graph in
/// `docs/design/01-architecture.md`. A crate at layer N may depend
/// on workspace crates at layer <= N (same-layer DAGs allowed, no
/// upward dependencies). See ADR 0001.
///
/// Layer 4: foundation -- term layout and loader (consume only erly).
/// Layer 5: subsystems that build on `dreamvm-term` (atom GC, exceptions).
/// Layer 6: IR + BIF surface that consume layer-5 subsystems; v0.3 BIF crates.
/// Layer 7: interpreter + top-level VM facade; v0.3 ETS, code-server, port.
/// Layer 8: CLI binary; v0.3 distribution layer (dreamvm-distribution, dreamvm-node).
///
/// ## Layer-8 fragility (post-mortem #7)
///
/// Three crates currently sit at layer 8: `dreamvm-cli`, `dreamvm-distribution`,
/// and `dreamvm-node`. They form a valid DAG today (cli depends on
/// distribution and node; distribution and node do not depend on cli or each
/// other). However, as soon as `dreamvm` (layer 7) needs to embed a live node
/// -- which the v0.4 G1-equivalent live-node integration test will require --
/// the current assignment breaks: `dreamvm` (7) cannot depend on `dreamvm-node`
/// (8) without an upward-layer violation.
///
/// The right long-term fix is to split the layer-8 cluster:
///   - `dreamvm-distribution` stays at 8 (pure wire-format; no exec loop).
///   - `dreamvm-node` bumps to 9 (has the execution loop; depends on sched).
///   - `dreamvm-cli` bumps to 9 (top-level binary; depends on node).
///   - `dreamvm` stays at 7 (or bumps to 8 if it needs distribution APIs).
///
/// This restructure touches per-crate scope docs and the `docs/design/`
/// architecture doc in addition to this map, so it is deferred until the
/// v0.4 G1-equivalent work adds the first real consumer that triggers the
/// violation. At that point, the layer promotion is a prerequisite and can
/// be done atomically.
///
/// TODO(v0.5): restructure layer-8 cluster when the live-node integration
/// test lands. See post-mortem #7 in the v0.4 memory file.
fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layer 4: foundation crates above erly.
        ("dreamvm-term", 4),
        ("dreamvm-loader", 4),
        // Layer 5: subsystems built on dreamvm-term.
        ("dreamvm-atom-table", 5),
        ("dreamvm-bif-traits", 5),
        ("dreamvm-error", 5),
        ("dreamvm-mailbox", 5),
        ("dreamvm-resources", 5),
        // Timer wheel: deps dreamvm-term (L4) + erly-symbols only. Consumed by
        // dreamvm-process (L6), which owns the per-node wheel.
        ("dreamvm-timer", 5),
        // Layer 6: IR + BIF surface; v0.2 process model + GC; v0.3 BIF crates.
        ("dreamvm-ir", 6),
        ("dreamvm-bif-erlang", 6),
        ("dreamvm-gc", 6),
        ("dreamvm-process", 6),
        ("dreamvm-bif-lists", 6),
        ("dreamvm-bif-maps", 6),
        ("dreamvm-persistent-term", 6),
        ("dreamvm-bif-crypto", 6),
        ("dreamvm-bif-jiffy", 6),
        // Layer 7: interpreter + top-level library facade; v0.2 scheduler; v0.3 ETS + code-server + port.
        ("dreamvm-interp", 7),
        ("dreamvm", 7),
        ("dreamvm-sched", 7),
        ("dreamvm-ets", 7),
        ("dreamvm-code-server", 7),
        ("dreamvm-port", 7),
        // Layer 8: CLI binary; v0.3 distribution layer; v0.4 JIT + pg.
        // NOTE: see the layer-8 fragility comment on this function above.
        ("dreamvm-cli", 8),
        ("dreamvm-distribution", 8),
        ("dreamvm-node", 8),
        ("dreamvm-jit-cranelift", 8),
        ("dreamvm-bif-pg", 8),
        // v0.4 new crates (W0 stub burst).
        // Layer 6: pure BIF crates + type adapter.
        ("dreamvm-types", 6),
        ("dreamvm-bif-asn1", 6),
        ("dreamvm-bif-inet", 6),
        // Layer 7: BIF crates that compose layer-6 BIFs.
        ("dreamvm-rust-process", 7),
        ("dreamvm-bif-ssl", 7),
    ];
    entries.iter().copied().collect()
}

fn cmd_check_layers() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let layers = layer_map();

    // Build-time and test-only crates are exempt from layer enforcement.
    // `xtask` is the build-time runner; `dreamvm-test-harness` and
    // `dreamvm-test-fixtures` are test infrastructure consumed only as
    // [dev-dependencies] of the runtime crates. `dreamvm-bif-macro` is a
    // proc-macro crate (compile-time tooling); it sits outside the runtime
    // layer graph per ADR 0001.
    let excluded: HashSet<&str> = [
        "xtask",
        "dreamvm-test-harness",
        "dreamvm-test-fixtures",
        "dreamvm-bif-macro",
    ]
    .iter()
    .copied()
    .collect();

    let workspace_names: HashSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    let mut errors: Vec<String> = Vec::new();

    for package in metadata.workspace_packages() {
        let name = package.name.as_str();
        if excluded.contains(name) {
            continue;
        }
        let Some(&pkg_layer) = layers.get(name) else {
            errors.push(format!(
                "crate `{name}` is not in the layer map; add it to \
                 `layer_map` in crates/xtask/src/main.rs",
            ));
            continue;
        };

        for dep in &package.dependencies {
            // Dev-dependencies and build-dependencies are exempt: they do
            // not enter the published runtime dep graph. See ADR 0001.
            if dep.kind == DependencyKind::Development || dep.kind == DependencyKind::Build {
                continue;
            }
            let dep_name = dep.name.as_str();
            // We only enforce against workspace crates. External deps
            // are always allowed.
            if !workspace_names.contains(dep_name) {
                continue;
            }
            if excluded.contains(dep_name) {
                continue;
            }
            let Some(&dep_layer) = layers.get(dep_name) else {
                errors.push(format!(
                    "crate `{name}` depends on `{dep_name}`, \
                     which is not in the layer map"
                ));
                continue;
            };
            if dep_layer > pkg_layer {
                errors.push(format!(
                    "upward layer violation: `{name}` (layer {pkg_layer}) \
                     depends on `{dep_name}` (layer {dep_layer})"
                ));
            }
        }
    }

    // ------------------------------------------------------------------
    // Same-layer DAG acyclicity check (post-mortem #8).
    //
    // ADR 0001 permits same-layer edges (crates at the same layer can
    // depend on each other), but that permission only applies to DAGs.
    // A cycle between same-layer crates would mean neither can be built
    // before the other; cargo would fail, but `check-layers` would
    // silently pass without this second check.
    //
    // Algorithm: Kahn's topological sort on the subgraph of same-layer
    // edges. If the sort consumes all nodes, the subgraph is a DAG; if
    // any nodes remain (they are part of a cycle), emit an error.
    // ------------------------------------------------------------------
    if let Err(cycle_err) = check_same_layer_dag(&metadata, &layers, &excluded) {
        errors.push(cycle_err);
    }

    if errors.is_empty() {
        eprintln!("check-layers: ok");
        Ok(())
    } else {
        for err in &errors {
            eprintln!("{err}");
        }
        Err(format!("{} layer violation(s)", errors.len()))
    }
}

/// Check that same-layer edges form a DAG (no cycles).
///
/// Builds a directed graph of edges (A -> B) where layer(A) == layer(B) and
/// A depends on B. Runs Kahn's algorithm to detect cycles.
///
/// Returns `Ok(())` if the same-layer subgraph is acyclic, or `Err(msg)`
/// describing the cycle.
///
/// Post-mortem #8: "No `cargo xtask check-layers` enforcement of same-layer
/// DAG acyclicity."
fn check_same_layer_dag(
    metadata: &cargo_metadata::Metadata,
    layers: &HashMap<&str, u32>,
    excluded: &HashSet<&str>,
) -> Result<(), String> {
    // Build the same-layer adjacency lists.
    // `adj[a]` = set of packages that `a` depends on at the same layer.
    let mut adj: HashMap<String, HashSet<String>> = HashMap::new();
    let mut in_degree: HashMap<String, usize> = HashMap::new();

    // Initialise every in-scope package with in_degree 0.
    for package in metadata.workspace_packages() {
        let name = package.name.as_str();
        if excluded.contains(name) || !layers.contains_key(name) {
            continue;
        }
        adj.entry(name.to_string()).or_default();
        in_degree.entry(name.to_string()).or_insert(0);
    }

    let workspace_names: HashSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    for package in metadata.workspace_packages() {
        let name = package.name.as_str();
        if excluded.contains(name) || !layers.contains_key(name) {
            continue;
        }
        let pkg_layer = layers[name];

        for dep in &package.dependencies {
            if dep.kind == cargo_metadata::DependencyKind::Development
                || dep.kind == cargo_metadata::DependencyKind::Build
            {
                continue;
            }
            let dep_name = dep.name.as_str();
            if !workspace_names.contains(dep_name)
                || excluded.contains(dep_name)
                || !layers.contains_key(dep_name)
            {
                continue;
            }
            let dep_layer = layers[dep_name];
            if dep_layer == pkg_layer {
                // Same-layer edge: `name` depends on `dep_name`.
                adj.entry(name.to_string())
                    .or_default()
                    .insert(dep_name.to_string());
                *in_degree.entry(dep_name.to_string()).or_insert(0) += 1;
            }
        }
    }

    // Kahn's algorithm: process nodes with in_degree == 0.
    let mut queue: std::collections::VecDeque<String> = in_degree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(n, _)| n.clone())
        .collect();
    let mut processed = 0usize;
    let total = in_degree.len();

    while let Some(node) = queue.pop_front() {
        processed += 1;
        for neighbor in adj.get(&node).cloned().unwrap_or_default() {
            let deg = in_degree.entry(neighbor.clone()).or_insert(0);
            if *deg > 0 {
                *deg -= 1;
                if *deg == 0 {
                    queue.push_back(neighbor);
                }
            }
        }
    }

    if processed == total {
        Ok(())
    } else {
        // Nodes remaining in in_degree with degree > 0 are part of a cycle.
        let cycle_nodes: Vec<String> = in_degree
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(n, _)| n)
            .collect();
        let mut sorted_nodes = cycle_nodes;
        sorted_nodes.sort();
        Err(format!(
            "same-layer cycle detected among: {}. \
             Same-layer edges must form a DAG (ADR 0001).",
            sorted_nodes.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify the workspace has no same-layer cycles.
    ///
    /// This test runs `cargo metadata` and checks the actual workspace. It
    /// documents the post-mortem #8 requirement and will fail loudly if a
    /// cycle is introduced.
    #[test]
    fn workspace_same_layer_edges_are_acyclic() {
        let metadata = cargo_metadata::MetadataCommand::new()
            .exec()
            .expect("cargo metadata must succeed in the workspace");
        let layers = layer_map();
        let excluded: HashSet<&str> = [
            "xtask",
            "dreamvm-test-harness",
            "dreamvm-test-fixtures",
            "dreamvm-bif-macro",
        ]
        .iter()
        .copied()
        .collect();

        let result = check_same_layer_dag(&metadata, &layers, &excluded);
        assert!(
            result.is_ok(),
            "same-layer cycle detected in workspace: {:?}",
            result.err()
        );
    }
}
