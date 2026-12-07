//! The active Mix project's packages and the Rust crates they contain.
//!
//! Mix decides which packages a task uses: umbrella applications, `path:`
//! dependencies anywhere on disk, and only the dependencies of the selected
//! environment and target. [`MixGraph::probe`] asks Mix for that set, and
//! [`MixGraph::leaf_crates`] looks for Rust crates inside those packages.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use dreamvm_host_runtime::dev_reload::{DiscoveredLeafCrate, parse_leaf_manifest};
use serde::Deserialize;

/// Set to `1` for the probe's own child, so nothing it starts prepares Rust
/// crates again.
pub(crate) const GRAPH_PROBE_ENV: &str = "DREAMVM_MIX_GRAPH_PROBE";

const PROBE_SCRIPT: &str = include_str!("mix_graph_probe.exs");

/// Variables that would put another project's code, or a development session,
/// into the probe.
const PROBE_ENV_REMOVE: &[&str] = &[
    crate::project::PRELOAD_CDYLIBS_ENV,
    crate::mix_cmd::RECEIPT_ENV,
    "DREAMVM_DEV",
    "ERL_AFLAGS",
    "ERL_FLAGS",
    "ERL_ZFLAGS",
    "ELIXIR_ERL_OPTIONS",
    "MIX_DEBUG",
    "MIX_PROFILE",
];

/// What Mix resolves for one project, environment, and target.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct MixGraph {
    pub mix_env: String,
    pub mix_target: String,
    pub build_path: PathBuf,
    /// The project, its umbrella applications, and its `path:` dependencies.
    pub own_packages: Vec<PathBuf>,
    /// Active dependencies already present in the dependency directory.
    pub fetched_packages: Vec<PathBuf>,
}

/// A Rust crate found in one of the graph's packages.
#[derive(Debug, Clone)]
pub(crate) struct GraphLeaf {
    pub leaf: DiscoveredLeafCrate,
    /// Whether the crate came with a fetched dependency, so its source is not
    /// the user's to edit.
    pub fetched: bool,
}

impl GraphLeaf {
    /// Whether the project can do without the crate. A fetched Rustler package
    /// usually ships for stock Erlang/OTP only, and Mix tasks that never load
    /// its NIF still work.
    pub(crate) fn optional(&self) -> bool {
        self.fetched && !self.leaf.uses_dream_sdk
    }
}

impl MixGraph {
    /// Load `mix.exs` in `mix_dir` and report its packages, without running a
    /// task or writing to the project. `args` are the Mix task and its
    /// arguments, which select the environment when `MIX_ENV` is unset.
    ///
    /// # Errors
    ///
    /// Returns what went wrong when the project cannot be loaded.
    pub(crate) fn probe(
        mix_dir: &Path,
        args: &[String],
        envs: &[(&str, &str)],
    ) -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|error| format!("cannot locate this executable: {error}"))?;
        let scratch = tempfile::Builder::new()
            .prefix("dreamvm-mix-graph-")
            .tempdir()
            .map_err(|error| format!("cannot create a temporary directory: {error}"))?;
        let script = scratch.path().join("mix_graph_probe.exs");
        let report = scratch.path().join("graph.json");
        std::fs::write(&script, PROBE_SCRIPT)
            .map_err(|error| format!("cannot write {}: {error}", script.display()))?;
        let mut command = Command::new(exe);
        command.arg("elixir").arg(&script).arg(&report).args(args);
        command.current_dir(mix_dir).stdin(Stdio::null());
        for name in PROBE_ENV_REMOVE {
            command.env_remove(name);
        }
        command.env(GRAPH_PROBE_ENV, "1").envs(envs.iter().copied());
        let output = command
            .output()
            .map_err(|error| format!("cannot start Elixir: {error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let reason = stderr
                .lines()
                .map(str::trim)
                .find(|line| line.starts_with("** ("))
                .or_else(|| stderr.lines().map(str::trim).rfind(|line| !line.is_empty()))
                .unwrap_or("Elixir stopped without a message");
            return Err(reason.to_owned());
        }
        let report = std::fs::read(&report)
            .map_err(|error| format!("Mix wrote no project report: {error}"))?;
        serde_json::from_slice(&report)
            .map_err(|error| format!("the Mix project report is invalid: {error}"))
    }

    /// The compiled `ebin` directories of the graph's build directory.
    pub(crate) fn ebin_dirs(&self) -> Vec<PathBuf> {
        let mut ebins: Vec<PathBuf> = std::fs::read_dir(self.build_path.join("lib"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|app| app.path().join("ebin"))
            .filter(|ebin| ebin.is_dir())
            .collect();
        ebins.sort();
        ebins
    }

    /// The Rust library crates in the graph's packages that use the DREAM SDK
    /// or Rustler, each physical crate once.
    ///
    /// # Errors
    ///
    /// Returns why a crate of the user's own packages cannot be read. A
    /// fetched package that Cargo cannot read is reported and skipped.
    pub(crate) fn leaf_crates(&self) -> Result<Vec<GraphLeaf>, String> {
        let mut leaves = Vec::new();
        for package in &self.own_packages {
            leaves.extend(
                package_leaf_crates(package)?
                    .into_iter()
                    .map(|leaf| GraphLeaf {
                        leaf,
                        fetched: false,
                    }),
            );
        }
        for package in &self.fetched_packages {
            match package_leaf_crates(package) {
                Ok(found) => leaves.extend(found.into_iter().map(|leaf| GraphLeaf {
                    leaf,
                    fetched: true,
                })),
                Err(error) => eprintln!(
                    "dreamvm: skipping the Rust crates of dependency {}: {error}",
                    package.display()
                ),
            }
        }
        let mut seen = BTreeSet::new();
        leaves.retain(|found| seen.insert(canonical(&found.leaf.manifest_path)));
        Ok(leaves)
    }
}

/// The Rust library crates of one Mix package that use the DREAM SDK or
/// Rustler: the members of the Cargo workspaces and packages at `Cargo.toml`,
/// `native/Cargo.toml`, `native/*`, and `crates/*`.
///
/// Cargo reports workspace membership. Only crates physically inside the
/// package count, so a package inside a larger workspace does not bring in its
/// neighbours, and a symlinked directory is not followed.
///
/// # Errors
///
/// Returns why Cargo cannot read a manifest.
pub(crate) fn package_leaf_crates(package: &Path) -> Result<Vec<DiscoveredLeafCrate>, String> {
    let mut candidates = vec![package.to_path_buf()];
    let is_real_dir = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    for group in ["native", "crates"].map(|name| package.join(name)) {
        if !is_real_dir(&group) {
            continue;
        }
        let mut members: Vec<PathBuf> = std::fs::read_dir(&group)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_real_dir(path))
            .collect();
        members.sort();
        candidates.push(group);
        candidates.extend(members);
    }

    let root = canonical(package);
    let mut seen = BTreeSet::new();
    let mut leaves = Vec::new();
    for dir in candidates {
        let manifest = dir.join("Cargo.toml");
        // An earlier workspace may already have listed this crate.
        if !manifest.is_file() || seen.contains(&canonical(&manifest)) {
            continue;
        }
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&manifest)
            .current_dir(&dir)
            .no_deps()
            .exec()
            .map_err(|error| format!("Cargo cannot read {}: {error}", manifest.display()))?;
        for member in metadata.workspace_packages() {
            let path = member.manifest_path.as_std_path();
            let physical = canonical(path);
            let Ok(inside) = physical.strip_prefix(&root) else {
                continue;
            };
            if !seen.insert(physical.clone()) {
                continue;
            }
            // Spelled under the package, as the user wrote it.
            if let Some(leaf) = parse_leaf_manifest(&package.join(inside))?
                && (leaf.uses_dream_sdk || leaf.uses_rustler)
            {
                leaves.push(leaf);
            }
        }
    }
    Ok(leaves)
}

/// `path` with symlinks resolved, or made absolute when it does not exist.
pub(crate) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}
