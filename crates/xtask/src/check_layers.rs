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
        // Layer 4: foundation crates above erly.
        ("dreamvm-alloc", 4),
        ("dreamvm-core-word", 4),
        ("dreamvm-os-signal", 4),
        // Layer 5: heap, BIF ABI, resources, NIF codec, and ETF wire codec.
        ("dreamvm-core-heap", 5),
        ("dreamvm-core-bif", 5),
        ("dreamvm-nif", 5),
        ("dreamvm-resources", 5),
        ("dreamvm-etf", 5),
        // Layer 6: bytecode loader/bundles, embedded runtime archives, + BIF crates.
        ("dreamvm-core-code", 6),
        ("dreamvm-embedded-bundles", 6),
        ("dreamvm-bif-erlang", 6),
        ("dreamvm-bif-lists", 6),
        ("dreamvm-bif-maps", 6),
        ("dreamvm-bif-crypto", 6),
        ("dreamvm-bif-zstd", 6),
        ("dreamvm-bif-jiffy", 6),
        ("dreamvm-bif-file", 6),
        ("dreamvm-bif-password", 6),
        ("dreamvm-bif-os-mon", 6),
        ("dreamvm-bif-asn1", 6),
        ("dreamvm-bif-inet", 6),
        // Layer 7: actor kernel, fiber home, interpreter/scheduler, ETS, port,
        // config, and logging.
        ("dreamvm-core-actor", 7),
        ("dreamvm-fiber", 7),
        ("dreamvm-core-exec", 7),
        ("dreamvm-ets", 7),
        ("dreamvm-port", 7),
        ("dreamvm-config", 7),
        ("dreamvm-logging", 7),
        // Layer 8: JIT, distribution wire protocol, and dev reload.
        ("dreamvm-core-jit", 8),
        ("dreamvm-distribution", 8),
        ("dreamvm-dev-reload", 8),
        // Layer 9: VM facade, host runtime, application builder, node coordinator,
        // cluster reload state machine, deployed runner, and developer CLI.
        ("dreamvm", 9),
        ("dreamvm-host-runtime", 9),
        ("dreamvm-build", 9),
        ("dreamvm-node", 9),
        ("dreamvm-code-server-cluster", 9),
        ("dreamvm-runner", 9),
        ("dreamvm-cli", 9),
        // Layer 10: public Rust SDK assembly and LiveView surface.
        ("dreamvm-native", 10),
        ("dreamvm-liveview", 10),
    ];
    entries.iter().copied().collect()
}

/// Crates exempt from layer enforcement (examples / build-time / test-only / proc-macro).
pub(crate) fn layer_excluded_crates() -> HashSet<&'static str> {
    [
        "xtask",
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
