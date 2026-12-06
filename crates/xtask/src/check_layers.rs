//! Layer-rule enforcement (ADR 0001): the authoritative layer map, the excluded-crate set, and the upward-edge and same-layer-DAG checks.

use std::collections::{HashMap, HashSet};

use cargo_metadata::{DependencyKind, MetadataCommand};

/// The unified monorepo layer map.
///
/// A crate at layer N may depend on workspace crates at layer <= N (same-layer
/// DAGs allowed, no upward dependencies). See ADR 0001.
///
/// Layers 1..8: `erly-*` sans-I/O identity, wire, `.beam`, syntax, source,
///              gradual-type, offline forensics, EPMD, distribution, and
///              inspection crates (consolidating to `L0..L3` during `S3-B`).
/// Layers 10..16: `dreamvm-*` allocator, tagged words, heap, BIF ABI/stdlib/
///                crypto/I/O, bytecode loader, actor kernel, interpreter,
///                Cranelift JIT, cluster, host runtime, CLI, and Rust SDK
///                crates (snapping to `L4..L10` once `S3-B`/`S3-C` complete).
pub(crate) fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layers 0..3: 15 publishable erly foundation, format, syntax, type, forensics, wire, and inspection crates.
        // Strictly below DREAM runtime crates (layers 10..16) so erly-* never depends upward on dreamvm-*.
        ("erly-symbols", 0),
        ("erly-etf", 1),
        ("erly-beam", 1),
        ("erly-pcre2", 1),
        ("erly-release", 2),
        ("erly-syntax", 2),
        ("erly-source", 2),
        ("erly-types", 2),
        ("erly-types-stdlib", 2),
        ("erly-crashdump", 2),
        ("erly-storage", 2),
        ("erly-trace", 2),
        ("erly-epmd", 3),
        ("erly-dist", 3),
        ("erly-inspect", 3),
        // Layers 10..16: DREAM runtime, BIF, execution, JIT, cluster, CLI, and SDK crates.
        ("dreamvm-alloc", 10),
        ("dreamvm-core-word", 10),
        ("dreamvm-core-heap", 11),
        ("dreamvm-core-bif", 11),
        ("dreamvm-nif", 11),
        ("dreamvm-resources", 11),
        ("dreamvm-etf", 11),
        ("dreamvm-core-code", 12),
        ("dreamvm-embedded-bundles", 12),
        ("dreamvm-bif-stdlib", 12),
        ("dreamvm-bif-crypto", 12),
        ("dreamvm-core-actor", 13),
        ("dreamvm-fiber", 13),
        ("dreamvm-core-exec", 13),
        ("dreamvm-ets", 13),
        ("dreamvm-bif-io", 13),
        ("dreamvm-core-jit", 14),
        ("dreamvm-cluster", 14),
        ("dreamvm-host-runtime", 15),
        ("dreamvm-build", 15),
        ("dreamvm-runner", 15),
        ("dreamvm", 16),
        ("dreamvm-cli", 16),
        ("dreamvm-liveview", 16),
    ];
    entries.iter().copied().collect()
}

/// Crates exempt from layer enforcement (examples / build-time / test-only / proc-macro).
pub(crate) fn layer_excluded_crates() -> HashSet<&'static str> {
    [
        "xtask",
        "dreamvm-test-support",
        "dreamvm-test",
        "dreamvm-test-toolchain",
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

    errors.extend(check_no_test_harness_dual_link(&metadata, &workspace_names));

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

/// Ensure no crate reachable from `dreamvm-test`'s non-dev dependency closure
/// lists `dreamvm-test` in `[dev-dependencies]`. During `--workspace` builds,
/// Cargo enables `dreamvm-test`'s default `runtime` feature across the entire
/// graph, which would link a second copy of that crate into its own unit-test
/// binary and duplicate `inventory` registrations. Use `dreamvm-test-toolchain`
/// in `[dev-dependencies]` instead.
fn check_no_test_harness_dual_link(
    metadata: &cargo_metadata::Metadata,
    workspace_names: &HashSet<String>,
) -> Vec<String> {
    let packages_by_name: HashMap<&str, &cargo_metadata::Package> = metadata
        .workspace_packages()
        .iter()
        .map(|pkg| (pkg.name.as_str(), *pkg))
        .collect();

    let mut reachable: HashSet<&str> = HashSet::new();
    let mut queue: std::collections::VecDeque<&str> = std::collections::VecDeque::new();
    if packages_by_name.contains_key("dreamvm-test") {
        queue.push_back("dreamvm-test");
    }
    while let Some(curr) = queue.pop_front() {
        let Some(pkg) = packages_by_name.get(curr) else {
            continue;
        };
        for dep in &pkg.dependencies {
            if dep.kind == DependencyKind::Development {
                continue;
            }
            let dep_name = dep.name.as_str();
            if workspace_names.contains(dep_name) && reachable.insert(dep_name) {
                queue.push_back(dep_name);
            }
        }
    }

    let mut violations: Vec<String> = Vec::new();
    let mut sorted_reachable: Vec<&str> = reachable.into_iter().collect();
    sorted_reachable.sort_unstable();
    for crate_name in sorted_reachable {
        if crate_name == "dreamvm-test" {
            continue;
        }
        let Some(pkg) = packages_by_name.get(crate_name) else {
            continue;
        };
        if pkg
            .dependencies
            .iter()
            .any(|dep| dep.kind == DependencyKind::Development && dep.name == "dreamvm-test")
        {
            violations.push(format!(
                "dual-link hazard: `{crate_name}` is in `dreamvm-test`'s dependency closure \
                 and also lists `dreamvm-test` in `[dev-dependencies]`; use \
                 `dreamvm-test-toolchain = {{ workspace = true }}` instead"
            ));
        }
    }
    violations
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
