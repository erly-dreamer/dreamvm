//! Layer-rule enforcement (ADR 0001): the authoritative layer map, the excluded-crate set, and the upward-edge and same-layer-DAG checks.

use std::collections::{HashMap, HashSet};

use cargo_metadata::{DependencyKind, MetadataCommand};

/// The DREAM layer map.
///
/// Layer numbers follow `docs/design/architecture.md`. A crate at layer N
/// may depend on workspace crates at layer <= N (same-layer DAGs allowed, no
/// upward dependencies). See ADR 0001.
///
/// Layer 4: foundation: allocation-origin provider (`dreamvm-alloc`),
///          tagged immediate/header vocabulary (`dreamvm-core-word`), and
///          process-wide OS signal ownership (`dreamvm-os-signal`).
/// Layer 5: process/off-heap/ETS/persistent-term memory (`dreamvm-core-heap`),
///          single-register BIF ABI (`dreamvm-core-bif`), cold resources
///          (`dreamvm-resources`), typed NIF codec (`dreamvm-nif`), and
///          zero-AST ETF wire codec (`dreamvm-etf`).
/// Layer 6: 64-bit bytecode loader, code server, and runtime/application
///          bundles (`dreamvm-core-code`), build-time embedded OTP and Elixir
///          archives (`dreamvm-embedded-bundles`), plus stdlib/OTP BIF crates.
/// Layer 7: actor kernel and substrate (`dreamvm-core-actor`), stackful fiber
///          home (`dreamvm-fiber`), bytecode interpreter and multi-scheduler
///          cluster (`dreamvm-core-exec`), ETS (`dreamvm-ets`), ports
///          (`dreamvm-port`), config (`dreamvm-config`), and logging
///          (`dreamvm-logging`).
/// Layer 8: Cranelift JIT and W^X loader (`dreamvm-core-jit`), distribution
///          wire engine (`dreamvm-distribution`), and live dev reload
///          (`dreamvm-dev-reload`).
/// Layer 9: VM facade (`dreamvm`), polyglot host runtime
///          (`dreamvm-host-runtime`), application builder (`dreamvm-build`),
///          distributed node coordinator (`dreamvm-node`), cluster reload
///          coordinator (`dreamvm-code-server-cluster`), deployed binary
///          runner (`dreamvm-runner`), and developer CLI (`dreamvm-cli`).
/// Layer 10: external Rust SDK (`dreamvm-native`) and LiveView surface
///           (`dreamvm-liveview`).
pub(crate) fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layers 1..8: erly foundation, format, syntax, type, forensics, and wire crates.
        // Strictly below DREAM runtime crates (layers 10..16) so erly-* never depends upward on dreamvm-*.
        ("erly-symbols", 1),
        ("erly-term-hash", 1),
        ("erly-beam-format", 2),
        ("erly-boot-script", 2),
        ("erly-companion-beams", 2),
        ("erly-cookie", 2),
        ("erly-dets", 2),
        ("erly-disk-log", 2),
        ("erly-erl-ast", 2),
        ("erly-elixir-dbgi", 2),
        ("erly-erl-term", 2),
        ("erly-ei-term", 2),
        ("erly-ei-print", 2),
        ("erly-etf", 2),
        ("erly-packet", 2),
        ("erly-io-lib", 2),
        ("erly-gleam-cache", 2),
        ("erly-source", 2),
        ("erly-types", 2),
        ("erly-appup", 3),
        ("erly-erl-rewrite", 3),
        ("erly-dialect", 3),
        ("erly-relup", 3),
        ("erly-release", 3),
        ("erly-beam-diff", 3),
        ("erly-beam-disasm", 3),
        ("erly-epmd", 3),
        ("erly-project", 3),
        ("erly-spec", 3),
        ("erly-app-resource", 3),
        ("erly-config", 3),
        ("erly-edoc", 3),
        ("erly-exdoc", 3),
        ("erly-elixir-quoted", 3),
        ("erly-elixir-spec", 3),
        ("erly-core-erlang", 3),
        ("erly-crashdump", 3),
        ("erly-crashdump-encode", 3),
        ("erly-trace-events", 3),
        ("erly-types-stdlib", 3),
        ("erly-inet-opts", 3),
        ("erly-mnesia", 3),
        ("erly-fprof", 3),
        ("erly-eprof", 3),
        ("erly-cprof", 3),
        ("erly-ets-snapshot", 3),
        ("erly-cover", 3),
        ("erly-msacc", 3),
        ("erly-instrument", 3),
        ("erly-cover-types", 4),
        ("erly-behaviours", 4),
        ("erly-project-lock", 4),
        ("erly-dist-pool-types", 4),
        ("erly-erldist", 4),
        ("erly-epmd-host-core", 4),
        ("erly-project-probe", 4),
        ("erly-rpc", 4),
        ("erly-spec-lower", 4),
        ("erly-tracer-client", 4),
        ("erly-ttb", 4),
        ("erly-app-runtime", 4),
        ("erly-pg", 4),
        ("erly-global", 4),
        ("erly-supervisor", 4),
        ("erly-sys", 4),
        ("erly-net-kernel", 4),
        ("erly-persistent-term", 4),
        ("erly-code", 4),
        ("erly-port-info", 4),
        ("erly-file", 4),
        ("erly-process-info", 4),
        ("erly-system-info", 4),
        ("erly-epmd-blocking", 5),
        ("erly-epmd-tokio", 5),
        ("erly-epmd-host-tokio", 5),
        ("erly-erldist-tokio", 5),
        ("erly-erldist-tls-tokio", 5),
        ("erly-erldist-quic", 5),
        ("erly-erldist-blocking", 5),
        ("erly-erldist-tls-blocking", 5),
        ("erly-rpc-blocking", 5),
        ("erly-rpc-tokio", 5),
        ("erly-code-server-model", 5),
        ("erly-childspec", 5),
        ("erly-trace-blocking", 5),
        ("erly-instrument-blocking", 5),
        ("erly-msacc-blocking", 5),
        ("erly-msacc-tokio", 5),
        ("erly-cprof-blocking", 5),
        ("erly-cprof-tokio", 5),
        ("erly-eprof-blocking", 5),
        ("erly-eprof-tokio", 5),
        ("erly-fprof-blocking", 5),
        ("erly-fprof-tokio", 5),
        ("erly-instrument-tokio", 5),
        ("erly-trace-tokio", 5),
        ("erly-app-runtime-blocking", 5),
        ("erly-app-runtime-tokio", 5),
        ("erly-pg-blocking", 5),
        ("erly-pg-tokio", 5),
        ("erly-global-blocking", 5),
        ("erly-global-tokio", 5),
        ("erly-supervisor-blocking", 5),
        ("erly-supervisor-tokio", 5),
        ("erly-sys-blocking", 5),
        ("erly-sys-tokio", 5),
        ("erly-net-kernel-blocking", 5),
        ("erly-net-kernel-tokio", 5),
        ("erly-persistent-term-blocking", 5),
        ("erly-persistent-term-tokio", 5),
        ("erly-code-blocking", 5),
        ("erly-code-tokio", 5),
        ("erly-port-info-blocking", 5),
        ("erly-port-info-tokio", 5),
        ("erly-file-blocking", 5),
        ("erly-file-tokio", 5),
        ("erly-process-info-blocking", 5),
        ("erly-process-info-tokio", 5),
        ("erly-system-info-blocking", 5),
        ("erly-system-info-tokio", 5),
        ("erly-anchor", 6),
        ("erly-dist-pool-blocking", 6),
        ("erly-dist-pool-tokio", 6),
        ("erly-cluster", 6),
        ("erly-cluster-mutate", 6),
        ("erly-cluster-strategy", 6),
        ("erly-node-substrate", 6),
        ("erly-anchor-tokio", 7),
        ("erly-cluster-fanout", 7),
        ("erly-cluster-blocking", 7),
        ("erly-cluster-tokio", 7),
        ("erly-cover-blocking", 7),
        ("erly-cover-tokio", 7),
        ("erly-node-blocking", 7),
        ("erly-node-tokio", 7),
        ("erly-genserver-core", 8),
        ("erly-genserver-blocking", 8),
        ("erly-genserver-tokio", 8),
        ("erly-supervisor-host-core", 8),
        ("erly-supervisor-host-blocking", 8),
        ("erly-supervisor-host-tokio", 8),
        ("erly-pg-host-core", 8),
        ("erly-pg-host-blocking", 8),
        ("erly-pg-host-tokio", 8),
        ("erly-erpc-host-core", 8),
        ("erly-erpc-host-blocking", 8),
        ("erly-erpc-host-tokio", 8),
        ("erly-code-host-core", 8),
        ("erly-code-host-blocking", 8),
        ("erly-code-host-tokio", 8),
        ("erly-global-host-core", 8),
        ("erly-global-host-blocking", 8),
        ("erly-global-host-tokio", 8),
        ("erly-io-host-core", 8),
        ("erly-io-host-blocking", 8),
        ("erly-io-host-tokio", 8),
        ("erly-file-host-core", 8),
        ("erly-file-host-blocking", 8),
        ("erly-file-host-tokio", 8),
        // Layers 10..16: DREAM runtime, BIF, execution, JIT, cluster, CLI, and SDK crates.
        ("dreamvm-alloc", 10),
        ("dreamvm-core-word", 10),
        ("dreamvm-os-signal", 10),
        ("dreamvm-core-heap", 11),
        ("dreamvm-core-bif", 11),
        ("dreamvm-nif", 11),
        ("dreamvm-resources", 11),
        ("dreamvm-etf", 11),
        ("dreamvm-core-code", 12),
        ("dreamvm-embedded-bundles", 12),
        ("dreamvm-bif-erlang", 12),
        ("dreamvm-bif-lists", 12),
        ("dreamvm-bif-maps", 12),
        ("dreamvm-bif-crypto", 12),
        ("dreamvm-bif-zstd", 12),
        ("dreamvm-bif-jiffy", 12),
        ("dreamvm-bif-file", 12),
        ("dreamvm-bif-password", 12),
        ("dreamvm-bif-os-mon", 12),
        ("dreamvm-bif-asn1", 12),
        ("dreamvm-bif-inet", 12),
        ("dreamvm-core-actor", 13),
        ("dreamvm-fiber", 13),
        ("dreamvm-core-exec", 13),
        ("dreamvm-ets", 13),
        ("dreamvm-port", 13),
        ("dreamvm-config", 13),
        ("dreamvm-logging", 13),
        ("dreamvm-core-jit", 14),
        ("dreamvm-distribution", 14),
        ("dreamvm-dev-reload", 14),
        ("dreamvm", 15),
        ("dreamvm-host-runtime", 15),
        ("dreamvm-build", 15),
        ("dreamvm-node", 15),
        ("dreamvm-code-server-cluster", 15),
        ("dreamvm-runner", 15),
        ("dreamvm-cli", 15),
        ("dreamvm-native", 16),
        ("dreamvm-liveview", 16),
    ];
    entries.iter().copied().collect()
}

/// Crates exempt from layer enforcement (examples / build-time / test-only / proc-macro).
pub(crate) fn layer_excluded_crates() -> HashSet<&'static str> {
    [
        "xtask",
        "erly-otp-harness",
        "erly-node-substrate-conformance",
        "dreamvm-test-harness",
        "dreamvm-test-fixtures",
        "dreamvm-test-toolchain",
        "dreamvm-test-epmd",
        "dreamvm-test",
        "dreamvm-test-macro",
        "linked-rustler-consumer",
        "dreamvm-bif-macro",
        "dreamvm-nif-derive",
        "dreamvm-liveview-macro",
        "dreamvm-acceptance",
        "rustler",
        "dreamvm-rustler-macros",
    ]
    .iter()
    .copied()
    .collect()
}

/// Detect upward layer violations in a workspace dependency graph.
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
                 `layer_map` in crates/xtask/src/check_layers.rs",
            ));
            continue;
        };

        for dep_name in deps {
            let dep_name = dep_name.as_str();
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

    let deps_by_crate: Vec<(String, Vec<String>)> = metadata
        .workspace_packages()
        .iter()
        .map(|package| {
            let deps = package
                .dependencies
                .iter()
                .filter(|dep| {
                    dep.kind != DependencyKind::Development && dep.kind != DependencyKind::Build
                })
                .map(|dep| dep.name.to_string())
                .collect();
            (package.name.to_string(), deps)
        })
        .collect();

    let mut errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);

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
pub(crate) fn check_same_layer_dag(
    metadata: &cargo_metadata::Metadata,
    layers: &HashMap<&str, u32>,
    excluded: &HashSet<&str>,
) -> Result<(), String> {
    let mut adj: HashMap<String, HashSet<String>> = HashMap::new();
    let mut in_degree: HashMap<String, usize> = HashMap::new();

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
                adj.entry(name.to_string())
                    .or_default()
                    .insert(dep_name.to_string());
                *in_degree.entry(dep_name.to_string()).or_insert(0) += 1;
            }
        }
    }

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
        let mut sorted_nodes: Vec<String> = in_degree
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(n, _)| n)
            .collect();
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
             Add each to `layer_map` in crates/xtask/src/check_layers.rs or to \
             `layer_excluded_crates` if it is build/test-only."
        );
    }

    #[test]
    fn check_upward_violations_flags_planted_upward_edge_on_core_spine() {
        let layers = layer_map();
        let excluded = layer_excluded_crates();
        let workspace_names: HashSet<String> = [
            "dreamvm-core-word",
            "dreamvm-core-heap",
            "dreamvm-core-bif",
            "dreamvm-core-code",
            "dreamvm-core-actor",
            "dreamvm-core-exec",
            "dreamvm-core-jit",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();

        // `dreamvm-core-word` (L4) illegally depending on `dreamvm-core-exec` (L7).
        let deps_by_crate = vec![
            (
                "dreamvm-core-word".to_string(),
                vec!["dreamvm-core-exec".to_string()],
            ),
            ("dreamvm-core-exec".to_string(), vec![]),
        ];

        let errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);
        assert_eq!(
            errors.len(),
            1,
            "expected exactly one violation: {errors:?}"
        );
        assert!(
            errors[0].contains("upward layer violation")
                && errors[0].contains("dreamvm-core-word")
                && errors[0].contains("dreamvm-core-exec"),
            "violation message must name the offending edge: {errors:?}"
        );
    }

    #[test]
    fn check_upward_violations_allows_core_spine_and_fiber_downward_and_same_layer_edges() {
        let layers = layer_map();
        let excluded = layer_excluded_crates();
        let workspace_names: HashSet<String> = [
            "dreamvm-core-word",
            "dreamvm-core-heap",
            "dreamvm-core-bif",
            "dreamvm-core-code",
            "dreamvm-core-actor",
            "dreamvm-fiber",
            "dreamvm-core-exec",
            "dreamvm-core-jit",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();

        let deps_by_crate = vec![
            ("dreamvm-core-word".to_string(), vec![]),
            (
                "dreamvm-core-heap".to_string(),
                vec!["dreamvm-core-word".to_string()],
            ),
            (
                "dreamvm-core-bif".to_string(),
                vec![
                    "dreamvm-core-word".to_string(),
                    "dreamvm-core-heap".to_string(),
                ],
            ),
            (
                "dreamvm-core-code".to_string(),
                vec![
                    "dreamvm-core-word".to_string(),
                    "dreamvm-core-heap".to_string(),
                    "dreamvm-core-bif".to_string(),
                ],
            ),
            (
                "dreamvm-core-actor".to_string(),
                vec![
                    "dreamvm-core-word".to_string(),
                    "dreamvm-core-heap".to_string(),
                    "dreamvm-core-code".to_string(),
                ],
            ),
            (
                "dreamvm-fiber".to_string(),
                vec!["dreamvm-core-actor".to_string()],
            ),
            (
                "dreamvm-core-exec".to_string(),
                vec![
                    "dreamvm-core-word".to_string(),
                    "dreamvm-core-heap".to_string(),
                    "dreamvm-core-bif".to_string(),
                    "dreamvm-core-code".to_string(),
                    "dreamvm-core-actor".to_string(),
                ],
            ),
            (
                "dreamvm-core-jit".to_string(),
                vec![
                    "dreamvm-core-word".to_string(),
                    "dreamvm-core-heap".to_string(),
                    "dreamvm-core-code".to_string(),
                    "dreamvm-core-actor".to_string(),
                    "dreamvm-core-exec".to_string(),
                ],
            ),
        ];

        let errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);
        assert!(
            errors.is_empty(),
            "core spine + fiber downward/same-layer edges must be allowed: {errors:?}"
        );
    }
}
