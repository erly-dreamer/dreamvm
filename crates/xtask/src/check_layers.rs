//! Layer-rule enforcement (ADR 0001): the authoritative layer map, the excluded-crate set, and the upward-edge and same-layer-DAG checks.

use std::collections::{HashMap, HashSet};

use cargo_metadata::{DependencyKind, MetadataCommand};

/// The DREAM layer map.
///
/// Layer numbers follow `docs/design/architecture.md`. A crate at layer N
/// may depend on workspace crates at layer <= N (same-layer DAGs allowed, no
/// upward dependencies). See ADR 0001.
///
/// Layer 4: foundation: term layout and loader (consume only erly).
/// Layer 5: subsystems that build on foundation crates (atom admission,
/// exceptions, and backend-neutral native-code contracts).
/// Layer 6: IR, processes, GC, and BIF implementations.
/// Layer 7: interpreter, scheduler, VM facade, ETS, code server, and ports.
/// Layer 8: host and protocol adapters.
/// Layer 9: node coordinator (dreamvm-node) + CLI binary (dreamvm-cli).
/// Layer 10: external Rust SDK facade (dreamvm-native).
///
/// ## Layer split: distribution (8) vs node + CLI (9)
///
/// `dreamvm-distribution` is layer 8: it is a pure wire-format /
/// protocol crate with no execution loop. Its direct consumers (layer 7 crates
/// such as `dreamvm-sched` and eventually `dreamvm`) can depend on it without
/// an upward-layer violation.
///
/// `dreamvm-node` is layer 9: it has the coordinator execution loop and
/// depends on `dreamvm-distribution` (layer 8, downward) plus `dreamvm-process`
/// (layer 6, downward). The scheduler can depend on the wire protocol without
/// depending upward on the coordinator, while the coordinator can compose the
/// scheduler-facing drive step without a cycle.
///
/// `dreamvm-cli` is also layer 9 and depends on `dreamvm-node` through an
/// acyclic same-layer edge. Nothing in `dreamvm-node` depends on the CLI.
pub(crate) fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layer 4: foundation crates above erly.
        ("dreamvm-alloc", 4),
        ("dreamvm-term", 4),
        ("dreamvm-loader", 4),
        ("dreamvm-core-word", 4),
        // Layer 5: subsystems built on dreamvm-term / dreamvm-core-word.
        ("dreamvm-core-heap", 5),
        ("dreamvm-core-bif", 5),
        ("dreamvm-atom-table", 5),
        ("dreamvm-bif-traits", 5),
        ("dreamvm-error", 5),
        // Backend-neutral native entry/context vocabulary and deterministic
        // persistent artifact identity. Deps: dreamvm-loader (L4) only among
        // workspace runtime crates. Object emission and invocation stay above.
        ("dreamvm-native-code", 5),
        // v0.7 NIF-2: the typed conversion layer (Decode/Encode since v0.8 B1). Deps:
        // dreamvm-term (L4) + dreamvm-error (L5, same-layer DAG) + erly-symbols.
        // Env-free and process-tier-free: the public NIF-author conversion
        // surface, deliberately BELOW dreamvm-bif-traits so the #[bif] macro may
        // later depend up onto it for argument conversion without a cycle.
        ("dreamvm-nif", 5),
        // v0.8 C2: the native messaging vocabulary (Delivery / classify /
        // ReplyTo / Request / Dest / IntoDest / gen_call wire helper). Deps:
        // dreamvm-term (L4) + dreamvm-nif / dreamvm-bif-traits / dreamvm-error
        // (all L5, same-layer DAG). Sits at L5 because it composes the codec
        // (dreamvm-nif) with the call context (dreamvm-bif-traits) into the
        // messaging surface every service tier (host-runtime, Node, SDK) wraps;
        // the layer map's own comment anticipated upward-onto-nif edges.
        ("dreamvm-messaging", 5),
        // v0.8 D3: the fiber process tier (corosensei-as-trap-future, the
        // Fiber handle, the suspend verbs). Deps today: dreamvm-term (L4) +
        // dreamvm-error (L5, same-layer DAG) + corosensei. Grows same-layer
        // edges onto dreamvm-bif-traits / dreamvm-messaging as the verbs
        // land (the scope doc names the full planned set); host-runtime (L8)
        // wires the ProcessSpec::fiber spawn factory above it.
        ("dreamvm-fiber", 5),
        ("dreamvm-resources", 5),
        // ETF conversion + term_to_binary/binary_to_term codec. Deps:
        // erly-etf (L2), dreamvm-term (L4), dreamvm-atom-table (L5, same-layer
        // DAG). Sits below both consumers: dreamvm-bif-erlang (L6) for the
        // term_to_binary / binary_to_term BIFs, and dreamvm-distribution (L8)
        // which delegates its term_conv to this crate. B.5.
        ("dreamvm-etf", 5),
        // Timer wheel: deps dreamvm-term (L4) + erly-symbols only. Consumed by
        // dreamvm-process (L6), which owns the per-node wheel.
        ("dreamvm-timer", 5),
        // Shared trace primitives. Deps dreamvm-term (L4)
        // + erly-symbols only: the container-independent core (F_TRACE_* flag
        // types, per-MFA match-spec storage + session registries, trace-message
        // timestamp builders). Consumed by dreamvm-bif-erlang (L6), dreamvm-interp
        // (L7), and dreamvm-sched (L7); the VmRegistries-coupled emit helpers +
        // BIF surface stay in dreamvm-bif-erlang. Pinned at L5 by its dep set, so
        // it sits below every trace consumer without a cycle.
        ("dreamvm-trace", 5),
        // Layer 6: IR + BIF surface; v0.2 process model + GC; v0.3 BIF crates.
        ("dreamvm-core-code", 6),
        ("dreamvm-ir", 6),
        ("dreamvm-bif-erlang", 6),
        ("dreamvm-gc", 6),
        ("dreamvm-process", 6),
        ("dreamvm-bif-lists", 6),
        ("dreamvm-bif-maps", 6),
        ("dreamvm-persistent-term", 6),
        ("dreamvm-bif-crypto", 6),
        ("dreamvm-bif-zstd", 6),
        ("dreamvm-bif-jiffy", 6),
        // v0.5 Phase 1: prim_file:* + erl_prim_loader:read_file/1 BIFs.
        ("dreamvm-bif-file", 6),
        // v0.6 native password-hashing surface (no-C-NIF-ABI strategy).
        // Argon2id + bcrypt + scrypt with PHC/$2b$ output format.
        // Layer 6: pure BIF computation, no async, no I/O beyond OS entropy.
        ("dreamvm-bif-password", 6),
        // v0.6 observability: native-Rust /proc backend for OTP os_mon
        // (cpu_sup/memsup). Layer 6: BIF surface over std::fs /proc reads --
        // no async, no block_on (the same posture OTP takes reading /proc).
        ("dreamvm-bif-os-mon", 6),
        // Layer 7: interpreter + top-level library facade; v0.2 scheduler; v0.3 ETS + code-server + port.
        // Backend-neutral native-statepoint schema and verifier. Deps:
        // dreamvm-ir (L6) only. Cranelift producers sit above it, while the
        // later scheduler-owned runtime capability consumes its verified data.
        ("dreamvm-native-statepoint", 7),
        ("dreamvm-core-actor", 7),
        ("dreamvm-interp", 7),
        ("dreamvm", 7),
        ("dreamvm-sched", 7),
        ("dreamvm-ets", 7),
        ("dreamvm-code-server", 7),
        // ADR 0039: synchronous, safe-Rust, sans-I/O envelope over opaque
        // relocatable IR payloads. Deps: dreamvm-loader (L4), dreamvm-ir (L6),
        // and erly-symbols. Source selection and code admission stay in the
        // acyclic same-layer code-server consumer added by a later slice.
        ("dreamvm-boot-image", 7),
        ("dreamvm-port", 7),
        ("dreamvm-core-exec", 7),
        // Layer 8: distribution wire-format crate; v0.4 JIT + pg.
        // dreamvm-distribution is pure protocol; no execution loop.
        // Layer-7 crates can depend on it without upward violations.
        ("dreamvm-distribution", 8),
        ("dreamvm-core-jit", 8),
        ("dreamvm-jit-cranelift", 8),
        ("dreamvm-bif-pg", 8),
        // Public application packer shared by Rust build scripts and the CLI.
        // It depends on code-server validation (7) and feeds composition (9).
        ("dreamvm-build", 8),
        // Layer 9: node coordinator + CLI binary.
        // dreamvm-node depends on lower layers; dreamvm-cli depends on it through
        // an acyclic same-layer edge.
        ("dreamvm-node", 9),
        ("dreamvm-cli", 9),
        // v0.4 new crates (W0 stub burst).
        // Layer 6: pure BIF crates.
        ("dreamvm-bif-asn1", 6),
        ("dreamvm-bif-inet", 6),
        // Layer 7: BIF crates that compose layer-6 BIFs.
        ("dreamvm-rust-process", 7),
        // v0.6 ADR 0015 C1: the push-only NodeSubstrate impl (DreamSubstrateTx)
        // + the HostOp wire enum. Cargo deps top out at dreamvm-process (6)
        // downward (PidGenerator for local_pid) plus dreamvm-etf (5) /
        // dreamvm-atom-table (5) for the reply term conversion. It does NOT
        // name dreamvm-sched: the scheduler DRAINS its HostOp channel (the
        // consumer-side edge, exactly as dreamvm-host-runtime avoids a
        // dreamvm-sched edge by exposing a receiver the scheduler holds).
        // Pinned at 7 by PLACEMENT alongside dreamvm-rust-process: it is the
        // process-substrate adapter, consumed by the scheduler drain (7, C2)
        // and the host supervision (8, C3).
        ("dreamvm-node-substrate", 7),
        // v0.5 new crates (W0 stub burst; not workspace members until W0).
        // Layer 7: boot/config/logging atop the runtime + process/scheduler tier.
        // config + env BIFs and the logging backend all depend downward on
        // layer-6/7 crates and are consumed by the CLI (9). ADR 0012:
        // dreamvm-application is retired by ADR 0012.
        ("dreamvm-config", 7),
        ("dreamvm-logging", 7),
        // Layer 8: pg host adapter. Depends downward on dreamvm-rust-process /
        // dreamvm-sched (7) + erly-pg-host-core; consumed same-layer by
        // dreamvm-bif-pg (8). Layer 9 would force bif-pg(8) to depend upward.
        ("dreamvm-host-runtime", 8),
        // Layer 9: cross-node hot reload 2PC coordinator (v0.5 D2). A pure
        // sans-io state machine with ZERO dreamvm-node dependency: its Cargo
        // deps top out at dreamvm-code-server (7) + dreamvm-loader (4) downward.
        // Pinned at L9 by PLACEMENT, not by a dependency edge: it is the
        // protocol brain for the future G1 cluster-server driver that WILL own
        // dreamvm-node's gossip transport + nodedown signal. No same-layer edge
        // to dreamvm-node today.
        ("dreamvm-code-server-cluster", 9),
        // Layer 10: the SDK assembly crate (v0.8 C3b). A new TOP assembly layer.
        // dreamvm-native is PURE re-export: it depends UP-the-stack on
        // dreamvm-host-runtime (8) + dreamvm-sched (7) plus the L5 author
        // surfaces (dreamvm-nif / dreamvm-messaging / dreamvm-bif-traits) and
        // external erly cores, and NOTHING depends on it. Pinned above every
        // runtime crate so the one-dependency author surface can name any of
        // them without a same-layer cycle; nothing sits above it.
        ("dreamvm-native", 10),
        // Public SDK consumer; same-layer acyclic edge onto dreamvm-native.
        ("dreamvm-liveview", 10),
    ];
    entries.iter().copied().collect()
}

/// Crates exempt from layer enforcement (examples / build-time / test-only / proc-macro).
///
/// `xtask` is the build-time runner; `dreamvm-test-harness`,
/// `dreamvm-test-fixtures`, `dreamvm-test-toolchain`, `dreamvm-test-epmd`, and
/// `dreamvm-test` (the public
/// out-of-tree embedded-VM facade) are test infrastructure consumed only as
/// [dev-dependencies] of the runtime crates (or, for the facade, out-of-tree);
/// `dreamvm-bif-macro` / `dreamvm-test-macro` are proc-macro crates
/// (compile-time tooling); and
/// `dreamvm-acceptance` drives the shipped `dreamvm-cli` binary as OS processes
/// over real sockets. All sit outside the runtime layer graph per ADR 0001.
///
/// Single source of truth so `cmd_check_layers`, the same-layer-DAG check, and
/// the coverage test agree on the exempt set.
pub(crate) fn layer_excluded_crates() -> HashSet<&'static str> {
    [
        "xtask",
        "dreamvm-test-harness",
        "dreamvm-test-fixtures",
        "dreamvm-test-toolchain",
        "dreamvm-test-epmd",
        "dreamvm-test",
        "dreamvm-test-macro",
        // Linked application fixture used only by runtime consumer tests.
        // Its Rustler registration is application code, not a VM layer.
        "linked-rustler-consumer",
        "dreamvm-bif-macro",
        "dreamvm-nif-derive",
        "dreamvm-liveview-macro",
        "dreamvm-acceptance",
        // Rustler compatibility shim + its macro crate: compile-time compat
        // tooling that lowers to `#[bif]`, outside the runtime layer graph.
        // The facade's package name is `rustler` (required for the Cargo
        // `[patch]` swap); the directory is `crates/dreamvm-rustler-shim`.
        "rustler",
        "dreamvm-rustler-macros",
    ]
    .iter()
    .copied()
    .collect()
}

/// Detect upward layer violations in a workspace dependency graph.
///
/// Pure logic, decoupled from `cargo_metadata` so it can be exercised with a
/// planted graph. `deps_by_crate` maps each in-workspace crate to its
/// runtime (non-dev/non-build) workspace dependency names. Returns one error
/// string per problem: a crate missing from the layer map, a dependency
/// missing from the layer map, or a dependency that sits at a higher layer
/// than its dependent (the upward violation ADR 0001 forbids).
pub(crate) fn check_upward_violations(
    layers: &HashMap<&str, u32>,
    excluded: &HashSet<&str>,
    workspace_names: &HashSet<String>,
    deps_by_crate: &[(String, Vec<String>)],
) -> Vec<String> {
    let mut errors: Vec<String> = Vec::new();

    for (name, deps) in deps_by_crate {
        let name = name.as_str();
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

        for dep_name in deps {
            let dep_name = dep_name.as_str();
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

    errors
}

pub(crate) fn cmd_check_layers() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let layers = layer_map();
    let excluded = layer_excluded_crates();

    let workspace_names: HashSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    // Collect each crate's runtime (non-dev/non-build) workspace dependencies,
    // then run the pure violation check.
    let deps_by_crate: Vec<(String, Vec<String>)> = metadata
        .workspace_packages()
        .iter()
        .map(|package| {
            let deps = package
                .dependencies
                .iter()
                .filter(|dep| {
                    // Dev-dependencies and build-dependencies are exempt: they
                    // do not enter the published runtime dep graph. See ADR 0001.
                    dep.kind != DependencyKind::Development && dep.kind != DependencyKind::Build
                })
                .map(|dep| dep.name.to_string())
                .collect();
            (package.name.to_string(), deps)
        })
        .collect();

    let mut errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);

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
pub(crate) fn check_same_layer_dag(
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
        let excluded = layer_excluded_crates();

        let result = check_same_layer_dag(&metadata, &layers, &excluded);
        assert!(
            result.is_ok(),
            "same-layer cycle detected in workspace: {:?}",
            result.err()
        );
    }

    /// Every workspace crate must appear in `layer_map` (or be on the exempt
    /// list). The layer map is the authoritative layer assignment for the whole
    /// workspace; a crate missing from it makes `check-layers` emit a "not in
    /// the layer map" error. This test catches a freshly-added crate that was
    /// never given a layer: before it ever reaches the `just gate` run.
    #[test]
    fn every_workspace_crate_is_in_layer_map_or_excluded() {
        let metadata = cargo_metadata::MetadataCommand::new()
            .exec()
            .expect("cargo metadata must succeed in the workspace");
        let layers = layer_map();
        let excluded = layer_excluded_crates();

        let missing: Vec<String> = metadata
            .workspace_packages()
            .iter()
            .map(|p| p.name.to_string())
            .filter(|name| !excluded.contains(name.as_str()) && !layers.contains_key(name.as_str()))
            .collect();

        assert!(
            missing.is_empty(),
            "workspace crate(s) absent from layer_map (and not excluded): {missing:?}. \
             Add each to `layer_map` in crates/xtask/src/main.rs or to \
             `layer_excluded_crates` if it is build/test-only."
        );
    }

    /// `check_upward_violations` must flag a planted upward edge: a low-layer
    /// crate depending on a higher-layer crate. This is the exact violation
    /// ADR 0001 forbids and the gate exists to catch.
    #[test]
    fn check_upward_violations_flags_planted_upward_edge() {
        let layers: HashMap<&str, u32> =
            [("low-crate", 4), ("high-crate", 7)].into_iter().collect();
        let excluded: HashSet<&str> = HashSet::new();
        let workspace_names: HashSet<String> = ["low-crate", "high-crate"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        // low-crate (layer 4) depends on high-crate (layer 7): upward violation.
        let deps_by_crate = vec![
            ("low-crate".to_string(), vec!["high-crate".to_string()]),
            ("high-crate".to_string(), vec![]),
        ];

        let errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);
        assert_eq!(
            errors.len(),
            1,
            "expected exactly one violation: {errors:?}"
        );
        assert!(
            errors[0].contains("upward layer violation")
                && errors[0].contains("low-crate")
                && errors[0].contains("high-crate"),
            "violation message must name the offending edge: {errors:?}"
        );
    }

    /// The mirror case: a downward edge (high layer -> low layer) is allowed
    /// and produces no violation. Guards against a sign-flip regression in the
    /// comparison that would make the gate reject every legal dependency.
    #[test]
    fn check_upward_violations_allows_downward_edge() {
        let layers: HashMap<&str, u32> =
            [("low-crate", 4), ("high-crate", 7)].into_iter().collect();
        let excluded: HashSet<&str> = HashSet::new();
        let workspace_names: HashSet<String> = ["low-crate", "high-crate"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        // high-crate (7) depends on low-crate (4): cleanly downward, no error.
        let deps_by_crate = vec![
            ("high-crate".to_string(), vec!["low-crate".to_string()]),
            ("low-crate".to_string(), vec![]),
        ];

        let errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);
        assert!(
            errors.is_empty(),
            "downward dependency must not produce a violation: {errors:?}"
        );
    }
}
