//! 4-profile dependency closure, workspace count, license, and publishability gate (`cargo xtask check-profiles`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;

use cargo_metadata::{DependencyKind, MetadataCommand};

/// Target unified monorepo crate totals when `dreamvm` exposes all four profiles at L10.
pub(crate) const TARGET_WORKSPACE_CRATES: usize = 48;
pub(crate) const TARGET_PUBLISHABLE_CRATES: usize = 42;
pub(crate) const TARGET_INTERNAL_CRATES: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DepSpec {
    pub name: String,
    pub req: String,
    pub is_normal: bool,
    pub is_path: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackageSpec {
    pub name: String,
    pub license: Option<String>,
    pub publishable: bool,
    pub deps: Vec<DepSpec>,
    pub features: HashSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProfileRule {
    pub label: &'static str,
    pub features: &'static str,
    pub forbidden_crates: &'static [&'static str],
}

pub(crate) fn profile_rules() -> &'static [ProfileRule] {
    &[
        ProfileRule {
            label: "actors",
            features: "actors",
            forbidden_crates: &[
                "dreamvm-core-code",
                "dreamvm-core-exec",
                "dreamvm-core-jit",
                "libz-sys",
                "ring",
                "zstd-sys",
                "tikv-jemalloc-sys",
                "tree-sitter",
            ],
        },
        ProfileRule {
            label: "actors,cluster",
            features: "actors,cluster",
            forbidden_crates: &["dreamvm-core-code", "dreamvm-core-exec", "ring", "libz-sys"],
        },
        ProfileRule {
            label: "beam-core",
            features: "beam-core",
            forbidden_crates: &["tokio", "corosensei", "ring", "libz-sys", "zstd-sys"],
        },
        ProfileRule {
            label: "beam-core,aot",
            features: "beam-core,aot",
            forbidden_crates: &["cranelift-codegen", "memmap2", "tokio"],
        },
    ]
}

/// Verify every workspace package declares `Apache-2.0`.
pub(crate) fn check_licenses(packages: &[PackageSpec]) -> Vec<String> {
    let mut errors = Vec::new();
    for pkg in packages {
        if pkg.license.as_deref() != Some("Apache-2.0") {
            errors.push(format!(
                "crate `{}` has license {:?}; expected \"Apache-2.0\"",
                pkg.name, pkg.license
            ));
        }
    }
    errors
}

/// Verify `publish = true` packages never depend on `publish = false` workspace packages
/// in `[dependencies]` and specify an explicit `version` requirement (`!= "*"`) on every
/// workspace path dependency in `[dependencies]`.
pub(crate) fn check_publishability(packages: &[PackageSpec]) -> Vec<String> {
    let by_name: HashMap<&str, &PackageSpec> =
        packages.iter().map(|p| (p.name.as_str(), p)).collect();
    let mut errors = Vec::new();

    for pkg in packages {
        if !pkg.publishable {
            continue;
        }
        for dep in &pkg.deps {
            if !dep.is_normal {
                continue;
            }
            let Some(target) = by_name.get(dep.name.as_str()) else {
                continue;
            };
            if !target.publishable {
                errors.push(format!(
                    "publishable crate `{}` has normal dependency on `publish = false` crate `{}`",
                    pkg.name, target.name
                ));
            }
            if dep.is_path && dep.req == "*" {
                errors.push(format!(
                    "publishable crate `{}` depends on workspace path crate `{}` without an explicit version requirement",
                    pkg.name, dep.name
                ));
            }
        }
    }
    errors
}

/// Verify the target `48 = 42 publishable + 6 internal` workspace crate count.
pub(crate) fn check_workspace_counts(packages: &[PackageSpec]) -> Vec<String> {
    let total = packages.len();
    let publishable = packages.iter().filter(|p| p.publishable).count();
    let internal = total.saturating_sub(publishable);
    let mut errors = Vec::new();
    if total != TARGET_WORKSPACE_CRATES
        || publishable != TARGET_PUBLISHABLE_CRATES
        || internal != TARGET_INTERNAL_CRATES
    {
        errors.push(format!(
            "workspace crate count mismatch: found {total} total ({publishable} publishable + {internal} internal), expected {TARGET_WORKSPACE_CRATES} ({TARGET_PUBLISHABLE_CRATES} publishable + {TARGET_INTERNAL_CRATES} internal)"
        ));
    }
    errors
}

/// Parse package names from `cargo tree --prefix none` output lines.
pub(crate) fn parse_cargo_tree_package_names(stdout: &str) -> HashSet<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('[') {
                return None;
            }
            let mut parts = trimmed.split_whitespace();
            let name = parts.next()?;
            let version = parts.next()?;
            if version.starts_with('v') {
                Some(name.to_owned())
            } else {
                None
            }
        })
        .collect()
}

/// Check that none of a profile's forbidden crates appear in its resolved graph.
pub(crate) fn check_forbidden_in_closure(
    rule: &ProfileRule,
    resolved_names: &HashSet<String>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for &forbidden in rule.forbidden_crates {
        if resolved_names.contains(forbidden) {
            errors.push(format!(
                "profile `dreamvm --no-default-features --features {}` must not pull `{forbidden}`",
                rule.features
            ));
        }
    }
    errors
}

/// Returns true once `dreamvm` exposes the unified L10 profile feature matrix.
pub(crate) fn dreamvm_has_l10_profiles(packages: &[PackageSpec]) -> bool {
    let Some(dreamvm) = packages.iter().find(|p| p.name == "dreamvm") else {
        return false;
    };
    ["actors", "cluster", "beam-core", "full"]
        .iter()
        .all(|feat| dreamvm.features.contains(*feat))
}

fn resolved_tree_packages(root: &Path, features: &str) -> Result<HashSet<String>, String> {
    let output = Command::new("cargo")
        .current_dir(root)
        .args([
            "tree",
            "-p",
            "dreamvm",
            "--no-default-features",
            "--features",
            features,
            "--edges",
            "no-dev",
            "--prefix",
            "none",
        ])
        .output()
        .map_err(|e| format!("failed to run cargo tree for `{features}`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "cargo tree failed for `dreamvm --no-default-features --features {features}`: {stderr}"
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_cargo_tree_package_names(&stdout))
}

pub(crate) fn cmd_check_profiles() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let packages: Vec<PackageSpec> = metadata
        .workspace_packages()
        .iter()
        .map(|p| PackageSpec {
            name: p.name.to_string(),
            license: p.license.clone(),
            publishable: p
                .publish
                .as_ref()
                .is_none_or(|registries| !registries.is_empty()),
            deps: p
                .dependencies
                .iter()
                .map(|d| DepSpec {
                    name: d.name.clone(),
                    req: d.req.to_string(),
                    is_normal: d.kind == DependencyKind::Normal,
                    is_path: d.path.is_some(),
                })
                .collect(),
            features: p.features.keys().cloned().collect(),
        })
        .collect();

    let mut errors = check_licenses(&packages);

    // Always enforce publishability/version hygiene on already-publishable `erly-*` crates.
    let erly_subset: Vec<PackageSpec> = packages
        .iter()
        .filter(|p| p.name.starts_with("erly-") || !p.publishable)
        .cloned()
        .collect();
    errors.extend(check_publishability(&erly_subset));

    let l10_ready = dreamvm_has_l10_profiles(&packages);
    if l10_ready {
        errors.extend(check_publishability(&packages));
        errors.extend(check_workspace_counts(&packages));
        let root = crate::workspace::workspace_root()?;
        for rule in profile_rules() {
            match resolved_tree_packages(&root, rule.features) {
                Ok(names) => errors.extend(check_forbidden_in_closure(rule, &names)),
                Err(err) => errors.push(err),
            }
        }
    }

    if errors.is_empty() {
        if l10_ready {
            println!(
                "check-profiles: ok ({} crates, Apache-2.0, publishability, and 4 profile closures verified)",
                packages.len()
            );
        } else {
            println!(
                "check-profiles: ok ({} crates Apache-2.0, erly-* publishability verified; L10 4-profile closure activates when dreamvm exposes actors/cluster/beam-core/full)",
                packages.len()
            );
        }
        Ok(())
    } else {
        for err in &errors {
            eprintln!("{err}");
        }
        Err(format!(
            "{} profile/publishability violation(s)",
            errors.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(
        name: &str,
        license: Option<&str>,
        publishable: bool,
        deps: Vec<DepSpec>,
    ) -> PackageSpec {
        PackageSpec {
            name: name.to_owned(),
            license: license.map(str::to_owned),
            publishable,
            deps,
            features: HashSet::new(),
        }
    }

    fn dep(name: &str, req: &str, is_normal: bool, is_path: bool) -> DepSpec {
        DepSpec {
            name: name.to_owned(),
            req: req.to_owned(),
            is_normal,
            is_path,
        }
    }

    #[test]
    fn licenses_must_all_be_apache_2_0() {
        let ok = vec![pkg("a", Some("Apache-2.0"), true, vec![])];
        assert!(check_licenses(&ok).is_empty());

        let bad = vec![
            pkg("a", Some("MPL-2.0"), true, vec![]),
            pkg("b", None, false, vec![]),
        ];
        let errs = check_licenses(&bad);
        assert_eq!(errs.len(), 2);
        assert!(errs[0].contains("MPL-2.0"));
        assert!(errs[1].contains("None"));
    }

    #[test]
    fn publishability_rejects_nonpub_normal_deps_and_unversioned_path_deps() {
        let packages = vec![
            pkg(
                "pub-good",
                Some("Apache-2.0"),
                true,
                vec![
                    dep("pub-dep", "^0.1.0-dev", true, true),
                    dep("internal-helper", "*", false, true), // dev-dep on internal is ok
                ],
            ),
            pkg("pub-dep", Some("Apache-2.0"), true, vec![]),
            pkg("internal-helper", Some("Apache-2.0"), false, vec![]),
        ];
        assert!(check_publishability(&packages).is_empty());

        let broken = vec![
            pkg(
                "pub-bad",
                Some("Apache-2.0"),
                true,
                vec![
                    dep("internal-helper", "^0.1.0-dev", true, true),
                    dep("pub-dep", "*", true, true),
                ],
            ),
            pkg("pub-dep", Some("Apache-2.0"), true, vec![]),
            pkg("internal-helper", Some("Apache-2.0"), false, vec![]),
        ];
        let errs = check_publishability(&broken);
        assert_eq!(errs.len(), 2, "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("publish = false")));
        assert!(
            errs.iter()
                .any(|e| e.contains("explicit version requirement"))
        );
    }

    #[test]
    fn workspace_counts_require_exact_48_40_8_split() {
        let mut exact = Vec::new();
        for i in 0..TARGET_PUBLISHABLE_CRATES {
            exact.push(pkg(&format!("pub-{i}"), Some("Apache-2.0"), true, vec![]));
        }
        for i in 0..TARGET_INTERNAL_CRATES {
            exact.push(pkg(&format!("int-{i}"), Some("Apache-2.0"), false, vec![]));
        }
        assert!(check_workspace_counts(&exact).is_empty());

        exact.pop();
        assert_eq!(check_workspace_counts(&exact).len(), 1);
    }

    #[test]
    fn parse_cargo_tree_and_validate_all_four_profile_closures() {
        let sample = "\
dreamvm v0.1.0-dev (/ws/crates/dreamvm)
dreamvm-core-actor v0.1.0-dev (/ws/crates/dreamvm-core-actor)
tokio v1.47.1 (*)
erly-symbols v0.1.0 (/ws/crates/erly-symbols)
dreamvm-bif-macro v0.1.0-dev (proc-macro)
[build-dependencies]
cc v1.2.0
";
        let names = parse_cargo_tree_package_names(sample);
        assert!(names.contains("dreamvm"));
        assert!(names.contains("dreamvm-core-actor"));
        assert!(names.contains("tokio"));
        assert!(names.contains("dreamvm-bif-macro"));

        let rules = profile_rules();
        assert_eq!(rules.len(), 4);

        // `actors` allows `tokio`, forbids `dreamvm-core-code` / `ring` / `libz-sys`
        assert!(check_forbidden_in_closure(&rules[0], &names).is_empty());

        // `beam-core` forbids `tokio`
        let beam_errs = check_forbidden_in_closure(&rules[2], &names);
        assert_eq!(beam_errs.len(), 1);
        assert!(beam_errs[0].contains("tokio"));

        // `beam-core,aot` forbids `cranelift-codegen`, `memmap2`, `tokio`
        let mut bad_aot = HashSet::from(["cranelift-codegen".to_owned(), "memmap2".to_owned()]);
        bad_aot.insert("dreamvm-core-jit".to_owned());
        let aot_errs = check_forbidden_in_closure(&rules[3], &bad_aot);
        assert_eq!(aot_errs.len(), 2);
    }

    #[test]
    fn dreamvm_l10_profile_detection_requires_all_four_features() {
        let mut pre = pkg("dreamvm", Some("Apache-2.0"), true, vec![]);
        pre.features.insert("beam-core".to_owned());
        assert!(!dreamvm_has_l10_profiles(&[pre.clone()]));

        for feat in ["actors", "cluster", "beam-core", "full"] {
            pre.features.insert(feat.to_owned());
        }
        assert!(dreamvm_has_l10_profiles(&[pre]));
    }
}
