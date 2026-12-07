//! The active Mix project's packages and the Rust crates they contain.
//!
//! Mix decides which packages a task uses: umbrella applications, `path:`
//! dependencies anywhere on disk, and only the dependencies of the selected
//! environment and target. [`MixGraph::probe`] asks Mix for that set, and
//! [`MixGraph::leaf_crates`] looks for Rust crates inside those packages.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use dreamvm_host_runtime::dev_reload::DiscoveredLeafCrate;
use dreamvm_host_runtime::dev_reload::builder::{
    conventional_crate_dirs, leaf_in_workspace, manifest_inside, workspace_metadata,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Set to `1` for the probe's own child, so nothing it starts prepares Rust
/// crates again.
pub(crate) const GRAPH_PROBE_ENV: &str = "DREAMVM_MIX_GRAPH_PROBE";

/// Names the file a probe script writes. An argument would show up in the
/// `System.argv()` that `mix.exs` reads.
const PROBE_REPORT_ENV: &str = "DREAMVM_PROBE_REPORT";

const GRAPH_PROBE: &str = include_str!("mix_graph_probe.exs");
const MODULE_NAMES_PROBE: &str = include_str!("module_names_probe.exs");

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MixGraph {
    /// The directory Mix ran in.
    pub project: PathBuf,
    pub mix_env: String,
    pub mix_target: String,
    pub build_path: PathBuf,
    /// Where Mix keeps fetched dependencies.
    pub deps_path: PathBuf,
    pub lockfile: PathBuf,
    /// The project, its umbrella applications, and its `path:` dependencies.
    pub own_packages: Vec<PathBuf>,
    /// Active Git, Hex, and similar dependencies that have been fetched.
    pub fetched_packages: Vec<PathBuf>,
    /// The `elixirc_paths` and `erlc_paths` of all these packages.
    pub elixir_sources: Vec<PathBuf>,
    pub erlang_sources: Vec<PathBuf>,
    /// The [`task_digest`] Mix resolved this for. Two tasks may resolve the
    /// same packages, so it is not part of [`MixGraph::digest`].
    #[serde(skip)]
    pub task: String,
}

/// A resolved [`MixGraph`], without its contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MixGraphId {
    /// The canonical Mix project directory.
    pub project: PathBuf,
    /// [`MixGraph::task`].
    pub task: String,
    /// [`MixGraph::digest`].
    pub digest: String,
}

/// Identifies a Mix task with its arguments, all of which `mix.exs` can read.
pub(crate) fn task_digest(args: &[String]) -> String {
    let args = serde_json::to_vec(args).unwrap_or_default();
    format!("{:x}", Sha256::digest(args))
}

/// Why an Elixir probe gave no answer.
#[derive(Debug, Clone)]
pub(crate) struct ProbeError {
    /// One line, for a note beside other output.
    pub reason: String,
    /// Everything Elixir printed.
    output: String,
}

impl ProbeError {
    fn new(reason: String) -> Self {
        Self {
            output: reason.clone(),
            reason,
        }
    }

    /// The error of a command that cannot go on without the Mix project in
    /// `mix_dir`.
    pub(crate) fn in_project(&self, mix_dir: &Path) -> String {
        format!(
            "cannot prepare Rust crates; Mix cannot read {}:\n{self}",
            mix_dir.display()
        )
    }
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.output)
    }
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
    /// arguments, which `mix.exs` can read and which select the environment
    /// when `MIX_ENV` is unset.
    ///
    /// # Errors
    ///
    /// Returns what went wrong when the project cannot be loaded.
    pub(crate) fn probe(
        mix_dir: &Path,
        args: &[String],
        envs: &[(&str, &str)],
    ) -> Result<Self, ProbeError> {
        let paths: Vec<&Path> = args.iter().map(Path::new).collect();
        let mut graph: Self = run_probe(GRAPH_PROBE, mix_dir, &paths, envs)?;
        graph.task = task_digest(args);
        Ok(graph)
    }

    pub(crate) fn id(&self) -> MixGraphId {
        MixGraphId {
            project: canonical(&self.project),
            task: self.task.clone(),
            digest: self.digest(),
        }
    }

    /// Identifies everything Mix resolved, down to the locked versions.
    pub(crate) fn digest(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(self).unwrap_or_default());
        digest.update(std::fs::read(&self.lockfile).unwrap_or_default());
        format!("{:x}", digest.finalize())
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
/// neighbours, and a symlink that leaves the package is not followed.
///
/// # Errors
///
/// Returns why Cargo cannot read a manifest.
pub(crate) fn package_leaf_crates(package: &Path) -> Result<Vec<DiscoveredLeafCrate>, String> {
    let mut candidates = vec![package.to_path_buf()];
    candidates.extend(conventional_crate_dirs(package));

    let root = canonical(package);
    let mut seen = BTreeSet::new();
    let mut leaves = Vec::new();
    for dir in candidates {
        let Some(manifest) = manifest_inside(package, &dir) else {
            continue;
        };
        // An earlier workspace may already have listed this crate.
        if seen.contains(&canonical(&manifest)) {
            continue;
        }
        let metadata = workspace_metadata(&manifest)?;
        for member in metadata["packages"].as_array().into_iter().flatten() {
            let Some(path) = member["manifest_path"].as_str() else {
                continue;
            };
            let physical = canonical(Path::new(path));
            let Ok(inside) = physical.strip_prefix(&root) else {
                continue;
            };
            if !seen.insert(physical.clone()) {
                continue;
            }
            // Spelled under the package, as the user wrote it.
            if let Some(leaf) = leaf_in_workspace(&package.join(inside), &metadata)?
                && (leaf.uses_dream_sdk || leaf.uses_rustler)
            {
                leaves.push(leaf);
            }
        }
    }
    Ok(leaves)
}

/// The modules the Elixir source `files` declare, each with its file.
///
/// # Errors
///
/// Returns why Elixir could not run.
pub(crate) fn declared_modules(
    dir: &Path,
    files: &[&Path],
) -> Result<Vec<(PathBuf, String)>, ProbeError> {
    run_probe(MODULE_NAMES_PROBE, dir, files, &[])
}

/// Run an embedded Elixir script in `dir` and read the JSON report it writes.
fn run_probe<T: DeserializeOwned>(
    source: &str,
    dir: &Path,
    args: &[&Path],
    envs: &[(&str, &str)],
) -> Result<T, ProbeError> {
    let failed = |what: &str, error: &dyn fmt::Display| ProbeError::new(format!("{what}: {error}"));
    let exe =
        std::env::current_exe().map_err(|error| failed("cannot locate this executable", &error))?;
    let scratch = tempfile::Builder::new()
        .prefix("dreamvm-probe-")
        .tempdir()
        .map_err(|error| failed("cannot create a temporary directory", &error))?;
    let script = scratch.path().join("probe.exs");
    let report = scratch.path().join("report.json");
    std::fs::write(&script, source)
        .map_err(|error| failed("cannot write a temporary file", &error))?;
    let mut command = Command::new(exe);
    command.arg("elixir").arg(&script).args(args);
    command.current_dir(dir).stdin(Stdio::null());
    for name in PROBE_ENV_REMOVE {
        command.env_remove(name);
    }
    command
        .env(GRAPH_PROBE_ENV, "1")
        .env(PROBE_REPORT_ENV, &report)
        .envs(envs.iter().copied());
    let output = command
        .output()
        .map_err(|error| failed("cannot start Elixir", &error))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("** ("))
            .or_else(|| stderr.lines().map(str::trim).rfind(|line| !line.is_empty()))
            .unwrap_or("Elixir stopped without a message");
        let mut error = ProbeError::new(reason.to_owned());
        if !stderr.trim().is_empty() {
            error.output = stderr.trim_end().to_owned();
        }
        return Err(error);
    }
    let report =
        std::fs::read(&report).map_err(|error| failed("Elixir wrote no report", &error))?;
    serde_json::from_slice(&report).map_err(|error| failed("invalid Elixir report", &error))
}

/// `path` with symlinks resolved, or made absolute when it does not exist.
pub(crate) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}
