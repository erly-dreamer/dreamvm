#![forbid(unsafe_code)]

//! Holistic polyglot development loop and foolproof hot-reload (`dreamvm dev`, `ADR 0066`).
//!
//! Supports both:
//! - **Topology A (BEAM-Outer):** `mix.exs` (Elixir / Phoenix), `gleam.toml` (Gleam 1.19+),
//!   `rebar.config` (Erlang), or `dreamvm.toml`, running a persistent in-process `VmIsolate`
//!   with zero-config `:erlang.load_nif/2` Rustler `cdylib` interception, `.ex`/`.heex`/`.erl`/`.gleam`
//!   recompilation, 3-rung `config/*.exs` sandbox diffing, and live `deps` hot-mounting.
//! - **Topology B (Rust-Outer):** Cargo binary crates (`src/main.rs`) embedding `dreamvm`,
//!   running background `cargo build` while Generation `N` keeps serving and transferring open
//!   `TcpListener` descriptors to Generation `N + 1` via POSIX `SCM_RIGHTS` with zero `ECONNREFUSED`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use clap::Args;
use dreamvm_core_code::{CodePath, RuntimeBundle};
use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::Node;
use dreamvm_host_runtime::core_vm::VmIsolate;
use dreamvm_host_runtime::dev::OwnedTerm;
use dreamvm_host_runtime::dev_reload::builder::build_dev_leaf_cdylib_with;
use dreamvm_host_runtime::dev_reload::{
    DevCompileDiagnostic, DevCrateReloadReport, DevReloadRegistry, DiscoveredLeafCrate,
    ForeignNifClassification, PrecompiledNifDiagnostic, ResourceReloadAction, ServiceReloadAction,
    build_dev_leaf_cdylib, classify_nif_artifact, discover_leaf_rust_crates,
    infer_package_from_nif_path,
};
use erly_symbols::Atom;

use crate::beam_fixtures::{self, BeamFixtures};
use crate::mix_graph::{GraphLeaf, MixGraph, canonical};
use crate::{EXIT_SUCCESS, EXIT_USAGE};

static DEV_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static FORCE_BUILD_PRECOMPILED: AtomicBool = AtomicBool::new(false);
static FORCE_OUTER_REBUILD_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHOW_WARNINGS: AtomicBool = AtomicBool::new(false);

/// Command-line options for `dreamvm dev`.
#[derive(Clone, Debug, Args)]
pub struct DevArgs {
    /// Project directory to develop (defaults to current working directory).
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Path to a project `dreamvm.toml` manifest (Rung 7 base file).
    #[arg(
        long = "manifest",
        visible_alias = "manifest-path",
        value_name = "FILE"
    )]
    pub manifest: Option<PathBuf>,

    /// Path to an operator runtime configuration overlay (Rung 3; overrides `DREAMVM_CONFIG`).
    #[arg(long = "config", value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Active profile in `dreamvm.toml` (`dev` by default; overrides `DREAMVM_PROFILE`).
    #[arg(long = "profile", value_name = "NAME")]
    pub profile: Option<String>,

    /// Ignore `dreamvm.local.toml` for reproducible runs.
    #[arg(long = "locked")]
    pub locked: bool,

    /// Override `PORT` environment variable for the running web/application server.
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,

    /// Disable the loopback Polyglot Dev Error Overlay server.
    #[arg(long)]
    pub no_overlay: bool,

    /// Explicit loopback port for the Polyglot Dev Error Overlay HTTP/SSE server (`0` = ephemeral).
    #[arg(long, default_value_t = 0)]
    pub overlay_port: u16,

    /// Automatically force source builds for `RustlerPrecompiled` dependencies.
    #[arg(long)]
    pub force_build: bool,

    /// Run the build steps `dreamvm dev` performs before startup, then exit without starting the
    /// application.
    #[arg(long)]
    pub once: bool,

    /// Extra arguments forwarded to the outer runner (such as `phx.server` or binary flags).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
    pub runner_args: Vec<String>,

    /// Resolved project context exported to the outer Rust binary or BEAM VM.
    #[arg(skip)]
    pub(crate) project_env: Vec<(String, std::ffi::OsString)>,

    /// BEAM subprojects a Rust-outer project compiles and watches.
    #[arg(skip)]
    pub(crate) managed_beam: Vec<crate::project::BeamProject>,

    /// The project's Cargo manifest: a Rust-outer project's binary, or the
    /// `[rust] manifest` of a BEAM-outer project (`None` uses `PATH/Cargo.toml`).
    #[arg(skip)]
    pub(crate) rust_manifest: Option<PathBuf>,

    /// Leaf crates named by `dreamvm.toml` (`None` scans the project's `native/` and `crates/`).
    #[arg(skip)]
    pub(crate) project_leaves: Option<Vec<DiscoveredLeafCrate>>,
}

/// BEAM build tool driving a Topology A project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeamBuildTool {
    /// Elixir Mix (`mix.exs`), with `is_phoenix = true` when Phoenix is present.
    Mix {
        /// Whether `mix.exs` declares a `{:phoenix, ...}` dependency.
        is_phoenix: bool,
    },
    /// Gleam (`gleam.toml`).
    Gleam,
    /// Erlang rebar3 (`rebar.config`).
    Rebar3,
    /// Standalone `dreamvm.toml`.
    DreamManifest,
}

/// Auto-detected project topology for `dreamvm dev`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevTopology {
    /// BEAM owns the outer entrypoint (`mix.exs`, `gleam.toml`, `rebar.config`, `dreamvm.toml`).
    BeamOuter {
        /// Project root directory.
        root: PathBuf,
        /// Detected BEAM build system.
        tool: BeamBuildTool,
    },
    /// Rust Cargo binary owns `fn main()` and embeds DREAM (`Cargo.toml` + `src/main.rs` or `[[bin]]`).
    RustOuter {
        /// Cargo project or workspace root directory.
        root: PathBuf,
        /// Cargo package that owns the binary (`None` for a virtual workspace,
        /// where the binary name alone selects it).
        package_name: Option<String>,
        /// Selected binary target name.
        bin_name: String,
    },
}

/// Inspects `project_dir` and classifies it into Topology A (`BeamOuter`) or Topology B (`RustOuter`).
///
/// # Errors
///
/// Returns a human-readable error if no Mix, Gleam, rebar3, `dreamvm.toml`, or Cargo binary
/// project is found in `project_dir`.
pub fn detect_project_topology(project_dir: &Path) -> Result<DevTopology, String> {
    let root = project_dir
        .canonicalize()
        .unwrap_or_else(|_| project_dir.to_path_buf());

    // Marker precedence: `mix.exs`, `gleam.toml`, `rebar.config`, a Cargo binary, then `dreamvm.toml`.
    let cargo_toml = root.join("Cargo.toml");
    let mix_exs = root.join("mix.exs");
    let gleam_toml = root.join("gleam.toml");
    let rebar_cfg = root.join("rebar.config");
    let dream_manifest = root.join("dreamvm.toml");

    if mix_exs.is_file() {
        let is_phoenix = mix_project_is_phoenix(&root);
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::Mix { is_phoenix },
        });
    }
    if gleam_toml.is_file() {
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::Gleam,
        });
    }
    if rebar_cfg.is_file() {
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::Rebar3,
        });
    }
    if let Some(binary) = crate::project::cargo_binary_in(&cargo_toml, None) {
        return Ok(DevTopology::RustOuter {
            root,
            package_name: binary.package,
            bin_name: binary.bin,
        });
    }
    if dream_manifest.is_file() {
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::DreamManifest,
        });
    }

    Err(format!(
        "no `mix.exs`, `gleam.toml`, `rebar.config`, `dreamvm.toml`, or Rust binary `Cargo.toml` found in {}",
        root.display()
    ))
}

/// Strips Elixir `#` comments outside double-quoted string literals.
fn strip_elixir_line_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '#' {
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Whether the Mix project in `dir` declares Phoenix as a dependency (`{:phoenix, ...}`),
/// ignoring whitespace and comments.
pub(crate) fn mix_project_is_phoenix(dir: &Path) -> bool {
    let Ok(src) = std::fs::read_to_string(dir.join("mix.exs")) else {
        return false;
    };
    let code = strip_elixir_line_comments(&src);
    let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("{:phoenix,")
}

// ============================================================================
// Process-wide Dev Session State & Zero-Config `:erlang.load_nif/2` Hook
// ============================================================================

/// Live handle to the running in-process VM (`VmIsolate` or SDK `Vm`) attached to `dreamvm dev`.
#[derive(Clone)]
pub struct LiveVmDevHandle {
    /// SDK `Node` handle capable of `eval_blocking` and `load_beam_bytes`.
    pub node: Node,
    /// Dynamic `CodeServerView` tracking the latest `Arc<CodeServer>`.
    pub code_view: Option<dreamvm_core_exec::CodeServerView>,
    /// Shared `CodePath` registry for lazy `.beam` autoloading.
    pub code_path: Option<Arc<std::sync::RwLock<CodePath>>>,
    /// Shared `AtomTable`.
    pub atoms: Arc<dreamvm_core_word::AtomTable>,
    /// Attached Rustler lease (`on_module_load`), if installed.
    pub rustler_lease: Option<Arc<dyn dreamvm_core_bif::nif_rustler_bridge::CoreVmRustlerLease>>,
    /// Shared `PidSlotDirectory` for lock-free lingering-PID scans.
    pub dir: Arc<dreamvm_core_actor::PidSlotDirectory>,
}

enum PrebuiltCrate {
    /// Already built and loaded into `DevReloadRegistry` during startup prebuild; the first
    /// `:erlang.load_nif/2` reuses `report` without calling `load_crate_generation` again.
    Loaded(Box<DevCrateReloadReport>),
    /// Built on disk (for example `--force-build` dependency crates), not yet loaded.
    Built(PathBuf),
}

struct GlobalDevSession {
    project_root: PathBuf,
    dream_crates_dir: PathBuf,
    work_dir: PathBuf,
    cargo_target_dir: PathBuf,
    registry: Arc<DevReloadRegistry>,
    /// Explicitly resolved leaf crates from `dreamvm.toml` (`None` uses `discover_leaf_rust_crates`).
    configured_leaves: Mutex<Option<Vec<DiscoveredLeafCrate>>>,
    /// What Mix last resolved for the project, and the stamps of the files it depends on.
    mix_packages: Mutex<Option<(Stamps, Arc<MixPackages>)>>,
    /// Why Mix could not read the project when last asked.
    mix_unreadable: Mutex<Option<String>>,
    /// Crates of the Mix project's other packages, loaded at startup like its own.
    package_leaves: Mutex<Vec<DiscoveredLeafCrate>>,
    /// Companion inputs from each loaded crate, by crate manifest.
    loaded_leaves: Mutex<HashMap<PathBuf, Arc<LoadedLeaf>>>,
    /// Project environment variables (including `--port`) applied directly to the VM's `EnvStore`.
    project_env: Mutex<Vec<(String, std::ffi::OsString)>>,
    /// Libraries the startup prebuild built/loaded, by crate manifest, which the
    /// first `load_nif/2` of each crate consumes without rebuilding or double-mapping.
    prebuilt: Mutex<HashMap<PathBuf, PrebuiltCrate>>,
    last_verdict: Mutex<String>,
    last_error_location: Mutex<Option<(String, usize)>>,
    live_vm: Mutex<Option<LiveVmDevHandle>>,
}

struct LoadedLeaf {
    exports: crate::companions::LeafExports,
    fixtures: BeamFixtures,
}

/// A Mix project's resolved packages and their Rust crates.
struct MixPackages {
    graph: MixGraph,
    leaves: Vec<GraphLeaf>,
}

static GLOBAL_DEV_SESSION: LazyLock<Mutex<Option<Arc<GlobalDevSession>>>> =
    LazyLock::new(|| Mutex::new(None));

impl GlobalDevSession {
    fn live_vm_handle(&self) -> Option<LiveVmDevHandle> {
        self.live_vm
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn resolved_leaves(&self) -> Result<Vec<DiscoveredLeafCrate>, String> {
        let configured = self
            .configured_leaves
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut leaves = match configured {
            Some(configured) => configured,
            None => discover_leaf_rust_crates(&self.project_root)?,
        };
        let packages = self
            .package_leaves
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !packages.is_empty() {
            let own: BTreeSet<PathBuf> = leaves
                .iter()
                .map(|leaf| canonical(&leaf.manifest_path))
                .collect();
            leaves.extend(
                packages
                    .iter()
                    .filter(|leaf| !own.contains(&canonical(&leaf.manifest_path)))
                    .cloned(),
            );
        }
        Ok(leaves)
    }

    /// The Mix project's packages, resolved again when `mix.exs`, `mix.lock`, or `deps` changes.
    /// `None` when this is no Mix project or Mix cannot read it.
    fn mix_packages(&self) -> Result<Option<Arc<MixPackages>>, String> {
        if !self.project_root.join("mix.exs").is_file() {
            return Ok(None);
        }
        let inputs = ["mix.exs", "mix.lock", "deps"].map(|name| self.project_root.join(name));
        let stamps = snapshot_files_mtimes(&inputs)?;
        let mut cached = self
            .mix_packages
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((seen, packages)) = cached.as_ref()
            && *seen == stamps
        {
            return Ok(Some(Arc::clone(packages)));
        }
        let mix_env = effective_mix_env(
            &self
                .project_env
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let mut unreadable = self
            .mix_unreadable
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let graph = match MixGraph::probe(&self.project_root, &[], &[("MIX_ENV", &mix_env)]) {
            Ok(graph) => graph,
            Err(error) => {
                let reason = error.reason;
                if unreadable.as_ref() != Some(&reason) {
                    crate::project::note_unreadable_mix(&self.project_root, &reason);
                }
                *unreadable = Some(reason);
                return Ok(None);
            }
        };
        *unreadable = None;
        let leaves = graph.leaf_crates()?;
        let packages = Arc::new(MixPackages { graph, leaves });
        *cached = Some((stamps, Arc::clone(&packages)));
        Ok(Some(packages))
    }

    /// The native Rust crates of the project's dependencies: those Mix resolves for a Mix
    /// project, and `deps/*` for any other.
    fn dependency_leaves(&self) -> Result<Vec<DiscoveredLeafCrate>, String> {
        if self.project_root.join("mix.exs").is_file() {
            let packages = self.mix_packages()?;
            return Ok(packages.map_or_else(Vec::new, |packages| {
                packages
                    .leaves
                    .iter()
                    .map(|found| found.leaf.clone())
                    .collect()
            }));
        }
        let mut leaves = Vec::new();
        if let Ok(entries) = std::fs::read_dir(self.project_root.join("deps")) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    leaves.extend(discover_leaf_rust_crates(&entry.path())?);
                }
            }
        }
        Ok(leaves)
    }

    /// [`Self::dependency_leaves`] for `--force-build`, which must not pass over crates because
    /// Mix cannot name them.
    fn forced_dependency_leaves(&self) -> Result<Vec<DiscoveredLeafCrate>, String> {
        let leaves = self.dependency_leaves()?;
        let unreadable = self
            .mix_unreadable
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match unreadable.as_ref() {
            Some(reason) => Err(format!(
                "`--force-build` cannot find the project's dependencies: Mix cannot read {}: {reason}",
                self.project_root.display()
            )),
            None => Ok(leaves),
        }
    }

    fn build_leaf(
        &self,
        leaf: &DiscoveredLeafCrate,
    ) -> Result<(PathBuf, BeamFixtures), Vec<DevCompileDiagnostic>> {
        build_dev_leaf_cdylib_with(
            leaf,
            &self.dream_crates_dir,
            &self.work_dir,
            &self.cargo_target_dir,
            |cdylib, metadata| {
                let fixtures = beam_fixtures::for_leaf(metadata, &leaf.manifest_path)?;
                Ok((cdylib.to_path_buf(), fixtures))
            },
        )
    }

    fn record_loaded_leaf(
        &self,
        leaf: &DiscoveredLeafCrate,
        report: &DevCrateReloadReport,
        fixtures: BeamFixtures,
    ) {
        let exports = crate::companions::LeafExports::from_report(leaf, report);
        self.loaded_leaves
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                leaf.manifest_path.clone(),
                Arc::new(LoadedLeaf { exports, fixtures }),
            );
    }
}

/// Attaches the booted CLI `VmIsolate` + `Node` handle to the active `GlobalDevSession` so the
/// background watcher and terminal shortcuts act directly on the live VM.
pub fn attach_live_node_to_dev_session(vm: &VmIsolate, node: Node) {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(err) => {
            eprintln!("dreamvm dev: cannot read the current directory ({err}); live reload is off");
            return;
        }
    };
    let session = match ensure_global_dev_session(&cwd, &cwd) {
        Ok(session) => session,
        Err(err) => {
            eprintln!("dreamvm dev: {err}; live reload is off");
            return;
        }
    };
    let handle = LiveVmDevHandle {
        node,
        code_view: Some(vm.code_server_view()),
        code_path: Some(Arc::clone(vm.code_path_handle())),
        atoms: Arc::clone(vm.atoms()),
        rustler_lease: vm.rustler_lease(),
        dir: Arc::clone(vm.dir()),
    };
    *session
        .live_vm
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(handle);
}

/// Returns `true` when `dreamvm dev`, `DREAMVM_DEV=1`, or Mix `dreamvm iex` dev mode is active.
/// Always `false` on builds or platforms without dynamic library loading, since dev reload
/// swaps Rust crates as shared libraries.
#[must_use]
pub fn is_dev_mode_active() -> bool {
    if !DevReloadRegistry::is_dlopen_available() {
        return false;
    }
    DEV_MODE_ACTIVE.load(Ordering::Acquire)
        || std::env::var_os("DREAMVM_DEV").is_some_and(|v| v == "1" || v == "true")
}

/// Enables zero-config Mix + Rustler dev interception when running `dreamvm iex` in a Mix project.
pub fn activate_implicit_mix_iex_dev_mode() {
    if !DevReloadRegistry::is_dlopen_available() {
        return;
    }
    let session = std::env::current_dir()
        .map_err(|err| format!("cannot read the current directory ({err})"))
        .and_then(|cwd| ensure_global_dev_session(&cwd, &cwd));
    match session {
        Ok(_) => DEV_MODE_ACTIVE.store(true, Ordering::Release),
        Err(err) => eprintln!("dreamvm dev: {err}; dev mode stays off"),
    }
}

/// Removes the per-process directories of loaded native generations that
/// processes which have since exited left in `generations`.
fn remove_exited_generations(generations: &Path) {
    let Ok(entries) = std::fs::read_dir(generations) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
            .filter(|&pid| pid > 0)
        else {
            continue;
        };
        #[cfg(unix)]
        let exited = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
            == Err(nix::errno::Errno::ESRCH);
        #[cfg(not(unix))]
        let exited = false;
        if exited && pid != std::process::id() as i32 {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(target_os = "linux")]
fn is_tmpfs_path(path: &Path) -> bool {
    let probe = path
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .unwrap_or_else(|| Path::new("/"));
    // Linux `TMPFS_MAGIC` (`0x01021994`) and `RAMFS_MAGIC` (`0x858458f6`).
    const TMPFS_MAGIC: u32 = 0x0102_1994;
    const RAMFS_MAGIC: u32 = 0x8584_58f6;
    rustix::fs::statfs(probe).is_ok_and(|st| {
        let ftype = st.f_type as u32;
        ftype == TMPFS_MAGIC || ftype == RAMFS_MAGIC
    })
}

#[cfg(not(target_os = "linux"))]
fn is_tmpfs_path(_path: &Path) -> bool {
    false
}

fn project_dev_cache_hash(project_root: &Path) -> String {
    let canonical = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in canonical.as_os_str().as_encoded_bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Resolves an external on-disk cache directory for leaf crate builds when no Cargo workspace
/// manifest governs `cargo_dir`, avoiding placing `dream-dev-target` inside the user's project
/// tree and never selecting a RAM-backed `tmpfs` mount.
fn resolve_external_dev_target_dir(project_root: &Path) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("DREAMVM_DEV_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return Some(explicit);
    }
    let hash = project_dev_cache_hash(project_root);
    let mut candidates = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(xdg).join("dreamvm/dev-targets").join(&hash));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        candidates.push(
            PathBuf::from(home)
                .join(".cache/dreamvm/dev-targets")
                .join(&hash),
        );
    }
    if let Some(tmpdir) = std::env::var_os("TMPDIR").filter(|v| !v.is_empty()) {
        candidates.push(
            PathBuf::from(tmpdir)
                .join("dreamvm-dev-targets")
                .join(&hash),
        );
    }
    candidates.push(std::env::temp_dir().join("dreamvm-dev-targets").join(&hash));
    candidates
        .into_iter()
        .find(|candidate| !is_tmpfs_path(candidate) && std::fs::create_dir_all(candidate).is_ok())
}

fn resolve_dev_leaf_build_dirs(
    project_root: &Path,
    cargo_dir: &Path,
) -> Result<crate::project::LeafBuildDirs, String> {
    let explicit_env = std::env::var_os("DREAMVM_DEV_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let has_cargo_manifest = cargo_dir
        .ancestors()
        .any(|dir| dir.join("Cargo.toml").is_file());

    if let Some(explicit) = explicit_env {
        return crate::project::LeafBuildDirs::for_target_dir(explicit);
    }

    if !has_cargo_manifest
        && let Some(external_target) = resolve_external_dev_target_dir(project_root)
    {
        return crate::project::LeafBuildDirs::for_target_dir(external_target);
    }

    crate::project::LeafBuildDirs::for_cargo_dir(cargo_dir)
}

/// The process-wide dev session. Its leaf builds use the Cargo configuration
/// seen from `cargo_dir`, the directory of the project's Cargo manifest.
fn ensure_global_dev_session(
    project_root: &Path,
    cargo_dir: &Path,
) -> Result<Arc<GlobalDevSession>, String> {
    let mut guard = GLOBAL_DEV_SESSION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = guard.as_ref() {
        return Ok(Arc::clone(existing));
    }
    let crate::project::LeafBuildDirs {
        cargo_target_dir,
        work_dir,
        dream_crates_dir,
    } = resolve_dev_leaf_build_dirs(project_root, cargo_dir)?;
    let generations = work_dir.join("generations");
    remove_exited_generations(&generations);
    // A crate loaded before boot reloads in the registry that owns it.
    let registry = crate::project::preloaded_registry()
        .unwrap_or_else(|| Arc::new(crate::project::new_leaf_registry(&generations)));
    let session = Arc::new(GlobalDevSession {
        project_root: project_root.to_path_buf(),
        dream_crates_dir,
        work_dir,
        cargo_target_dir,
        registry,
        configured_leaves: Mutex::new(None),
        mix_packages: Mutex::new(None),
        mix_unreadable: Mutex::new(None),
        package_leaves: Mutex::new(Vec::new()),
        loaded_leaves: Mutex::new(HashMap::new()),
        project_env: Mutex::new(Vec::new()),
        prebuilt: Mutex::new(HashMap::new()),
        last_verdict: Mutex::new("initial boot ready".to_owned()),
        last_error_location: Mutex::new(None),
        live_vm: Mutex::new(None),
    });
    *guard = Some(Arc::clone(&session));
    Ok(session)
}

fn alloc_load_nif_error_tuple(
    owner: &mut dreamvm_core_heap::region::RegionOwner,
    atoms: &dreamvm_core_word::AtomTable,
    reason: &str,
    text: &str,
) -> RawWord {
    let reason_atom = RawWord::atom(atoms.intern(reason));
    let Some((err_tup, ov)) = owner.with_heap_mut(|hm| {
        let mut list = RawWord::nil();
        for &b in text.as_bytes().iter().rev() {
            list = hm.alloc_cons(RawWord::small(i64::from(b)), list);
        }
        let inner = hm.alloc_tuple2(reason_atom, list);
        hm.alloc_tuple2(RawWord::atom(dreamvm_core_word::ATOM_ERROR), inner)
    }) else {
        return RawWord::atom(atoms.intern("load_failed"));
    };
    let mut root = err_tup;
    if let Some(scratch) = ov {
        owner.collect_minor(core::slice::from_mut(&mut root), Some(&scratch));
    }
    root
}

/// Turns on interactive reload for `vm`: dynamically loaded crates, NIF modules that rebind when
/// reloaded, and the zero-config `:erlang.load_nif/2` builder hook.
pub fn install_dev_hooks_on_core_vm(vm: &VmIsolate) {
    let cs = vm.code_server();
    cs.set_dev_reload_enabled(true);
    vm.allow_nif_upgrade_bypass();

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let Ok(session) = ensure_global_dev_session(&cwd, &cwd) else {
        return;
    };
    // Apply resolved project environment variables (including `--port`) directly into the VM's
    // `EnvStore` so arbitrary `OsString` values and `"--"` literals never go through `-env` CLI
    // token parsing or `.to_string_lossy()`.
    {
        let vm_env = vm.vm_context().env();
        let project_env = session
            .project_env
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !project_env.iter().any(|(k, _)| k == "DREAMVM_CONFIG") {
            vm_env.unset("DREAMVM_CONFIG");
        }
        for (name, value) in project_env.iter() {
            vm_env.put(name, value);
        }
    }
    let rustler_lease = vm.rustler_lease();
    let cs_weak = Arc::downgrade(&cs);
    let atoms_arc = Arc::clone(vm.atoms());

    cs.set_dev_nif_loader(Some(Arc::new(
        move |mod_name: &str,
              nif_path: &str,
              calling_pid: RawWord,
              heap: &mut dreamvm_core_heap::region::RegionOwner,
              load_info_word: RawWord,
              predecessor_has_nif: bool|
              -> Option<Result<(), RawWord>> {
            // 1. Check whether `nif_path` points to a downloaded `RustlerPrecompiled` or raw C `.so`.
            match classify_nif_artifact(Path::new(nif_path)) {
                ForeignNifClassification::RustlerPrecompiled { package } => {
                    if !FORCE_BUILD_PRECOMPILED.load(Ordering::Acquire) {
                        let diag = PrecompiledNifDiagnostic::new(&package, nif_path);
                        eprintln!("\n{diag}");
                        let msg = format!(
                            "{}; build it from source with `{}`",
                            diag.summary(),
                            diag.config_snippet
                        );
                        return Some(Err(alloc_load_nif_error_tuple(
                            heap,
                            &atoms_arc,
                            "load_failed",
                            &msg,
                        )));
                    }
                }
                ForeignNifClassification::ForeignCNif { .. }
                | ForeignNifClassification::DreamDevCdylib
                | ForeignNifClassification::NotFoundOrUnrecognized => {}
            }

            // 2. Use resolved project leaves (`dreamvm.toml`, `native/*`, `crates/*`), then those
            //    of its dependencies.
            let discovered = session.resolved_leaves().and_then(|mut leaves| {
                leaves.extend(session.dependency_leaves()?);
                Ok(leaves)
            });
            let leaves = match discovered {
                Ok(leaves) => leaves,
                Err(err) => {
                    eprintln!("[dreamvm dev] cannot discover Rust crates for `{mod_name}`: {err}");
                    return Some(Err(alloc_load_nif_error_tuple(
                        heap,
                        &atoms_arc,
                        "load_failed",
                        &err,
                    )));
                }
            };
            let target_pkg = infer_package_from_nif_path(nif_path);
            let matched = leaves.into_iter().find(|leaf| {
                let pkg_norm = leaf.package_name.replace('-', "_");
                let target_norm = target_pkg.replace('-', "_");
                pkg_norm == target_norm
                    || nif_path.contains(&leaf.package_name)
                    || nif_path.contains(&pkg_norm)
                    || mod_name
                        .to_ascii_lowercase()
                        .contains(&pkg_norm.to_ascii_lowercase())
            });

            let Some(leaf) = matched else {
                // Not a user Rustler / native crate; fall back to standard load_nif behavior.
                return None;
            };

            let prebuilt = session
                .prebuilt
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&leaf.manifest_path);
            let report_res: Result<DevCrateReloadReport, String> = match prebuilt {
                // Already built and mapped at startup: reuse `report` without double-mapping via `dlopen`.
                Some(PrebuiltCrate::Loaded(report)) => Ok(*report),
                Some(PrebuiltCrate::Built(cdylib_path)) => session
                    .registry
                    .load_crate_generation(&leaf.crate_ident, &cdylib_path)
                    .map_err(|err| {
                        eprintln!(
                            "[dreamvm dev] reload refused for `{}`: {err}",
                            leaf.package_name
                        );
                        err.to_string()
                    }),
                None => {
                    eprintln!(
                        "[dreamvm dev] compiling Rust crate `{}` for `{mod_name}`...",
                        leaf.package_name
                    );
                    match build_dev_leaf_cdylib(
                        &leaf,
                        &session.dream_crates_dir,
                        &session.work_dir,
                        &session.cargo_target_dir,
                    ) {
                        Ok(cdylib_path) => session
                            .registry
                            .load_crate_generation(&leaf.crate_ident, &cdylib_path)
                            .map_err(|err| {
                                eprintln!(
                                    "[dreamvm dev] reload refused for `{}`: {err}",
                                    leaf.package_name
                                );
                                err.to_string()
                            }),
                        Err(diags) => {
                            for d in &diags {
                                eprintln!(
                                    "[dreamvm dev] compile error at {}:{}:{}: {}",
                                    d.file, d.line, d.column, d.message
                                );
                            }
                            let summary = diags.first().map_or_else(
                                || "cargo build failed".to_owned(),
                                |d| d.message.clone(),
                            );
                            Err(summary)
                        }
                    }
                }
            };
            match report_res {
                Ok(report) => {
                    if let Some(cs_live) = cs_weak.upgrade() {
                        session
                            .registry
                            .notify_code_server(&cs_live, &atoms_arc, &report);
                    }
                    let handled = rustler_lease.as_ref().and_then(|lease| {
                        lease.on_module_load(
                            mod_name,
                            calling_pid,
                            heap,
                            load_info_word,
                            predecessor_has_nif,
                        )
                    });
                    // The generation must itself leave live entries for the module,
                    // whatever a Rustler load callback said: the shim keeps callbacks
                    // of earlier generations, so one could approve a module whose last
                    // native entry has since been retired.
                    let outcome = Some(approve_native_load(
                        report_supplies_module(&report, mod_name),
                        handled,
                        || {
                            alloc_load_nif_error_tuple(
                                heap,
                                &atoms_arc,
                                "load_failed",
                                &format!(
                                    "native crate `{}` supplies no NIF module `{mod_name}`",
                                    leaf.package_name
                                ),
                            )
                        },
                    ));
                    // The verdict reports a load that succeeded, so it is
                    // published only once a Rustler callback has not vetoed it.
                    if matches!(outcome, Some(Ok(()))) {
                        let verdict = format_reload_report_banner(&report);
                        eprintln!("{verdict}");
                        *session
                            .last_verdict
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = verdict;
                    }
                    outcome
                }
                Err(summary) => Some(Err(alloc_load_nif_error_tuple(
                    heap,
                    &atoms_arc,
                    "load_failed",
                    &summary,
                ))),
            }
        },
    )));
}

/// The verdict on a native module load: a Rustler load callback's own refusal stands, and
/// otherwise the generation must supply live entries for the module, or the module would be
/// marked NIF-loaded with nothing behind it.
fn approve_native_load<E>(
    supplies_module: bool,
    callback: Option<Result<(), E>>,
    no_entries: impl FnOnce() -> E,
) -> Result<(), E> {
    match callback {
        Some(Err(refusal)) => Err(refusal),
        _ if !supplies_module => Err(no_entries()),
        _ => Ok(()),
    }
}

/// Whether `report` leaves native entries of BEAM module `module` live: newly
/// registered or still running in place. A module whose entries were only
/// retired falls back to its Erlang definitions, so it supplies nothing.
fn report_supplies_module(report: &DevCrateReloadReport, module: &str) -> bool {
    report
        .updated_bifs
        .iter()
        .chain(&report.kept_bifs)
        .any(|(registered, _, _)| registered == module)
}

/// Formats a concise, human-friendly terminal status banner for a completed [`DevCrateReloadReport`].
#[must_use]
pub fn format_reload_report_banner(report: &DevCrateReloadReport) -> String {
    let mut details = Vec::new();
    if !report.updated_bifs.is_empty() {
        details.push(format!("{} native fn(s)", report.updated_bifs.len()));
    }
    if !report.retired_bifs.is_empty() {
        details.push(format!(
            "{} native fn(s) removed",
            report.retired_bifs.len()
        ));
    }
    for (m, f, a) in &report.kept_bifs {
        details.push(format!(
            "`{m}:{f}/{a}` was removed from Rust but keeps running until restart, since \
             loaded code calls it in place of its Erlang definition"
        ));
    }
    for r in &report.resource_actions {
        match r {
            ResourceReloadAction::Preserved { label, .. } => {
                details.push(format!("resource `{label}` preserved"));
            }
            ResourceReloadAction::QuarantinedStale {
                label,
                old_gen,
                new_gen,
                ..
            } => {
                details.push(format!(
                    "resource `{label}` layout changed (gen {old_gen} -> {new_gen})"
                ));
            }
        }
    }
    for s in &report.service_actions {
        match s {
            ServiceReloadAction::KeepInPlace { service_name, .. } => {
                details.push(format!("service `{service_name}` kept in place"));
            }
            ServiceReloadAction::MigrateAtTurnBoundary {
                service_name,
                old_gen,
                new_gen,
                ..
            } => {
                details.push(format!(
                    "service `{service_name}` migrating state (gen {old_gen} -> {new_gen})"
                ));
            }
            ServiceReloadAction::RestartSupervisedChild {
                service_name,
                old_gen,
                new_gen,
            } => {
                details.push(format!(
                    "service `{service_name}` layout changed -> child restart (gen {old_gen} -> {new_gen})"
                ));
            }
        }
    }
    if !report.changed_liveviews.is_empty() {
        details.push(format!(
            "{} LiveView template(s) updated",
            report.changed_liveviews.len()
        ));
    }
    let suffix = if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join(", "))
    };
    format!(
        "[dreamvm dev] loaded `{}` gen {} in {:.1} ms{}",
        report.crate_name,
        report.dylib_gen,
        report.swap_elapsed.as_secs_f64() * 1000.0,
        suffix
    )
}

// ============================================================================
// Three-Rung `config/*.exs` Sandbox Diff Engine
// ============================================================================

/// Action selected by the 3-rung `config/*.exs` reload classifier.
#[derive(Clone, Debug, PartialEq)]
pub enum ConfigReloadRung {
    /// Rung 1 (no restarts): `application:set_env/3` + `Mod:config_change(Changed, New, Removed)`.
    Rung1LiveConfigChange {
        /// OTP application name.
        app: String,
        /// Updated `(key, new_value_repr)` pairs.
        changed: Vec<(String, ConfigValue)>,
        /// Newly added `(key, value_repr)` pairs.
        added: Vec<(String, ConfigValue)>,
        /// Removed configuration keys.
        removed: Vec<String>,
    },
    /// Rung 2: targeted `application:stop(App)` -> `set_env` -> `application:ensure_all_started(App)`.
    Rung2TargetedAppBounce {
        /// OTP application name.
        app: String,
        /// Keys triggering the subtree bounce.
        keys: Vec<String>,
    },
    /// Rung 3: compile-time environment key recorded in `.app` `compile_env` metadata;
    /// requires recompiling affected modules and restarting `dreamvm dev`.
    Rung3CompileEnvRestart {
        /// Parameter description (`app.key`).
        parameter: String,
    },
    /// Rung 3: boot-only `:kernel` / VM flag changed; requires restarting `dreamvm dev`.
    Rung3HeldListenerVmSwap {
        /// Parameter description (`app.key`).
        parameter: String,
    },
}

/// Metadata describing running OTP applications for [`compute_three_rung_config_plan`].
#[derive(Clone, Debug, Default)]
pub struct ConfigEnvMetadata {
    /// Applications whose `.app` specification implements `Mod:config_change/3` (e.g. Phoenix apps, `logger`).
    pub apps_with_config_change: BTreeSet<String>,
    /// Keys recorded in loaded `.app` `compile_env` metadata as `(app, key)`.
    pub compile_env_keys: BTreeSet<(String, String)>,
    /// Boot-only keys on `:kernel` or `:erts` that cannot mutate in place.
    pub boot_only_keys: BTreeSet<(String, String)>,
}

/// One configuration value, either already evaluated by `Elixir.Config.Reader` on the live VM,
/// an Elixir expression string, or a typed term from an Erlang `.config` file.
#[derive(Clone, Debug, PartialEq)]
pub enum ConfigValue {
    /// Already-evaluated BEAM term produced by `Elixir.Config.Reader` on the live node.
    Term(OwnedTerm),
    /// Elixir expression text evaluated by `Code.eval_string/1`.
    Elixir(String),
    /// Typed term from an Erlang `.config` file.
    Erlang(erly_etf::Term),
}

impl ConfigValue {
    /// An already-evaluated BEAM term value.
    #[must_use]
    pub const fn term(term: OwnedTerm) -> Self {
        Self::Term(term)
    }

    /// An Elixir expression value.
    #[must_use]
    pub fn elixir(src: &str) -> Self {
        Self::Elixir(src.to_owned())
    }
}

impl std::fmt::Display for ConfigValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Term(term) => write!(f, "{term}"),
            Self::Elixir(src) => f.write_str(src),
            Self::Erlang(term) => f.write_str(erly_etf::consult::print_term(term).trim_end()),
        }
    }
}

/// Configuration snapshot: `app -> key -> value`.
pub type ConfigSnapshot = BTreeMap<String, BTreeMap<String, ConfigValue>>;

/// Computes the deterministic 3-rung reload plan between `old_cfg` and `new_cfg`
/// (`app -> key -> value`).
#[must_use]
pub fn compute_three_rung_config_plan(
    old_cfg: &ConfigSnapshot,
    new_cfg: &ConfigSnapshot,
    meta: &ConfigEnvMetadata,
) -> Vec<ConfigReloadRung> {
    let mut rungs = Vec::new();
    let all_apps: BTreeSet<&String> = old_cfg.keys().chain(new_cfg.keys()).collect();

    for app in all_apps {
        let empty = BTreeMap::new();
        let prev = old_cfg.get(app).unwrap_or(&empty);
        let next = new_cfg.get(app).unwrap_or(&empty);
        if prev == next {
            continue;
        }

        let mut changed = Vec::new();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        for (k, v_new) in next {
            match prev.get(k) {
                Some(v_old) if v_old != v_new => changed.push((k.clone(), v_new.clone())),
                None => added.push((k.clone(), v_new.clone())),
                _ => {}
            }
        }
        for k in prev.keys() {
            if !next.contains_key(k) {
                removed.push(k.clone());
            }
        }

        let touched_keys: Vec<String> = changed
            .iter()
            .map(|(k, _)| k.clone())
            .chain(added.iter().map(|(k, _)| k.clone()))
            .chain(removed.iter().cloned())
            .collect();

        // Check Rung 3 (boot-only kernel/VM flags and `.app` `compile_env` keys) first.
        let mut requires_restart = false;
        for k in &touched_keys {
            let is_builtin_boot = app == "kernel"
                && matches!(
                    k.as_str(),
                    "inet_dist_listen_min"
                        | "inet_dist_listen_max"
                        | "start_distribution"
                        | "prevent_overlapping_partitions"
                );
            if is_builtin_boot || meta.boot_only_keys.contains(&(app.clone(), k.clone())) {
                rungs.push(ConfigReloadRung::Rung3HeldListenerVmSwap {
                    parameter: format!("{app}.{k}"),
                });
                requires_restart = true;
            } else if meta.compile_env_keys.contains(&(app.clone(), k.clone())) {
                rungs.push(ConfigReloadRung::Rung3CompileEnvRestart {
                    parameter: format!("{app}.{k}"),
                });
                requires_restart = true;
            }
        }
        if requires_restart {
            continue;
        }

        // Choose Rung 1 vs Rung 2 for runtime application env updates.
        if app == "logger" || meta.apps_with_config_change.contains(app) {
            rungs.push(ConfigReloadRung::Rung1LiveConfigChange {
                app: app.clone(),
                changed,
                added,
                removed,
            });
        } else {
            rungs.push(ConfigReloadRung::Rung2TargetedAppBounce {
                app: app.clone(),
                keys: touched_keys,
            });
        }
    }

    rungs
}

/// Parses an Erlang `.config` / `sys.config` file into typed values.
///
/// # Errors
///
/// Returns a message when the file is not a valid `sys.config` list or names an
/// `include` file, which dev reload does not follow.
pub fn parse_erlang_config_snapshot(bytes: &[u8]) -> Result<ConfigSnapshot, String> {
    let config = erly_release::config::parse_sys_config(bytes)
        .map_err(|err| format!("invalid Erlang .config: {err}"))?;
    if let Some(path) = config.includes().next() {
        return Err(format!(
            "Erlang .config include `{path}` is not followed by dev reload; list its entries in the file itself"
        ));
    }
    Ok(config
        .merged_env()
        .into_iter()
        .map(|(app, env)| {
            let env = env
                .into_iter()
                .map(|(key, value)| (key.as_str().to_owned(), ConfigValue::Erlang(value)))
                .collect();
            (app.as_str().to_owned(), env)
        })
        .collect())
}

/// Turns a configuration value into the term for live `application:set_env/3` and
/// `Mod:config_change/3` calls. Evaluated `Elixir.Config.Reader` values and Erlang terms are
/// already typed; raw Elixir expressions are evaluated on `node`.
///
/// # Errors
///
/// Returns a message naming the value when evaluation fails or times out; the caller keeps the
/// previous configuration.
pub fn config_expr_to_owned_term(value: &ConfigValue, node: &Node) -> Result<OwnedTerm, String> {
    match value {
        ConfigValue::Term(term) => Ok(term.clone()),
        ConfigValue::Elixir(expr) => {
            let t = expr.trim();
            node.eval_blocking::<String, (OwnedTerm, OwnedTerm)>(
                "Elixir.Code",
                "eval_string",
                &[t.to_owned()],
                Duration::from_secs(2),
            )
            .map(|(evaluated, _bindings)| evaluated)
            .map_err(|err| format!("cannot evaluate config value `{t}`: {err}"))
        }
        ConfigValue::Erlang(term) => OwnedTerm::encode(term)
            .map_err(|err| format!("cannot encode config value `{value}`: {err}")),
    }
}

/// Evaluates every `(key, value)` before anything is written, so one bad value leaves the
/// application's environment untouched.
fn evaluate_config_values<'a>(
    node: &Node,
    pairs: impl IntoIterator<Item = (&'a String, &'a ConfigValue)>,
) -> Result<BTreeMap<String, OwnedTerm>, String> {
    let mut evaluated = BTreeMap::new();
    let mut failures = Vec::new();
    for (key, value) in pairs {
        match config_expr_to_owned_term(value, node) {
            Ok(term) => {
                evaluated.insert(key.clone(), term);
            }
            Err(err) => failures.push(format!("`{key}`: {err}")),
        }
    }
    if failures.is_empty() {
        Ok(evaluated)
    } else {
        Err(failures.join("; "))
    }
}

fn extract_binary_bytes(
    node: &Node,
    bin_term: &OwnedTerm,
    app_str: &str,
) -> Result<Vec<u8>, String> {
    if let Ok(utf8) = bin_term.decode::<String>() {
        return Ok(utf8.into_bytes());
    }
    node.eval_blocking::<OwnedTerm, Vec<u8>>(
        "erlang",
        "binary_to_list",
        std::slice::from_ref(bin_term),
        Duration::from_secs(1),
    )
    .map_err(|e| format!("failed to read binary bytes for `{app_str}.app`: {e}"))
}

fn parse_app_compile_env_keys(
    app_str: &str,
    bytes: &[u8],
) -> Result<Vec<(String, String)>, String> {
    let term = erly_etf::consult::parse_term(bytes)
        .map_err(|err| format!("failed to parse `{app_str}.app`: {err}"))?;
    let elems = erly_etf::into_tuple(term, 3).map_err(|got| {
        format!("`{app_str}.app` must contain an {{application, Name, Props}} 3-tuple, got {got}")
    })?;
    let mut elems = elems.into_iter();
    let tag = elems.next().expect("3-tuple tag");
    let name = elems.next().expect("3-tuple name");
    let props_term = elems.next().expect("3-tuple props");
    if !matches!(tag, erly_etf::Term::Atom(ref a) if a.as_str() == "application")
        || !matches!(name, erly_etf::Term::Atom(_))
    {
        return Err(format!(
            "`{app_str}.app` has malformed application specification header"
        ));
    }
    let props = erly_etf::into_list(props_term)
        .map_err(|got| format!("`{app_str}.app` properties must be a list, got {got}"))?;
    let mut keys = Vec::new();
    for prop in props {
        let mut kv = erly_etf::into_tuple(prop, 2)
            .map_err(|got| format!("`{app_str}.app` property must be a 2-tuple, got {got}"))?
            .into_iter();
        let prop_key = kv.next().expect("2-tuple key");
        let prop_val = kv.next().expect("2-tuple value");
        let erly_etf::Term::Atom(ref prop_key) = prop_key else {
            return Err(format!("`{app_str}.app` property key must be an atom"));
        };
        if prop_key.as_str() == "compile_env" {
            let entries = erly_etf::into_list(prop_val)
                .map_err(|got| format!("`{app_str}.app` compile_env must be a list, got {got}"))?;
            for entry in entries {
                let mut triple = erly_etf::into_tuple(entry, 3)
                    .map_err(|got| {
                        format!("`{app_str}.app` compile_env entry must be a 3-tuple, got {got}")
                    })?
                    .into_iter();
                let target_app = triple.next().expect("3-tuple target_app");
                let path_term = triple.next().expect("3-tuple path");
                let erly_etf::Term::Atom(ref target_app) = target_app else {
                    return Err(format!(
                        "`{app_str}.app` compile_env target app must be an atom"
                    ));
                };
                let path = erly_etf::into_list(path_term).map_err(|got| {
                    format!("`{app_str}.app` compile_env key path must be a list, got {got}")
                })?;
                if let Some(erly_etf::Term::Atom(top_key)) = path.first() {
                    keys.push((target_app.as_str().to_owned(), top_key.as_str().to_owned()));
                }
            }
        }
    }
    Ok(keys)
}

/// Queries `node` for loaded OTP applications whose callback module exports `config_change/3`
/// and any compile-time environment keys recorded under `.app` `compile_env` metadata.
///
/// # Errors
///
/// Returns an error string if the node's application inventory or metadata queries fail, or if a
/// discovered `<app>.app` file (including inside `.ez` archives) is unreadable or malformed, so
/// callers do not mistake broken metadata for an empty callback or `compile_env` set.
pub fn discover_live_config_metadata(node: &Node) -> Result<ConfigEnvMetadata, String> {
    let mut meta = ConfigEnvMetadata::default();
    let loaded = node
        .eval_blocking::<OwnedTerm, Vec<(Atom, OwnedTerm, OwnedTerm)>>(
            "application",
            "loaded_applications",
            &[],
            Duration::from_secs(2),
        )
        .map_err(|e| format!("application:loaded_applications/0 failed: {e}"))?;

    for (app_atom, _, _) in loaded {
        let app_str = app_atom.as_str().to_owned();
        let mod_term = node
            .eval_blocking::<OwnedTerm, OwnedTerm>(
                "application",
                "get_key",
                &[
                    OwnedTerm::from_atom(app_atom.clone()),
                    OwnedTerm::from_atom(Atom::known("mod")),
                ],
                Duration::from_secs(1),
            )
            .map_err(|e| format!("application:get_key({app_str}, mod) failed: {e}"))?;
        if !mod_term
            .as_atom()
            .is_some_and(|a| a.as_str() == "undefined")
            && let Ok((ok_tag, (mod_atom, _start_args))) =
                mod_term.decode::<(Atom, (Atom, OwnedTerm))>()
            && ok_tag.as_str() == "ok"
            && mod_atom.as_str() != "[]"
        {
            let exported = node
                .eval_blocking::<OwnedTerm, bool>(
                    "erlang",
                    "function_exported",
                    &[
                        OwnedTerm::from_atom(mod_atom.clone()),
                        OwnedTerm::from_atom(Atom::known("config_change")),
                        OwnedTerm::from_i64(3),
                    ],
                    Duration::from_secs(1),
                )
                .map_err(|e| {
                    format!(
                        "erlang:function_exported({}, config_change, 3) failed: {e}",
                        mod_atom.as_str()
                    )
                })?;
            if exported {
                meta.apps_with_config_change.insert(app_str.clone());
            }
        }

        // OTP `application_controller:get_key/2` only exposes fixed standard keys, so read any
        // Elixir `{compile_env, [{TargetApp, [Key | _], _Val}, ...]}` metadata from `<app>.app`
        // via archive-aware `erl_prim_loader:get_file/1` (supporting both directories and `.ez`
        // archives where `file:consult/1` fails with `{error, enotdir}`).
        let app_file_chars: Vec<OwnedTerm> = format!("{app_str}.app")
            .chars()
            .map(|c| OwnedTerm::from_i64(i64::from(u32::from(c))))
            .collect();
        let name_term = OwnedTerm::encode(&app_file_chars)
            .map_err(|e| format!("failed to encode `{app_str}.app` filename: {e}"))?;
        let where_term = node
            .eval_blocking::<OwnedTerm, OwnedTerm>(
                "code",
                "where_is_file",
                &[name_term],
                Duration::from_secs(1),
            )
            .map_err(|e| format!("code:where_is_file({app_str}.app) failed: {e}"))?;
        if where_term
            .as_atom()
            .is_some_and(|a| a.as_str() == "non_existing")
        {
            continue;
        }
        let file_term = node
            .eval_blocking::<OwnedTerm, OwnedTerm>(
                "erl_prim_loader",
                "get_file",
                &[where_term],
                Duration::from_secs(1),
            )
            .map_err(|e| format!("erl_prim_loader:get_file({app_str}.app) failed: {e}"))?;
        let (ok_tag, bin_term, _full_name) = file_term
            .decode::<(Atom, OwnedTerm, OwnedTerm)>()
            .map_err(|_| {
                format!("erl_prim_loader:get_file({app_str}.app) returned {file_term:?}")
            })?;
        if ok_tag.as_str() != "ok" {
            return Err(format!(
                "erl_prim_loader:get_file({app_str}.app) returned {file_term:?}"
            ));
        }
        let bytes = extract_binary_bytes(node, &bin_term, &app_str)?;
        for key in parse_app_compile_env_keys(&app_str, &bytes)? {
            meta.compile_env_keys.insert(key);
        }
    }
    Ok(meta)
}

fn is_ok_atom(term: &OwnedTerm) -> bool {
    term.as_atom().is_some_and(|a| a.as_str() == "ok")
}

fn eval_expect_ok(
    node: &Node,
    module: &str,
    function: &str,
    args: &[OwnedTerm],
    timeout: Duration,
) -> Result<(), String> {
    match node.eval_blocking::<OwnedTerm, OwnedTerm>(module, function, args, timeout) {
        Ok(resp) if is_ok_atom(&resp) => Ok(()),
        Ok(other) => Err(format!(
            "{module}:{function}/{} returned {other:?}",
            args.len()
        )),
        Err(err) => Err(format!("{module}:{function}/{} failed: {err}", args.len())),
    }
}

fn normalize_logger_primary_level(val: &OwnedTerm) -> OwnedTerm {
    if val.as_atom().is_some_and(|a| a.as_str() == "warn") {
        OwnedTerm::from_atom(Atom::known("warning"))
    } else {
        val.clone()
    }
}

fn logger_default_primary_level(node: &Node, timeout: Duration) -> Result<OwnedTerm, String> {
    let mod_term = node
        .eval_blocking::<OwnedTerm, OwnedTerm>(
            "application",
            "get_key",
            &[
                OwnedTerm::from_atom(Atom::known("logger")),
                OwnedTerm::from_atom(Atom::known("mod")),
            ],
            timeout,
        )
        .map_err(|err| format!("application:get_key(logger, mod) failed: {err}"))?;

    let uses_elixir_logger = match mod_term.as_atom() {
        Some(a) if a.as_str() == "undefined" => false,
        _ => match mod_term.decode::<(Atom, (Atom, OwnedTerm))>() {
            Ok((tag, (mod_atom, _))) if tag.as_str() == "ok" => {
                mod_atom.as_str() == "Elixir.Logger.App"
            }
            _ => {
                return Err(format!(
                    "application:get_key(logger, mod) returned unexpected {mod_term:?}"
                ));
            }
        },
    };

    if uses_elixir_logger {
        // Elixir 1.20.5 `Logger.App.default_level/0` defaults to `:debug`.
        return Ok(OwnedTerm::from_atom(Atom::known("debug")));
    }

    // On bare OTP, restore the configured `kernel` `logger_level` env when set,
    // falling back to OTP 29.1.2 `logger:get_logger_level/0` (`info`) when unset.
    let kernel_level = node
        .eval_blocking::<OwnedTerm, OwnedTerm>(
            "application",
            "get_env",
            &[
                OwnedTerm::from_atom(Atom::known("kernel")),
                OwnedTerm::from_atom(Atom::known("logger_level")),
            ],
            timeout,
        )
        .map_err(|err| format!("application:get_env(kernel, logger_level) failed: {err}"))?;

    if kernel_level
        .as_atom()
        .is_some_and(|a| a.as_str() == "undefined")
    {
        return Ok(OwnedTerm::from_atom(Atom::known("info")));
    }
    match kernel_level.decode::<(Atom, OwnedTerm)>() {
        Ok((tag, level)) if tag.as_str() == "ok" => Ok(level),
        _ => Err(format!(
            "application:get_env(kernel, logger_level) returned unexpected {kernel_level:?}"
        )),
    }
}

fn update_logger_primary_level(
    node: &Node,
    new_level: Option<&OwnedTerm>,
    timeout: Duration,
) -> Result<(), String> {
    let level_term = match new_level {
        Some(v) => normalize_logger_primary_level(v),
        None => logger_default_primary_level(node, timeout)?,
    };
    eval_expect_ok(
        node,
        "logger",
        "set_primary_config",
        &[OwnedTerm::from_atom(Atom::known("level")), level_term],
        timeout,
    )
}

fn is_not_started_error(term: &OwnedTerm) -> bool {
    term.decode::<(Atom, (Atom, Atom))>()
        .is_ok_and(|(tag, (reason, _))| tag.as_str() == "error" && reason.as_str() == "not_started")
}

fn eval_ensure_all_started(
    node: &Node,
    app_term: &OwnedTerm,
    timeout: Duration,
) -> Result<Vec<Atom>, String> {
    match node.eval_blocking::<OwnedTerm, OwnedTerm>(
        "application",
        "ensure_all_started",
        std::slice::from_ref(app_term),
        timeout,
    ) {
        Ok(resp) => match resp.decode::<(Atom, Vec<Atom>)>() {
            Ok((tag, started)) if tag.as_str() == "ok" => Ok(started),
            _ => Err(format!(
                "application:ensure_all_started/1 returned {resp:?}"
            )),
        },
        Err(err) => Err(format!("application:ensure_all_started/1 failed: {err}")),
    }
}

enum ConfigChangeCallbackOutcome {
    Applied,
    Skipped(String),
    Failed(String),
}

struct EnvApplyOutcome {
    value: Option<OwnedTerm>,
    logger_sync_err: Option<String>,
}

fn apply_env_mutation(
    node: &Node,
    app: &str,
    app_term: &OwnedTerm,
    key: &str,
    value: Option<&OwnedTerm>,
    timeout: Duration,
) -> Result<EnvApplyOutcome, String> {
    let ka = Atom::from_utf8(key.as_bytes()).map_err(|err| format!("invalid atom: {err}"))?;
    let kt = OwnedTerm::from_atom(ka);
    match value {
        Some(vt) => {
            let vt = vt.clone();
            eval_expect_ok(
                node,
                "application",
                "set_env",
                &[app_term.clone(), kt, vt.clone()],
                timeout,
            )
            .map(|()| {
                let logger_sync_err = if app == "logger" && key == "level" {
                    update_logger_primary_level(node, Some(&vt), timeout).err()
                } else {
                    None
                };
                EnvApplyOutcome {
                    value: Some(vt),
                    logger_sync_err,
                }
            })
        }
        None => eval_expect_ok(
            node,
            "application",
            "unset_env",
            &[app_term.clone(), kt],
            timeout,
        )
        .map(|()| {
            let logger_sync_err = if app == "logger" && key == "level" {
                update_logger_primary_level(node, None, timeout).err()
            } else {
                None
            };
            EnvApplyOutcome {
                value: None,
                logger_sync_err,
            }
        }),
    }
}

struct ConfigPlanApplyResult {
    actions: Vec<String>,
    applied_apps: BTreeSet<String>,
}

/// Advances the configuration baseline per application only for apps untouched by `plan` or
/// confirmed in `applied_apps`. Applications deferred to restart (Rung 3) or whose live apply
/// failed retain their previous baseline so subsequent saves continue diffing unapplied keys.
fn advance_config_baseline(
    prev: &ConfigSnapshot,
    next: &ConfigSnapshot,
    plan: &[ConfigReloadRung],
    applied_apps: &BTreeSet<String>,
) -> ConfigSnapshot {
    let mut planned_apps: BTreeSet<&str> = BTreeSet::new();
    for step in plan {
        match step {
            ConfigReloadRung::Rung1LiveConfigChange { app, .. }
            | ConfigReloadRung::Rung2TargetedAppBounce { app, .. } => {
                planned_apps.insert(app.as_str());
            }
            ConfigReloadRung::Rung3CompileEnvRestart { parameter }
            | ConfigReloadRung::Rung3HeldListenerVmSwap { parameter } => {
                if let Some((app, _)) = parameter.split_once('.') {
                    planned_apps.insert(app);
                }
            }
        }
    }

    let mut updated = prev.clone();
    let mut all_apps: BTreeSet<&str> = prev.keys().map(String::as_str).collect();
    all_apps.extend(next.keys().map(String::as_str));

    for app in all_apps {
        if !planned_apps.contains(app) || applied_apps.contains(app) {
            match next.get(app) {
                Some(next_kv) => {
                    updated.insert(app.to_owned(), next_kv.clone());
                }
                None => {
                    updated.remove(app);
                }
            }
        }
    }
    updated
}

/// Executes a computed 3-rung `config/*.exs` reload plan against a live [`Node`], applying
/// confirmed `application:set_env/3`, `application:unset_env/2`, `Mod:config_change/3`, and
/// local per-application `application:stop` + `application:ensure_all_started` bounces while
/// reporting restart diagnostics for compile-time or boot-only parameters.
pub fn apply_three_rung_config_plan_on_node(
    node: &Node,
    new_cfg: &ConfigSnapshot,
    plan: &[ConfigReloadRung],
) -> Vec<String> {
    apply_three_rung_config_plan_on_node_with_status(node, new_cfg, plan).actions
}

fn apply_three_rung_config_plan_on_node_with_status(
    node: &Node,
    new_cfg: &ConfigSnapshot,
    plan: &[ConfigReloadRung],
) -> ConfigPlanApplyResult {
    let mut actions = Vec::with_capacity(plan.len());
    let mut applied_apps = BTreeSet::new();
    let timeout = Duration::from_secs(5);

    for step in plan {
        match step {
            ConfigReloadRung::Rung1LiveConfigChange {
                app,
                changed,
                added,
                removed,
            } => {
                let app_atom = match Atom::from_utf8(app.as_bytes()) {
                    Ok(a) => a,
                    Err(err) => {
                        actions.push(format!(
                            "rung 1 live config_change failed for `{app}`: invalid app atom ({err})"
                        ));
                        continue;
                    }
                };
                let app_term = OwnedTerm::from_atom(app_atom);
                let mut changed_pairs: Vec<OwnedTerm> = Vec::new();
                let mut added_pairs: Vec<OwnedTerm> = Vec::new();
                let mut removed_atoms: Vec<OwnedTerm> = Vec::new();
                let mut failures: Vec<String> = Vec::new();

                let evaluated = match evaluate_config_values(
                    node,
                    changed.iter().chain(added).map(|(k, v)| (k, v)),
                ) {
                    Ok(values) => values,
                    Err(err) => {
                        actions.push(format!(
                            "rung 1 live config_change skipped for `{app}`: {err}; nothing applied"
                        ));
                        continue;
                    }
                };

                for (k, _) in changed {
                    match apply_env_mutation(node, app, &app_term, k, evaluated.get(k), timeout) {
                        Ok(outcome) => {
                            if let Some(err) = outcome.logger_sync_err {
                                failures.push(format!("logger primary level: {err}"));
                            }
                            if let (Ok(ka), Some(vt)) =
                                (Atom::from_utf8(k.as_bytes()), outcome.value)
                            {
                                let kt = OwnedTerm::from_atom(ka);
                                match OwnedTerm::encode(&(kt, vt)) {
                                    Ok(pair) => changed_pairs.push(pair),
                                    Err(err) => {
                                        failures.push(format!("encode changed `{k}` failed: {err}"))
                                    }
                                }
                            }
                        }
                        Err(err) => failures.push(format!("changed `{k}`: {err}")),
                    }
                }
                for (k, _) in added {
                    match apply_env_mutation(node, app, &app_term, k, evaluated.get(k), timeout) {
                        Ok(outcome) => {
                            if let Some(err) = outcome.logger_sync_err {
                                failures.push(format!("logger primary level: {err}"));
                            }
                            if let (Ok(ka), Some(vt)) =
                                (Atom::from_utf8(k.as_bytes()), outcome.value)
                            {
                                let kt = OwnedTerm::from_atom(ka);
                                match OwnedTerm::encode(&(kt, vt)) {
                                    Ok(pair) => added_pairs.push(pair),
                                    Err(err) => {
                                        failures.push(format!("encode added `{k}` failed: {err}"))
                                    }
                                }
                            }
                        }
                        Err(err) => failures.push(format!("added `{k}`: {err}")),
                    }
                }
                for k in removed {
                    match apply_env_mutation(node, app, &app_term, k, None, timeout) {
                        Ok(outcome) => {
                            if let Some(err) = outcome.logger_sync_err {
                                failures.push(format!("logger primary level reset: {err}"));
                            }
                            if let Ok(ka) = Atom::from_utf8(k.as_bytes()) {
                                removed_atoms.push(OwnedTerm::from_atom(ka));
                            }
                        }
                        Err(err) => failures.push(format!("removed `{k}`: {err}")),
                    }
                }

                // Invoke `Mod:config_change(Changed, New, Removed)` ONLY with confirmed updates.
                let callback_outcome = if changed_pairs.is_empty()
                    && added_pairs.is_empty()
                    && removed_atoms.is_empty()
                {
                    ConfigChangeCallbackOutcome::Skipped("no confirmed env updates".to_owned())
                } else {
                    match node.eval_blocking::<OwnedTerm, OwnedTerm>(
                        "application",
                        "get_key",
                        &[app_term, OwnedTerm::from_atom(Atom::known("mod"))],
                        timeout,
                    ) {
                        Err(err) => {
                            ConfigChangeCallbackOutcome::Failed(format!("get_key(mod): {err}"))
                        }
                        Ok(term) if term.as_atom().is_some_and(|a| a.as_str() == "undefined") => {
                            ConfigChangeCallbackOutcome::Skipped("no callback module".to_owned())
                        }
                        Ok(term) => {
                            if let Ok((ok_tag, (mod_atom, _))) =
                                term.decode::<(Atom, (Atom, OwnedTerm))>()
                                && ok_tag.as_str() == "ok"
                                && mod_atom.as_str() != "[]"
                            {
                                match (
                                    OwnedTerm::encode(&changed_pairs),
                                    OwnedTerm::encode(&added_pairs),
                                    OwnedTerm::encode(&removed_atoms),
                                ) {
                                    (Ok(c_list), Ok(a_list), Ok(r_list)) => match eval_expect_ok(
                                        node,
                                        mod_atom.as_str(),
                                        "config_change",
                                        &[c_list, a_list, r_list],
                                        timeout,
                                    ) {
                                        Ok(()) => ConfigChangeCallbackOutcome::Applied,
                                        Err(err) => ConfigChangeCallbackOutcome::Failed(err),
                                    },
                                    (c_res, a_res, r_res) => {
                                        let err = c_res
                                            .err()
                                            .or_else(|| a_res.err())
                                            .or_else(|| r_res.err())
                                            .map(|e| e.to_string())
                                            .unwrap_or_else(|| "encode error".to_owned());
                                        ConfigChangeCallbackOutcome::Failed(format!(
                                            "callback argument encode failed: {err}"
                                        ))
                                    }
                                }
                            } else {
                                ConfigChangeCallbackOutcome::Skipped(format!(
                                    "unsupported mod entry {term:?}"
                                ))
                            }
                        }
                    }
                };

                let confirmed_summary = format!(
                    "{} changed, {} added, {} removed",
                    changed_pairs.len(),
                    added_pairs.len(),
                    removed_atoms.len()
                );
                let msg = match (&callback_outcome, failures.is_empty()) {
                    (ConfigChangeCallbackOutcome::Applied, true) => format!(
                        "rung 1 live config_change applied to `{app}` ({confirmed_summary})"
                    ),
                    (ConfigChangeCallbackOutcome::Skipped(reason), true) => format!(
                        "rung 1 live config_change updated `{app}` ({confirmed_summary}; callback skipped: {reason})"
                    ),
                    (ConfigChangeCallbackOutcome::Failed(reason), true) => format!(
                        "rung 1 live config_change failed for `{app}` ({confirmed_summary}; callback failed: {reason})"
                    ),
                    (cb, false) => {
                        let cb_note = match cb {
                            ConfigChangeCallbackOutcome::Applied => "callback applied".to_owned(),
                            ConfigChangeCallbackOutcome::Skipped(r) => {
                                format!("callback skipped: {r}")
                            }
                            ConfigChangeCallbackOutcome::Failed(r) => {
                                format!("callback failed: {r}")
                            }
                        };
                        format!(
                            "rung 1 live config_change failed for `{app}` ({confirmed_summary}; {cb_note}; errors: {})",
                            failures.join("; ")
                        )
                    }
                };
                let rung_succeeded = failures.is_empty()
                    && !matches!(callback_outcome, ConfigChangeCallbackOutcome::Failed(_));
                if rung_succeeded {
                    applied_apps.insert(app.clone());
                }
                actions.push(msg);
            }
            ConfigReloadRung::Rung2TargetedAppBounce { app, keys } => {
                // Execute each application's checked bounce locally from start to finish so
                // unrelated applications' Rung 1 callbacks never observe another app stopped.
                let running_apps = match node
                    .eval_blocking::<OwnedTerm, Vec<(Atom, OwnedTerm, OwnedTerm)>>(
                        "application",
                        "which_applications",
                        &[],
                        timeout,
                    ) {
                    Ok(apps) => apps,
                    Err(err) => {
                        actions.push(format!(
                            "rung 2 targeted bounce aborted for `{app}`: failed to query running applications ({err})"
                        ));
                        continue;
                    }
                };

                let app_atom = match Atom::from_utf8(app.as_bytes()) {
                    Ok(a) => a,
                    Err(err) => {
                        actions.push(format!(
                            "rung 2 targeted bounce failed for `{app}`: invalid app atom ({err}) (restarted: false)"
                        ));
                        continue;
                    }
                };
                let app_term = OwnedTerm::from_atom(app_atom);
                let evaluated = match evaluate_config_values(
                    node,
                    keys.iter()
                        .filter_map(|k| new_cfg.get(app)?.get_key_value(k)),
                ) {
                    Ok(values) => values,
                    Err(err) => {
                        actions.push(format!(
                            "rung 2 targeted bounce skipped for `{app}`: {err}; nothing applied (restarted: false)"
                        ));
                        continue;
                    }
                };
                let was_running = running_apps.iter().any(|(a, _, _)| a.as_str() == app);
                let stopped = if !was_running {
                    false
                } else {
                    match node.eval_blocking::<OwnedTerm, OwnedTerm>(
                        "application",
                        "stop",
                        std::slice::from_ref(&app_term),
                        timeout,
                    ) {
                        Ok(resp) if is_ok_atom(&resp) => true,
                        Ok(resp) if is_not_started_error(&resp) => false,
                        Ok(other) => {
                            actions.push(format!(
                                "rung 2 targeted bounce failed for `{app}`: application:stop/1 returned {other:?} (restarted: false)"
                            ));
                            continue;
                        }
                        Err(err) => {
                            actions.push(format!(
                                "rung 2 targeted bounce failed for `{app}`: application:stop/1 failed ({err}) (restarted: false)"
                            ));
                            continue;
                        }
                    }
                };

                let mut updated_keys = Vec::new();
                let mut env_failures = Vec::new();
                for k in keys {
                    match apply_env_mutation(node, app, &app_term, k, evaluated.get(k), timeout) {
                        Ok(_) => updated_keys.push(k.clone()),
                        Err(err) => env_failures.push(format!("`{k}`: {err}")),
                    }
                }

                let mut restarted = false;
                let mut restart_err: Option<String> = None;
                if stopped {
                    match eval_ensure_all_started(node, &app_term, timeout) {
                        Ok(started) => {
                            restarted = started.iter().any(|a| a.as_str() == app);
                        }
                        Err(err) => restart_err = Some(err),
                    }
                }

                let msg = if env_failures.is_empty() && restart_err.is_none() {
                    if !stopped || restarted {
                        applied_apps.insert(app.clone());
                    }
                    format!(
                        "rung 2 targeted bounce applied to `{app}` (keys: {}, restarted: {restarted})",
                        updated_keys.join(", ")
                    )
                } else {
                    let mut notes = Vec::new();
                    if !env_failures.is_empty() {
                        notes.push(format!("env errors: {}", env_failures.join("; ")));
                    }
                    if let Some(err) = restart_err {
                        notes.push(format!("restart error: {err}"));
                    }
                    format!(
                        "rung 2 targeted bounce failed for `{app}` (updated keys: {}, restarted: {restarted}; {})",
                        updated_keys.join(", "),
                        notes.join("; ")
                    )
                };
                actions.push(msg);
            }
            ConfigReloadRung::Rung3CompileEnvRestart { parameter } => {
                actions.push(format!(
                    "rung 3 compile-time parameter `{parameter}` changed; recompile affected modules and restart `dreamvm dev`"
                ));
            }
            ConfigReloadRung::Rung3HeldListenerVmSwap { parameter } => {
                actions.push(format!(
                    "rung 3 boot-only parameter `{parameter}` changed; restart `dreamvm dev` to apply"
                ));
            }
        }
    }

    ConfigPlanApplyResult {
        actions,
        applied_apps,
    }
}

/// Whether a `code:add_pathz/1` reply is `true`; `{error, bad_directory}` is a reply too.
fn code_path_added(reply: &OwnedTerm) -> bool {
    reply.decode::<bool>().unwrap_or(false)
}

/// What a successful dependency mount did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepMount {
    /// Every module loaded, the directory is on the code path, and the application resource
    /// loaded and started (an application that was already loaded or running counts).
    Started,
    /// Every module loaded and the directory is on the code path. The directory has no
    /// application resource to start, as for a plain library.
    Library,
}

/// Whether an `application:load/1` reply is `ok` or reports the application already loaded.
fn application_load_ok(reply: &OwnedTerm) -> bool {
    reply.as_atom().is_some_and(|tag| tag.as_str() == "ok")
        || reply
            .decode::<(Atom, (Atom, Atom))>()
            .is_ok_and(|(tag, (reason, _))| {
                tag.as_str() == "error" && reason.as_str() == "already_loaded"
            })
}

/// Mounts a newly compiled dependency `ebin` directory onto a running VM: loads its `.beam`
/// files, adds it to the code path (`CodePath`, `CodeServer`, OTP `code:add_pathz/1`), and
/// starts `app` (`application:load/1`, `application:ensure_all_started/1`) when it has one.
///
/// Modules load before the path changes, so a directory that cannot be read or loaded leaves the
/// code path untouched. A later failure names the phase and what was already published; the
/// directory stays mounted, and mounting it again is safe. `app` is the application the
/// directory's resource file names; `None` mounts a library without starting anything.
///
/// # Errors
///
/// Names the phase that failed and what the failed mount left in place.
pub fn hot_mount_dep_ebin_on_node(
    node: &Node,
    code_path: Option<&Arc<std::sync::RwLock<CodePath>>>,
    code_view: Option<&dreamvm_core_exec::CodeServerView>,
    app: Option<&str>,
    ebin: &Path,
) -> Result<DepMount, String> {
    hot_mount_dep_ebins_on_node(node, code_path, code_view, &[(app, ebin)])
        .pop()
        .unwrap_or_else(|| Err("no dependency was mounted".to_owned()))
}

/// Mounts a batch of dependency directories, as [`hot_mount_dep_ebin_on_node`] does for one.
///
/// Every directory is published before any application starts, so an application that needs
/// another one from the same batch finds its directory on the code path whatever order they
/// are listed in. The results are in the order of `deps`.
pub fn hot_mount_dep_ebins_on_node(
    node: &Node,
    code_path: Option<&Arc<std::sync::RwLock<CodePath>>>,
    code_view: Option<&dreamvm_core_exec::CodeServerView>,
    deps: &[(Option<&str>, &Path)],
) -> Vec<Result<DepMount, String>> {
    let published: Vec<Result<Option<OwnedTerm>, String>> = deps
        .iter()
        .map(|&(app, ebin)| publish_dep_ebin(node, code_path, code_view, app, ebin))
        .collect();
    deps.iter()
        .zip(published)
        .map(|(&(app, _), published)| match published? {
            None => Ok(DepMount::Library),
            Some(app_term) => start_dep_application(node, app.unwrap_or_default(), &app_term),
        })
        .collect()
}

/// Loads the modules of `ebin` and puts it on the code path. The application term is returned
/// for the caller to start once the whole batch is published.
fn publish_dep_ebin(
    node: &Node,
    code_path: Option<&Arc<std::sync::RwLock<CodePath>>>,
    code_view: Option<&dreamvm_core_exec::CodeServerView>,
    app: Option<&str>,
    ebin: &Path,
) -> Result<Option<OwnedTerm>, String> {
    let app_term = app
        .map(|name| {
            Atom::from_utf8(name.as_bytes())
                .map(OwnedTerm::from_atom)
                .map_err(|err| format!("`{name}` is not a valid application name: {err}"))
        })
        .transpose()?;
    let mut beam_paths: Vec<PathBuf> = std::fs::read_dir(ebin)
        .map_err(|err| format!("cannot read {}: {err}", ebin.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| format!("cannot read {}: {err}", ebin.display()))?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "beam"))
        .collect();
    beam_paths.sort();
    for (loaded, beam) in beam_paths.iter().enumerate() {
        let bytes =
            std::fs::read(beam).map_err(|err| format!("cannot read {}: {err}", beam.display()))?;
        node.load_beam_bytes_blocking(&bytes).map_err(|err| {
            format!(
                "cannot load {}: {err} ({loaded} of {} modules loaded; the code path is unchanged)",
                beam.display(),
                beam_paths.len()
            )
        })?;
    }

    if let Some(cp) = code_path {
        cp.write()
            .unwrap_or_else(PoisonError::into_inner)
            .add_pathz(ebin);
    }
    let ebin_str = ebin.to_string_lossy().into_owned();
    if let Some(cv) = code_view {
        cv.current().add_dynamic_code_path(ebin_str.clone(), false);
    }
    let charlist: Vec<OwnedTerm> = ebin_str
        .chars()
        .map(|c| OwnedTerm::from_i64(i64::from(u32::from(c))))
        .collect();
    let path_term = OwnedTerm::encode(&charlist)
        .map_err(|err| format!("cannot encode {}: {err}", ebin.display()))?;
    let reply = node
        .eval_blocking::<OwnedTerm, OwnedTerm>(
            "code",
            "add_pathz",
            &[path_term],
            Duration::from_secs(3),
        )
        .map_err(|err| {
            format!(
                "code:add_pathz/1 failed for {}: {err} (modules are loaded)",
                ebin.display()
            )
        })?;
    if !code_path_added(&reply) {
        return Err(format!(
            "code:add_pathz/1 refused {}: {reply:?} (modules are loaded)",
            ebin.display()
        ));
    }
    Ok(app_term)
}

/// Loads and starts `app`. A start that fails unloads the descriptor this attempt loaded, so a
/// corrected resource file loads afresh on the next attempt instead of reporting
/// `already_loaded` and starting from the old one.
fn start_dep_application(node: &Node, app: &str, app_term: &OwnedTerm) -> Result<DepMount, String> {
    let reply = node
        .eval_blocking::<OwnedTerm, OwnedTerm>(
            "application",
            "load",
            std::slice::from_ref(app_term),
            Duration::from_secs(3),
        )
        .map_err(|err| {
            format!(
                "application:load/1 failed for `{app}`: {err} (modules and code path are in place)"
            )
        })?;
    if !application_load_ok(&reply) {
        return Err(format!(
            "application:load/1 rejected `{app}`: {reply:?} (modules and code path are in place)"
        ));
    }
    let loaded_here = reply.as_atom().is_some();
    eval_ensure_all_started(node, app_term, Duration::from_secs(5)).map_err(|err| {
        let unloaded = if loaded_here {
            match node.eval_blocking::<OwnedTerm, OwnedTerm>(
                "application",
                "unload",
                std::slice::from_ref(app_term),
                Duration::from_secs(3),
            ) {
                Ok(unload) if unload.as_atom().is_some_and(|tag| tag.as_str() == "ok") => {
                    "; its descriptor is unloaded".to_owned()
                }
                Ok(unload) => format!("; unloading its descriptor was refused: {unload:?}"),
                Err(unload_err) => format!("; unloading its descriptor failed: {unload_err}"),
            }
        } else {
            String::new()
        };
        format!("cannot start `{app}`: {err} (modules and code path are in place{unloaded})")
    })?;
    Ok(DepMount::Started)
}

// ============================================================================
// Live Background `deps` Hot-Mounting Discovery
// ============================================================================

/// A dependency `ebin` directory found under the build output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredDep {
    /// The application its resource file names, `None` for a directory without one (a plain
    /// library, which is mounted but never started), or why the directory's resource files
    /// cannot say.
    pub app: Result<Option<String>, String>,
    pub ebin: PathBuf,
}

/// The application an `ebin` directory holds: the stem of its only `*.app` resource file, or,
/// among several, the one named like the directory (ignoring a `-version` suffix). OTP loads
/// an application by that file name, not by the directory's name.
///
/// No resource file is `Ok(None)`, a plain library. A directory that cannot be read, a resource
/// that is not a regular file, or several resources none of which names the directory are
/// errors, so the dependency is reported rather than mounted as a library.
fn application_in_ebin(ebin: &Path) -> Result<Option<String>, String> {
    let read_error = |err: std::io::Error| format!("cannot read {}: {err}", ebin.display());
    let mut stems = Vec::new();
    for entry in std::fs::read_dir(ebin).map_err(read_error)? {
        let path = entry.map_err(read_error)?.path();
        if path.extension().is_none_or(|ext| ext != "app") {
            continue;
        }
        let kind = std::fs::symlink_metadata(&path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?
            .file_type();
        if !kind.is_file() {
            return Err(format!(
                "{} is not a regular file, so the application it names cannot be started",
                path.display()
            ));
        }
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("{} is not a UTF-8 file name", path.display()))?;
        stems.push(stem.to_owned());
    }
    stems.sort();
    if stems.len() <= 1 {
        return Ok(stems.pop());
    }
    let directory = ebin
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let directory = directory
        .rsplit_once('-')
        .map_or(directory, |(name, _)| name);
    if stems.iter().any(|stem| stem == directory) {
        return Ok(Some(directory.to_owned()));
    }
    Err(format!(
        "{} holds several application resources ({}) and none is named `{directory}`",
        ebin.display(),
        stems.join(", ")
    ))
}

/// Discovers newly compiled `_build/<env>/lib/*/ebin` or `build/dev/erlang/*/ebin` directories
/// that are not yet mounted in `known_ebins`.
#[must_use]
pub fn discover_new_dep_ebins(
    project_root: &Path,
    known_ebins: &BTreeSet<PathBuf>,
) -> Vec<DiscoveredDep> {
    let mut discovered = Vec::new();
    let search_bases = [
        project_root.join("_build/dev/lib"),
        project_root.join("_build/default/lib"),
        project_root.join("build/dev/erlang"),
    ];
    for base in &search_bases {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        for entry in entries.flatten() {
            let ebin = entry.path().join("ebin");
            if ebin.is_dir() && !known_ebins.contains(&ebin) {
                discovered.push(DiscoveredDep {
                    app: application_in_ebin(&ebin),
                    ebin,
                });
            }
        }
    }
    discovered.sort_by(|a, b| a.ebin.cmp(&b.ebin));
    discovered
}

/// The canonical PID of the local process `word` names, under the node name and creation the VM
/// runs with. The VM's own conversion packs scheduler home and generation into the serial, so
/// the term reaches that process rather than a lookalike slot of another creation.
fn live_local_pid(
    atoms: &dreamvm_core_word::AtomTable,
    word: RawWord,
) -> Option<erly_symbols::Pid> {
    let (node, creation) = atoms.node_table()?.local()?;
    let node = Atom::from_utf8(node.as_bytes()).ok()?;
    dreamvm_core_word::erly_bridge::local_raw_word_to_erly_pid(word, &node, creation).ok()
}

/// Which build of a dependency's `ebin` was mounted: the directory itself and the `.beam` and
/// `.app` files in it. A producer that deletes and recreates the directory changes the identity, and one
/// that rewrites it in place changes the files, so a rebuilt generation at the same path is
/// told apart from the one already mounted. Each file carries a hash of its bytes, because a
/// same-size rewrite can keep its modification time. The resource file counts, so correcting
/// only the descriptor of an application that failed to start is a new build.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EbinStamp {
    dir: DirIdentity,
    files: Vec<FileStamp>,
}

type FileStamp = (std::ffi::OsString, u64, Option<std::time::SystemTime>, u64);

#[cfg(unix)]
type DirIdentity = (u64, u64);
#[cfg(not(unix))]
type DirIdentity = Option<std::time::SystemTime>;

impl EbinStamp {
    fn of(ebin: &Path) -> Self {
        let dir = std::fs::metadata(ebin).ok();
        #[cfg(unix)]
        let dir = dir.map_or((0, 0), |meta| {
            use std::os::unix::fs::MetadataExt as _;
            (meta.dev(), meta.ino())
        });
        #[cfg(not(unix))]
        let dir = dir.and_then(|meta| meta.modified().ok());
        let mut files: Vec<_> = std::fs::read_dir(ebin)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "beam" || ext == "app")
            })
            .filter_map(|entry| {
                let path = entry.path();
                // The entry itself, not what it points at: only a regular file is read, so a
                // FIFO named `dep.app` cannot block the watcher.
                let meta = std::fs::symlink_metadata(&path).ok()?;
                let ft = meta.file_type();
                let (meta, content) = if ft.is_file() {
                    let bytes = std::fs::read(&path).unwrap_or_default();
                    (meta, hash_bytes(&bytes))
                } else if ft.is_symlink() {
                    // Replacing the link changes its target; a rewrite behind it still changes
                    // the target's length or modification time.
                    let target = std::fs::read_link(&path).unwrap_or_default();
                    let behind = std::fs::metadata(&path).unwrap_or(meta);
                    (behind, hash_bytes(target.as_os_str().as_encoded_bytes()))
                } else {
                    (meta, hash_bytes(b"not a regular file"))
                };
                Some((entry.file_name(), meta.len(), meta.modified().ok(), content))
            })
            .collect();
        files.sort();
        Self { dir, files }
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// A dependency `ebin` that has to be mounted, with the stamp to record once it is.
#[derive(Debug, PartialEq, Eq)]
struct DepEbin {
    app: Result<Option<String>, String>,
    ebin: PathBuf,
    stamp: EbinStamp,
}

/// The dependency ebins to mount now: those present whose build `mounted` does not hold. An
/// ebin that left the inventory is forgotten, so it mounts again when it returns. A returned
/// ebin is recorded in `mounted` by the caller only once it is on a live VM, so one that could
/// not be mounted is offered again.
fn refresh_dep_ebins(
    project_root: &Path,
    mounted: &mut BTreeMap<PathBuf, EbinStamp>,
) -> Vec<DepEbin> {
    let present = discover_new_dep_ebins(project_root, &BTreeSet::new());
    mounted.retain(|ebin, _| present.iter().any(|dep| &dep.ebin == ebin));
    present
        .into_iter()
        .filter_map(|DiscoveredDep { app, ebin }| {
            let stamp = EbinStamp::of(&ebin);
            (mounted.get(&ebin) != Some(&stamp)).then_some(DepEbin { app, ebin, stamp })
        })
        .collect()
}

// ============================================================================
// Dismissible Browser Polyglot Dev Error Overlay + Loopback Server
// ============================================================================

/// Current state served by the **Polyglot Dev Error Overlay** loopback server.
///
/// Diagnostics are keyed by subsystem (`"Rust"`, `"BEAM"`, `"Config"`, `"ABI"`, ...) so fixing
/// one subsystem never clears unrelated active compile errors from another subsystem.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevOverlayState {
    /// Monotonic revision incremented on every error or clean recovery.
    pub revision: u64,
    /// Active diagnostics keyed by subsystem (`empty` means clean / auto-clear).
    pub errors_by_subsystem: BTreeMap<String, Vec<DevCompileDiagnostic>>,
}

impl DevOverlayState {
    /// Returns `true` when no subsystem has active diagnostics.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.errors_by_subsystem.is_empty()
    }

    /// Sets active diagnostics for `subsystem`, clearing the slot when `diagnostics` is empty.
    pub fn set_subsystem_errors(
        &mut self,
        subsystem: &str,
        diagnostics: Vec<DevCompileDiagnostic>,
    ) {
        if diagnostics.is_empty() {
            self.clear_subsystem(subsystem);
            return;
        }
        self.revision += 1;
        self.errors_by_subsystem
            .insert(subsystem.to_owned(), diagnostics);
    }

    /// Clears active diagnostics for `subsystem` without disturbing other subsystems.
    pub fn clear_subsystem(&mut self, subsystem: &str) {
        if self.errors_by_subsystem.remove(subsystem).is_some() {
            self.revision += 1;
        }
    }

    /// Clears active diagnostics across all subsystems.
    pub fn clear_all(&mut self) {
        if !self.errors_by_subsystem.is_empty() {
            self.revision += 1;
            self.errors_by_subsystem.clear();
        }
    }
}

/// Renders a self-contained, dismissible HTML snippet for the **Polyglot Dev Error Overlay**.
///
/// When `state.errors_by_subsystem` is empty, renders an empty hidden container so an open browser
/// clears any prior error banner immediately on clean save.
#[must_use]
pub fn render_dev_error_overlay_html(state: &DevOverlayState) -> String {
    let mut flat: Vec<(&str, &DevCompileDiagnostic)> = Vec::new();
    for (sub, diags) in &state.errors_by_subsystem {
        for diag in diags {
            flat.push((sub.as_str(), diag));
        }
    }
    if flat.is_empty() {
        return format!(
            "<!-- dreamvm-dev-overlay:clean rev={} --><div id=\"dreamvm-dev-overlay\" data-status=\"clean\" data-rev=\"{}\" hidden></div>",
            state.revision, state.revision
        );
    }
    let (root_sub, root) = flat[0];
    let escaped_msg = html_escape(&root.message);
    let escaped_loc = html_escape(&format!("{}:{}:{}", root.file, root.line, root.column));
    let escaped_sub = html_escape(if root_sub.is_empty() {
        "Polyglot Build"
    } else {
        root_sub
    });

    let mut secondary_html = String::new();
    if flat.len() > 1 {
        secondary_html.push_str("<details style=\"margin-top:12px;\"><summary style=\"cursor:pointer;color:#94a3b8;\">Additional diagnostics (");
        secondary_html.push_str(&(flat.len() - 1).to_string());
        secondary_html.push_str(")</summary><ul style=\"margin-top:8px;padding-left:18px;\">");
        for (sub, extra) in &flat[1..] {
            secondary_html.push_str(&format!(
                "<li><strong>[{}]</strong> <code>{}</code>: {}</li>",
                html_escape(sub),
                html_escape(&format!("{}:{}:{}", extra.file, extra.line, extra.column)),
                html_escape(&extra.message)
            ));
        }
        secondary_html.push_str("</ul></details>");
    }

    format!(
        r#"<div id="dreamvm-dev-overlay" data-status="error" data-rev="{rev}" role="alert" style="position:fixed;inset:16px;z-index:2147483647;background:rgba(15,23,42,0.97);color:#f8fafc;border:2px solid #ef4444;border-radius:12px;padding:20px;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;overflow:auto;box-shadow:0 25px 50px -12px rgba(0,0,0,0.6);">
  <div style="display:flex;justify-content:space-between;align-items:center;border-bottom:1px solid #334155;padding-bottom:12px;margin-bottom:14px;">
    <div>
      <span style="background:#ef4444;color:#fff;padding:3px 8px;border-radius:6px;font-weight:700;font-size:12px;margin-right:10px;">{sub} Error</span>
      <strong style="font-size:14px;">Generation N kept running safely — fix and save to hot-reload</strong>
    </div>
    <button type="button" aria-label="Dismiss overlay" onclick="this.closest('#dreamvm-dev-overlay').remove()" style="background:#1e293b;color:#e2e8f0;border:1px solid #475569;border-radius:6px;padding:4px 10px;cursor:pointer;">Dismiss [Esc]</button>
  </div>
  <div style="color:#fca5a5;font-size:13px;margin-bottom:8px;">Root cause at <code>{loc}</code></div>
  <pre style="background:#020617;color:#f1f5f9;padding:14px;border-radius:8px;overflow-x:auto;white-space:pre-wrap;margin:0;">{msg}</pre>
  {secondary}
</div>"#,
        rev = state.revision,
        sub = escaped_sub,
        loc = escaped_loc,
        msg = escaped_msg,
        secondary = secondary_html,
    )
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Longest the overlay worker spends reading one request before it answers with what arrived.
const OVERLAY_REQUEST_DEADLINE: Duration = Duration::from_millis(250);

/// Longest the overlay worker spends delivering one response before it gives the client up.
const OVERLAY_RESPONSE_DEADLINE: Duration = Duration::from_secs(1);

/// Longest a single socket call waits, so the stop flag is seen between slices.
const OVERLAY_IO_SLICE: Duration = Duration::from_millis(50);

/// What the overlay's worker thread reports about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevOverlayWorkerStatus {
    /// Why the listener stopped serving, or `None` while it is serving (or was stopped by its
    /// owner). The overlay no longer answers requests once this is set.
    pub ended: Option<String>,
    /// The most recent response that could not be delivered in full.
    pub last_response_error: Option<String>,
}

/// Handle to the running loopback **Polyglot Dev Error Overlay** HTTP server.
///
/// Dropping the handle stops the worker and waits for it, so the loopback port is released when
/// the drop returns.
pub struct DevOverlayServer {
    addr: SocketAddr,
    state: Arc<Mutex<DevOverlayState>>,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<DevOverlayWorkerStatus>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// Whether an `accept` error concerns one connection rather than the listener.
///
/// Linux reports errors already pending on the new connection from `accept` itself (see
/// accept(2)): the client went away or its network failed, and the listener is fine.
fn accept_error_is_recoverable(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::{
        ConnectionAborted, ConnectionReset, Interrupted, TimedOut, WouldBlock,
    };
    if matches!(
        err.kind(),
        Interrupted | ConnectionAborted | ConnectionReset | TimedOut | WouldBlock
    ) {
        return true;
    }
    #[cfg(target_os = "linux")]
    if let Some(raw) = err.raw_os_error() {
        use rustix::io::Errno;
        return [
            Errno::PROTO,
            Errno::NOPROTOOPT,
            Errno::HOSTDOWN,
            Errno::NONET,
            Errno::HOSTUNREACH,
            Errno::OPNOTSUPP,
            Errno::NETUNREACH,
            Errno::NETDOWN,
        ]
        .iter()
        .any(|errno| errno.raw_os_error() == raw);
    }
    false
}

/// Whether a socket error is the call timing out rather than failing.
fn is_retryable(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
    )
}

/// Writes all of `bytes` to `writer`, giving up once `deadline` passes. Before each attempt
/// `before_each` receives the time that is left and arms the writer's own timeout with it (and
/// may refuse to continue), so a stalled peer costs at most one slice past the deadline.
fn write_before(
    writer: &mut impl Write,
    mut bytes: &[u8],
    deadline: Instant,
    before_each: &mut dyn FnMut(Duration) -> std::io::Result<()>,
) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        before_each(remaining)?;
        match writer.write(bytes) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(written) => bytes = &bytes[written..],
            Err(err) if is_retryable(&err) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Reads into `buf` until the end of the request header, a full buffer, end of input, or
/// `deadline`, whichever comes first, and returns how many bytes arrived. `before_each` is as in
/// [`write_before`]. The deadline covers the whole request, so a client that sends a byte at a
/// time cannot hold the worker past it.
fn read_request_before(
    reader: &mut impl Read,
    buf: &mut [u8],
    deadline: Instant,
    before_each: &mut dyn FnMut(Duration) -> std::io::Result<()>,
) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        before_each(remaining)?;
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(err) if is_retryable(&err) => {}
            Err(_) => break,
        }
    }
    Ok(total)
}

impl DevOverlayServer {
    /// Starts the loopback overlay HTTP server (`127.0.0.1:<port>`).
    ///
    /// # Errors
    ///
    /// Returns an [`std::io::Error`] if binding the loopback listener fails.
    pub fn start(port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(DevOverlayState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(DevOverlayWorkerStatus::default()));

        let state_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let status_bg = Arc::clone(&status);
        let worker = std::thread::Builder::new()
            .name("dreamvm-dev-overlay".into())
            .spawn(move || serve_overlay(&listener, addr, &state_bg, &stop_bg, &status_bg))?;

        Ok(Self {
            addr,
            state,
            stop,
            status,
            worker: Some(worker),
        })
    }

    /// The worker thread's health: whether its listener has stopped, and the last response it
    /// could not deliver.
    #[must_use]
    pub fn worker_status(&self) -> DevOverlayWorkerStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Bound loopback socket address (`127.0.0.1:<port>`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Publishes compilation/reload errors for `subsystem` to the overlay (leaving Gen `N` alive
    /// and preserving active diagnostics from other subsystems).
    pub fn set_subsystem_errors(&self, subsystem: &str, diagnostics: Vec<DevCompileDiagnostic>) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.set_subsystem_errors(subsystem, diagnostics);
    }

    /// Clears active errors for `subsystem` without disturbing other subsystems.
    pub fn clear_subsystem(&self, subsystem: &str) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear_subsystem(subsystem);
    }

    /// Publishes compilation/reload errors for `subsystem` to the overlay (leaving Gen `N` alive).
    pub fn publish_errors(&self, subsystem: &str, diagnostics: Vec<DevCompileDiagnostic>) {
        self.set_subsystem_errors(subsystem, diagnostics);
    }

    /// Clears all active errors across every subsystem.
    pub fn clear(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear_all();
    }

    /// Returns a snapshot of the current overlay state.
    #[must_use]
    pub fn snapshot(&self) -> DevOverlayState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for DevOverlayServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // The worker polls the flag between requests and bounds each request by its read
            // timeout and response deadline, so this wait is short.
            let _ = worker.join();
        }
    }
}

/// The overlay worker: serves one request at a time until `stop` is set or the listener fails.
fn serve_overlay(
    listener: &TcpListener,
    addr: SocketAddr,
    state: &Mutex<DevOverlayState>,
    stop: &AtomicBool,
    health: &Mutex<DevOverlayWorkerStatus>,
) {
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let record = |what: &str, err: &std::io::Error| {
                    if !stop.load(Ordering::Acquire) {
                        health
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .last_response_error = Some(format!("{what}: {err}"));
                    }
                };
                // Every socket call is armed with the time left and checks the stop flag, so
                // neither a trickling nor a stalled client delays teardown by more than a slice.
                let armed = |remaining: Duration, set: &dyn Fn(Duration) -> std::io::Result<()>| {
                    if stop.load(Ordering::Acquire) {
                        return Err(std::io::Error::other("the overlay is stopping"));
                    }
                    set(remaining.min(OVERLAY_IO_SLICE))
                };
                if let Err(err) = stream.set_nonblocking(false) {
                    record("connection setup", &err);
                    continue;
                }
                let mut req_buf = [0u8; 1024];
                let mut socket = &stream;
                let total = match read_request_before(
                    &mut socket,
                    &mut req_buf,
                    Instant::now() + OVERLAY_REQUEST_DEADLINE,
                    &mut |remaining| {
                        armed(remaining, &|slice| stream.set_read_timeout(Some(slice)))
                    },
                ) {
                    Ok(total) => total,
                    Err(err) => {
                        record("request", &err);
                        continue;
                    }
                };
                let req = String::from_utf8_lossy(&req_buf[..total]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let snap = state.lock().unwrap_or_else(PoisonError::into_inner).clone();
                let (content_type, body) = if path.starts_with("/overlay.js") {
                    (
                        "application/javascript; charset=utf-8",
                        render_overlay_client_js(addr),
                    )
                } else if path.starts_with("/status.json") {
                    let status = if snap.is_clean() { "clean" } else { "error" };
                    let html_json = serde_json::to_string(&render_dev_error_overlay_html(&snap))
                        .unwrap_or_else(|_| "\"\"".to_owned());
                    (
                        "application/json; charset=utf-8",
                        format!(
                            "{{\"revision\":{},\"status\":\"{}\",\"html\":{}}}",
                            snap.revision, status, html_json
                        ),
                    )
                } else {
                    (
                        "text/html; charset=utf-8",
                        render_dev_error_overlay_html(&snap),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let delivered = write_before(
                    &mut socket,
                    resp.as_bytes(),
                    Instant::now() + OVERLAY_RESPONSE_DEADLINE,
                    &mut |remaining| {
                        armed(remaining, &|slice| stream.set_write_timeout(Some(slice)))
                    },
                )
                .and_then(|()| socket.flush());
                if let Err(err) = delivered {
                    record(path, &err);
                }
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) if accept_error_is_recoverable(&e) => {}
            Err(e) => {
                eprintln!("[dreamvm dev] error overlay listener stopped: {e}");
                health.lock().unwrap_or_else(PoisonError::into_inner).ended = Some(e.to_string());
                return;
            }
        }
    }
}

fn render_overlay_client_js(addr: SocketAddr) -> String {
    format!(
        r#"(() => {{
  let lastRev = 0;
  document.addEventListener('keydown', (ev) => {{
    if (ev.key === 'Escape') {{
      const el = document.getElementById('dreamvm-dev-overlay');
      if (el) el.remove();
    }}
  }});
  setInterval(async () => {{
    try {{
      const res = await fetch('http://{addr}/status.json');
      const data = await res.json();
      if (data.revision === lastRev) return;
      lastRev = data.revision;
      const prev = document.getElementById('dreamvm-dev-overlay');
      if (prev) prev.remove();
      if (data.status === 'error' && data.html) {{
        document.body.insertAdjacentHTML('beforeend', data.html);
      }}
    }} catch (_) {{}}
  }}, 400);
}})();"#
    )
}

// ============================================================================
// 1-Key Terminal Action Dispatcher
// ============================================================================

/// Interactive 1-key terminal command recognized by `dreamvm dev`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalShortcut {
    /// `[r]` — reload changed modules / restart drifted child subtree.
    ReloadChanged,
    /// `[k]` — terminate & supervisor-restart stranded `old`-code PIDs.
    KillStrandedOldPids,
    /// `[R]` — trigger zero-drop full host rebuild (`LISTEN_FDS` / `SCM_RIGHTS`).
    FullZeroDropRebuild,
    /// `[f]` — enable `:force_build` for `RustlerPrecompiled` packages in this session.
    ForceBuildPrecompiled,
    /// `[s]` — print live `dreamvm:code_info/0` status summary.
    PrintCodeInfoStatus,
    /// `[w]` — explain last reload verdict and toggle warning verbosity.
    ExplainLastVerdict,
    /// `[o]` — open root error location in `$EDITOR` (or browser URL).
    OpenInEditor,
}

/// Maps a pressed character to a [`TerminalShortcut`].
#[must_use]
pub const fn parse_terminal_shortcut(ch: char) -> Option<TerminalShortcut> {
    match ch {
        'r' => Some(TerminalShortcut::ReloadChanged),
        'k' => Some(TerminalShortcut::KillStrandedOldPids),
        'R' => Some(TerminalShortcut::FullZeroDropRebuild),
        'f' => Some(TerminalShortcut::ForceBuildPrecompiled),
        's' => Some(TerminalShortcut::PrintCodeInfoStatus),
        'w' => Some(TerminalShortcut::ExplainLastVerdict),
        'o' => Some(TerminalShortcut::OpenInEditor),
        _ => None,
    }
}

/// Formats the interactive shortcut help bar shown by `dreamvm dev`.
#[must_use]
pub const fn shortcut_status_bar() -> &'static str {
    "[dreamvm dev] keys: [r] reload  [k] clear old-code PIDs  [R] zero-drop rebuild  [f] force-build NIFs  [s] code_info  [w] verdict  [o] editor"
}

/// Executes a [`TerminalShortcut`] against the active `dreamvm dev` session and returns a human-readable status message.
pub fn execute_terminal_shortcut(shortcut: TerminalShortcut) -> String {
    let session_opt = GLOBAL_DEV_SESSION
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();

    match shortcut {
        TerminalShortcut::ReloadChanged => {
            if let Some(session) = session_opt {
                let mut reloaded = 0usize;
                let mut problems = Vec::new();
                let leaves = match session.resolved_leaves() {
                    Ok(leaves) => leaves,
                    Err(err) => {
                        return format!("[dreamvm dev] [r] cannot discover native crates: {err}");
                    }
                };
                for leaf in leaves {
                    let name = &leaf.package_name;
                    let built = build_dev_leaf_cdylib(
                        &leaf,
                        &session.dream_crates_dir,
                        &session.work_dir,
                        &session.cargo_target_dir,
                    );
                    let cdylib_path = match built {
                        Ok(path) => path,
                        Err(diags) => {
                            let first = diags.first().map_or_else(String::new, |d| {
                                format!(" at {}:{}: {}", d.file, d.line, d.message)
                            });
                            problems.push(format!("`{name}` did not build{first}"));
                            continue;
                        }
                    };
                    match session
                        .registry
                        .load_crate_generation(&leaf.crate_ident, &cdylib_path)
                    {
                        Ok(report) => {
                            let failed = notify_live_vm_after_rust_reload(&session, name, &report);
                            reloaded += 1;
                            if let Some(note) = nif_load_failure_note(&failed) {
                                problems.push(format!("`{name}` loaded, but {note}"));
                            }
                        }
                        Err(err) => problems.push(format!("`{name}` did not load: {err}")),
                    }
                }
                if let Some(live) = session.live_vm_handle() {
                    let _ = live.node.eval_blocking::<OwnedTerm, OwnedTerm>(
                        "Elixir.IEx.Helpers",
                        "recompile",
                        &[],
                        Duration::from_secs(5),
                    );
                }
                let mut message = format!("[dreamvm dev] [r] reloaded {reloaded} native crate(s)");
                for problem in problems {
                    message.push_str("; ");
                    message.push_str(&problem);
                }
                message
            } else {
                FORCE_OUTER_REBUILD_REQUESTED.store(true, Ordering::Release);
                "[dreamvm dev] [r] scheduled reload".to_owned()
            }
        }
        TerminalShortcut::KillStrandedOldPids => {
            let Some(session) = session_opt else {
                return "[dreamvm dev] [k] no active VM session".to_owned();
            };
            let Some(live) = session.live_vm_handle() else {
                return "[dreamvm dev] [k] no in-process BEAM VM attached".to_owned();
            };
            let Some(cs) = live.code_view.as_ref().map(|v| v.current()) else {
                return "[dreamvm dev] [k] code server unavailable".to_owned();
            };
            let mut killed = 0usize;
            for (mod_atom_id, old_mod_id) in cs.modules_with_old_code() {
                for lingering in live.dir.lingering_processes_for_mod_id(old_mod_id) {
                    if let Some(pid) = live_local_pid(&live.atoms, lingering.pid)
                        && let Ok(pid_term) = OwnedTerm::encode(&pid)
                    {
                        let _ = live.node.eval_blocking::<OwnedTerm, OwnedTerm>(
                            "erlang",
                            "exit",
                            &[pid_term, OwnedTerm::from_atom(Atom::known("kill"))],
                            Duration::from_secs(2),
                        );
                        killed += 1;
                    }
                }
                if let Some(mod_name) = live.atoms.resolve(mod_atom_id)
                    && let Ok(ma) = Atom::from_utf8(mod_name.as_bytes())
                {
                    let _ = live.node.eval_blocking::<OwnedTerm, OwnedTerm>(
                        "code",
                        "soft_purge",
                        &[OwnedTerm::from_atom(ma)],
                        Duration::from_secs(2),
                    );
                }
            }
            format!("[dreamvm dev] [k] terminated {killed} stranded old-code process(es)")
        }
        TerminalShortcut::FullZeroDropRebuild => {
            FORCE_OUTER_REBUILD_REQUESTED.store(true, Ordering::Release);
            "[dreamvm dev] [R] requested zero-drop host rebuild".to_owned()
        }
        TerminalShortcut::ForceBuildPrecompiled => {
            FORCE_BUILD_PRECOMPILED.store(true, Ordering::Release);
            "[dreamvm dev] [f] enabled `:force_build` for `RustlerPrecompiled` NIFs in this session"
                .to_owned()
        }
        TerminalShortcut::PrintCodeInfoStatus => {
            if let Some(session) = session_opt {
                let crates = session.registry.loaded_crates();
                let pinned_total: u64 = crates.iter().map(|c| c.total_pinned_bytes).sum();
                let epoch = session
                    .live_vm_handle()
                    .and_then(|l| l.code_view.map(|cv| cv.current().dev_epoch()))
                    .unwrap_or(0);
                format!(
                    "[dreamvm dev] [s] dev_epoch={epoch}, native_crates={}, pinned_bytes={pinned_total}",
                    crates.len()
                )
            } else {
                "[dreamvm dev] [s] dev_epoch=0, native_crates=0, pinned_bytes=0".to_owned()
            }
        }
        TerminalShortcut::ExplainLastVerdict => {
            let warnings_on = toggle_warnings_display();
            let verdict = session_opt
                .map(|s| {
                    s.last_verdict
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                })
                .unwrap_or_else(|| "no reload recorded yet".to_owned());
            format!("[dreamvm dev] [w] last verdict: {verdict} (warnings={warnings_on})")
        }
        TerminalShortcut::OpenInEditor => {
            let loc = session_opt.and_then(|s| {
                s.last_error_location
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            });
            let editor = std::env::var("VISUAL")
                .or_else(|_| std::env::var("EDITOR"))
                .ok();
            open_error_in_editor(editor.as_deref(), loc)
        }
    }
}

/// Opens the latest recorded compile error in `editor` for the `[o]` shortcut, and says what
/// happened.
fn open_error_in_editor(editor: Option<&str>, location: Option<(String, usize)>) -> String {
    match (editor, location) {
        (Some(ed), Some((file, line))) => {
            match Command::new(ed).arg(format!("+{line}")).arg(&file).spawn() {
                Ok(_) => format!("[dreamvm dev] [o] opened {file}:{line} in `{ed}`"),
                Err(err) => format!(
                    "[dreamvm dev] [o] cannot start `{ed}` ({err}); latest root error at {file}:{line}"
                ),
            }
        }
        (None, Some((file, line))) => {
            format!("[dreamvm dev] [o] latest root error at {file}:{line} ($EDITOR unset)")
        }
        (_, None) => "[dreamvm dev] [o] no compile error recorded".to_owned(),
    }
}

/// Tells the live VM about a reloaded crate and reruns the Rustler `load` callback of each
/// module the crate touched. Returns the modules whose callback refused the new generation.
fn notify_live_vm_after_rust_reload(
    session: &GlobalDevSession,
    crate_name: &str,
    report: &DevCrateReloadReport,
) -> Vec<String> {
    let mut failed = Vec::new();
    let Some(live) = session.live_vm_handle() else {
        return failed;
    };
    if let Some(ref cv) = live.code_view {
        let cs_live = cv.current();
        session
            .registry
            .notify_code_server(&cs_live, &live.atoms, report);
    }
    if let Some(ref lease) = live.rustler_lease {
        let mut touched_mods: BTreeSet<String> = report
            .updated_bifs
            .iter()
            .chain(&report.retired_bifs)
            .map(|(m, _, _)| m.clone())
            .collect();
        for m in dreamvm_rustler_shim::__private::dev_rustler_modules_for_crate(crate_name) {
            touched_mods.insert(m.to_owned());
        }
        failed = reload_rustler_modules(lease.as_ref(), touched_mods);
    }
    failed
}

/// Reloads the NIFs of each Rustler module from the new crate generation and returns the
/// modules whose load failed, whether in resource registration or the `load` callback.
fn reload_rustler_modules(
    lease: &dyn dreamvm_core_bif::nif_rustler_bridge::CoreVmRustlerLease,
    modules: BTreeSet<String>,
) -> Vec<String> {
    let mut failed = Vec::new();
    for mod_name in modules {
        let mut owner = dreamvm_core_heap::region::RegionOwner::with_capacity(64, 8);
        let outcome = lease.on_module_load(
            &mod_name,
            RawWord::nil(),
            &mut owner,
            RawWord::small(0),
            true,
        );
        if matches!(outcome, Some(Err(_))) {
            failed.push(mod_name);
        }
    }
    failed
}

/// Names the modules whose NIF load failed for a reloaded crate, if any did.
fn nif_load_failure_note(failed: &[String]) -> Option<String> {
    if failed.is_empty() {
        return None;
    }
    let modules = failed
        .iter()
        .map(|m| format!("`{m}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("loading its NIFs into {modules} failed"))
}

/// Runs each shortcut key read from `input` until end of input or `stop`; a read error, such
/// as input that is not UTF-8, ends the loop and is returned. Input that arrives as `stop` is
/// set is dropped rather than run.
fn read_shortcuts(
    mut input: impl std::io::BufRead,
    stop: &AtomicBool,
    mut run: impl FnMut(TerminalShortcut),
) -> std::io::Result<()> {
    let mut line = String::new();
    while !stop.load(Ordering::Acquire) {
        line.clear();
        if input.read_line(&mut line)? == 0 || stop.load(Ordering::Acquire) {
            break;
        }
        line.trim()
            .chars()
            .filter_map(parse_terminal_shortcut)
            .for_each(&mut run);
    }
    Ok(())
}

/// Standard input that reads as end of input once `stop` is set, instead of staying inside a
/// blocking `read` the thread could never leave.
///
/// The wait is a `poll` over the input and a wake pipe, so stopping the reader (a byte written
/// to the pipe) ends it at once and no timeout paces it. A hang-up or error on the input also
/// ends the wait, and the `read` that follows reports end of input or the error.
///
/// The input stays in blocking mode: `O_NONBLOCK` belongs to the open file description that
/// fd 0 shares with every process that inherited it, so setting it would turn the stdio of
/// those processes non-blocking. The `read` after a ready `poll` therefore relies on this
/// reader being the only one consuming standard input: `dreamvm dev` runs it only without an
/// interactive shell, and the builds, producers and child runtimes it starts get a null stdin.
#[cfg(unix)]
struct StoppableInput<'a, Fd: std::os::fd::AsFd> {
    fd: Fd,
    /// Becomes readable when the reader's owner asks it to stop.
    wake: &'a std::os::fd::OwnedFd,
    stop: &'a AtomicBool,
    /// Called just before each wait for input; tests use it to know the reader is parked.
    waiting: Option<&'a dyn Fn()>,
}

#[cfg(unix)]
impl<Fd: std::os::fd::AsFd> Read for StoppableInput<'_, Fd> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use rustix::event::{PollFd, PollFlags};
        loop {
            if self.stop.load(Ordering::Acquire) {
                return Ok(0);
            }
            if let Some(waiting) = self.waiting {
                waiting();
            }
            let mut fds = [
                PollFd::new(&self.fd, PollFlags::IN),
                PollFd::new(self.wake, PollFlags::IN),
            ];
            match rustix::event::poll(&mut fds, None) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(err) => return Err(err.into()),
            }
            if !fds[1].revents().is_empty() {
                return Ok(0);
            }
            return match rustix::io::read(&self.fd, &mut *buf) {
                Err(rustix::io::Errno::INTR) => continue,
                result => result.map_err(Into::into),
            };
        }
    }
}

/// The thread reading shortcut keys from standard input. Dropping the guard stops the reader
/// and, where its reads can be interrupted, waits for it, so a session does not return to its
/// caller with a reader still attached to stdin.
struct ShortcutReader {
    stop: Arc<AtomicBool>,
    /// Joined on drop where the reader's reads can be interrupted (Unix).
    #[cfg_attr(not(unix), allow(dead_code))]
    thread: Option<std::thread::JoinHandle<()>>,
    /// Written on drop to wake the reader out of its wait for input.
    #[cfg(unix)]
    wake: Option<std::os::fd::OwnedFd>,
}

impl Drop for ShortcutReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Without `poll`, a blocked `read_line` cannot be interrupted; joining would hang.
        #[cfg(unix)]
        {
            if let Some(wake) = &self.wake {
                let _ = rustix::io::write(wake, &[0]);
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

/// A pipe whose ends close on `exec`. `pipe_with(CLOEXEC)` is unavailable on Apple targets,
/// so the flag is set after creation; the pipe is private to this process until a thread
/// starts, and the children `dev` spawns are started later.
#[cfg(unix)]
fn wake_pipe() -> rustix::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    let (rx, tx) = rustix::pipe::pipe()?;
    rustix::io::fcntl_setfd(&rx, rustix::io::FdFlags::CLOEXEC)?;
    rustix::io::fcntl_setfd(&tx, rustix::io::FdFlags::CLOEXEC)?;
    Ok((rx, tx))
}

fn spawn_nonblocking_shortcut_reader() -> ShortcutReader {
    let stop = Arc::new(AtomicBool::new(false));
    let reader_stop = Arc::clone(&stop);
    #[cfg(unix)]
    let (wake_rx, wake_tx) = match wake_pipe() {
        Ok(pipe) => pipe,
        Err(err) => {
            eprintln!(
                "[dreamvm dev] keyboard shortcuts are unavailable: cannot create their wake pipe ({err})"
            );
            return ShortcutReader {
                stop,
                thread: None,
                wake: None,
            };
        }
    };
    let spawned = std::thread::Builder::new()
        .name("dreamvm-dev-keys".into())
        .spawn(move || {
            let on_shortcut = |shortcut| eprintln!("{}", execute_terminal_shortcut(shortcut));
            #[cfg(unix)]
            let read = read_shortcuts(
                std::io::BufReader::new(StoppableInput {
                    fd: std::io::stdin(),
                    wake: &wake_rx,
                    stop: &reader_stop,
                    waiting: None,
                }),
                &reader_stop,
                on_shortcut,
            );
            #[cfg(not(unix))]
            let read = read_shortcuts(std::io::stdin().lock(), &reader_stop, on_shortcut);
            if let Err(err) = read {
                eprintln!("[dreamvm dev] keyboard shortcuts stopped: cannot read stdin ({err})");
            }
        });
    let thread = match spawned {
        Ok(handle) => {
            #[cfg(unix)]
            eprintln!("{}", shortcut_status_bar());
            Some(handle)
        }
        Err(err) => {
            eprintln!(
                "[dreamvm dev] keyboard shortcuts are unavailable: cannot start their reader ({err})"
            );
            None
        }
    };
    ShortcutReader {
        stop,
        thread,
        #[cfg(unix)]
        wake: Some(wake_tx),
    }
}

// ============================================================================
// Entry Point (`dreamvm dev`)
// ============================================================================

/// The process-wide dev state one `run` call turns on, restored when the call returns by any
/// path: the dev-mode and force-build flags, and a global session the call created.
struct DevRunScope {
    dev_mode: bool,
    force_build: bool,
    had_session: bool,
}

impl DevRunScope {
    fn enter(force_build: bool) -> Self {
        let scope = Self {
            dev_mode: DEV_MODE_ACTIVE.swap(true, Ordering::AcqRel),
            force_build: FORCE_BUILD_PRECOMPILED.load(Ordering::Acquire),
            had_session: GLOBAL_DEV_SESSION
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some(),
        };
        if force_build {
            FORCE_BUILD_PRECOMPILED.store(true, Ordering::Release);
        }
        scope
    }
}

impl Drop for DevRunScope {
    fn drop(&mut self) {
        DEV_MODE_ACTIVE.store(self.dev_mode, Ordering::Release);
        FORCE_BUILD_PRECOMPILED.store(self.force_build, Ordering::Release);
        if !self.had_session {
            GLOBAL_DEV_SESSION
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        }
    }
}

/// Executes the `dreamvm dev` subcommand.
pub fn run(mut args: DevArgs, bundle: RuntimeBundle) -> ExitCode {
    if !DevReloadRegistry::is_dlopen_available() {
        eprintln!(
            "dreamvm dev: in-process native hot reload needs a Unix host; use `dreamvm run` on this platform"
        );
        return ExitCode::from(EXIT_USAGE);
    }

    let project_dir = args
        .path
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let topology = match project_topology(&project_dir, &mut args) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("dreamvm dev: {err}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let _scope = DevRunScope::enter(args.force_build);

    let overlay = if args.no_overlay {
        None
    } else {
        DevOverlayServer::start(args.overlay_port)
            .inspect_err(|err| {
                eprintln!(
                    "[dreamvm dev] cannot start the error overlay on port {} ({err}); continuing without it",
                    args.overlay_port
                );
            })
            .ok()
    };
    if let Some(ov) = &overlay {
        eprintln!(
            "[dreamvm dev] Polyglot Dev Error Overlay listening on http://{}/overlay.js",
            ov.local_addr()
        );
    }
    match topology {
        DevTopology::BeamOuter { root, tool } => {
            run_beam_outer(&root, tool, &args, bundle, overlay)
        }
        DevTopology::RustOuter {
            root,
            package_name,
            bin_name,
        } => run_rust_outer(&root, package_name.as_deref(), &bin_name, &args, overlay),
    }
}

/// Classify the project from `dreamvm.toml` when one is found (filling the
/// project context in `args`), else from the build files in `project_dir`.
fn project_topology(project_dir: &Path, args: &mut DevArgs) -> Result<DevTopology, String> {
    use crate::project::{Project, ProjectShape};
    let Some(project) = Project::discover_in(
        project_dir,
        args.manifest.as_deref(),
        args.config.as_deref(),
        args.profile.as_deref(),
        args.locked,
        dreamvm_host_runtime::config::unified::SubcommandKind::Dev,
    )?
    else {
        return detect_project_topology(project_dir);
    };
    match project.shape() {
        ProjectShape::RustBinary(binary) => {
            args.managed_beam = project.beam_projects();
            args.rust_manifest = Some(binary.manifest.clone());
            args.project_env = project.child_env("dev", None);
            Ok(DevTopology::RustOuter {
                root: project.dir.clone(),
                package_name: binary.package,
                bin_name: binary.bin,
            })
        }
        ProjectShape::Beam => {
            args.project_leaves = Some(project.leaf_crates()?);
            args.rust_manifest = project.rust_manifest();
            args.project_env = project.child_env("dev", None);
            let primary = project.beam_projects().into_iter().next();
            let (root, tool) = match primary {
                Some(beam) => {
                    let tool = match beam.kind {
                        dreamvm_host_runtime::config::BeamProjectKind::Mix => BeamBuildTool::Mix {
                            is_phoenix: mix_project_is_phoenix(&beam.dir),
                        },
                        dreamvm_host_runtime::config::BeamProjectKind::Gleam => {
                            BeamBuildTool::Gleam
                        }
                        dreamvm_host_runtime::config::BeamProjectKind::Rebar3 => {
                            BeamBuildTool::Rebar3
                        }
                    };
                    (beam.dir, tool)
                }
                None => (project.dir.clone(), BeamBuildTool::DreamManifest),
            };
            Ok(DevTopology::BeamOuter { root, tool })
        }
        ProjectShape::RustLibrary(manifest) => Err(format!(
            "{} is a Rust library with no binary target and no BEAM code to develop against; \
             run its tests with `dreamvm test`",
            manifest.display()
        )),
        ProjectShape::Empty => Err(format!(
            "{} configures no Rust binary and no BEAM code",
            project.manifest_path.display()
        )),
    }
}

fn run_beam_outer(
    root: &Path,
    tool: BeamBuildTool,
    args: &DevArgs,
    bundle: RuntimeBundle,
    overlay: Option<DevOverlayServer>,
) -> ExitCode {
    let cargo_dir = args
        .rust_manifest
        .as_deref()
        .and_then(Path::parent)
        .unwrap_or(root);
    let session = match ensure_global_dev_session(root, cargo_dir) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("dreamvm dev: {err}");
            return ExitCode::FAILURE;
        }
    };

    {
        let mut env_store = session
            .project_env
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *env_store = args.project_env.clone();
        if let Some(port) = args.port {
            env_store.push((
                "PORT".to_owned(),
                std::ffi::OsString::from(port.to_string()),
            ));
        }
    }

    // Prebuild the leaf Rust crates `dreamvm.toml` names, or `native/*` and `crates/*`, and those
    // of the Mix project's other packages. A fetched Rustler package waits for its NIF to load.
    if let Some(leaves) = args.project_leaves.clone() {
        *session
            .configured_leaves
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(leaves);
    }
    let leaves = session.mix_packages().and_then(|packages| {
        if let Some(packages) = packages {
            *session
                .package_leaves
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = packages
                .leaves
                .iter()
                .filter(|found| !found.optional())
                .map(|found| found.leaf.clone())
                .collect();
        }
        session.resolved_leaves()
    });
    let leaves = match leaves {
        Ok(leaves) => leaves,
        Err(err) => {
            eprintln!("dreamvm dev: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut compile_errors = Vec::new();
    for leaf in &leaves {
        eprintln!(
            "[dreamvm dev] prebuilding leaf Rust crate `{}`...",
            leaf.package_name
        );
        match session.build_leaf(leaf) {
            Ok((cdylib_path, fixtures)) => match session
                .registry
                .load_crate_generation(&leaf.crate_ident, &cdylib_path)
            {
                Ok(report) => {
                    eprintln!("{}", format_reload_report_banner(&report));
                    session.record_loaded_leaf(leaf, &report, fixtures);
                    session
                        .prebuilt
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(
                            leaf.manifest_path.clone(),
                            PrebuiltCrate::Loaded(Box::new(report)),
                        );
                }
                Err(err) => {
                    eprintln!("dreamvm dev: failed to load `{}`: {err}", leaf.package_name);
                    if args.once {
                        return ExitCode::FAILURE;
                    }
                }
            },
            Err(diags) => {
                for d in &diags {
                    eprintln!("  {}:{}:{}: {}", d.file, d.line, d.column, d.message);
                }
                if args.once {
                    return ExitCode::FAILURE;
                }
                compile_errors.extend(diags);
            }
        }
    }
    if let Some(ov) = &overlay
        && !compile_errors.is_empty()
    {
        ov.publish_errors("Rust", compile_errors);
    }

    // A dependency's crate otherwise compiles when its NIF first loads, which
    // blocks that load; with `--force-build`, build them now so the load finds
    // an up-to-date build.
    if FORCE_BUILD_PRECOMPILED.load(Ordering::Acquire) {
        let dependencies = match session.forced_dependency_leaves() {
            Ok(dependencies) => dependencies,
            Err(err) => {
                eprintln!("dreamvm dev: {err}");
                if args.once {
                    return ExitCode::FAILURE;
                }
                Vec::new()
            }
        };
        let pending = dependencies.iter().filter(|dependency| {
            let manifest = canonical(&dependency.manifest_path);
            !leaves
                .iter()
                .any(|leaf| canonical(&leaf.manifest_path) == manifest)
        });
        for leaf in pending {
            eprintln!(
                "[dreamvm dev] prebuilding dependency Rust crate `{}`...",
                leaf.package_name
            );
            match build_dev_leaf_cdylib(
                leaf,
                &session.dream_crates_dir,
                &session.work_dir,
                &session.cargo_target_dir,
            ) {
                Ok(cdylib_path) => {
                    session
                        .prebuilt
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(
                            leaf.manifest_path.clone(),
                            PrebuiltCrate::Built(cdylib_path),
                        );
                }
                Err(diags) => {
                    for d in &diags {
                        eprintln!("  {}:{}:{}: {}", d.file, d.line, d.column, d.message);
                    }
                    if args.once {
                        return ExitCode::FAILURE;
                    }
                }
            }
        }
    }

    let dev_config = DevConfigSelection {
        manifest: args.manifest.clone(),
        config: args.config.clone(),
        profile: args.profile.clone(),
        locked: args.locked,
    };
    let _companion_generation =
        match sync_companion_modules_to_dev_ebin(root, &dev_config, &session, &leaves) {
            Ok(generation) => generation,
            Err(err) => {
                eprintln!("dreamvm dev: {err}");
                return ExitCode::FAILURE;
            }
        };
    let companion_ebin = _companion_generation
        .as_ref()
        .and_then(|generation| generation.ebin.clone());

    // Precompile Gleam / Rebar3 projects before booting the persistent in-process `VmIsolate`.
    // Mix compiles its sources when the VM starts.
    let beam_build = match tool {
        BeamBuildTool::Gleam => Some(("gleam", "build")),
        BeamBuildTool::Rebar3 => Some(("rebar3", "compile")),
        BeamBuildTool::Mix { .. } | BeamBuildTool::DreamManifest => None,
    };
    if let Some((tool_name, subcmd)) = beam_build
        && !precompile_succeeds(tool_name, root, subcmd)
    {
        return ExitCode::FAILURE;
    }

    if args.once {
        let companions = if companion_ebin.is_some() {
            " and their companion modules"
        } else {
            ""
        };
        let built_beam = beam_build
            .map(|(tool_name, subcmd)| format!(", ran `{tool_name} {subcmd}`"))
            .unwrap_or_default();
        eprintln!(
            "[dreamvm dev] --once: built {} leaf Rust crate(s){companions}{built_beam} in {}; the VM was not started",
            leaves.len(),
            root.display(),
        );
        return ExitCode::from(EXIT_SUCCESS);
    }

    // The watcher, its build subprocesses and the VM all resolve paths from the project directory.
    let prev_cwd = std::env::current_dir().ok();
    if let Err(err) = std::env::set_current_dir(root) {
        eprintln!(
            "dreamvm dev: cannot enter the project directory {}: {err}",
            root.display()
        );
        return ExitCode::FAILURE;
    }

    // Start background file watcher for Rust leaf crates, BEAM sources, `config/*.exs`, and `deps` manifests.
    let stop_watcher = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_watcher);
    let root_bg = root.to_path_buf();
    let mix_env = effective_mix_env(&args.project_env);
    let session_bg = Arc::clone(&session);
    let overlay_arc = overlay.map(Arc::new);
    let overlay_bg = overlay_arc.clone();
    let dev_config_bg = dev_config.clone();

    let watcher = match std::thread::Builder::new()
        .name("dreamvm-dev-watcher".into())
        .spawn(move || {
            beam_outer_watch_loop(
                &root_bg,
                tool,
                &mix_env,
                &dev_config_bg,
                &session_bg,
                overlay_bg.as_deref(),
                &stop_bg,
            );
        }) {
        Ok(handle) => Some(handle),
        Err(err) => {
            eprintln!(
                "dreamvm dev: cannot start the file watcher ({err}); changes will not reload"
            );
            None
        }
    };

    let non_shell = args
        .runner_args
        .iter()
        .any(|a| a == "-noshell" || a == "-noinput");
    let shortcut_reader = non_shell.then(spawn_nonblocking_shortcut_reader);

    // Project env vars and `--port` are applied directly into the VM's `EnvStore` inside
    // `install_dev_hooks_on_core_vm`, preserving arbitrary `OsString` bytes and `"--"` values.
    let mut flags = Vec::new();
    let default_sys_config = root.join("config/sys.config");
    let user_passed_config = args.runner_args.iter().any(|a| a == "-config");
    let push_sys_config_if_present = |flags: &mut Vec<String>| {
        if !user_passed_config && default_sys_config.is_file() {
            flags.push("-config".to_owned());
            flags.push(default_sys_config.to_string_lossy().into_owned());
        }
    };
    let exit = match tool {
        BeamBuildTool::Mix { is_phoenix } => {
            let mut mix_args = if !args.runner_args.is_empty() {
                args.runner_args.clone()
            } else if is_phoenix {
                vec!["-S".to_owned(), "mix".to_owned(), "phx.server".to_owned()]
            } else {
                vec!["-S".to_owned(), "mix".to_owned()]
            };
            if let Some(ref c_ebin) = companion_ebin {
                flags.extend(crate::project::companion_erl_flags(c_ebin));
            }
            flags.extend(dreamvm_runner::iex_erl_flags_for_bundle(
                std::mem::take(&mut mix_args),
                &bundle,
            ));
            dreamvm_runner::run_as_erl_tool_with_bundle("iex", flags, bundle, false)
        }
        BeamBuildTool::Gleam => {
            flags.extend(collect_pa_flags_for_ebins(root, companion_ebin.as_deref()));
            push_sys_config_if_present(&mut flags);
            if !args.runner_args.is_empty() {
                flags.extend(args.runner_args.clone());
            } else if let Some(pkg) = parse_gleam_package_name(root) {
                flags.push("-eval".to_owned());
                flags.push(ensure_started_eval(&pkg));
            }
            dreamvm_runner::run_as_erl_tool_with_bundle("erl", flags, bundle, false)
        }
        BeamBuildTool::Rebar3 => {
            flags.extend(collect_pa_flags_for_ebins(root, companion_ebin.as_deref()));
            push_sys_config_if_present(&mut flags);
            if !args.runner_args.is_empty() {
                flags.extend(args.runner_args.clone());
            } else {
                for app in discover_rebar3_app_names(root) {
                    flags.push("-eval".to_owned());
                    flags.push(ensure_started_eval(&app));
                }
            }
            dreamvm_runner::run_as_erl_tool_with_bundle("erl", flags, bundle, false)
        }
        BeamBuildTool::DreamManifest => {
            flags.extend(collect_pa_flags_for_ebins(root, companion_ebin.as_deref()));
            push_sys_config_if_present(&mut flags);
            flags.extend(args.runner_args.clone());
            dreamvm_runner::run_as_erl_tool_with_bundle("erl", flags, bundle, false)
        }
    };

    stop_watcher.store(true, Ordering::Release);
    drop(shortcut_reader);
    if let Some(watcher) = watcher
        && watcher.join().is_err()
    {
        eprintln!("dreamvm dev: the file watcher stopped unexpectedly");
    }
    if let Some(prev) = prev_cwd
        && let Err(err) = std::env::set_current_dir(&prev)
    {
        eprintln!("dreamvm dev: cannot return to {}: {err}", prev.display());
    }
    exit
}

/// The `MIX_ENV` the in-process VM boots with: the project context's value, else this
/// process's, else Mix's default `dev`. Live config reload reads the same environment's files.
fn effective_mix_env(project_env: &[(String, std::ffi::OsString)]) -> String {
    project_env
        .iter()
        .rev()
        .find(|(name, _)| name == "MIX_ENV")
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .or_else(|| std::env::var("MIX_ENV").ok())
        .filter(|env| !env.is_empty())
        .unwrap_or_else(|| "dev".to_owned())
}

/// Runs the project's initial `tool subcmd`, reporting a failed build or an unavailable tool.
fn precompile_succeeds(tool: &str, root: &Path, subcmd: &str) -> bool {
    match run_external_producer_tool(tool, root, subcmd, &[]) {
        Ok(true) => true,
        Ok(false) => {
            eprintln!("dreamvm dev: `{tool} {subcmd}` failed; fix the errors above and run again");
            false
        }
        Err(err) => {
            eprintln!("dreamvm dev: {err}");
            false
        }
    }
}

/// An `erl -eval` expression that starts `app` and reports a failed start on
/// stderr instead of discarding it.
fn ensure_started_eval(app: &str) -> String {
    format!(
        "case application:ensure_all_started('{app}') of {{ok, _}} -> ok; \
         {{error, Reason}} -> io:format(standard_error, \
         \"dreamvm dev: cannot start application {app}: ~p~n\", [Reason]) end."
    )
}

#[derive(Debug, Clone, Default)]
struct DevConfigSelection {
    manifest: Option<PathBuf>,
    config: Option<PathBuf>,
    profile: Option<String>,
    locked: bool,
}

/// Regenerates the project's companion stubs and returns the published immutable generation
/// (holding its `.in-use` shared lock), or `None` when the project has none.
fn sync_companion_modules_to_dev_ebin(
    root: &Path,
    selection: &DevConfigSelection,
    session: &GlobalDevSession,
    leaves: &[DiscoveredLeafCrate],
) -> Result<Option<crate::companions::Generation>, String> {
    let project = crate::project::Project::discover_in(
        root,
        selection.manifest.as_deref(),
        selection.config.as_deref(),
        selection.profile.as_deref(),
        selection.locked,
        dreamvm_host_runtime::config::unified::SubcommandKind::Dev,
    )?;
    let packages = session.mix_packages()?;
    let graph_leaves = leaves
        .iter()
        .map(|leaf| GraphLeaf {
            leaf: leaf.clone(),
            fetched: false,
        })
        .collect();
    let mut inputs = match (&project, &packages) {
        (Some(project), _) => project.inputs_for("dev", graph_leaves),
        (None, Some(_)) => crate::project::NativeInputs::new(root, graph_leaves),
        (None, None) => return Ok(None),
    };
    if let Some(packages) = &packages {
        inputs.graphs.push(packages.graph.clone());
    }
    let loaded: Vec<_> = {
        let loaded = session
            .loaded_leaves
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        leaves
            .iter()
            .filter_map(|leaf| loaded.get(&leaf.manifest_path).cloned())
            .collect()
    };
    let exports: Vec<_> = loaded.iter().map(|leaf| leaf.exports.clone()).collect();
    let modules = inputs.companion_modules(&exports, exports.len() == leaves.len())?;
    inputs.publish_companions(&modules, loaded.iter().map(|leaf| &leaf.fixtures))
}

fn collect_pa_flags_for_ebins(root: &Path, companion_ebin: Option<&Path>) -> Vec<String> {
    let mut flags = Vec::new();
    if let Some(companion_ebin) = companion_ebin.filter(|dir| dir.is_dir()) {
        flags.push("-pa".to_owned());
        flags.push(companion_ebin.to_string_lossy().into_owned());
    }
    for dep in discover_new_dep_ebins(root, &BTreeSet::new()) {
        flags.push("-pa".to_owned());
        flags.push(dep.ebin.to_string_lossy().into_owned());
    }
    let root_ebin = root.join("ebin");
    if root_ebin.is_dir() {
        flags.push("-pa".to_owned());
        flags.push(root_ebin.to_string_lossy().into_owned());
    }
    flags
}

fn parse_gleam_package_name(root: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(root.join("gleam.toml")).ok()?;
    let doc: toml::Value = toml::from_str(&raw).ok()?;
    doc.get("name")?.as_str().map(ToOwned::to_owned)
}

/// Applications of the rebar3 project itself, read from its compiled output.
///
/// rebar3 symlinks each project application's `src` into `_build/default/lib/<app>`, while
/// dependencies are real copies, so the symlink separates members from dependencies for any
/// `project_app_dirs` layout.
fn discover_rebar3_app_names(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join("_build/default/lib")) else {
        return Vec::new();
    };
    let mut apps: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let name = entry.file_name().into_string().ok()?;
            let is_member = dir
                .join("src")
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink());
            (is_member && dir.join("ebin").join(format!("{name}.app")).is_file()).then_some(name)
        })
        .collect();
    apps.sort();
    apps
}

fn snapshot_beam_outputs(root: &Path) -> Result<Stamps, String> {
    let mut out = BTreeMap::new();
    for base in [
        root.join("build/dev/erlang"),
        root.join("_build/default/lib"),
        root.join("ebin"),
    ] {
        collect_beam_files(&base, &mut out)?;
    }
    Ok(out)
}

/// Delay before the watcher retries a Rust crate generation that built but failed to load.
const RUST_RELOAD_RETRY: Duration = Duration::from_secs(5);

/// `(length, modification time)` of each watched file, compared between watcher polls.
type Stamps = BTreeMap<PathBuf, (u64, SystemTime)>;

/// Visits every file below `dir`, following directory links but never entering a directory that
/// is already an ancestor of the current one, so a link cycle ends where it closes.
///
/// A directory or file that disappears while it is read counts as absent. Any other read failure
/// is an error naming the path, so a watcher never mistakes an unread subtree for a deleted one.
fn walk_files(
    dir: &Path,
    skip_dir: &dyn Fn(&std::ffi::OsStr) -> bool,
    visit: &mut dyn FnMut(&Path, &std::fs::Metadata) -> std::io::Result<()>,
) -> Result<(), String> {
    walk_files_in(dir, skip_dir, visit, &mut Vec::new())
}

fn walk_files_in(
    dir: &Path,
    skip_dir: &dyn Fn(&std::ffi::OsStr) -> bool,
    visit: &mut dyn FnMut(&Path, &std::fs::Metadata) -> std::io::Result<()>,
    ancestors: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let read_error = |err: std::io::Error| format!("cannot read {}: {err}", dir.display());
    let Some(canonical) = absent_if_not_found(dir.canonicalize()).map_err(read_error)? else {
        return Ok(());
    };
    if ancestors.contains(&canonical) {
        return Ok(());
    }
    let Some(entries) = absent_if_not_found(std::fs::read_dir(dir)).map_err(read_error)? else {
        return Ok(());
    };
    ancestors.push(canonical);
    for entry in entries {
        let entry = entry.map_err(read_error)?;
        let path = entry.path();
        let path_error = |err: std::io::Error| format!("cannot read {}: {err}", path.display());
        // Follows links; a link whose target cannot be examined is an error, not a plain file.
        let Some(meta) = absent_if_not_found(std::fs::metadata(&path)).map_err(path_error)? else {
            continue;
        };
        if meta.is_dir() {
            if !skip_dir(&entry.file_name()) {
                walk_files_in(&path, skip_dir, visit, ancestors)?;
            }
        } else {
            visit(&path, &meta).map_err(path_error)?;
        }
    }
    ancestors.pop();
    Ok(())
}

/// `Ok(None)` for a path that does not exist, which a watcher records as absent.
fn absent_if_not_found<T>(result: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Records the `(length, modification time)` stamp of `path` in `out`.
fn record_stamp(out: &mut Stamps, path: &Path, meta: &std::fs::Metadata) -> std::io::Result<()> {
    out.insert(path.to_path_buf(), (meta.len(), meta.modified()?));
    Ok(())
}

fn collect_beam_files(dir: &Path, out: &mut Stamps) -> Result<(), String> {
    walk_files(dir, &|_| false, &mut |path, meta| {
        if path.extension().is_some_and(|e| e == "beam") {
            record_stamp(out, path, meta)?;
        }
        Ok(())
    })
}

/// Watch scopes that could not be read, each reported once until it reads again.
#[derive(Default)]
struct WatchFailures(BTreeMap<&'static str, String>);

impl WatchFailures {
    /// The stamps of `scope` when it was read completely. When it was not, the failure is
    /// reported the first time it appears and `None` tells the caller to keep its previous
    /// stamps, so the change is picked up once the scope reads again instead of being applied
    /// twice or lost.
    fn observe(&mut self, scope: &'static str, next: Result<Stamps, String>) -> Option<Stamps> {
        match next {
            Ok(stamps) => {
                if self.0.remove(scope).is_some() {
                    eprintln!("[dreamvm dev] watching {scope} again");
                }
                Some(stamps)
            }
            Err(err) => {
                if self.0.get(scope) != Some(&err) {
                    eprintln!("[dreamvm dev] {err}; changes in {scope} wait until it can be read");
                    self.0.insert(scope, err);
                }
                None
            }
        }
    }
}

/// Captures file stamps for a single leaf Rust crate: its crate directory, any custom `[lib] path`
/// directory outside `crate_dir`, and the enclosing workspace `Cargo.toml` / `Cargo.lock`.
fn snapshot_leaf_rust_inputs(root: &Path, leaf: &DiscoveredLeafCrate) -> Result<Stamps, String> {
    let mut stamps = snapshot_tree_mtimes(&leaf.crate_dir, &["rs", "toml"])?;
    if let Some(lib_parent) = leaf.lib_root.parent()
        && !lib_parent.starts_with(&leaf.crate_dir)
    {
        collect_mtimes(lib_parent, &["rs"], &mut stamps)?;
    }
    let mut extra_files = vec![leaf.manifest_path.clone(), leaf.lib_root.clone()];
    extra_files.push(root.join("Cargo.toml"));
    extra_files.push(root.join("Cargo.lock"));
    if let Some(ws_dir) = leaf
        .crate_dir
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("Cargo.toml").is_file())
    {
        extra_files.push(ws_dir.join("Cargo.toml"));
        extra_files.push(ws_dir.join("Cargo.lock"));
    }
    stamps.extend(snapshot_files_mtimes(&extra_files)?);
    Ok(stamps)
}

/// Captures BEAM source stamps across top-level `src/`, `include/`, and rebar3 umbrella
/// `apps/*/src` + `apps/*/include`.
fn snapshot_beam_source_inputs(root: &Path, tool: BeamBuildTool) -> Result<Stamps, String> {
    let mut stamps = snapshot_tree_mtimes(&root.join("src"), &["gleam", "erl", "hrl"])?;
    if tool == BeamBuildTool::Rebar3 {
        collect_mtimes(&root.join("include"), &["hrl"], &mut stamps)?;
        let apps_dir = root.join("apps");
        if let Some(entries) = absent_if_not_found(std::fs::read_dir(&apps_dir))
            .map_err(|e| format!("cannot read {}: {e}", apps_dir.display()))?
        {
            for entry in entries {
                let entry =
                    entry.map_err(|e| format!("cannot read {}: {e}", apps_dir.display()))?;
                let app_path = entry.path();
                if app_path.is_dir() {
                    collect_mtimes(&app_path.join("src"), &["erl", "hrl"], &mut stamps)?;
                    collect_mtimes(&app_path.join("include"), &["hrl"], &mut stamps)?;
                }
            }
        }
    }
    Ok(stamps)
}

fn snapshot_all_leaf_stamps(
    root: &Path,
    leaves: &[DiscoveredLeafCrate],
) -> Result<BTreeMap<PathBuf, Stamps>, String> {
    let mut out = BTreeMap::new();
    for leaf in leaves {
        out.insert(
            leaf.manifest_path.clone(),
            snapshot_leaf_rust_inputs(root, leaf)?,
        );
    }
    Ok(out)
}

/// The verdict a failed Rust build of `package` publishes, naming its first diagnostic.
fn rust_compile_failure_verdict(
    package: &str,
    diagnostics: &[DevCompileDiagnostic],
) -> Option<String> {
    let first = diagnostics.first()?;
    Some(format!(
        "[dreamvm dev] Rust compile error in `{package}` ({}:{}:{}): {} — keeping previous generation active",
        first.file, first.line, first.column, first.message
    ))
}

/// Publishes the latest build outcome for the `v` shortcut.
fn set_last_verdict(session: &GlobalDevSession, verdict: String) {
    *session
        .last_verdict
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = verdict;
}

/// Source stamps of a producer's inputs and what was built from them.
///
/// A change is consumed only when a build of it is accepted. After a failed
/// build the same stamps are tried again once `RUST_RELOAD_RETRY` has passed,
/// and a further edit is tried immediately.
struct SourceBuildTracker {
    /// Stamps of the sources the last accepted build used.
    built: Stamps,
    /// Stamps the last attempt used, accepted or not.
    attempted: Stamps,
    retry_at: Option<Instant>,
}

impl SourceBuildTracker {
    fn new(built: Stamps) -> Self {
        Self {
            attempted: built.clone(),
            built,
            retry_at: None,
        }
    }

    /// Whether `current` sources need a build attempt now.
    fn due(&self, current: &Stamps, now: Instant) -> bool {
        *current != self.built
            && (*current != self.attempted || self.retry_at.is_some_and(|at| now >= at))
    }

    fn record(&mut self, current: Stamps, accepted: bool, now: Instant) {
        if accepted {
            self.built = current.clone();
            self.retry_at = None;
        } else {
            self.retry_at = Some(now + RUST_RELOAD_RETRY);
        }
        self.attempted = current;
    }
}

fn beam_outer_watch_loop(
    root: &Path,
    tool: BeamBuildTool,
    mix_env: &str,
    dev_config: &DevConfigSelection,
    session: &Arc<GlobalDevSession>,
    overlay: Option<&DevOverlayServer>,
    stop: &AtomicBool,
) {
    let mut watch_failures = WatchFailures::default();
    let source_stamps = || snapshot_beam_source_inputs(root, tool);
    let dep_stamps = || snapshot_files_mtimes(&dep_manifest_files(root));
    let mut leaf_stamps: BTreeMap<PathBuf, Stamps> = session
        .resolved_leaves()
        .and_then(|leaves| snapshot_all_leaf_stamps(root, &leaves))
        .unwrap_or_default();
    let mut failed_load_leaves: BTreeSet<PathBuf> = BTreeSet::new();
    let mut leaf_compile_errors: BTreeMap<PathBuf, Vec<DevCompileDiagnostic>> = BTreeMap::new();
    let mut rust_retry_at: Option<Instant> = None;
    let mut beam_src = SourceBuildTracker::new(
        watch_failures
            .observe("src/", source_stamps())
            .unwrap_or_default(),
    );
    let mut beam_out_stamps = watch_failures
        .observe("compiled BEAM output", snapshot_beam_outputs(root))
        .unwrap_or_default();
    // A build succeeded but its output has not been read yet.
    let mut beam_outputs_pending = false;
    let mut config = ConfigWatch::start(&root.join("config"), mix_env, &mut watch_failures);
    let mut dep_manifest_stamp = watch_failures
        .observe("dependency manifests", dep_stamps())
        .unwrap_or_default();
    // The ebins present at start are on the VM's code path from its boot flags.
    let mut mounted_ebins = BTreeMap::new();
    for dep in refresh_dep_ebins(root, &mut mounted_ebins) {
        mounted_ebins.insert(dep.ebin, dep.stamp);
    }
    // Dependencies built while no VM was live are mounted once one is.
    let mut dep_mounts_pending = false;
    // Mounts that failed, with the build each failed on, and when to look for a corrected one.
    let mut failed_mounts: BTreeMap<PathBuf, EbinStamp> = BTreeMap::new();
    let mut dep_mount_retry_at: Option<Instant> = None;

    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(200));
        if stop.load(Ordering::Acquire) {
            break;
        }

        // 1. Watch every resolved leaf crate (`native/*`, `crates/*`, `dreamvm.toml`, custom `[lib] path`)
        //    and rebuild/reload ONLY the leaf crate(s) whose source stamps changed.
        let retry_due = rust_retry_at.is_some_and(|at| Instant::now() >= at);
        let leaves_res = session.resolved_leaves();
        match leaves_res {
            Err(err) => {
                if retry_due || rust_retry_at.is_none() {
                    eprintln!("[dreamvm dev] cannot discover Rust crates: {err} - retrying");
                    rust_retry_at = Some(Instant::now() + RUST_RELOAD_RETRY);
                }
            }
            Ok(leaves) => {
                let mut changed_leaves = Vec::new();
                let mut next_stamps_map = BTreeMap::new();
                let mut any_stamp_err = false;
                for leaf in &leaves {
                    match snapshot_leaf_rust_inputs(root, leaf) {
                        Ok(stamps) => {
                            let is_changed = leaf_stamps.get(&leaf.manifest_path) != Some(&stamps);
                            let is_retry =
                                retry_due && failed_load_leaves.contains(&leaf.manifest_path);
                            if is_changed || is_retry {
                                changed_leaves.push(leaf);
                            }
                            next_stamps_map.insert(leaf.manifest_path.clone(), stamps);
                        }
                        Err(err) => {
                            any_stamp_err = true;
                            let _ = watch_failures.observe("Rust leaf crates", Err(err));
                        }
                    }
                }
                if !any_stamp_err {
                    let _ = watch_failures.observe("Rust leaf crates", Ok(Stamps::new()));
                }
                // Drop tracking for removed leaf manifests.
                let active_manifests: BTreeSet<&PathBuf> =
                    leaves.iter().map(|l| &l.manifest_path).collect();
                leaf_stamps.retain(|k, _| active_manifests.contains(k));
                failed_load_leaves.retain(|k| active_manifests.contains(k));
                leaf_compile_errors.retain(|k, _| active_manifests.contains(k));

                if !changed_leaves.is_empty() {
                    for leaf in &changed_leaves {
                        match session.build_leaf(leaf) {
                            Ok((cdylib_path, fixtures)) => {
                                leaf_compile_errors.remove(&leaf.manifest_path);
                                let loaded = session
                                    .registry
                                    .load_crate_generation(&leaf.crate_ident, &cdylib_path);
                                match loaded {
                                    Ok(report) => {
                                        failed_load_leaves.remove(&leaf.manifest_path);
                                        if let Some(stamps) =
                                            next_stamps_map.get(&leaf.manifest_path)
                                        {
                                            leaf_stamps
                                                .insert(leaf.manifest_path.clone(), stamps.clone());
                                        }
                                        session.record_loaded_leaf(leaf, &report, fixtures);
                                        let companion_generation =
                                            sync_companion_modules_to_dev_ebin(
                                                root, dev_config, session, &leaves,
                                            )
                                            .unwrap_or_else(|err| {
                                                eprintln!("dreamvm dev: {err}");
                                                None
                                            });
                                        if let Some(ref companion_generation) = companion_generation
                                            && let Some(ref companion_ebin) =
                                                companion_generation.ebin
                                            && let Some(live) = session.live_vm_handle()
                                            && let Ok(entries) = std::fs::read_dir(companion_ebin)
                                        {
                                            for entry in entries.flatten() {
                                                let ep = entry.path();
                                                if ep.extension().is_some_and(|e| e == "beam")
                                                    && let Ok(bytes) = std::fs::read(&ep)
                                                {
                                                    let _ =
                                                        live.node.load_beam_bytes_blocking(&bytes);
                                                }
                                            }
                                        }
                                        let failed = notify_live_vm_after_rust_reload(
                                            session,
                                            &leaf.package_name,
                                            &report,
                                        );
                                        let mut banner = format_reload_report_banner(&report);
                                        if let Some(note) = nif_load_failure_note(&failed) {
                                            banner.push_str(", but ");
                                            banner.push_str(&note);
                                        }
                                        eprintln!("{banner}");
                                        set_last_verdict(session, banner);
                                    }
                                    Err(err) => {
                                        failed_load_leaves.insert(leaf.manifest_path.clone());
                                        let message = format!(
                                            "[dreamvm dev] failed to load `{}`: {err} - keeping previous generation active",
                                            leaf.package_name
                                        );
                                        eprintln!("{message}");
                                        set_last_verdict(session, message);
                                    }
                                }
                            }
                            Err(diags) => {
                                failed_load_leaves.remove(&leaf.manifest_path);
                                if let Some(stamps) = next_stamps_map.get(&leaf.manifest_path) {
                                    leaf_stamps.insert(leaf.manifest_path.clone(), stamps.clone());
                                }
                                if let Some(message) =
                                    rust_compile_failure_verdict(&leaf.package_name, &diags)
                                {
                                    eprintln!("{message}");
                                    set_last_verdict(session, message);
                                }
                                leaf_compile_errors.insert(leaf.manifest_path.clone(), diags);
                            }
                        }
                    }

                    let all_rust_errors: Vec<DevCompileDiagnostic> = leaf_compile_errors
                        .values()
                        .flat_map(|d| d.iter().cloned())
                        .collect();
                    *session
                        .last_error_location
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = all_rust_errors
                        .first()
                        .map(|first| (first.file.clone(), first.line));
                    if let Some(ov) = overlay {
                        if all_rust_errors.is_empty() {
                            ov.clear_subsystem("Rust");
                        } else {
                            ov.set_subsystem_errors("Rust", all_rust_errors);
                        }
                    }
                    if failed_load_leaves.is_empty() {
                        rust_retry_at = None;
                    } else {
                        rust_retry_at = Some(Instant::now() + RUST_RELOAD_RETRY);
                    }
                }
            }
        }

        // 1b. Watch `.gleam` / `.erl` sources in Gleam and Rebar3 projects -> recompile & hot-load `.beam` into `VmIsolate`!
        if matches!(tool, BeamBuildTool::Gleam | BeamBuildTool::Rebar3)
            && let Some(next_beam_src) = watch_failures.observe("src/", source_stamps())
            && beam_src.due(&next_beam_src, Instant::now())
        {
            let (tool_name, subcmd) = if tool == BeamBuildTool::Gleam {
                ("gleam", "build")
            } else {
                ("rebar3", "compile")
            };
            let built = run_external_producer_tool(tool_name, root, subcmd, &[]);
            beam_src.record(next_beam_src, matches!(built, Ok(true)), Instant::now());
            match built {
                Ok(true) => {
                    if let Some(ov) = overlay {
                        ov.clear_subsystem("BEAM");
                    }
                    beam_outputs_pending = true;
                }
                Ok(false) => {
                    let msg = format!(
                        "`{tool_name} {subcmd}` failed; the running code stays loaded until a save builds cleanly"
                    );
                    eprintln!("[dreamvm dev] {msg}");
                    if let Some(ov) = overlay {
                        ov.set_subsystem_errors(
                            "BEAM",
                            vec![DevCompileDiagnostic {
                                file: root.display().to_string(),
                                line: 1,
                                column: 1,
                                message: msg.clone(),
                                rendered: msg,
                            }],
                        );
                    }
                }
                Err(err) => {
                    eprintln!("[dreamvm dev] {err}");
                    if let Some(ov) = overlay {
                        ov.set_subsystem_errors(
                            "BEAM",
                            vec![DevCompileDiagnostic {
                                file: root.display().to_string(),
                                line: 1,
                                column: 1,
                                message: err.clone(),
                                rendered: err,
                            }],
                        );
                    }
                }
            }
        }
        // Load what the build produced; an unreadable output directory is retried on the next
        // poll rather than waiting for another save.
        if beam_outputs_pending
            && let Some(next_out) =
                watch_failures.observe("compiled BEAM output", snapshot_beam_outputs(root))
        {
            beam_outputs_pending = false;
            if let Some(live) = session.live_vm_handle() {
                for (beam_path, stamp) in &next_out {
                    if beam_out_stamps.get(beam_path) == Some(stamp) {
                        continue;
                    }
                    let loaded = std::fs::read(beam_path)
                        .map_err(|err| err.to_string())
                        .and_then(|bytes| {
                            live.node
                                .load_beam_bytes_blocking(&bytes)
                                .map_err(|err| err.to_string())
                        });
                    match loaded {
                        Ok(mod_atom) => {
                            eprintln!("[dreamvm dev] hot-reloaded BEAM module `{mod_atom}`");
                        }
                        Err(err) => eprintln!(
                            "[dreamvm dev] cannot hot-load {}: {err}; the previous code stays loaded",
                            beam_path.display()
                        ),
                    }
                }
            }
            beam_out_stamps = next_out;
        }

        // 2. Watch the config files -> 3-rung diff applied on the live node.
        config.poll(&mut watch_failures, session, overlay);

        // 3. Watch `mix.exs` / `gleam.toml` / `rebar.config` -> background `deps` build & live ebin hot-mounting!
        if let Some(next_deps) = watch_failures.observe("dependency manifests", dep_stamps())
            && next_deps != dep_manifest_stamp
        {
            dep_manifest_stamp = next_deps;
            eprintln!(
                "[dreamvm dev] dependency manifest changed; building new dependencies in background..."
            );
            let ok = match tool {
                BeamBuildTool::Mix { .. } => {
                    run_dream_mix_subcommand(root, &["deps.get"])
                        && run_dream_mix_subcommand(root, &["deps.compile"])
                }
                BeamBuildTool::Gleam => {
                    run_external_producer_tool("gleam", root, "build", &[]).unwrap_or(false)
                }
                BeamBuildTool::Rebar3 => {
                    run_external_producer_tool("rebar3", root, "compile", &[]).unwrap_or(false)
                }
                BeamBuildTool::DreamManifest => true,
            };
            dep_mounts_pending |= ok;
        }
        // A mount that failed is offered again once its files change (a corrected `.app`), or
        // whenever a dependency build finishes.
        let retry_due = dep_mount_retry_at.is_some_and(|at| Instant::now() >= at);
        if (dep_mounts_pending || retry_due)
            && let Some(live) = session.live_vm_handle()
        {
            let after_build = std::mem::take(&mut dep_mounts_pending);
            dep_mount_retry_at = None;
            failed_mounts.retain(|ebin, _| ebin.is_dir());
            let batch = dep_batch_to_mount(
                refresh_dep_ebins(root, &mut mounted_ebins),
                &failed_mounts,
                after_build,
            );
            mount_dep_batch(&live, batch, &mut mounted_ebins, &mut failed_mounts);
            if !failed_mounts.is_empty() {
                dep_mount_retry_at = Some(Instant::now() + RUST_RELOAD_RETRY);
            }
        }
    }
}

/// The directories to mount in this pass. After a dependency build, or when any directory is new
/// or changed since it last failed, every offered directory is tried, so an application that
/// failed for want of a dependency starts once that dependency is corrected. With neither, a
/// timed retry has nothing to try.
fn dep_batch_to_mount(
    offered: Vec<DepEbin>,
    failed: &BTreeMap<PathBuf, EbinStamp>,
    after_build: bool,
) -> Vec<DepEbin> {
    let changed = offered
        .iter()
        .any(|dep| failed.get(&dep.ebin) != Some(&dep.stamp));
    if after_build || changed {
        offered
    } else {
        Vec::new()
    }
}

/// Mounts `batch` on the live VM, recording each directory that mounted in `mounted` and each
/// that did not in `failed` with the build it failed on.
fn mount_dep_batch(
    live: &LiveVmDevHandle,
    batch: Vec<DepEbin>,
    mounted: &mut BTreeMap<PathBuf, EbinStamp>,
    failed: &mut BTreeMap<PathBuf, EbinStamp>,
) {
    let mut mountable = Vec::new();
    for dep in batch {
        match &dep.app {
            Err(err) => {
                eprintln!(
                    "[dreamvm dev] cannot mount dependency ({}): {err}; fix it and the mount is tried again",
                    dep.ebin.display()
                );
                failed.insert(dep.ebin, dep.stamp);
            }
            Ok(_) => mountable.push(dep),
        }
    }
    let targets: Vec<(Option<&str>, &Path)> = mountable
        .iter()
        .map(|dep| {
            (
                dep.app.as_ref().ok().and_then(|app| app.as_deref()),
                dep.ebin.as_path(),
            )
        })
        .collect();
    let results = hot_mount_dep_ebins_on_node(
        &live.node,
        live.code_path.as_ref(),
        live.code_view.as_ref(),
        &targets,
    );
    for (dep, result) in mountable.into_iter().zip(results) {
        let label = dep
            .app
            .as_ref()
            .ok()
            .and_then(|app| app.as_deref())
            .unwrap_or("library")
            .to_owned();
        match result {
            Ok(_) => {
                eprintln!(
                    "[dreamvm dev] hot-mounted dependency `{label}` ({})",
                    dep.ebin.display()
                );
                failed.remove(&dep.ebin);
                mounted.insert(dep.ebin, dep.stamp);
            }
            Err(err) => {
                eprintln!(
                    "[dreamvm dev] cannot mount dependency `{label}` ({}): {err}; the next dependency change tries again",
                    dep.ebin.display()
                );
                failed.insert(dep.ebin, dep.stamp);
            }
        }
    }
}

/// Live config reload for the BEAM-outer watcher.
struct ConfigWatch {
    dir: PathBuf,
    /// The Mix environment the VM booted with.
    env: String,
    /// Files the last read selected, including imports outside `config/`.
    files: Vec<PathBuf>,
    stamps: Stamps,
    /// The configuration the running node has, or `None` before the initial baseline is captured
    /// (for Elixir configs, once the live VM attaches).
    applied: Option<ConfigSnapshot>,
    /// When a failed read is retried, and the error it reported.
    retry: Option<(Instant, String)>,
}

impl ConfigWatch {
    fn start(dir: &Path, env: &str, failures: &mut WatchFailures) -> Self {
        let mut watch = Self {
            dir: dir.to_path_buf(),
            env: env.to_owned(),
            files: Vec::new(),
            stamps: Stamps::new(),
            applied: None,
            retry: None,
        };
        let has_elixir_cfg = dir.join("config.exs").exists() || dir.join("runtime.exs").exists();
        if !has_elixir_cfg {
            // Erlang `sys.config` can be seeded immediately before the live VM attaches.
            match read_live_config_on_node(dir, env, None) {
                Ok(live) => {
                    watch.files = live.files;
                    watch.applied = Some(live.values);
                }
                Err(err) => {
                    eprintln!("[dreamvm dev] config reload is paused: {err}");
                    watch.retry = Some((Instant::now() + RUST_RELOAD_RETRY, err));
                }
            }
        }
        watch.stamps = failures
            .observe("config files", watch.snapshot())
            .unwrap_or_default();
        watch
    }

    /// Stamps of `config/` and of every selected file outside it.
    fn snapshot(&self) -> Result<Stamps, String> {
        let mut stamps = snapshot_tree_mtimes(&self.dir, &["exs", "config"])?;
        stamps.extend(snapshot_files_mtimes(&self.files)?);
        Ok(stamps)
    }

    /// Rereads the configuration after a change, or when a failed read is due for a retry, and
    /// applies the difference to the live node.
    fn poll(
        &mut self,
        failures: &mut WatchFailures,
        session: &GlobalDevSession,
        overlay: Option<&DevOverlayServer>,
    ) {
        let live_opt = session.live_vm_handle();
        let has_elixir_cfg =
            self.dir.join("config.exs").exists() || self.dir.join("runtime.exs").exists();

        // Seed the initial Elixir config baseline as soon as the live VM attaches, evaluating
        // `config/config.exs` + `config/runtime.exs` via `Elixir.Config.Reader`.
        if self.applied.is_none() && has_elixir_cfg && self.retry.is_none() {
            let Some(live) = live_opt.as_ref() else {
                return;
            };
            match read_live_config_on_node(&self.dir, &self.env, Some(&live.node)) {
                Ok(initial) => {
                    self.files = initial.files;
                    self.applied = Some(initial.values);
                    if let Some(stamps) = failures.observe("config files", self.snapshot()) {
                        self.stamps = stamps;
                    }
                    if let Some(ov) = overlay {
                        ov.clear_subsystem("Config");
                    }
                }
                Err(err) => {
                    eprintln!("[dreamvm dev] config baseline evaluation failed: {err}");
                    if let Some(ov) = overlay {
                        ov.set_subsystem_errors(
                            "Config",
                            vec![DevCompileDiagnostic {
                                file: self.dir.display().to_string(),
                                line: 1,
                                column: 1,
                                message: err.clone(),
                                rendered: err.clone(),
                            }],
                        );
                    }
                    self.retry = Some((Instant::now() + RUST_RELOAD_RETRY, err));
                }
            }
            return;
        }

        let Some(stamps) = failures.observe("config files", self.snapshot()) else {
            return;
        };
        let retry_due = self
            .retry
            .as_ref()
            .is_some_and(|(at, _)| Instant::now() >= *at);
        if stamps == self.stamps && !retry_due {
            return;
        }
        if has_elixir_cfg && live_opt.is_none() {
            return;
        }
        self.stamps = stamps;
        let next = match read_live_config_on_node(
            &self.dir,
            &self.env,
            live_opt.as_ref().map(|l| &l.node),
        ) {
            Ok(next) => next,
            Err(err) => {
                // A read error (such as a permission) can clear without changing any stamp, so
                // the read is retried until it succeeds; each distinct error is reported once.
                if self.retry.as_ref().map(|(_, e)| e) != Some(&err) {
                    eprintln!("[dreamvm dev] config reload skipped: {err}");
                    if let Some(ov) = overlay {
                        let diag = DevCompileDiagnostic {
                            file: self.dir.display().to_string(),
                            line: 1,
                            column: 1,
                            message: err.clone(),
                            rendered: err.clone(),
                        };
                        ov.set_subsystem_errors("Config", vec![diag]);
                    }
                }
                self.retry = Some((Instant::now() + RUST_RELOAD_RETRY, err));
                return;
            }
        };
        if self.retry.take().is_some()
            && let Some(ov) = overlay
        {
            ov.clear_subsystem("Config");
        }
        self.files = next.files;
        if let Some(updated_stamps) = failures.observe("config files", self.snapshot()) {
            self.stamps = updated_stamps;
        }
        let Some(applied) = self.applied.take() else {
            self.applied = Some(next.values);
            return;
        };
        let Some(live) = live_opt else {
            self.applied = Some(next.values);
            return;
        };
        let meta = match discover_live_config_metadata(&live.node) {
            Ok(meta) => meta,
            Err(err) => {
                eprintln!(
                    "[dreamvm dev] config reload skipped: failed to inspect live application metadata ({err})"
                );
                self.applied = Some(applied);
                return;
            }
        };
        let plan = compute_three_rung_config_plan(&applied, &next.values, &meta);
        let result =
            apply_three_rung_config_plan_on_node_with_status(&live.node, &next.values, &plan);
        for msg in result.actions {
            eprintln!("[dreamvm dev] {msg}");
        }
        self.applied = Some(advance_config_baseline(
            &applied,
            &next.values,
            &plan,
            &result.applied_apps,
        ));
    }
}

/// The configuration `dreamvm dev` applies to the running node when its files change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveConfig {
    /// The evaluated configuration snapshot (`app -> key -> value`).
    pub values: ConfigSnapshot,
    /// Every file read, including imported files outside `config/`.
    pub files: Vec<PathBuf>,
}

fn config_reader_opts_term(env: &str, disable_imports: bool) -> Result<OwnedTerm, String> {
    let env_atom = Atom::from_utf8(env.as_bytes()).map_err(|e| format!("invalid MIX_ENV: {e}"))?;
    let mut opts = vec![
        OwnedTerm::encode(&(
            OwnedTerm::from_atom(Atom::known("env")),
            OwnedTerm::from_atom(env_atom),
        ))
        .map_err(|e| format!("encode env option: {e}"))?,
        OwnedTerm::encode(&(
            OwnedTerm::from_atom(Atom::known("target")),
            OwnedTerm::from_atom(Atom::known("host")),
        ))
        .map_err(|e| format!("encode target option: {e}"))?,
    ];
    if disable_imports {
        opts.push(
            OwnedTerm::encode(&(
                OwnedTerm::from_atom(Atom::known("imports")),
                OwnedTerm::from_atom(Atom::known("disabled")),
            ))
            .map_err(|e| format!("encode imports option: {e}"))?,
        );
    }
    OwnedTerm::encode(&opts).map_err(|e| format!("encode Config.Reader opts: {e}"))
}

fn decode_elixir_config_keyword_list(
    term: &OwnedTerm,
    source_desc: &str,
) -> Result<ConfigSnapshot, String> {
    let apps = term
        .decode::<Vec<(Atom, Vec<(Atom, OwnedTerm)>)>>()
        .map_err(|e| format!("unexpected Elixir.Config.Reader result for {source_desc}: {e}"))?;
    let mut out = ConfigSnapshot::new();
    for (app, kvs) in apps {
        let app_entry = out.entry(app.as_str().to_owned()).or_default();
        for (key, value) in kvs {
            app_entry.insert(key.as_str().to_owned(), ConfigValue::Term(value));
        }
    }
    Ok(out)
}

/// Reads `config_dir` the way Mix and OTP read it at boot:
/// - When `config/config.exs` or `config/runtime.exs` exists, evaluates them natively on the live
///   in-process `node` via `Elixir.Config.Reader.read_imports!/2`, `Elixir.Config.Reader.read!/2`,
///   and `Elixir.Config.Reader.merge/2` with `[env: <env>, target: :host]`, supporting arbitrary
///   Elixir expressions (`if config_env() == ...`, `System.get_env/1`, variables, `import_config`).
/// - Otherwise, when `config/sys.config` exists, parses Erlang terms via
///   [`parse_erlang_config_snapshot`].
///
/// # Errors
///
/// Returns a message naming the file when a config file cannot be read, parsed, or evaluated, or
/// when an Elixir config is requested without an active live [`Node`].
pub fn read_live_config_on_node(
    config_dir: &Path,
    env: &str,
    node: Option<&Node>,
) -> Result<LiveConfig, String> {
    let mut out = LiveConfig::default();
    let main = config_dir.join("config.exs");
    let runtime = config_dir.join("runtime.exs");
    let sys_config = config_dir.join("sys.config");
    let has_main = main.exists();
    let has_runtime = runtime.exists();

    if has_main || has_runtime {
        let Some(node) = node else {
            return Err(format!(
                "{}: live Elixir VM is required to evaluate `Elixir.Config.Reader`",
                config_dir.display()
            ));
        };
        let timeout = Duration::from_secs(10);
        let main_term = if has_main {
            let path_str = main.to_str().ok_or_else(|| {
                format!("{}: non-UTF-8 config path is not supported", main.display())
            })?;
            let path_term = OwnedTerm::from(path_str);
            let opts = config_reader_opts_term(env, false)?;
            let (cfg, imported): (OwnedTerm, Vec<String>) = node
                .eval_blocking(
                    "Elixir.Config.Reader",
                    "read_imports!",
                    &[path_term, opts],
                    timeout,
                )
                .map_err(|err| format!("{}: {err}", main.display()))?;
            for imported_path in imported {
                let p = PathBuf::from(imported_path);
                if !out.files.contains(&p) {
                    out.files.push(p);
                }
            }
            if !out.files.contains(&main) {
                out.files.push(main.clone());
            }
            Some(cfg)
        } else {
            None
        };

        let runtime_term = if has_runtime {
            let path_str = runtime.to_str().ok_or_else(|| {
                format!(
                    "{}: non-UTF-8 config path is not supported",
                    runtime.display()
                )
            })?;
            let path_term = OwnedTerm::from(path_str);
            let opts = config_reader_opts_term(env, true)?;
            let cfg: OwnedTerm = node
                .eval_blocking("Elixir.Config.Reader", "read!", &[path_term, opts], timeout)
                .map_err(|err| format!("{}: {err}", runtime.display()))?;
            if !out.files.contains(&runtime) {
                out.files.push(runtime.clone());
            }
            Some(cfg)
        } else {
            None
        };

        let merged_term = match (main_term, runtime_term) {
            (Some(base), Some(rt)) => node
                .eval_blocking::<OwnedTerm, OwnedTerm>(
                    "Elixir.Config.Reader",
                    "merge",
                    &[base, rt],
                    timeout,
                )
                .map_err(|err| {
                    format!("{}: Config.Reader.merge/2 failed: {err}", runtime.display())
                })?,
            (Some(base), None) => base,
            (None, Some(rt)) => rt,
            (None, None) => unreachable!(),
        };
        out.values =
            decode_elixir_config_keyword_list(&merged_term, &config_dir.display().to_string())?;
        return Ok(out);
    }

    if sys_config.exists() {
        let bytes = std::fs::read(&sys_config)
            .map_err(|e| format!("cannot read {}: {e}", sys_config.display()))?;
        out.values = parse_erlang_config_snapshot(&bytes)
            .map_err(|err| format!("{}: {err}", sys_config.display()))?;
        out.files.push(sys_config);
    }
    Ok(out)
}

// ============================================================================
// Topology B: Rust-Outer Supervisor (`SCM_RIGHTS` Zero-`ECONNREFUSED` Handoff)
// ============================================================================

/// The directory of the selected Cargo manifest, which may live below the
/// project directory.
fn outer_crate_root<'a>(root: &'a Path, args: &'a DevArgs) -> &'a Path {
    args.rust_manifest
        .as_deref()
        .and_then(Path::parent)
        .unwrap_or(root)
}

fn run_rust_outer(
    root: &Path,
    package_name: Option<&str>,
    bin_name: &str,
    args: &DevArgs,
    overlay: Option<DevOverlayServer>,
) -> ExitCode {
    let target_dir = match crate::project::cargo_target_dir(outer_crate_root(root, args)) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("dreamvm dev: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) =
        crate::project::compile_beam_projects(&args.managed_beam, "dev", &args.project_env, None)
    {
        eprintln!("dreamvm dev: {err}");
        return ExitCode::FAILURE;
    }
    eprintln!("[dreamvm dev] building outer Rust binary `{bin_name}`...");
    let crate_root = outer_crate_root(root, args);
    let bin_path = match cargo_build_outer_bin(
        crate_root,
        package_name,
        bin_name,
        &target_dir,
        &args.project_env,
    ) {
        Ok(p) => p,
        Err(diags) => {
            if let Some(ov) = &overlay {
                ov.publish_errors("Rust", diags.clone());
            }
            for d in &diags {
                eprintln!("  {}:{}:{}: {}", d.file, d.line, d.column, d.message);
            }
            return ExitCode::FAILURE;
        }
    };

    if args.once {
        eprintln!(
            "[dreamvm dev] --once: built `{bin_name}` at {}; it was not started",
            bin_path.display()
        );
        return ExitCode::from(EXIT_SUCCESS);
    }

    #[cfg(unix)]
    {
        run_rust_outer_unix_supervisor(
            root,
            package_name,
            bin_name,
            &target_dir,
            bin_path,
            args,
            overlay,
        )
    }
    #[cfg(not(unix))]
    {
        let mut cmd = Command::new(&bin_path);
        cmd.args(&args.runner_args)
            .current_dir(root)
            .env("DREAMVM_DEV", "1");
        crate::project::apply_child_env(&mut cmd, &args.project_env);
        let status = cmd.status();
        match status {
            Ok(s) if s.success() => ExitCode::from(EXIT_SUCCESS),
            _ => ExitCode::FAILURE,
        }
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GenerationTracker {
    active: u64,
    last_attempt: u64,
}

#[cfg(unix)]
impl GenerationTracker {
    const fn new() -> Self {
        Self {
            active: 1,
            last_attempt: 1,
        }
    }

    fn begin_attempt(&mut self) -> u64 {
        self.last_attempt += 1;
        self.last_attempt
    }

    fn commit(&mut self, candidate: u64) {
        self.active = candidate;
    }

    const fn active(&self) -> u64 {
        self.active
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum HandoffOutcome {
    /// No listeners were held after draining active registrations and the replacement stayed alive.
    NoListenersReady,
    /// All held listeners were transferred and explicitly claimed by the replacement.
    Transferred,
    /// Serving generation registered additional fixed-port listener(s) during handoff.
    NewListenersRegistered(Vec<String>),
    /// Replacement exited before confirming listener adoption.
    ReplacementExited(Option<i32>),
    /// Querying replacement child status failed during handoff.
    ChildWaitError(String),
    /// Replacement closed the handoff stream without claiming every transferred listener.
    UnclaimedListeners(Vec<String>),
    /// Replacement did not connect and acknowledge all listeners before the handoff deadline.
    TimedOut,
    /// Sending a listener descriptor or reading claim acknowledgments failed.
    TransferFailed(String),
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum PriorChildRetirement {
    AlreadyExited(Option<i32>),
    ExitedAfterTerm(Option<i32>),
    ForcedKill(Option<i32>),
    KillFailed(String),
    TimedOutAfterKill,
    WaitError(String),
}

#[cfg(unix)]
impl PriorChildRetirement {
    const fn is_reaped(&self) -> bool {
        matches!(
            self,
            Self::AlreadyExited(_) | Self::ExitedAfterTerm(_) | Self::ForcedKill(_)
        )
    }
}

#[cfg(unix)]
struct UnreapedChild {
    generation: u64,
    child: Child,
    needs_kill: bool,
}

#[cfg(unix)]
struct OuterSupervisorState {
    generations: GenerationTracker,
    held_listeners: HashMap<String, TcpListener>,
    active_register_sock_path: PathBuf,
    active_register_listener: std::os::unix::net::UnixListener,
    current_child: Child,
    unreaped_children: Vec<UnreapedChild>,
}

#[cfg(unix)]
fn bind_nonblocking_unix_listener(
    path: &Path,
) -> std::io::Result<std::os::unix::net::UnixListener> {
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

#[cfg(unix)]
fn drain_registered_listeners(
    register_listener: &std::os::unix::net::UnixListener,
    held_listeners: &mut HashMap<String, TcpListener>,
) -> usize {
    let mut added = 0;
    while let Ok((stream, _)) = register_listener.accept() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        if let Ok((label, tcp)) =
            dreamvm_host_runtime::dev_reload::recv_listener_scm_rights(&stream)
        {
            eprintln!("[dreamvm dev] holding listener `{label}` for zero-drop handoff");
            held_listeners.insert(label, tcp);
            added += 1;
        }
    }
    added
}

#[cfg(unix)]
fn evaluate_active_child_status(
    poll: std::io::Result<Option<std::process::ExitStatus>>,
    bin_name: &str,
    active_gen: u64,
) -> Option<ExitCode> {
    match poll {
        Ok(None) => None,
        Ok(Some(status)) => Some(if status.success() {
            ExitCode::from(EXIT_SUCCESS)
        } else {
            ExitCode::FAILURE
        }),
        Err(err) => {
            eprintln!("dreamvm dev: failed to query `{bin_name}` gen {active_gen} status: {err}");
            Some(ExitCode::FAILURE)
        }
    }
}

#[cfg(unix)]
fn publish_outer_supervisor_error(
    overlay: Option<&DevOverlayServer>,
    file: String,
    message: String,
) {
    if let Some(ov) = overlay {
        ov.publish_errors(
            "Rust",
            vec![DevCompileDiagnostic {
                file,
                line: 1,
                column: 1,
                message: message.clone(),
                rendered: message,
            }],
        );
    }
}

#[cfg(unix)]
fn collect_shallow_mtimes(dir: &Path, extensions: &[&str], out: &mut Stamps) -> Result<(), String> {
    let read_error = |err: std::io::Error| format!("cannot read {}: {err}", dir.display());
    let Some(entries) = absent_if_not_found(std::fs::read_dir(dir)).map_err(read_error)? else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry.map_err(read_error)?;
        let path = entry.path();
        if !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| extensions.contains(&ext))
        {
            continue;
        }
        let path_error = |err: std::io::Error| format!("cannot read {}: {err}", path.display());
        if let Some(meta) = absent_if_not_found(std::fs::metadata(&path)).map_err(path_error)?
            && meta.is_file()
        {
            record_stamp(out, &path, &meta).map_err(path_error)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn register_custom_rs_target_watch(
    root: &Path,
    src_dir: &Path,
    rel_path: &str,
    watched_files: &mut Vec<PathBuf>,
    extra_dirs: &mut BTreeSet<PathBuf>,
    watch_root_rs: &mut bool,
) {
    let normalized = rel_path.strip_prefix("./").unwrap_or(rel_path);
    let full = root.join(normalized);
    if let Some(parent) = full.parent() {
        if parent == root {
            *watch_root_rs = true;
        } else if !parent.starts_with(src_dir) {
            extra_dirs.insert(parent.to_path_buf());
        }
    }
    watched_files.push(full);
}

/// Captures mtimes for the Rust-outer automatic watch scope:
/// - `src/**/*.rs` recursively,
/// - `Cargo.toml`, `Cargo.lock`, `build.rs`, and any custom `[package].build` script,
/// - custom `[lib].path` and selected `[[bin]].path` targets, recursively for target directories
///   outside `src/` and shallowly for root-level `*.rs` siblings when a target lives at crate root.
///
/// Custom nested module directories outside `src/` at the crate root (for example, root
/// `helper/mod.rs` loaded from a root `server.rs`) are not watched recursively; press `[R]` in
/// the Rust-outer supervisor to trigger a rebuild.
#[cfg(unix)]
fn snapshot_rust_outer_inputs(root: &Path, bin_name: &str) -> Result<Stamps, String> {
    let mut stamps = snapshot_tree_mtimes(&root.join("src"), &["rs"])?;
    let mut watched_files = vec![
        root.join("Cargo.toml"),
        root.join("Cargo.lock"),
        root.join("build.rs"),
    ];
    let mut extra_dirs = BTreeSet::new();
    let mut watch_root_rs = false;
    let src_dir = root.join("src");

    if let Ok(manifest) = std::fs::read_to_string(root.join("Cargo.toml"))
        && let Ok(doc) = toml::from_str::<toml::Value>(&manifest)
    {
        if let Some(build_path) = doc
            .get("package")
            .and_then(|p| p.get("build"))
            .and_then(toml::Value::as_str)
        {
            watched_files.push(root.join(build_path));
        }
        if let Some(lib_path) = doc
            .get("lib")
            .and_then(|l| l.get("path"))
            .and_then(toml::Value::as_str)
        {
            register_custom_rs_target_watch(
                root,
                &src_dir,
                lib_path,
                &mut watched_files,
                &mut extra_dirs,
                &mut watch_root_rs,
            );
        }
        if let Some(bins) = doc.get("bin").and_then(toml::Value::as_array) {
            for bin in bins {
                let matches_selected = bin
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|n| n == bin_name);
                if matches_selected
                    && let Some(bin_path) = bin.get("path").and_then(toml::Value::as_str)
                {
                    register_custom_rs_target_watch(
                        root,
                        &src_dir,
                        bin_path,
                        &mut watched_files,
                        &mut extra_dirs,
                        &mut watch_root_rs,
                    );
                }
            }
        }
    }

    if watch_root_rs {
        collect_shallow_mtimes(root, &["rs"], &mut stamps)?;
    }
    for dir in extra_dirs {
        collect_mtimes(&dir, &["rs"], &mut stamps)?;
    }
    stamps.extend(snapshot_files_mtimes(&watched_files)?);
    Ok(stamps)
}

#[cfg(unix)]
fn collect_late_registrations(
    register_listener: &std::os::unix::net::UnixListener,
    held_listeners: &mut HashMap<String, TcpListener>,
    snapshot_keys: &BTreeSet<String>,
) -> Vec<String> {
    let mut late = HashMap::new();
    drain_registered_listeners(register_listener, &mut late);
    let mut newly_registered = BTreeSet::new();
    for (label, tcp) in late {
        if !snapshot_keys.contains(&label) {
            newly_registered.insert(label.clone());
        }
        held_listeners.insert(label, tcp);
    }
    newly_registered.into_iter().collect()
}

#[cfg(unix)]
fn handoff_listeners_to_replacement(
    register_listener: &std::os::unix::net::UnixListener,
    handoff_listener: &std::os::unix::net::UnixListener,
    held_listeners: &mut HashMap<String, TcpListener>,
    next_child: &mut Child,
    deadline_budget: Duration,
) -> HandoffOutcome {
    // Drain any pending listener registrations from the serving generation before checking
    // whether the held listener set is empty.
    drain_registered_listeners(register_listener, held_listeners);
    let snapshot_keys: BTreeSet<String> = held_listeners.keys().cloned().collect();

    if held_listeners.is_empty() {
        return match next_child.try_wait() {
            Ok(None) => {
                let late =
                    collect_late_registrations(register_listener, held_listeners, &snapshot_keys);
                if late.is_empty() {
                    HandoffOutcome::NoListenersReady
                } else {
                    HandoffOutcome::NewListenersRegistered(late)
                }
            }
            Ok(Some(status)) => HandoffOutcome::ReplacementExited(status.code()),
            Err(err) => HandoffOutcome::ChildWaitError(err.to_string()),
        };
    }

    let deadline = Instant::now() + deadline_budget;
    let mut stream = loop {
        match next_child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => return HandoffOutcome::ReplacementExited(status.code()),
            Err(err) => return HandoffOutcome::ChildWaitError(err.to_string()),
        }
        match handoff_listener.accept() {
            Ok((stream, _)) => break stream,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return HandoffOutcome::TimedOut;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                return HandoffOutcome::TransferFailed(format!("handoff accept failed: {err}"));
            }
        }
    };

    let remaining = deadline.saturating_duration_since(Instant::now());
    let write_timeout = remaining.max(Duration::from_millis(50));
    if let Err(err) = stream.set_write_timeout(Some(write_timeout)) {
        return HandoffOutcome::TransferFailed(format!(
            "failed to configure handoff write timeout: {err}"
        ));
    }

    for (label, tcp) in held_listeners.iter() {
        if let Err(err) =
            dreamvm_host_runtime::dev_reload::send_listener_scm_rights(&stream, tcp, label)
        {
            return HandoffOutcome::TransferFailed(format!(
                "failed to transfer listener `{label}`: {err}"
            ));
        }
    }

    // Signal end of descriptor stream while keeping the reverse channel open for claim ACKs.
    if let Err(err) = stream.shutdown(std::net::Shutdown::Write) {
        return HandoffOutcome::TransferFailed(format!("failed to finalize handoff stream: {err}"));
    }
    if let Err(err) = stream.set_nonblocking(true) {
        return HandoffOutcome::TransferFailed(format!(
            "failed to set handoff stream nonblocking: {err}"
        ));
    }

    let mut pending_acks: BTreeSet<String> = held_listeners.keys().cloned().collect();
    let mut ready_signaled = false;
    let mut ack_buf = Vec::new();
    let mut chunk = [0u8; 256];
    loop {
        match next_child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => return HandoffOutcome::ReplacementExited(status.code()),
            Err(err) => return HandoffOutcome::ChildWaitError(err.to_string()),
        }
        match stream.read(&mut chunk) {
            Ok(0) => {
                if pending_acks.is_empty() || ready_signaled {
                    break;
                }
                return HandoffOutcome::UnclaimedListeners(pending_acks.into_iter().collect());
            }
            Ok(n) => {
                ack_buf.extend_from_slice(&chunk[..n]);
                while let Some(nl) = ack_buf.iter().position(|&b| b == b'\n') {
                    let line_bytes: Vec<u8> = ack_buf.drain(..=nl).collect();
                    let line = String::from_utf8_lossy(&line_bytes);
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if let Some(label) = trimmed.strip_prefix("ACK ") {
                        pending_acks.remove(label);
                    } else if trimmed == "READY" {
                        ready_signaled = true;
                    }
                }
                if pending_acks.is_empty() || ready_signaled {
                    break;
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::Interrupted =>
            {
                if Instant::now() >= deadline {
                    return HandoffOutcome::TimedOut;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                return HandoffOutcome::TransferFailed(format!(
                    "handoff claim ack read failed: {err}"
                ));
            }
        }
    }

    match next_child.try_wait() {
        Ok(None) => {
            let late =
                collect_late_registrations(register_listener, held_listeners, &snapshot_keys);
            if late.is_empty() {
                if ready_signaled && !pending_acks.is_empty() {
                    // Replacement explicitly signaled `READY` without claiming these listeners:
                    // drop them from `held_listeners` so removed ports do not deadlock future reloads.
                    for removed in &pending_acks {
                        eprintln!(
                            "[dreamvm dev] dropping listener `{removed}` no longer bound by replacement"
                        );
                        held_listeners.remove(removed);
                    }
                }
                HandoffOutcome::Transferred
            } else {
                HandoffOutcome::NewListenersRegistered(late)
            }
        }
        Ok(Some(status)) => HandoffOutcome::ReplacementExited(status.code()),
        Err(err) => HandoffOutcome::ChildWaitError(err.to_string()),
    }
}

#[cfg(unix)]
fn default_handoff_budget() -> Duration {
    const DEFAULT_MS: u64 = 20_000;
    let ms = std::env::var("DREAMVM_DEV_HANDOFF_TIMEOUT_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_MS);
    Duration::from_millis(ms)
}

#[cfg(unix)]
fn retire_prior_child(
    child: &mut Child,
    grace: Duration,
    kill_reap_timeout: Duration,
) -> PriorChildRetirement {
    match child.try_wait() {
        Ok(Some(status)) => return PriorChildRetirement::AlreadyExited(status.code()),
        Ok(None) => {}
        Err(err) => return PriorChildRetirement::WaitError(err.to_string()),
    }

    let old_pid = nix::unistd::Pid::from_raw(child.id() as i32);
    match nix::sys::signal::kill(old_pid, nix::sys::signal::Signal::SIGTERM) {
        Ok(()) => {
            let grace_deadline = Instant::now() + grace;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        return PriorChildRetirement::ExitedAfterTerm(status.code());
                    }
                    Ok(None) => {
                        if Instant::now() >= grace_deadline {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(err) => return PriorChildRetirement::WaitError(err.to_string()),
                }
            }
        }
        Err(nix::errno::Errno::ESRCH) => {
            return match child.try_wait() {
                Ok(Some(status)) => PriorChildRetirement::AlreadyExited(status.code()),
                Ok(None) => PriorChildRetirement::TimedOutAfterKill,
                Err(err) => PriorChildRetirement::WaitError(err.to_string()),
            };
        }
        Err(err) => {
            eprintln!(
                "[dreamvm dev] warning: SIGTERM to prior generation pid {} failed ({err}); escalating to SIGKILL",
                child.id()
            );
        }
    }

    if let Err(err) = child.kill() {
        return match child.try_wait() {
            Ok(Some(status)) => PriorChildRetirement::ExitedAfterTerm(status.code()),
            Ok(None) => {
                eprintln!(
                    "[dreamvm dev] warning: SIGKILL to prior generation pid {} failed: {err}",
                    child.id()
                );
                PriorChildRetirement::KillFailed(err.to_string())
            }
            Err(wait_err) => PriorChildRetirement::WaitError(format!(
                "SIGKILL failed ({err}); try_wait failed ({wait_err})"
            )),
        };
    }

    let kill_deadline = Instant::now() + kill_reap_timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return PriorChildRetirement::ForcedKill(status.code()),
            Ok(None) => {
                if Instant::now() >= kill_deadline {
                    return PriorChildRetirement::TimedOutAfterKill;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => return PriorChildRetirement::WaitError(err.to_string()),
        }
    }
}

#[cfg(unix)]
fn reap_pending_children(unreaped: &mut Vec<UnreapedChild>, bin_name: &str) {
    unreaped.retain_mut(|entry| {
        if entry.needs_kill {
            match entry.child.kill() {
                Ok(()) => entry.needs_kill = false,
                Err(err) => {
                    eprintln!(
                        "[dreamvm dev] warning: retrying SIGKILL for `{bin_name}` gen {} (pid {}) failed: {err}",
                        entry.generation,
                        entry.child.id()
                    );
                }
            }
        }
        match entry.child.try_wait() {
            Ok(Some(_)) => false,
            Ok(None) => true,
            Err(err) => {
                if err.raw_os_error() == Some(nix::errno::Errno::ECHILD as i32) {
                    false
                } else {
                    eprintln!(
                        "[dreamvm dev] warning: reaping `{bin_name}` gen {} (pid {}) failed: {err}",
                        entry.generation,
                        entry.child.id()
                    );
                    true
                }
            }
        }
    });
}

#[cfg(unix)]
fn shutdown_unreaped_children(unreaped: &mut Vec<UnreapedChild>, bin_name: &str, budget: Duration) {
    if unreaped.is_empty() {
        return;
    }
    for entry in unreaped.iter_mut() {
        entry.needs_kill = true;
    }
    let deadline = Instant::now() + budget;
    loop {
        reap_pending_children(unreaped, bin_name);
        if unreaped.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    for entry in unreaped.iter() {
        eprintln!(
            "[dreamvm dev] warning: `{bin_name}` gen {} (pid {}) failed to reap within {} ms on supervisor exit",
            entry.generation,
            entry.child.id(),
            budget.as_millis()
        );
    }
}

#[cfg(unix)]
fn format_switch_status_message(
    bin_name: &str,
    candidate_gen: u64,
    prior_retire: &PriorChildRetirement,
) -> String {
    match prior_retire {
        PriorChildRetirement::ForcedKill(_) => format!(
            "[dreamvm dev] switched traffic to `{bin_name}` gen {candidate_gen} (prior generation required forced termination)"
        ),
        PriorChildRetirement::KillFailed(_)
        | PriorChildRetirement::TimedOutAfterKill
        | PriorChildRetirement::WaitError(_) => format!(
            "[dreamvm dev] switched traffic to `{bin_name}` gen {candidate_gen} (prior generation retained for reaping)"
        ),
        PriorChildRetirement::AlreadyExited(_) | PriorChildRetirement::ExitedAfterTerm(_) => {
            format!("[dreamvm dev] switched traffic to `{bin_name}` gen {candidate_gen}")
        }
    }
}

#[cfg(unix)]
struct SwapContext<'a> {
    bin_name: &'a str,
    rebuilt_bin: &'a Path,
    root: &'a Path,
    args: &'a DevArgs,
    sock_dir: &'a Path,
    overlay: Option<&'a DevOverlayServer>,
    handoff_budget: Duration,
    retire_grace: Duration,
    kill_reap_timeout: Duration,
}

#[cfg(unix)]
fn attempt_outer_generation_swap(
    state: &mut OuterSupervisorState,
    candidate_gen: u64,
    ctx: &SwapContext<'_>,
) -> bool {
    let active_gen = state.generations.active();
    let bin_name = ctx.bin_name;

    // Capture any listener registered by the active generation while the build ran.
    drain_registered_listeners(&state.active_register_listener, &mut state.held_listeners);

    // Give each candidate its own registration socket so newly bound listeners from a rejected
    // generation never enter `state.held_listeners` or poison a later generation's ACK set.
    let candidate_register_sock_path = ctx
        .sock_dir
        .join(format!("register-gen-{candidate_gen}.sock"));
    let candidate_register_listener = match bind_nonblocking_unix_listener(
        &candidate_register_sock_path,
    ) {
        Ok(l) => l,
        Err(e) => {
            let msg = format!(
                "failed to configure register socket for `{bin_name}` gen {candidate_gen}: {e}"
            );
            eprintln!(
                "[dreamvm dev] {msg} — gen {active_gen} continues serving (press [R] or save again to retry)"
            );
            publish_outer_supervisor_error(
                ctx.overlay,
                candidate_register_sock_path.display().to_string(),
                msg,
            );
            return false;
        }
    };

    let gen_handoff_sock_path = ctx
        .sock_dir
        .join(format!("handoff-gen-{candidate_gen}.sock"));
    let handoff_listener = match bind_nonblocking_unix_listener(&gen_handoff_sock_path) {
        Ok(l) => l,
        Err(e) => {
            drop(candidate_register_listener);
            let _ = std::fs::remove_file(&candidate_register_sock_path);
            let msg = format!(
                "failed to configure handoff socket for `{bin_name}` gen {candidate_gen}: {e}"
            );
            eprintln!(
                "[dreamvm dev] {msg} — gen {active_gen} continues serving (press [R] or save again to retry)"
            );
            publish_outer_supervisor_error(
                ctx.overlay,
                gen_handoff_sock_path.display().to_string(),
                msg,
            );
            return false;
        }
    };

    let mut next_child = match spawn_outer_generation(
        ctx.rebuilt_bin,
        ctx.root,
        ctx.args,
        &candidate_register_sock_path,
        Some(&gen_handoff_sock_path),
        candidate_gen,
    ) {
        Ok(c) => c,
        Err(e) => {
            drop(handoff_listener);
            drop(candidate_register_listener);
            let _ = std::fs::remove_file(&gen_handoff_sock_path);
            let _ = std::fs::remove_file(&candidate_register_sock_path);
            let msg = format!(
                "failed to spawn `{bin_name}` gen {candidate_gen} ({}): {e}",
                ctx.rebuilt_bin.display()
            );
            eprintln!(
                "[dreamvm dev] {msg} — gen {active_gen} continues serving (press [R] or save again to retry)"
            );
            publish_outer_supervisor_error(ctx.overlay, ctx.rebuilt_bin.display().to_string(), msg);
            return false;
        }
    };

    // Serve per-generation `SCM_RIGHTS` listener handoff to `next_child` and require explicit
    // listener claim acknowledgments while staying alive before retiring `current_child`.
    let handoff = handoff_listeners_to_replacement(
        &state.active_register_listener,
        &handoff_listener,
        &mut state.held_listeners,
        &mut next_child,
        ctx.handoff_budget,
    );
    drop(handoff_listener);
    let _ = std::fs::remove_file(&gen_handoff_sock_path);

    match &handoff {
        HandoffOutcome::Transferred | HandoffOutcome::NoListenersReady => {}
        failure => {
            let detail = match failure {
                HandoffOutcome::NewListenersRegistered(added) => {
                    format!(
                        "serving generation registered new listener(s) during handoff: {}",
                        added.join(", ")
                    )
                }
                HandoffOutcome::ReplacementExited(code) => {
                    format!("replacement exited early (code: {code:?})")
                }
                HandoffOutcome::ChildWaitError(e) => {
                    format!("failed to check replacement liveness ({e})")
                }
                HandoffOutcome::UnclaimedListeners(missing) => {
                    format!(
                        "replacement closed handoff stream without claiming listener(s): {}",
                        missing.join(", ")
                    )
                }
                HandoffOutcome::TimedOut => {
                    "replacement did not claim held listener(s) before handoff timeout".to_owned()
                }
                HandoffOutcome::TransferFailed(e) => e.clone(),
                HandoffOutcome::Transferred | HandoffOutcome::NoListenersReady => {
                    unreachable!()
                }
            };
            let next_retire = retire_prior_child(
                &mut next_child,
                Duration::from_millis(500),
                ctx.kill_reap_timeout,
            );
            // Discard any listeners registered by the rejected candidate so they cannot poison
            // subsequent generations.
            drop(candidate_register_listener);
            let _ = std::fs::remove_file(&candidate_register_sock_path);
            if !next_retire.is_reaped() {
                eprintln!(
                    "[dreamvm dev] warning: aborted `{bin_name}` gen {candidate_gen} not yet reaped ({next_retire:?}); retaining handle"
                );
                state.unreaped_children.push(UnreapedChild {
                    generation: candidate_gen,
                    child: next_child,
                    needs_kill: matches!(next_retire, PriorChildRetirement::KillFailed(_)),
                });
            }
            let msg = format!("handoff to `{bin_name}` gen {candidate_gen} aborted: {detail}");
            eprintln!(
                "[dreamvm dev] {msg} — gen {active_gen} continues serving uninterrupted (press [R] or save again to retry)"
            );
            publish_outer_supervisor_error(ctx.overlay, ctx.rebuilt_bin.display().to_string(), msg);
            return false;
        }
    }

    // Terminate previous generation with a bounded SIGTERM grace period before promoting Gen N+1.
    let mut previous_child = std::mem::replace(&mut state.current_child, next_child);
    let prior_retire =
        retire_prior_child(&mut previous_child, ctx.retire_grace, ctx.kill_reap_timeout);
    match &prior_retire {
        PriorChildRetirement::AlreadyExited(_) | PriorChildRetirement::ExitedAfterTerm(_) => {}
        PriorChildRetirement::ForcedKill(code) => {
            eprintln!(
                "[dreamvm dev] prior `{bin_name}` gen {active_gen} did not exit within grace period; forced termination (code: {code:?})"
            );
        }
        PriorChildRetirement::KillFailed(e) => {
            eprintln!(
                "[dreamvm dev] warning: prior `{bin_name}` gen {active_gen} SIGKILL failed ({e}); retaining handle for reaping"
            );
        }
        PriorChildRetirement::TimedOutAfterKill => {
            eprintln!(
                "[dreamvm dev] warning: prior `{bin_name}` gen {active_gen} did not finish reaping after SIGKILL; retaining handle"
            );
        }
        PriorChildRetirement::WaitError(e) => {
            eprintln!(
                "[dreamvm dev] warning: waiting for prior `{bin_name}` gen {active_gen} failed ({e}); retaining handle"
            );
        }
    }

    if !prior_retire.is_reaped() {
        state.unreaped_children.push(UnreapedChild {
            generation: active_gen,
            child: previous_child,
            needs_kill: matches!(prior_retire, PriorChildRetirement::KillFailed(_)),
        });
    }

    // Rollover committed: switch active registration socket to the promoted generation and adopt
    // any listeners it already registered.
    let old_register_sock_path = std::mem::replace(
        &mut state.active_register_sock_path,
        candidate_register_sock_path,
    );
    let old_register_listener = std::mem::replace(
        &mut state.active_register_listener,
        candidate_register_listener,
    );
    drop(old_register_listener);
    let _ = std::fs::remove_file(&old_register_sock_path);
    drain_registered_listeners(&state.active_register_listener, &mut state.held_listeners);

    state.generations.commit(candidate_gen);
    eprintln!(
        "{}",
        format_switch_status_message(bin_name, candidate_gen, &prior_retire)
    );
    true
}

#[cfg(unix)]
fn run_rust_outer_unix_supervisor(
    root: &Path,
    package_name: Option<&str>,
    bin_name: &str,
    target_dir: &Path,
    initial_bin: PathBuf,
    args: &DevArgs,
    overlay: Option<DevOverlayServer>,
) -> ExitCode {
    let sock_dir = match tempfile::Builder::new()
        .prefix("dreamvm-dev-handoff-")
        .tempdir()
    {
        Ok(d) => d,
        Err(e) => {
            eprintln!("dreamvm dev: failed to create socket dir: {e}");
            return ExitCode::FAILURE;
        }
    };
    let generations = GenerationTracker::new();
    let register_sock_path = sock_dir
        .path()
        .join(format!("register-gen-{}.sock", generations.active()));
    let register_listener = match bind_nonblocking_unix_listener(&register_sock_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("dreamvm dev: failed to configure register socket: {e}");
            return ExitCode::FAILURE;
        }
    };

    let current_child = match spawn_outer_generation(
        &initial_bin,
        root,
        args,
        &register_sock_path,
        None,
        generations.active(),
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dreamvm dev: failed to spawn `{bin_name}`: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut state = OuterSupervisorState {
        generations,
        held_listeners: HashMap::new(),
        active_register_sock_path: register_sock_path,
        active_register_listener: register_listener,
        current_child,
        unreaped_children: Vec::new(),
    };

    // Retired when this function returns, by any path.
    let _shortcut_reader = spawn_nonblocking_shortcut_reader();

    // Install `SIGINT` / `SIGTERM` traps so Ctrl-C or service stop terminates and reaps the
    // active child process and drops the handoff `TempDir` cleanly.
    let stop_signal = Arc::new(AtomicBool::new(false));
    let _signal_guard = dreamvm_resources::os_signal::claim(|_| {})
        .ok()
        .map(|owner| {
            let int_flag = Arc::clone(&stop_signal);
            let term_flag = Arc::clone(&stop_signal);
            let int_trap = owner
                .trap(dreamvm_resources::os_signal::OsSignal::Int, move |_, _| {
                    int_flag.store(true, Ordering::Release);
                })
                .ok();
            let term_trap = owner
                .trap(dreamvm_resources::os_signal::OsSignal::Term, move |_, _| {
                    term_flag.store(true, Ordering::Release);
                })
                .ok();
            (owner, int_trap, term_trap)
        });

    let crate_root = outer_crate_root(root, args);
    let mut watch_failures = WatchFailures::default();
    let mut src_stamps = watch_failures
        .observe(
            "Rust sources",
            snapshot_rust_outer_inputs(crate_root, bin_name),
        )
        .unwrap_or_default();
    let mut beam_stamps = watch_failures
        .observe(
            "BEAM sources",
            snapshot_managed_beam_inputs(&args.managed_beam),
        )
        .unwrap_or_default();
    loop {
        reap_pending_children(&mut state.unreaped_children, bin_name);
        drain_registered_listeners(&state.active_register_listener, &mut state.held_listeners);

        if stop_signal.load(Ordering::Acquire) {
            let _ = retire_prior_child(
                &mut state.current_child,
                Duration::from_secs(2),
                Duration::from_secs(1),
            );
            shutdown_unreaped_children(
                &mut state.unreaped_children,
                bin_name,
                Duration::from_secs(1),
            );
            drop(sock_dir);
            return ExitCode::from(130);
        }

        if let Some(exit_code) = evaluate_active_child_status(
            state.current_child.try_wait(),
            bin_name,
            state.generations.active(),
        ) {
            shutdown_unreaped_children(
                &mut state.unreaped_children,
                bin_name,
                Duration::from_secs(1),
            );
            return exit_code;
        }

        for _ in 0..4 {
            if stop_signal.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if stop_signal.load(Ordering::Acquire) {
            continue;
        }
        let forced = FORCE_OUTER_REBUILD_REQUESTED.swap(false, Ordering::AcqRel);
        let next_stamps = watch_failures
            .observe(
                "Rust sources",
                snapshot_rust_outer_inputs(crate_root, bin_name),
            )
            .unwrap_or_else(|| src_stamps.clone());
        let next_beam_stamps = watch_failures
            .observe(
                "BEAM sources",
                snapshot_managed_beam_inputs(&args.managed_beam),
            )
            .unwrap_or_else(|| beam_stamps.clone());
        if !forced && next_stamps == src_stamps && next_beam_stamps == beam_stamps {
            continue;
        }
        src_stamps = next_stamps;
        if next_beam_stamps != beam_stamps {
            beam_stamps = next_beam_stamps;
            eprintln!("[dreamvm dev] BEAM sources changed; recompiling...");
            if let Err(err) = crate::project::compile_beam_projects(
                &args.managed_beam,
                "dev",
                &args.project_env,
                None,
            ) {
                eprintln!("[dreamvm dev] {err}; the running generation keeps serving");
                if let Some(ov) = &overlay {
                    ov.set_subsystem_errors(
                        "BEAM",
                        vec![DevCompileDiagnostic {
                            file: root.display().to_string(),
                            line: 1,
                            column: 1,
                            message: err.clone(),
                            rendered: err,
                        }],
                    );
                }
                continue;
            }
            if let Some(ov) = &overlay {
                ov.clear_subsystem("BEAM");
            }
        }

        let candidate_gen = state.generations.begin_attempt();
        let active_gen = state.generations.active();
        eprintln!(
            "[dreamvm dev] outer source changed; building generation {candidate_gen} in background while gen {active_gen} keeps serving..."
        );
        let rebuilt_bin = match cargo_build_outer_bin(
            crate_root,
            package_name,
            bin_name,
            target_dir,
            &args.project_env,
        ) {
            Ok(p) => {
                if let Some(ov) = &overlay {
                    ov.clear_subsystem("Rust");
                }
                p
            }
            Err(diags) => {
                if let Some(ov) = &overlay {
                    ov.set_subsystem_errors("Rust", diags.clone());
                }
                if let Some(first) = diags.first() {
                    eprintln!(
                        "[dreamvm dev] build failed ({}:{}:{}): {} — gen {active_gen} continues serving uninterrupted",
                        first.file, first.line, first.column, first.message
                    );
                }
                continue;
            }
        };

        let _ = attempt_outer_generation_swap(
            &mut state,
            candidate_gen,
            &SwapContext {
                bin_name,
                rebuilt_bin: &rebuilt_bin,
                root,
                args,
                sock_dir: sock_dir.path(),
                overlay: overlay.as_ref(),
                handoff_budget: default_handoff_budget(),
                retire_grace: Duration::from_secs(5),
                kill_reap_timeout: Duration::from_secs(1),
            },
        );
    }
}

/// Source stamps of the BEAM subprojects a Rust-outer project manages.
fn snapshot_managed_beam_inputs(
    projects: &[crate::project::BeamProject],
) -> Result<Stamps, String> {
    let mut stamps = BTreeMap::new();
    for project in projects {
        for dir in ["lib", "src", "config"] {
            stamps.extend(snapshot_tree_mtimes(
                &project.dir.join(dir),
                &["ex", "exs", "heex", "erl", "hrl", "gleam"],
            )?);
        }
    }
    Ok(stamps)
}

fn spawn_outer_generation(
    bin_path: &Path,
    root: &Path,
    args: &DevArgs,
    register_sock: &Path,
    handoff_sock: Option<&Path>,
    generation: u64,
) -> std::io::Result<Child> {
    let mut cmd = Command::new(bin_path);
    cmd.args(&args.runner_args)
        .current_dir(root)
        .stdin(Stdio::null());
    crate::project::apply_child_env(&mut cmd, &args.project_env);
    cmd.env("DREAMVM_DEV", "1")
        .env("DREAMVM_DEV_GENERATION", generation.to_string())
        .env(
            dreamvm_host_runtime::dev_reload::ENV_REGISTER_SOCK,
            register_sock.as_os_str(),
        );
    if let Some(port) = args.port {
        cmd.env("PORT", port.to_string());
    }
    if let Some(hsock) = handoff_sock {
        cmd.env(
            dreamvm_host_runtime::dev_reload::ENV_HANDOFF_SOCK,
            hsock.as_os_str(),
        );
    }
    cmd.spawn()
}

/// Reads Cargo's `--message-format=json` stream: the executable it built for `bin_name`, and the
/// distinct compile errors with their primary position (two errors that differ only in column
/// stay separate).
fn parse_outer_cargo_messages(
    stdout: &str,
    bin_name: &str,
) -> (Option<PathBuf>, Vec<DevCompileDiagnostic>) {
    let mut artifact: Option<PathBuf> = None;
    let mut diags = Vec::new();
    let mut seen = BTreeSet::new();

    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("reason").and_then(serde_json::Value::as_str) {
            Some("compiler-artifact") => {
                let is_bin = val
                    .get("target")
                    .and_then(|t| t.get("name"))
                    .and_then(serde_json::Value::as_str)
                    == Some(bin_name);
                if is_bin
                    && let Some(exe) = val.get("executable").and_then(serde_json::Value::as_str)
                {
                    artifact = Some(PathBuf::from(exe));
                }
            }
            Some("compiler-message") => {
                if let Some(msg_obj) = val.get("message")
                    && msg_obj.get("level").and_then(serde_json::Value::as_str) == Some("error")
                {
                    let msg_text = msg_obj
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("compile error")
                        .to_owned();
                    let rendered = msg_obj
                        .get("rendered")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let primary = msg_obj
                        .get("spans")
                        .and_then(serde_json::Value::as_array)
                        .and_then(|spans| {
                            spans
                                .iter()
                                .find(|s| {
                                    s.get("is_primary").and_then(serde_json::Value::as_bool)
                                        == Some(true)
                                })
                                .or_else(|| spans.first())
                        });
                    let (file, ln, col) = match primary {
                        Some(sp) => (
                            sp.get("file_name")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("<unknown>")
                                .to_owned(),
                            sp.get("line_start")
                                .and_then(serde_json::Value::as_u64)
                                .unwrap_or(1) as usize,
                            sp.get("column_start")
                                .and_then(serde_json::Value::as_u64)
                                .unwrap_or(1) as usize,
                        ),
                        None => ("<unknown>".to_owned(), 1usize, 1usize),
                    };
                    if seen.insert((file.clone(), ln, col, msg_text.clone())) {
                        diags.push(DevCompileDiagnostic {
                            file,
                            line: ln,
                            column: col,
                            message: msg_text,
                            rendered,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    (artifact, diags)
}

/// `cargo build` the outer binary with the project context exported, as
/// `run` and `build` build it.
fn cargo_build_outer_bin(
    root: &Path,
    package_name: Option<&str>,
    bin_name: &str,
    target_dir: &Path,
    envs: &[(String, std::ffi::OsString)],
) -> Result<PathBuf, Vec<DevCompileDiagnostic>> {
    let mut cargo = Command::new("cargo");
    cargo.arg("build");
    crate::project::apply_child_env(&mut cargo, envs);
    if let Some(package) = package_name {
        cargo.args(["--package", package]);
    }
    let output = cargo
        .arg("--bin")
        .arg(bin_name)
        .arg("--message-format=json")
        .current_dir(root)
        .env("CARGO_TARGET_DIR", target_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| {
            vec![DevCompileDiagnostic {
                file: root.join("Cargo.toml").display().to_string(),
                line: 1,
                column: 1,
                message: format!("failed to invoke cargo: {e}"),
                rendered: String::new(),
            }]
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let (artifact, mut diags) = parse_outer_cargo_messages(&stdout, bin_name);

    if output.status.success()
        && let Some(bin) = artifact
    {
        return Ok(bin);
    }
    if diags.is_empty() {
        diags.push(DevCompileDiagnostic {
            file: root.join("Cargo.toml").display().to_string(),
            line: 1,
            column: 1,
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            rendered: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Err(diags)
}

fn snapshot_tree_mtimes(dir: &Path, extensions: &[&str]) -> Result<Stamps, String> {
    let mut map = BTreeMap::new();
    collect_mtimes(dir, extensions, &mut map)?;
    Ok(map)
}

fn collect_mtimes(dir: &Path, extensions: &[&str], out: &mut Stamps) -> Result<(), String> {
    let skip = |name: &std::ffi::OsStr| name == "target" || name == "_build" || name == ".git";
    walk_files(dir, &skip, &mut |path, meta| {
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| extensions.contains(&ext))
        {
            record_stamp(out, path, meta)?;
        }
        Ok(())
    })
}

/// Manifests and lockfiles whose change triggers a dependency rebuild.
fn dep_manifest_files(root: &Path) -> Vec<PathBuf> {
    [
        "mix.exs",
        "mix.lock",
        "gleam.toml",
        "manifest.toml",
        "rebar.config",
        "rebar.lock",
    ]
    .map(|name| root.join(name))
    .to_vec()
}

fn snapshot_files_mtimes(files: &[PathBuf]) -> Result<Stamps, String> {
    let mut map = BTreeMap::new();
    for path in files {
        let path_error = |err: std::io::Error| format!("cannot read {}: {err}", path.display());
        if let Some(meta) = absent_if_not_found(std::fs::metadata(path)).map_err(path_error)? {
            record_stamp(&mut map, path, &meta).map_err(path_error)?;
        }
    }
    Ok(map)
}

/// Toggles warning verbosity (`[w]`) and returns the new setting.
pub fn toggle_warnings_display() -> bool {
    !SHOW_WARNINGS.fetch_xor(true, Ordering::AcqRel)
}

fn run_dream_mix_subcommand(root: &Path, mix_args: &[&str]) -> bool {
    let Ok(self_exe) = std::env::current_exe() else {
        return false;
    };
    Command::new(self_exe)
        .arg("mix")
        .args(mix_args)
        .current_dir(root)
        .env("DREAMVM_DEV", "1")
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_external_producer_tool(
    tool_name: &str,
    root: &Path,
    subcmd: &str,
    extra_args: &[String],
) -> Result<bool, String> {
    let exe = crate::project::find_on_path(tool_name)
        .ok_or_else(|| format!("`{tool_name}` executable not found on PATH"))?;
    let mut args = vec![subcmd];
    args.extend(extra_args.iter().map(String::as_str));
    let mut envs = vec![("DREAMVM_DEV".to_owned(), std::ffi::OsString::from("1"))];
    let ebin = root.join(".dreamvm/companions/ebin");
    if ebin.is_dir() {
        let flags = crate::project::companion_erl_aflags(&ebin);
        let flags = crate::project::join_aflags(&flags, crate::mix_cmd::user_aflags());
        envs.push(("ERL_AFLAGS".to_owned(), flags));
    }
    crate::project::run_with_beam_shims(
        &exe,
        &args,
        root,
        &envs,
        Stdio::null(),
        &format!("`{tool_name} {subcmd}`"),
    )
    .map(|code| code == 0)
}

#[cfg(all(test, unix))]
mod rust_outer_supervisor_tests {
    use super::*;
    use std::net::TcpStream;

    fn test_dev_args() -> DevArgs {
        DevArgs {
            path: None,
            manifest: None,
            config: None,
            profile: None,
            locked: false,
            port: None,
            no_overlay: true,
            overlay_port: 0,
            force_build: false,
            once: false,
            runner_args: Vec::new(),
            project_env: Vec::new(),
            managed_beam: Vec::new(),
            project_leaves: None,
            rust_manifest: None,
        }
    }

    /// `run` returns process-wide dev state to how it found it, so a caller that runs it
    /// in-process (a test, an embedding tool) does not stay in dev mode.
    #[test]
    fn run_restores_dev_mode_flags_and_releases_its_session() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("dreamvm.toml"),
            "[project]\nname = \"scoped\"\nruntime = \"otp\"\n",
        )
        .unwrap();
        let mut args = test_dev_args();
        args.path = Some(tmp.path().to_path_buf());
        args.once = true;
        args.force_build = true;
        assert!(!is_dev_mode_active());
        let bundle = RuntimeBundle::minimal(dreamvm_core_code::ApplicationBundle::default());
        assert_eq!(run(args, bundle), ExitCode::from(EXIT_SUCCESS));
        assert!(!is_dev_mode_active(), "dev mode must end with the call");
        assert!(!FORCE_BUILD_PRECOMPILED.load(Ordering::Acquire));
        assert!(
            GLOBAL_DEV_SESSION
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_none(),
            "the session this call created is released"
        );
    }

    #[test]
    fn bind_nonblocking_unix_listener_enables_nonblocking_and_reports_bind_errors() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sock_path = tmp.path().join("reg.sock");
        let listener =
            bind_nonblocking_unix_listener(&sock_path).expect("bind nonblocking listener");
        let err = listener
            .accept()
            .expect_err("nonblocking accept on idle listener must return WouldBlock");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);

        let missing_dir = tmp.path().join("nonexistent_dir/reg.sock");
        assert!(bind_nonblocking_unix_listener(&missing_dir).is_err());
    }

    #[test]
    fn evaluate_active_child_status_returns_failure_on_wait_error() {
        assert_eq!(evaluate_active_child_status(Ok(None), "demo", 1), None);
        assert_eq!(
            evaluate_active_child_status(
                Err(std::io::Error::other("simulated wait error")),
                "demo",
                2
            ),
            Some(ExitCode::FAILURE)
        );
    }

    #[test]
    fn generation_tracker_preserves_active_generation_across_failed_attempts() {
        let mut tracker = GenerationTracker::new();
        assert_eq!(tracker.active(), 1);
        assert_eq!(tracker.begin_attempt(), 2);
        assert_eq!(tracker.active(), 1);
        assert_eq!(tracker.begin_attempt(), 3);
        assert_eq!(tracker.active(), 1);
        tracker.commit(3);
        assert_eq!(tracker.active(), 3);
    }

    #[test]
    fn snapshot_rust_outer_inputs_tracks_manifest_build_script_custom_bin_and_root_siblings() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("cmd")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nbuild = \"custom_build.rs\"\n\n[[bin]]\nname = \"srv\"\npath = \"cmd/server.rs\"\n\n[[bin]]\nname = \"root_srv\"\npath = \"server.rs\"\n",
        )
        .unwrap();
        std::fs::write(root.join("Cargo.lock"), "# lock v1\n").unwrap();
        std::fs::write(root.join("custom_build.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("cmd/server.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("cmd/helper.rs"), "pub fn f() {}\n").unwrap();
        std::fs::write(root.join("server.rs"), "mod helper; fn main() {}\n").unwrap();
        std::fs::write(root.join("helper.rs"), "pub fn h() {}\n").unwrap();
        std::fs::write(root.join("README.md"), "ignore me\n").unwrap();

        let base = snapshot_rust_outer_inputs(root, "srv").expect("read inputs");
        assert!(base.contains_key(&root.join("Cargo.toml")));
        assert!(base.contains_key(&root.join("Cargo.lock")));
        assert!(base.contains_key(&root.join("custom_build.rs")));
        assert!(base.contains_key(&root.join("cmd/server.rs")));
        assert!(base.contains_key(&root.join("cmd/helper.rs")));
        assert!(!base.contains_key(&root.join("README.md")));

        // Custom root-level bin path (`server.rs`) also watches root-level `*.rs` sibling `helper.rs`.
        let root_bin = snapshot_rust_outer_inputs(root, "root_srv").expect("read inputs");
        assert!(root_bin.contains_key(&root.join("server.rs")));
        assert!(root_bin.contains_key(&root.join("helper.rs")));
        assert!(!root_bin.contains_key(&root.join("README.md")));

        // Modifying custom bin source changes the snapshot.
        std::fs::write(root.join("cmd/server.rs"), "fn main() { let _ = 1; }\n").unwrap();
        let after_bin_edit = snapshot_rust_outer_inputs(root, "srv").expect("read inputs");
        assert_ne!(base, after_bin_edit);

        // Modifying root-level sibling changes the root bin snapshot.
        std::fs::write(root.join("helper.rs"), "pub fn h() -> u32 { 2 }\n").unwrap();
        let after_sibling_edit = snapshot_rust_outer_inputs(root, "root_srv").expect("read inputs");
        assert_ne!(root_bin, after_sibling_edit);

        // Modifying Cargo.toml changes the snapshot.
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.1\"\nbuild = \"custom_build.rs\"\n\n[[bin]]\nname = \"srv\"\npath = \"cmd/server.rs\"\n",
        )
        .unwrap();
        let after_manifest_edit = snapshot_rust_outer_inputs(root, "srv").expect("read inputs");
        assert_ne!(after_bin_edit, after_manifest_edit);
    }

    #[test]
    fn attempt_outer_generation_swap_keeps_active_child_and_reports_overlay_on_spawn_failure() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let reg_sock = tmp.path().join("register.sock");
        let reg_listener = bind_nonblocking_unix_listener(&reg_sock).expect("bind register");
        let server = DevOverlayServer::start(0).expect("start overlay");
        let addr = server.local_addr();

        let current_child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn active child");
        let mut state = OuterSupervisorState {
            generations: GenerationTracker::new(),
            held_listeners: HashMap::new(),
            active_register_sock_path: reg_sock,
            active_register_listener: reg_listener,
            current_child,
            unreaped_children: Vec::new(),
        };

        let missing_bin = tmp.path().join("definitely-missing-outer-bin");
        let candidate = state.generations.begin_attempt();
        let swapped = attempt_outer_generation_swap(
            &mut state,
            candidate,
            &SwapContext {
                bin_name: "srv",
                rebuilt_bin: &missing_bin,
                root: tmp.path(),
                args: &test_dev_args(),
                sock_dir: tmp.path(),
                overlay: Some(&server),
                handoff_budget: Duration::from_millis(200),
                retire_grace: Duration::from_millis(200),
                kill_reap_timeout: Duration::from_secs(1),
            },
        );
        assert!(!swapped, "failed replacement spawn must abort swap");
        assert_eq!(state.generations.active(), 1);
        assert!(
            state
                .current_child
                .try_wait()
                .expect("try_wait active child")
                .is_none(),
            "serving child must remain alive when replacement fails to spawn"
        );

        let mut s = TcpStream::connect(addr).expect("connect overlay");
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write!(
            s,
            "GET /status.json HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("\"status\":\"error\""));
        assert!(resp.contains("failed to spawn `srv` gen 2"));

        let _ = retire_prior_child(
            &mut state.current_child,
            Duration::from_millis(200),
            Duration::from_secs(1),
        );
    }

    #[test]
    fn handoff_requires_explicit_claim_ack_drains_registrations_and_keeps_serving_child_on_drop() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let reg_sock = tmp.path().join("register.sock");
        let reg_listener = bind_nonblocking_unix_listener(&reg_sock).expect("bind register");

        let tcp = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let label = tcp.local_addr().unwrap().to_string();

        // 0. Pending registration on `register.sock` must be drained before taking empty-listener path.
        {
            let reg_stream =
                std::os::unix::net::UnixStream::connect(&reg_sock).expect("connect register");
            dreamvm_host_runtime::dev_reload::send_listener_scm_rights(&reg_stream, &tcp, &label)
                .expect("register listener");
        }
        let mut held = HashMap::new();
        let sock0 = tmp.path().join("handoff-0.sock");
        let listener0 = bind_nonblocking_unix_listener(&sock0).expect("bind handoff-0");
        let mut silent_child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn silent child");
        let outcome0 = handoff_listeners_to_replacement(
            &reg_listener,
            &listener0,
            &mut held,
            &mut silent_child,
            Duration::from_millis(120),
        );
        assert_eq!(outcome0, HandoffOutcome::TimedOut);
        assert!(
            held.contains_key(&label),
            "pending registration must be drained before empty-listener check"
        );
        let _ = retire_prior_child(
            &mut silent_child,
            Duration::from_millis(200),
            Duration::from_secs(1),
        );

        // 1. Replacement child exits immediately -> ReplacementExited before deadline.
        let sock1 = tmp.path().join("handoff-1.sock");
        let listener1 = bind_nonblocking_unix_listener(&sock1).expect("bind handoff-1");
        let mut crashing_child = Command::new("sh")
            .args(["-c", "exit 7"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn crashing child");
        let started = Instant::now();
        let outcome1 = handoff_listeners_to_replacement(
            &reg_listener,
            &listener1,
            &mut held,
            &mut crashing_child,
            Duration::from_secs(2),
        );
        assert_eq!(outcome1, HandoffOutcome::ReplacementExited(Some(7)));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "early exit should abort handoff immediately"
        );

        // 2. Peer receives SCM_RIGHTS descriptors and drops them without sending claim ACK ->
        // must reject retirement and NOT report Transferred!
        let sock2 = tmp.path().join("handoff-2.sock");
        let listener2 = bind_nonblocking_unix_listener(&sock2).expect("bind handoff-2");
        let mut non_claiming_child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn non-claiming child");
        let sock2_client = sock2.clone();
        let drop_peer = std::thread::spawn(move || {
            let stream =
                std::os::unix::net::UnixStream::connect(&sock2_client).expect("connect handoff-2");
            let mut received = Vec::new();
            while let Ok((lbl, _dropped_tcp)) =
                dreamvm_host_runtime::dev_reload::recv_listener_scm_rights(&stream)
            {
                received.push(lbl);
            }
            received
        });
        let outcome2 = handoff_listeners_to_replacement(
            &reg_listener,
            &listener2,
            &mut held,
            &mut non_claiming_child,
            Duration::from_secs(2),
        );
        let dropped_labels = drop_peer.join().expect("join drop peer");
        assert_eq!(dropped_labels, vec![label.clone()]);
        assert_eq!(
            outcome2,
            HandoffOutcome::UnclaimedListeners(vec![label.clone()]),
            "dropping received listeners without claim ACK must reject retirement"
        );
        let _ = retire_prior_child(
            &mut non_claiming_child,
            Duration::from_millis(200),
            Duration::from_secs(1),
        );

        // 3. Supervisor swap with a replacement that never claims keeps the serving child alive.
        let active_child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn active child");
        let mut state = OuterSupervisorState {
            generations: GenerationTracker::new(),
            held_listeners: held,
            active_register_sock_path: reg_sock.clone(),
            active_register_listener: reg_listener,
            current_child: active_child,
            unreaped_children: Vec::new(),
        };
        let non_claiming_script = tmp.path().join("non_claiming.sh");
        std::fs::write(&non_claiming_script, "#!/bin/sh\nexec sleep 30\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&non_claiming_script)
                .unwrap()
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&non_claiming_script, perms).unwrap();
        }
        let cand = state.generations.begin_attempt();
        let swapped = attempt_outer_generation_swap(
            &mut state,
            cand,
            &SwapContext {
                bin_name: "srv",
                rebuilt_bin: &non_claiming_script,
                root: tmp.path(),
                args: &test_dev_args(),
                sock_dir: tmp.path(),
                overlay: None,
                handoff_budget: Duration::from_millis(150),
                retire_grace: Duration::from_millis(200),
                kill_reap_timeout: Duration::from_secs(1),
            },
        );
        assert!(!swapped, "unclaimed listener must reject swap");
        assert_eq!(state.generations.active(), 1);
        assert!(
            state
                .current_child
                .try_wait()
                .expect("try_wait serving child")
                .is_none(),
            "serving child must remain alive when replacement never claims listener"
        );

        // 4. Peer receives SCM_RIGHTS and sends explicit `ACK <label>\n` while replacement stays alive -> Transferred.
        let sock3 = tmp.path().join("handoff-3.sock");
        let listener3 = bind_nonblocking_unix_listener(&sock3).expect("bind handoff-3");
        let mut healthy_child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn healthy child");
        let sock3_client = sock3.clone();
        let claiming_peer = std::thread::spawn(move || {
            let mut stream =
                std::os::unix::net::UnixStream::connect(&sock3_client).expect("connect handoff-3");
            let mut claimed = Vec::new();
            while let Ok((lbl, listener)) =
                dreamvm_host_runtime::dev_reload::recv_listener_scm_rights(&stream)
            {
                claimed.push((lbl, listener));
            }
            for (lbl, _listener) in &claimed {
                writeln!(stream, "ACK {lbl}").expect("write claim ack");
            }
            stream.flush().expect("flush claim ack");
            claimed.into_iter().map(|(l, _)| l).collect::<Vec<_>>()
        });
        let outcome3 = handoff_listeners_to_replacement(
            &state.active_register_listener,
            &listener3,
            &mut state.held_listeners,
            &mut healthy_child,
            Duration::from_secs(2),
        );
        let received = claiming_peer.join().expect("join claiming peer");
        assert_eq!(outcome3, HandoffOutcome::Transferred);
        assert_eq!(received, vec![label]);
        let _ = retire_prior_child(
            &mut healthy_child,
            Duration::from_millis(200),
            Duration::from_secs(1),
        );
        let _ = retire_prior_child(
            &mut state.current_child,
            Duration::from_millis(200),
            Duration::from_secs(1),
        );
    }

    #[test]
    fn retire_prior_child_bounds_term_grace_reaps_pending_handles_and_formats_switch_truthfully() {
        // 1. Child that exits on SIGTERM.
        let mut polite = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn polite child");
        let res_polite =
            retire_prior_child(&mut polite, Duration::from_secs(2), Duration::from_secs(1));
        assert!(
            matches!(res_polite, PriorChildRetirement::ExitedAfterTerm(_)),
            "expected ExitedAfterTerm, got {res_polite:?}"
        );
        assert!(res_polite.is_reaped());

        // 2. Child that ignores SIGTERM -> escalated to SIGKILL within grace bound, using `exec sleep`
        // so no orphan sleep child lingers after SIGKILL.
        let mut stubborn = Command::new("sh")
            .args(["-c", "trap '' TERM; exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn stubborn child");
        std::thread::sleep(Duration::from_millis(80));
        let started = Instant::now();
        let res_stubborn = retire_prior_child(
            &mut stubborn,
            Duration::from_millis(150),
            Duration::from_secs(1),
        );
        assert!(
            matches!(res_stubborn, PriorChildRetirement::ForcedKill(_)),
            "expected ForcedKill, got {res_stubborn:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "bounded retirement must not hang indefinitely"
        );

        // Neither SIGTERM exit nor forced termination claims `(0 dropped connections)`.
        let forced_msg = format_switch_status_message("srv", 2, &res_stubborn);
        assert!(
            !forced_msg.contains("0 dropped connections")
                && forced_msg.contains("forced termination"),
            "forced termination must report forced termination without zero-drop claim: {forced_msg}"
        );
        let term_msg = format_switch_status_message("srv", 2, &res_polite);
        assert!(
            !term_msg.contains("0 dropped connections")
                && term_msg.contains("switched traffic to `srv` gen 2"),
            "SIGTERM exit switch must not claim zero dropped connections: {term_msg}"
        );

        // 3. Unresolved child handles remain tracked in reap list until `try_wait` reaps them,
        // and bounded shutdown cleanup terminates and reaps any still-running pending children.
        let lingering = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn lingering child");
        let mut unreaped = vec![UnreapedChild {
            generation: 1,
            child: lingering,
            needs_kill: false,
        }];
        reap_pending_children(&mut unreaped, "srv");
        assert_eq!(
            unreaped.len(),
            1,
            "running child handle must remain retained until reaped"
        );
        shutdown_unreaped_children(&mut unreaped, "srv", Duration::from_secs(2));
        assert!(
            unreaped.is_empty(),
            "bounded shutdown cleanup must terminate and reap retained children"
        );

        // 4. Child that already exited -> AlreadyExited(Some(0)).
        let mut done = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn done child");
        std::thread::sleep(Duration::from_millis(50));
        let res_done = retire_prior_child(
            &mut done,
            Duration::from_millis(200),
            Duration::from_secs(1),
        );
        assert_eq!(res_done, PriorChildRetirement::AlreadyExited(Some(0)));
    }

    #[test]
    #[ignore = "child helper invoked by rejected_candidate_registration_does_not_poison_later_sdk_swap"]
    fn sdk_handoff_child_helper() {
        let cfg = std::fs::read_to_string("handoff_test.cfg").expect("read handoff_test.cfg");
        let mut ports = HashMap::new();
        for line in cfg.lines() {
            if let Some((k, v)) = line.split_once('=') {
                ports.insert(k.trim().to_owned(), v.trim().to_owned());
            }
        }
        let generation = std::env::var("DREAMVM_DEV_GENERATION").unwrap_or_default();
        match generation.as_str() {
            "1" => {
                let _p1 = dreamvm_host_runtime::dev_reload::take_or_bind_listener(&ports["p1"])
                    .expect("gen1 bind p1");
                let _ephemeral =
                    dreamvm_host_runtime::dev_reload::take_or_bind_listener("127.0.0.1:0")
                        .expect("gen1 bind ephemeral");
                std::fs::write("gen1.ready", "ok").expect("write gen1.ready");
                std::thread::sleep(Duration::from_secs(30));
            }
            "2" => {
                // Rejected gen 2 binds a brand-new fixed listener without claiming p1, then exits.
                let _p2 = dreamvm_host_runtime::dev_reload::take_or_bind_listener(&ports["p2"])
                    .expect("gen2 bind p2");
                std::fs::write("gen2.registered", "ok").expect("write gen2.registered");
            }
            "3" => {
                // Corrected gen 3 binds a new fixed listener p3, binds an ephemeral :0 listener,
                // and claims p1 through the real SDK `take_or_bind_listener` (sending claim ACK).
                let _p3 = dreamvm_host_runtime::dev_reload::take_or_bind_listener(&ports["p3"])
                    .expect("gen3 bind p3");
                let _ephemeral =
                    dreamvm_host_runtime::dev_reload::take_or_bind_listener("127.0.0.1:0")
                        .expect("gen3 bind ephemeral");
                let p1 = dreamvm_host_runtime::dev_reload::take_or_bind_listener(&ports["p1"])
                    .expect("gen3 claim p1");
                p1.set_nonblocking(false).expect("blocking p1");
                let (mut conn, _) = p1.accept().expect("gen3 accept queued client");
                let mut buf = [0u8; 10];
                conn.read_exact(&mut buf).expect("gen3 read client payload");
                std::fs::write("gen3.payload", buf).expect("write gen3.payload");
                std::thread::sleep(Duration::from_secs(30));
            }
            other => panic!("unexpected DREAMVM_DEV_GENERATION={other:?}"),
        }
    }

    #[test]
    fn rejected_candidate_registration_does_not_poison_later_sdk_swap() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();

        // Reserve three free localhost ports for p1 (gen 1), p2 (rejected gen 2), p3 (gen 3).
        let reserve_addr = || {
            let l = TcpListener::bind("127.0.0.1:0").expect("reserve port");
            l.local_addr().expect("local_addr").to_string()
        };
        let p1_addr = reserve_addr();
        let p2_addr = reserve_addr();
        let p3_addr = reserve_addr();
        std::fs::write(
            root.join("handoff_test.cfg"),
            format!("p1={p1_addr}\np2={p2_addr}\np3={p3_addr}\n"),
        )
        .expect("write handoff_test.cfg");

        let self_bin = std::env::current_exe().expect("current_exe");
        let mut args = test_dev_args();
        args.runner_args = vec![
            "--exact".to_owned(),
            "dev_cmd::rust_outer_supervisor_tests::sdk_handoff_child_helper".to_owned(),
            "--ignored".to_owned(),
            "--nocapture".to_owned(),
        ];

        let generations = GenerationTracker::new();
        let gen1_reg_sock = root.join("register-gen-1.sock");
        let gen1_reg_listener =
            bind_nonblocking_unix_listener(&gen1_reg_sock).expect("bind gen1 register");
        let gen1_child = spawn_outer_generation(
            &self_bin,
            root,
            &args,
            &gen1_reg_sock,
            None,
            generations.active(),
        )
        .expect("spawn gen1");

        struct CleanupGuard(OuterSupervisorState);
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                let _ = retire_prior_child(
                    &mut self.0.current_child,
                    Duration::from_millis(200),
                    Duration::from_secs(1),
                );
                shutdown_unreaped_children(
                    &mut self.0.unreaped_children,
                    "srv",
                    Duration::from_secs(1),
                );
            }
        }

        let mut guard = CleanupGuard(OuterSupervisorState {
            generations,
            held_listeners: HashMap::new(),
            active_register_sock_path: gen1_reg_sock,
            active_register_listener: gen1_reg_listener,
            current_child: gen1_child,
            unreaped_children: Vec::new(),
        });
        let state = &mut guard.0;

        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("gen1.ready").exists() && Instant::now() < ready_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(root.join("gen1.ready").exists(), "gen1 did not reach ready");

        drain_registered_listeners(&state.active_register_listener, &mut state.held_listeners);
        assert_eq!(
            state.held_listeners.len(),
            1,
            "gen1 must register only fixed port p1 and skip ephemeral :0"
        );
        assert!(state.held_listeners.contains_key(&p1_addr));

        // Attempt gen 2: registers p2 on its candidate socket, fails to claim p1 -> rejected.
        let gen2 = state.generations.begin_attempt();
        let swapped_gen2 = attempt_outer_generation_swap(
            state,
            gen2,
            &SwapContext {
                bin_name: "srv",
                rebuilt_bin: &self_bin,
                root,
                args: &args,
                sock_dir: root,
                overlay: None,
                handoff_budget: Duration::from_secs(3),
                retire_grace: Duration::from_millis(200),
                kill_reap_timeout: Duration::from_secs(1),
            },
        );
        assert!(
            !swapped_gen2,
            "gen2 that fails to claim p1 must be rejected"
        );
        assert!(
            root.join("gen2.registered").exists(),
            "gen2 should have registered p2 before failing claim"
        );
        assert_eq!(state.generations.active(), 1);
        assert!(
            state
                .current_child
                .try_wait()
                .expect("try_wait gen1")
                .is_none(),
            "gen1 must keep serving after rejected gen2"
        );
        drain_registered_listeners(&state.active_register_listener, &mut state.held_listeners);
        assert_eq!(
            state.held_listeners.keys().cloned().collect::<Vec<_>>(),
            vec![p1_addr.clone()],
            "rejected gen2 listener p2 must NOT poison held_listeners"
        );

        // Queue a client on p1 before gen 3 starts so gen 3 proves real zero-drop SDK adoption.
        let mut client = TcpStream::connect(&p1_addr).expect("connect queued client to p1");
        client.write_all(b"zero-drop!").expect("write payload");

        // Attempt gen 3: corrected SDK-backed process claims p1 and registers p3 -> succeeds!
        let gen3 = state.generations.begin_attempt();
        let swapped_gen3 = attempt_outer_generation_swap(
            state,
            gen3,
            &SwapContext {
                bin_name: "srv",
                rebuilt_bin: &self_bin,
                root,
                args: &args,
                sock_dir: root,
                overlay: None,
                handoff_budget: Duration::from_secs(5),
                retire_grace: Duration::from_secs(1),
                kill_reap_timeout: Duration::from_secs(1),
            },
        );
        assert!(
            swapped_gen3,
            "corrected SDK-backed gen3 must succeed cleanly after rejected gen2"
        );
        assert_eq!(state.generations.active(), 3);
        assert!(
            state.held_listeners.contains_key(&p1_addr)
                && state.held_listeners.contains_key(&p3_addr)
                && !state.held_listeners.contains_key(&p2_addr)
                && state.held_listeners.len() == 2,
            "committed gen3 must hold p1 + adopted p3 only, got {:?}",
            state.held_listeners.keys().collect::<Vec<_>>()
        );

        let payload_deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("gen3.payload").exists() && Instant::now() < payload_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            std::fs::read(root.join("gen3.payload")).expect("read gen3.payload"),
            b"zero-drop!"
        );
    }

    #[test]
    #[ignore = "child helper invoked by attempt_outer_generation_swap_aborts_when_serving_child_registers_new_listener_during_handoff"]
    fn sdk_late_registration_candidate_helper() {
        let handoff_sock = std::env::var(dreamvm_host_runtime::dev_reload::ENV_HANDOFF_SOCK)
            .expect("handoff sock env");
        let mut stream =
            std::os::unix::net::UnixStream::connect(&handoff_sock).expect("connect handoff sock");
        let mut claimed = Vec::new();
        while let Ok((lbl, listener)) =
            dreamvm_host_runtime::dev_reload::recv_listener_scm_rights(&stream)
        {
            claimed.push((lbl, listener));
        }
        // Signal that the supervisor has already snapshotted and transferred the initial set.
        std::fs::write("candidate.received", "ok").expect("write candidate.received");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !Path::new("late_reg.sent").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            Path::new("late_reg.sent").exists(),
            "late registration did not arrive before deadline"
        );
        for (lbl, _listener) in &claimed {
            writeln!(stream, "ACK {lbl}").expect("write claim ack");
        }
        stream.flush().expect("flush claim ack");
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn attempt_outer_generation_swap_aborts_when_serving_child_registers_new_listener_during_handoff()
     {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();

        let p1 = TcpListener::bind("127.0.0.1:0").expect("bind p1");
        let p1_label = p1.local_addr().expect("p1 addr").to_string();
        let p_late = TcpListener::bind("127.0.0.1:0").expect("bind p_late");
        let p_late_label = p_late.local_addr().expect("p_late addr").to_string();

        let reg_sock = root.join("register-gen-1.sock");
        let reg_listener = bind_nonblocking_unix_listener(&reg_sock).expect("bind register");
        let active_child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn active child");

        struct Guard(OuterSupervisorState);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = retire_prior_child(
                    &mut self.0.current_child,
                    Duration::from_millis(200),
                    Duration::from_secs(1),
                );
                shutdown_unreaped_children(
                    &mut self.0.unreaped_children,
                    "srv",
                    Duration::from_secs(1),
                );
            }
        }

        let mut held = HashMap::new();
        held.insert(p1_label.clone(), p1);
        let mut guard = Guard(OuterSupervisorState {
            generations: GenerationTracker::new(),
            held_listeners: held,
            active_register_sock_path: reg_sock.clone(),
            active_register_listener: reg_listener,
            current_child: active_child,
            unreaped_children: Vec::new(),
        });
        let state = &mut guard.0;

        let reg_sock_thread = reg_sock.clone();
        let root_thread = root.to_path_buf();
        let p_late_label_thread = p_late_label.clone();
        let late_sender = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !root_thread.join("candidate.received").exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                root_thread.join("candidate.received").exists(),
                "candidate did not receive initial listeners in time"
            );
            let stream = std::os::unix::net::UnixStream::connect(&reg_sock_thread)
                .expect("connect active register sock");
            dreamvm_host_runtime::dev_reload::send_listener_scm_rights(
                &stream,
                &p_late,
                &p_late_label_thread,
            )
            .expect("send late registration");
            drop(stream);
            std::fs::write(root_thread.join("late_reg.sent"), "ok").expect("write late_reg.sent");
        });

        let self_bin = std::env::current_exe().expect("current_exe");
        let mut args = test_dev_args();
        args.runner_args = vec![
            "--exact".to_owned(),
            "dev_cmd::rust_outer_supervisor_tests::sdk_late_registration_candidate_helper"
                .to_owned(),
            "--ignored".to_owned(),
            "--nocapture".to_owned(),
        ];

        let candidate = state.generations.begin_attempt();
        let swapped = attempt_outer_generation_swap(
            state,
            candidate,
            &SwapContext {
                bin_name: "srv",
                rebuilt_bin: &self_bin,
                root,
                args: &args,
                sock_dir: root,
                overlay: None,
                handoff_budget: Duration::from_secs(5),
                retire_grace: Duration::from_millis(200),
                kill_reap_timeout: Duration::from_secs(1),
            },
        );
        late_sender.join().expect("join late sender");

        assert!(
            !swapped,
            "swap must abort when serving child registers a new listener during handoff"
        );
        assert_eq!(state.generations.active(), 1);
        assert!(
            state
                .current_child
                .try_wait()
                .expect("try_wait serving child")
                .is_none(),
            "serving child must remain alive after late-registration abort"
        );
        assert!(
            state.held_listeners.contains_key(&p1_label)
                && state.held_listeners.contains_key(&p_late_label),
            "held_listeners must retain both initial and late-registered listeners, got {:?}",
            state.held_listeners.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    #[ignore = "child helper invoked by dev_handoff_listener_removal_across_generations_does_not_deadlock"]
    fn sdk_listener_removal_child_helper() {
        let cfg = std::fs::read_to_string("handoff_remove.cfg").expect("read handoff_remove.cfg");
        let mut ports = HashMap::new();
        for line in cfg.lines() {
            if let Some((k, v)) = line.split_once('=') {
                ports.insert(k.trim().to_owned(), v.trim().to_owned());
            }
        }
        let generation = std::env::var("DREAMVM_DEV_GENERATION").unwrap_or_default();
        match generation.as_str() {
            "1" => {
                let _p1 = dreamvm_host_runtime::dev_reload::take_or_bind_listener(&ports["p1"])
                    .expect("gen1 bind p1");
                let _p2 = dreamvm_host_runtime::dev_reload::take_or_bind_listener(&ports["p2"])
                    .expect("gen1 bind p2");
                std::fs::write("gen1.ready", "ok").expect("write gen1.ready");
                std::thread::sleep(Duration::from_secs(30));
            }
            "2" => {
                // Generation 2 intentionally stops binding p2, claims only p1, and calls mark_ready().
                let _p1 = dreamvm_host_runtime::dev_reload::take_or_bind_listener(&ports["p1"])
                    .expect("gen2 claim p1");
                dreamvm_host_runtime::dev_reload::mark_ready();
                std::fs::write("gen2.ready", "ok").expect("write gen2.ready");
                std::thread::sleep(Duration::from_secs(30));
            }
            other => panic!("unexpected DREAMVM_DEV_GENERATION={other:?}"),
        }
    }

    #[test]
    fn dev_handoff_listener_removal_across_generations_does_not_deadlock() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let reserve_addr = || {
            let l = TcpListener::bind("127.0.0.1:0").expect("reserve port");
            l.local_addr().expect("local_addr").to_string()
        };
        let p1_addr = reserve_addr();
        let p2_addr = reserve_addr();
        std::fs::write(
            root.join("handoff_remove.cfg"),
            format!("p1={p1_addr}\np2={p2_addr}\n"),
        )
        .expect("write handoff_remove.cfg");

        let self_bin = std::env::current_exe().expect("current_exe");
        let mut args = test_dev_args();
        args.runner_args = vec![
            "--exact".to_owned(),
            "dev_cmd::rust_outer_supervisor_tests::sdk_listener_removal_child_helper".to_owned(),
            "--ignored".to_owned(),
            "--nocapture".to_owned(),
        ];

        let generations = GenerationTracker::new();
        let gen1_reg_sock = root.join("register-gen-1.sock");
        let gen1_reg_listener =
            bind_nonblocking_unix_listener(&gen1_reg_sock).expect("bind gen1 register");
        let gen1_child = spawn_outer_generation(
            &self_bin,
            root,
            &args,
            &gen1_reg_sock,
            None,
            generations.active(),
        )
        .expect("spawn gen1");

        struct Guard(OuterSupervisorState);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = retire_prior_child(
                    &mut self.0.current_child,
                    Duration::from_millis(200),
                    Duration::from_secs(1),
                );
                shutdown_unreaped_children(
                    &mut self.0.unreaped_children,
                    "srv",
                    Duration::from_secs(1),
                );
            }
        }

        let mut guard = Guard(OuterSupervisorState {
            generations,
            held_listeners: HashMap::new(),
            active_register_sock_path: gen1_reg_sock,
            active_register_listener: gen1_reg_listener,
            current_child: gen1_child,
            unreaped_children: Vec::new(),
        });
        let state = &mut guard.0;

        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("gen1.ready").exists() && Instant::now() < ready_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(root.join("gen1.ready").exists(), "gen1 did not reach ready");

        drain_registered_listeners(&state.active_register_listener, &mut state.held_listeners);
        assert_eq!(state.held_listeners.len(), 2);
        assert!(state.held_listeners.contains_key(&p1_addr));
        assert!(state.held_listeners.contains_key(&p2_addr));

        // Gen 2 stops binding p2 and calls `mark_ready()` -> swap must succeed and drop p2.
        let gen2 = state.generations.begin_attempt();
        let swapped = attempt_outer_generation_swap(
            state,
            gen2,
            &SwapContext {
                bin_name: "srv",
                rebuilt_bin: &self_bin,
                root,
                args: &args,
                sock_dir: root,
                overlay: None,
                handoff_budget: Duration::from_secs(5),
                retire_grace: Duration::from_secs(1),
                kill_reap_timeout: Duration::from_secs(1),
            },
        );
        assert!(
            swapped,
            "generation N+1 dropping an old listener and calling mark_ready() must not deadlock"
        );
        assert_eq!(state.generations.active(), 2);
        assert!(state.held_listeners.contains_key(&p1_addr));
        assert!(
            !state.held_listeners.contains_key(&p2_addr),
            "removed listener p2 must be dropped from held_listeners, got {:?}",
            state.held_listeners.keys().collect::<Vec<_>>()
        );
    }
}

#[cfg(test)]
mod config_reload_baseline_tests {
    use super::*;

    fn snapshot(entries: &[(&str, &[(&str, &str)])]) -> ConfigSnapshot {
        let mut out = ConfigSnapshot::new();
        for &(app, kvs) in entries {
            let map = out.entry(app.to_owned()).or_default();
            for &(k, v) in kvs {
                map.insert(k.to_owned(), ConfigValue::elixir(v));
            }
        }
        out
    }

    #[test]
    fn advance_config_baseline_preserves_deferred_compile_env_and_failed_apps() {
        let mut meta = ConfigEnvMetadata::default();
        meta.apps_with_config_change.insert("my_app".to_owned());
        meta.compile_env_keys
            .insert(("my_app".to_owned(), "feature_flag".to_owned()));

        let initial = snapshot(&[
            ("my_app", &[("feature_flag", "false"), ("rate", "10")]),
            ("other_app", &[("pool_size", "2")]),
        ]);

        // Save 1: edit compile_env key + live key on `my_app` together, plus `other_app`.
        let save1 = snapshot(&[
            ("my_app", &[("feature_flag", "true"), ("rate", "25")]),
            ("other_app", &[("pool_size", "8")]),
        ]);
        let plan1 = compute_three_rung_config_plan(&initial, &save1, &meta);
        assert!(
            plan1.contains(&ConfigReloadRung::Rung3CompileEnvRestart {
                parameter: "my_app.feature_flag".to_owned(),
            }),
            "expected Rung3CompileEnvRestart for my_app.feature_flag, got {plan1:?}"
        );
        assert!(
            plan1.contains(&ConfigReloadRung::Rung2TargetedAppBounce {
                app: "other_app".to_owned(),
                keys: vec!["pool_size".to_owned()],
            }),
            "expected Rung2TargetedAppBounce for other_app, got {plan1:?}"
        );

        // `other_app` applied cleanly; `my_app` was deferred to restart so it retains `initial`.
        let applied1: BTreeSet<String> = ["other_app".to_owned()].into_iter().collect();
        let baseline1 = advance_config_baseline(&initial, &save1, &plan1, &applied1);
        assert_eq!(baseline1.get("other_app"), save1.get("other_app"));
        assert_eq!(
            baseline1.get("my_app"),
            initial.get("my_app"),
            "deferred compile_env app must retain its previous baseline"
        );

        // Save 2: user reverts only `feature_flag` back to `false` while keeping `rate: 25`.
        // Because `my_app` retained its previous baseline, `rate: 10 -> 25` still diffs and runs!
        let save2 = snapshot(&[
            ("my_app", &[("feature_flag", "false"), ("rate", "25")]),
            ("other_app", &[("pool_size", "8")]),
        ]);
        let plan2 = compute_three_rung_config_plan(&baseline1, &save2, &meta);
        assert_eq!(
            plan2,
            vec![ConfigReloadRung::Rung1LiveConfigChange {
                app: "my_app".to_owned(),
                changed: vec![("rate".to_owned(), ConfigValue::elixir("25"))],
                added: Vec::new(),
                removed: Vec::new(),
            }],
            "reverting compile_env key must leave live rate change pending for Rung 1"
        );

        let applied2: BTreeSet<String> = ["my_app".to_owned()].into_iter().collect();
        let baseline2 = advance_config_baseline(&baseline1, &save2, &plan2, &applied2);
        assert_eq!(baseline2, save2);

        // Save 3: `my_app` succeeds while `other_app` fails live apply -> only `my_app` advances.
        let save3 = snapshot(&[
            ("my_app", &[("feature_flag", "false"), ("rate", "30")]),
            ("other_app", &[("pool_size", "999")]),
        ]);
        let plan3 = compute_three_rung_config_plan(&baseline2, &save3, &meta);
        let applied3: BTreeSet<String> = ["my_app".to_owned()].into_iter().collect();
        let baseline3 = advance_config_baseline(&baseline2, &save3, &plan3, &applied3);
        assert_eq!(baseline3.get("my_app"), save3.get("my_app"));
        assert_eq!(
            baseline3.get("other_app"),
            baseline2.get("other_app"),
            "failed live apply must retain prior baseline for retry on next save"
        );

        // Save 4: boot-only `kernel` flag + normal `kernel` key together defers `kernel` baseline.
        let save4 = snapshot(&[
            ("my_app", &[("feature_flag", "false"), ("rate", "30")]),
            ("other_app", &[("pool_size", "8")]),
            (
                "kernel",
                &[("start_distribution", "false"), ("logger_level", ":debug")],
            ),
        ]);
        let plan4 = compute_three_rung_config_plan(&baseline3, &save4, &meta);
        assert!(plan4.contains(&ConfigReloadRung::Rung3HeldListenerVmSwap {
            parameter: "kernel.start_distribution".to_owned(),
        }));
        let baseline4 = advance_config_baseline(&baseline3, &save4, &plan4, &BTreeSet::new());
        assert!(
            !baseline4.contains_key("kernel"),
            "deferred boot-only kernel app must not advance into baseline"
        );
    }

    #[test]
    fn parse_app_compile_env_keys_extracts_valid_and_rejects_malformed_specs() {
        let valid = br#"{application, demo_app, [
            {vsn, "0.1.0"},
            {modules, []},
            {compile_env, [{target_app, [flag, nested], true}, {other_app, [mode], dev}]}
        ]}."#;
        let keys = parse_app_compile_env_keys("demo_app", valid).expect("parse valid .app");
        assert_eq!(
            keys,
            vec![
                ("target_app".to_owned(), "flag".to_owned()),
                ("other_app".to_owned(), "mode".to_owned()),
            ]
        );

        let broken_syntax = b"{application, demo_app, [";
        assert!(
            parse_app_compile_env_keys("demo_app", broken_syntax).is_err(),
            "malformed .app syntax must return Err"
        );

        let broken_compile_env = b"{application, demo_app, [{compile_env, not_a_list}]}.";
        assert!(
            parse_app_compile_env_keys("demo_app", broken_compile_env).is_err(),
            "malformed compile_env shape must return Err"
        );
    }
}

#[cfg(test)]
mod watcher_and_project_tests {
    use super::*;

    /// A writer that never accepts a byte, as a client that stopped reading does.
    struct StalledWriter;

    impl Write for StalledWriter {
        fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
            std::thread::sleep(Duration::from_millis(2));
            Err(std::io::ErrorKind::TimedOut.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A writer that takes one byte per call.
    struct TrickleWriter(Vec<u8>);

    impl Write for TrickleWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.push(bytes[0]);
            Ok(1)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn outer_cargo_errors_at_distinct_columns_stay_separate() {
        let message = |column: u64, text: &str| {
            serde_json::json!({
                "reason": "compiler-message",
                "message": {
                    "level": "error",
                    "message": text,
                    "rendered": format!("error at column {column}"),
                    "spans": [{
                        "is_primary": true,
                        "file_name": "src/main.rs",
                        "line_start": 7,
                        "column_start": column,
                    }],
                },
            })
            .to_string()
        };
        let stdout = [
            message(5, "mismatched types"),
            message(20, "mismatched types"),
            // The same error repeated at the same position is still one diagnostic.
            message(20, "mismatched types"),
        ]
        .join("\n");

        let (artifact, diagnostics) = parse_outer_cargo_messages(&stdout, "srv");
        assert_eq!(artifact, None);
        assert_eq!(
            diagnostics.iter().map(|d| d.column).collect::<Vec<_>>(),
            [5, 20]
        );
        assert_eq!(diagnostics[1].rendered, "error at column 20");
    }

    #[test]
    fn an_overlay_response_to_a_stalled_client_gives_up_at_its_deadline() {
        let started = Instant::now();
        let error = write_before(
            &mut StalledWriter,
            b"response",
            Instant::now() + Duration::from_millis(50),
            &mut |_| Ok(()),
        )
        .expect_err("a stalled client cannot take the response");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));

        let mut trickle = TrickleWriter(Vec::new());
        write_before(
            &mut trickle,
            b"response",
            Instant::now() + Duration::from_secs(5),
            &mut |_| Ok(()),
        )
        .expect("progress completes the response");
        assert_eq!(trickle.0, b"response");
    }

    #[test]
    fn only_per_connection_accept_errors_keep_the_overlay_listener_serving() {
        use std::io::ErrorKind::{
            ConnectionAborted, ConnectionReset, Interrupted, InvalidInput, OutOfMemory,
            PermissionDenied, TimedOut, WouldBlock,
        };
        for kind in [
            Interrupted,
            ConnectionAborted,
            ConnectionReset,
            TimedOut,
            WouldBlock,
        ] {
            assert!(accept_error_is_recoverable(&kind.into()), "{kind:?}");
        }
        for kind in [InvalidInput, OutOfMemory, PermissionDenied] {
            assert!(!accept_error_is_recoverable(&kind.into()), "{kind:?}");
        }
    }

    /// Linux hands the network errors already pending on a new connection to `accept`.
    #[cfg(target_os = "linux")]
    #[test]
    fn pending_connection_errors_from_accept_keep_the_overlay_listener_serving() {
        use rustix::io::Errno;
        for errno in [
            Errno::PROTO,
            Errno::NOPROTOOPT,
            Errno::HOSTDOWN,
            Errno::NONET,
            Errno::HOSTUNREACH,
            Errno::OPNOTSUPP,
            Errno::NETUNREACH,
            Errno::NETDOWN,
        ] {
            let err = std::io::Error::from_raw_os_error(errno.raw_os_error());
            assert!(accept_error_is_recoverable(&err), "{err}");
        }
        for errno in [Errno::MFILE, Errno::NOMEM, Errno::BADF, Errno::INVAL] {
            let err = std::io::Error::from_raw_os_error(errno.raw_os_error());
            assert!(!accept_error_is_recoverable(&err), "{err}");
        }
    }

    /// A reader that yields one byte of a request header per call, slowly.
    struct TrickleReader;

    impl Read for TrickleReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            std::thread::sleep(Duration::from_millis(5));
            buf[0] = b'x';
            Ok(1)
        }
    }

    #[test]
    fn an_overlay_request_trickled_past_its_deadline_is_cut_off() {
        let started = Instant::now();
        let mut buf = [0u8; 1024];
        let total = read_request_before(
            &mut TrickleReader,
            &mut buf,
            Instant::now() + Duration::from_millis(50),
            &mut |_| Ok(()),
        )
        .expect("the deadline ends the request, it is not an error");
        assert!(0 < total && total < buf.len(), "{total}");
        assert!(started.elapsed() < Duration::from_secs(5));

        let refused = read_request_before(
            &mut TrickleReader,
            &mut buf,
            Instant::now() + Duration::from_secs(5),
            &mut |_| Err(std::io::Error::other("stopping")),
        )
        .expect_err("a refusal from the caller ends the read");
        assert_eq!(refused.to_string(), "stopping");
    }

    #[test]
    fn dropping_the_overlay_does_not_wait_for_a_client_trickling_its_request() {
        let server = DevOverlayServer::start(0).expect("start overlay");
        let mut client = std::net::TcpStream::connect(server.local_addr()).expect("connect");
        // One byte every 40 ms never completes a header, and each byte beats a per-read timeout.
        let trickler = std::thread::spawn(move || {
            for _ in 0..100 {
                if client.write_all(b"G").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        });
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        drop(server);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "drop took {:?}",
            started.elapsed()
        );
        trickler.join().unwrap();
    }

    #[test]
    fn dropping_the_overlay_releases_its_port_before_returning() {
        let server = DevOverlayServer::start(0).expect("start overlay");
        let addr = server.local_addr();
        assert_eq!(server.worker_status(), DevOverlayWorkerStatus::default());
        drop(server);
        TcpListener::bind(addr).expect("the port is free as soon as the overlay is dropped");
    }

    /// A lease whose load fails for one module, as a Rustler resource clash or a `false` load
    /// callback makes the real one fail.
    struct RefusingLease(&'static str);

    impl dreamvm_core_bif::nif_rustler_bridge::CoreVmRustlerLease for RefusingLease {
        fn on_module_load(
            &self,
            module_name: &str,
            _caller_pid: RawWord,
            _owner: &mut dreamvm_core_heap::RegionOwner,
            _load_info_raw: RawWord,
            _predecessor_has_nif: bool,
        ) -> Option<Result<(), RawWord>> {
            Some(if module_name == self.0 {
                Err(RawWord::nil())
            } else {
                Ok(())
            })
        }
        fn on_actor_exit(&self, _dead_pid: RawWord) {}
        fn drain_finalizers(&self, _limit: usize) {}
    }

    #[test]
    fn a_rejected_nif_load_is_named_in_the_reload_report() {
        let modules = ["Elixir.Good", "Elixir.Bad"].map(str::to_owned).into();
        let failed = reload_rustler_modules(&RefusingLease("Elixir.Bad"), modules);
        assert_eq!(failed, ["Elixir.Bad"]);
        assert_eq!(
            nif_load_failure_note(&failed).as_deref(),
            Some("loading its NIFs into `Elixir.Bad` failed")
        );
        assert_eq!(nif_load_failure_note(&[]), None);
    }

    #[test]
    fn a_failed_source_build_stays_pending_until_the_retry_or_a_new_edit() {
        let stamp = |n: u64| {
            Stamps::from([(
                PathBuf::from("src/app.erl"),
                (n, SystemTime::UNIX_EPOCH + Duration::from_secs(n)),
            )])
        };
        let start = Instant::now();
        let mut tracker = SourceBuildTracker::new(stamp(1));
        assert!(!tracker.due(&stamp(1), start), "nothing changed");

        assert!(tracker.due(&stamp(2), start), "an edit is built at once");
        tracker.record(stamp(2), false, start);
        assert!(
            !tracker.due(&stamp(2), start),
            "a failed build is not repeated before the retry interval"
        );
        assert!(
            tracker.due(&stamp(2), start + RUST_RELOAD_RETRY),
            "the failed sources are tried again, not consumed"
        );
        assert!(
            tracker.due(&stamp(3), start),
            "a further edit is built at once"
        );

        tracker.record(stamp(2), true, start + RUST_RELOAD_RETRY);
        assert!(!tracker.due(&stamp(2), start + RUST_RELOAD_RETRY * 2));
    }

    #[test]
    fn a_dependency_ebin_mounts_again_when_its_build_changes_or_it_returns() {
        let root = tempfile::tempdir().expect("tempdir");
        let ebin = root.path().join("_build/default/lib/jason/ebin");
        let mut mounted = BTreeMap::new();
        let mount_all = |mounted: &mut BTreeMap<PathBuf, EbinStamp>| {
            let fresh = refresh_dep_ebins(root.path(), mounted);
            for dep in &fresh {
                mounted.insert(dep.ebin.clone(), dep.stamp.clone());
            }
            fresh
        };

        std::fs::create_dir_all(&ebin).unwrap();
        std::fs::write(ebin.join("jason.beam"), b"one").unwrap();
        assert_eq!(mount_all(&mut mounted).len(), 1);
        assert!(mount_all(&mut mounted).is_empty());

        // Rewritten in place at the same path, with no scan in between.
        std::fs::write(ebin.join("jason.beam"), b"longer second build").unwrap();
        assert_eq!(
            mount_all(&mut mounted).len(),
            1,
            "a rewritten beam mounts again"
        );
        assert!(mount_all(&mut mounted).is_empty());

        // Replaced by a new directory at the same path.
        std::fs::rename(&ebin, root.path().join("old-ebin")).unwrap();
        std::fs::create_dir_all(&ebin).unwrap();
        std::fs::write(ebin.join("jason.beam"), b"longer second build").unwrap();
        assert_eq!(
            mount_all(&mut mounted).len(),
            1,
            "a replaced directory mounts again even with the same files"
        );

        std::fs::remove_dir_all(root.path().join("_build")).unwrap();
        assert!(mount_all(&mut mounted).is_empty());
        assert!(mounted.is_empty(), "the inventory follows what is present");
        std::fs::create_dir_all(&ebin).unwrap();
        std::fs::write(ebin.join("jason.app"), b"{application, jason, []}.\n").unwrap();
        let fresh = mount_all(&mut mounted);
        assert_eq!(fresh.len(), 1);
        assert_eq!(
            (&fresh[0].app, &fresh[0].ebin),
            (&Ok(Some("jason".to_owned())), &ebin)
        );
    }

    #[test]
    fn an_application_resource_that_cannot_be_read_is_an_error_not_a_library() {
        let root = tempfile::tempdir().expect("tempdir");
        let ebin = root.path().join("dep/ebin");
        std::fs::create_dir_all(&ebin).unwrap();

        // No resource file is a plain library; one names the application.
        assert_eq!(application_in_ebin(&ebin), Ok(None));
        std::fs::write(ebin.join("dep.app"), b"{application, dep, []}.\n").unwrap();
        assert_eq!(application_in_ebin(&ebin), Ok(Some("dep".to_owned())));

        // Several resources and none named like the directory.
        std::fs::write(ebin.join("other.app"), b"{application, other, []}.\n").unwrap();
        assert_eq!(application_in_ebin(&ebin), Ok(Some("dep".to_owned())));
        std::fs::rename(root.path().join("dep"), root.path().join("renamed")).unwrap();
        let error = application_in_ebin(&root.path().join("renamed/ebin")).unwrap_err();
        assert!(
            error.contains("dep, other") && error.contains("none is named"),
            "{error}"
        );

        // A directory that cannot be read.
        let error = application_in_ebin(&root.path().join("absent/ebin")).unwrap_err();
        assert!(error.starts_with("cannot read"), "{error}");

        // A resource that is not a regular file.
        #[cfg(unix)]
        {
            let linked = root.path().join("linked/ebin");
            std::fs::create_dir_all(&linked).unwrap();
            std::fs::write(
                root.path().join("real.app"),
                b"{application, linked, []}.\n",
            )
            .unwrap();
            std::os::unix::fs::symlink(root.path().join("real.app"), linked.join("linked.app"))
                .unwrap();
            let error = application_in_ebin(&linked).unwrap_err();
            assert!(error.contains("not a regular file"), "{error}");
        }
    }

    #[test]
    fn correcting_only_the_application_resource_is_a_new_build() {
        let root = tempfile::tempdir().expect("tempdir");
        let ebin = root.path().join("_build/default/lib/dep/ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        std::fs::write(ebin.join("dep.beam"), b"beam").unwrap();
        let app = ebin.join("dep.app");
        std::fs::write(&app, b"{application, dep, [{mod, {broken, []}}]}.\n").unwrap();
        let modified = std::fs::metadata(&app).unwrap().modified().unwrap();
        let mut mounted = BTreeMap::new();
        for dep in refresh_dep_ebins(root.path(), &mut mounted) {
            mounted.insert(dep.ebin, dep.stamp);
        }
        assert!(refresh_dep_ebins(root.path(), &mut mounted).is_empty());

        // The same size and modification time, with different bytes.
        std::fs::write(&app, b"{application, dep, [{mod, {fixed_, []}}]}.\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&app)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(refresh_dep_ebins(root.path(), &mut mounted).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_resource_does_not_block_the_stamp_and_a_replaced_link_changes_it() {
        let root = tempfile::tempdir().expect("tempdir");
        let ebin = root.path().join("ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        // Reading this would block forever: no writer ever opens it.
        let fifo = ebin.join("dep.app");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let stamp = EbinStamp::of(&ebin);
        assert_eq!(stamp.files.len(), 1);

        // A symlinked resource: pointing the link elsewhere is a new build.
        std::fs::remove_file(&fifo).unwrap();
        std::fs::write(root.path().join("one.app"), b"same bytes").unwrap();
        std::fs::write(root.path().join("two.app"), b"same bytes").unwrap();
        std::os::unix::fs::symlink(root.path().join("one.app"), &fifo).unwrap();
        let first = EbinStamp::of(&ebin);
        std::fs::remove_file(&fifo).unwrap();
        std::os::unix::fs::symlink(root.path().join("two.app"), &fifo).unwrap();
        assert_ne!(EbinStamp::of(&ebin), first);
    }

    #[test]
    fn a_changed_dependency_retries_every_failed_mount() {
        let stamp = |name: &str| EbinStamp {
            dir: Default::default(),
            files: vec![(name.into(), 0, None, 0)],
        };
        let dep = |name: &str, build: &str| DepEbin {
            app: Ok(Some(name.to_owned())),
            ebin: PathBuf::from(name),
            stamp: stamp(build),
        };
        let failed: BTreeMap<_, _> = [(PathBuf::from("web"), stamp("web-1"))].into();

        // Nothing changed since the failure: a timed retry has nothing to try.
        assert!(dep_batch_to_mount(vec![dep("web", "web-1")], &failed, false).is_empty());
        // The dependency it needs was edited, so the dependent is tried again with it.
        let batch =
            dep_batch_to_mount(vec![dep("web", "web-1"), dep("db", "db-2")], &failed, false);
        assert_eq!(batch.len(), 2);
        // A finished dependency build tries everything.
        assert_eq!(
            dep_batch_to_mount(vec![dep("web", "web-1")], &failed, true).len(),
            1
        );
    }

    #[test]
    fn a_same_size_beam_rewrite_with_the_same_mtime_mounts_again() {
        let root = tempfile::tempdir().expect("tempdir");
        let ebin = root.path().join("_build/default/lib/jason/ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        let beam = ebin.join("jason.beam");
        std::fs::write(&beam, b"build one").unwrap();
        let modified = std::fs::metadata(&beam).unwrap().modified().unwrap();
        let mut mounted = BTreeMap::new();
        for dep in refresh_dep_ebins(root.path(), &mut mounted) {
            mounted.insert(dep.ebin, dep.stamp);
        }
        assert!(refresh_dep_ebins(root.path(), &mut mounted).is_empty());

        std::fs::write(&beam, b"build two").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&beam)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let meta = std::fs::metadata(&beam).unwrap();
        assert_eq!((meta.len(), meta.modified().unwrap()), (9, modified));
        assert_eq!(
            refresh_dep_ebins(root.path(), &mut mounted).len(),
            1,
            "different bytes at the same size and mtime are a new build"
        );
    }

    #[test]
    fn only_a_true_reply_adds_a_code_path() {
        let reply = |term: &dyn Fn() -> OwnedTerm| code_path_added(&term());
        assert!(reply(&|| OwnedTerm::encode(&true).unwrap()));
        assert!(!reply(&|| OwnedTerm::encode(&false).unwrap()));
        let bad_directory = (
            Atom::known("error"),
            Atom::from_utf8(b"bad_directory").unwrap(),
        );
        assert!(!reply(&|| OwnedTerm::encode(&bad_directory).unwrap()));
    }

    #[test]
    fn an_ebin_that_was_not_mounted_is_offered_again() {
        let root = tempfile::tempdir().expect("tempdir");
        let ebin = root.path().join("_build/default/lib/jason/ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        let mut mounted = BTreeMap::new();

        // No live VM, or a mount that failed: nothing is recorded.
        assert_eq!(refresh_dep_ebins(root.path(), &mut mounted).len(), 1);
        assert_eq!(
            refresh_dep_ebins(root.path(), &mut mounted).len(),
            1,
            "an unmounted ebin stays pending"
        );
    }

    #[test]
    fn a_local_pid_keeps_its_scheduler_home_and_the_vm_creation() {
        let atoms = dreamvm_core_word::AtomTable::new();
        let nodes = Arc::new(dreamvm_core_word::NodeIdentityTable::new());
        nodes.set_local("dev@host", 7);
        atoms.attach_node_table(nodes);

        let word = dreamvm_core_word::erly_bridge::local_pid_to_raw_word(3, 5, 42);
        let pid = live_local_pid(&atoms, word).expect("a local pid on a node with an identity");
        assert_eq!(pid.node().as_str(), "dev@host");
        assert_eq!(pid.id(), 42);
        assert_eq!(pid.creation(), 7);
        let parts = dreamvm_core_word::erly_bridge::LocalPidParts::from_id_and_serial(
            pid.id(),
            pid.serial(),
        )
        .expect("serial fits");
        assert_eq!((parts.sched_home(), parts.generation()), (3, 5));

        let bare = dreamvm_core_word::AtomTable::new();
        assert!(
            live_local_pid(&bare, word).is_none(),
            "no invented creation"
        );
    }

    #[test]
    fn a_generation_supplies_only_the_modules_with_live_native_entries() {
        let entry = |module: &str| (module.to_owned(), "run".to_owned(), 0);
        let report = DevCrateReloadReport {
            crate_name: "pricing".to_owned(),
            dylib_gen: 1,
            pinned_path: PathBuf::new(),
            artifact_bytes: 0,
            updated_bifs: vec![entry("Elixir.Pricing")],
            retired_bifs: vec![entry("Elixir.Old")],
            kept_bifs: vec![entry("Elixir.Kept")],
            resource_actions: Vec::new(),
            service_actions: Vec::new(),
            beam_imports: Vec::new(),
            changed_liveviews: Vec::new(),
            swap_elapsed: Duration::ZERO,
        };
        for supplied in ["Elixir.Pricing", "Elixir.Kept"] {
            assert!(report_supplies_module(&report, supplied), "{supplied}");
        }
        // Retired entries fall back to Erlang, so a module with only those has
        // nothing for the VM to mark as NIF-loaded.
        assert!(!report_supplies_module(&report, "Elixir.Old"));
        assert!(!report_supplies_module(&report, "Elixir.Unrelated"));
    }

    #[test]
    fn a_load_callback_cannot_approve_a_module_without_live_native_entries() {
        // A stale callback from an earlier generation returns `Ok`, but this generation
        // retired the module's last entry.
        assert_eq!(
            approve_native_load(false, Some(Ok(())), || "no entries"),
            Err("no entries")
        );
        assert_eq!(
            approve_native_load(false, None, || "no entries"),
            Err("no entries")
        );
        assert_eq!(
            approve_native_load(true, Some(Ok(())), || "no entries"),
            Ok(())
        );
        assert_eq!(approve_native_load(true, None, || "no entries"), Ok(()));
        // A callback's refusal wins over the missing-entries message.
        assert_eq!(
            approve_native_load(false, Some(Err("vetoed")), || "no entries"),
            Err("vetoed")
        );
        assert_eq!(
            approve_native_load(true, Some(Err("vetoed")), || "no entries"),
            Err("vetoed")
        );
    }

    /// Both wake-pipe ends close on `exec`, so no child `dev` starts holds the pipe open.
    #[cfg(unix)]
    #[test]
    fn the_shortcut_wake_pipe_closes_on_exec() {
        let (rx, tx) = wake_pipe().expect("wake pipe");
        for end in [&rx, &tx] {
            let flags = rustix::io::fcntl_getfd(end).expect("fd flags");
            assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
        }
    }

    /// A dependency producer started by `dev` reads end of input, never the terminal the
    /// shortcut reader owns, so it cannot compete with that reader for keys.
    #[cfg(unix)]
    #[test]
    fn a_producer_tool_reads_end_of_input_on_stdin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let code = crate::project::run_with_beam_shims(
            Path::new("sh"),
            &["-c", "if read line; then exit 3; else exit 0; fi"],
            dir.path(),
            &[],
            Stdio::null(),
            "`sh`",
        )
        .expect("runs");
        assert_eq!(code, 0);
    }

    /// A reader parked in a blocking `read` on an open pipe must leave when its owner wakes it,
    /// and input that arrived before then must still run.
    #[cfg(unix)]
    #[test]
    fn stopping_the_shortcut_reader_retires_a_read_blocked_on_open_input() {
        let (read_end, write_end) = rustix::pipe::pipe().expect("pipe");
        let (wake_rx, wake_tx) = rustix::pipe::pipe().expect("wake pipe");
        let stop = Arc::new(AtomicBool::new(false));
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let reader_stop = Arc::clone(&stop);
        let reader = std::thread::spawn(move || {
            let waiting = || {
                let _ = waiting_tx.send(());
            };
            let input = std::io::BufReader::new(StoppableInput {
                fd: read_end,
                wake: &wake_rx,
                stop: &reader_stop,
                waiting: Some(&waiting),
            });
            let result = read_shortcuts(input, &reader_stop, |shortcut| {
                let _ = seen_tx.send(shortcut);
            });
            let _ = done_tx.send(result.is_ok());
        });

        rustix::io::write(&write_end, b"s\n").expect("write");
        assert_eq!(
            seen_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the key runs"),
            TerminalShortcut::PrintCodeInfoStatus
        );

        // The write end stays open, so the reader has nothing to read and no end of input.
        // Each wait announces itself: one before the key, and a second once the reader has
        // gone back for more input.
        for _ in 0..2 {
            waiting_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the reader waits for input");
        }
        stop.store(true, Ordering::Release);
        rustix::io::write(&wake_tx, &[0]).expect("wake");
        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(10)),
            Ok(true),
            "the reader must retire without further input"
        );
        reader.join().expect("reader thread");
        drop(write_end);
    }

    /// The wake pipe alone ends the wait: no timeout and no stop-flag poll paces it.
    #[cfg(unix)]
    #[test]
    fn a_hung_up_shortcut_input_reads_as_end_of_input() {
        let (read_end, write_end) = rustix::pipe::pipe().expect("pipe");
        let (wake_rx, _wake_tx) = rustix::pipe::pipe().expect("wake pipe");
        let stop = AtomicBool::new(false);
        drop(write_end);
        let input = std::io::BufReader::new(StoppableInput {
            fd: read_end,
            wake: &wake_rx,
            stop: &stop,
            waiting: None,
        });
        let mut seen = Vec::new();
        read_shortcuts(input, &stop, |shortcut| seen.push(shortcut)).expect("end of input");
        assert!(seen.is_empty());
    }

    #[test]
    fn a_shortcut_read_completing_after_stop_is_not_run() {
        let stop = AtomicBool::new(false);
        let mut seen = Vec::new();
        struct StopAfterRead<'a>(&'a [u8], &'a AtomicBool);
        impl std::io::Read for StopAfterRead<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.1.store(true, Ordering::Release);
                self.0.read(buf)
            }
        }
        let input = std::io::BufReader::new(StopAfterRead(b"s\n", &stop));
        read_shortcuts(input, &stop, |shortcut| seen.push(shortcut)).expect("reads");
        assert!(seen.is_empty(), "{seen:?}");
    }

    #[test]
    fn a_rust_compile_failure_publishes_a_verdict_naming_the_package() {
        let diagnostic = DevCompileDiagnostic {
            file: "src/lib.rs".to_owned(),
            line: 7,
            column: 3,
            message: "mismatched types".to_owned(),
            rendered: String::new(),
        };
        let verdict = rust_compile_failure_verdict("pricing", &[diagnostic]).expect("verdict");
        assert!(verdict.contains("`pricing`"), "{verdict}");
        assert!(verdict.contains("src/lib.rs:7:3"), "{verdict}");
        assert_eq!(rust_compile_failure_verdict("pricing", &[]), None);
    }

    #[test]
    fn shortcut_input_that_is_not_utf8_stops_with_an_error() {
        let stop = AtomicBool::new(false);
        let mut seen = Vec::new();
        let read = read_shortcuts(&b"s\n\xff\xfe\nw\n"[..], &stop, |sc| seen.push(sc));
        assert_eq!(
            read.expect_err("invalid UTF-8 is reported").kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(seen, [TerminalShortcut::PrintCodeInfoStatus]);
        assert!(
            read_shortcuts(&b"w\n"[..], &stop, |_| {}).is_ok(),
            "end of input is not an error"
        );
    }

    fn write_config(dir: &Path, name: &str, source: &str) {
        write(&dir.join(name), source);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_config_read_is_retried_without_another_save() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("config");
        let file = dir.join("sys.config");
        write_config(&dir, "sys.config", "[{my_app, [{port, 4000}]}].\n");
        let session = ensure_global_dev_session(tmp.path(), tmp.path()).expect("session");
        let mut failures = WatchFailures::default();
        let mut watch = ConfigWatch::start(&dir, "dev", &mut failures);

        write_config(&dir, "sys.config", "[{my_app, [{port, 4001}]}].\n");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read(&file).is_err();
        watch.poll(&mut failures, &session, None);
        // Restoring the permission changes neither the size nor the modification time.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        if !unreadable {
            return; // Permission bits do not restrict this user (for example root).
        }
        assert!(watch.retry.is_some(), "the failed read is scheduled again");
        watch.retry.as_mut().unwrap().0 = Instant::now();
        watch.poll(&mut failures, &session, None);
        assert_eq!(
            watch.applied.as_ref().unwrap()["my_app"]["port"].to_string(),
            "4001"
        );
    }

    #[test]
    fn per_leaf_watcher_tracks_crates_dir_custom_lib_root_and_rebar3_umbrella_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("crates/alpha/Cargo.toml"),
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n[lib]\npath = \"../../shared_rs/alpha_root.rs\"\n",
        );
        write(&root.join("shared_rs/alpha_root.rs"), "pub fn a() {}\n");
        write(
            &root.join("native/beta/Cargo.toml"),
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\n",
        );
        write(&root.join("native/beta/src/lib.rs"), "pub fn b() {}\n");

        let leaves = discover_leaf_rust_crates(root).expect("discover both crates/ and native/");
        assert_eq!(leaves.len(), 2);
        let alpha = leaves.iter().find(|l| l.package_name == "alpha").unwrap();
        let beta = leaves.iter().find(|l| l.package_name == "beta").unwrap();

        let alpha_before = snapshot_leaf_rust_inputs(root, alpha).expect("alpha stamps");
        let beta_before = snapshot_leaf_rust_inputs(root, beta).expect("beta stamps");

        // Editing alpha's custom lib_root outside crate_dir changes ONLY alpha's stamps.
        write(
            &root.join("shared_rs/alpha_root.rs"),
            "pub fn a() -> i32 { 2 }\n",
        );
        assert_ne!(
            alpha_before,
            snapshot_leaf_rust_inputs(root, alpha).expect("alpha after")
        );
        assert_eq!(
            beta_before,
            snapshot_leaf_rust_inputs(root, beta).expect("beta unchanged")
        );

        // Rebar3 source watcher covers top-level `src/`, `include/`, and umbrella `apps/*/src`.
        write(&root.join("apps/web/src/web.erl"), "-module(web).\n");
        write(&root.join("include/common.hrl"), "-define(X, 1).\n");
        let rebar_before = snapshot_beam_source_inputs(root, BeamBuildTool::Rebar3).expect("rebar");
        assert!(rebar_before.contains_key(&root.join("apps/web/src/web.erl")));
        assert!(rebar_before.contains_key(&root.join("include/common.hrl")));
        write(
            &root.join("apps/web/src/web.erl"),
            "-module(web).\n-export([]).\n",
        );
        assert_ne!(
            rebar_before,
            snapshot_beam_source_inputs(root, BeamBuildTool::Rebar3).expect("rebar after")
        );
    }

    #[test]
    fn dev_overlay_state_retains_errors_per_subsystem() {
        let mut state = DevOverlayState::default();
        assert!(state.is_clean());
        let diag = |file: &str, msg: &str| DevCompileDiagnostic {
            file: file.to_owned(),
            line: 1,
            column: 1,
            message: msg.to_owned(),
            rendered: String::new(),
        };

        state.set_subsystem_errors("Rust", vec![diag("native/a/src/lib.rs", "rust type error")]);
        state.set_subsystem_errors("Config", vec![diag("config/runtime.exs", "syntax error")]);
        assert!(!state.is_clean());
        assert_eq!(state.errors_by_subsystem.len(), 2);

        // Clearing Config must retain active Rust compile errors.
        state.clear_subsystem("Config");
        assert!(!state.is_clean());
        assert!(state.errors_by_subsystem.contains_key("Rust"));
        assert!(!state.errors_by_subsystem.contains_key("Config"));
        let html = render_dev_error_overlay_html(&state);
        assert!(html.contains("rust type error"), "{html}");

        // Clearing Rust now makes the overlay clean.
        state.clear_subsystem("Rust");
        assert!(state.is_clean());
        assert!(render_dev_error_overlay_html(&state).contains("data-status=\"clean\""));
    }

    #[test]
    fn external_dev_target_dir_stays_outside_project_and_avoids_tmpfs() {
        let tmp = tempfile::tempdir().unwrap();
        if let Some(dir) = resolve_external_dev_target_dir(tmp.path()) {
            assert!(
                !dir.starts_with(tmp.path()),
                "external leaf target dir must live outside the user's project: {}",
                dir.display()
            );
            assert!(
                !is_tmpfs_path(&dir),
                "external leaf target dir must not reside on tmpfs: {}",
                dir.display()
            );
        }
    }

    #[test]
    fn reload_reads_the_mix_env_the_vm_boots_with() {
        let project = vec![("MIX_ENV".to_owned(), std::ffi::OsString::from("staging"))];
        assert_eq!(effective_mix_env(&project), "staging");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_subtree_whose_target_cannot_be_examined_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let guarded = tmp.path().join("guarded");
        write(&guarded.join("sub/lib.rs"), "");
        let watched = tmp.path().join("watched");
        std::fs::create_dir(&watched).unwrap();
        std::os::unix::fs::symlink(guarded.join("sub"), watched.join("link")).unwrap();
        assert_eq!(snapshot_tree_mtimes(&watched, &["rs"]).unwrap().len(), 1);

        std::fs::set_permissions(&guarded, std::fs::Permissions::from_mode(0o000)).unwrap();
        let blocked = std::fs::metadata(guarded.join("sub")).is_err();
        let during = snapshot_tree_mtimes(&watched, &["rs"]);
        std::fs::set_permissions(&guarded, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !blocked {
            return; // Permission bits do not restrict this user (for example root).
        }
        let err = during.expect_err("an unexaminable link is not an empty subtree");
        assert!(err.contains("link"), "{err}");
    }

    #[test]
    fn editor_shortcut_reports_what_actually_happened() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_editor = tmp.path().join("no-such-editor");
        let location = Some(("lib/broken.rs".to_owned(), 7));

        let msg = open_error_in_editor(missing_editor.to_str(), location.clone());
        assert!(
            msg.contains("cannot start") && msg.contains("lib/broken.rs:7"),
            "a failed spawn must not claim the file opened: {msg}"
        );
        assert!(!msg.contains("opened"), "{msg}");

        let msg = open_error_in_editor(None, location);
        assert!(msg.contains("$EDITOR unset"), "{msg}");

        let msg = open_error_in_editor(Some("true"), None);
        assert_eq!(
            msg, "[dreamvm dev] [o] no compile error recorded",
            "no recorded error is not a claim that the workspace compiles"
        );
    }

    #[cfg(unix)]
    #[test]
    fn generations_of_exited_processes_are_removed_and_live_ones_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let exited_pid = child.id();
        child.wait().unwrap();
        for dir in [
            exited_pid.to_string(),
            std::process::id().to_string(),
            "notes".to_owned(),
        ] {
            write(&tmp.path().join(dir).join("libleaf_gen1_0.so"), "");
        }
        remove_exited_generations(tmp.path());
        assert!(!tmp.path().join(exited_pid.to_string()).exists());
        assert!(tmp.path().join(std::process::id().to_string()).is_dir());
        assert!(tmp.path().join("notes").is_dir());
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn snapshot_follows_deep_trees_and_stops_at_directory_cycles() {
        let tmp = tempfile::tempdir().unwrap();
        let mut deep = tmp.path().to_path_buf();
        for level in 0..20 {
            deep.push(format!("d{level}"));
        }
        write(&deep.join("lib.rs"), "");
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("d0/loop")).unwrap();

        let stamps = snapshot_tree_mtimes(tmp.path(), &["rs"]).expect("read tree");
        assert!(
            stamps.contains_key(&deep.join("lib.rs")),
            "a source file twenty directories down must be watched"
        );
        assert_eq!(
            stamps.len(),
            1,
            "a link back to an ancestor must not repeat files"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_directory_keeps_the_previous_stamps_instead_of_reading_as_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        write(&locked.join("lib.rs"), "");
        write(&tmp.path().join("open.rs"), "");
        let before = snapshot_tree_mtimes(tmp.path(), &["rs"]).expect("read tree");

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&locked).is_err();
        let during = snapshot_tree_mtimes(tmp.path(), &["rs"]);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !unreadable {
            // Permission bits do not restrict this user (for example root).
            return;
        }

        let err = during.expect_err("an unread subtree is not an empty one");
        assert!(
            err.contains("locked"),
            "the error names the directory: {err}"
        );
        let mut failures = WatchFailures::default();
        assert_eq!(failures.observe("src/", Err(err)), None);
        assert_eq!(
            failures.observe("src/", snapshot_tree_mtimes(tmp.path(), &["rs"])),
            Some(before),
            "once readable again the scope matches its last full read, so nothing reruns"
        );
    }

    #[test]
    fn dependency_stamps_change_on_lockfile_only_edits() {
        let tmp = tempfile::tempdir().unwrap();
        for lock in ["rebar.lock", "manifest.toml", "mix.lock"] {
            write(&tmp.path().join(lock), "one");
            let before =
                snapshot_files_mtimes(&dep_manifest_files(tmp.path())).expect("read manifests");
            write(&tmp.path().join(lock), "a longer lockfile");
            let after =
                snapshot_files_mtimes(&dep_manifest_files(tmp.path())).expect("read manifests");
            assert_ne!(before, after, "editing only {lock} must be noticed");
        }
    }

    #[cfg(unix)]
    #[test]
    fn rebar3_launch_starts_every_project_application_but_no_dependency() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("_build/default/lib");
        for member in ["web", "worker"] {
            write(
                &lib.join(member).join("ebin").join(format!("{member}.app")),
                "{}.",
            );
            std::fs::create_dir_all(tmp.path().join("apps").join(member).join("src")).unwrap();
            std::os::unix::fs::symlink(
                tmp.path().join("apps").join(member).join("src"),
                lib.join(member).join("src"),
            )
            .unwrap();
        }
        write(&lib.join("cowboy/ebin/cowboy.app"), "{}.");
        write(&lib.join("cowboy/src/cowboy.erl"), "");

        assert_eq!(discover_rebar3_app_names(tmp.path()), ["web", "worker"]);
    }

    #[test]
    fn phoenix_detection_reads_the_dependency_not_the_text() {
        let detect = |mix_exs: &str| {
            let tmp = tempfile::tempdir().unwrap();
            write(&tmp.path().join("mix.exs"), mix_exs);
            mix_project_is_phoenix(tmp.path())
        };
        assert!(detect("def deps, do: [{:phoenix , \"~> 1.8\"}]"));
        assert!(detect(
            "def deps, do: [\n  {\n    :phoenix,\n    \"~> 1.8\"}]"
        ));
        assert!(!detect("# uses :phoenix someday\ndef deps, do: []"));
        assert!(!detect("def deps, do: [{:phoenix_live_view, \"~> 1.0\"}]"));
    }

    #[test]
    fn erlang_sys_config_reloads_as_typed_terms() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("sys.config"),
            "[{my_app, [{mode, prod}, {label, \"web\"}]}].\n",
        );
        // Only `sys.config` is read; a profile file beside it is not.
        write(
            &tmp.path().join("test.config"),
            "[{my_app, [{mode, test}]}].\n",
        );
        let config = read_live_config_on_node(tmp.path(), "dev", None).expect("sys.config parses");
        let app = &config.values["my_app"];
        assert_eq!(app["mode"].to_string(), "prod");
        assert!(matches!(app["label"], ConfigValue::Erlang(_)));

        write(&tmp.path().join("sys.config"), "[{my_app, oops}].\n");
        let err = read_live_config_on_node(tmp.path(), "dev", None)
            .expect_err("a malformed sys.config is an error");
        assert!(err.contains("sys.config"), "error names the file: {err}");

        // A Mix project's Elixir files take precedence over a stray `sys.config` and require
        // a live Elixir VM (`Elixir.Config.Reader`).
        write(
            &tmp.path().join("config.exs"),
            "import Config\nconfig :my_app, port: 4000\n",
        );
        let err = read_live_config_on_node(tmp.path(), "dev", None)
            .expect_err("config.exs requires live Elixir.Config.Reader node");
        assert!(err.contains("Elixir.Config.Reader"), "{err}");
    }
}
