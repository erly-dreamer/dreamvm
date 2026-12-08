//! Assemble a self-contained DREAM executable from unified `dreamvm.toml`.
//!
//! `dreamvm.toml` selects `none`, `minimal`, `otp`, or `elixir` runtime contents,
//! optional BEAM project producers (`mix`, `rebar3`, `gleam`) or explicit OTP
//! application trees, and `[rust]` Cargo invocation settings while `Cargo.toml`
//! and `Cargo.lock` own 100% of the Rust dependency graph. `dreamvm build`
//! validates those inputs, emits a small Cargo binary around `dreamvm-runner`
//! (never `dreamvm-cli`), locks against `Cargo.lock`, and stamps runtime
//! profile, application, and native-crate provenance into the executable.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dreamvm_build::pack_application;
use dreamvm_host_runtime::config::unified::{
    BeamProjectKind, BuildAllocator, BuildCodegen, ConfigRung, ProjectRuntime, RustBuildTool,
    SubcommandKind, TreeShakeMode, UnifiedCliOverrides, UnifiedConfigError, UnifiedDreamToml,
    UnifiedEnvOverrides, UnifiedResolveInputs, resolve_unified,
};
use dreamvm_host_runtime::dev_reload::{
    cargo_workspace, foreign_sdk_path_message, in_checkout, missing_rlib_crate_type,
    sdk_dependencies,
};
use sha2::{Digest, Sha256};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

mod aot;
mod beam_project;
mod snapshot;

pub(super) fn maybe_run_internal_producer_supervisor() -> Option<ExitCode> {
    beam_project::maybe_run_internal_producer_supervisor()
}

/// Exit 5: the generated Cargo build or producer failed (a native crate did not
/// compile, a required `Cargo.lock` is missing under `--locked`, or the
/// toolchain is missing). Distinct from a manifest/usage error (2).
const EXIT_BUILD_FAILED: u8 = 5;

/// Maximum application archives carried by one generated executable.
pub(crate) const MAX_BUNDLED_APPLICATIONS: usize = 256;
/// Maximum aggregate compressed archive bytes carried by one executable.
pub(crate) const MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum aggregate uncompressed bytes across all application archives.
pub(crate) const MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum aggregate ZIP entries across every application archive.
pub(crate) const MAX_APPLICATION_BUNDLE_FILES: usize = 65_536;
/// Default deadline for each command run by a BEAM project producer.
const DEFAULT_PRODUCER_TIMEOUT_SECONDS: u64 = 30 * 60;

// ---------------------------------------------------------------------------
// Unified build plan resolved from `dreamvm.toml`
// ---------------------------------------------------------------------------

/// Resolved build plan derived from unified `dreamvm.toml` (`SubcommandKind::Build`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BuildManifest {
    /// Runtime contents selected for the generated executable.
    pub runtime: RuntimeSection,
    /// Already-built OTP applications, in deterministic code-path order.
    pub applications: Vec<ApplicationSection>,
    /// BEAM-language projects that produce already-built OTP application trees.
    pub beam_projects: Vec<BeamProjectSection>,
    /// Discovered Rust native crates linked into the assembled executable.
    pub native: NativeSection,
    /// `[rust]` Cargo invocation orchestration.
    pub rust: ResolvedRustBuild,
    /// `[build]` codegen, allocator, and feature selection.
    pub build: ResolvedBuildPolicy,
    /// `[project]` name and the entry point embedded into the executable.
    pub project: ProjectSection,
    /// `[toolchain]` OTP and Elixir roots, relative to the manifest directory.
    pub toolchain: ToolchainSection,
}

/// `[toolchain]` installation roots, used to resolve standard-library types
/// when `--verify-specs` checks the applications.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ToolchainSection {
    pub otp_root: Option<PathBuf>,
    pub elixir_root: Option<PathBuf>,
}

/// `[project]` identity and the entry point `run` starts in the executable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectSection {
    /// `[project] name`, naming the default output file.
    pub name: Option<String>,
    /// `[project] entry` when it is a `module:function/arity` call.
    pub entry: Option<String>,
    /// `[project] start_apps`.
    pub start_apps: Vec<String>,
}

/// Resolved `[rust]` Cargo invocation settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedRustBuild {
    pub manifest: Option<PathBuf>,
    pub bin: Option<String>,
    pub packages: Vec<String>,
    pub features: Vec<String>,
    pub default_features: bool,
    pub cargo_profile: String,
    pub build_tool: RustBuildTool,
    pub rustflags: Vec<String>,
    pub lockfile_path: Option<PathBuf>,
    pub companion_modules: Option<Vec<String>>,
}

impl Default for ResolvedRustBuild {
    fn default() -> Self {
        Self {
            manifest: None,
            bin: None,
            packages: Vec::new(),
            features: Vec::new(),
            default_features: true,
            cargo_profile: "release".to_owned(),
            build_tool: RustBuildTool::Cargo,
            rustflags: Vec::new(),
            lockfile_path: None,
            companion_modules: None,
        }
    }
}

/// Resolved `[build]` codegen, tree-shaking, allocator, and runtime feature settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedBuildPolicy {
    /// The `[profiles.<name>]` layer selected by `--profile`, `prod` by default.
    pub profile: String,
    /// The Rust target triple to build for (`--target`, `DREAMVM_TARGET`,
    /// `[build] target`, then Cargo's host), which also selected the
    /// `[targets.<triple>]` overlays.
    pub target: String,
    /// `[build] output`, relative to the manifest directory.
    pub output: Option<PathBuf>,
    pub codegen: BuildCodegen,
    pub shake: TreeShakeMode,
    pub keep_modules: Vec<String>,
    pub allocator: BuildAllocator,
    pub runtime_features: Vec<String>,
    pub runtime_features_explicit: bool,
    pub strip: Option<bool>,
}

impl Default for ResolvedBuildPolicy {
    fn default() -> Self {
        Self {
            profile: "prod".to_owned(),
            target: dreamvm_host_runtime::config::unified::host_target_triple().to_owned(),
            output: None,
            codegen: BuildCodegen::Jit,
            shake: TreeShakeMode::None,
            keep_modules: Vec::new(),
            allocator: BuildAllocator::Jemalloc,
            runtime_features: vec!["server".to_owned()],
            runtime_features_explicit: false,
            strip: None,
        }
    }
}

/// A build-tool adapter. Producers only create application trees; the
/// canonical DREAM application packer still owns validation and embedding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BeamProjectSection {
    /// A Mix project compiled under its selected environment.
    Mix(MixProjectSection),
    /// A rebar3 project compiled under its selected profile.
    Rebar3(Rebar3ProjectSection),
    /// A Gleam project exported as a production Erlang shipment.
    Gleam(GleamProjectSection),
}

/// One Mix project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MixProjectSection {
    /// Value of MIX_ENV used for dependency discovery and compilation.
    pub mix_env: String,
    /// Project directory containing `mix.exs`, relative to `dreamvm.toml`.
    pub project: PathBuf,
    /// Optional Mix executable override.
    pub tool: Option<PathBuf>,
    /// Deadline for each Mix command run by this producer.
    pub timeout_seconds: u64,
}

/// One rebar3 project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rebar3ProjectSection {
    /// Project directory containing `rebar.config`, relative to `dreamvm.toml`.
    pub project: PathBuf,
    /// Optional rebar3 executable override.
    pub tool: Option<PathBuf>,
    /// rebar3 profile to compile.
    pub profile: String,
    /// Deadline for each rebar3 command run by this producer.
    pub timeout_seconds: u64,
}

/// One Gleam project exported for the Erlang target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GleamProjectSection {
    /// Project directory containing `gleam.toml`, relative to `dreamvm.toml`.
    pub project: PathBuf,
    /// Optional Gleam executable override.
    pub tool: Option<PathBuf>,
    /// Deadline for each Gleam command run by this producer.
    pub timeout_seconds: u64,
}

/// Runtime selection for an assembled executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RuntimeSection {
    /// `none`, `minimal`, `otp`, or `elixir`.
    pub profile: ManifestRuntimeProfile,
    /// Pre-warm the assembled bundle at build time and embed a `64 B`-aligned `.rodata`
    /// `PrevalidatedBootImage`.
    pub snapshot: bool,
    /// Whether `snapshot` was explicitly requested: by `--snapshot`, or
    /// because `build.snapshot` resolved from any rung other than the default.
    /// An explicit snapshot then fails the build when it cannot be captured,
    /// instead of silently booting without one.
    pub snapshot_explicit: bool,
}

/// Runtime boot tier selected in `dreamvm.toml` (`[project] runtime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManifestRuntimeProfile {
    /// Pure-Rust actor runtime with no bundled BEAM archives.
    None,
    /// BEAM interpreter/JIT with no bundled OTP or Elixir; may carry self-contained apps.
    Minimal,
    /// OTP and optional application payloads.
    Otp,
    /// OTP, Elixir, and optional application payloads.
    Elixir,
}

impl ManifestRuntimeProfile {
    fn from_project_runtime(rt: ProjectRuntime) -> Self {
        match rt {
            ProjectRuntime::None => Self::None,
            ProjectRuntime::Minimal => Self::Minimal,
            ProjectRuntime::Otp => Self::Otp,
            ProjectRuntime::Elixir => Self::Elixir,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Otp => "otp",
            Self::Elixir => "elixir",
        }
    }
}

/// One already-built OTP application tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplicationSection {
    /// OTP application atom name.
    pub name: String,
    /// Application version used in its virtual library directory (populated from `.app` if empty).
    pub version: String,
    /// Directory containing `ebin/` and optional `priv/`, relative to `dreamvm.toml` unless absolute.
    pub path: PathBuf,
}

/// Discovered native Rust crates to link into the assembled executable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NativeSection {
    pub crates: Vec<CrateEntry>,
}

/// One native Rust crate linked into the generated runner binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CrateEntry {
    /// The Cargo package name, as `[dependencies]` names it.
    pub name: String,
    /// The library target's crate name, as Rust code names it: `[lib] name`,
    /// or the package name with `-` replaced by `_`.
    pub crate_name: String,
    pub version: Option<String>,
    pub git: Option<String>,
    pub path: Option<PathBuf>,
    pub rev: Option<String>,
    pub features: Vec<String>,
    pub default_features: bool,
    pub rustler_shim: bool,
    pub uses_dreamvm_nif: bool,
    pub uses_dreamvm_core_bif: bool,
    /// Directories of SDK crates (`dreamvm`, `dreamvm-nif`, `dreamvm-core-bif`)
    /// this crate depends on by `path` rather than by version.
    pub sdk_path_deps: Vec<PathBuf>,
}

impl CrateEntry {
    fn source_label(&self) -> String {
        match (&self.version, &self.git, &self.path, &self.rev) {
            (Some(v), _, _, _) => v.clone(),
            (None, Some(git), _, Some(rev)) => format!("git:{git}#{rev}"),
            (None, Some(git), _, None) => format!("git:{git}"),
            (None, None, Some(path), _) => format!("path:{}", path.display()),
            (None, None, None, _) => String::new(),
        }
    }

    fn cargo_dep_value(
        &self,
        manifest_dir: &Path,
        generated_dir: &Path,
        source_root: &Path,
    ) -> String {
        let default_features = if self.default_features {
            String::new()
        } else {
            ", default-features = false".to_string()
        };
        let features = if self.features.is_empty() {
            String::new()
        } else {
            let values = self
                .features
                .iter()
                .map(|feature| toml_string(feature))
                .collect::<Vec<_>>()
                .join(", ");
            format!(", features = [{values}]")
        };
        match (&self.version, &self.git, &self.path, &self.rev) {
            (Some(v), _, _, _) => {
                format!(
                    "{{ version = {}{default_features}{features} }}",
                    toml_string(v)
                )
            }
            (None, Some(git), _, Some(rev)) => {
                format!(
                    "{{ git = {}, rev = {}{default_features}{features} }}",
                    toml_string(git),
                    toml_string(rev)
                )
            }
            (None, Some(git), _, None) => {
                format!(
                    "{{ git = {}{default_features}{features} }}",
                    toml_string(git)
                )
            }
            (None, None, Some(path), _) => {
                let path = if path.is_absolute() {
                    path.clone()
                } else {
                    manifest_dir.join(path)
                };
                let relative_source = path.canonicalize().unwrap_or_else(|_| path.clone());
                let path = bundled_dream_workspace_path(&path, source_root)
                    .or_else(|| relative_path(generated_dir, &relative_source))
                    .unwrap_or(path);
                format!(
                    "{{ path = {}{default_features}{features} }}",
                    toml_string(&path.display().to_string())
                )
            }
            (None, None, None, _) => String::new(),
        }
    }
}

/// The DREAM source tree a generated crate builds against, relative to that
/// crate: the copy `dreamvm build` extracts from its own executable.
const DEFAULT_SOURCE_ROOT: &str = ".dreamvm/source/dreamvm";

fn bundled_dream_workspace_path(path: &Path, source_root: &Path) -> Option<PathBuf> {
    let relative = dream_workspace_relative(path)?;
    Some(source_root.join(relative))
}

/// The DREAM workspace this executable was built from, when it still exists.
///
/// This is the path Cargo built it at, not a canonical one: on Windows a
/// canonical path is a `\\?\` path, in which `/` does not separate
/// components.
fn own_dream_workspace() -> Option<PathBuf> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
    workspace
        .join("Cargo.toml")
        .is_file()
        .then(|| workspace.to_path_buf())
}

fn dream_workspace_relative(path: &Path) -> Option<PathBuf> {
    let workspace = own_dream_workspace()?.canonicalize().ok()?;
    let source = path.canonicalize().ok()?;
    let relative = source.strip_prefix(workspace).ok()?;
    if relative.components().next()?.as_os_str() != "crates" {
        return None;
    }
    Some(relative.to_path_buf())
}

fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    if common == 0 {
        return None;
    }
    let mut relative = PathBuf::new();
    for _ in common..from.len() {
        relative.push("..");
    }
    for component in &to[common..] {
        relative.push(component.as_os_str());
    }
    Some(relative)
}

/// A `dreamvm build` failure.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BuildError {
    /// Unified `dreamvm.toml` parse or schema validation error.
    #[error("dreamvm.toml configuration error: {0}")]
    Config(#[from] UnifiedConfigError),
    /// A `dreamvm.toml` entry or a discovered Cargo package entry is invalid.
    /// The message names the table that owns it.
    #[error("dreamvm.toml: {0}")]
    BadEntry(String),
    /// An assembled OTP application declaration or tree is invalid.
    #[error("dreamvm.toml [[project.applications]]: {0}")]
    BadApplication(String),
    /// A declared build producer could not create a normalized application graph.
    #[error("dreamvm.toml [project.beam]: {0}")]
    BadProducer(String),
    /// The build environment forces `panic = "abort"`.
    #[error(
        "dreamvm build refuses `-C panic=abort` set by {0}\n\
         the native panic contract requires unwinding; \
         remove the flag there or follow it with `-C panic=unwind`"
    )]
    PanicAbort(String),
}

impl BuildManifest {
    /// Parse and resolve unified `dreamvm.toml` with default `SubcommandKind::Build` inputs.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn parse(text: &str) -> Result<Self, BuildError> {
        Self::parse_with_overrides(
            text,
            &UnifiedCliOverrides::default(),
            &UnifiedEnvOverrides::default(),
            None,
        )
    }

    /// Parse and resolve unified `dreamvm.toml` under `SubcommandKind::Build` (`dreamvm.local.toml` is
    /// never loaded into build artifacts).
    pub fn parse_with_overrides(
        text: &str,
        cli: &UnifiedCliOverrides,
        env: &UnifiedEnvOverrides,
        host_target: Option<String>,
    ) -> Result<Self, BuildError> {
        let doc = UnifiedDreamToml::parse(text)?;
        Self::resolve_from_docs(Some(doc), None, cli, env, host_target)
    }

    fn resolve_from_docs(
        base_file: Option<UnifiedDreamToml>,
        runtime_file: Option<(PathBuf, UnifiedDreamToml)>,
        cli: &UnifiedCliOverrides,
        env: &UnifiedEnvOverrides,
        host_target: Option<String>,
    ) -> Result<Self, BuildError> {
        let resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Build,
            cli: cli.clone(),
            env: env.clone(),
            runtime_file,
            local_file: None,
            base_file,
            host_target,
        })?;
        let eff = &resolved.effective;
        enforce_application_bundle_limits(eff.applications.len(), 0, 0, 0)?;
        // `--target` is checked as it is parsed; the other sources are checked here.
        if parse_target_triple(&resolved.active_target).is_err() {
            let field = if env.target.is_some() {
                "DREAMVM_TARGET"
            } else {
                "build.target"
            };
            return Err(BuildError::Config(UnifiedConfigError::InvalidSetting {
                field: field.to_owned(),
                value: resolved.active_target.clone(),
                expected: "a Rust target triple such as x86_64-unknown-linux-musl",
            }));
        }

        let mut beam_projects = Vec::with_capacity(eff.beam_projects.len());
        for spec in &eff.beam_projects {
            let project = spec
                .project
                .clone()
                .or_else(|| {
                    spec.manifest
                        .as_deref()
                        .and_then(Path::parent)
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                })
                .unwrap_or_else(|| PathBuf::from("."));
            let timeout_seconds = spec
                .timeout_seconds
                .unwrap_or(DEFAULT_PRODUCER_TIMEOUT_SECONDS);
            match spec.kind {
                BeamProjectKind::Mix => {
                    beam_projects.push(BeamProjectSection::Mix(MixProjectSection {
                        mix_env: spec.mix_env.clone().unwrap_or_else(|| "prod".to_owned()),
                        project,
                        tool: spec.tool.clone(),
                        timeout_seconds,
                    }));
                }
                BeamProjectKind::Rebar3 => {
                    beam_projects.push(BeamProjectSection::Rebar3(Rebar3ProjectSection {
                        project,
                        tool: spec.tool.clone(),
                        profile: spec.profile.clone().unwrap_or_else(|| "default".to_owned()),
                        timeout_seconds,
                    }));
                }
                BeamProjectKind::Gleam => {
                    beam_projects.push(BeamProjectSection::Gleam(GleamProjectSection {
                        project,
                        tool: spec.tool.clone(),
                        timeout_seconds,
                    }));
                }
            }
        }

        let applications = eff
            .applications
            .iter()
            .map(|app| ApplicationSection {
                name: app.name.clone(),
                version: app.version.clone().unwrap_or_default(),
                path: app.path.clone(),
            })
            .collect::<Vec<_>>();

        if let Some(feature) = eff
            .runtime_features
            .iter()
            .find(|f| ALLOCATOR_FEATURES.contains(&f.as_str()))
        {
            return Err(BuildError::Config(UnifiedConfigError::InvalidSetting {
                field: "build.runtime_features".to_owned(),
                value: feature.clone(),
                expected: "a feature other than an allocator; select the allocator with build.allocator",
            }));
        }

        let mut rust_feats_seen = BTreeSet::new();
        for feat in &eff.rust_features {
            if feat.trim().is_empty() {
                return Err(BuildError::BadEntry(
                    "rust.features must not contain an empty feature name".to_owned(),
                ));
            }
            if !rust_feats_seen.insert(feat.as_str()) {
                return Err(BuildError::BadEntry(format!(
                    "rust.features repeats Cargo feature {feat:?}"
                )));
            }
        }

        let snapshot_explicit = cli.snapshot.is_some()
            || resolved.provenance_of("build.snapshot") != Some(&ConfigRung::Default);
        let runtime_features_explicit =
            resolved.provenance_of("build.runtime_features") != Some(&ConfigRung::Default);
        let profile = ManifestRuntimeProfile::from_project_runtime(eff.runtime);
        if profile == ManifestRuntimeProfile::None
            && (!applications.is_empty() || !beam_projects.is_empty())
        {
            return Err(BuildError::BadEntry(
                "project.runtime = \"none\" cannot bundle BEAM applications or beam_projects; set project.runtime = \"minimal\", \"otp\", or \"elixir\"".to_owned(),
            ));
        }
        let has_beam_std = if profile == ManifestRuntimeProfile::None && !runtime_features_explicit
        {
            false
        } else {
            runner_includes_beam_std(&eff.runtime_features)
        };
        if profile != ManifestRuntimeProfile::None && !has_beam_std {
            return Err(BuildError::BadEntry(format!(
                "project.runtime = {:?} needs the BEAM standard library. Include \"beam-std\" in build.runtime_features, or use the \"server\" preset.",
                profile.as_str()
            )));
        }
        // A snapshot needs both BEAM runtime features and a BEAM runtime profile;
        // the same predicate rejects an explicit request and projects the default.
        let snapshot_possible = has_beam_std && profile != ManifestRuntimeProfile::None;
        if snapshot_explicit && eff.snapshot && !snapshot_possible {
            return Err(BuildError::BadEntry(
                "build.snapshot = true requires a BEAM runtime (`beam-std`, `mobile-aot`, or `server` with project.runtime != \"none\")".to_owned(),
            ));
        }
        let snapshot = eff.snapshot && snapshot_possible;

        Ok(Self {
            runtime: RuntimeSection {
                profile,
                snapshot,
                snapshot_explicit,
            },
            applications,
            beam_projects,
            native: NativeSection::default(),
            rust: ResolvedRustBuild {
                manifest: eff.rust_manifest.clone(),
                bin: eff.rust_bin.clone(),
                packages: eff.rust_packages.clone(),
                features: eff.rust_features.clone(),
                default_features: eff.rust_default_features,
                cargo_profile: eff.rust_cargo_profile.clone(),
                build_tool: eff.rust_build_tool,
                rustflags: eff.rust_rustflags.clone(),
                lockfile_path: None,
                companion_modules: eff.rust_companion_modules.clone(),
            },
            build: ResolvedBuildPolicy {
                profile: resolved.active_profile.clone(),
                target: resolved.active_target.clone(),
                output: eff.build_output.clone(),
                codegen: eff.codegen,
                shake: eff.shake,
                keep_modules: eff.keep_modules.clone(),
                allocator: eff.allocator,
                runtime_features: eff.runtime_features.clone(),
                runtime_features_explicit,
                strip: None,
            },
            project: ProjectSection {
                name: eff.project_name.clone(),
                entry: embedded_entry(eff.project_entry.as_deref())?,
                start_apps: eff.start_apps.clone(),
            },
            toolchain: ToolchainSection {
                otp_root: eff.toolchain_otp_root.clone(),
                elixir_root: eff.toolchain_elixir_root.clone(),
            },
        })
    }
}

/// The `[project] entry` an assembled executable calls: a
/// `module:function/arity` entry, or `None` for a Mix task (the executable
/// starts `start_apps` instead, as a release does).
fn embedded_entry(entry: Option<&str>) -> Result<Option<String>, BuildError> {
    match entry.map(dreamvm_runner::parse_project_entry).transpose() {
        Ok(Some(dreamvm_runner::ProjectEntry::Call { .. })) => Ok(entry.map(str::to_owned)),
        Ok(Some(dreamvm_runner::ProjectEntry::Mix(_)) | None) => Ok(None),
        Err(message) => Err(BuildError::BadEntry(message)),
    }
}

/// Populate the native libraries and primary lockfile from an explicit Cargo
/// manifest or the project's conventional Cargo layouts.
pub(crate) fn discover_rust_crates(
    manifest: &mut BuildManifest,
    manifest_dir: &Path,
) -> Result<(), BuildError> {
    let explicit_manifest = manifest.rust.manifest.is_some();
    let manifests = if let Some(path) = &manifest.rust.manifest {
        if path.as_os_str().is_empty() {
            return Err(BuildError::BadEntry(
                "rust.manifest must not be empty".to_owned(),
            ));
        }
        let path = manifest_dir.join(path);
        if !path.is_file() {
            return Err(BuildError::BadEntry(format!(
                "rust.manifest {} does not exist",
                path.display()
            )));
        }
        vec![path]
    } else {
        dreamvm_host_runtime::config::unified::discover_cargo_manifests(manifest_dir)
            .into_iter()
            .map(|path| manifest_dir.join(path))
            .collect()
    };
    let Some(primary) = manifests.first() else {
        if !manifest.rust.packages.is_empty() {
            return Err(BuildError::BadEntry(
                "rust.packages was specified, but no Cargo.toml was found".to_owned(),
            ));
        }
        return Ok(());
    };

    let mut found_requested = BTreeSet::new();
    let mut discovered = Vec::new();
    let mut seen = BTreeSet::new();
    let mut workspace_dirs = BTreeSet::new();
    for cargo_toml_path in &manifests {
        let root_raw = std::fs::read_to_string(cargo_toml_path).map_err(|e| {
            BuildError::BadEntry(format!("cannot read {}: {e}", cargo_toml_path.display()))
        })?;
        let root_doc: toml::Table = toml::from_str(&root_raw).map_err(|e| {
            BuildError::BadEntry(format!("cannot parse {}: {e}", cargo_toml_path.display()))
        })?;
        let manifest_parent = cargo_toml_path.parent().unwrap_or(manifest_dir);
        let is_workspace = root_doc.contains_key("workspace");
        // Let Cargo select the members of a discovered workspace. A nested
        // workspace with its own declaration remains independently discoverable.
        if !is_workspace
            && workspace_dirs
                .iter()
                .any(|dir| manifest_parent.starts_with(dir))
        {
            continue;
        }
        let workspace = cargo_workspace(cargo_toml_path).map_err(BuildError::BadEntry)?;
        let workspace_root = workspace.root;
        let ws_deps = workspace.dependencies;
        if cargo_toml_path == primary {
            manifest.rust.lockfile_path = Some(workspace_root.join("Cargo.lock"));
        }
        if is_workspace {
            workspace_dirs.insert(manifest_parent.to_path_buf());
        }

        let mut member_manifests: Vec<(PathBuf, toml::Table)> = Vec::new();
        if root_doc.contains_key("package") {
            member_manifests.push((cargo_toml_path.clone(), root_doc.clone()));
        }
        if is_workspace {
            for member_toml in cargo_workspace_members(cargo_toml_path, manifest_parent)? {
                if &member_toml == cargo_toml_path {
                    continue;
                }
                let raw = std::fs::read_to_string(&member_toml).map_err(|e| {
                    BuildError::BadEntry(format!("cannot read {}: {e}", member_toml.display()))
                })?;
                let doc: toml::Table = toml::from_str(&raw).map_err(|e| {
                    BuildError::BadEntry(format!("cannot parse {}: {e}", member_toml.display()))
                })?;
                member_manifests.push((member_toml, doc));
            }
        }

        let single_package_manifest =
            member_manifests.len() == 1 && root_doc.contains_key("package");
        for (pkg_toml, pkg_doc) in &member_manifests {
            if !seen.insert(pkg_toml.canonicalize().map_err(|error| {
                BuildError::BadEntry(format!("cannot open {}: {error}", pkg_toml.display()))
            })?) {
                continue;
            }
            let Some(pkg_name) = pkg_doc
                .get("package")
                .and_then(|p| p.get("name"))
                .and_then(toml::Value::as_str)
            else {
                continue;
            };
            let pkg_dir = pkg_toml.parent().unwrap_or(manifest_parent);
            let is_lib = pkg_doc.contains_key("lib") || pkg_dir.join("src/lib.rs").is_file();
            let dep_usage = sdk_dependencies(pkg_doc, pkg_dir, &ws_deps, &workspace_root);

            let selected = if !manifest.rust.packages.is_empty() {
                let wanted = manifest.rust.packages.iter().any(|p| p == pkg_name);
                if wanted {
                    if !is_lib {
                        return Err(BuildError::BadEntry(format!(
                            "package {pkg_name:?} in {} has no library target (`[lib]` or `src/lib.rs`)",
                            pkg_toml.display()
                        )));
                    }
                    found_requested.insert(pkg_name.to_owned());
                }
                wanted
            } else {
                is_lib
                    && (dep_usage.rustler
                        || dep_usage.sdk
                        || (explicit_manifest && single_package_manifest))
            };

            if selected {
                if let Some(line) = std::fs::read_to_string(pkg_toml)
                    .ok()
                    .and_then(|text| missing_rlib_crate_type(&text))
                {
                    if manifest.rust.packages.is_empty()
                        && !(explicit_manifest && single_package_manifest)
                    {
                        eprintln!(
                            r#"dreamvm build: skipping optional Rust crate `{pkg_name}` at {}:{line}. Add "rlib" to its [lib] crate-type to link it"#,
                            pkg_toml.display()
                        );
                        continue;
                    }
                    return Err(BuildError::BadEntry(format!(
                        r#"{}:{line}: DREAM cannot link `{pkg_name}` into the executable. Set `crate-type = ["cdylib", "rlib"]` under [lib]."#,
                        pkg_toml.display()
                    )));
                }
                let rel_path = pkg_dir
                    .strip_prefix(manifest_dir)
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|_| pkg_dir.to_path_buf());
                let crate_name = pkg_doc
                    .get("lib")
                    .and_then(|lib| lib.get("name"))
                    .and_then(toml::Value::as_str)
                    .map_or_else(|| pkg_name.replace('-', "_"), str::to_owned);
                discovered.push(CrateEntry {
                    name: pkg_name.to_owned(),
                    crate_name,
                    version: None,
                    git: None,
                    path: Some(rel_path),
                    rev: None,
                    features: manifest.rust.features.clone(),
                    default_features: manifest.rust.default_features,
                    rustler_shim: dep_usage.rustler,
                    uses_dreamvm_nif: pkg_uses_versioned_dep(pkg_doc, &ws_deps, "dreamvm-nif"),
                    uses_dreamvm_core_bif: pkg_uses_versioned_dep(
                        pkg_doc,
                        &ws_deps,
                        "dreamvm-core-bif",
                    ),
                    sdk_path_deps: dep_usage.sdk_path_deps,
                });
            }
        }
    }

    for req in &manifest.rust.packages {
        if !found_requested.contains(req.as_str()) {
            return Err(BuildError::BadEntry(format!(
                "rust.packages entry {req:?} was not found in the Cargo manifests under {}",
                manifest_dir.display()
            )));
        }
    }

    manifest.native.crates = discovered;
    Ok(())
}

/// Report DREAM crates that `dreamvm mix`, `run`, and `test` load from the
/// project's other Mix packages but the executable will not contain.
fn note_unlinked_mix_crates(manifest: &BuildManifest, manifest_dir: &Path) {
    use crate::mix_graph::{MixGraph, canonical};
    let linked: BTreeSet<PathBuf> = manifest
        .native
        .crates
        .iter()
        .filter_map(|entry| entry.path.as_deref())
        .map(|path| canonical(&manifest_dir.join(path).join("Cargo.toml")))
        .collect();
    if !manifest.rust.packages.is_empty() {
        return; // The project picked its crates by name.
    }
    for spec in &manifest.beam_projects {
        let BeamProjectSection::Mix(mix) = spec else {
            continue;
        };
        let dir = manifest_dir.join(&mix.project);
        if !dir.join("mix.exs").is_file() {
            continue;
        }
        // Mix reports an unreadable project itself when the build reaches it.
        let Ok(leaves) = MixGraph::probe(
            &dir,
            &["compile".to_owned()],
            &[("MIX_ENV", mix.mix_env.as_str())],
        )
        .map_err(|error| error.reason)
        .and_then(|graph| graph.leaf_crates()) else {
            continue;
        };
        for found in leaves {
            let leaf = found.leaf;
            if leaf.uses_dream_sdk && !linked.contains(&canonical(&leaf.manifest_path)) {
                eprintln!(
                    "dreamvm build: warning: Rust crate `{name}` in {dir} is not linked into the \
                     executable\n\
                     help: add `{name} = {{ path = {path:?} }}` to the crate `[rust] manifest` names, \
                     and `use {ident} as _;` to its src/lib.rs",
                    name = leaf.package_name,
                    dir = leaf.crate_dir.display(),
                    path = leaf.crate_dir,
                    ident = leaf.crate_ident,
                );
            }
        }
    }
}

/// The manifests of the members of the Cargo workspace whose root manifest is
/// `cargo_toml`, in `workspace_dir`. Cargo itself reports them, so member
/// globs, `exclude`, and implicit path members are read as Cargo reads them.
/// A member under `workspace_dir` is spelled under it, as `cargo_toml` is.
///
/// Cargo runs in `workspace_dir`, so the workspace's own `.cargo/config.toml`
/// (a private registry, for example) applies wherever `dreamvm` was started.
fn cargo_workspace_members(
    cargo_toml: &Path,
    workspace_dir: &Path,
) -> Result<Vec<PathBuf>, BuildError> {
    let error = |e: &dyn std::fmt::Display| {
        BuildError::BadEntry(format!(
            "cannot read the Cargo workspace at {}: {e}",
            cargo_toml.display()
        ))
    };
    let manifest = std::path::absolute(cargo_toml).map_err(|e| error(&e))?;
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(&manifest)
        .current_dir(manifest.parent().unwrap_or(workspace_dir))
        .no_deps()
        .exec()
        .map_err(|e| error(&e))?;
    let canonical_dir = workspace_dir.canonicalize().ok();
    Ok(metadata
        .workspace_packages()
        .into_iter()
        .map(|package| {
            let path = package.manifest_path.clone().into_std_path_buf();
            canonical_dir
                .as_deref()
                .and_then(|dir| path.strip_prefix(dir).ok())
                .map_or_else(|| path.clone(), |rel| workspace_dir.join(rel))
        })
        .collect())
}

fn resolve_missing_application_versions(
    applications: &mut [ApplicationSection],
    manifest_dir: &Path,
) -> Result<(), BuildError> {
    for app in applications {
        if !app.version.is_empty() {
            continue;
        }
        let root = if app.path.is_absolute() {
            app.path.clone()
        } else {
            manifest_dir.join(&app.path)
        };
        let resource_path = root.join("ebin").join(format!("{}.app", app.name));
        let bytes = read_bounded_file(
            &resource_path,
            dreamvm_core_code::MAX_APP_RESOURCE_BYTES as u64,
            ".app resource limit",
        )
        .map_err(|error| {
            BuildError::BadApplication(format!("cannot read {}: {error}", resource_path.display()))
        })?;
        let resource = erly_release::app_resource::from_source_bytes(&bytes).map_err(|error| {
            BuildError::BadApplication(format!("{}: {error}", resource_path.display()))
        })?;
        match resource.vsn {
            Some(erly_release::app_resource::Vsn::Literal(vsn))
                if valid_application_identity(&vsn) =>
            {
                app.version = vsn;
            }
            _ => {
                return Err(BuildError::BadApplication(format!(
                    "{} must declare a valid literal {{vsn, ...}}",
                    resource_path.display()
                )));
            }
        }
    }
    Ok(())
}

fn valid_application_identity(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && value != "."
        && value != ".."
}

// ---------------------------------------------------------------------------
// panic=abort refusal
// ---------------------------------------------------------------------------

/// A compiler flag and the place it was configured.
pub(crate) type RustFlag = (&'static str, String);

/// The rustc flags Cargo will see for a build: the environment's (Cargo reads
/// `CARGO_ENCODED_RUSTFLAGS`, else `RUSTFLAGS`, else `CARGO_BUILD_RUSTFLAGS`,
/// and only the first one present) followed by the manifest's `rust.rustflags`. Each manifest
/// entry is one compiler argument, as in a Cargo configuration array, so `link-arg=/a b/c.ld`
/// keeps its space. Flags from Cargo configuration files are not visible here.
pub(crate) fn effective_rustflags(manifest_flags: &[String]) -> Vec<RustFlag> {
    let words = |source: &'static str, text: &str, separator: fn(char) -> bool| {
        text.split(separator)
            .filter(|word| !word.is_empty())
            .map(|word| (source, word.to_owned()))
            .collect::<Vec<_>>()
    };
    let env = |name: &str| std::env::var(name).ok();
    let mut flags = if let Some(encoded) = env("CARGO_ENCODED_RUSTFLAGS") {
        words("CARGO_ENCODED_RUSTFLAGS", &encoded, |c| c == '\u{1f}')
    } else if let Some(plain) = env("RUSTFLAGS") {
        words("RUSTFLAGS", &plain, char::is_whitespace)
    } else if let Some(plain) = env("CARGO_BUILD_RUSTFLAGS") {
        words("CARGO_BUILD_RUSTFLAGS", &plain, char::is_whitespace)
    } else {
        Vec::new()
    };
    flags.extend(
        manifest_flags
            .iter()
            .filter(|entry| !entry.trim().is_empty())
            .map(|entry| ("rust.rustflags in dreamvm.toml", entry.clone())),
    );
    flags
}

pub(crate) fn apply_cargo_selection(
    command: &mut std::process::Command,
    profile: &str,
    features: &[String],
    default_features: bool,
) {
    match profile {
        "release" => {
            command.arg("--release");
        }
        "dev" => {}
        custom => {
            command.args(["--profile", custom]);
        }
    }
    if !features.is_empty() {
        command.arg("--features").arg(features.join(","));
    }
    if !default_features {
        command.arg("--no-default-features");
    }
}

/// Make `command`'s Cargo see exactly `effective_rustflags(manifest_flags)`.
/// Nothing is set when the manifest adds no flags, leaving Cargo's own lookup.
pub(crate) fn apply_manifest_rustflags(
    command: &mut std::process::Command,
    manifest_flags: &[String],
) {
    if manifest_flags.iter().any(|flag| !flag.trim().is_empty()) {
        let encoded: Vec<String> = effective_rustflags(manifest_flags)
            .into_iter()
            .map(|(_, word)| word)
            .collect();
        command.env("CARGO_ENCODED_RUSTFLAGS", encoded.join("\u{1f}"));
    }
}

/// Refuse rustflags that end up selecting `panic = "abort"`.
///
/// The generated `Cargo.toml` pins `panic = "unwind"` in its release profile,
/// but a `-C panic=abort` in the compiler flags overrides the profile. As in
/// rustc, the last `panic` codegen option wins, so a later `-C panic=unwind`
/// clears an earlier abort; the error names the source of the winning flag.
pub(crate) fn refuse_panic_abort(flags: &[RustFlag]) -> Result<(), BuildError> {
    let mut words = flags.iter();
    let mut winner = None;
    while let Some((source, word)) = words.next() {
        let option = match word.as_str() {
            "-C" | "--codegen" => words.next().map(|(_, value)| value.as_str()),
            _ => word
                .strip_prefix("--codegen=")
                .or_else(|| word.strip_prefix("-C")),
        };
        if let Some(value) = option.and_then(|o| o.strip_prefix("panic=")) {
            winner = Some((*source, value.trim_matches('"')));
        }
    }
    match winner {
        Some((source, "abort")) => Err(BuildError::PanicAbort(source.to_owned())),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Hashing
// ---------------------------------------------------------------------------

/// Lowercase-hex SHA-256 of `bytes` -- the manifest / lockfile provenance
/// stamp.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(Sha256::digest(bytes))
}

/// Lowercase hex of a digest.
fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;

    let digest = digest.as_ref();
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        // `write!` into the buffer; `push_str(&format!(..))` allocated a
        // throwaway `String` per byte.
        let _ = write!(output, "{byte:02x}");
    }
    output
}

// ---------------------------------------------------------------------------
// Code generation (pure -- the golden-test surface)
// ---------------------------------------------------------------------------

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

/// The `dreamvm-runner` version the generated crate pins (`=X.Y.Z` lockstep).
fn runner_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Returns `true` when `features` enables `dreamvm-runner`'s `beam-std` entrypoint surface.
fn runner_includes_beam_std(features: &[String]) -> bool {
    features
        .iter()
        .any(|f| matches!(f.as_str(), "beam-std" | "mobile-aot" | "server"))
}

/// The frozen-atom table carried by the embedded bundle, if this build embeds
/// one. A standalone AOT build decodes it, and a table that does not decode
/// fails the build rather than silently rebuilding it.
fn embedded_frozen_seed() -> Option<&'static [u8]> {
    #[cfg(feature = "embedded-otp")]
    {
        dreamvm_embedded_bundles::embedded_frozen_atoms_bytes()
    }
    #[cfg(not(feature = "embedded-otp"))]
    {
        None
    }
}

/// The members of `dreamvm-runner`'s `server` preset that remain when the JIT
/// is excluded. Keep in step with the `server` feature in the runner manifest.
const SERVER_PRESET_WITHOUT_JIT: [&str; 11] = [
    "beam-std",
    "aot",
    "fiber",
    "ports",
    "tls",
    "password",
    "zstd",
    "os-mon",
    "rustler-compat",
    "distribution",
    "grains",
];

/// Allocator features of `dreamvm-runner`; `[build].allocator` is their only owner.
const ALLOCATOR_FEATURES: [&str; 2] = ["alloc-jemalloc", "alloc-mimalloc"];

/// The Cargo features enabled on `dreamvm-runner` for the generated executable.
pub(super) fn generated_runner_features(manifest: &BuildManifest) -> Vec<String> {
    let mut features = if manifest.runtime.profile == ManifestRuntimeProfile::None
        && !manifest.build.runtime_features_explicit
    {
        vec!["actors".to_owned(), "fiber".to_owned()]
    } else {
        manifest.build.runtime_features.clone()
    };

    let push_unique = |list: &mut Vec<String>, item: &str| {
        if !list.iter().any(|existing| existing == item) {
            list.push(item.to_owned());
        }
    };

    if manifest.build.codegen != BuildCodegen::Jit && runner_includes_beam_std(&features) {
        push_unique(&mut features, "aot");
    }
    if manifest.build.codegen == BuildCodegen::AotOnly {
        // The `server` preset enables `jit`; spell out what it enables without it.
        if features.iter().any(|f| f == "server") {
            features.retain(|f| f != "server");
            for member in SERVER_PRESET_WITHOUT_JIT {
                push_unique(&mut features, member);
            }
        }
        features.retain(|f| f != "jit");
    }

    match manifest.build.allocator {
        BuildAllocator::Jemalloc => push_unique(&mut features, "alloc-jemalloc"),
        BuildAllocator::Mimalloc => push_unique(&mut features, "alloc-mimalloc"),
        BuildAllocator::System => {}
    }
    push_unique(&mut features, "cli");
    push_unique(&mut features, "global-allocator");

    match manifest.runtime.profile {
        ManifestRuntimeProfile::None | ManifestRuntimeProfile::Minimal => {}
        ManifestRuntimeProfile::Otp => push_unique(&mut features, "embedded-otp"),
        ManifestRuntimeProfile::Elixir => {
            push_unique(&mut features, "embedded-otp");
            push_unique(&mut features, "embedded-elixir");
        }
    }

    if cfg!(feature = "test-observability") {
        push_unique(&mut features, "test-observability");
    }

    features
}

/// The `dreamvm-runner` dependency line emitted in the generated `Cargo.toml`.
/// A TOML string naming `source_root/crates/<name>`.
fn source_crate_path(source_root: &Path, name: &str) -> String {
    toml_string(&source_root.join("crates").join(name).display().to_string())
}

fn runner_dep_line(manifest: &BuildManifest, source_root: &Path) -> String {
    let features = generated_runner_features(manifest)
        .iter()
        .map(|feature| toml_string(feature))
        .collect::<Vec<_>>()
        .join(", ");
    let runner_path = source_crate_path(source_root, "dreamvm-runner");
    format!(
        "dreamvm-runner = {{ version = \"={}\", path = {runner_path}, default-features = false, features = [{features}] }}\n",
        runner_version(),
    )
}

fn sdk_crate_patch(crate_name: &str, subdir: &str, source_root: &Path) -> String {
    let crate_path = source_crate_path(source_root, subdir);
    format!(
        "{crate_name} = {{ version = \"={}\", path = {crate_path} }}\n",
        runner_version()
    )
}

/// The `[patch.crates-io]` line that redirects `rustler` to DREAM's drop-in
/// shim, injected when a native crate sets `rustler_shim = true`.
///
/// No version is written here: the shim's own crate version (the Rustler
/// release it mirrors) must already satisfy the consuming crate's `rustler`
/// requirement for the patch to bind, exactly like a normal Cargo patch.
fn rustler_shim_patch(source_root: &Path) -> String {
    let shim_path = source_crate_path(source_root, "dreamvm-rustler-shim");
    format!("rustler = {{ path = {shim_path} }}\n")
}

static EMBEDDED_SOURCE_ZIP: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_source.zip"));

fn embedded_source_sha256(archive_bytes: &[u8]) -> String {
    if std::ptr::eq(archive_bytes, EMBEDDED_SOURCE_ZIP) {
        static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        return DIGEST.get_or_init(|| sha256_hex(archive_bytes)).clone();
    }
    sha256_hex(archive_bytes)
}

pub(crate) fn has_embedded_source() -> bool {
    !EMBEDDED_SOURCE_ZIP.is_empty()
}

pub(crate) fn materialize_runtime_source(crate_dir: &Path) -> Result<(), String> {
    materialize_runtime_source_from(crate_dir, EMBEDDED_SOURCE_ZIP)
}

fn decode_source_archive(
    archive_bytes: &[u8],
) -> Result<std::collections::BTreeMap<PathBuf, Vec<u8>>, String> {
    if archive_bytes.is_empty() {
        return Err(
            "this dreamvm executable was built without the `embedded-source` feature; install a distribution build that includes project-generation sources"
                .to_string(),
        );
    }
    let cursor = std::io::Cursor::new(archive_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|error| format!("invalid embedded source archive: {error}"))?;
    let mut files = std::collections::BTreeMap::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("cannot read embedded source entry {index}: {error}"))?;
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| format!("unsafe path in embedded source archive: {}", entry.name()))?
            .to_path_buf();
        if entry.is_dir() {
            continue;
        }
        if relative == Path::new(".bundle-sha256") {
            return Err(
                "embedded source archive contains reserved path .bundle-sha256".to_string(),
            );
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        std::io::Read::read_to_end(&mut entry, &mut bytes).map_err(|error| {
            format!(
                "cannot read embedded source entry {}: {error}",
                relative.display()
            )
        })?;
        if files.insert(relative.clone(), bytes).is_some() {
            return Err(format!(
                "embedded source archive contains duplicate path {}",
                relative.display()
            ));
        }
    }
    Ok(files)
}

fn materialize_runtime_source_from(crate_dir: &Path, archive_bytes: &[u8]) -> Result<(), String> {
    let files = decode_source_archive(archive_bytes)?;
    let source_dir = crate_dir.join(".dreamvm/source");
    let archive_hash = embedded_source_sha256(archive_bytes);
    let hash_marker = source_dir.join(".bundle-sha256");
    ensure_generated_subdirectory(crate_dir, &[".dreamvm", "source"]).map_err(|error| {
        format!(
            "cannot create bundled source directory {}: {error}",
            source_dir.display()
        )
    })?;

    // The marker vouches for a complete generation, so it goes before the tree
    // is touched: a refresh that fails part-way leaves no marker behind.
    match std::fs::remove_file(&hash_marker) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("cannot remove {}: {error}", hash_marker.display()));
        }
    }
    let expected: std::collections::BTreeSet<_> = files.keys().cloned().collect();
    prune_generated_source_tree(&source_dir, &source_dir, &expected)?;
    for (relative, bytes) in files {
        let output = source_dir.join(relative);
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        write_bytes_if_changed(&output, &bytes)
            .map(|_| ())
            .map_err(|error| format!("cannot extract {}: {error}", output.display()))?;
    }
    write_bytes_if_changed(&hash_marker, format!("{archive_hash}\n").as_bytes())
        .map(|_| ())
        .map_err(|error| format!("cannot write {}: {error}", hash_marker.display()))?;
    Ok(())
}

/// Whether `dir` carries the completion marker of the bundle with `archive_hash`.
///
/// Only a regular file is read: opening a FIFO or device in its place would
/// block the build.
fn cached_marker_matches(dir: &Path, archive_hash: &str) -> bool {
    let marker = dir.join(".bundle-sha256");
    std::fs::metadata(&marker).is_ok_and(|meta| meta.is_file())
        && std::fs::read_to_string(&marker).is_ok_and(|text| text.trim() == archive_hash)
}

/// Materialize the embedded source bundle once under `<scratch_root>/sources/<sha256>/`
/// so temporary `dreamvm build` invocations share stable path-dependency coordinates
/// and avoid re-extracting ~11 MB of workspace sources on every build.
///
/// Callers hold the scratch root's build lock, so a directory seen here is not
/// one another build is publishing.
fn materialize_cached_runtime_source(
    scratch_root: &Path,
    archive_bytes: &[u8],
) -> Result<(PathBuf, String), String> {
    if archive_bytes.is_empty() {
        return Err(
            "this dreamvm executable was built without the `embedded-source` feature; install a distribution build that includes project-generation sources"
                .to_string(),
        );
    }
    let archive_hash = embedded_source_sha256(archive_bytes);
    let sources_root = scratch_root.join("sources");
    let cached_dir = sources_root.join(&archive_hash);
    if cached_marker_matches(&cached_dir, &archive_hash) {
        return Ok((cached_dir, archive_hash));
    }

    let files = decode_source_archive(archive_bytes)?;
    if cached_dir.exists() {
        // Present without its own marker: an interrupted or foreign tree.
        remove_generated_entry(&cached_dir)
            .map_err(|error| format!("cannot remove stale {}: {error}", cached_dir.display()))?;
    }
    std::fs::create_dir_all(&sources_root)
        .map_err(|error| format!("cannot create {}: {error}", sources_root.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".source-staging-")
        .tempdir_in(&sources_root)
        .map_err(|error| {
            format!(
                "cannot stage bundled sources in {}: {error}",
                sources_root.display()
            )
        })?;
    for (relative, bytes) in files {
        let output = staging.path().join(relative);
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        std::fs::write(&output, &bytes)
            .map_err(|error| format!("cannot extract {}: {error}", output.display()))?;
    }
    std::fs::write(
        staging.path().join(".bundle-sha256"),
        format!("{archive_hash}\n"),
    )
    .map_err(|error| format!("cannot write source bundle marker: {error}"))?;

    match std::fs::rename(staging.path(), &cached_dir) {
        Ok(()) => {
            let _ = staging.keep();
            Ok((cached_dir, archive_hash))
        }
        Err(_) if cached_marker_matches(&cached_dir, &archive_hash) => {
            Ok((cached_dir, archive_hash))
        }
        Err(error) => Err(format!(
            "cannot publish cached source bundle {}: {error}",
            cached_dir.display()
        )),
    }
}

fn prune_generated_source_tree(
    source_dir: &Path,
    directory: &Path,
    expected: &std::collections::BTreeSet<PathBuf>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(directory).map_err(|error| {
        format!(
            "cannot inspect bundled source directory {}: {error}",
            directory.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot inspect bundled source directory {}: {error}",
                directory.display()
            )
        })?;
        let path = entry.path();
        let relative = path
            .strip_prefix(source_dir)
            .expect("bundled source entry is below its root");
        if relative == Path::new(".bundle-sha256") {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
        if file_type.is_dir() {
            prune_generated_source_tree(source_dir, &path, expected)?;
            if std::fs::read_dir(&path)
                .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?
                .next()
                .is_none()
            {
                remove_generated_entry(&path)
                    .map_err(|error| format!("cannot remove stale {}: {error}", path.display()))?;
            }
        } else if !expected.contains(relative) {
            remove_generated_entry(&path)
                .map_err(|error| format!("cannot remove stale {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

fn materialize_runtime_archives(
    crate_dir: &Path,
    profile: ManifestRuntimeProfile,
) -> Result<MaterializedRuntimeArchives, String> {
    materialize_runtime_archives_from(
        crate_dir,
        profile,
        dreamvm_runner::embedded_otp_zip(),
        dreamvm_runner::embedded_elixir_zip(),
    )
}

/// Writes the selected runtime's carried archives into the generated crate's
/// `.dreamvm/runtime`, named by content, and points Cargo at them by paths
/// relative to the crate. Earlier archives stay until
/// [`prune_runtime_archives`] runs after the Cargo configuration names the new
/// ones, so a failed build leaves the previous configuration usable.
fn materialize_runtime_archives_from(
    crate_dir: &Path,
    profile: ManifestRuntimeProfile,
    otp_archive: Option<&[u8]>,
    elixir_archive: Option<&[u8]>,
) -> Result<MaterializedRuntimeArchives, String> {
    let selected = selected_runtime_archives(profile, otp_archive, elixir_archive)?;
    if selected.is_empty() {
        return Ok(MaterializedRuntimeArchives::default());
    }
    let runtime_dir = crate_dir.join(".dreamvm/runtime");
    ensure_generated_subdirectory(crate_dir, &[".dreamvm", "runtime"]).map_err(|error| {
        format!(
            "cannot create generated runtime directory {}: {error}",
            runtime_dir.display()
        )
    })?;
    publish_runtime_archives(&runtime_dir, &selected, |file| {
        Ok(format!(
            "{}, relative = true",
            toml_string(&format!(".dreamvm/runtime/{file}"))
        ))
    })
}

/// One carried runtime archive a build embeds.
struct SelectedArchive<'a> {
    /// File name prefix: `otp` or `elixir`.
    prefix: &'static str,
    /// The Cargo `[env]` variable that names the file for the runner's build.
    var: &'static str,
    bytes: &'a [u8],
}

/// The archives a runtime profile embeds, after checking that this
/// executable carries all of them.
fn selected_runtime_archives<'a>(
    profile: ManifestRuntimeProfile,
    otp_archive: Option<&'a [u8]>,
    elixir_archive: Option<&'a [u8]>,
) -> Result<Vec<SelectedArchive<'a>>, String> {
    let otp = || {
        carried_archive(otp_archive, "OTP", "embedded-otp").map(|bytes| SelectedArchive {
            prefix: "otp",
            var: "DREAMVM_EMBED_OTP_ARCHIVE",
            bytes,
        })
    };
    Ok(match profile {
        ManifestRuntimeProfile::None | ManifestRuntimeProfile::Minimal => Vec::new(),
        ManifestRuntimeProfile::Otp => vec![otp()?],
        ManifestRuntimeProfile::Elixir => vec![
            otp()?,
            carried_archive(elixir_archive, "Elixir", "embedded-elixir").map(|bytes| {
                SelectedArchive {
                    prefix: "elixir",
                    var: "DREAMVM_EMBED_ELIXIR_ARCHIVE",
                    bytes,
                }
            })?,
        ],
    })
}

/// Publishes each selected archive as `<prefix>-<sha256>.zip` in `dir` and
/// records the Cargo `[env]` entry naming it, whose value `config_value`
/// renders from the file name.
fn publish_runtime_archives(
    dir: &Path,
    selected: &[SelectedArchive<'_>],
    config_value: impl Fn(&str) -> Result<String, String>,
) -> Result<MaterializedRuntimeArchives, String> {
    let mut provenance = MaterializedRuntimeArchives::default();
    for SelectedArchive { prefix, var, bytes } in selected {
        let (path, sha256) = write_cached_archive(dir, prefix, bytes)?;
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        provenance.cargo_env.push_str(&format!(
            "{var} = {{ value = {}, force = true }}\n",
            config_value(file)?
        ));
        if *prefix == "otp" {
            provenance.otp_sha256 = Some(sha256);
        } else {
            provenance.elixir_sha256 = Some(sha256);
        }
    }
    Ok(provenance)
}

/// Removes every file in the generated crate's `.dreamvm/runtime` that
/// `archives` does not name, once the Cargo configuration names `archives`.
fn prune_runtime_archives(
    crate_dir: &Path,
    archives: &MaterializedRuntimeArchives,
) -> Result<(), String> {
    let runtime_dir = crate_dir.join(".dreamvm/runtime");
    let entries = match std::fs::read_dir(&runtime_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "cannot read generated runtime directory {}: {error}",
                runtime_dir.display()
            ));
        }
    };
    let current = archives.file_names();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("cannot read {}: {error}", runtime_dir.display()))?
            .path();
        let name = path.file_name().and_then(|name| name.to_str());
        if name.is_some_and(|name| current.iter().any(|file| file == name)) {
            continue;
        }
        remove_generated_entry(&path).map_err(|error| {
            format!(
                "cannot remove stale generated runtime archive {}: {error}",
                path.display()
            )
        })?;
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MaterializedRuntimeArchives {
    otp_sha256: Option<String>,
    elixir_sha256: Option<String>,
    /// `[env]` entries that point the runner's build script at the archives.
    cargo_env: String,
}

impl MaterializedRuntimeArchives {
    /// The content-addressed file names of these archives.
    fn file_names(&self) -> Vec<String> {
        let otp = self.otp_sha256.iter().map(|sha| format!("otp-{sha}.zip"));
        let elixir = self
            .elixir_sha256
            .iter()
            .map(|sha| format!("elixir-{sha}.zip"));
        otp.chain(elixir).collect()
    }
}

/// Writes the generated crate's `.cargo/config.toml`: where the runtime
/// archives are, and the same SDK patches as its `Cargo.toml`.
///
/// Cargo prefers a configuration patch over a manifest patch, and the
/// configuration nearest the working directory over its parents'. Repeating
/// the patches here keeps a project's own `.cargo/config.toml` from
/// redirecting the SDK when the generated crate sits inside that project, as
/// with `--eject build/dreamvm`.
fn write_generated_cargo_config(
    crate_dir: &Path,
    archives: &MaterializedRuntimeArchives,
    sdk_patches: &str,
    generation: &mut GenerationBackup,
) -> Result<(), String> {
    let cargo_dir = crate_dir.join(".cargo");
    ensure_generated_subdirectory(crate_dir, &[".cargo"]).map_err(|error| {
        format!(
            "cannot create generated Cargo configuration directory {}: {error}",
            cargo_dir.display()
        )
    })?;
    let config = format!(
        "# GENERATED by `dreamvm build`. Do not edit.\n[env]\n{}{sdk_patches}",
        archives.cargo_env
    );
    generation
        .replace(&cargo_dir.join("config.toml"), config.as_bytes())
        .map_err(|error| {
            format!(
                "cannot write generated Cargo configuration {}: {error}",
                cargo_dir.join("config.toml").display()
            )
        })
}

/// The carried runtime archive `bytes`, or why this executable cannot build
/// the selected `[project] runtime`. Every archive a runtime needs is checked
/// before any is written.
fn carried_archive<'a>(
    bytes: Option<&'a [u8]>,
    runtime_name: &str,
    feature: &str,
) -> Result<&'a [u8], String> {
    bytes.ok_or_else(|| {
        format!(
            "[project] runtime needs {runtime_name}, but this distribution executable was built without `{feature}`; use a DREAM distribution that carries that [project] runtime"
        )
    })
}

fn materialize_cached_runtime_archives(
    scratch_root: &Path,
    profile: ManifestRuntimeProfile,
) -> Result<MaterializedRuntimeArchives, String> {
    materialize_cached_runtime_archives_from(
        scratch_root,
        profile,
        dreamvm_runner::embedded_otp_zip(),
        dreamvm_runner::embedded_elixir_zip(),
    )
}

/// Writes the selected runtime's carried archives into the shared
/// `<scratch>/runtimes` cache, named by content, and points Cargo at them by
/// absolute path so every scratch workspace reuses them.
fn materialize_cached_runtime_archives_from(
    scratch_root: &Path,
    profile: ManifestRuntimeProfile,
    otp_archive: Option<&[u8]>,
    elixir_archive: Option<&[u8]>,
) -> Result<MaterializedRuntimeArchives, String> {
    let selected = selected_runtime_archives(profile, otp_archive, elixir_archive)?;
    let runtimes_dir = scratch_root.join("runtimes");
    publish_runtime_archives(&runtimes_dir, &selected, |file| {
        // Cargo reads this path from TOML, which holds only Unicode text.
        let path = runtimes_dir.join(file);
        let value = path.to_str().ok_or_else(|| {
            format!(
                "the build scratch directory {} is not valid UTF-8, which Cargo configuration cannot name; choose another with --scratch-dir or DREAMVM_BUILD_SCRATCH_DIR",
                scratch_root.display()
            )
        })?;
        Ok(toml_string(value))
    })
}

/// Publishes `bytes` as `<prefix>-<sha256>.zip` in `runtimes_dir`. A file
/// already there is reused only when it is a regular file holding exactly
/// `bytes`; anything else at that name is replaced.
fn write_cached_archive(
    runtimes_dir: &Path,
    prefix: &str,
    bytes: &[u8],
) -> Result<(PathBuf, String), String> {
    let sha256 = sha256_hex(bytes);
    let target = runtimes_dir.join(format!("{prefix}-{sha256}.zip"));
    // The type and length come first, so a FIFO or an oversized stale file is
    // never opened or read in full.
    let holds_bytes = |path: &Path| {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
            && std::fs::read(path).is_ok_and(|cached| cached == bytes)
    };
    if holds_bytes(&target) {
        return Ok((target, sha256));
    }
    std::fs::create_dir_all(runtimes_dir).map_err(|error| {
        format!(
            "cannot create cached runtime directory {}: {error}",
            runtimes_dir.display()
        )
    })?;
    let mut staged = tempfile::NamedTempFile::new_in(runtimes_dir).map_err(|error| {
        format!(
            "cannot stage cached runtime archive in {}: {error}",
            runtimes_dir.display()
        )
    })?;
    std::io::Write::write_all(&mut staged, bytes).map_err(|error| {
        format!(
            "cannot write staged runtime archive {}: {error}",
            target.display()
        )
    })?;
    match staged.persist(&target) {
        Ok(_) => Ok((target, sha256)),
        // A concurrent build may have published the same archive first.
        Err(_) if holds_bytes(&target) => Ok((target, sha256)),
        Err(error) => Err(format!(
            "cannot publish cached runtime archive {}: {}",
            target.display(),
            error.error
        )),
    }
}

/// [`generate_cargo_toml_with_source_root`] over the default extracted source.
#[cfg(test)]
fn generate_cargo_toml(
    manifest: &BuildManifest,
    manifest_dir: &Path,
    generated_dir: &Path,
) -> String {
    generate_cargo_toml_with_source_root(
        manifest,
        manifest_dir,
        generated_dir,
        Path::new(DEFAULT_SOURCE_ROOT),
    )
}

/// Generate the `Cargo.toml` for the thin assembled runner crate, resolving
/// DREAM crates from `source_root`.
///
/// Pins `dreamvm-runner` to an exact `=X.Y.Z` (ABI lockstep with the generator),
/// links discovered native crates, and pins `panic = "unwind"` in the release
/// profile so a workspace-inherited abort cannot apply.
fn generate_cargo_toml_with_source_root(
    manifest: &BuildManifest,
    manifest_dir: &Path,
    generated_dir: &Path,
    source_root: &Path,
) -> String {
    let mut deps = runner_dep_line(manifest, source_root);
    for entry in &manifest.native.crates {
        deps.push_str(&format!(
            "{} = {}\n",
            entry.name,
            entry.cargo_dep_value(manifest_dir, generated_dir, source_root)
        ));
    }
    let facade_patch = sdk_patches(manifest, manifest_dir, source_root);
    let strip_line = match manifest.build.strip {
        Some(true) => "strip = \"symbols\"\n",
        Some(false) => "strip = false\n",
        None => "",
    };
    format!(
        "# GENERATED by `dreamvm build`. Do not edit.\n\
         # Regenerate from dreamvm.toml.\n\
         [workspace]\n\
         exclude = [\".dreamvm/source/dreamvm\"]\n\
         \n\
         [package]\n\
         name = \"dreamvm-assembled\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\
         publish = false\n\
         build = \"build.rs\"\n\
         \n\
         [[bin]]\n\
         name = \"dreamvm\"\n\
         path = \"src/main.rs\"\n\
         \n\
         [dependencies]\n\
         {deps}\n\
         {facade_patch}\n\
         # The native panic contract rides unwinding; pinned explicitly so a\n\
         # workspace-inherited `panic = \"abort\"` cannot apply.\n\
         [profile.release]\n\
         panic = \"unwind\"\n\
         lto = \"thin\"\n\
         {strip_line}"
    )
}

fn pkg_uses_versioned_dep(pkg_doc: &toml::Table, ws_deps: &toml::Table, target_pkg: &str) -> bool {
    let mut tables = Vec::new();
    if let Some(deps) = pkg_doc.get("dependencies").and_then(toml::Value::as_table) {
        tables.push(deps);
    }
    if let Some(targets) = pkg_doc.get("target").and_then(toml::Value::as_table) {
        for target_cfg in targets.values().filter_map(toml::Value::as_table) {
            if let Some(deps) = target_cfg
                .get("dependencies")
                .and_then(toml::Value::as_table)
            {
                tables.push(deps);
            }
        }
    }
    for deps in tables {
        for (key, val) in deps {
            let mut actual_pkg = key.as_str();
            let mut has_path = false;
            if let Some(tbl) = val.as_table() {
                if let Some(p) = tbl.get("package").and_then(toml::Value::as_str) {
                    actual_pkg = p;
                } else if tbl.get("workspace").and_then(toml::Value::as_bool) == Some(true)
                    && let Some(ws_tbl) = ws_deps.get(key).and_then(toml::Value::as_table)
                {
                    if let Some(p) = ws_tbl.get("package").and_then(toml::Value::as_str) {
                        actual_pkg = p;
                    }
                    if ws_tbl.get("path").and_then(toml::Value::as_str).is_some() {
                        has_path = true;
                    }
                }
                if tbl.get("path").and_then(toml::Value::as_str).is_some() {
                    has_path = true;
                }
            }
            if actual_pkg == target_pkg && !has_path {
                return true;
            }
        }
    }
    false
}

/// The `[patch.crates-io]` table that resolves the SDK crates (and the
/// `rustler` shim) external native crates ask for from `source_root`, or an
/// empty string when none needs one.
fn sdk_patches(manifest: &BuildManifest, manifest_dir: &Path, source_root: &Path) -> String {
    // A native crate can reach the facade through an ecosystem dependency.
    let needs_dreamvm_patch = manifest
        .native
        .crates
        .iter()
        .any(|entry| is_external_entry(entry, manifest_dir));
    let needs_nif_patch = manifest
        .native
        .crates
        .iter()
        .any(|e| e.uses_dreamvm_nif && is_external_entry(e, manifest_dir));
    let needs_core_bif_patch = manifest
        .native
        .crates
        .iter()
        .any(|e| e.uses_dreamvm_core_bif && is_external_entry(e, manifest_dir));
    let needs_rustler_patch = manifest
        .native
        .crates
        .iter()
        .any(|entry| entry.rustler_shim);
    let mut patch_body = String::new();
    if needs_dreamvm_patch {
        patch_body.push_str(&sdk_crate_patch("dreamvm", "dreamvm", source_root));
    }
    if needs_nif_patch {
        patch_body.push_str(&sdk_crate_patch("dreamvm-nif", "dreamvm-nif", source_root));
    }
    if needs_core_bif_patch {
        patch_body.push_str(&sdk_crate_patch(
            "dreamvm-core-bif",
            "dreamvm-core-bif",
            source_root,
        ));
    }
    if needs_rustler_patch {
        patch_body.push_str(&rustler_shim_patch(source_root));
    }
    if patch_body.is_empty() {
        String::new()
    } else {
        format!(
            "# Until DREAM's crates are published, external native crates resolve\n\
             # public SDK packages (and the `rustler` shim) from the same\n\
             # compilation bundle as `dreamvm-runner`.\n\
             [patch.crates-io]\n\
             {patch_body}"
        )
    }
}

/// Whether `entry` lives outside this executable's own DREAM workspace, so the
/// generated crate links it as written rather than through the source bundle.
fn is_external_entry(entry: &CrateEntry, manifest_dir: &Path) -> bool {
    match &entry.path {
        Some(path) => dream_workspace_relative(&manifest_dir.join(path)).is_none(),
        None => true,
    }
}

/// The DREAM checkout ([`in_checkout`]) that a native crate's SDK `path`
/// dependency points into, which the generated crate must then build against.
///
/// A runner from the bundled source would put a second copy of every SDK
/// crate into the same graph. Only the checkout this executable was built
/// from qualifies, because the generated code targets that runner.
fn sdk_path_workspace(
    manifest: &BuildManifest,
    manifest_dir: &Path,
) -> Result<Option<PathBuf>, BuildError> {
    let own = own_dream_workspace();
    let mut workspace = None;
    for entry in manifest
        .native
        .crates
        .iter()
        .filter(|entry| is_external_entry(entry, manifest_dir))
    {
        for path in &entry.sdk_path_deps {
            if !own
                .as_deref()
                .is_some_and(|checkout| in_checkout(path, checkout))
            {
                return Err(BuildError::BadEntry(foreign_sdk_path_message(
                    &entry.name,
                    path,
                )));
            }
            workspace.clone_from(&own);
        }
    }
    Ok(workspace)
}

fn generate_static_build_rs() -> &'static str {
    "//! GENERATED by `dreamvm build`. Regenerate from dreamvm.toml.\nfn main() {}\n"
}

/// Generate `src/main.rs` for the thin assembled runner crate: the
/// `use <crate> as _;` link lines, the `register_build_info` stamp, and the
/// delegation to `dreamvm_runner`.
pub(crate) fn generate_main_rs(
    manifest: &BuildManifest,
    rust_target: &str,
    manifest_sha256: &str,
    lockfile_sha256: &str,
    runtime_archives: &MaterializedRuntimeArchives,
    application_provenance: &[dreamvm_resources::ApplicationBuildInfo],
    application_bundle_sha256: Option<&str>,
) -> String {
    let has_beam_std = runner_includes_beam_std(&generated_runner_features(manifest));
    let has_aot_module = aot::manifest_emits_aot_module(manifest, has_beam_std, rust_target);

    let mut uses = String::new();
    if manifest.runtime.snapshot {
        uses.push_str("mod boot_snapshot;\n");
    }
    if has_aot_module {
        uses.push_str("mod aot_modules;\n");
    }
    for entry in &manifest.native.crates {
        uses.push_str(&format!("use {} as _;\n", entry.crate_name));
    }

    let mut natives = String::new();
    for entry in &manifest.native.crates {
        natives.push_str(&format!(
            "        dreamvm_runner::NativeCrate {{ name: {:?}.to_string(), source: {:?}.to_string(), rustler_shim: {} }},\n",
            entry.name,
            entry.source_label(),
            entry.rustler_shim,
        ));
    }

    let run_call = if !has_beam_std {
        "    dreamvm_runner::run_assembled()".to_string()
    } else {
        let applications = if manifest.applications.is_empty() {
            "    let applications = dreamvm_runner::ApplicationBundle::empty()".to_string()
        } else {
            let mut source =
                "    let applications = dreamvm_runner::ApplicationBundle::new([\n".to_string();
            for application in &manifest.applications {
                let archive = format!("{}-{}.zip", application.name, application.version);
                source.push_str(&format!(
                    "        dreamvm_runner::EmbeddedApplication::from_zip_bytes({:?}, {:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), {:?}))).expect(\"generated application payload must be valid\"),\n",
                    application.name,
                    application.version,
                    format!("/.dreamvm/applications/{archive}")
                ));
            }
            source.push_str("    ]).expect(\"generated application identities must be unique\")");
            source
        };
        let profile = match manifest.runtime.profile {
            ManifestRuntimeProfile::None | ManifestRuntimeProfile::Minimal => "Minimal",
            ManifestRuntimeProfile::Otp => "Otp",
            ManifestRuntimeProfile::Elixir => "Elixir",
        };
        let aot_reg = if has_aot_module {
            "    dreamvm_runner::register_static_aot_modules(aot_modules::STATIC_AOT_SPECS);\n    if let Some(bytes) = aot_modules::AOT_FROZEN_ATOMS_BYTES {\n        dreamvm_runner::register_static_aot_frozen_atoms(bytes);\n    }\n"
        } else {
            ""
        };
        let entry_fn = if manifest.runtime.snapshot {
            "dreamvm_runner::run_with_snapshot(bundle, &boot_snapshot::BOOT_SNAPSHOT)"
        } else {
            "dreamvm_runner::run_with_bundle(bundle)"
        };
        let entry_reg = if manifest.project.entry.is_some()
            || !manifest.project.start_apps.is_empty()
        {
            format!(
                "    dreamvm_runner::register_project_entry(dreamvm_runner::EmbeddedProjectEntry {{ entry: {:?}, start_apps: &{:?} }});\n",
                manifest.project.entry.as_deref(),
                manifest.project.start_apps,
            )
        } else {
            String::new()
        };
        format!(
            "{aot_reg}{entry_reg}{applications};\n    let bundle = dreamvm_runner::compiled_runtime_bundle(\n        dreamvm_runner::RuntimeProfile::{profile},\n        applications,\n    ).expect(\"generated runtime profile must match compiled archives\");\n    {entry_fn}"
        )
    };
    let application_bundle_sha256 = match application_bundle_sha256 {
        Some(digest) => format!("Some({digest:?}.to_string())"),
        None => "None".to_string(),
    };
    let otp_archive_sha256 = option_string(runtime_archives.otp_sha256.as_deref());
    let elixir_archive_sha256 = option_string(runtime_archives.elixir_sha256.as_deref());
    let mut application_build_info = String::new();
    for application in application_provenance {
        application_build_info.push_str(&format!(
            "            dreamvm_runner::ApplicationBuildInfo {{ name: {:?}.to_string(), version: {:?}.to_string(), sha256: {:?}.to_string() }},\n",
            application.name, application.version, application.sha256
        ));
    }

    format!(
        "//! GENERATED by `dreamvm build`. Do not edit.\n\
         //! Regenerate from dreamvm.toml.\n\
         #![deny(unsafe_code)]\n\
         \n\
         {uses}\n\
         fn main() -> std::process::ExitCode {{\n\
         \x20   dreamvm_runner::register_build_info(dreamvm_runner::BuildInfo {{\n\
         \x20       runtime_profile: {runtime_profile:?}.to_string(),\n\
         \x20       otp_archive_sha256: {otp_archive_sha256},\n\
         \x20       elixir_archive_sha256: {elixir_archive_sha256},\n\
         \x20       rust_target: {rust_target:?}.to_string(),\n\
         \x20       manifest_sha256: {manifest_sha256:?}.to_string(),\n\
         \x20       lockfile_sha256: {lockfile_sha256:?}.to_string(),\n\
         \x20       applications: vec![\n\
         {application_build_info}\
         \x20       ],\n\
         \x20       application_bundle_sha256: {application_bundle_sha256},\n\
         \x20       natives: vec![\n\
         {natives}\
         \x20       ],\n\
         \x20   }});\n\
         {run_call}\n\
         }}\n",
        runtime_profile = manifest.runtime.profile.as_str(),
    )
}

fn option_string(value: Option<&str>) -> String {
    match value {
        Some(value) => format!("Some({value:?}.to_string())"),
        None => "None".to_string(),
    }
}

// ---------------------------------------------------------------------------
// The subcommand (orchestration -- IO + cargo shell-out)
// ---------------------------------------------------------------------------

/// `dreamvm build` arguments.
#[derive(Debug, clap::Args)]
#[command(after_long_help = r#"BEAM project producers:
  `[project] beam = { kind = "mix" }` or `[[project.beam_projects]] kind = "mix"` compiles a Mix project. Set `mix_env` to choose the environment (default `prod`).
  `[project] beam = { kind = "rebar3" }` or `[[project.beam_projects]] kind = "rebar3"` compiles a rebar3 project.
  `[project] beam = { kind = "gleam" }` or `[[project.beam_projects]] kind = "gleam"` runs `gleam export erlang-shipment`.

An omitted Mix tool uses this executable's `mix` command. Omitted rebar3 and
Gleam tools use the versions pinned by DREAM. The first build imports a matching
host executable or downloads a checked official release into a persistent
content-addressed cache. Later builds reuse the verified object. An explicit
`tool` remains a build-host override. The distribution executable supplies
standard Erlang and Elixir commands used by those producers. Other programs
started by project tasks must be on the build-host PATH. The resulting
executable contains the produced OTP applications, not the producer tools."#)]
pub struct BuildArgs {
    /// Unified project manifest (Rung 7 base file; defaults to `dreamvm.toml`
    /// discovered from the current directory upward to `.git`).
    #[arg(
        long = "manifest",
        visible_alias = "manifest-path",
        value_name = "FILE"
    )]
    manifest: Option<PathBuf>,
    /// Operator runtime configuration overlay (Rung 3; overrides `DREAMVM_CONFIG`
    /// and layers over `dreamvm.toml` / `--manifest`).
    #[arg(long = "config", value_name = "FILE")]
    config: Option<PathBuf>,
    /// Active `[profiles.<NAME>]` overlay (defaults to `DREAMVM_PROFILE` or `"prod"`).
    #[arg(long = "profile", value_name = "NAME")]
    profile: Option<String>,
    /// Override `[build] codegen` (`jit`, `aot`, `aot-only`, or `aot-closed`).
    #[arg(long = "codegen", value_name = "MODE", value_parser = parse_build_codegen)]
    codegen: Option<BuildCodegen>,
    /// Override `[build] shake` (`none`, `modules`, or `deep`).
    #[arg(long = "shake", value_name = "MODE", value_parser = parse_tree_shake)]
    shake: Option<TreeShakeMode>,
    /// Keep the generated Rust binary crate at DIR for inspection or
    /// customization instead of using a self-cleaning build workspace.
    #[arg(long = "eject", value_name = "DIR")]
    eject: Option<PathBuf>,
    /// Parent directory for the self-cleaning generated build workspace.
    /// Overrides DREAMVM_BUILD_SCRATCH_DIR and the user cache directory.
    #[arg(long = "scratch-dir", value_name = "DIR", conflicts_with = "eject")]
    scratch_dir: Option<PathBuf>,
    /// Persistent package-object cache shared by BEAM project producers.
    /// Overrides DREAMVM_BUILD_PACKAGE_CACHE.
    #[arg(long = "package-cache", value_name = "DIR")]
    package_cache: Option<PathBuf>,
    /// Copy the assembled release binary to FILE. Defaults to `[build] output`,
    /// then `build/<project.name>` beside the manifest (`build/dreamvm` when
    /// the project is unnamed), with the target's executable suffix.
    #[arg(long = "output", value_name = "FILE")]
    output: Option<PathBuf>,
    /// Rust target triple for the assembled executable.
    #[arg(long = "target", value_name = "TRIPLE", value_parser = parse_target_triple)]
    target: Option<String>,
    /// Require committed lockfiles (`Cargo.lock`, `mix.lock`, `rebar.lock`,
    /// `manifest.toml`) and refuse dependency changes.
    #[arg(long)]
    locked: bool,
    /// Pre-warm the assembled bundle at build time and embed the resulting
    /// heap and code as a `.rodata` boot snapshot (`boot_snapshot.rs`), so a
    /// bounded `run` restores it instead of loading and booting the bundle.
    #[arg(long, conflicts_with = "no_snapshot")]
    snapshot: bool,
    /// Disable build-time `.rodata` boot snapshot capture (overrides `[build] snapshot = true`).
    #[arg(long = "no-snapshot", conflicts_with = "snapshot")]
    no_snapshot: bool,
    /// Strip symbols from the assembled release binary (`[profile.release] strip = "symbols"`).
    #[arg(long, conflicts_with = "no_strip")]
    strip: bool,
    /// Preserve symbols in the assembled release binary (`[profile.release] strip = false`).
    #[arg(long = "no-strip", conflicts_with = "strip")]
    no_strip: bool,
    /// Run cross-module static spec and behaviour verification over compiled BEAM
    /// applications before packing the release archive.
    #[arg(long = "verify-specs")]
    verify_specs: bool,
    /// Overwrite existing `<eject_dir>/Cargo.lock` when used with `--eject`.
    #[arg(long)]
    force: bool,
}

fn parse_build_codegen(value: &str) -> Result<BuildCodegen, String> {
    match value {
        "jit" => Ok(BuildCodegen::Jit),
        "aot" => Ok(BuildCodegen::Aot),
        "aot-only" => Ok(BuildCodegen::AotOnly),
        "aot-closed" => Ok(BuildCodegen::AotClosed),
        _ => Err(format!(
            "invalid `--codegen {value}`; expected `jit`, `aot`, `aot-only`, or `aot-closed`"
        )),
    }
}

fn parse_tree_shake(value: &str) -> Result<TreeShakeMode, String> {
    match value {
        "none" => Ok(TreeShakeMode::None),
        "modules" => Ok(TreeShakeMode::Modules),
        "deep" => Ok(TreeShakeMode::Deep),
        _ => Err(format!(
            "invalid `--shake {value}`; expected `none`, `modules`, or `deep`"
        )),
    }
}

fn parse_target_triple(value: &str) -> Result<String, String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        || value == "."
        || value == ".."
    {
        return Err(format!(
            "{value:?} is not a Rust target triple; use a name such as x86_64-unknown-linux-musl"
        ));
    }
    Ok(value.to_string())
}

/// The unified-configuration environment variables that shape an assembled
/// executable. Runtime settings such as scheduler counts and resource limits
/// apply when that executable runs, so assembly neither reads nor validates
/// them.
const ASSEMBLY_ENV: &[&str] = &[
    "DREAMVM_MANIFEST",
    "DREAMVM_CONFIG",
    "DREAMVM_PROFILE",
    "DREAMVM_TARGET",
    "DREAMVM_OTP_ROOT",
    "DREAMVM_ELIXIR_ROOT",
];

/// The [`ASSEMBLY_ENV`] settings `get` holds.
fn assembly_env_overrides(
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<UnifiedEnvOverrides, UnifiedConfigError> {
    UnifiedEnvOverrides::from_lookup(|var| ASSEMBLY_ENV.contains(&var).then(|| get(var)).flatten())
}

/// Run the `dreamvm build` subcommand.
pub fn run(args: BuildArgs) -> ExitCode {
    let env_overrides = match assembly_env_overrides(|var| std::env::var_os(var)) {
        Ok(env) => env,
        Err(e) => {
            eprintln!("dreamvm build: {e}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let base_manifest_path: Option<PathBuf> = if let Some(ref explicit) = args.manifest {
        Some(explicit.clone())
    } else if let Some(ref env_manifest) = env_overrides.manifest_path {
        Some(env_manifest.clone())
    } else {
        match dreamvm_host_runtime::config::unified::discover_project_root(Path::new(".")) {
            Ok(Some(root)) => Some(root.manifest_path),
            Ok(None) => None,
            Err(e) => {
                eprintln!("dreamvm build: {e}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    };
    let runtime_config_path: Option<PathBuf> = args
        .config
        .clone()
        .or_else(|| env_overrides.config_path.clone());
    if base_manifest_path.is_none() && runtime_config_path.is_none() {
        eprintln!(
            "dreamvm build: no dreamvm.toml found in current directory or any parent directory (run `dreamvm init` to initialize one)"
        );
        return ExitCode::from(EXIT_USAGE);
    }
    let read_toml = |path: &Path| -> Result<UnifiedDreamToml, ExitCode> {
        let bytes = std::fs::read(path).map_err(|e| {
            eprintln!("dreamvm build: cannot read {}: {e}", path.display());
            ExitCode::from(EXIT_USAGE)
        })?;
        let text = std::str::from_utf8(&bytes).map_err(|e| {
            eprintln!("dreamvm build: {} is not UTF-8: {e}", path.display());
            ExitCode::from(EXIT_USAGE)
        })?;
        UnifiedDreamToml::parse(text).map_err(|e| {
            eprintln!("dreamvm build: {e}");
            ExitCode::from(EXIT_USAGE)
        })
    };
    let base_manifest_abs = base_manifest_path
        .as_deref()
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()));
    let base_doc = match base_manifest_path.as_deref() {
        Some(path) => match read_toml(path) {
            Ok(doc) => Some(doc),
            Err(code) => return code,
        },
        None => None,
    };
    let runtime_doc = match runtime_config_path.as_deref() {
        Some(path) => {
            let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            if base_manifest_abs.as_deref() == Some(abs.as_path()) {
                None
            } else {
                match read_toml(path) {
                    Ok(doc) => Some((abs, doc)),
                    Err(code) => return code,
                }
            }
        }
        None => None,
    };
    let effective_runtime_config_path = runtime_doc.as_ref().map(|(p, _)| p.clone());
    let manifest_path = base_manifest_path
        .or(runtime_config_path)
        .expect("checked above that at least one config file is present");
    let manifest_bytes = match std::fs::read(&manifest_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "dreamvm build: cannot read {}: {e}",
                manifest_path.display()
            );
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let snapshot_override = if args.no_snapshot {
        Some(false)
    } else if args.snapshot {
        Some(true)
    } else {
        None
    };
    let strip_override = if args.no_strip {
        Some(false)
    } else if args.strip {
        Some(true)
    } else {
        None
    };
    let cli_overrides = UnifiedCliOverrides {
        profile: args.profile.clone(),
        target: args.target.clone(),
        manifest_path: args.manifest.clone(),
        config_path: args.config.clone(),
        locked: args.locked,
        codegen: args.codegen,
        snapshot: snapshot_override,
        shake: args.shake,
        ..Default::default()
    };
    // Cargo's host is the fallback target when no setting names one.
    let host_target = match resolve_rust_target(args.target.as_deref()) {
        Ok(target) => target,
        Err(code) => return ExitCode::from(code),
    };
    let mut manifest = match BuildManifest::resolve_from_docs(
        base_doc,
        runtime_doc,
        &cli_overrides,
        &env_overrides,
        Some(host_target),
    ) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("dreamvm build: {e}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    manifest.build.strip = strip_override;

    if let Err(e) = refuse_panic_abort(&effective_rustflags(&manifest.rust.rustflags)) {
        eprintln!("dreamvm build: {e}");
        return ExitCode::from(EXIT_USAGE);
    }

    let options = BuildOptions {
        eject: args.eject.as_deref(),
        scratch_dir: args.scratch_dir.as_deref(),
        package_cache: args.package_cache.as_deref(),
        output: args.output.as_deref(),
        profile: args.profile.as_deref(),
        runtime_config: effective_runtime_config_path.as_deref(),
        locked: args.locked,
        snapshot: snapshot_override,
        verify_specs: args.verify_specs,
        force: args.force,
    };
    match generate_and_build(&manifest, &manifest_bytes, &manifest_path, options) {
        Ok(()) => ExitCode::from(EXIT_SUCCESS),
        Err(code) => ExitCode::from(code),
    }
}

/// `--verify-specs`: check the specs and behaviours of the applications'
/// modules, resolving standard-library types against the `[toolchain]` (or
/// discovered) OTP and Elixir.
fn verify_application_specs(
    applications: &[PathBuf],
    manifest: &BuildManifest,
    manifest_dir: &Path,
) -> Result<(), u8> {
    if applications.is_empty() {
        return Ok(());
    }
    let root = |root: &Option<PathBuf>| root.as_ref().map(|root| manifest_dir.join(root));
    let library = match crate::check_cmd::runtime_library_code_path(
        root(&manifest.toolchain.otp_root).as_deref(),
        root(&manifest.toolchain.elixir_root).as_deref(),
    ) {
        Ok(library) => library,
        Err(error) => {
            eprintln!(
                "dreamvm build: --verify-specs failed: the runtime bundle compiled into this \
                 executable is invalid: {error}"
            );
            return Err(EXIT_BUILD_FAILED);
        }
    };
    match dreamvm_build::spec_check::discover_beam_artifacts(applications).and_then(|inputs| {
        dreamvm_build::spec_check::verify_beam_artifacts_with_resolver(&inputs, false, |module| {
            library
                .resolve_module(module)
                .ok()
                .flatten()
                .map(|resolved| resolved.bytes)
        })
    }) {
        Ok(report) if report.summary.is_clean() => {
            eprintln!(
                "dreamvm build: --verify-specs verified {} BEAM module(s)",
                report.summary.checked_modules
            );
            Ok(())
        }
        Ok(report) => {
            for diag in &report.summary.diagnostics {
                eprintln!(
                    "dreamvm build: spec check {}:{}/{}: {}",
                    diag.module.as_str(),
                    diag.function.as_str(),
                    diag.arity,
                    diag.message
                );
            }
            Err(EXIT_BUILD_FAILED)
        }
        Err(error) => {
            eprintln!("dreamvm build: --verify-specs failed: {error}");
            Err(EXIT_BUILD_FAILED)
        }
    }
}

/// Output and dependency policy for one build invocation.
#[derive(Debug, Clone, Copy)]
struct BuildOptions<'a> {
    eject: Option<&'a Path>,
    scratch_dir: Option<&'a Path>,
    package_cache: Option<&'a Path>,
    output: Option<&'a Path>,
    profile: Option<&'a str>,
    runtime_config: Option<&'a Path>,
    locked: bool,
    snapshot: Option<bool>,
    verify_specs: bool,
    force: bool,
}

/// Emit the runner crate, seed and verify `Cargo.lock`, stamp `main.rs`, and build.
fn generate_and_build(
    manifest: &BuildManifest,
    manifest_bytes: &[u8],
    manifest_path: &Path,
    options: BuildOptions<'_>,
) -> Result<(), u8> {
    let target = manifest.build.target.clone();
    let manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let manifest_dir = if manifest_dir.is_absolute() {
        manifest_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                eprintln!("dreamvm build: cannot resolve the current directory: {error}");
                EXIT_BUILD_FAILED
            })?
            .join(manifest_dir)
    };

    let mut effective_manifest = manifest.clone();
    discover_rust_crates(&mut effective_manifest, &manifest_dir).map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_USAGE
    })?;
    let output = resolve_output_path(options.output, manifest, &manifest_dir, &target);
    if options.eject.is_none()
        && let Some(binary) = rust_outer_binary(manifest, &manifest_dir)
    {
        // `run` and `dev` start this binary too. Its BEAM subprojects go
        // through the same producers, profiles, and lock checks as an
        // assembled build, and their applications reach the Cargo build
        // through `DREAMVM_BEAM_LIB_DIRS`.
        let workspace = resolve_crate_dir(None, options.scratch_dir).map_err(|error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        })?;
        // A binary-only package can register BIFs without a linkable library.
        effective_manifest
            .rust
            .manifest
            .get_or_insert_with(|| binary.manifest.clone());
        let companions = resolve_companion_modules_for_manifest(&effective_manifest, &manifest_dir)
            .map_err(|error| {
                eprintln!("dreamvm build: {error}");
                EXIT_BUILD_FAILED
            })?;
        let fixtures = if manifest.beam_projects.is_empty() {
            Default::default()
        } else {
            rust_outer_beam_fixtures(&binary, &target, options.locked, &manifest.rust).map_err(
                |error| {
                    eprintln!("dreamvm build: {error}");
                    EXIT_BUILD_FAILED
                },
            )?
        };
        let companion_ebin = stage_companion_ebin(&companions, &fixtures, workspace.path())
            .map_err(|error| {
                eprintln!("dreamvm build: {error}");
                EXIT_BUILD_FAILED
            })?;
        let produced = beam_project::produce(
            &manifest.beam_projects,
            &manifest_dir,
            workspace.path(),
            options.package_cache,
            companion_ebin.as_deref(),
        )
        .map_err(|error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        })?;
        if options.verify_specs {
            let applications: Vec<PathBuf> = produced
                .applications()
                .iter()
                .chain(&manifest.applications)
                .map(|app| manifest_dir.join(&app.path))
                .collect();
            verify_application_specs(&applications, manifest, &manifest_dir)?;
        }
        let envs = rust_outer_build_env(manifest, manifest_path, &manifest_dir, &produced, options);
        let built =
            build_rust_outer_binary(&binary, &target, options.locked, &manifest.rust, &envs)?;
        publish_artifact(&built, &output)?;
        print_built(&output, manifest);
        return Ok(());
    }

    match options.snapshot {
        Some(true) if effective_manifest.runtime.profile != ManifestRuntimeProfile::None => {
            effective_manifest.runtime.snapshot = true;
            effective_manifest.runtime.snapshot_explicit = true;
        }
        Some(false) => {
            effective_manifest.runtime.snapshot = false;
            effective_manifest.runtime.snapshot_explicit = true;
        }
        _ => {}
    }

    note_unlinked_mix_crates(&effective_manifest, &manifest_dir);

    let user_lock_bytes = match &effective_manifest.rust.lockfile_path {
        Some(path) => read_user_lockfile(path, options.locked)
            .map(|bytes| bytes.map(|bytes| (path.clone(), bytes)))
            .map_err(|error| {
                eprintln!("dreamvm build: {error}");
                EXIT_BUILD_FAILED
            })?,
        None => None,
    };

    resolve_missing_application_versions(&mut effective_manifest.applications, &manifest_dir)
        .map_err(|error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        })?;

    let crate_dir = match resolve_crate_dir(options.eject, options.scratch_dir) {
        Ok(directory) => directory,
        Err(error) => {
            eprintln!("dreamvm build: {error}");
            return Err(EXIT_BUILD_FAILED);
        }
    };

    let src_dir = crate_dir.path().join("src");
    if let Err(e) = ensure_generated_subdirectory(crate_dir.path(), &["src"]) {
        eprintln!("dreamvm build: cannot create {}: {e}", src_dir.display());
        return Err(EXIT_BUILD_FAILED);
    }
    let sdk_workspace =
        sdk_path_workspace(&effective_manifest, &manifest_dir).map_err(|error| {
            eprintln!("dreamvm build: {error}");
            EXIT_USAGE
        })?;
    let profile = effective_manifest.runtime.profile;
    let mut runtime_archives = match crate_dir.scratch_root() {
        Some(scratch_root) => materialize_cached_runtime_archives(scratch_root, profile),
        None => materialize_runtime_archives(crate_dir.path(), profile),
    }
    .map_err(|error| {
        eprintln!("dreamvm build: cannot prepare runtime archives: {error}");
        EXIT_BUILD_FAILED
    })?;
    // One build at a time owns the scratch root's sources and shared target.
    let _scratch_lock = crate_dir
        .scratch_root()
        .map(acquire_shared_target_lock)
        .transpose()?;
    let (source_root, bundled_lock) = match (sdk_workspace, crate_dir.scratch_root()) {
        (Some(workspace), _) => {
            let lock = workspace.join("Cargo.lock");
            (workspace, lock)
        }
        (None, Some(scratch_root)) => {
            let (cached_source, archive_hash) = materialize_cached_runtime_source(
                scratch_root,
                EMBEDDED_SOURCE_ZIP,
            )
            .map_err(|error| {
                eprintln!("dreamvm build: cannot prepare distributable runtime sources: {error}");
                EXIT_BUILD_FAILED
            })?;
            (
                Path::new("..")
                    .join("sources")
                    .join(archive_hash)
                    .join("dreamvm"),
                cached_source.join("dreamvm/Cargo.lock"),
            )
        }
        (None, None) => {
            if let Err(error) = materialize_runtime_source(crate_dir.path()) {
                eprintln!("dreamvm build: cannot prepare distributable runtime sources: {error}");
                return Err(EXIT_BUILD_FAILED);
            }
            (
                PathBuf::from(DEFAULT_SOURCE_ROOT),
                crate_dir
                    .path()
                    .join(DEFAULT_SOURCE_ROOT)
                    .join("Cargo.lock"),
            )
        }
    };

    let generated_dir = std::path::absolute(crate_dir.path()).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot resolve generated directory {}: {error}",
            crate_dir.path().display()
        );
        EXIT_BUILD_FAILED
    })?;
    // Every file of the ejected crate this build writes goes through the
    // generation, so an error before it commits (after `cargo fetch` has
    // resolved the new generation) restores the previous one whole and the
    // ejected crate still builds. What the new generation retires is deleted
    // only after the commit.
    let mut generation = GenerationBackup::new(crate_dir.path());
    let cargo_toml = generate_cargo_toml_with_source_root(
        &effective_manifest,
        &manifest_dir,
        &generated_dir,
        &source_root,
    );
    write_generated_file(
        &mut generation,
        &crate_dir.path().join("Cargo.toml"),
        cargo_toml.as_bytes(),
    )?;
    write_generated_cargo_config(
        crate_dir.path(),
        &runtime_archives,
        &sdk_patches(&effective_manifest, &manifest_dir, &source_root),
        &mut generation,
    )
    .map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_BUILD_FAILED
    })?;

    let manifest_sha = sha256_hex(manifest_bytes);
    let main_rs = src_dir.join("main.rs");
    if !main_rs.is_file() {
        write_generated_file(&mut generation, &main_rs, b"fn main() {}\n")?;
    }
    let bundled_lock_bytes = std::fs::read(&bundled_lock).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot read bundled runtime lockfile {}: {error}",
            bundled_lock.display()
        );
        EXIT_BUILD_FAILED
    })?;
    let (seeded_lock_bytes, allowed_external_pkgs) = seed_assembled_cargo_lock(
        &bundled_lock_bytes,
        user_lock_bytes.as_ref().map(|(_, b)| b.as_slice()),
    )
    .map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_BUILD_FAILED
    })?;
    let eject_lock_path = crate_dir.path().join("Cargo.lock");
    let preserve_ejected_lock =
        options.eject.is_some() && !options.force && lockfile_has_assembled_root(&eject_lock_path);
    // `cargo fetch` rewrites the lock itself, so it is kept even where this build leaves it
    // as it is.
    generation.snapshot(&eject_lock_path).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot save {}: {error}",
            eject_lock_path.display()
        );
        EXIT_BUILD_FAILED
    })?;
    if !preserve_ejected_lock {
        write_file(&eject_lock_path, &seeded_lock_bytes)?;
    }

    let fixtures = if effective_manifest.native.crates.is_empty() {
        Default::default()
    } else {
        let mut cargo_options = vec!["--filter-platform".to_owned(), target.clone()];
        if preserve_ejected_lock && options.locked {
            cargo_options.push("--locked".to_owned());
        }
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(generated_dir.join("Cargo.toml"))
            .current_dir(&generated_dir)
            .other_options(cargo_options)
            .exec()
            .map_err(|error| {
                eprintln!("dreamvm build: cannot resolve native Cargo dependencies: {error}");
                EXIT_BUILD_FAILED
            })?;
        let root = metadata.root_package().ok_or_else(|| {
            eprintln!("dreamvm build: Cargo did not resolve the assembled package");
            EXIT_BUILD_FAILED
        })?;
        crate::beam_fixtures::discover(&metadata, root).map_err(|error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        })?
    };

    let companions = resolve_companion_modules_for_manifest(&effective_manifest, &manifest_dir)
        .map_err(|error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        })?;
    let companion_ebin =
        stage_companion_ebin(&companions, &fixtures, crate_dir.path()).map_err(|error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        })?;
    let produced = beam_project::produce(
        &effective_manifest.beam_projects,
        &manifest_dir,
        crate_dir.path(),
        options.package_cache,
        companion_ebin.as_deref(),
    )
    .map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_BUILD_FAILED
    })?;
    effective_manifest
        .applications
        .extend(produced.applications().iter().cloned());
    validate_effective_application_identities(&effective_manifest.applications).map_err(
        |error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        },
    )?;
    enforce_application_bundle_limits(effective_manifest.applications.len(), 0, 0, 0).map_err(
        |error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        },
    )?;

    if options.verify_specs {
        let applications: Vec<PathBuf> = effective_manifest
            .applications
            .iter()
            .map(|app| manifest_dir.join(&app.path))
            .collect();
        verify_application_specs(&applications, &effective_manifest, &manifest_dir)?;
    }
    let mut application_bundle = match materialize_application_bundle(
        &effective_manifest,
        &manifest_dir,
        crate_dir.path(),
        &companions,
        &fixtures,
        &mut generation,
    ) {
        Ok(bundle) => bundle,
        Err(error) => {
            eprintln!("dreamvm build: {error}");
            return Err(EXIT_BUILD_FAILED);
        }
    };
    if let Some(companion_app) = application_bundle
        .applications
        .iter()
        .find(|app| app.name == "dreamvm_companions")
        && !effective_manifest
            .applications
            .iter()
            .any(|app| app.name == companion_app.name)
    {
        effective_manifest.applications.push(ApplicationSection {
            name: companion_app.name.clone(),
            version: companion_app.version.clone(),
            path: PathBuf::new(),
        });
    }

    let mut shaken_otp_override: Option<Vec<u8>> = None;
    let mut shaken_elixir_override: Option<Vec<u8>> = None;
    if effective_manifest.build.shake != TreeShakeMode::None
        && effective_manifest.runtime.profile != ManifestRuntimeProfile::None
    {
        match apply_tree_shaking(
            &effective_manifest,
            crate_dir.path(),
            &mut application_bundle,
            &mut runtime_archives,
            &mut generation,
        ) {
            Ok((otp_ov, elixir_ov)) => {
                shaken_otp_override = otp_ov;
                shaken_elixir_override = elixir_ov;
            }
            Err(error) => {
                eprintln!("dreamvm build: --shake failed: {error}");
                return Err(EXIT_BUILD_FAILED);
            }
        }
    }

    let active_otp_bytes = shaken_otp_override
        .as_deref()
        .or_else(|| dreamvm_runner::embedded_otp_zip());
    let active_elixir_bytes = shaken_elixir_override
        .as_deref()
        .or_else(|| dreamvm_runner::embedded_elixir_zip());
    let carried_frozen_seed = embedded_frozen_seed();

    let snapshot_frozen_atoms = if effective_manifest.runtime.snapshot {
        match snapshot::emit_boot_snapshot_module(
            &effective_manifest,
            crate_dir.path(),
            active_otp_bytes,
            active_elixir_bytes,
            &mut generation,
        ) {
            Ok(frozen) => frozen,
            Err(error) if effective_manifest.runtime.snapshot_explicit => {
                eprintln!("dreamvm build: --snapshot capture failed: {error}");
                return Err(EXIT_BUILD_FAILED);
            }
            Err(_) => {
                effective_manifest.runtime.snapshot = false;
                None
            }
        }
    } else {
        None
    };

    let has_beam_std = runner_includes_beam_std(&generated_runner_features(&effective_manifest));
    let mut aot_exclude_modules: std::collections::BTreeSet<String> = companions
        .iter()
        .map(|companion| companion.module.clone())
        .collect();
    aot_exclude_modules.extend(discover_user_bif_modules_for_manifest(
        &effective_manifest,
        &manifest_dir,
    ));
    let aot_artifacts = match aot::emit_aot_artifacts(
        aot::AotEmitInputs {
            manifest: &effective_manifest,
            crate_dir: crate_dir.path(),
            has_beam_std,
            rust_target: &target,
            snapshot_frozen_atoms,
            carried_frozen_seed,
            otp_archive_bytes: active_otp_bytes,
            elixir_archive_bytes: active_elixir_bytes,
            extra_exclude_modules: &aot_exclude_modules,
        },
        &mut generation,
    ) {
        Ok(artifacts) => artifacts,
        Err(error) => {
            eprintln!("dreamvm build: --codegen AOT emission failed: {error}");
            return Err(EXIT_BUILD_FAILED);
        }
    };

    let aot::AotArtifacts { build_rs, stale } = aot_artifacts;
    write_generated_file(
        &mut generation,
        &crate_dir.path().join("build.rs"),
        build_rs
            .as_deref()
            .unwrap_or(generate_static_build_rs())
            .as_bytes(),
    )?;
    write_generated_cargo_config(
        crate_dir.path(),
        &runtime_archives,
        &sdk_patches(&effective_manifest, &manifest_dir, &source_root),
        &mut generation,
    )
    .map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_BUILD_FAILED
    })?;

    // The seeded lock does not yet list the generated root package, so Cargo
    // must be allowed to add it: `--locked` applies here only to an ejected
    // lock that already has it. For `--locked` builds the resolved graph is
    // admitted right below, before anything compiles, and the build itself
    // then runs `--locked` against the stamped lock.
    let fetch_args = cargo_fetch_args(&target, preserve_ejected_lock && options.locked);
    run_cargo(crate_dir.path(), &fetch_args)?;

    let lockfile_src = crate_dir.path().join("Cargo.lock");
    let lockfile_bytes = match std::fs::read(&lockfile_src) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dreamvm build: cargo produced no Cargo.lock: {e}");
            return Err(EXIT_BUILD_FAILED);
        }
    };
    if options.locked
        && let Err(error) = verify_locked_resolution(
            &lockfile_bytes,
            &allowed_external_pkgs,
            &bundled_lock_bytes,
            user_lock_bytes.as_ref(),
        )
    {
        eprintln!("dreamvm build: {error}");
        return Err(EXIT_BUILD_FAILED);
    }
    let lockfile_sha = sha256_hex(&lockfile_bytes);

    let stamped = generate_main_rs(
        &effective_manifest,
        &target,
        &manifest_sha,
        &lockfile_sha,
        &runtime_archives,
        &application_bundle.applications,
        application_bundle.bundle_sha256.as_deref(),
    );
    write_generated_file(&mut generation, &main_rs, stamped.as_bytes())?;
    generation.commit();
    retire_stale_generation(
        crate_dir.path(),
        &runtime_archives,
        stale,
        !effective_manifest.runtime.snapshot,
    )
    .map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_BUILD_FAILED
    })?;

    if let Some(scratch_root) = crate_dir.scratch_root() {
        let shared_target_dir = scratch_root.join("cargo-target");
        let built_binary = run_cargo_build_in_target(
            crate_dir.path(),
            &target,
            true,
            &shared_target_dir,
            &effective_manifest.rust,
        )?;
        publish_artifact(&built_binary, &output)?;
    } else {
        let built_binary =
            run_cargo_build_with_rust(crate_dir.path(), &target, true, &effective_manifest.rust)?;
        publish_artifact(&built_binary, &output)?;
    }

    let native_srcs = locate_native_sources(crate_dir.path(), &effective_manifest, &target);
    crate::lint_cmd::build_warn_scan(&native_srcs);

    print_built(&output, &effective_manifest);
    Ok(())
}

/// Deletes what a committed generation no longer names: the runtime archives its Cargo
/// configuration replaced, the AOT objects (and module) its `build.rs` no longer links, and a
/// boot snapshot module a build without `--snapshot` does not use. The previous generation's
/// files stay in place until then, so a build that fails earlier leaves it whole.
fn retire_stale_generation(
    crate_dir: &Path,
    runtime_archives: &MaterializedRuntimeArchives,
    stale_aot: aot::StaleAotArtifacts,
    retire_boot_snapshot: bool,
) -> Result<(), String> {
    prune_runtime_archives(crate_dir, runtime_archives)?;
    stale_aot.remove()?;
    if retire_boot_snapshot {
        snapshot::remove_stale_boot_snapshot_module(crate_dir)?;
    }
    Ok(())
}

/// The discovered user `Cargo.lock`. `--locked` requires one. Otherwise a project
/// without a lock yet is fine, but one this tool cannot read is an error rather
/// than a silent loss of the user's resolution.
fn read_user_lockfile(path: &Path, locked: bool) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if locked => Err(format!(
            "--locked requires a readable {}: {error}. Generate and commit Cargo.lock, then retry with --locked",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "cannot read {}: {error}. Fix its permissions or remove it, then retry",
            path.display()
        )),
    }
}

type ExternalPkgKey = (String, String, String);

fn collect_external_packages_from_lock(doc: &toml::Table, out: &mut BTreeSet<ExternalPkgKey>) {
    let Some(pkgs) = doc.get("package").and_then(toml::Value::as_array) else {
        return;
    };
    for pkg in pkgs.iter().filter_map(toml::Value::as_table) {
        let Some(source) = pkg.get("source").and_then(toml::Value::as_str) else {
            continue;
        };
        let Some(name) = pkg.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let Some(version) = pkg.get("version").and_then(toml::Value::as_str) else {
            continue;
        };
        out.insert((name.to_owned(), version.to_owned(), source.to_owned()));
    }
}

/// The recorded `checksum` of each external package that has one.
fn collect_package_checksums(doc: &toml::Table) -> BTreeMap<ExternalPkgKey, String> {
    let Some(pkgs) = doc.get("package").and_then(toml::Value::as_array) else {
        return BTreeMap::new();
    };
    pkgs.iter()
        .filter_map(toml::Value::as_table)
        .filter_map(|pkg| {
            let text = |key: &str| pkg.get(key).and_then(toml::Value::as_str);
            Some((
                (
                    text("name")?.to_owned(),
                    text("version")?.to_owned(),
                    text("source")?.to_owned(),
                ),
                text("checksum")?.to_owned(),
            ))
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LockPkgOrigin {
    Bundled,
    User,
}

type SemverBucket = (u64, u64, u64, String);
type SemverOrd = (u64, u64, u64, String);

fn parse_lock_semver(ver: &str) -> (SemverBucket, SemverOrd) {
    let without_build = ver.split('+').next().unwrap_or(ver);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, p.to_owned()),
        None => (without_build, String::new()),
    };
    let mut nums = core.split('.').map(|s| s.parse::<u64>().unwrap_or(0));
    let major = nums.next().unwrap_or(0);
    let minor = nums.next().unwrap_or(0);
    let patch = nums.next().unwrap_or(0);
    let bucket = if !pre.is_empty() {
        (major, minor, patch, pre.clone())
    } else if major > 0 {
        (major, 0, 0, String::new())
    } else if minor > 0 {
        (0, minor, 0, String::new())
    } else {
        (0, 0, patch, String::new())
    };
    (bucket, (major, minor, patch, pre))
}

fn collect_single_package_versions(
    doc: &toml::Table,
) -> BTreeMap<String, (String, Option<String>)> {
    let mut counts: BTreeMap<String, Option<(String, Option<String>)>> = BTreeMap::new();
    if let Some(pkgs) = doc.get("package").and_then(toml::Value::as_array) {
        for pkg in pkgs.iter().filter_map(toml::Value::as_table) {
            let (Some(name), Some(version)) = (
                pkg.get("name").and_then(toml::Value::as_str),
                pkg.get("version").and_then(toml::Value::as_str),
            ) else {
                continue;
            };
            let source = pkg
                .get("source")
                .and_then(toml::Value::as_str)
                .map(str::to_owned);
            counts
                .entry(name.to_owned())
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some((version.to_owned(), source)));
        }
    }
    counts
        .into_iter()
        .filter_map(|(k, v)| v.map(|entry| (k, entry)))
        .collect()
}

fn collect_name_version_sources(doc: &toml::Table) -> BTreeMap<(String, String), Option<String>> {
    let mut out: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
    if let Some(pkgs) = doc.get("package").and_then(toml::Value::as_array) {
        for pkg in pkgs.iter().filter_map(toml::Value::as_table) {
            if let (Some(name), Some(version)) = (
                pkg.get("name").and_then(toml::Value::as_str),
                pkg.get("version").and_then(toml::Value::as_str),
            ) {
                let source = pkg
                    .get("source")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned);
                out.insert((name.to_owned(), version.to_owned()), source);
            }
        }
    }
    out
}

fn seed_assembled_cargo_lock(
    bundled_lock_bytes: &[u8],
    user_lock_bytes: Option<&[u8]>,
) -> Result<(Vec<u8>, BTreeSet<ExternalPkgKey>), String> {
    let bundled_str = std::str::from_utf8(bundled_lock_bytes)
        .map_err(|e| format!("bundled Cargo.lock is not UTF-8: {e}"))?;
    let mut bundled_doc: toml::Table =
        toml::from_str(bundled_str).map_err(|e| format!("cannot parse bundled Cargo.lock: {e}"))?;
    let mut allowed = BTreeSet::new();
    collect_external_packages_from_lock(&bundled_doc, &mut allowed);

    let Some(user_bytes) = user_lock_bytes else {
        return Ok((bundled_lock_bytes.to_vec(), allowed));
    };
    let user_str =
        std::str::from_utf8(user_bytes).map_err(|e| format!("Cargo.lock is not UTF-8: {e}"))?;
    let user_doc: toml::Table =
        toml::from_str(user_str).map_err(|e| format!("cannot parse Cargo.lock: {e}"))?;
    collect_external_packages_from_lock(&user_doc, &mut allowed);

    let bundled_single_versions = collect_single_package_versions(&bundled_doc);
    let user_single_versions = collect_single_package_versions(&user_doc);
    let bundled_ver_sources = collect_name_version_sources(&bundled_doc);
    let user_ver_sources = collect_name_version_sources(&user_doc);

    if let Some(user_pkgs) = user_doc.get("package").and_then(toml::Value::as_array)
        && let Some(bundled_pkgs) = bundled_doc.get("package").and_then(toml::Value::as_array)
    {
        let mut merged_entries: Vec<(LockPkgOrigin, toml::Table)> = Vec::new();
        let mut bucket_index: BTreeMap<(String, SemverBucket, String), (usize, SemverOrd)> =
            BTreeMap::new();

        for tbl in bundled_pkgs.iter().filter_map(toml::Value::as_table) {
            let idx = merged_entries.len();
            if let (Some(n), Some(v), Some(s)) = (
                tbl.get("name").and_then(toml::Value::as_str),
                tbl.get("version").and_then(toml::Value::as_str),
                tbl.get("source").and_then(toml::Value::as_str),
            ) {
                let (bucket, ord) = parse_lock_semver(v);
                bucket_index.insert((n.to_owned(), bucket, s.to_owned()), (idx, ord));
            }
            merged_entries.push((LockPkgOrigin::Bundled, tbl.clone()));
        }

        for tbl in user_pkgs.iter().filter_map(toml::Value::as_table) {
            let (Some(name), Some(version), Some(source)) = (
                tbl.get("name").and_then(toml::Value::as_str),
                tbl.get("version").and_then(toml::Value::as_str),
                tbl.get("source").and_then(toml::Value::as_str),
            ) else {
                continue;
            };
            if matches!(name, "rustler" | "dreamvm" | "dreamvm-test") {
                continue;
            }
            let (bucket, ord) = parse_lock_semver(version);
            let key = (name.to_owned(), bucket, source.to_owned());
            if let Some((idx, existing_ord)) = bucket_index.get_mut(&key) {
                if ord > *existing_ord {
                    merged_entries[*idx] = (LockPkgOrigin::User, tbl.clone());
                    *existing_ord = ord;
                }
            } else {
                let idx = merged_entries.len();
                merged_entries.push((LockPkgOrigin::User, tbl.clone()));
                bucket_index.insert(key, (idx, ord));
            }
        }

        let mut winner_by_name_source_bucket: BTreeMap<
            (String, Option<String>, SemverBucket),
            String,
        > = BTreeMap::new();
        let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut name_ver_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        for (_, tbl) in &merged_entries {
            if let (Some(n), Some(v)) = (
                tbl.get("name").and_then(toml::Value::as_str),
                tbl.get("version").and_then(toml::Value::as_str),
            ) {
                let src = tbl
                    .get("source")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned);
                *name_counts.entry(n.to_owned()).or_insert(0) += 1;
                *name_ver_counts
                    .entry((n.to_owned(), v.to_owned()))
                    .or_insert(0) += 1;
                let (bucket, _) = parse_lock_semver(v);
                winner_by_name_source_bucket.insert((n.to_owned(), src, bucket), v.to_owned());
            }
        }

        for (origin, tbl) in &mut merged_entries {
            let Some(deps) = tbl
                .get_mut("dependencies")
                .and_then(toml::Value::as_array_mut)
            else {
                continue;
            };
            let (single_map, ver_source_map) = match origin {
                LockPkgOrigin::Bundled => (&bundled_single_versions, &bundled_ver_sources),
                LockPkgOrigin::User => (&user_single_versions, &user_ver_sources),
            };
            for dep_val in deps {
                let Some(dep_str) = dep_val.as_str() else {
                    continue;
                };
                let parts: Vec<&str> = dep_str.split_whitespace().collect();
                match parts.as_slice() {
                    [dep_name] => {
                        if name_counts.get(*dep_name).copied().unwrap_or(0) > 1
                            && let Some((orig_ver, orig_src)) = single_map.get(*dep_name)
                        {
                            let (bucket, _) = parse_lock_semver(orig_ver);
                            let winning_ver: &str = winner_by_name_source_bucket
                                .get(&((*dep_name).to_owned(), orig_src.clone(), bucket))
                                .unwrap_or(orig_ver);
                            if name_ver_counts
                                .get(&((*dep_name).to_owned(), winning_ver.to_owned()))
                                .copied()
                                .unwrap_or(0)
                                > 1
                                && let Some(src) = orig_src
                            {
                                *dep_val = toml::Value::String(format!(
                                    "{dep_name} {winning_ver} ({src})"
                                ));
                            } else {
                                *dep_val = toml::Value::String(format!("{dep_name} {winning_ver}"));
                            }
                        }
                    }
                    [dep_name, ver] => {
                        let (bucket, _) = parse_lock_semver(ver);
                        let orig_src = ver_source_map
                            .get(&((*dep_name).to_owned(), (*ver).to_owned()))
                            .cloned()
                            .flatten();
                        let winning_ver = winner_by_name_source_bucket
                            .get(&((*dep_name).to_owned(), orig_src.clone(), bucket))
                            .map_or(*ver, String::as_str);
                        if name_counts.get(*dep_name).copied().unwrap_or(0) <= 1 {
                            *dep_val = toml::Value::String((*dep_name).to_owned());
                        } else if name_ver_counts
                            .get(&((*dep_name).to_owned(), winning_ver.to_owned()))
                            .copied()
                            .unwrap_or(0)
                            > 1
                            && let Some(src) = orig_src
                        {
                            *dep_val =
                                toml::Value::String(format!("{dep_name} {winning_ver} ({src})"));
                        } else {
                            *dep_val = toml::Value::String(format!("{dep_name} {winning_ver}"));
                        }
                    }
                    [dep_name, ver, rest @ ..] if !rest.is_empty() => {
                        let (bucket, _) = parse_lock_semver(ver);
                        let rest_joined = rest.join(" ");
                        let parsed_src = rest_joined
                            .strip_prefix('(')
                            .and_then(|s| s.strip_suffix(')'))
                            .map(str::to_owned);
                        let winning_ver = winner_by_name_source_bucket
                            .get(&((*dep_name).to_owned(), parsed_src, bucket))
                            .map_or(*ver, String::as_str);
                        *dep_val =
                            toml::Value::String(format!("{dep_name} {winning_ver} {rest_joined}"));
                    }
                    _ => {}
                }
            }
        }

        merged_entries.sort_by(|(_, a), (_, b)| {
            let ka = (
                a.get("name").and_then(toml::Value::as_str).unwrap_or(""),
                a.get("version").and_then(toml::Value::as_str).unwrap_or(""),
                a.get("source").and_then(toml::Value::as_str).unwrap_or(""),
            );
            let kb = (
                b.get("name").and_then(toml::Value::as_str).unwrap_or(""),
                b.get("version").and_then(toml::Value::as_str).unwrap_or(""),
                b.get("source").and_then(toml::Value::as_str).unwrap_or(""),
            );
            ka.cmp(&kb)
        });

        let final_array = merged_entries
            .into_iter()
            .map(|(_, tbl)| toml::Value::Table(tbl))
            .collect();
        bundled_doc.insert("package".to_owned(), toml::Value::Array(final_array));
    }

    let rendered =
        toml::to_string(&bundled_doc).map_err(|e| format!("cannot serialize Cargo.lock: {e}"))?;
    Ok((rendered.into_bytes(), allowed))
}

fn lockfile_has_assembled_root(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    let Ok(doc) = toml::from_str::<toml::Table>(text) else {
        return false;
    };
    doc.get("package")
        .and_then(toml::Value::as_array)
        .is_some_and(|pkgs| {
            pkgs.iter().filter_map(toml::Value::as_table).any(|pkg| {
                pkg.get("name").and_then(toml::Value::as_str) == Some("dreamvm-assembled")
            })
        })
}

fn collect_local_package_deps(doc: &toml::Table) -> BTreeMap<String, (String, BTreeSet<String>)> {
    let mut out = BTreeMap::new();
    let Some(pkgs) = doc.get("package").and_then(toml::Value::as_array) else {
        return out;
    };
    for pkg in pkgs.iter().filter_map(toml::Value::as_table) {
        if pkg.get("source").is_some() {
            continue;
        }
        let (Some(name), Some(version)) = (
            pkg.get("name").and_then(toml::Value::as_str),
            pkg.get("version").and_then(toml::Value::as_str),
        ) else {
            continue;
        };
        let deps = pkg
            .get("dependencies")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .filter_map(|dep| dep.split_whitespace().next())
            .map(str::to_owned)
            .collect();
        out.insert(name.to_owned(), (version.to_owned(), deps));
    }
    out
}

/// Admits the resolved lock under `--locked`: every external package must be one a lock
/// pins, and carry the checksum that lock records. The SDK's own lock (`bundled_lock_bytes`)
/// pins the packages the runtime brings, the user's lock the project's.
fn verify_locked_resolution(
    resolved_lock_bytes: &[u8],
    allowed_external: &BTreeSet<ExternalPkgKey>,
    bundled_lock_bytes: &[u8],
    original_user_lock: Option<&(PathBuf, Vec<u8>)>,
) -> Result<(), String> {
    let resolved_str = std::str::from_utf8(resolved_lock_bytes)
        .map_err(|e| format!("resolved Cargo.lock is not UTF-8: {e}"))?;
    let resolved_doc: toml::Table = toml::from_str(resolved_str)
        .map_err(|e| format!("cannot parse resolved Cargo.lock: {e}"))?;
    let mut resolved_external = BTreeSet::new();
    collect_external_packages_from_lock(&resolved_doc, &mut resolved_external);
    if let Some((name, version, source)) = resolved_external.difference(allowed_external).next() {
        return Err(format!(
            "Cargo resolved unlocked dependency {name} {version} ({source}) despite --locked; update and commit Cargo.lock first"
        ));
    }
    let bundled_str = std::str::from_utf8(bundled_lock_bytes)
        .map_err(|e| format!("bundled Cargo.lock is not UTF-8: {e}"))?;
    let bundled_doc: toml::Table =
        toml::from_str(bundled_str).map_err(|e| format!("cannot parse bundled Cargo.lock: {e}"))?;
    let mut pins: Vec<(String, toml::Table)> =
        vec![("the bundled runtime Cargo.lock".to_owned(), bundled_doc)];

    let user_doc = if let Some((path, expected)) = original_user_lock {
        let current = std::fs::read(path)
            .map_err(|e| format!("cannot re-read {} under --locked: {e}", path.display()))?;
        if &current != expected {
            return Err(format!(
                "Cargo modified {} despite --locked",
                path.display()
            ));
        }
        let user_str = std::str::from_utf8(expected)
            .map_err(|e| format!("{} is not UTF-8: {e}", path.display()))?;
        let user_doc: toml::Table = toml::from_str(user_str)
            .map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
        pins.push((path.display().to_string(), user_doc.clone()));
        Some((path, user_doc))
    } else {
        None
    };

    // Every lock that pins a checksum for a resolved external package must match it.
    let resolved_checksums = collect_package_checksums(&resolved_doc);
    for (origin, doc) in &pins {
        for (key, checksum) in collect_package_checksums(doc) {
            if resolved_external.contains(&key) && resolved_checksums.get(&key) != Some(&checksum) {
                let (name, version, source) = key;
                return Err(format!(
                    "{origin} pins a checksum for {name} {version} ({source}) that the resolved Cargo.lock does not carry; update and commit Cargo.lock first"
                ));
            }
        }
    }

    if let Some((path, user_doc)) = user_doc {
        let user_locals = collect_local_package_deps(&user_doc);
        let resolved_locals = collect_local_package_deps(&resolved_doc);
        for (pkg_name, (user_ver, user_deps)) in &user_locals {
            if matches!(
                pkg_name.as_str(),
                "dreamvm-assembled" | "rustler" | "dreamvm-rustler-macros"
            ) || pkg_name.starts_with("dreamvm-")
                || pkg_name == "dreamvm"
                || pkg_name.starts_with("erly-")
            {
                continue;
            }
            if let Some((resolved_ver, resolved_deps)) = resolved_locals.get(pkg_name) {
                if resolved_ver != user_ver {
                    return Err(format!(
                        "{} records {pkg_name} {user_ver}, but Cargo.toml declares {resolved_ver}; update and commit Cargo.lock first",
                        path.display()
                    ));
                }
                if let Some(unlocked_dep) = resolved_deps.difference(user_deps).next() {
                    return Err(format!(
                        "{} is out of date for {pkg_name}: dependency `{unlocked_dep}` is not recorded in Cargo.lock; update and commit Cargo.lock first",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn parse_cargo_host(output: &str) -> Option<&str> {
    output
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .filter(|target| !target.is_empty())
}

/// `--output`, then `[build] output` (relative to the manifest directory),
/// then `<manifest_dir>/build/<project.name>` with the target's executable
/// suffix (`dreamvm` when the project is unnamed).
fn resolve_output_path(
    cli: Option<&Path>,
    manifest: &BuildManifest,
    manifest_dir: &Path,
    target: &str,
) -> PathBuf {
    if let Some(output) = cli {
        return output.to_path_buf();
    }
    if let Some(output) = &manifest.build.output {
        return manifest_dir.join(output);
    }
    let name = manifest.project.name.as_deref().unwrap_or("dreamvm");
    manifest_dir
        .join("build")
        .join(format!("{name}{}", target_exe_suffix(target)))
}

fn target_exe_suffix(target: &str) -> &'static str {
    if target.contains("-windows") {
        ".exe"
    } else if target.starts_with("wasm32") {
        ".wasm"
    } else {
        ""
    }
}

fn print_built(output: &Path, manifest: &BuildManifest) {
    let shown = std::env::current_dir()
        .ok()
        .and_then(|cwd| output.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| output.to_path_buf());
    eprintln!("{}", built_summary(&shown, manifest));
}

fn built_summary(shown: &Path, manifest: &BuildManifest) -> String {
    format!(
        "built {} (profile={}, codegen={}, runtime={})",
        shown.display(),
        manifest.build.profile,
        manifest.build.codegen.as_str(),
        manifest.runtime.profile.as_str(),
    )
}

/// The project's own Cargo binary when it owns `main`: the same selection
/// `run` and `dev` make, over the already resolved build configuration.
fn rust_outer_binary(
    manifest: &BuildManifest,
    manifest_dir: &Path,
) -> Option<crate::project::CargoBinary> {
    let cargo_toml = match &manifest.rust.manifest {
        Some(path) => manifest_dir.join(path),
        None => manifest_dir.join("Cargo.toml"),
    };
    crate::project::cargo_binary_in(&cargo_toml, manifest.rust.bin.as_deref())
}

fn rust_outer_beam_fixtures(
    binary: &crate::project::CargoBinary,
    target: &str,
    locked: bool,
    rust: &ResolvedRustBuild,
) -> Result<crate::beam_fixtures::BeamFixtures, String> {
    let mut command = cargo_metadata::MetadataCommand::new();
    let mut options = vec!["--filter-platform".to_owned(), target.to_owned()];
    if locked {
        options.push("--locked".to_owned());
    }
    command
        .manifest_path(&binary.manifest)
        .other_options(options);
    if !rust.default_features {
        command.features(cargo_metadata::CargoOpt::NoDefaultFeatures);
    }
    if !rust.features.is_empty() {
        command.features(cargo_metadata::CargoOpt::SomeFeatures(
            rust.features.clone(),
        ));
    }
    let metadata = command
        .exec()
        .map_err(|error| format!("cannot resolve native Cargo dependencies: {error}"))?;
    let package = match &binary.package {
        Some(name) => metadata
            .workspace_packages()
            .into_iter()
            .find(|package| package.name.as_str() == name),
        None => metadata.root_package().or_else(|| {
            metadata
                .workspace_default_packages()
                .into_iter()
                .find(|package| {
                    package
                        .targets
                        .iter()
                        .any(|target| target.is_bin() && target.name == binary.bin)
                })
        }),
    }
    .ok_or_else(|| {
        format!(
            "Cargo did not resolve the package for binary {:?}",
            binary.bin
        )
    })?;
    crate::beam_fixtures::discover(&metadata, package)
}

/// The project context exported to a Rust-outer binary's Cargo build, with
/// the produced BEAM applications' library directories.
fn rust_outer_build_env(
    manifest: &BuildManifest,
    manifest_path: &Path,
    manifest_dir: &Path,
    produced: &beam_project::ProducedApplications,
    options: BuildOptions<'_>,
) -> Vec<(String, std::ffi::OsString)> {
    let manifest_abs =
        std::path::absolute(manifest_path).unwrap_or_else(|_| manifest_path.to_path_buf());
    let profile = options
        .profile
        .map(str::to_owned)
        .or_else(|| std::env::var("DREAMVM_PROFILE").ok())
        .unwrap_or_else(|| "prod".to_owned());
    let mut envs = vec![
        ("DREAMVM_MANIFEST".to_owned(), manifest_abs.into_os_string()),
        ("DREAMVM_PROFILE".to_owned(), profile.into()),
    ];
    if let Some(config) = options.runtime_config {
        envs.push(("DREAMVM_CONFIG".to_owned(), config.as_os_str().to_owned()));
    }
    if options.locked {
        envs.push(("DREAMVM_PROJECT_LOCKED".to_owned(), "1".into()));
    }
    let mut lib_dirs: Vec<PathBuf> = Vec::new();
    for application in produced.applications().iter().chain(&manifest.applications) {
        if let Some(lib) = manifest_dir.join(&application.path).parent()
            && !lib_dirs.iter().any(|dir| dir == lib)
        {
            lib_dirs.push(lib.to_path_buf());
        }
    }
    if let Ok(joined) = std::env::join_paths(&lib_dirs)
        && !lib_dirs.is_empty()
    {
        envs.push(("DREAMVM_BEAM_LIB_DIRS".to_owned(), joined));
    }
    envs
}

/// `cargo build` the project's own binary with the `[rust]` profile and
/// return the built executable.
fn build_rust_outer_binary(
    binary: &crate::project::CargoBinary,
    target: &str,
    locked: bool,
    rust: &ResolvedRustBuild,
    envs: &[(String, std::ffi::OsString)],
) -> Result<PathBuf, u8> {
    use std::io::BufRead as _;
    let mut command = std::process::Command::new("cargo");
    crate::project::apply_child_env(&mut command, envs);
    command
        .arg("build")
        .arg("--manifest-path")
        .arg(&binary.manifest);
    if let Some(package) = &binary.package {
        command.args(["--package", package]);
    }
    command.args([
        "--bin",
        &binary.bin,
        "--target",
        target,
        "--message-format=json-render-diagnostics",
    ]);
    if locked {
        command.arg("--locked");
    }
    apply_cargo_selection(
        &mut command,
        &rust.cargo_profile,
        &rust.features,
        rust.default_features,
    );
    apply_manifest_rustflags(&mut command, &rust.rustflags);
    let output = command
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|error| {
            eprintln!("dreamvm build: cannot run `cargo build` (is the Rust toolchain installed?): {error}");
            EXIT_BUILD_FAILED
        })?;
    if !output.status.success() {
        eprintln!("dreamvm build: `cargo build` of `{}` failed", binary.bin);
        return Err(EXIT_BUILD_FAILED);
    }
    output
        .stdout
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
        .filter(|message| {
            message.get("reason").and_then(serde_json::Value::as_str) == Some("compiler-artifact")
                && message
                    .get("target")
                    .and_then(|t| t.get("name"))
                    .and_then(serde_json::Value::as_str)
                    == Some(binary.bin.as_str())
        })
        .find_map(|message| message.get("executable")?.as_str().map(PathBuf::from))
        .ok_or_else(|| {
            eprintln!(
                "dreamvm build: `cargo build` produced no `{}` executable",
                binary.bin
            );
            EXIT_BUILD_FAILED
        })
}

fn resolve_rust_target(requested: Option<&str>) -> Result<String, u8> {
    if let Some(target) = requested {
        return Ok(target.to_string());
    }

    let output = std::process::Command::new("cargo").arg("-vV").output();
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            eprintln!(
                "dreamvm build: `cargo -vV` failed with {}; pass --target explicitly\n\
                 hint: install the Rust toolchain from https://rustup.rs and ensure `cargo` is on PATH",
                output.status
            );
            return Err(EXIT_BUILD_FAILED);
        }
        Err(error) => {
            eprintln!(
                "dreamvm build: cannot run `cargo -vV` to select the host target: {error}\n\
                 hint: install the Rust toolchain from https://rustup.rs and ensure `cargo` is on PATH"
            );
            return Err(EXIT_BUILD_FAILED);
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_cargo_host(&stdout)
        .map(str::to_string)
        .ok_or_else(|| {
            eprintln!(
                "dreamvm build: `cargo -vV` did not report a host target; pass --target explicitly"
            );
            EXIT_BUILD_FAILED
        })
}

fn validate_effective_application_identities(
    applications: &[ApplicationSection],
) -> Result<(), BuildError> {
    let mut names = std::collections::BTreeSet::new();
    for application in applications {
        if !valid_application_identity(&application.name)
            || !valid_application_identity(&application.version)
        {
            return Err(BuildError::BadApplication(format!(
                "invalid produced application identity {:?}-{:?}",
                application.name, application.version
            )));
        }
        if !names.insert(application.name.as_str()) {
            return Err(BuildError::BadApplication(format!(
                "application name {:?} is supplied more than once across explicit payloads and BEAM projects",
                application.name
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct MaterializedApplicationBundle {
    applications: Vec<dreamvm_resources::ApplicationBuildInfo>,
    bundle_sha256: Option<String>,
}

fn enforce_application_bundle_limits(
    application_count: usize,
    archive_bytes: u64,
    uncompressed_bytes: u64,
    archive_entries: usize,
) -> Result<(), BuildError> {
    if application_count > MAX_BUNDLED_APPLICATIONS {
        return Err(BuildError::BadApplication(format!(
            "bundle declares {application_count} applications; limit is {MAX_BUNDLED_APPLICATIONS}"
        )));
    }
    if archive_bytes > MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES {
        return Err(BuildError::BadApplication(format!(
            "bundle archives total {archive_bytes} bytes; limit is {MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES} bytes"
        )));
    }
    if uncompressed_bytes > MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES {
        return Err(BuildError::BadApplication(format!(
            "bundle contents total {uncompressed_bytes} uncompressed bytes; limit is {MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES} bytes"
        )));
    }
    if archive_entries > MAX_APPLICATION_BUNDLE_FILES {
        return Err(BuildError::BadApplication(format!(
            "bundle archives contain {archive_entries} files; limit is {MAX_APPLICATION_BUNDLE_FILES}"
        )));
    }
    Ok(())
}

fn manifest_rust_crate_roots(manifest: &BuildManifest, manifest_dir: &Path) -> Vec<PathBuf> {
    let mut crate_roots: Vec<PathBuf> = manifest
        .native
        .crates
        .iter()
        .filter_map(|c| {
            c.path.as_ref().map(|p| {
                if p.is_absolute() {
                    p.clone()
                } else {
                    manifest_dir.join(p)
                }
            })
        })
        .collect();
    if let Some(ref rust_manifest) = manifest.rust.manifest {
        let abs = if rust_manifest.is_absolute() {
            rust_manifest.clone()
        } else {
            manifest_dir.join(rust_manifest)
        };
        if let Some(parent) = abs.parent()
            && !crate_roots.contains(&parent.to_path_buf())
        {
            crate_roots.push(parent.to_path_buf());
        }
    }
    crate_roots
}

fn discover_user_bif_modules_for_manifest(
    manifest: &BuildManifest,
    manifest_dir: &Path,
) -> std::collections::BTreeSet<String> {
    let crate_roots = manifest_rust_crate_roots(manifest, manifest_dir);
    if crate_roots.is_empty() {
        return std::collections::BTreeSet::new();
    }
    crate::companion_discovery::discover_all_bif_module_names(&crate_roots)
}

fn resolve_companion_modules_for_manifest(
    manifest: &BuildManifest,
    manifest_dir: &Path,
) -> Result<Vec<dreamvm_build::companion_stubs::CompanionModuleInput>, BuildError> {
    match &manifest.rust.companion_modules {
        Some(explicit) if explicit.is_empty() => return Ok(Vec::new()),
        Some(explicit) => {
            let crate_roots = manifest_rust_crate_roots(manifest, manifest_dir);
            return crate::companion_discovery::discover_companion_modules(explicit, &crate_roots)
                .map_err(BuildError::BadApplication);
        }
        None => {}
    }
    let discovered = discover_user_bif_modules_for_manifest(manifest, manifest_dir);
    if discovered.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = discovered.into_iter().collect();
    let crate_roots = manifest_rust_crate_roots(manifest, manifest_dir);
    crate::companion_discovery::discover_companion_modules(&names, &crate_roots)
        .map_err(BuildError::BadApplication)
}

/// Stage companion stubs and ecosystem fixtures for the BEAM producers.
fn stage_companion_ebin(
    companions: &[dreamvm_build::companion_stubs::CompanionModuleInput],
    fixtures: &crate::beam_fixtures::BeamFixtures,
    workspace: &Path,
) -> Result<Option<PathBuf>, BuildError> {
    let ebin = workspace.join(".dreamvm/companions/ebin");
    let _ = std::fs::remove_dir_all(&ebin);
    if companions.is_empty() && fixtures.is_empty() {
        return Ok(None);
    }
    std::fs::create_dir_all(&ebin).map_err(|error| {
        BuildError::BadApplication(format!("cannot create {}: {error}", ebin.display()))
    })?;
    dreamvm_build::companion_stubs::write_companion_stubs_to_ebin(&ebin, None, companions)
        .map_err(|error| {
            BuildError::BadApplication(format!("cannot synthesize companion stubs: {error}"))
        })?;
    crate::beam_fixtures::write_to_ebin(fixtures, &ebin).map_err(BuildError::BadApplication)?;
    Ok(Some(ebin))
}

/// Pack the applications, and the `companions` staged before the producers
/// ran, into the generated crate. Files it replaces or retires stay in
/// `generation` until the caller commits it.
fn materialize_application_bundle(
    manifest: &BuildManifest,
    manifest_dir: &Path,
    crate_dir: &Path,
    companions: &[dreamvm_build::companion_stubs::CompanionModuleInput],
    fixtures: &crate::beam_fixtures::BeamFixtures,
    generation: &mut GenerationBackup,
) -> Result<MaterializedApplicationBundle, BuildError> {
    ensure_generated_subdirectory(crate_dir, &[".dreamvm"]).map_err(|error| {
        BuildError::BadApplication(format!(
            "cannot prepare generated application root {}: {error}",
            crate_dir.join(".dreamvm").display()
        ))
    })?;
    if manifest.applications.is_empty() && companions.is_empty() && fixtures.is_empty() {
        // The nonempty path publishes third-party notices beside the
        // applications; a generation with none must retire the stale ones.
        for stale in [".dreamvm/applications", ".dreamvm/notices"] {
            let stale = crate_dir.join(stale);
            generation.remove(&stale).map_err(|error| {
                BuildError::BadApplication(format!(
                    "cannot remove stale generated directory {}: {error}",
                    stale.display()
                ))
            })?;
        }
        return Ok(MaterializedApplicationBundle::default());
    }
    let destination_dir = crate_dir.join(".dreamvm/applications");
    ensure_generated_subdirectory(crate_dir, &[".dreamvm", "applications"]).map_err(|error| {
        BuildError::BadApplication(format!(
            "cannot create {}: {error}",
            destination_dir.display()
        ))
    })?;
    let standalone_stubs = if manifest.applications.is_empty() {
        companions
    } else {
        &[]
    };
    let has_companion_app = !standalone_stubs.is_empty() || !fixtures.is_empty();
    if has_companion_app
        && manifest
            .applications
            .iter()
            .any(|app| app.name == "dreamvm_companions")
    {
        return Err(BuildError::BadApplication(
            "application name dreamvm_companions is reserved for the generated companion bundle"
                .to_owned(),
        ));
    }
    let application_count = manifest.applications.len() + usize::from(has_companion_app);
    enforce_application_bundle_limits(application_count, 0, 0, 0)?;
    let mut applications = Vec::with_capacity(application_count);
    let mut expected_archives = std::collections::BTreeSet::new();
    let mut staged_archives: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let bundled_names: std::collections::BTreeSet<_> = manifest
        .applications
        .iter()
        .map(|application| application.name.as_str())
        .collect();
    let mut roots = Vec::<(PathBuf, &str)>::new();
    let mut archive_bytes = 0_u64;
    let mut uncompressed_bytes = 0_u64;
    let mut archive_entries = 0_usize;
    let mut account_archive = |application: &str, bytes: &[u8]| {
        archive_bytes = archive_bytes
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| {
                BuildError::BadApplication("bundle archive byte count overflow".to_string())
            })?;
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| {
            BuildError::BadApplication(format!(
                "cannot inspect packed archive for {:?}: {error}",
                application
            ))
        })?;
        let entry_count = archive.len();
        for index in 0..entry_count {
            let file = archive.by_index(index).map_err(|error| {
                BuildError::BadApplication(format!(
                    "cannot inspect packed archive entry for {:?}: {error}",
                    application
                ))
            })?;
            uncompressed_bytes = uncompressed_bytes.checked_add(file.size()).ok_or_else(|| {
                BuildError::BadApplication("bundle uncompressed byte count overflow".to_string())
            })?;
        }
        archive_entries = archive_entries.checked_add(entry_count).ok_or_else(|| {
            BuildError::BadApplication("bundle archive file count overflow".to_string())
        })?;
        enforce_application_bundle_limits(
            application_count,
            archive_bytes,
            uncompressed_bytes,
            archive_entries,
        )
    };
    for (idx, application) in manifest.applications.iter().enumerate() {
        let root = if application.path.is_absolute() {
            application.path.clone()
        } else {
            manifest_dir.join(&application.path)
        };
        let canonical_root = std::fs::canonicalize(&root).map_err(|error| {
            BuildError::BadApplication(format!("cannot resolve {}: {error}", root.display()))
        })?;
        if !canonical_root.is_dir() {
            return Err(BuildError::BadApplication(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        if let Some((other_root, other_name)) = roots.iter().find(|(other_root, _)| {
            canonical_root == *other_root
                || canonical_root.starts_with(other_root)
                || other_root.starts_with(&canonical_root)
        }) {
            return Err(BuildError::BadApplication(format!(
                "archive roots for {:?} ({}) and {:?} ({}) overlap",
                other_name,
                other_root.display(),
                application.name,
                canonical_root.display()
            )));
        }
        roots.push((canonical_root.clone(), application.name.as_str()));
        validate_application_resource(
            application,
            manifest.runtime.profile,
            &canonical_root,
            &bundled_names,
        )?;
        beam_project::reject_unsupported_native_assets(
            &canonical_root.join("ebin"),
            "explicit",
            false,
        )
        .map_err(producer_error_as_application_error)?;
        beam_project::reject_unsupported_native_assets(
            &canonical_root.join("priv"),
            "explicit",
            true,
        )
        .map_err(producer_error_as_application_error)?;
        let bytes = if idx == 0 && !companions.is_empty() {
            dreamvm_build::companion_stubs::pack_application_with_companions(
                &application.name,
                &application.version,
                &canonical_root,
                companions,
            )
            .map_err(|error| {
                BuildError::BadApplication(format!(
                    "cannot pack {} with companions: {error}",
                    canonical_root.display()
                ))
            })?
        } else {
            pack_application(&application.name, &application.version, &canonical_root).map_err(
                |error| {
                    BuildError::BadApplication(format!(
                        "cannot pack {}: {error}",
                        canonical_root.display()
                    ))
                },
            )?
        };
        account_archive(&application.name, &bytes)?;
        let digest = sha256_hex(&bytes);
        let destination =
            destination_dir.join(format!("{}-{}.zip", application.name, application.version));
        expected_archives.insert(destination.clone());
        staged_archives.push((destination, bytes));
        applications.push(dreamvm_resources::ApplicationBuildInfo {
            name: application.name.clone(),
            version: application.version.clone(),
            sha256: digest,
        });
    }
    if has_companion_app {
        // Removed on every exit, including the error returns below.
        let stage = tempfile::Builder::new()
            .prefix("companion_app_stage-")
            .tempdir_in(crate_dir.join(".dreamvm"))
            .map_err(|error| {
                BuildError::BadApplication(format!(
                    "cannot create the companion staging directory: {error}"
                ))
            })?;
        let stage_root = stage.path();
        let stage_ebin = stage_root.join("ebin");
        std::fs::create_dir_all(&stage_ebin).map_err(|error| {
            BuildError::BadApplication(format!("cannot create {}: {error}", stage_ebin.display()))
        })?;
        let app_file = companion_app_resource(
            standalone_stubs
                .iter()
                .map(|stub| stub.module.as_str())
                .chain(
                    fixtures
                        .keys()
                        .map(|name| name.strip_suffix(".beam").unwrap_or(name)),
                ),
        );
        std::fs::write(
            stage_ebin.join("dreamvm_companions.app"),
            app_file.as_bytes(),
        )
        .map_err(|error| {
            BuildError::BadApplication(format!("cannot write companion .app file: {error}"))
        })?;
        dreamvm_build::companion_stubs::write_companion_stubs_to_ebin(
            &stage_ebin,
            Some("dreamvm_companions"),
            standalone_stubs,
        )
        .map_err(|e| {
            BuildError::BadApplication(format!("cannot synthesize companion stubs: {e}"))
        })?;
        crate::beam_fixtures::write_to_ebin(fixtures, &stage_ebin)
            .map_err(BuildError::BadApplication)?;
        let bytes = pack_application("dreamvm_companions", "0.1.0", stage_root).map_err(|e| {
            BuildError::BadApplication(format!("cannot pack companion application: {e}"))
        })?;
        account_archive("dreamvm_companions", &bytes)?;
        let digest = sha256_hex(&bytes);
        let destination = destination_dir.join("dreamvm_companions-0.1.0.zip");
        expected_archives.insert(destination.clone());
        staged_archives.push((destination, bytes));
        applications.push(dreamvm_resources::ApplicationBuildInfo {
            name: "dreamvm_companions".to_owned(),
            version: "0.1.0".to_owned(),
            sha256: digest,
        });
    }
    // Every archive is packed and within the bundle limits before the first
    // one is published, so a packing or limit failure leaves the previous
    // generation as it was.
    // A later write, the stale-archive retirement or the notices can still
    // fail; `generation` then restores the archives replaced so far.
    for (destination, bytes) in &staged_archives {
        generation.replace(destination, bytes).map_err(|error| {
            BuildError::BadApplication(format!("cannot write {}: {error}", destination.display()))
        })?;
    }
    for stale in stale_generated_entries(&destination_dir, &expected_archives)? {
        generation
            .remove(&stale)
            .map_err(|error| stale_removal_error(&stale, &error))?;
    }
    dreamvm_build::notices::write_third_party_notices(crate_dir.join(".dreamvm/notices")).map_err(
        |error| BuildError::BadApplication(format!("cannot write third-party notices: {error}")),
    )?;
    Ok(MaterializedApplicationBundle {
        bundle_sha256: Some(sha256_hex(
            application_bundle_identity(&applications).as_bytes(),
        )),
        applications,
    })
}

/// The `.app` text of the generated application that carries companions.
/// Module names are arbitrary configured strings, so each is written as a
/// source-level atom, quoting and escaping it when it needs it.
fn companion_app_resource<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let mut modules = String::new();
    for (index, name) in names.enumerate() {
        if index > 0 {
            modules.push_str(", ");
        }
        erly_symbols::push_atom_name(&mut modules, name);
    }
    format!(
        "{{application, dreamvm_companions, [\n  {{description, \"DREAM companion modules\"}},\n  {{vsn, \"0.1.0\"}},\n  {{modules, [{modules}]}},\n  {{registered, []}},\n  {{applications, [kernel, stdlib]}}\n]}}.\n"
    )
}

/// The versioned preimage of an application bundle's provenance digest: one
/// `name<TAB>version<TAB>sha256` row per application, in bundle order. Both
/// publication paths (fresh materialization and post-shake rewrite) hash this
/// same serialization so the identity convention has one owner.
fn application_bundle_identity(applications: &[dreamvm_resources::ApplicationBuildInfo]) -> String {
    let mut identity = String::from("DREAM_APPLICATION_BUNDLE_PROVENANCE_V1\n");
    for application in applications {
        identity.push_str(&format!(
            "{}\t{}\t{}\n",
            application.name, application.version, application.sha256
        ));
    }
    identity
}

type ShakenRuntimePair = (Option<Vec<u8>>, Option<Vec<u8>>);

fn apply_tree_shaking(
    manifest: &BuildManifest,
    crate_dir: &Path,
    application_bundle: &mut MaterializedApplicationBundle,
    runtime_archives: &mut MaterializedRuntimeArchives,
    generation: &mut GenerationBackup,
) -> Result<ShakenRuntimePair, String> {
    let shake_mode = match manifest.build.shake {
        TreeShakeMode::None => return Ok((None, None)),
        TreeShakeMode::Modules => dreamvm_build::shake::ShakeMode::Modules,
        TreeShakeMode::Deep => dreamvm_build::shake::ShakeMode::Deep,
    };
    let profile = match manifest.runtime.profile {
        ManifestRuntimeProfile::None => return Ok((None, None)),
        ManifestRuntimeProfile::Minimal => dreamvm_core_code::RuntimeProfile::Minimal,
        ManifestRuntimeProfile::Otp => dreamvm_core_code::RuntimeProfile::Otp,
        ManifestRuntimeProfile::Elixir => dreamvm_core_code::RuntimeProfile::Elixir,
    };

    let mut app_inputs = Vec::with_capacity(manifest.applications.len());
    let mut remaining_archive_bytes = MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES;
    for app in &manifest.applications {
        let zip_path = crate_dir
            .join(".dreamvm/applications")
            .join(format!("{}-{}.zip", app.name, app.version));
        let zip_bytes = read_bounded_file(
            &zip_path,
            remaining_archive_bytes,
            "the remaining application bundle archive budget",
        )
        .map_err(|e| {
            format!(
                "cannot read materialized application archive {}: {e}",
                zip_path.display()
            )
        })?;
        remaining_archive_bytes -= zip_bytes.len() as u64;
        app_inputs.push(dreamvm_build::shake::AppArchiveInput {
            name: app.name.clone(),
            version: app.version.clone(),
            zip_bytes,
        });
    }

    let otp_in = matches!(
        manifest.runtime.profile,
        ManifestRuntimeProfile::Otp | ManifestRuntimeProfile::Elixir
    )
    .then(dreamvm_runner::embedded_otp_zip)
    .flatten();
    let elixir_in = (manifest.runtime.profile == ManifestRuntimeProfile::Elixir)
        .then(dreamvm_runner::embedded_elixir_zip)
        .flatten();

    let entry_module = match manifest
        .project
        .entry
        .as_deref()
        .map(dreamvm_runner::parse_project_entry)
    {
        Some(Ok(dreamvm_runner::ProjectEntry::Call { module, .. })) => Some(module),
        _ => None,
    };
    let report = dreamvm_build::shake::shake_bundle_archives(
        shake_mode,
        profile,
        &app_inputs,
        otp_in,
        elixir_in,
        &dreamvm_build::shake::ShakeRoots {
            keep_modules: &manifest.build.keep_modules,
            entry_module: entry_module.as_deref(),
            start_apps: &manifest.project.start_apps,
        },
    )
    .map_err(|e| e.to_string())?;

    // The runtime pair is content-addressed, so publishing it first only adds
    // files. The application archives, which replace files in place, follow;
    // a failure to prepare the pair then leaves the applications untouched.
    if report.otp_zip_bytes.is_some() || report.elixir_zip_bytes.is_some() {
        *runtime_archives = materialize_runtime_archives_from(
            crate_dir,
            manifest.runtime.profile,
            report.otp_zip_bytes.as_deref(),
            report.elixir_zip_bytes.as_deref(),
        )?;
    }

    if !report.apps.is_empty() {
        let mut new_app_infos = Vec::with_capacity(report.apps.len());
        for shaken in &report.apps {
            let zip_path = crate_dir
                .join(".dreamvm/applications")
                .join(format!("{}-{}.zip", shaken.name, shaken.version));
            generation
                .replace(&zip_path, &shaken.zip_bytes)
                .map_err(|e| format!("cannot write shaken {}: {e}", zip_path.display()))?;
            new_app_infos.push(dreamvm_resources::ApplicationBuildInfo {
                name: shaken.name.clone(),
                version: shaken.version.clone(),
                sha256: sha256_hex(&shaken.zip_bytes),
            });
        }
        application_bundle.bundle_sha256 = Some(sha256_hex(
            application_bundle_identity(&new_app_infos).as_bytes(),
        ));
        application_bundle.applications = new_app_infos;
    }

    Ok((report.otp_zip_bytes, report.elixir_zip_bytes))
}

fn remove_generated_directory(path: &Path) -> Result<(), BuildError> {
    match remove_generated_entry(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(BuildError::BadApplication(format!(
            "cannot remove stale generated directory {}: {error}",
            path.display()
        ))),
    }
}

/// The entries of `directory` that `expected` does not name.
fn stale_generated_entries(
    directory: &Path,
    expected: &std::collections::BTreeSet<PathBuf>,
) -> Result<Vec<PathBuf>, BuildError> {
    let inspect_error = |error: std::io::Error| {
        BuildError::BadApplication(format!(
            "cannot inspect generated application directory {}: {error}",
            directory.display()
        ))
    };
    let mut stale = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(inspect_error)? {
        let path = entry.map_err(inspect_error)?.path();
        if !expected.contains(&path) {
            stale.push(path);
        }
    }
    Ok(stale)
}

fn remove_stale_generated_entries(
    directory: &Path,
    expected: &std::collections::BTreeSet<PathBuf>,
) -> Result<(), BuildError> {
    for path in stale_generated_entries(directory, expected)? {
        remove_generated_entry(&path).map_err(|error| stale_removal_error(&path, &error))?;
    }
    Ok(())
}

fn stale_removal_error(path: &Path, error: &std::io::Error) -> BuildError {
    BuildError::BadApplication(format!(
        "cannot remove stale generated application {}: {error}",
        path.display()
    ))
}

fn producer_error_as_application_error(error: BuildError) -> BuildError {
    match error {
        BuildError::BadProducer(detail) => BuildError::BadApplication(detail),
        error => error,
    }
}

fn validate_application_resource(
    application: &ApplicationSection,
    profile: ManifestRuntimeProfile,
    root: &Path,
    bundled_names: &std::collections::BTreeSet<&str>,
) -> Result<(), BuildError> {
    let resource_path = root.join("ebin").join(format!("{}.app", application.name));
    let bytes = read_bounded_file(
        &resource_path,
        dreamvm_core_code::MAX_APP_RESOURCE_BYTES as u64,
        ".app resource limit",
    )
    .map_err(|error| {
        BuildError::BadApplication(format!("cannot read {}: {error}", resource_path.display()))
    })?;
    let resource = erly_release::app_resource::from_source_bytes(&bytes).map_err(|error| {
        BuildError::BadApplication(format!("{}: {error}", resource_path.display()))
    })?;
    if resource.name.as_str() != application.name {
        return Err(BuildError::BadApplication(format!(
            "manifest name {:?} does not match .app name {:?}",
            application.name,
            resource.name.as_str()
        )));
    }
    if profile == ManifestRuntimeProfile::Otp
        && resource
            .applications
            .iter()
            .chain(&resource.included_applications)
            .any(|dependency| dependency.as_str() == "elixir")
    {
        return Err(BuildError::BadApplication(
            ".app requires the elixir application, but [project].runtime is \"otp\"; use runtime = \"elixir\""
                .to_string(),
        ));
    }
    if matches!(
        profile,
        ManifestRuntimeProfile::None | ManifestRuntimeProfile::Minimal
    ) && let Some(dependency) = resource
        .applications
        .iter()
        .chain(&resource.included_applications)
        .find(|dependency| !bundled_names.contains(dependency.as_str()))
    {
        return Err(BuildError::BadApplication(format!(
            "{} requires application {:?}, but the minimal runtime contains only declared [[project.applications]] payloads",
            application.name,
            dependency.as_str()
        )));
    }
    match resource.vsn {
        Some(erly_release::app_resource::Vsn::Literal(ref version))
            if version == &application.version =>
        {
            Ok(())
        }
        Some(erly_release::app_resource::Vsn::Literal(version)) => {
            Err(BuildError::BadApplication(format!(
                "manifest version {:?} does not match .app version {version:?}",
                application.version
            )))
        }
        _ => Err(BuildError::BadApplication(
            ".app must contain the manifest's literal version".to_string(),
        )),
    }
}

pub(crate) fn read_bounded_file(
    path: &Path,
    limit: u64,
    limit_name: &str,
) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let metadata_size = file.metadata()?.len();
    if metadata_size > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} is {metadata_size} bytes; {limit_name} is {limit} bytes",
                path.display()
            ),
        ));
    }

    let mut bytes = Vec::with_capacity(metadata_size as usize);
    let mut bounded = std::io::Read::take(file, limit + 1);
    std::io::Read::read_to_end(&mut bounded, &mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} read back {} bytes, past the {limit_name} of {limit} bytes",
                path.display(),
                bytes.len()
            ),
        ));
    }
    Ok(bytes)
}

fn publish_artifact(built_binary: &Path, output: &Path) -> Result<(), u8> {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot create output directory {}: {error}",
            parent.display()
        );
        EXIT_BUILD_FAILED
    })?;
    let staged = tempfile::Builder::new()
        .prefix(".dreamvm-build-")
        .tempfile_in(parent)
        .map_err(|error| {
            eprintln!(
                "dreamvm build: cannot stage binary in {}: {error}",
                parent.display()
            );
            EXIT_BUILD_FAILED
        })?;
    std::fs::copy(built_binary, staged.path()).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot stage assembled binary from {} for {}: {error}",
            built_binary.display(),
            output.display()
        );
        EXIT_BUILD_FAILED
    })?;
    staged.persist(output).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot publish assembled binary to {}: {}",
            output.display(),
            error.error
        );
        EXIT_BUILD_FAILED
    })?;
    Ok(())
}

/// Arguments for the lint scan's `cargo metadata` over the generated crate. It
/// asks about the graph that was built: the generated lock is not changed
/// (`--locked`) and resolution is limited to the effective `target`.
fn cargo_metadata_args(target: &str) -> Vec<&str> {
    vec![
        "metadata",
        "--format-version",
        "1",
        "--locked",
        "--filter-platform",
        target,
    ]
}

/// Locate the on-disk source directory of each manifest-named native crate via
/// `cargo metadata` on the generated crate, so the lint warn hook can scan it.
/// Best-effort: when `cargo metadata` cannot run or its output cannot be
/// parsed, nothing is discovered (and the build says so); a named crate the
/// graph does not contain is skipped while the discovered ones are still
/// returned.
/// The note printed when the native lint warning scan cannot run and the
/// build continues without it.
fn lint_scan_skipped_note(reason: &str) -> String {
    format!("dreamvm build: native lint warning scan skipped: {reason}")
}

fn locate_native_sources(
    crate_dir: &Path,
    manifest: &BuildManifest,
    target: &str,
) -> Vec<(String, PathBuf)> {
    let names: std::collections::HashSet<&str> = manifest
        .native
        .crates
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    let output = std::process::Command::new("cargo")
        .args(cargo_metadata_args(target))
        .current_dir(crate_dir)
        .output();
    let stdout = match output {
        Ok(o) if o.status.success() => o.stdout,
        _ => {
            eprintln!("{}", lint_scan_skipped_note("`cargo metadata` failed"));
            return Vec::new();
        }
    };
    let meta: serde_json::Value = match serde_json::from_slice(&stdout) {
        Ok(v) => v,
        Err(_) => {
            eprintln!(
                "{}",
                lint_scan_skipped_note("unreadable `cargo metadata` output")
            );
            return Vec::new();
        }
    };
    let mut result = Vec::new();
    if let Some(packages) = meta.get("packages").and_then(|p| p.as_array()) {
        for pkg in packages {
            let name = pkg.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if !names.contains(name) {
                continue;
            }
            if let Some(dir) = pkg
                .get("manifest_path")
                .and_then(|m| m.as_str())
                .and_then(|mp| Path::new(mp).parent())
            {
                result.push((name.to_string(), dir.to_path_buf()));
            }
        }
    }
    result
}

const BUILD_SCRATCH_ENV: &str = "DREAMVM_BUILD_SCRATCH_DIR";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildScratchSource {
    Cli,
    Environment,
    XdgCache,
    HomeCache,
}

impl std::fmt::Display for BuildScratchSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Cli => "--scratch-dir",
            Self::Environment => BUILD_SCRATCH_ENV,
            Self::XdgCache => "XDG_CACHE_HOME",
            Self::HomeCache => "HOME",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BuildScratchSelection {
    root: PathBuf,
    source: BuildScratchSource,
}

/// A generated-crate directory: either a caller-owned `--eject` path or a
/// self-cleaning workspace under the user's build scratch root.
enum CrateDir {
    Ejected(PathBuf),
    Temp {
        dir: tempfile::TempDir,
        scratch_root: PathBuf,
    },
}

impl CrateDir {
    fn path(&self) -> &Path {
        match self {
            CrateDir::Ejected(p) => p,
            CrateDir::Temp { dir, .. } => dir.path(),
        }
    }

    fn scratch_root(&self) -> Option<&Path> {
        match self {
            CrateDir::Ejected(_) => None,
            CrateDir::Temp { scratch_root, .. } => Some(scratch_root),
        }
    }
}

struct SharedTargetLock {
    _file: std::fs::File,
}

/// The note printed while another build already holds the shared target lock.
fn build_cache_lock_wait_note(lock_path: &Path) -> String {
    format!(
        "dreamvm build: waiting for the build cache lock {} (another dreamvm build holds it)",
        lock_path.display()
    )
}

fn acquire_shared_target_lock(scratch_root: &Path) -> Result<SharedTargetLock, u8> {
    let lock_path = scratch_root.join("cargo-target.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| {
            eprintln!(
                "dreamvm build: cannot open build cache lock {}: {error}",
                lock_path.display()
            );
            EXIT_BUILD_FAILED
        })?;
    // The blocking lock serializes output custody for the whole build. Say
    // when another build already holds it, so the wait is not silent.
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            eprintln!("{}", build_cache_lock_wait_note(&lock_path));
            file.lock().map_err(|error| {
                eprintln!(
                    "dreamvm build: cannot lock build cache {}: {error}",
                    lock_path.display()
                );
                EXIT_BUILD_FAILED
            })?;
        }
        Err(std::fs::TryLockError::Error(error)) => {
            eprintln!(
                "dreamvm build: cannot lock build cache {}: {error}",
                lock_path.display()
            );
            return Err(EXIT_BUILD_FAILED);
        }
    }
    Ok(SharedTargetLock { _file: file })
}

fn select_build_scratch_root(
    explicit: Option<&Path>,
    configured: Option<&std::ffi::OsStr>,
    xdg_cache_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<BuildScratchSelection, String> {
    if let Some(root) = explicit {
        if root.as_os_str().is_empty() {
            return Err("--scratch-dir requires a non-empty path".to_string());
        }
        return Ok(BuildScratchSelection {
            root: root.to_path_buf(),
            source: BuildScratchSource::Cli,
        });
    }
    if let Some(root) = configured {
        if root.is_empty() {
            return Err(format!(
                "{BUILD_SCRATCH_ENV} is empty; set it to a directory or remove it"
            ));
        }
        return Ok(BuildScratchSelection {
            root: PathBuf::from(root),
            source: BuildScratchSource::Environment,
        });
    }
    if let Some(root) = xdg_cache_home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "XDG_CACHE_HOME must be an absolute path, got {}; pass --scratch-dir DIR or set {BUILD_SCRATCH_ENV}",
                root.display()
            ));
        }
        return Ok(BuildScratchSelection {
            root: root.join("dreamvm/build"),
            source: BuildScratchSource::XdgCache,
        });
    }
    if let Some(root) = home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "HOME must be an absolute path, got {}; pass --scratch-dir DIR or set {BUILD_SCRATCH_ENV}",
                root.display()
            ));
        }
        return Ok(BuildScratchSelection {
            root: root.join(".cache/dreamvm/build"),
            source: BuildScratchSource::HomeCache,
        });
    }
    Err(format!(
        "cannot choose a build scratch directory because XDG_CACHE_HOME and HOME are unset; pass --scratch-dir DIR or set {BUILD_SCRATCH_ENV}"
    ))
}

fn configured_build_scratch_root(explicit: Option<&Path>) -> Result<BuildScratchSelection, String> {
    let configured = std::env::var_os(BUILD_SCRATCH_ENV);
    let xdg_cache_home = std::env::var_os("XDG_CACHE_HOME");
    let home = std::env::var_os("HOME");
    select_build_scratch_root(
        explicit,
        configured.as_deref(),
        xdg_cache_home.as_deref(),
        home.as_deref(),
    )
}

fn resolve_crate_dir(eject: Option<&Path>, scratch: Option<&Path>) -> Result<CrateDir, String> {
    match eject {
        Some(dir) => {
            match std::fs::symlink_metadata(dir) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(format!(
                        "ejected build directory {} is a symlink; choose a real directory",
                        dir.display()
                    ));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(format!(
                        "ejected build path {} is not a directory",
                        dir.display()
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir_all(dir).map_err(|error| {
                        format!(
                            "cannot create ejected build directory {}: {error}",
                            dir.display()
                        )
                    })?;
                }
                Err(error) => {
                    return Err(format!(
                        "cannot inspect ejected build directory {}: {error}",
                        dir.display()
                    ));
                }
            }
            Ok(CrateDir::Ejected(dir.to_path_buf()))
        }
        None => {
            let selection = configured_build_scratch_root(scratch)?;
            let root = std::path::absolute(&selection.root).map_err(|error| {
                format!(
                    "cannot resolve build scratch directory {} selected by {}: {error}",
                    selection.root.display(),
                    selection.source
                )
            })?;
            std::fs::create_dir_all(&root).map_err(|error| {
                format!(
                    "cannot create build scratch directory {} selected by {}: {error}",
                    root.display(),
                    selection.source
                )
            })?;
            tempfile::Builder::new()
                .prefix("dreamvm-build-")
                .tempdir_in(&root)
                .map(|dir| CrateDir::Temp {
                    dir,
                    scratch_root: root.clone(),
                })
                .map_err(|error| {
                    format!(
                        "cannot create build workspace in {} selected by {}: {error}",
                        root.display(),
                        selection.source
                    )
                })
        }
    }
}

/// Writes `bytes` to `path` through `generation`, which restores the previous file if the
/// build fails before it commits.
fn write_generated_file(
    generation: &mut GenerationBackup,
    path: &Path,
    bytes: &[u8],
) -> Result<(), u8> {
    generation.replace(path, bytes).map_err(|e| {
        eprintln!("dreamvm build: cannot write {}: {e}", path.display());
        EXIT_BUILD_FAILED
    })
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), u8> {
    write_bytes_if_changed(path, bytes)
        .map(|_| ())
        .map_err(|e| {
            eprintln!("dreamvm build: cannot write {}: {e}", path.display());
            EXIT_BUILD_FAILED
        })
}

/// Ensure generated directory components are real directories.
///
/// Ejected trees are caller-owned and may survive many builds. Replacing a
/// symlinked generated component keeps later writes and stale-file pruning
/// inside that tree instead of following the link to an unrelated directory.
fn ensure_generated_subdirectory(root: &Path, components: &[&str]) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("generated root {} is not a real directory", root.display()),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(root)?;
        }
        Err(error) => return Err(error),
    }
    let mut directory = root.to_path_buf();
    for component in components {
        directory.push(component);
        match std::fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.file_type().is_dir() => continue,
            Ok(_) => remove_generated_entry(&directory)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        std::fs::create_dir(&directory)?;
    }
    Ok(directory)
}

fn make_generated_entry_writable(path: &Path, metadata: &std::fs::Metadata) -> std::io::Result<()> {
    if !metadata.permissions().readonly() {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let required = if metadata.is_dir() { 0o700 } else { 0o200 };
        permissions.set_mode(permissions.mode() | required);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)
}

/// Remove one generated entry without following symlinks.
/// Removes a generated file if it exists.
fn remove_generated_file(path: &Path) -> Result<(), String> {
    match remove_generated_entry(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot remove stale generated file {}: {error}",
            path.display()
        )),
    }
}

fn remove_generated_entry(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        if !metadata.file_type().is_symlink() {
            make_generated_entry_writable(path, &metadata)?;
        }
        return std::fs::remove_file(path);
    }

    make_generated_entry_writable(path, &metadata)?;
    for entry in std::fs::read_dir(path)? {
        remove_generated_entry(&entry?.path())?;
    }
    std::fs::remove_dir(path)
}

/// Backs up generated files before a build replaces or removes them, so an
/// ejected crate that built before keeps working when a later step fails.
///
/// Dropping the backup without [`GenerationBackup::commit`] puts every saved
/// file back and deletes what the failed build created. Every file of the
/// ejected crate that a build writes goes through it, and commit comes once the
/// last consumer of the generation (`main.rs`) is written and `cargo fetch` has
/// resolved it. Files the new generation retires are deleted only after the
/// commit, so a failed build leaves the previous one complete. The guard
/// handles errors; it cannot undo a killed process.
struct GenerationBackup {
    root: PathBuf,
    backups: Option<tempfile::TempDir>,
    /// Each saved path with where its previous entry went, newest last.
    saved: Vec<(PathBuf, Option<PathBuf>)>,
}

impl GenerationBackup {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            backups: None,
            saved: Vec::new(),
        }
    }

    /// Writes `bytes` to `path`, keeping the previous entry. Identical content
    /// is left untouched, with its metadata.
    fn replace(&mut self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        if generated_file_holds(path, bytes)? {
            return Ok(());
        }
        self.save(path)?;
        write_bytes_if_changed(path, bytes).map(|_| ())
    }

    /// Keeps a copy of the file at `path` for rollback and leaves it in place, for a file a
    /// later step (`cargo fetch`) may rewrite itself. Rollback puts the copy back.
    fn snapshot(&mut self, path: &Path) -> std::io::Result<()> {
        match std::fs::symlink_metadata(path) {
            Ok(_) => {
                let backup = self.backup_path()?;
                std::fs::copy(path, &backup)?;
                self.saved.push((path.to_path_buf(), Some(backup)));
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.saved.push((path.to_path_buf(), None));
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Removes `path` (a file, directory or symlink), keeping it for rollback.
    fn remove(&mut self, path: &Path) -> std::io::Result<()> {
        match std::fs::symlink_metadata(path) {
            Ok(_) => self.save(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Moves the current entry at `path`, if any, into the backup directory.
    fn save(&mut self, path: &Path) -> std::io::Result<()> {
        match std::fs::symlink_metadata(path) {
            Ok(_) => {
                let backup = self.backup_path()?;
                std::fs::rename(path, &backup)?;
                self.saved.push((path.to_path_buf(), Some(backup)));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.saved.push((path.to_path_buf(), None));
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Where the next saved entry goes: a fresh name in the backup directory, created on first use.
    fn backup_path(&mut self) -> std::io::Result<PathBuf> {
        let backups = match &mut self.backups {
            Some(backups) => backups,
            none => {
                let parent = ensure_generated_subdirectory(&self.root, &[".dreamvm"])?;
                none.insert(
                    tempfile::Builder::new()
                        .prefix("rollback-")
                        .tempdir_in(parent)?,
                )
            }
        };
        Ok(backups.path().join(self.saved.len().to_string()))
    }

    /// Keeps the new generation and discards the backups.
    fn commit(mut self) {
        self.saved.clear();
    }
}

impl Drop for GenerationBackup {
    fn drop(&mut self) {
        let mut restored = true;
        while let Some((path, backup)) = self.saved.pop() {
            match remove_generated_entry(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    eprintln!(
                        "dreamvm build: cannot discard {} while restoring the previous generation: {error}",
                        path.display()
                    );
                    restored = false;
                    continue;
                }
            }
            if let Some(backup) = backup
                && let Err(error) = std::fs::rename(&backup, &path)
            {
                eprintln!(
                    "dreamvm build: cannot restore {} from {}: {error}",
                    path.display(),
                    backup.display()
                );
                restored = false;
            }
        }
        if !restored && let Some(backups) = self.backups.take() {
            // The previous files stay recoverable by hand.
            let _ = backups.keep();
        }
    }
}

/// Whether `path` is a regular file holding exactly `bytes`.
fn generated_file_holds(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() && metadata.len() == bytes.len() as u64 => {
            Ok(std::fs::read(path)?.as_slice() == bytes)
        }
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn write_bytes_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    if generated_file_holds(path, bytes)? {
        return Ok(false);
    }
    let existing = match std::fs::symlink_metadata(path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("generated path {} has no parent", path.display()),
        )
    })?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut staged, bytes)?;
    set_generated_replacement_permissions(staged.path(), existing.as_ref())?;

    if let Some(metadata) = existing
        .as_ref()
        .filter(|metadata| metadata.file_type().is_file())
    {
        // Renaming over a file needs no write access to it on Unix, so the old
        // file keeps its mode until the replacement is published.
        #[cfg(unix)]
        {
            let _ = metadata;
            staged.persist(path).map_err(|error| error.error)?;
        }
        // Windows refuses to rename over a read-only file, so the old file
        // moves aside first and returns, mode and all, if publication fails.
        #[cfg(not(unix))]
        {
            persist_over_existing(staged, path, metadata)?;
        }
    } else {
        if existing.is_some() {
            remove_generated_entry(path)?;
        }
        staged.persist(path).map_err(|error| error.error)?;
    }
    Ok(true)
}

/// Publishes `staged` over the existing regular file `path` on platforms that
/// cannot rename over a read-only file. The old file moves to a sibling backup
/// first; a failed publication puts it back with its original permissions.
#[cfg(not(unix))]
fn persist_over_existing(
    staged: tempfile::NamedTempFile,
    path: &Path,
    existing: &std::fs::Metadata,
) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("generated path {} has no parent", path.display()),
        )
    })?;
    let mut backup = tempfile::Builder::new()
        .prefix(".replaced-")
        .tempfile_in(parent)?
        .into_temp_path();
    make_generated_entry_writable(path, existing)?;
    if let Err(error) = std::fs::rename(path, &backup) {
        let _ = std::fs::set_permissions(path, existing.permissions());
        return Err(error);
    }
    match staged.persist(path) {
        Ok(_) => {
            // `backup` is removed when its `TempPath` drops.
            Ok(())
        }
        Err(error) => {
            if std::fs::rename(&backup, path).is_err() {
                // The backup is the only copy left; dropping its `TempPath` would delete it.
                backup.disable_cleanup(true);
            }
            let _ = std::fs::set_permissions(path, existing.permissions());
            Err(error.error)
        }
    }
}

fn set_generated_replacement_permissions(
    path: &Path,
    existing: Option<&std::fs::Metadata>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = existing
            .filter(|metadata| metadata.file_type().is_file())
            .map_or(0o644, |metadata| metadata.permissions().mode() | 0o200);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        if let Some(metadata) = existing {
            let mut permissions = metadata.permissions();
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions)?;
        }
        Ok(())
    }
}

/// Shell out to cargo in `dir`. The generator never links cargo -- it drives
/// it, and the child inherits this process's stdout and stderr.
fn run_cargo(dir: &Path, args: &[&str]) -> Result<(), u8> {
    let status = std::process::Command::new("cargo")
        .args(args)
        .current_dir(dir)
        .status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => {
            eprintln!("dreamvm build: `cargo {}` failed with {s}", args.join(" "));
            Err(EXIT_BUILD_FAILED)
        }
        Err(e) => {
            eprintln!(
                "dreamvm build: cannot run `cargo {}` (is the Rust toolchain installed?): {e}",
                args.join(" ")
            );
            Err(EXIT_BUILD_FAILED)
        }
    }
}

/// Arguments for `cargo fetch` of the generated crate's dependencies for `target`.
fn cargo_fetch_args(target: &str, locked: bool) -> Vec<&str> {
    let mut args = vec!["fetch"];
    if locked {
        args.push("--locked");
    }
    args.extend(["--target", target]);
    args
}

fn cargo_driver_program_and_subcommand(tool: RustBuildTool) -> (&'static str, &'static str) {
    match tool {
        RustBuildTool::Cargo => ("cargo", "build"),
        RustBuildTool::Zigbuild => ("cargo", "zigbuild"),
        RustBuildTool::Cross => ("cross", "build"),
    }
}

fn cargo_build_args<'a>(
    target: &'a str,
    locked: bool,
    target_dir: &'a Path,
    rust: &'a ResolvedRustBuild,
) -> Vec<&'a std::ffi::OsStr> {
    let (_, subcommand) = cargo_driver_program_and_subcommand(rust.build_tool);
    let mut args = vec![std::ffi::OsStr::new(subcommand)];
    match rust.cargo_profile.as_str() {
        "release" => args.push(std::ffi::OsStr::new("--release")),
        "dev" => {}
        custom => {
            args.push(std::ffi::OsStr::new("--profile"));
            args.push(std::ffi::OsStr::new(custom));
        }
    }
    if locked {
        args.push(std::ffi::OsStr::new("--locked"));
    }
    args.extend([
        std::ffi::OsStr::new("--target-dir"),
        target_dir.as_os_str(),
        std::ffi::OsStr::new("--target"),
        std::ffi::OsStr::new(target),
        std::ffi::OsStr::new("--message-format=json-render-diagnostics"),
    ]);
    args
}

fn run_cargo_build_with_rust(
    dir: &Path,
    target: &str,
    locked: bool,
    rust: &ResolvedRustBuild,
) -> Result<PathBuf, u8> {
    run_cargo_build_in_target(dir, target, locked, Path::new("target"), rust)
}

/// Build the generated executable and return Cargo's reported artifact path.
///
/// Reading the `compiler-artifact` message avoids guessing platform suffixes
/// such as `.exe` or `.wasm`, and remains correct for targets whose output
/// layout differs from the host.
fn run_cargo_build_in_target(
    dir: &Path,
    target: &str,
    locked: bool,
    target_dir: &Path,
    rust: &ResolvedRustBuild,
) -> Result<PathBuf, u8> {
    use std::process::Stdio;

    let (program, subcommand) = cargo_driver_program_and_subcommand(rust.build_tool);
    let mut command = std::process::Command::new(program);
    command
        .args(cargo_build_args(target, locked, target_dir, rust))
        .current_dir(dir)
        .stdout(Stdio::piped());
    // Cargo leads its own process group, so stopping it can stop the compilers and build
    // scripts it started too.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    apply_manifest_rustflags(&mut command, &rust.rustflags);
    let mut child = command.spawn().map_err(|error| {
        eprintln!(
            "dreamvm build: cannot run `{program} {subcommand}` (is the Rust toolchain installed?): {error}"
        );
        EXIT_BUILD_FAILED
    })?;
    let executable = read_cargo_messages(&mut child, &format!("{program} {subcommand}"))?;
    let status = child.wait().map_err(|error| {
        eprintln!("dreamvm build: cannot wait for `{program} {subcommand}`: {error}");
        EXIT_BUILD_FAILED
    })?;
    if !status.success() {
        eprintln!("dreamvm build: `{program} {subcommand} --target {target}` failed with {status}");
        return Err(EXIT_BUILD_FAILED);
    }
    executable.ok_or_else(|| {
        eprintln!(
            "dreamvm build: `{program} {subcommand}` completed without reporting the generated \
             dreamvm executable"
        );
        EXIT_BUILD_FAILED
    })
}

/// Stream Cargo's JSON messages from `child`'s piped stdout, forwarding
/// diagnostics, and return the generated executable it reported.
///
/// A read error stops Cargo and what it started, and reaps it, before returning, so no output
/// termination path leaves a compiler or build script writing into a build that is being
/// rolled back.
fn read_cargo_messages(
    child: &mut std::process::Child,
    driver: &str,
) -> Result<Option<PathBuf>, u8> {
    use std::io::BufRead as _;

    let Some(stdout) = child.stdout.take() else {
        stop_cargo(child);
        eprintln!("dreamvm build: `{driver}` output pipe was not available");
        return Err(EXIT_BUILD_FAILED);
    };
    let mut executable = None;
    for line in std::io::BufReader::new(stdout).lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                stop_cargo(child);
                eprintln!("dreamvm build: cannot read `{driver}` output: {error}");
                return Err(EXIT_BUILD_FAILED);
            }
        };
        let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) else {
            println!("{line}");
            continue;
        };
        match message.get("reason").and_then(serde_json::Value::as_str) {
            Some("compiler-message") => {
                if let Some(rendered) = message
                    .get("message")
                    .and_then(|message| message.get("rendered"))
                    .and_then(serde_json::Value::as_str)
                {
                    eprint!("{rendered}");
                }
            }
            Some("compiler-artifact") if is_generated_binary_artifact(&message) => {
                executable = message
                    .get("executable")
                    .and_then(serde_json::Value::as_str)
                    .map(PathBuf::from);
            }
            _ => {}
        }
    }
    Ok(executable)
}

/// Kills Cargo's process group (Cargo leads it, see [`run_cargo_build_in_target`]) and reaps
/// Cargo itself. The child is reaped only afterwards, so its group id cannot have been reused.
fn stop_cargo(child: &mut std::process::Child) {
    #[cfg(unix)]
    let _ = rustix::process::kill_process_group(
        rustix::process::Pid::from_child(child),
        rustix::process::Signal::KILL,
    );
    let _ = child.kill();
    let _ = child.wait();
}

fn is_generated_binary_artifact(message: &serde_json::Value) -> bool {
    message.get("target").is_some_and(|target| {
        target.get("name").and_then(serde_json::Value::as_str) == Some("dreamvm")
            && target
                .get("kind")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bin")))
    }) && message
        .get("executable")
        .is_some_and(|path| !path.is_null())
}

#[cfg(test)]
mod tests {
    #[test]
    fn interpreter_otp_pin_matches_the_mise_pin() {
        assert_eq!(
            dreamvm_host_runtime::config::pinned_otp_version(),
            dreamvm_core_code::SUPPORTED_OTP_RELEASE,
            "bump dreamvm-host-runtime's PINNED_OTP_VERSION together with mise.toml"
        );
    }

    use super::*;

    fn write_config_for_test(
        crate_dir: &Path,
        archives: &MaterializedRuntimeArchives,
        sdk_patches: &str,
    ) -> Result<(), String> {
        let mut generation = GenerationBackup::new(crate_dir);
        write_generated_cargo_config(crate_dir, archives, sdk_patches, &mut generation)?;
        generation.commit();
        Ok(())
    }

    fn materialize_for_test(
        manifest: &BuildManifest,
        manifest_dir: &Path,
        crate_dir: &Path,
    ) -> Result<MaterializedApplicationBundle, BuildError> {
        let companions = resolve_companion_modules_for_manifest(manifest, manifest_dir)?;
        let mut generation = GenerationBackup::new(crate_dir);
        let bundle = materialize_application_bundle(
            manifest,
            manifest_dir,
            crate_dir,
            &companions,
            &Default::default(),
            &mut generation,
        )?;
        generation.commit();
        Ok(bundle)
    }

    fn test_target_root() -> PathBuf {
        std::env::current_exe()
            .expect("test executable")
            .ancestors()
            .nth(3)
            .expect("Cargo target root")
            .to_path_buf()
    }

    fn cargo_test_tempdir() -> std::io::Result<tempfile::TempDir> {
        let scratch = test_target_root().join("dreamvm-cli-test-scratch");
        std::fs::create_dir_all(&scratch)?;
        tempfile::Builder::new()
            .prefix("build-cmd-")
            .tempdir_in(scratch)
    }

    fn run_generated_cargo_build(dir: &Path, target: &str, locked: bool) -> Result<PathBuf, u8> {
        let target_dir = test_target_root().join("generated-cargo-builds");
        std::fs::create_dir_all(&target_dir).map_err(|error| {
            eprintln!(
                "dreamvm build test: cannot create generated Cargo target {}: {error}",
                target_dir.display()
            );
            EXIT_BUILD_FAILED
        })?;
        run_cargo_build_in_target(
            dir,
            target,
            locked,
            &target_dir,
            &ResolvedRustBuild::default(),
        )
    }

    const SAMPLE: &str = r#"
        [project]
        name = "sample_app"
        runtime = "elixir"

        [build]
        snapshot = false
    "#;

    fn sample_manifest_with_natives() -> BuildManifest {
        let mut m = BuildManifest::parse(SAMPLE).expect("parses");
        m.native.crates = vec![
            CrateEntry {
                name: "ex_tokenize_native".to_owned(),
                crate_name: "ex_tokenize_native".to_owned(),
                version: Some("1.3.0".to_owned()),
                git: None,
                path: None,
                rev: None,
                features: vec!["unicode".to_owned()],
                default_features: false,
                rustler_shim: false,
                uses_dreamvm_nif: false,
                uses_dreamvm_core_bif: false,
                sdk_path_deps: Vec::new(),
            },
            CrateEntry {
                name: "acme_hsm".to_owned(),
                crate_name: "acme_hsm".to_owned(),
                version: None,
                git: Some("https://example.com/acme_hsm.git".to_owned()),
                path: None,
                rev: Some("abc123".to_owned()),
                features: Vec::new(),
                default_features: true,
                rustler_shim: false,
                uses_dreamvm_nif: false,
                uses_dreamvm_core_bif: false,
                sdk_path_deps: Vec::new(),
            },
        ];
        m
    }

    #[test]
    fn manifest_parses_unified_dream_toml_and_native_source_labels() {
        let m = sample_manifest_with_natives();
        assert_eq!(m.runtime.profile, ManifestRuntimeProfile::Elixir);
        assert_eq!(m.native.crates.len(), 2);
        assert_eq!(m.native.crates[0].name, "ex_tokenize_native");
        assert_eq!(m.native.crates[0].features, ["unicode"]);
        assert!(!m.native.crates[0].default_features);
        assert_eq!(m.native.crates[0].source_label(), "1.3.0");
        assert_eq!(
            m.native.crates[1].source_label(),
            "git:https://example.com/acme_hsm.git#abc123"
        );
    }

    #[test]
    fn runtime_profiles_and_codegen_generate_exact_runner_features() {
        for (profile, mut expected) in [
            (
                "none",
                vec![
                    "actors",
                    "fiber",
                    "alloc-jemalloc",
                    "cli",
                    "global-allocator",
                ],
            ),
            (
                "minimal",
                vec!["server", "alloc-jemalloc", "cli", "global-allocator"],
            ),
            (
                "otp",
                vec![
                    "server",
                    "alloc-jemalloc",
                    "cli",
                    "global-allocator",
                    "embedded-otp",
                ],
            ),
            (
                "elixir",
                vec![
                    "server",
                    "alloc-jemalloc",
                    "cli",
                    "global-allocator",
                    "embedded-otp",
                    "embedded-elixir",
                ],
            ),
        ] {
            if cfg!(feature = "test-observability") {
                expected.push("test-observability");
            }
            let manifest =
                BuildManifest::parse(&format!("[project]\nruntime = {profile:?}\n")).unwrap();
            let generated = generate_cargo_toml(&manifest, Path::new("/tmp"), Path::new("/tmp"));
            assert!(!generated.contains("dreamvm-cli ="), "{generated}");
            let dependency = generated
                .lines()
                .find(|line| line.starts_with("dreamvm-runner ="))
                .unwrap();
            assert!(!dependency.contains("\"unsafe-arena\""), "{dependency}");
            assert!(!dependency.contains("\"unsafe-jit\""), "{dependency}");

            // The parsed `dreamvm-runner` entry carries exactly this feature
            // set, in this order: no dropped, reordered, or extra token.
            let doc: toml::Table =
                toml::from_str(&generated).expect("the generated manifest is valid TOML");
            let runner = doc
                .get("dependencies")
                .and_then(|deps| deps.get("dreamvm-runner"))
                .and_then(|runner| runner.as_table())
                .expect("the generated manifest declares dreamvm-runner");
            let emitted: Vec<String> = runner
                .get("features")
                .and_then(|features| features.as_array())
                .expect("the runner entry names its features")
                .iter()
                .map(|feature| {
                    feature
                        .as_str()
                        .expect("feature names are strings")
                        .to_owned()
                })
                .collect();
            assert_eq!(
                emitted, expected,
                "features emitted for the {profile} profile"
            );
            assert!(!dependency.contains("embedded-source"), "{dependency}");
        }

        let aot_only = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[build]\ncodegen = \"aot-only\"\nallocator = \"system\"\n",
        )
        .unwrap();
        let aot_toml = generate_cargo_toml(&aot_only, Path::new("/tmp"), Path::new("/tmp"));
        let dep = aot_toml
            .lines()
            .find(|line| line.starts_with("dreamvm-runner ="))
            .unwrap();
        assert!(dep.contains("\"aot\""), "{dep}");
        assert!(
            dep.contains("\"grains\""),
            "aot-only keeps the server preset's grain runtime: {dep}"
        );
        assert!(!dep.contains("\"jit\""), "aot-only must omit jit: {dep}");
        assert!(
            !dep.contains("\"server\""),
            "aot-only must expand server without jit: {dep}"
        );
        assert!(!dep.contains("alloc-jemalloc"), "{dep}");
        assert!(dep.contains("\"global-allocator\""), "{dep}");
    }

    #[test]
    fn build_target_is_a_triple_not_a_path() {
        assert_eq!(
            parse_target_triple("x86_64-unknown-linux-musl"),
            Ok("x86_64-unknown-linux-musl".to_string())
        );
        assert_eq!(
            parse_target_triple("thumbv8m.main-none-eabi"),
            Ok("thumbv8m.main-none-eabi".to_string())
        );
        assert!(parse_target_triple("../target.json").is_err());
        assert!(parse_target_triple("x86_64/unknown").is_err());
        assert!(parse_target_triple("").is_err());
    }

    #[test]
    fn build_scratch_defaults_to_the_user_cache_directory() {
        let xdg = select_build_scratch_root(
            None,
            None,
            Some(std::ffi::OsStr::new("/var/cache/alice")),
            Some(std::ffi::OsStr::new("/home/alice")),
        )
        .unwrap();
        assert_eq!(xdg.root, Path::new("/var/cache/alice/dreamvm/build"));
        assert_eq!(xdg.source, BuildScratchSource::XdgCache);

        let home =
            select_build_scratch_root(None, None, None, Some(std::ffi::OsStr::new("/home/alice")))
                .unwrap();
        assert_eq!(home.root, Path::new("/home/alice/.cache/dreamvm/build"));
        assert_eq!(home.source, BuildScratchSource::HomeCache);
    }

    #[test]
    fn build_scratch_override_precedence_is_cli_then_environment() {
        let cli = select_build_scratch_root(
            Some(Path::new("build/scratch")),
            Some(std::ffi::OsStr::new("/env/scratch")),
            Some(std::ffi::OsStr::new("/xdg")),
            Some(std::ffi::OsStr::new("/home/alice")),
        )
        .unwrap();
        assert_eq!(cli.root, Path::new("build/scratch"));
        assert_eq!(cli.source, BuildScratchSource::Cli);

        let environment = select_build_scratch_root(
            None,
            Some(std::ffi::OsStr::new("/env/scratch")),
            Some(std::ffi::OsStr::new("/xdg")),
            Some(std::ffi::OsStr::new("/home/alice")),
        )
        .unwrap();
        assert_eq!(environment.root, Path::new("/env/scratch"));
        assert_eq!(environment.source, BuildScratchSource::Environment);
    }

    #[test]
    fn generated_build_workspace_is_removed_when_its_owner_drops() {
        let scratch = cargo_test_tempdir().unwrap();
        let workspace = resolve_crate_dir(None, Some(scratch.path())).unwrap();
        let workspace_path = workspace.path().to_path_buf();

        assert_eq!(workspace_path.parent(), Some(scratch.path()));
        assert!(workspace_path.is_dir());
        drop(workspace);
        assert!(!workspace_path.exists());
        assert!(scratch.path().is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn ejected_build_rejects_a_symlink_root_without_touching_its_target() {
        use std::os::unix::fs::symlink;

        let temp = cargo_test_tempdir().unwrap();
        let outside = temp.path().join("outside");
        let eject = temp.path().join("ejected");
        std::fs::create_dir(&outside).unwrap();
        let sentinel = outside.join("keep-me");
        std::fs::write(&sentinel, b"outside").unwrap();
        symlink(&outside, &eject).unwrap();

        let error = match resolve_crate_dir(Some(&eject), None) {
            Ok(_) => panic!("symlinked eject root must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("is a symlink"), "{error}");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"outside");
    }

    #[test]
    fn build_scratch_errors_explain_how_to_configure_it() {
        let error = select_build_scratch_root(None, None, None, None).unwrap_err();
        assert!(error.contains("--scratch-dir"));
        assert!(error.contains(BUILD_SCRATCH_ENV));

        let error = select_build_scratch_root(
            None,
            None,
            Some(std::ffi::OsStr::new("relative/cache")),
            None,
        )
        .unwrap_err();
        assert!(error.contains("XDG_CACHE_HOME must be an absolute path"));
    }

    #[cfg(unix)]
    #[test]
    fn cargo_output_read_error_stops_and_reaps_the_child_and_its_descendants() {
        use std::os::unix::process::CommandExt as _;
        use std::process::Stdio;
        let scratch = tempfile::tempdir().unwrap();
        let pid_file = scratch.path().join("descendant.pid");
        // The descendant outlives a kill of the shell alone, as a build script outlives Cargo.
        let script = format!(
            "sleep 30 & echo $! > '{}'; printf '\\377\\n'; wait",
            pid_file.display()
        );
        let mut child = std::process::Command::new("sh")
            .args(["-c", &script])
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            read_cargo_messages(&mut child, "cargo build"),
            Err(EXIT_BUILD_FAILED)
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        assert!(
            child.try_wait().unwrap().is_some(),
            "the child must be reaped before the read error is reported"
        );

        let descendant = std::fs::read_to_string(&pid_file).unwrap();
        let descendant = descendant.trim();
        // A killed process is gone, or a zombie until its new parent reaps it.
        let gone = || {
            let stat = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", descendant])
                .output()
                .unwrap();
            String::from_utf8_lossy(&stat.stdout).trim().is_empty()
                || String::from_utf8_lossy(&stat.stdout).starts_with('Z')
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !gone() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(gone(), "descendant {descendant} outlived the read error");
    }

    #[test]
    fn cargo_artifact_message_identifies_the_generated_binary() {
        let message = serde_json::json!({
            "reason": "compiler-artifact",
            "target": {"name": "dreamvm", "kind": ["bin"]},
            "executable": "/tmp/generated/target/wasm32-wasip1/release/dreamvm.wasm"
        });
        assert!(is_generated_binary_artifact(&message));

        // Each rejection condition is exercised on its own: a non-bin target
        // with a real executable, and a bin target with no executable.
        let library = serde_json::json!({
            "reason": "compiler-artifact",
            "target": {"name": "dreamvm", "kind": ["lib"]},
            "executable": "/tmp/generated/target/release/libdreamvm.rlib"
        });
        assert!(!is_generated_binary_artifact(&library));

        let unplanned = serde_json::json!({
            "reason": "compiler-artifact",
            "target": {"name": "dreamvm", "kind": ["bin"]},
            "executable": null
        });
        assert!(!is_generated_binary_artifact(&unplanned));
    }

    #[test]
    fn output_prefers_the_flag_then_the_manifest_then_build_project_name() {
        let dir = Path::new("/workspace/app");
        let mut manifest = BuildManifest::parse("[project]\nname = \"shop\"\n").expect("parse");
        let linux = "x86_64-unknown-linux-gnu";
        assert_eq!(
            resolve_output_path(None, &manifest, dir, linux),
            Path::new("/workspace/app/build/shop")
        );
        assert_eq!(
            resolve_output_path(None, &manifest, dir, "x86_64-pc-windows-msvc"),
            Path::new("/workspace/app/build/shop.exe")
        );
        manifest.build.output = Some(PathBuf::from("dist/shop-server"));
        assert_eq!(
            resolve_output_path(None, &manifest, dir, linux),
            Path::new("/workspace/app/dist/shop-server")
        );
        assert_eq!(
            resolve_output_path(Some(Path::new("out/bin")), &manifest, dir, linux),
            Path::new("out/bin")
        );
        manifest.build.output = None;
        manifest.project.name = None;
        assert_eq!(
            resolve_output_path(None, &manifest, dir, "wasm32-wasip2"),
            Path::new("/workspace/app/build/dreamvm.wasm")
        );
    }

    #[test]
    fn the_rust_binary_comes_from_the_resolved_target_overlay() {
        let dir = tempfile::tempdir().expect("project dir");
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"shop\"\npath = \"src/main.rs\"\n\n\
             [[bin]]\nname = \"server\"\npath = \"src/server.rs\"\n",
        )
        .expect("write Cargo.toml");
        let manifest = BuildManifest::parse_with_overrides(
            "[project]\nname = \"shop\"\nruntime = \"none\"\n\n\
             [targets.\"aarch64-unknown-linux-gnu\".rust]\nbin = \"server\"\n",
            &UnifiedCliOverrides {
                target: Some("aarch64-unknown-linux-gnu".to_owned()),
                ..UnifiedCliOverrides::default()
            },
            &UnifiedEnvOverrides::default(),
            Some("x86_64-unknown-linux-gnu".to_owned()),
        )
        .expect("parse");
        let binary = rust_outer_binary(&manifest, dir.path()).expect("a binary target");
        assert_eq!(binary.bin, "server");
    }

    /// Assembly reads the settings that shape the executable and ignores
    /// runtime-only ones, even invalid values.
    #[test]
    fn assembly_reads_only_the_environment_that_shapes_the_executable() {
        let env = assembly_env_overrides(|var| match var {
            "DREAMVM_SCHEDULERS" => Some("0".into()),
            "DREAMVM_MAX_MEMORY" => Some("lots".into()),
            "DREAMVM_TARGET" => Some("aarch64-unknown-linux-gnu".into()),
            "DREAMVM_OTP_ROOT" => Some("/opt/otp".into()),
            _ => None,
        })
        .expect("runtime-only settings are not validated");
        assert_eq!(env.target.as_deref(), Some("aarch64-unknown-linux-gnu"));
        assert!(env.otp_root.is_some());
        assert_eq!(env.schedulers, None);
        assert_eq!(env.max_memory, None);
    }

    /// Cargo builds for the same target that selected the `[targets]`
    /// overlays, whichever setting named it.
    #[test]
    fn the_build_target_is_the_one_that_selected_the_overlays() {
        let text = "[project]\nruntime = \"none\"\n[build]\ntarget = \"aarch64-unknown-linux-gnu\"\n\
                    [targets.\"aarch64-unknown-linux-gnu\".rust]\nbin = \"server\"\n";
        let host = Some("x86_64-unknown-linux-gnu".to_owned());
        let parse = |env: &UnifiedEnvOverrides| {
            BuildManifest::parse_with_overrides(
                text,
                &UnifiedCliOverrides::default(),
                env,
                host.clone(),
            )
        };

        let configured = parse(&UnifiedEnvOverrides::default()).expect("parse");
        assert_eq!(configured.build.target, "aarch64-unknown-linux-gnu");
        assert_eq!(configured.rust.bin.as_deref(), Some("server"));

        let from_env = parse(&UnifiedEnvOverrides {
            target: Some("x86_64-unknown-linux-musl".to_owned()),
            ..UnifiedEnvOverrides::default()
        })
        .expect("parse");
        assert_eq!(from_env.build.target, "x86_64-unknown-linux-musl");
        assert_eq!(from_env.rust.bin, None);

        let error = parse(&UnifiedEnvOverrides {
            target: Some("../escape".to_owned()),
            ..UnifiedEnvOverrides::default()
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("invalid `DREAMVM_TARGET` value `../escape`"),
            "{error}"
        );
    }

    #[test]
    fn the_build_summary_names_the_selected_profile() {
        let text = "[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n\
                    [profiles.staging.build]\ncodegen = \"aot\"\n";
        let default = BuildManifest::parse(text).unwrap();
        assert_eq!(
            built_summary(Path::new("build/app"), &default),
            "built build/app (profile=prod, codegen=jit, runtime=minimal)"
        );
        let staging = BuildManifest::parse_with_overrides(
            text,
            &UnifiedCliOverrides {
                profile: Some("staging".to_owned()),
                ..Default::default()
            },
            &UnifiedEnvOverrides::default(),
            None,
        )
        .unwrap();
        assert_eq!(
            built_summary(Path::new("build/app"), &staging),
            "built build/app (profile=staging, codegen=aot, runtime=minimal)"
        );
    }

    #[test]
    fn mix_task_entries_are_not_embedded_but_calls_are() {
        assert_eq!(embedded_entry(Some("mix phx.server")).unwrap(), None);
        assert_eq!(
            embedded_entry(Some("app:main/0")).unwrap().as_deref(),
            Some("app:main/0")
        );
        assert!(embedded_entry(Some("app:main/3")).is_err());
    }

    #[test]
    fn cargo_verbose_version_reports_the_default_host_target() {
        assert_eq!(
            parse_cargo_host("cargo 1.94.0\nrelease: 1.94.0\nhost: x86_64-unknown-linux-gnu\n"),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(parse_cargo_host("cargo 1.94.0\n"), None);
    }

    #[test]
    fn locked_builds_and_build_tools_emit_expected_cargo_args() {
        assert_eq!(
            cargo_fetch_args("x86_64-unknown-linux-gnu", true),
            ["fetch", "--locked", "--target", "x86_64-unknown-linux-gnu"]
        );
        let default_rust = ResolvedRustBuild::default();
        assert_eq!(
            cargo_build_args(
                "x86_64-unknown-linux-gnu",
                true,
                Path::new("target"),
                &default_rust
            ),
            [
                "build",
                "--release",
                "--locked",
                "--target-dir",
                "target",
                "--target",
                "x86_64-unknown-linux-gnu",
                "--message-format=json-render-diagnostics",
            ]
        );
        let zig_rust = ResolvedRustBuild {
            build_tool: RustBuildTool::Zigbuild,
            cargo_profile: "dist".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            cargo_build_args(
                "x86_64-unknown-linux-musl",
                true,
                Path::new("target"),
                &zig_rust
            ),
            [
                "zigbuild",
                "--profile",
                "dist",
                "--locked",
                "--target-dir",
                "target",
                "--target",
                "x86_64-unknown-linux-musl",
                "--message-format=json-render-diagnostics",
            ]
        );
    }

    #[test]
    fn cargo_reports_the_completed_target_executable() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\n\n[package]\nname = \"artifact-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"dreamvm\"\npath = \"src/main.rs\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();

        let target = resolve_rust_target(None).expect("Cargo reports its host target");
        let executable =
            run_generated_cargo_build(dir.path(), &target, false).expect("tiny binary builds");

        assert!(executable.is_file(), "{}", executable.display());
        assert_eq!(
            executable.file_stem().and_then(std::ffi::OsStr::to_str),
            Some("dreamvm")
        );
    }

    #[test]
    fn minimal_profile_parses_a_declared_beam_application() {
        let manifest = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[[project.applications]]\nname = \"probe\"\nversion = \"1\"\npath = \"probe\"\n",
        )
        .unwrap();
        assert_eq!(manifest.applications.len(), 1);
    }

    #[test]
    fn manifest_rejects_legacy_dream_build_toml_sections_and_unknown_keys() {
        assert!(matches!(
            BuildManifest::parse("[runtime]\nprofile = \"minimal\"\n"),
            Err(BuildError::Config(_))
        ));
        assert!(matches!(
            BuildManifest::parse("[project]\nruntime = \"otp\"\n[application]\nname = \"probe\"\n"),
            Err(BuildError::Config(_))
        ));
        assert!(matches!(
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[native]\ncrates = []\n"),
            Err(BuildError::Config(_))
        ));
        assert!(matches!(
            BuildManifest::parse("[rust]\ndependencies = { serde = \"1.0\" }\n"),
            Err(BuildError::Config(_))
        ));
    }

    #[test]
    fn manifest_parses_explicit_application_identity() {
        let manifest = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[[project.applications]]\nname = \"probe\"\nversion = \"1.0.0\"\npath = \"build/probe\"\n",
        )
        .unwrap();
        let application = &manifest.applications[0];
        assert_eq!(application.name, "probe");
        assert_eq!(application.version, "1.0.0");
        assert_eq!(application.path, Path::new("build/probe"));
    }

    #[test]
    fn manifest_parses_beam_project_producers() {
        let common =
            BuildManifest::parse("[project]\nruntime = \"elixir\"\nbeam = { kind = \"mix\" }\n")
                .unwrap();
        assert_eq!(
            common.beam_projects,
            vec![BeamProjectSection::Mix(MixProjectSection {
                mix_env: "prod".to_owned(),
                project: PathBuf::from("."),
                tool: None,
                timeout_seconds: DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            })]
        );

        let manifest = BuildManifest::parse(
            "[project]\nruntime = \"elixir\"\n[[project.beam_projects]]\nkind = \"mix\"\nproject = \".\"\ntool = \".mise/shims/mix\"\ntimeout_seconds = 42\n",
        )
        .unwrap();
        assert_eq!(
            manifest.beam_projects,
            vec![BeamProjectSection::Mix(MixProjectSection {
                mix_env: "prod".to_owned(),
                project: PathBuf::from("."),
                tool: Some(PathBuf::from(".mise/shims/mix")),
                timeout_seconds: 42,
            })]
        );

        let error = BuildManifest::parse(
            "[project]\nruntime = \"elixir\"\n[[project.beam_projects]]\nkind = \"mix\"\nproject = \".\"\ntool = \"\"\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("project.beam_projects.tool"));

        let error = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[[project.beam_projects]]\nkind = \"gleam\"\ntimeout_seconds = 0\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("timeout_seconds"));

        let manifest = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[[project.beam_projects]]\nkind = \"rebar3\"\n[[project.beam_projects]]\nkind = \"gleam\"\nproject = \"rules\"\n",
        )
        .unwrap();
        assert_eq!(
            manifest.beam_projects,
            vec![
                BeamProjectSection::Rebar3(Rebar3ProjectSection {
                    project: PathBuf::from("."),
                    tool: None,
                    profile: "default".to_string(),
                    timeout_seconds: DEFAULT_PRODUCER_TIMEOUT_SECONDS,
                }),
                BeamProjectSection::Gleam(GleamProjectSection {
                    project: PathBuf::from("rules"),
                    tool: None,
                    timeout_seconds: DEFAULT_PRODUCER_TIMEOUT_SECONDS,
                }),
            ]
        );

        let error = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[[project.beam_projects]]\nkind = \"rebar3\"\nprofile = \"../prod\"\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("project.beam_projects.profile"));
    }

    #[test]
    fn produced_and_explicit_application_names_must_be_unique() {
        let applications = vec![
            ApplicationSection {
                name: "probe".into(),
                version: "1".into(),
                path: "explicit".into(),
            },
            ApplicationSection {
                name: "probe".into(),
                version: "2".into(),
                path: "produced".into(),
            },
        ];
        let error = validate_effective_application_identities(&applications).unwrap_err();
        assert!(error.to_string().contains("supplied more than once"));
    }

    #[test]
    fn manifest_preserves_application_order_and_rejects_duplicate_names() {
        let manifest = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[[project.applications]]\nname = \"app_a\"\nversion = \"1\"\npath = \"a\"\n[[project.applications]]\nname = \"app_b\"\nversion = \"2\"\npath = \"b\"\n",
        )
        .unwrap();
        assert_eq!(manifest.applications[0].name, "app_a");
        assert_eq!(manifest.applications[1].name, "app_b");

        let duplicate = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[[project.applications]]\nname = \"app_a\"\nversion = \"1\"\npath = \"a\"\n[[project.applications]]\nname = \"app_a\"\nversion = \"2\"\npath = \"b\"\n",
        )
        .unwrap_err();
        assert!(duplicate.to_string().contains("declared more than once"));
    }

    #[test]
    fn application_bundle_aggregate_limits_fail_loudly() {
        assert!(
            enforce_application_bundle_limits(MAX_BUNDLED_APPLICATIONS + 1, 0, 0, 0)
                .unwrap_err()
                .to_string()
                .contains("applications; limit")
        );
        assert!(
            enforce_application_bundle_limits(1, MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES + 1, 0, 1,)
                .unwrap_err()
                .to_string()
                .contains("bytes; limit")
        );
        assert!(
            enforce_application_bundle_limits(
                1,
                1,
                MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES + 1,
                1,
            )
            .unwrap_err()
            .to_string()
            .contains("uncompressed bytes; limit")
        );
        assert!(
            enforce_application_bundle_limits(1, 1, 1, MAX_APPLICATION_BUNDLE_FILES + 1)
                .unwrap_err()
                .to_string()
                .contains("files; limit")
        );

        // Each limit is inclusive: a bundle at exactly every cap is accepted.
        enforce_application_bundle_limits(
            MAX_BUNDLED_APPLICATIONS,
            MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES,
            MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES,
            MAX_APPLICATION_BUNDLE_FILES,
        )
        .expect("a bundle at exactly every aggregate limit is accepted");

        let mut manifest = String::from("[project]\nruntime = \"minimal\"\n");
        for index in 0..=MAX_BUNDLED_APPLICATIONS {
            manifest.push_str(&format!(
                "[[project.applications]]\nname = \"app_{index}\"\nversion = \"1\"\npath = \"app_{index}\"\n"
            ));
        }
        assert!(
            BuildManifest::parse(&manifest)
                .unwrap_err()
                .to_string()
                .contains("applications; limit")
        );
    }

    #[test]
    fn rust_table_validates_features_and_discovers_cargo_workspace_members() {
        let empty_feature =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[rust]\nfeatures = [\"\"]\n")
                .unwrap_err();
        assert!(matches!(empty_feature, BuildError::BadEntry(_)));

        let repeated_feature = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[rust]\nfeatures = [\"a\", \"a\"]\n",
        )
        .unwrap_err();
        assert!(matches!(repeated_feature, BuildError::BadEntry(_)));

        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::create_dir_all(root.join("native/worker/src")).unwrap();
        std::fs::create_dir_all(root.join("native/helper/src")).unwrap();
        std::fs::write(
            root.join("native/Cargo.toml"),
            "[workspace]\nmembers = [\"worker\", \"helper\"]\n",
        )
        .unwrap();
        std::fs::write(
            root.join("native/worker/Cargo.toml"),
            "[package]\nname = \"local-worker\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndreamvm = \"=0.1.0-dev\"\n",
        )
        .unwrap();
        std::fs::write(root.join("native/worker/src/lib.rs"), "").unwrap();
        std::fs::write(
            root.join("native/helper/Cargo.toml"),
            "[package]\nname = \"pure-helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(root.join("native/helper/src/lib.rs"), "").unwrap();

        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n[rust]\nfeatures = [\"fast-path\"]\ndefault_features = false\n",
        )
        .unwrap();
        discover_rust_crates(&mut manifest, root).unwrap();
        assert_eq!(manifest.native.crates.len(), 1);
        assert_eq!(manifest.native.crates[0].name, "local-worker");
        assert_eq!(
            manifest.native.crates[0].source_label(),
            "path:native/worker"
        );
        assert!(!manifest.native.crates[0].default_features);
        assert_eq!(manifest.native.crates[0].features, ["fast-path"]);
        assert_eq!(
            manifest.rust.lockfile_path.as_deref(),
            Some(root.join("native/Cargo.lock").as_path())
        );

        let toml = generate_cargo_toml(&manifest, root, &root.join("build/dreamvm"));
        assert!(
            toml.contains(
                "local-worker = { path = \"../../native/worker\", default-features = false, features = [\"fast-path\"] }"
            ),
            "{toml}"
        );
        assert!(toml.contains("[patch.crates-io]"), "{toml}");
        assert!(
            toml.contains(
                "dreamvm = { version = \"=0.1.0-dev\", path = \".dreamvm/source/dreamvm/crates/dreamvm\" }"
            ),
            "{toml}"
        );

        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "aa",
            "bb",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main.contains("use local_worker as _;"));
        assert!(
            main.starts_with("//! GENERATED by `dreamvm build`. Do not edit.\n"),
            "{main}"
        );
    }

    #[test]
    fn build_cmd_stages_and_packs_ecosystem_beam_fixtures_with_a_transitive_sdk_patch() {
        let scratch = cargo_test_tempdir().unwrap();
        let root = scratch.path();
        let source_root = root.join("sdk");
        let ecosystem = root.join("ecosystem");
        let project = root.join("project");
        let native = project.join("native/worker");
        let generated = root.join("generated");
        let package = |dir: &Path, name: &str, version: &str, extra: &str| {
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), "").unwrap();
            std::fs::write(
                dir.join("Cargo.toml"),
                format!("[package]\nname = {name:?}\nversion = {version:?}\n{extra}"),
            )
            .unwrap();
        };
        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n\
             [rust]\nmanifest = \"native/worker/Cargo.toml\"\n",
        )
        .unwrap();
        package(
            &source_root.join("crates/dreamvm"),
            "dreamvm",
            runner_version(),
            "",
        );
        let runner_features = generated_runner_features(&manifest)
            .into_iter()
            .map(|feature| format!("{feature} = []\n"))
            .collect::<String>();
        package(
            &source_root.join("crates/dreamvm-runner"),
            "dreamvm-runner",
            runner_version(),
            &format!("[features]\n{runner_features}"),
        );
        package(
            &ecosystem,
            "custom-ecosystem",
            "0.1.0",
            &format!(
                "[dependencies]\ndreamvm = \"={}\"\n\
                 [package.metadata.dreamvm]\nbeam_fixtures = [\"fixtures/arith.beam\"]\n",
                runner_version()
            ),
        );
        let bytes = dreamvm_test_support::fixtures::fixture_bytes("arith");
        std::fs::create_dir_all(ecosystem.join("fixtures")).unwrap();
        std::fs::write(ecosystem.join("fixtures/arith.beam"), bytes).unwrap();
        package(
            &native,
            "worker",
            "0.1.0",
            "[dependencies]\ncustom-ecosystem = { path = \"../../../ecosystem\" }\n",
        );
        discover_rust_crates(&mut manifest, &project).unwrap();
        assert_eq!(manifest.native.crates[0].name, "worker");
        std::fs::create_dir_all(generated.join("src")).unwrap();
        std::fs::write(generated.join("src/main.rs"), "fn main() {}").unwrap();
        let cargo =
            generate_cargo_toml_with_source_root(&manifest, &project, &generated, &source_root);
        std::fs::write(generated.join("Cargo.toml"), cargo).unwrap();
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(generated.join("Cargo.toml"))
            .current_dir(&generated)
            .other_options(vec!["--offline".to_owned()])
            .exec()
            .unwrap();
        let resolved = |name| {
            metadata
                .packages
                .iter()
                .find(|package| package.name.as_str() == name)
                .unwrap()
                .manifest_path
                .as_std_path()
        };
        assert_eq!(
            resolved("dreamvm"),
            source_root.join("crates/dreamvm/Cargo.toml")
        );
        assert_eq!(resolved("custom-ecosystem"), ecosystem.join("Cargo.toml"));

        let fixtures =
            crate::beam_fixtures::discover(&metadata, metadata.root_package().unwrap()).unwrap();
        let ebin = stage_companion_ebin(&[], &fixtures, &generated)
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(ebin.join("arith.beam")).unwrap(), bytes);

        manifest.applications.push(ApplicationSection {
            name: "mini_app".to_owned(),
            version: "0.1.0".to_owned(),
            path: aot_app(root, &["factorial"]),
        });
        let mut generation = GenerationBackup::new(&generated);
        let bundle = materialize_application_bundle(
            &manifest,
            &project,
            &generated,
            &[],
            &fixtures,
            &mut generation,
        )
        .unwrap();
        assert!(
            bundle
                .applications
                .iter()
                .any(|app| app.name == "dreamvm_companions")
        );
        assert!(bundle.applications.iter().any(|app| app.name == "mini_app"));
        let file = std::fs::File::open(
            generated.join(".dreamvm/applications/dreamvm_companions-0.1.0.zip"),
        )
        .unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut fixture = Vec::new();
        use std::io::Read as _;
        archive
            .by_name("ebin/arith.beam")
            .unwrap()
            .read_to_end(&mut fixture)
            .unwrap();
        assert_eq!(fixture, bytes);
    }

    /// Workspace members are those Cargo reports: a glob other than `dir/*`,
    /// `exclude`, and a path dependency that is a member without being listed.
    #[test]
    fn cargo_workspace_members_are_read_as_cargo_reads_them() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        let package = |dir: &str, name: &str, deps: &str| {
            std::fs::create_dir_all(root.join(dir).join("src")).unwrap();
            std::fs::write(
                root.join(dir).join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                     [dependencies]\n{deps}"
                ),
            )
            .unwrap();
            std::fs::write(root.join(dir).join("src/lib.rs"), "").unwrap();
        };
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::write(
            root.join("native/Cargo.toml"),
            "[workspace]\nmembers = [\"nif_*\"]\nexclude = [\"nif_old\"]\n",
        )
        .unwrap();
        package(
            "native/nif_fast",
            "nif-fast",
            "dreamvm = \"=0.1.0-dev\"\nshared = { path = \"../shared\" }\n",
        );
        package("native/shared", "shared", "dreamvm = \"=0.1.0-dev\"\n");
        package("native/nif_old", "nif-old", "dreamvm = \"=0.1.0-dev\"\n");

        let mut manifest =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n")
                .unwrap();
        discover_rust_crates(&mut manifest, root).unwrap();
        let found: Vec<(&str, String)> = manifest
            .native
            .crates
            .iter()
            .map(|c| (c.name.as_str(), c.source_label()))
            .collect();
        assert_eq!(
            found,
            [
                ("nif-fast", "path:native/nif_fast".to_owned()),
                ("shared", "path:native/shared".to_owned()),
            ]
        );
    }

    /// The lockfile is the one of the workspace Cargo selects, which an
    /// explicit `package.workspace` can place away from the package's ancestors.
    #[test]
    fn the_lockfile_belongs_to_the_workspace_cargo_selects() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::create_dir_all(root.join("ws")).unwrap();
        std::fs::write(
            root.join("ws/Cargo.toml"),
            "[workspace]\nmembers = [\"../native/svc\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("native/svc/src")).unwrap();
        std::fs::write(
            root.join("native/svc/Cargo.toml"),
            "[package]\nname = \"svc\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             workspace = \"../../ws\"\n[dependencies]\ndreamvm = \"=0.1.0-dev\"\n",
        )
        .unwrap();
        std::fs::write(root.join("native/svc/src/lib.rs"), "").unwrap();

        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[rust]\nmanifest = \"native/svc/Cargo.toml\"\n[build]\nsnapshot = false\n",
        )
        .unwrap();
        discover_rust_crates(&mut manifest, root).unwrap();
        let lockfile = manifest.rust.lockfile_path.clone().expect("lockfile path");
        assert_eq!(lockfile.file_name().unwrap(), "Cargo.lock");
        assert_eq!(
            lockfile.parent().unwrap().canonicalize().unwrap(),
            root.join("ws").canonicalize().unwrap()
        );
    }

    /// A manifest Cargo rejects in the workspace search is Cargo's error, not a
    /// silently chosen lockfile.
    #[test]
    fn an_invalid_ancestor_manifest_is_reported() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace\nbroken").unwrap();
        std::fs::create_dir_all(root.join("native/src")).unwrap();
        std::fs::write(
            root.join("native/Cargo.toml"),
            "[package]\nname = \"svc\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [dependencies]\ndreamvm = \"=0.1.0-dev\"\n",
        )
        .unwrap();
        std::fs::write(root.join("native/src/lib.rs"), "").unwrap();

        let mut manifest =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n")
                .unwrap();
        let error = discover_rust_crates(&mut manifest, root)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unclosed table"), "{error}");
    }

    /// Discovery runs Cargo in the workspace, so its own `.cargo/config.toml`
    /// applies when `dreamvm build --manifest` starts outside the project: a
    /// member depending on a registry only that config defines is found.
    #[test]
    fn a_registry_defined_in_the_workspace_config_is_read_from_outside() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        let native = root.join("native");
        std::fs::create_dir_all(native.join("nif/src")).unwrap();
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        std::fs::write(
            native.join("Cargo.toml"),
            "[workspace]\nmembers = [\"nif\"]\n",
        )
        .unwrap();
        std::fs::write(
            native.join(".cargo/config.toml"),
            "[registries.private]\nindex = \"sparse+https://registry.invalid/index/\"\n",
        )
        .unwrap();
        std::fs::write(
            native.join("nif/Cargo.toml"),
            "[package]\nname = \"nif\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [dependencies]\ndreamvm = \"=0.1.0-dev\"\n\
             helper = { version = \"1\", registry = \"private\" }\n",
        )
        .unwrap();
        std::fs::write(native.join("nif/src/lib.rs"), "").unwrap();
        assert!(!std::env::current_dir().unwrap().starts_with(root));

        let mut manifest =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n")
                .unwrap();
        discover_rust_crates(&mut manifest, root).unwrap();
        let names: Vec<&str> = manifest
            .native
            .crates
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["nif"]);
    }

    #[test]
    fn rustler_shim_crate_auto_discovers_rustler_and_injects_shim_patch() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::create_dir_all(root.join("native/rustler/src")).unwrap();
        std::fs::write(
            root.join("native/rustler/Cargo.toml"),
            "[workspace]\n[package]\nname = \"ported-nif-rustler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n[dependencies]\nrustler = \"=0.37.4\"\n",
        )
        .unwrap();
        std::fs::write(root.join("native/rustler/src/lib.rs"), "").unwrap();

        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"elixir\"\n[build]\nsnapshot = false\n[rust]\nmanifest = \"native/rustler/Cargo.toml\"\n",
        )
        .unwrap();
        discover_rust_crates(&mut manifest, root).unwrap();
        assert_eq!(manifest.native.crates.len(), 1);
        assert!(manifest.native.crates[0].rustler_shim);

        let toml = generate_cargo_toml(&manifest, root, &root.join("build/dreamvm"));
        assert!(toml.contains("[patch.crates-io]"));
        assert!(toml.contains(
            "rustler = { path = \".dreamvm/source/dreamvm/crates/dreamvm-rustler-shim\" }"
        ));
        assert!(toml.contains("dreamvm = {"));
        assert!(toml.contains("ported-nif-rustler = { path = \"../../native/rustler\" }"));

        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "manifest",
            "lock",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main.contains(
            "dreamvm_runner::NativeCrate { name: \"ported-nif-rustler\".to_string(), source: \"path:native/rustler\".to_string(), rustler_shim: true }"
        ));
        assert!(main.contains("use ported_nif_rustler as _;\n"), "{main}");
    }

    #[test]
    fn a_renamed_library_target_is_linked_by_its_crate_name() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::create_dir_all(root.join("native/acme/src")).unwrap();
        std::fs::write(
            root.join("native/acme/Cargo.toml"),
            "[workspace]\n[package]\nname = \"acme-native\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [lib]\nname = \"acme_core\"\n[dependencies]\nrustler = \"=0.37.4\"\n",
        )
        .unwrap();
        std::fs::write(root.join("native/acme/src/lib.rs"), "").unwrap();

        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"elixir\"\n[build]\nsnapshot = false\n[rust]\nmanifest = \"native/acme/Cargo.toml\"\n",
        )
        .unwrap();
        discover_rust_crates(&mut manifest, root).unwrap();
        let toml = generate_cargo_toml(&manifest, root, &root.join("build/dreamvm"));
        assert!(
            toml.contains("acme-native = { path = \"../../native/acme\" }"),
            "{toml}"
        );
        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "manifest",
            "lock",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main.contains("use acme_core as _;\n"), "{main}");
        assert!(!main.contains("use acme_native"), "{main}");
    }

    #[test]
    fn a_cdylib_only_crate_is_refused_with_the_crate_type_fix() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::create_dir_all(root.join("native/legacy/src")).unwrap();
        std::fs::write(
            root.join("native/legacy/Cargo.toml"),
            "[workspace]\n[package]\nname = \"legacy\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [lib]\ncrate-type = [\"cdylib\"]\n[dependencies]\nrustler = \"=0.37.4\"\n",
        )
        .unwrap();
        std::fs::write(root.join("native/legacy/src/lib.rs"), "").unwrap();
        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"elixir\"\n[rust]\nmanifest = \"native/legacy/Cargo.toml\"\n",
        )
        .unwrap();
        let error = discover_rust_crates(&mut manifest, root)
            .unwrap_err()
            .to_string();
        assert!(error.contains("native/legacy/Cargo.toml:7:"), "{error}");
        assert!(
            error.contains("crate-type = [\"cdylib\", \"rlib\"]"),
            "{error}"
        );
    }

    #[test]
    fn aot_only_removes_jit_from_a_composed_server_feature_list() {
        let manifest = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[build]\ncodegen = \"aot-only\"\nruntime_features = [\"server\", \"c-openssl\"]\n",
        )
        .unwrap();
        let features = generated_runner_features(&manifest);
        assert!(
            !features.iter().any(|f| f == "jit" || f == "server"),
            "{features:?}"
        );
        for expected in ["beam-std", "aot", "grains", "c-openssl"] {
            assert!(
                features.iter().any(|f| f == expected),
                "{expected} in {features:?}"
            );
        }
    }

    #[test]
    fn a_runtime_feature_cannot_select_an_allocator() {
        let error = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[build]\nallocator = \"system\"\nruntime_features = [\"server\", \"alloc-mimalloc\"]\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("invalid `build.runtime_features` value `alloc-mimalloc`")
                && error.contains("build.allocator")
                && !error.contains("[rust]"),
            "{error}"
        );
    }

    #[test]
    fn panic_abort_is_refused_across_flag_spellings() {
        let flags = |text: &str| -> Vec<RustFlag> {
            text.split_whitespace()
                .map(|word| ("env", word.to_owned()))
                .collect()
        };
        for abort in [
            "-C panic=abort",
            "-Cpanic=abort",
            "--codegen panic=abort",
            "--codegen=panic=abort",
            "--cfg foo -C panic=abort -C opt-level=3",
            "-C panic=unwind -C panic=abort",
        ] {
            assert!(refuse_panic_abort(&flags(abort)).is_err(), "{abort}");
        }
        // The last strategy wins, and lookalike values are not abort.
        for fine in [
            "",
            "-C panic=unwind",
            "-C target-cpu=native",
            "-C panic=abort -C panic=unwind",
            "-C panic=abortx",
            "--cfg 'panic=abort'",
        ] {
            assert!(refuse_panic_abort(&flags(fine)).is_ok(), "{fine}");
        }
        // The winning flag's source is the one named, not the flag it overrode.
        let mixed = [
            ("RUSTFLAGS", "-C".to_owned()),
            ("RUSTFLAGS", "panic=unwind".to_owned()),
            ("rust.rustflags in dreamvm.toml", "-Cpanic=abort".to_owned()),
        ];
        let message = refuse_panic_abort(&mixed).unwrap_err().to_string();
        assert!(
            message.contains("rust.rustflags in dreamvm.toml"),
            "{message}"
        );
        let cleared = [
            ("RUSTFLAGS", "-Cpanic=abort".to_owned()),
            (
                "rust.rustflags in dreamvm.toml",
                "-Cpanic=unwind".to_owned(),
            ),
        ];
        assert!(refuse_panic_abort(&cleared).is_ok());
    }

    #[test]
    fn a_manifest_flag_entry_keeps_the_spaces_inside_it() {
        let manifest = [
            "-C",
            "link-arg=/path with spaces/script.ld",
            "  ",
            "-Copt-level=2",
        ]
        .map(str::to_owned);
        let words: Vec<String> = effective_rustflags(&manifest)
            .into_iter()
            .map(|(_, word)| word)
            .collect();
        assert_eq!(
            words,
            [
                "-C",
                "link-arg=/path with spaces/script.ld",
                "-Copt-level=2"
            ]
        );

        let mut command = std::process::Command::new("cargo");
        apply_manifest_rustflags(&mut command, &manifest);
        let encoded = command
            .get_envs()
            .find(|(name, _)| *name == "CARGO_ENCODED_RUSTFLAGS")
            .and_then(|(_, value)| value)
            .expect("the manifest flags are encoded");
        assert_eq!(
            encoded
                .to_str()
                .unwrap()
                .split('\u{1f}')
                .collect::<Vec<_>>(),
            [
                "-C",
                "link-arg=/path with spaces/script.ld",
                "-Copt-level=2"
            ]
        );
    }

    #[test]
    fn sha256_matches_the_known_empty_vector() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    /// When `cargo metadata` cannot run over the generated crate, the scan
    /// reports why and returns nothing to scan, so the build continues.
    /// The replaced file's mode is not touched: a hard link keeps the old inode
    /// observable, and it must still be read-only after the replacement.
    #[cfg(unix)]
    #[test]
    fn replacing_a_readonly_generated_file_leaves_the_old_file_untouched() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = cargo_test_tempdir().expect("tempdir");
        let target = dir.path().join("generated.txt");
        let old = dir.path().join("old-inode.txt");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::hard_link(&target, &old).unwrap();

        assert!(write_bytes_if_changed(&target, b"new").unwrap());

        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        assert_eq!(
            std::fs::metadata(&old).unwrap().permissions().mode() & 0o777,
            0o444,
            "the previous file must keep its mode"
        );
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644,
            "the replacement is writable for the next build"
        );
    }

    /// A replacement that cannot be staged leaves the old file, its bytes and
    /// its read-only mode, in place.
    #[cfg(unix)]
    #[test]
    fn a_failed_replacement_keeps_the_old_file_and_its_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = cargo_test_tempdir().expect("tempdir");
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let target = locked.join("generated.txt");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
        // No file can be created beside the target, so the replacement fails.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let can_create = std::fs::File::create(locked.join("probe")).is_ok();

        let outcome = write_bytes_if_changed(&target, b"new");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        if can_create {
            eprintln!("skipping: permission bits do not restrict this user");
            return;
        }
        outcome.expect_err("the replacement cannot be staged");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o444,
            "a failed replacement must not change the old file's mode"
        );
    }

    #[test]
    fn an_explicit_snapshot_is_rejected_for_a_no_beam_profile_even_with_beam_features() {
        let text = "[project]\nruntime = \"none\"\n[build]\nsnapshot = true\n\
                    runtime_features = [\"beam-std\"]\n";
        let error = BuildManifest::parse(text).expect_err("snapshot needs a BEAM profile");
        assert!(
            error.to_string().contains("build.snapshot = true requires"),
            "{error}"
        );
        // Not requesting a snapshot is still fine for the same profile.
        let quiet = "[project]\nruntime = \"none\"\n[build]\nruntime_features = [\"beam-std\"]\n";
        assert!(!BuildManifest::parse(quiet).unwrap().runtime.snapshot);
    }

    #[test]
    fn companion_app_resource_quotes_module_atoms_so_they_parse_back() {
        let modules = ["my_nif", "It's Rust", "if", "ünï"];
        let companions: Vec<_> = modules
            .iter()
            .map(
                |module| dreamvm_build::companion_stubs::CompanionModuleInput {
                    module: (*module).to_owned(),
                    exports: Vec::new(),
                    spec_verified: false,
                    rust_crate: None,
                },
            )
            .collect();
        let text = companion_app_resource(companions.iter().map(|stub| stub.module.as_str()));
        let app = erly_release::app_resource::from_source_bytes(text.as_bytes())
            .expect("the synthetic .app text parses");
        let parsed: Vec<&str> = app.modules.iter().map(|atom| atom.as_str()).collect();
        assert_eq!(parsed, modules);
    }

    #[test]
    fn a_later_application_failure_publishes_no_earlier_archive() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let root = dir.path().join("probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(root.join("ebin/probe.beam"), probe_beam(false)).unwrap();
        let manifest = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
                snapshot: false,
                snapshot_explicit: true,
            },
            applications: vec![
                ApplicationSection {
                    name: "probe".to_owned(),
                    version: "1.0.0".to_owned(),
                    path: root,
                },
                ApplicationSection {
                    name: "missing".to_owned(),
                    version: "1.0.0".to_owned(),
                    path: dir.path().join("does-not-exist"),
                },
            ],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
            rust: ResolvedRustBuild::default(),
            build: ResolvedBuildPolicy::default(),
            project: ProjectSection::default(),
            toolchain: ToolchainSection::default(),
        };
        let generated = dir.path().join("generated");
        materialize_for_test(&manifest, dir.path(), &generated)
            .expect_err("the second application's root does not exist");
        assert!(
            !generated
                .join(".dreamvm/applications/probe-1.0.0.zip")
                .exists(),
            "the first archive must not be published before the whole set is valid"
        );
    }

    #[test]
    fn an_unreadable_user_lockfile_is_an_error_but_a_missing_one_is_not() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let missing = dir.path().join("Cargo.lock");
        assert_eq!(read_user_lockfile(&missing, false), Ok(None));
        let error = read_user_lockfile(&missing, true).expect_err("--locked needs a lock");
        assert!(error.contains("--locked requires"), "{error}");

        // A directory in the lock's place exists but cannot be read as a file.
        let unreadable = dir.path().join("dir/Cargo.lock");
        std::fs::create_dir_all(&unreadable).unwrap();
        let error = read_user_lockfile(&unreadable, false).expect_err("unreadable lock");
        assert!(error.contains("cannot read"), "{error}");

        std::fs::write(&missing, b"version = 4\n").unwrap();
        assert_eq!(
            read_user_lockfile(&missing, false),
            Ok(Some(b"version = 4\n".to_vec()))
        );
    }

    #[test]
    fn lint_metadata_follows_the_locked_graph_of_the_effective_target() {
        assert_eq!(
            cargo_metadata_args("aarch64-unknown-linux-musl"),
            [
                "metadata",
                "--format-version",
                "1",
                "--locked",
                "--filter-platform",
                "aarch64-unknown-linux-musl"
            ]
        );
    }

    #[test]
    fn a_failed_cargo_metadata_skips_the_native_lint_scan_without_failing_the_build() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::write(root.join("Cargo.toml"), "not [valid toml\n").unwrap();
        assert_eq!(
            locate_native_sources(
                root,
                &sample_manifest_with_natives(),
                "x86_64-unknown-linux-gnu"
            ),
            Vec::<(String, PathBuf)>::new()
        );
        assert_eq!(
            lint_scan_skipped_note("`cargo metadata` failed"),
            "dreamvm build: native lint warning scan skipped: `cargo metadata` failed"
        );
        assert_eq!(
            lint_scan_skipped_note("unreadable `cargo metadata` output"),
            "dreamvm build: native lint warning scan skipped: unreadable `cargo metadata` output"
        );
    }

    /// A fixture holding the shared target lock makes the acquirer report
    /// contention and wait; it succeeds once the fixture releases.
    #[test]
    fn build_cache_lock_reports_contention_before_it_blocks() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let lock_path = scratch.path().join("cargo-target.lock");
        let note = build_cache_lock_wait_note(&lock_path);
        assert!(
            note.contains("waiting for the build cache lock") && note.contains("another"),
            "the wait note must name the held lock: {note}"
        );

        let holder = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open the lock fixture");
        holder.lock().expect("the fixture holds the scratch lock");

        let (done, finished) = std::sync::mpsc::channel();
        let dir = scratch.path().to_path_buf();
        std::thread::spawn(move || {
            let lock = acquire_shared_target_lock(&dir).expect("acquire after release");
            drop(lock);
            done.send(()).expect("report completion");
        });

        // While the fixture holds the lock, the acquirer has only reported
        // contention and is still waiting.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            finished
                .recv_timeout(std::time::Duration::from_millis(0))
                .is_err(),
            "the acquirer must still be waiting while the fixture holds the lock"
        );
        drop(holder);
        finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the acquirer finishes once the fixture releases the lock");
    }

    #[test]
    fn generated_cargo_toml_pins_runner_and_natives_and_unwind() {
        let m = sample_manifest_with_natives();
        let toml_text = generate_cargo_toml(
            &m,
            Path::new("/workspace"),
            Path::new("/workspace/build/dreamvm"),
        );
        assert!(
            !toml_text.contains("dreamvm-cli ="),
            "assembled binaries must link dreamvm-runner rather than dreamvm-cli"
        );
        assert!(
            !toml_text.contains("\"embedded-source\""),
            "assembled runtime binaries must not recursively carry assembly sources"
        );
        let doc: toml::Table =
            toml::from_str(&toml_text).expect("the generated manifest is valid TOML");

        // The runner entry itself carries the exact version, the bundled
        // source path, and default-features off: one declaration, all fields.
        let runner = doc
            .get("dependencies")
            .and_then(|deps| deps.get("dreamvm-runner"))
            .and_then(|runner| runner.as_table())
            .expect("the generated manifest declares dreamvm-runner");
        assert_eq!(
            runner.get("version").and_then(|v| v.as_str()),
            Some(format!("={}", env!("CARGO_PKG_VERSION"))).as_deref(),
            "the runner dep must be a path dep carrying its exact version"
        );
        assert!(
            runner
                .get("path")
                .and_then(|v| v.as_str())
                .is_some_and(|path| path.starts_with(".dreamvm/source/")),
            "an unpublished runner must resolve through the bundled source"
        );
        assert_eq!(
            runner.get("default-features").and_then(|v| v.as_bool()),
            Some(false)
        );

        let natives = doc
            .get("dependencies")
            .and_then(|deps| deps.as_table())
            .expect("the generated manifest has dependencies");
        let native_features = natives
            .get("ex_tokenize_native")
            .and_then(|v| v.as_table())
            .expect("a native entry with features is an inline table");
        assert_eq!(
            native_features.get("version").and_then(|v| v.as_str()),
            Some("1.3.0")
        );
        assert_eq!(
            native_features
                .get("default-features")
                .and_then(|v| v.as_bool()),
            Some(false)
        );
        // The parsed features array carries exactly the manifest's features,
        // in order: no dropped, reordered, or extra token.
        let emitted_native_features: Vec<&str> = native_features
            .get("features")
            .and_then(|features| features.as_array())
            .expect("the native entry declares a features array")
            .iter()
            .map(|feature| feature.as_str().expect("feature names are strings"))
            .collect();
        assert_eq!(
            emitted_native_features,
            ["unicode"],
            "the emitted native features must match the parsed manifest"
        );
        assert_eq!(
            natives
                .get("acme_hsm")
                .and_then(|v| v.as_table())
                .and_then(|entry| entry.get("git"))
                .and_then(|v| v.as_str()),
            Some("https://example.com/acme_hsm.git")
        );
        assert_eq!(
            natives
                .get("acme_hsm")
                .and_then(|v| v.as_table())
                .and_then(|entry| entry.get("rev"))
                .and_then(|v| v.as_str()),
            Some("abc123")
        );

        // The emitted `[profile.release]` table carries `panic = "unwind"`.
        let profile = doc
            .get("profile")
            .and_then(|profile| profile.get("release"))
            .and_then(|release| release.as_table())
            .expect("the generated manifest pins a release profile");
        assert_eq!(
            profile.get("panic").and_then(|v| v.as_str()),
            Some("unwind"),
            "the emitted release profile must pin unwind"
        );

        // The emitted `[workspace]` table names the bundled source directory
        // in its `exclude` list.
        let workspace = doc
            .get("workspace")
            .and_then(|workspace| workspace.as_table())
            .expect("the generated manifest declares its own workspace");
        let excluded = workspace
            .get("exclude")
            .and_then(|v| v.as_array())
            .expect("the workspace table names its exclusions")
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>();
        assert!(
            excluded.contains(&".dreamvm/source/dreamvm"),
            "the emitted workspace exclude list must name the bundled source: {excluded:?}"
        );

        let patch = doc
            .get("patch")
            .and_then(|patch| patch.get("crates-io"))
            .and_then(|patch| patch.as_table())
            .expect("the SDK facade patch pins the dreamvm crate");
        assert_eq!(
            patch
                .get("dreamvm")
                .and_then(|v| v.as_table())
                .and_then(|entry| entry.get("version"))
                .and_then(|v| v.as_str()),
            Some(format!("={}", env!("CARGO_PKG_VERSION"))).as_deref(),
        );
        assert_eq!(
            patch
                .get("dreamvm")
                .and_then(|v| v.as_table())
                .and_then(|entry| entry.get("path"))
                .and_then(|v| v.as_str()),
            Some(".dreamvm/source/dreamvm/crates/dreamvm"),
        );
    }

    #[test]
    fn generated_cargo_toml_inherits_only_this_build_commands_observer() {
        let toml = generate_cargo_toml(
            &BuildManifest::parse("[project]\nruntime = \"minimal\"\n").unwrap(),
            Path::new("/workspace"),
            Path::new("/workspace/build/dreamvm"),
        );

        assert_eq!(
            toml.contains("\"test-observability\""),
            cfg!(feature = "test-observability"),
            "an assembled executable must inherit observation exactly when its generator has it"
        );
    }

    #[test]
    fn generated_cargo_toml_is_not_tied_to_the_generators_checkout() {
        let toml = generate_cargo_toml(
            &BuildManifest::parse("[project]\nruntime = \"minimal\"\n").unwrap(),
            Path::new("/elsewhere/app"),
            Path::new("/elsewhere/app/build/dreamvm"),
        );
        assert!(
            !toml.contains(env!("CARGO_MANIFEST_DIR")),
            "an ejected project must not retain the generator's source-checkout path"
        );
        assert!(
            toml.contains(".dreamvm/source/dreamvm/crates/dreamvm-runner"),
            "the runner dependency must use the generated project's bundled source"
        );
    }

    #[test]
    fn missing_source_bundle_has_an_actionable_error() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let error = materialize_runtime_source_from(temp.path(), &[]).unwrap_err();
        assert!(error.contains("without the `embedded-source` feature"));
        assert!(error.contains("install a distribution build"));
    }

    fn source_archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            let options = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (path, contents) in files {
                archive.start_file(*path, options).unwrap();
                std::io::Write::write_all(&mut archive, contents).unwrap();
            }
            archive.finish().unwrap();
        }
        bytes
    }

    #[test]
    fn changed_source_bundle_updates_only_changed_files_and_prunes_stale_files() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let first = source_archive(&[
            ("dreamvm/Cargo.toml", b"unchanged"),
            ("dreamvm/crates/example/src/lib.rs", b"old"),
            ("erly/stale.rs", b"remove me"),
        ]);
        materialize_runtime_source_from(temp.path(), &first).unwrap();

        let unchanged = temp.path().join(".dreamvm/source/dreamvm/Cargo.toml");
        let changed = temp
            .path()
            .join(".dreamvm/source/dreamvm/crates/example/src/lib.rs");
        let stale = temp.path().join(".dreamvm/source/erly/stale.rs");
        for path in [&unchanged, &changed, &stale] {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(path, permissions).unwrap();
        }
        #[cfg(unix)]
        let unchanged_inode = {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata(&unchanged).unwrap().ino()
        };
        let unchanged_mtime = std::fs::metadata(&unchanged)
            .unwrap()
            .modified()
            .expect("unchanged file mtime");

        let second = source_archive(&[
            ("dreamvm/Cargo.toml", b"unchanged"),
            ("dreamvm/crates/example/src/lib.rs", b"new"),
            ("erly/added.rs", b"add me"),
        ]);
        materialize_runtime_source_from(temp.path(), &second).unwrap();

        let metadata = std::fs::metadata(&unchanged).unwrap();
        assert!(
            metadata.permissions().readonly(),
            "byte-identical source files must retain their metadata"
        );
        assert_eq!(
            metadata.modified().expect("unchanged file mtime"),
            unchanged_mtime,
            "an untouched source file keeps its mtime for incremental Cargo reuse"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(metadata.ino(), unchanged_inode);
        }
        assert_eq!(std::fs::read(&changed).unwrap(), b"new");
        assert_eq!(
            std::fs::read(temp.path().join(".dreamvm/source/erly/added.rs")).unwrap(),
            b"add me"
        );
        assert!(!temp.path().join(".dreamvm/source/erly/stale.rs").exists());
        assert_eq!(
            std::fs::read_to_string(temp.path().join(".dreamvm/source/.bundle-sha256"))
                .unwrap()
                .trim(),
            sha256_hex(&second)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_source_refresh_leaves_no_completion_marker() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = cargo_test_tempdir().expect("tempdir");
        let first = source_archive(&[("dreamvm/a.rs", b"old")]);
        materialize_runtime_source_from(temp.path(), &first).unwrap();

        let source = temp.path().join(".dreamvm/source");
        let locked = source.join("dreamvm");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let second = source_archive(&[("dreamvm/a.rs", b"new"), ("dreamvm/b.rs", b"added")]);
        let outcome = materialize_runtime_source_from(temp.path(), &second);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        if outcome.is_ok() {
            return; // permissions are not enforced for this user
        }
        assert!(
            !source.join(".bundle-sha256").exists(),
            "an interrupted refresh must not keep the previous generation's marker"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_non_file_marker_is_not_opened() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let dir = scratch.path().to_path_buf();
        let fifo = dir.join(".bundle-sha256");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(cached_marker_matches(&dir, "hash"));
        });
        let matched = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("reading the marker must not block on a FIFO");
        assert!(!matched);
    }

    #[test]
    fn a_cached_source_with_a_foreign_marker_is_rebuilt() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let archive = source_archive(&[("dreamvm/a.rs", b"a")]);
        let (dir, hash) = materialize_cached_runtime_source(scratch.path(), &archive).unwrap();
        std::fs::write(dir.join(".bundle-sha256"), "other\n").unwrap();
        std::fs::write(dir.join("dreamvm/a.rs"), "damaged").unwrap();

        let (rebuilt, _) = materialize_cached_runtime_source(scratch.path(), &archive).unwrap();
        assert_eq!(rebuilt, dir);
        assert!(cached_marker_matches(&dir, &hash));
        assert_eq!(std::fs::read(dir.join("dreamvm/a.rs")).unwrap(), b"a");
    }

    #[test]
    fn matching_source_marker_still_repairs_modified_missing_and_stale_files() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let archive = source_archive(&[
            ("dreamvm/Cargo.toml", b"expected manifest"),
            ("dreamvm/README.md", b"unchanged"),
            ("erly/src/lib.rs", b"expected source"),
        ]);
        materialize_runtime_source_from(temp.path(), &archive).unwrap();

        let root = temp.path().join(".dreamvm/source");
        let manifest = root.join("dreamvm/Cargo.toml");
        let unchanged = root.join("dreamvm/README.md");
        let missing = root.join("erly/src/lib.rs");
        let stale = root.join("forgotten.tmp");
        std::fs::write(&manifest, b"locally modified").unwrap();
        std::fs::remove_file(&missing).unwrap();
        std::fs::write(&stale, b"stale").unwrap();
        #[cfg(unix)]
        let unchanged_identity = {
            use std::os::unix::fs::MetadataExt as _;
            let metadata = std::fs::metadata(&unchanged).unwrap();
            (metadata.dev(), metadata.ino())
        };

        // Leave the marker untouched. It records archive provenance, not proof
        // that every extracted file is still present and correct.
        materialize_runtime_source_from(temp.path(), &archive).unwrap();

        assert_eq!(std::fs::read(&manifest).unwrap(), b"expected manifest");
        assert_eq!(std::fs::read(&missing).unwrap(), b"expected source");
        assert!(!stale.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let metadata = std::fs::metadata(&unchanged).unwrap();
            assert_eq!((metadata.dev(), metadata.ino()), unchanged_identity);
        }
        assert_eq!(
            std::fs::read_to_string(root.join(".bundle-sha256"))
                .unwrap()
                .trim(),
            sha256_hex(&archive)
        );
    }

    #[cfg(unix)]
    #[test]
    fn generated_directory_components_replace_symlinks_without_touching_targets() {
        use std::os::unix::fs::symlink;

        for components in [
            &[".dreamvm"][..],
            &[".dreamvm", "source"][..],
            &[".dreamvm", "runtime"][..],
            &[".dreamvm", "applications"][..],
            &[".cargo"][..],
            &["src"][..],
        ] {
            let temp = cargo_test_tempdir().unwrap();
            let generated = temp.path().join("generated");
            let outside = temp.path().join("outside");
            std::fs::create_dir_all(&generated).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            let sentinel = outside.join("keep-me");
            std::fs::write(&sentinel, b"outside").unwrap();

            let link = components
                .iter()
                .fold(generated.clone(), |path, component| path.join(component));
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(&outside, &link).unwrap();

            let prepared = ensure_generated_subdirectory(&generated, components).unwrap();
            assert!(prepared.is_dir());
            assert!(
                !std::fs::symlink_metadata(&prepared)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"outside");
        }
    }

    /// Reads the generated crate's `.dreamvm/runtime/<prefix>-<sha>.zip`.
    fn generated_archive(crate_dir: &Path, prefix: &str, bytes: &[u8]) -> PathBuf {
        crate_dir
            .join(".dreamvm/runtime")
            .join(format!("{prefix}-{}.zip", sha256_hex(bytes)))
    }

    #[test]
    fn selected_runtime_archives_are_carried_byte_for_byte() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let provenance = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Elixir,
            Some(b"exact-otp-archive"),
            Some(b"exact-elixir-archive"),
        )
        .unwrap();

        let otp = generated_archive(temp.path(), "otp", b"exact-otp-archive");
        let elixir = generated_archive(temp.path(), "elixir", b"exact-elixir-archive");
        assert_eq!(std::fs::read(&otp).unwrap(), b"exact-otp-archive");
        assert_eq!(std::fs::read(&elixir).unwrap(), b"exact-elixir-archive");
        write_config_for_test(temp.path(), &provenance, "").unwrap();
        prune_runtime_archives(temp.path(), &provenance).unwrap();
        let config = std::fs::read_to_string(temp.path().join(".cargo/config.toml")).unwrap();
        assert!(config.contains(&format!(
            "DREAMVM_EMBED_OTP_ARCHIVE = {{ value = \".dreamvm/runtime/otp-{}.zip\", relative = true, force = true }}",
            sha256_hex(b"exact-otp-archive")
        )));
        assert!(config.contains(&format!(
            "DREAMVM_EMBED_ELIXIR_ARCHIVE = {{ value = \".dreamvm/runtime/elixir-{}.zip\", relative = true, force = true }}",
            sha256_hex(b"exact-elixir-archive")
        )));
        assert_eq!(config.matches("relative = true").count(), 2);
        assert_eq!(config.matches("force = true").count(), 2);
        assert_eq!(
            provenance.otp_sha256.as_deref(),
            Some(sha256_hex(b"exact-otp-archive").as_str())
        );
        assert_eq!(
            provenance.elixir_sha256.as_deref(),
            Some(sha256_hex(b"exact-elixir-archive").as_str())
        );

        let minimal = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Minimal,
            None,
            None,
        )
        .unwrap();
        assert_eq!(minimal, MaterializedRuntimeArchives::default());
        write_config_for_test(temp.path(), &minimal, "").unwrap();
        prune_runtime_archives(temp.path(), &minimal).unwrap();
        assert!(!otp.exists() && !elixir.exists());
        let config = std::fs::read_to_string(temp.path().join(".cargo/config.toml")).unwrap();
        assert!(!config.contains("DREAMVM_EMBED_OTP_ARCHIVE"));
        assert!(!config.contains("DREAMVM_EMBED_ELIXIR_ARCHIVE"));
    }

    /// A failed archive write leaves the previous archives and the Cargo
    /// configuration naming them as they were.
    #[test]
    fn a_failed_runtime_archive_write_keeps_the_previous_configuration() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let first = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Elixir,
            Some(b"otp-1"),
            Some(b"elixir-1"),
        )
        .unwrap();
        write_config_for_test(temp.path(), &first, "").unwrap();
        prune_runtime_archives(temp.path(), &first).unwrap();
        let config_path = temp.path().join(".cargo/config.toml");
        let config = std::fs::read_to_string(&config_path).unwrap();

        // Block the second archive's name with a non-empty directory.
        let blocked = generated_archive(temp.path(), "elixir", b"elixir-2");
        std::fs::create_dir_all(blocked.join("occupied")).unwrap();
        let error = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Elixir,
            Some(b"otp-2"),
            Some(b"elixir-2"),
        )
        .unwrap_err();
        assert!(error.contains("cannot publish"), "{error}");
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), config);
        for (prefix, bytes) in [("otp", &b"otp-1"[..]), ("elixir", &b"elixir-1"[..])] {
            assert_eq!(
                std::fs::read(generated_archive(temp.path(), prefix, bytes)).unwrap(),
                bytes,
                "the configured {prefix} archive must stay in place"
            );
        }
    }

    #[test]
    fn selected_runtime_requires_a_distribution_that_carries_it() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let error =
            materialize_runtime_archives_from(temp.path(), ManifestRuntimeProfile::Otp, None, None)
                .unwrap_err();

        assert!(error.contains("[project] runtime needs OTP"));
        assert!(error.contains("built without `embedded-otp`"));

        let error = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Elixir,
            Some(b"otp"),
            None,
        )
        .unwrap_err();
        assert!(error.contains("built without `embedded-elixir`"), "{error}");
        assert!(
            !generated_archive(temp.path(), "otp", b"otp").exists(),
            "a runtime that cannot be built must not publish part of its archives"
        );
    }

    #[test]
    fn cached_runtime_archives_replace_a_cached_file_with_other_bytes() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let runtimes = scratch.path().join("runtimes");
        std::fs::create_dir_all(&runtimes).unwrap();
        let cached = runtimes.join(format!("otp-{}.zip", sha256_hex(b"otp-bytes")));
        std::fs::write(&cached, b"otp-bytez").unwrap();

        let archives = materialize_cached_runtime_archives_from(
            scratch.path(),
            ManifestRuntimeProfile::Otp,
            Some(b"otp-bytes"),
            None,
        )
        .unwrap();
        assert_eq!(std::fs::read(&cached).unwrap(), b"otp-bytes");
        assert_eq!(
            archives.otp_sha256.as_deref(),
            Some(sha256_hex(b"otp-bytes").as_str())
        );

        let missing = materialize_cached_runtime_archives_from(
            scratch.path(),
            ManifestRuntimeProfile::Elixir,
            Some(b"other-otp-bytes"),
            None,
        )
        .unwrap_err();
        assert!(
            missing.contains("built without `embedded-elixir`"),
            "{missing}"
        );
        assert!(
            !runtimes
                .join(format!("otp-{}.zip", sha256_hex(b"other-otp-bytes")))
                .exists(),
            "a runtime that cannot be built must not publish part of its archives"
        );
    }

    /// Something other than a regular file at a cached archive's name is
    /// replaced without being opened, so a FIFO cannot stall the build.
    #[cfg(unix)]
    #[test]
    fn cached_runtime_archives_replace_a_fifo_without_opening_it() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let runtimes = scratch.path().join("runtimes");
        std::fs::create_dir_all(&runtimes).unwrap();
        let cached = runtimes.join(format!("otp-{}.zip", sha256_hex(b"otp-bytes")));
        let status = std::process::Command::new("mkfifo")
            .arg(&cached)
            .status()
            .expect("run mkfifo");
        assert!(status.success());

        materialize_cached_runtime_archives_from(
            scratch.path(),
            ManifestRuntimeProfile::Otp,
            Some(b"otp-bytes"),
            None,
        )
        .unwrap();
        assert!(std::fs::metadata(&cached).unwrap().is_file());
        assert_eq!(std::fs::read(&cached).unwrap(), b"otp-bytes");
    }

    #[cfg(unix)]
    #[test]
    fn cached_runtime_archives_refuse_a_scratch_path_cargo_cannot_name() {
        use std::os::unix::ffi::OsStrExt;

        let temp = cargo_test_tempdir().expect("tempdir");
        let scratch = temp
            .path()
            .join(std::ffi::OsStr::from_bytes(b"scratch-\xff"));
        let error = materialize_cached_runtime_archives_from(
            &scratch,
            ManifestRuntimeProfile::Otp,
            Some(b"otp-bytes"),
            None,
        )
        .unwrap_err();
        assert!(error.contains("is not valid UTF-8"), "{error}");
    }

    /// Exercise the ejected project as an external Cargo consumer. The source
    /// directory that generated it is removed before Cargo runs, so every path
    /// needed by `cargo check` must travel inside the copied project.
    #[test]
    fn copied_away_generated_project_checks_with_bundled_sources() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let original_app = temp.path().join("original-app");
        let generated = original_app.join("build/dreamvm");
        let native = original_app.join("native/local-native");
        let copied_app = temp.path().join("copied-app");
        let copied = copied_app.join("build/dreamvm");
        std::fs::create_dir_all(generated.join("src")).expect("generated src");
        std::fs::create_dir_all(native.join("src")).expect("native src");
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"local-native\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("native Cargo.toml");
        std::fs::write(native.join("src/lib.rs"), "pub fn linked() {}\n").expect("native lib.rs");
        materialize_runtime_source(&generated).expect("extract runtime source bundle");
        let runtime_archives =
            materialize_runtime_archives(&generated, ManifestRuntimeProfile::Otp)
                .expect("carry the distribution OTP archive");
        std::fs::write(generated.join("build.rs"), generate_static_build_rs())
            .expect("generated build script");
        let bundled_dream = generated.join(".dreamvm/source/dreamvm");
        assert!(bundled_dream.join("LICENSE").is_file());
        assert!(bundled_dream.join("NOTICE").is_file());
        assert!(bundled_dream.join("Cargo.lock").is_file());
        assert!(bundled_dream.join("rust-toolchain.toml").is_file());
        assert!(bundled_dream.join("crates/dreamvm-cli/build.rs").is_file());
        assert!(
            !bundled_dream.join("crates/dreamvm-cli/tests").exists(),
            "developer-only test trees must not inflate the compilation bundle"
        );

        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"otp\"\n[build]\nsnapshot = false\n[rust]\nmanifest = \"native/local-native/Cargo.toml\"\n",
        )
        .expect("local native manifest");
        discover_rust_crates(&mut manifest, &original_app).expect("discover local-native");
        std::fs::write(
            generated.join("Cargo.toml"),
            generate_cargo_toml(&manifest, &original_app, &generated),
        )
        .expect("generated Cargo.toml");
        write_config_for_test(&generated, &runtime_archives, "")
            .expect("generated Cargo configuration");
        std::fs::write(
            generated.join("src/main.rs"),
            generate_main_rs(
                &manifest,
                "x86_64-unknown-linux-gnu",
                "",
                "",
                &runtime_archives,
                &[],
                None,
            ),
        )
        .expect("generated main.rs");
        std::fs::copy(
            bundled_dream.join("Cargo.lock"),
            generated.join("Cargo.lock"),
        )
        .expect("seed generated project lockfile");

        copy_dir(&original_app, &copied_app);
        std::fs::remove_dir_all(&original_app).expect("remove generator-side application");
        let copied_otp = std::fs::read(copied.join(format!(
            ".dreamvm/runtime/otp-{}.zip",
            runtime_archives.otp_sha256.as_deref().unwrap()
        )))
        .unwrap();
        assert_eq!(
            runtime_archives.otp_sha256.as_deref(),
            Some(sha256_hex(&copied_otp).as_str()),
            "copied archive bytes must retain the stamped digest"
        );
        assert!(
            std::fs::read_to_string(copied.join("src/main.rs"))
                .unwrap()
                .contains(runtime_archives.otp_sha256.as_deref().unwrap()),
            "copied generated source must retain the archive digest stamp"
        );

        let target = std::env::current_exe()
            .expect("test executable")
            .ancestors()
            .nth(3)
            .expect("Cargo target root")
            .to_path_buf();
        let output = std::process::Command::new("cargo")
            .args(["check", "--offline"])
            .current_dir(&copied)
            .env("CARGO_TARGET_DIR", target)
            .env("DREAMVM_OTP_ROOT", copied.join("missing-otp-root"))
            .env(
                "DREAMVM_EMBED_OTP_ROOT",
                copied.join("missing-embed-otp-root"),
            )
            .env(
                "DREAMVM_EMBED_OTP_ARCHIVE",
                copied.join("wrong-ambient-otp.zip"),
            )
            .output()
            .expect("run cargo check on copied project");
        assert!(
            output.status.success(),
            "copied generated project must check without the original checkout:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Test-only copy of the generated fixture tree, which contains only
    /// regular files and directories (no symlinks), so plain recursion and
    /// `fs::copy` are sufficient.
    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("copy destination");
        for entry in std::fs::read_dir(from).expect("read copy source") {
            let entry = entry.expect("copy source entry");
            let destination = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &destination);
            } else {
                std::fs::copy(entry.path(), destination).expect("copy source file");
            }
        }
    }

    /// The generated source must EMIT the native-crate registration and the
    /// caller-supplied build-info stamps: this is a source-text witness, not a
    /// link or digest-calculation boundary (the copied-project test below runs
    /// `cargo check` on a generated tree, and the materializer tests cover the
    /// digests it stamps).
    #[test]
    fn generated_main_emits_native_use_items_and_build_info_stamps() {
        let m = sample_manifest_with_natives();
        let runtime_archives = MaterializedRuntimeArchives {
            otp_sha256: Some("otp-sha".into()),
            elixir_sha256: Some("elixir-sha".into()),
            cargo_env: String::new(),
        };
        let main = generate_main_rs(
            &m,
            "x86_64-unknown-linux-gnu",
            "aa11",
            "bb22",
            &runtime_archives,
            &[],
            None,
        );
        assert!(main.contains("use ex_tokenize_native as _;"));
        assert!(main.contains("use acme_hsm as _;"));
        assert!(main.contains("manifest_sha256: \"aa11\".to_string()"));
        assert!(main.contains("lockfile_sha256: \"bb22\".to_string()"));
        assert!(main.contains("rust_target: \"x86_64-unknown-linux-gnu\".to_string()"));
        assert!(main.contains("otp_archive_sha256: Some(\"otp-sha\".to_string())"));
        assert!(main.contains("elixir_archive_sha256: Some(\"elixir-sha\".to_string())"));
        assert!(main.contains("applications: vec!["));
        assert!(main.contains("application_bundle_sha256: None"));
        assert!(main.contains(
            "dreamvm_runner::NativeCrate { name: \"ex_tokenize_native\".to_string(), source: \"1.3.0\".to_string(), rustler_shim: false }"
        ));
        assert!(main.contains("RuntimeProfile::Elixir"));
        assert!(main.contains("dreamvm_runner::run_with_bundle(bundle)"));
        assert!(main.contains("runtime_profile: \"elixir\".to_string()"));
    }

    #[test]
    fn generated_main_embeds_the_project_entry_for_run() {
        let mut m = sample_manifest_with_natives();
        let archives = MaterializedRuntimeArchives {
            otp_sha256: None,
            elixir_sha256: None,
            cargo_env: String::new(),
        };
        let plain = generate_main_rs(
            &m,
            "x86_64-unknown-linux-gnu",
            "a",
            "b",
            &archives,
            &[],
            None,
        );
        assert!(!plain.contains("register_project_entry"));

        m.project.entry = Some("Elixir.Shop:main/0".to_owned());
        m.project.start_apps = vec!["shop".to_owned()];
        let main = generate_main_rs(
            &m,
            "x86_64-unknown-linux-gnu",
            "a",
            "b",
            &archives,
            &[],
            None,
        );
        assert!(main.contains(
            "dreamvm_runner::register_project_entry(dreamvm_runner::EmbeddedProjectEntry { entry: Some(\"Elixir.Shop:main/0\"), start_apps: &[\"shop\"] });"
        ));
    }

    /// A real, loadable `probe` module (the packer validates `.beam` bytes);
    /// `extra_export` makes a distinct but equally valid revision.
    fn probe_beam(extra_export: bool) -> Vec<u8> {
        let mut exports = vec![dreamvm_build::companion_stubs::CompanionExportSpec {
            name: "run".to_owned(),
            arity: 0,
            drmt_spec: None,
        }];
        if extra_export {
            exports.push(dreamvm_build::companion_stubs::CompanionExportSpec {
                name: "changed".to_owned(),
                arity: 0,
                drmt_spec: None,
            });
        }
        dreamvm_build::companion_stubs::synthesize_companion_beam(
            &dreamvm_build::companion_stubs::CompanionModuleInput {
                module: "probe".to_owned(),
                exports,
                spec_verified: false,
                rust_crate: None,
            },
        )
        .expect("synthesize probe beam")
    }

    /// Rewrite every fixture file's mtime (only metadata changes), so a pack
    /// after this call sees different host timestamps over identical content.
    fn bump_tree_mtime(root: &Path) {
        let thirty_years = std::time::Duration::from_secs(30 * 365 * 24 * 3600);
        let then = std::time::SystemTime::UNIX_EPOCH + thirty_years;
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(then)
                        .unwrap();
                }
            }
        }
    }

    #[test]
    fn application_archive_is_deterministic_and_runtime_validated() {
        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("probe-1.0.0");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::create_dir_all(root.join("priv/nested")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(root.join("ebin/probe.beam"), probe_beam(false)).unwrap();
        std::fs::write(root.join("priv/nested/message.txt"), b"hello").unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: root.clone(),
        };

        let first = pack_application(&application.name, &application.version, &root).unwrap();
        bump_tree_mtime(&root);
        let second = pack_application(&application.name, &application.version, &root).unwrap();
        assert_eq!(first, second, "host timestamps must not affect the archive");
        let first_sha = sha256_hex(&first);

        // Runtime-side assertions: the archive must be ADMITTED by the loader
        // validation (`EmbeddedApplication::from_zip_bytes`) and carry the
        // manifest identity. Module load/invocation is not exercised here.
        let payload =
            dreamvm_core_code::EmbeddedApplication::from_zip_bytes("probe", "1.0.0", first)
                .unwrap();
        assert_eq!(payload.name(), "probe");
        assert_eq!(payload.version(), "1.0.0");

        std::fs::write(root.join("priv/nested/message.txt"), b"changed").unwrap();
        let changed_sha =
            sha256_hex(&pack_application(&application.name, &application.version, &root).unwrap());
        assert_ne!(
            first_sha, changed_sha,
            "payload changes must alter reported build provenance"
        );

        // Provenance end-to-end: materialize the bundle through the
        // production materializer, then emit its REAL per-application digest
        // and aggregate bundle digest through `generate_main_rs`.
        let manifest = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
                snapshot: false,
                snapshot_explicit: true,
            },
            applications: vec![application.clone()],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
            rust: ResolvedRustBuild::default(),
            build: ResolvedBuildPolicy::default(),
            project: ProjectSection::default(),
            toolchain: ToolchainSection::default(),
        };
        let generated = dir.path().join("generated");
        let bundle = materialize_for_test(&manifest, dir.path(), &generated).unwrap();
        assert_eq!(
            bundle.applications[0].sha256, changed_sha,
            "the materializer must stamp the same digest the packer produced"
        );
        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "manifest",
            "lock",
            &MaterializedRuntimeArchives::default(),
            &bundle.applications,
            bundle.bundle_sha256.as_deref(),
        );
        let app_sha = bundle.applications[0].sha256.as_str();
        assert!(main.contains(&format!("sha256: {app_sha:?}.to_string()")));
        let bundle_sha = bundle.bundle_sha256.as_deref().unwrap();
        assert!(main.contains(&format!(
            "application_bundle_sha256: Some({bundle_sha:?}.to_string())"
        )));
    }

    /// A usable ejected build (`probe` 1.0.0) and the manifest that would
    /// replace it with 2.0.0, which retires the 1.0.0 archive.
    fn ejected_probe_build(dir: &Path) -> (PathBuf, impl Fn(&str) -> BuildManifest) {
        let root = dir.join("probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(root.join("ebin/probe.beam"), probe_beam(false)).unwrap();
        let manifest = move |version: &str| BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
                snapshot: false,
                snapshot_explicit: true,
            },
            applications: vec![ApplicationSection {
                name: "probe".to_string(),
                version: version.to_string(),
                path: root.clone(),
            }],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
            rust: ResolvedRustBuild::default(),
            build: ResolvedBuildPolicy::default(),
            project: ProjectSection::default(),
            toolchain: ToolchainSection::default(),
        };
        (dir.join("generated"), manifest)
    }

    fn bump_probe_to_2(dir: &Path) {
        std::fs::write(
            dir.join("probe/ebin/probe.app"),
            b"{application, probe, [{vsn, \"2.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
    }

    /// A build that fails after it has written `Cargo.toml` and the Cargo configuration, such
    /// as a failed `cargo fetch`, leaves generation 1 whole: manifest, configuration, lock,
    /// application archives and runtime archives. Nothing it retires goes before the commit.
    #[test]
    fn a_failed_fetch_leaves_the_previous_generation_whole() {
        let dir = cargo_test_tempdir().unwrap();
        let (generated, manifest) = ejected_probe_build(dir.path());
        let archives = |otp: &'static [u8]| {
            materialize_runtime_archives_from(
                &generated,
                ManifestRuntimeProfile::Otp,
                Some(otp),
                None,
            )
            .unwrap()
        };
        // Writes a generation up to the point where `cargo fetch` runs.
        let stage = |generation: &mut GenerationBackup,
                     version: &str,
                     runtime: &MaterializedRuntimeArchives,
                     marker: &str| {
            let manifest = manifest(version);
            let companions = resolve_companion_modules_for_manifest(&manifest, dir.path()).unwrap();
            materialize_application_bundle(
                &manifest,
                dir.path(),
                &generated,
                &companions,
                &Default::default(),
                generation,
            )
            .unwrap();
            write_generated_file(
                generation,
                &generated.join("Cargo.toml"),
                format!("# {marker}\n").as_bytes(),
            )
            .unwrap();
            write_generated_cargo_config(&generated, runtime, &format!("# {marker}\n"), generation)
                .unwrap();
            let lock = generated.join("Cargo.lock");
            generation.snapshot(&lock).unwrap();
            std::fs::write(&lock, format!("# {marker} seeded\n")).unwrap();
            // `cargo fetch` rewrites the lock itself.
            std::fs::write(&lock, format!("# {marker} fetched\n")).unwrap();
        };
        let tracked = ["Cargo.toml", ".cargo/config.toml", "Cargo.lock"];
        let read_all = || -> Vec<Vec<u8>> {
            tracked
                .iter()
                .map(|file| std::fs::read(generated.join(file)).unwrap())
                .collect()
        };

        let first_runtime = archives(b"otp-1");
        let mut generation = GenerationBackup::new(&generated);
        stage(&mut generation, "1.0.0", &first_runtime, "one");
        generation.commit();
        prune_runtime_archives(&generated, &first_runtime).unwrap();
        let before = read_all();
        let old_app = generated.join(".dreamvm/applications/probe-1.0.0.zip");
        let old_app_bytes = std::fs::read(&old_app).unwrap();
        let old_runtime = generated_archive(&generated, "otp", b"otp-1");

        bump_probe_to_2(dir.path());
        let second_runtime = archives(b"otp-2");
        let mut generation = GenerationBackup::new(&generated);
        stage(&mut generation, "2.0.0", &second_runtime, "two");
        assert_ne!(read_all(), before);
        assert!(
            !old_app.exists(),
            "the stale application archive is moved aside"
        );
        // `cargo fetch` fails here.
        drop(generation);

        assert_eq!(
            read_all(),
            before,
            "the manifest, configuration and lock are restored"
        );
        assert_eq!(std::fs::read(&old_app).unwrap(), old_app_bytes);
        assert!(
            !generated
                .join(".dreamvm/applications/probe-2.0.0.zip")
                .exists()
        );
        assert!(
            old_runtime.is_file(),
            "the runtime archive the old configuration names stays"
        );

        // The same generation, committed, keeps the new files and retires the old runtime.
        let mut generation = GenerationBackup::new(&generated);
        stage(&mut generation, "2.0.0", &second_runtime, "two");
        generation.commit();
        assert!(
            old_runtime.is_file(),
            "commit alone retires no runtime archive"
        );
        prune_runtime_archives(&generated, &second_runtime).unwrap();
        assert!(!old_runtime.exists());
        assert!(generated_archive(&generated, "otp", b"otp-2").is_file());
        assert!(!old_app.exists());
    }

    #[test]
    fn a_failed_notice_write_restores_the_previous_archives() {
        let dir = cargo_test_tempdir().unwrap();
        let (generated, manifest) = ejected_probe_build(dir.path());
        materialize_for_test(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        let old = generated.join(".dreamvm/applications/probe-1.0.0.zip");
        let old_bytes = std::fs::read(&old).unwrap();

        // The notices cannot be published after the archives were replaced.
        let notices = generated.join(".dreamvm/notices");
        std::fs::remove_dir_all(&notices).unwrap();
        std::fs::write(&notices, b"not a directory").unwrap();
        bump_probe_to_2(dir.path());
        materialize_for_test(&manifest("2.0.0"), dir.path(), &generated)
            .expect_err("the notices cannot be written");

        assert_eq!(std::fs::read(&old).unwrap(), old_bytes);
        assert!(
            !generated
                .join(".dreamvm/applications/probe-2.0.0.zip")
                .exists(),
            "the failed generation's archive is discarded"
        );
        assert!(
            std::fs::read_dir(generated.join(".dreamvm"))
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("rollback-")),
            "backups are cleaned up"
        );
    }

    #[test]
    fn an_uncommitted_generation_restores_the_previous_archives() {
        let dir = cargo_test_tempdir().unwrap();
        let (generated, manifest) = ejected_probe_build(dir.path());
        materialize_for_test(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        let old = generated.join(".dreamvm/applications/probe-1.0.0.zip");
        let old_bytes = std::fs::read(&old).unwrap();

        // Everything is written, then a consumer (`main.rs`, the Cargo
        // configuration) fails: dropping the generation is the failure path.
        bump_probe_to_2(dir.path());
        let next = manifest("2.0.0");
        let companions = resolve_companion_modules_for_manifest(&next, dir.path()).unwrap();
        let mut generation = GenerationBackup::new(&generated);
        materialize_application_bundle(
            &next,
            dir.path(),
            &generated,
            &companions,
            &Default::default(),
            &mut generation,
        )
        .unwrap();
        assert!(!old.exists(), "the stale archive is retired in the attempt");
        drop(generation);

        assert_eq!(std::fs::read(&old).unwrap(), old_bytes);
        assert!(
            !generated
                .join(".dreamvm/applications/probe-2.0.0.zip")
                .exists()
        );

        // Committed, the same attempt keeps the new generation.
        let mut generation = GenerationBackup::new(&generated);
        materialize_application_bundle(
            &next,
            dir.path(),
            &generated,
            &companions,
            &Default::default(),
            &mut generation,
        )
        .unwrap();
        generation.commit();
        assert!(!old.exists());
        assert!(
            generated
                .join(".dreamvm/applications/probe-2.0.0.zip")
                .is_file()
        );
    }

    #[test]
    fn a_failed_second_write_restores_the_first_replacement_and_retired_files() {
        let dir = cargo_test_tempdir().unwrap();
        let first = dir.path().join("first.zip");
        let second = dir.path().join("second.zip");
        let retired = dir.path().join("retired.zip");
        for (path, bytes) in [
            (&first, "old first"),
            (&second, "old second"),
            (&retired, "old"),
        ] {
            std::fs::write(path, bytes).unwrap();
        }
        let created = dir.path().join("created.zip");

        let mut generation = GenerationBackup::new(dir.path());
        generation.replace(&first, b"new first").unwrap();
        generation.replace(&created, b"created").unwrap();
        generation.remove(&retired).unwrap();
        generation
            .replace(&dir.path().join("missing/second.zip"), b"new second")
            .expect_err("the parent directory does not exist");
        assert_eq!(std::fs::read(&first).unwrap(), b"new first");
        drop(generation);

        assert_eq!(std::fs::read(&first).unwrap(), b"old first");
        assert_eq!(std::fs::read(&second).unwrap(), b"old second");
        assert_eq!(std::fs::read(&retired).unwrap(), b"old");
        assert!(!created.exists());
    }

    #[test]
    fn application_bundle_preserves_unchanged_archives_and_removes_stale_ones() {
        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(root.join("ebin/probe.beam"), probe_beam(false)).unwrap();
        let generated = dir.path().join("generated");
        let manifest = |version: &str| BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
                snapshot: false,
                snapshot_explicit: true,
            },
            applications: vec![ApplicationSection {
                name: "probe".to_string(),
                version: version.to_string(),
                path: root.clone(),
            }],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
            rust: ResolvedRustBuild::default(),
            build: ResolvedBuildPolicy::default(),
            project: ProjectSection::default(),
            toolchain: ToolchainSection::default(),
        };

        materialize_for_test(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        let first = generated.join(".dreamvm/applications/probe-1.0.0.zip");
        let original_archive = std::fs::read(&first).unwrap();
        let original_mtime = std::fs::metadata(&first).unwrap().modified().unwrap();
        let mut permissions = std::fs::metadata(&first).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&first, permissions).unwrap();
        materialize_for_test(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        assert!(
            std::fs::metadata(&first).unwrap().permissions().readonly(),
            "byte-identical application archives must retain their metadata"
        );
        assert_eq!(
            std::fs::metadata(&first).unwrap().modified().unwrap(),
            original_mtime,
            "byte-identical application archives must not be rewritten"
        );

        std::fs::write(root.join("ebin/probe.beam"), probe_beam(true)).unwrap();
        materialize_for_test(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        assert_ne!(
            std::fs::read(&first).unwrap(),
            original_archive,
            "a changed application must replace a readonly generated archive"
        );
        let mut permissions = std::fs::metadata(&first).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&first, permissions).unwrap();

        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"2.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        materialize_for_test(&manifest("2.0.0"), dir.path(), &generated).unwrap();
        assert!(!first.exists(), "old application archive must be removed");
        assert!(
            generated
                .join(".dreamvm/applications/probe-2.0.0.zip")
                .is_file()
        );

        let empty = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
                snapshot: false,
                snapshot_explicit: true,
            },
            applications: Vec::new(),
            beam_projects: Vec::new(),
            native: NativeSection::default(),
            rust: ResolvedRustBuild::default(),
            build: ResolvedBuildPolicy::default(),
            project: ProjectSection::default(),
            toolchain: ToolchainSection::default(),
        };
        materialize_for_test(&empty, dir.path(), &generated).unwrap();
        assert!(!generated.join(".dreamvm/applications").exists());
        assert!(
            !generated.join(".dreamvm/notices").exists(),
            "a generation without applications retires the notices it published before"
        );
    }

    #[cfg(unix)]
    #[test]
    fn application_bundle_replaces_a_symlinked_generated_root_without_pruning_its_target() {
        use std::os::unix::fs::symlink;

        let dir = cargo_test_tempdir().unwrap();
        let application = dir.path().join("probe");
        std::fs::create_dir_all(application.join("ebin")).unwrap();
        std::fs::write(
            application.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(application.join("ebin/probe.beam"), probe_beam(false)).unwrap();

        let generated = dir.path().join("generated");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(generated.join(".dreamvm")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("keep-me");
        let unrelated = outside.join("stale-looking.zip");
        std::fs::write(&sentinel, b"outside").unwrap();
        std::fs::write(&unrelated, b"also outside").unwrap();
        symlink(&outside, generated.join(".dreamvm/applications")).unwrap();

        let manifest = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
                snapshot: false,
                snapshot_explicit: true,
            },
            applications: vec![ApplicationSection {
                name: "probe".to_owned(),
                version: "1.0.0".to_owned(),
                path: application,
            }],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
            rust: ResolvedRustBuild::default(),
            build: ResolvedBuildPolicy::default(),
            project: ProjectSection::default(),
            toolchain: ToolchainSection::default(),
        };
        materialize_for_test(&manifest, dir.path(), &generated).unwrap();

        assert_eq!(std::fs::read(&sentinel).unwrap(), b"outside");
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"also outside");
        let applications = generated.join(".dreamvm/applications");
        assert!(
            !std::fs::symlink_metadata(&applications)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(applications.join("probe-1.0.0.zip").is_file());
    }

    #[test]
    fn application_bundle_rejects_overlapping_archive_roots() {
        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("shared");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/app_a.app"),
            b"{application, app_a, [{vsn, \"1\"}, {applications, [kernel, stdlib]}]}.",
        )
        .unwrap();
        let overlapping = |app_b_path: String, out: &str| {
            let manifest = BuildManifest::parse(&format!(
                "[project]\nruntime = \"otp\"\n[[project.applications]]\nname = \"app_a\"\nversion = \"1\"\npath = {:?}\n[[project.applications]]\nname = \"app_b\"\nversion = \"2\"\npath = {:?}\n",
                root.display().to_string(),
                app_b_path
            ))
            .unwrap();
            let generated = dir.path().join(out);
            let error = materialize_for_test(&manifest, dir.path(), &generated).unwrap_err();
            assert!(error.to_string().contains("archive roots"));
            assert!(error.to_string().contains("overlap"));
        };

        // Equal roots.
        overlapping(root.display().to_string(), "generated-equal");
        // Distinct ancestor/descendant roots are the same refusal.
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        overlapping(nested.display().to_string(), "generated-nested");
    }

    #[cfg(unix)]
    #[test]
    fn explicit_application_rejects_an_executable_port() {
        use std::os::unix::fs::PermissionsExt;

        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::create_dir_all(root.join("priv")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}] }.",
        )
        .unwrap();
        std::fs::write(root.join("priv/worker"), b"#!/bin/sh\n").unwrap();
        let mut permissions = std::fs::metadata(root.join("priv/worker"))
            .unwrap()
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(root.join("priv/worker"), permissions).unwrap();

        let manifest = BuildManifest::parse(&format!(
            "[project]\nruntime = \"minimal\"\n[[project.applications]]\nname = \"probe\"\nversion = \"1.0.0\"\npath = {:?}\n",
            root.display().to_string()
        ))
        .unwrap();
        let error =
            materialize_for_test(&manifest, dir.path(), &dir.path().join("out")).unwrap_err();

        assert!(matches!(&error, BuildError::BadApplication(_)));
        assert!(
            error
                .to_string()
                .contains("unsupported native asset or executable port")
        );
        assert!(error.to_string().contains("priv/worker"));
    }

    #[test]
    fn application_packer_rejects_an_oversized_file_with_its_metadata_size() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        let oversized = std::fs::File::create(dir.path().join("ebin/huge.beam")).unwrap();
        oversized
            .set_len(dreamvm_core_code::MAX_APPLICATION_FILE_BYTES + 1)
            .unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };

        let error =
            pack_application(&application.name, &application.version, dir.path()).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("huge.beam"));
        assert!(message.contains("limit"));
        assert!(message.contains(&format!(
            "is {} bytes",
            dreamvm_core_code::MAX_APPLICATION_FILE_BYTES + 1
        )));
    }

    #[test]
    fn application_resource_rejects_an_oversized_file_with_its_metadata_size() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        let resource = std::fs::File::create(dir.path().join("ebin/probe.app")).unwrap();
        resource
            .set_len(dreamvm_core_code::MAX_APP_RESOURCE_BYTES as u64 + 1)
            .unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };

        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Elixir,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("probe.app"));
        assert!(message.contains(".app resource limit"));
        assert!(message.contains(&format!(
            "is {} bytes; .app resource limit is {} bytes",
            dreamvm_core_code::MAX_APP_RESOURCE_BYTES as u64 + 1,
            dreamvm_core_code::MAX_APP_RESOURCE_BYTES as u64
        )));
    }

    #[cfg(unix)]
    #[test]
    fn bounded_file_read_rejects_content_larger_than_reported_metadata() {
        let error = read_bounded_file(Path::new("/dev/zero"), 32, "test limit").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("read back 33 bytes"), "{message}");
        assert!(message.contains("test limit"), "{message}");
    }

    #[test]
    fn application_resource_must_match_manifest_identity() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };

        // Version mismatch: same name, different vsn.
        std::fs::write(
            dir.path().join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"2.0.0\"}]}.",
        )
        .unwrap();
        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Elixir,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("does not match .app version"));

        // Name mismatch: the .app file declares a different application.
        std::fs::write(
            dir.path().join("ebin/probe.app"),
            b"{application, other, [{vsn, \"1.0.0\"}]}.",
        )
        .unwrap();
        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Elixir,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("does not match .app name"));
    }

    #[test]
    fn otp_profile_rejects_an_elixir_application_dependency() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };

        // Declared under `applications`.
        std::fs::write(
            dir.path().join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {applications, [kernel, stdlib, elixir]}]}.",
        )
        .unwrap();
        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Otp,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("use runtime = \"elixir\""));

        // Declared under `included_applications` is refused the same way.
        std::fs::write(
            dir.path().join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {included_applications, [elixir]}]}.",
        )
        .unwrap();
        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Otp,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("use runtime = \"elixir\""));
    }

    #[test]
    fn minimal_profile_requires_declared_application_dependencies() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };
        for field in ["applications", "included_applications"] {
            for profile in [
                ManifestRuntimeProfile::None,
                ManifestRuntimeProfile::Minimal,
            ] {
                std::fs::write(
                    dir.path().join("ebin/probe.app"),
                    format!(
                        "{{application, probe, [{{vsn, \"1.0.0\"}}, {{{field}, [missing_app]}}]}}."
                    )
                    .as_bytes(),
                )
                .unwrap();
                let error = validate_application_resource(
                    &application,
                    profile,
                    dir.path(),
                    &std::collections::BTreeSet::from(["probe"]),
                )
                .unwrap_err();
                assert!(error.to_string().contains("missing_app"));
                assert!(
                    error
                        .to_string()
                        .contains("only declared [[project.applications]]")
                );
            }
        }
    }

    #[test]
    fn generated_sources_parse_as_rust_and_toml() {
        let m = sample_manifest_with_natives();
        let main = generate_main_rs(
            &m,
            "x86_64-unknown-linux-gnu",
            "aa",
            "bb",
            &MaterializedRuntimeArchives::default(),
            &[],
            Some("cc33"),
        );
        assert!(main.contains("application_bundle_sha256: Some(\"cc33\".to_string())"));
        syn::parse_file(&main).expect("generated main.rs must be valid Rust");
        let toml = generate_cargo_toml(
            &m,
            Path::new("/workspace"),
            Path::new("/workspace/build/dreamvm"),
        );
        toml::from_str::<toml::Value>(&toml).expect("generated Cargo.toml must be valid TOML");
    }

    #[test]
    fn publishes_the_built_binary_to_the_requested_path() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let built = dir.path().join("target/release/dreamvm");
        std::fs::create_dir_all(built.parent().unwrap()).expect("target dir");
        std::fs::write(&built, b"assembled-dreamvm").expect("built binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&built).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&built, permissions).unwrap();
        }
        let output = dir.path().join("dist/bin/dreamvm");
        // A previous publication is replaced wholesale: the new bytes and the
        // built binary's permission bits, not the old file's.
        std::fs::create_dir_all(output.parent().unwrap()).expect("output parent dir");
        std::fs::write(&output, b"previous-publication").expect("seed previous output");

        publish_artifact(&built, &output).expect("publish artifact");

        assert_eq!(
            std::fs::read(&output).expect("published binary"),
            b"assembled-dreamvm"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&output).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o755,
                "published binary must carry the built binary's exact permission \
                 bits, executable by the owner: {mode:o}"
            );
        }
    }

    /// The generated crate must resolve its `dreamvm-runner` dependency from a
    /// clean Cargo project without pulling workstation `dreamvm-cli` crates.
    #[test]
    fn the_generated_crate_resolves_with_cargo() {
        let dir = cargo_test_tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        materialize_runtime_source(dir.path()).expect("extract runtime source bundle");

        let manifest =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n")
                .unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            generate_cargo_toml(&manifest, dir.path(), dir.path()),
        )
        .expect("write toml");
        std::fs::write(
            dir.path().join("src/main.rs"),
            generate_main_rs(
                &manifest,
                "x86_64-unknown-linux-gnu",
                "",
                "",
                &MaterializedRuntimeArchives::default(),
                &[],
                None,
            ),
        )
        .expect("write main");

        let seed = std::fs::read(dir.path().join(".dreamvm/source/dreamvm/Cargo.lock"))
            .expect("materialized runtime carries its dependency lock");
        std::fs::write(dir.path().join("Cargo.lock"), &seed)
            .expect("seed the generated dependency graph");
        let out = std::process::Command::new("cargo")
            .args(cargo_fetch_args("x86_64-unknown-linux-gnu", false))
            .current_dir(dir.path())
            .output()
            .expect("spawn cargo");

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "the generated crate must resolve; seeded `cargo fetch` failed:\n{stderr}"
        );
        let resolved: toml::Value = toml::from_str(
            &std::fs::read_to_string(dir.path().join("Cargo.lock")).expect("resolved lockfile"),
        )
        .expect("resolved lockfile is valid TOML");
        let pkg_names: BTreeSet<&str> = resolved["package"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert!(pkg_names.contains("dreamvm-assembled"));
        assert!(pkg_names.contains("dreamvm-runner"));
        assert!(
            !pkg_names.contains("dreamvm-cli"),
            "assembled binaries must not depend on dreamvm-cli"
        );
        assert!(
            !pkg_names.contains("dreamvm-build"),
            "assembled binaries must not depend on dreamvm-build"
        );
        assert!(
            !pkg_names.contains("ureq"),
            "assembled binaries must not depend on ureq"
        );
    }

    /// A crate that depends on this workspace's SDK by path, as the examples
    /// inside the repository do, written into `<root>/project/native/leaf`.
    fn path_dependent_leaf(root: &Path, sdk_dir: &Path) -> (PathBuf, BuildManifest) {
        let project = root.join("project");
        let leaf = project.join("native/leaf");
        std::fs::create_dir_all(leaf.join("src")).unwrap();
        let sdk = relative_path(&leaf, sdk_dir).unwrap_or_else(|| sdk_dir.to_path_buf());
        std::fs::write(
            leaf.join("Cargo.toml"),
            format!(
                "[workspace]\n[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 [dependencies]\ndreamvm = {{ path = {}, default-features = false, features = [\"beam-core\"] }}\n",
                toml_string(&sdk.display().to_string())
            ),
        )
        .unwrap();
        std::fs::write(leaf.join("src/lib.rs"), "").unwrap();
        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n[rust]\nmanifest = \"native/leaf/Cargo.toml\"\n",
        )
        .unwrap();
        discover_rust_crates(&mut manifest, &project).unwrap();
        (project, manifest)
    }

    #[test]
    fn a_path_dependency_on_this_workspace_builds_the_runner_from_it() {
        let workspace = own_dream_workspace().expect("tests run inside the DREAM workspace");
        let dir = cargo_test_tempdir().expect("tempdir");
        let (project, manifest) =
            path_dependent_leaf(dir.path(), &workspace.join("crates/dreamvm"));
        let source_root = sdk_path_workspace(&manifest, &project)
            .unwrap()
            .expect("the SDK path dependency selects this workspace");
        assert_eq!(source_root, workspace);

        let generated = dir.path().join("generated");
        std::fs::create_dir_all(generated.join("src")).unwrap();
        let toml =
            generate_cargo_toml_with_source_root(&manifest, &project, &generated, &source_root);
        std::fs::write(generated.join("Cargo.toml"), toml).unwrap();
        std::fs::write(generated.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::copy(workspace.join("Cargo.lock"), generated.join("Cargo.lock")).unwrap();
        let out = std::process::Command::new("cargo")
            .args(cargo_fetch_args("x86_64-unknown-linux-gnu", false))
            .current_dir(&generated)
            .output()
            .expect("spawn cargo");
        assert!(
            out.status.success(),
            "the runner and the leaf must share one SDK copy:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lock: toml::Value =
            toml::from_str(&std::fs::read_to_string(generated.join("Cargo.lock")).unwrap())
                .unwrap();
        let mut facade = lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|package| package["name"].as_str() == Some("dreamvm"));
        assert!(facade.next().unwrap().get("source").is_none());
        assert!(facade.next().is_none());
    }

    #[test]
    fn an_ejected_crate_inside_the_project_ignores_the_projects_sdk_patch() {
        let workspace = own_dream_workspace().expect("tests run inside the DREAM workspace");
        let dir = cargo_test_tempdir().expect("tempdir");
        let project = dir.path().join("project");
        let leaf = project.join("native/leaf");
        std::fs::create_dir_all(leaf.join("src")).unwrap();
        std::fs::write(
            leaf.join("Cargo.toml"),
            "[workspace]\n[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [dependencies]\ndreamvm = { version = \"=0.1.0-dev\", default-features = false }\n",
        )
        .unwrap();
        std::fs::write(leaf.join("src/lib.rs"), "").unwrap();
        // The project resolves the SDK from another copy for its own `cargo test`.
        std::fs::create_dir_all(project.join(".cargo")).unwrap();
        std::fs::write(
            project.join(".cargo/config.toml"),
            format!(
                "[patch.crates-io]\ndreamvm = {{ path = {} }}\n",
                toml_string(&workspace.join("crates/dreamvm").display().to_string())
            ),
        )
        .unwrap();
        let mut manifest = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n[rust]\nmanifest = \"native/leaf/Cargo.toml\"\n",
        )
        .unwrap();
        discover_rust_crates(&mut manifest, &project).unwrap();

        let generated = project.join("build/dreamvm");
        std::fs::create_dir_all(generated.join("src")).unwrap();
        materialize_runtime_source(&generated).expect("extract runtime source bundle");
        let archives =
            materialize_runtime_archives(&generated, ManifestRuntimeProfile::Minimal).unwrap();
        std::fs::write(
            generated.join("Cargo.toml"),
            generate_cargo_toml(&manifest, &project, &generated),
        )
        .unwrap();
        write_config_for_test(
            &generated,
            &archives,
            &sdk_patches(&manifest, &project, Path::new(DEFAULT_SOURCE_ROOT)),
        )
        .unwrap();
        std::fs::write(generated.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::copy(
            generated.join(DEFAULT_SOURCE_ROOT).join("Cargo.lock"),
            generated.join("Cargo.lock"),
        )
        .unwrap();
        let out = std::process::Command::new("cargo")
            .args(cargo_fetch_args("x86_64-unknown-linux-gnu", false))
            .current_dir(&generated)
            .output()
            .expect("spawn cargo");
        assert!(
            out.status.success(),
            "the generated crate's own SDK patch must win over the project's:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn source_crate_paths_join_components_and_survive_toml() {
        let manifest = BuildManifest::parse("[project]\nruntime = \"minimal\"\n").unwrap();
        for root in [
            Path::new(r"C:\repo\dreamvm"),
            Path::new("../sources/abc/dreamvm"),
        ] {
            let line = runner_dep_line(&manifest, root);
            let parsed: toml::Table = toml::from_str(&line).expect(&line);
            assert_eq!(
                parsed["dreamvm-runner"]["path"].as_str(),
                Some(
                    root.join("crates")
                        .join("dreamvm-runner")
                        .display()
                        .to_string()
                        .as_str()
                ),
                "{line}"
            );
        }
        let workspace = own_dream_workspace().expect("tests run inside the DREAM workspace");
        assert_eq!(
            Some(workspace.as_path()),
            Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2),
            "the emitted workspace is the path Cargo built from, never a verbatim canonical path"
        );
    }

    #[test]
    fn a_path_dependency_on_another_sdk_copy_is_refused_with_the_fix() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let elsewhere = dir.path().join("vendored/crates/dreamvm");
        std::fs::create_dir_all(elsewhere.join("src")).unwrap();
        std::fs::write(
            elsewhere.join("Cargo.toml"),
            "[package]\nname = \"dreamvm\"\nversion = \"0.1.0-dev\"\nedition = \"2024\"\n\
             [features]\nbeam-core = []\n",
        )
        .unwrap();
        std::fs::write(elsewhere.join("src/lib.rs"), "").unwrap();
        let (project, manifest) = path_dependent_leaf(dir.path(), &elsewhere);
        let error = sdk_path_workspace(&manifest, &project)
            .unwrap_err()
            .to_string();
        assert!(error.contains("\"leaf\" depends on"), "{error}");
        assert!(error.contains("vendored/crates/dreamvm"), "{error}");
        assert!(error.contains("dreamvm = \"=0.1.0-dev\""), "{error}");
    }

    #[test]
    fn shared_scratch_caches_preserve_stable_paths_across_temp_builds() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let archive = source_archive(&[
            ("dreamvm/Cargo.toml", b"[workspace]\n"),
            ("dreamvm/Cargo.lock", b"# lock\n"),
            ("erly/Cargo.toml", b"[workspace]\n"),
        ]);

        let (first_dir, first_hash) =
            materialize_cached_runtime_source(scratch.path(), &archive).unwrap();
        let (second_dir, second_hash) =
            materialize_cached_runtime_source(scratch.path(), &archive).unwrap();
        assert_eq!(first_dir, second_dir);
        assert_eq!(first_hash, second_hash);
        assert!(first_dir.join("dreamvm/Cargo.lock").is_file());

        let ws_a = resolve_crate_dir(None, Some(scratch.path())).unwrap();
        let ws_b = resolve_crate_dir(None, Some(scratch.path())).unwrap();
        assert_ne!(ws_a.path(), ws_b.path());
        assert_eq!(ws_a.scratch_root(), Some(scratch.path()));

        let archives = materialize_cached_runtime_archives_from(
            scratch.path(),
            ManifestRuntimeProfile::Elixir,
            Some(b"otp-bytes"),
            Some(b"elixir-bytes"),
        )
        .unwrap();
        let otp_sha = sha256_hex(b"otp-bytes");
        let elixir_sha = sha256_hex(b"elixir-bytes");
        for (var, prefix, sha) in [
            ("DREAMVM_EMBED_OTP_ARCHIVE", "otp", &otp_sha),
            ("DREAMVM_EMBED_ELIXIR_ARCHIVE", "elixir", &elixir_sha),
        ] {
            let path = scratch
                .path()
                .join("runtimes")
                .join(format!("{prefix}-{sha}.zip"));
            let expected = format!(
                "{var} = {{ value = {}, force = true }}",
                toml_string(&path.display().to_string())
            );
            assert!(
                archives.cargo_env.contains(&expected),
                "the generated Cargo [env] must point {var} at the shared \
                 content-addressed archive: {}\nexpected: {expected}",
                archives.cargo_env
            );
        }

        let manifest = BuildManifest::parse("[project]\nruntime = \"elixir\"\n").unwrap();
        let root = Path::new("../sources").join(&first_hash).join("dreamvm");
        let toml_a =
            generate_cargo_toml_with_source_root(&manifest, scratch.path(), ws_a.path(), &root);
        let toml_b =
            generate_cargo_toml_with_source_root(&manifest, scratch.path(), ws_b.path(), &root);
        assert_eq!(toml_a, toml_b);
        assert!(toml_a.contains(&format!(
            "path = \"../sources/{first_hash}/dreamvm/crates/dreamvm-runner\""
        )));
    }

    #[test]
    fn snapshot_manifest_and_runner_codegen_emits_boot_snapshot_module() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let generated = dir.path().join("generated");
        std::fs::create_dir_all(generated.join("src")).expect("create src");

        let manifest =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[build]\nsnapshot = true\n")
                .unwrap();
        assert!(manifest.runtime.snapshot);

        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "aa11",
            "bb22",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main.contains("mod boot_snapshot;"));
        assert!(
            main.contains(
                "dreamvm_runner::run_with_snapshot(bundle, &boot_snapshot::BOOT_SNAPSHOT)"
            )
        );

        materialize_for_test(&manifest, dir.path(), &generated).unwrap();
        let mut generation = GenerationBackup::new(&generated);
        snapshot::emit_boot_snapshot_module(&manifest, &generated, None, None, &mut generation)
            .unwrap();
        generation.commit();
        let boot_rs = std::fs::read_to_string(generated.join("src/boot_snapshot.rs")).unwrap();
        assert!(boot_rs.contains("#![forbid(unsafe_code)]"));
        assert!(boot_rs.contains("pub static BOOT_SNAPSHOT"));
        assert!(boot_rs.contains("use dreamvm_runner::__snapshot_rt::{"));

        snapshot::remove_stale_boot_snapshot_module(&generated).unwrap();
        assert!(!generated.join("src/boot_snapshot.rs").exists());
    }

    #[test]
    fn aot_codegen_and_thin_lto_emit_aot_modules_build_rs_and_safe_main() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let app_root = dir.path().join("mini_app");
        std::fs::create_dir_all(app_root.join("ebin")).expect("create ebin");
        std::fs::write(
            app_root.join("ebin/mini_app.app"),
            b"{application, mini_app, [{vsn, \"0.1.0\"}, {modules, [factorial, arith]}, {applications, []}, {mod, {factorial, []}}]}.",
        )
        .expect("write .app");
        std::fs::write(
            app_root.join("ebin/factorial.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
        )
        .expect("write factorial.beam");
        std::fs::write(
            app_root.join("ebin/arith.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("arith"),
        )
        .expect("write arith.beam");

        let generated = dir.path().join("generated");
        std::fs::create_dir_all(generated.join("src")).expect("create src");

        let raw_toml = format!(
            "[project]\nruntime = \"minimal\"\n\n\
             [[project.applications]]\nname = \"mini_app\"\nversion = \"0.1.0\"\npath = {:?}\n\n\
             [build]\ncodegen = \"aot-closed\"\nshake = \"deep\"\nsnapshot = true\n",
            app_root.display().to_string()
        );
        let manifest = BuildManifest::parse(&raw_toml).unwrap();
        let cargo_toml = generate_cargo_toml(&manifest, dir.path(), &generated);
        assert!(cargo_toml.contains("lto = \"thin\""), "{cargo_toml}");
        assert!(cargo_toml.contains("\"aot\""), "{cargo_toml}");

        let target = "x86_64-unknown-linux-gnu";
        let main_src = generate_main_rs(
            &manifest,
            target,
            "aa11",
            "bb22",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main_src.contains("#![deny(unsafe_code)]"));
        assert!(main_src.contains("mod aot_modules;"));
        assert!(main_src.contains(
            "dreamvm_runner::register_static_aot_modules(aot_modules::STATIC_AOT_SPECS);"
        ));
        syn::parse_file(&main_src).expect("generated AOT main.rs must be valid Rust");

        let mut app_bundle = materialize_for_test(&manifest, dir.path(), &generated).unwrap();
        let mut rt_arch = MaterializedRuntimeArchives::default();
        let mut generation = GenerationBackup::new(&generated);
        apply_tree_shaking(
            &manifest,
            &generated,
            &mut app_bundle,
            &mut rt_arch,
            &mut generation,
        )
        .unwrap();
        generation.commit();

        let mut generation = GenerationBackup::new(&generated);
        let frozen =
            snapshot::emit_boot_snapshot_module(&manifest, &generated, None, None, &mut generation)
                .unwrap()
                .expect("snapshot frozen atoms");
        let empty_excludes = std::collections::BTreeSet::new();
        let build_rs = aot::emit_aot_artifacts(
            aot::AotEmitInputs {
                manifest: &manifest,
                crate_dir: &generated,
                has_beam_std: true,
                rust_target: target,
                snapshot_frozen_atoms: Some(frozen),
                carried_frozen_seed: embedded_frozen_seed(),
                otp_archive_bytes: None,
                elixir_archive_bytes: None,
                extra_exclude_modules: &empty_excludes,
            },
            &mut generation,
        )
        .unwrap();
        let build_rs = build_rs.build_rs.expect("aot build.rs");
        assert!(build_rs.contains("cargo:rustc-link-arg="));
        assert!(build_rs.contains("factorial_"));
        assert!(
            !build_rs.contains("arith_"),
            "`shake = \"deep\"` must prune unreachable `arith.beam` before AOT `.o` emission: {build_rs}"
        );

        let aot_mod_rs = std::fs::read_to_string(generated.join("src/aot_modules.rs")).unwrap();
        assert!(aot_mod_rs.contains("#![allow(unsafe_code)]"));
        assert!(aot_mod_rs.contains("AOT_FROZEN_ATOMS_BYTES: Option<&'static [u8]> = None;"));
        syn::parse_file(&aot_mod_rs).expect("generated aot_modules.rs must be valid Rust");

        // Also verify `--no-snapshot` AOT emits `.dreamvm/aot/frozen_atoms.bin` and compiles `> 0` `.o` objects!
        let nosnap_toml = format!(
            "[project]\nruntime = \"minimal\"\n\n\
             [[project.applications]]\nname = \"mini_app\"\nversion = \"0.1.0\"\npath = {:?}\n\n\
             [build]\ncodegen = \"aot-only\"\nshake = \"deep\"\nsnapshot = false\n",
            app_root.display().to_string()
        );
        let nosnap_manifest = BuildManifest::parse(&nosnap_toml).unwrap();
        let nosnap_build_rs = aot::emit_aot_artifacts(
            aot::AotEmitInputs {
                manifest: &nosnap_manifest,
                crate_dir: &generated,
                has_beam_std: true,
                rust_target: target,
                snapshot_frozen_atoms: None,
                carried_frozen_seed: embedded_frozen_seed(),
                otp_archive_bytes: None,
                elixir_archive_bytes: None,
                extra_exclude_modules: &empty_excludes,
            },
            &mut generation,
        )
        .unwrap()
        .build_rs
        .expect("no-snapshot aot build.rs");
        assert!(nosnap_build_rs.contains("factorial_"));
        assert!(nosnap_build_rs.contains("frozen_atoms.bin"));
        assert!(generated.join(".dreamvm/aot/frozen_atoms.bin").is_file());
        let nosnap_aot_rs = std::fs::read_to_string(generated.join("src/aot_modules.rs")).unwrap();
        assert!(nosnap_aot_rs.contains("Some(include_bytes!("));
        syn::parse_file(&nosnap_aot_rs).expect("no-snapshot aot_modules.rs must be valid Rust");

        // A build that emits no AOT artifacts retires every one of them, but
        // only through the deferred removal.
        let jit =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[build]\ncodegen = \"jit\"\n")
                .unwrap();
        let retired = aot::emit_aot_artifacts(
            aot::AotEmitInputs {
                manifest: &jit,
                crate_dir: &generated,
                has_beam_std: true,
                rust_target: target,
                snapshot_frozen_atoms: None,
                carried_frozen_seed: None,
                otp_archive_bytes: None,
                elixir_archive_bytes: None,
                extra_exclude_modules: &empty_excludes,
            },
            &mut generation,
        )
        .unwrap();
        generation.commit();
        assert!(retired.build_rs.is_none());
        assert!(generated.join("src/aot_modules.rs").exists());
        retired.stale.remove().unwrap();
        assert!(!generated.join("src/aot_modules.rs").exists());
        assert!(!generated.join(".dreamvm/aot").exists());
    }

    /// An AOT application with the given `modules`, each from a committed fixture.
    fn aot_app(root: &Path, modules: &[&str]) -> PathBuf {
        let app_root = root.join(format!("mini_app_{}", modules.join("_")));
        std::fs::create_dir_all(app_root.join("ebin")).expect("create ebin");
        std::fs::write(
            app_root.join("ebin/mini_app.app"),
            format!(
                "{{application, mini_app, [{{vsn, \"0.1.0\"}}, {{modules, [{}]}}, {{applications, []}}, {{mod, {{factorial, []}}}}]}}.",
                modules.join(", ")
            ),
        )
        .expect("write .app");
        for module in modules {
            std::fs::write(
                app_root.join(format!("ebin/{module}.beam")),
                dreamvm_test_support::fixtures::fixture_bytes(module),
            )
            .expect("write beam");
        }
        app_root
    }

    fn aot_only_manifest(app_root: &Path, codegen: &str) -> BuildManifest {
        BuildManifest::parse(&format!(
            "[project]\nruntime = \"minimal\"\n\n\
             [[project.applications]]\nname = \"mini_app\"\nversion = \"0.1.0\"\npath = {:?}\n\n\
             [build]\ncodegen = \"{codegen}\"\nsnapshot = false\n",
            app_root.display().to_string()
        ))
        .unwrap()
    }

    /// The generated files an AOT build writes, as `(relative path, bytes)`.
    fn aot_outputs(generated: &Path) -> Vec<(String, Vec<u8>)> {
        let mut outputs = Vec::new();
        for relative in ["src/aot_modules.rs", "build.rs"] {
            if let Ok(bytes) = std::fs::read(generated.join(relative)) {
                outputs.push((relative.to_owned(), bytes));
            }
        }
        for entry in std::fs::read_dir(generated.join(".dreamvm/aot")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            outputs.push((format!(".dreamvm/aot/{name}"), std::fs::read(path).unwrap()));
        }
        outputs.sort();
        outputs
    }

    /// One AOT generation: emits it and writes its `build.rs` through `generation`, as the
    /// build does, and returns what the generation would retire.
    fn emit_aot_generation(
        manifest: &BuildManifest,
        generated: &Path,
        generation: &mut GenerationBackup,
    ) -> Result<aot::StaleAotArtifacts, u8> {
        let empty_excludes = std::collections::BTreeSet::new();
        let aot::AotArtifacts { build_rs, stale } = aot::emit_aot_artifacts(
            aot::AotEmitInputs {
                manifest,
                crate_dir: generated,
                has_beam_std: true,
                rust_target: "x86_64-unknown-linux-gnu",
                snapshot_frozen_atoms: None,
                carried_frozen_seed: embedded_frozen_seed(),
                otp_archive_bytes: None,
                elixir_archive_bytes: None,
                extra_exclude_modules: &empty_excludes,
            },
            generation,
        )
        .unwrap();
        write_generated_file(
            generation,
            &generated.join("build.rs"),
            build_rs
                .as_deref()
                .unwrap_or(generate_static_build_rs())
                .as_bytes(),
        )?;
        Ok(stale)
    }

    /// The previous `build.rs` names the previous objects, so a build that fails after emitting
    /// the new module and objects, but before the new `build.rs` is in place, must leave the
    /// whole previous generation: module, frozen atoms, objects and script.
    #[cfg(unix)]
    #[test]
    fn a_failed_build_script_write_restores_the_previous_aot_generation() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = cargo_test_tempdir().expect("tempdir");
        let generated = dir.path().join("generated");
        std::fs::create_dir_all(generated.join("src")).expect("create src");
        let first_app = aot_app(dir.path(), &["factorial"]);
        let first = aot_only_manifest(&first_app, "aot-only");
        materialize_for_test(&first, dir.path(), &generated).unwrap();
        let mut generation = GenerationBackup::new(&generated);
        let stale = emit_aot_generation(&first, &generated, &mut generation).expect("first");
        generation.commit();
        stale.remove().unwrap();
        let before = aot_outputs(&generated);
        assert!(
            before
                .iter()
                .any(|(name, _)| name == ".dreamvm/aot/frozen_atoms.bin")
        );
        assert!(before.iter().any(|(name, _)| name.ends_with(".o")));

        // A second module changes the generated module, the frozen atoms and the object set.
        let second_app = aot_app(dir.path(), &["factorial", "arith"]);
        let second = aot_only_manifest(&second_app, "aot-only");
        let mut generation = GenerationBackup::new(&generated);
        let companions = resolve_companion_modules_for_manifest(&second, dir.path()).unwrap();
        materialize_application_bundle(
            &second,
            dir.path(),
            &generated,
            &companions,
            &Default::default(),
            &mut generation,
        )
        .unwrap();
        // A read-only crate directory refuses the new build.rs, after the module and objects.
        let empty_excludes = std::collections::BTreeSet::new();
        let emitted = aot::emit_aot_artifacts(
            aot::AotEmitInputs {
                manifest: &second,
                crate_dir: &generated,
                has_beam_std: true,
                rust_target: "x86_64-unknown-linux-gnu",
                snapshot_frozen_atoms: None,
                carried_frozen_seed: embedded_frozen_seed(),
                otp_archive_bytes: None,
                elixir_archive_bytes: None,
                extra_exclude_modules: &empty_excludes,
            },
            &mut generation,
        )
        .unwrap();
        assert_ne!(
            aot_outputs(&generated),
            before,
            "the new module is in place"
        );
        std::fs::set_permissions(&generated, std::fs::Permissions::from_mode(0o500)).unwrap();
        let writable = std::fs::File::create(generated.join("probe")).is_ok();
        let outcome = if writable {
            None
        } else {
            Some(write_generated_file(
                &mut generation,
                &generated.join("build.rs"),
                emitted.build_rs.as_deref().unwrap().as_bytes(),
            ))
        };
        std::fs::set_permissions(&generated, std::fs::Permissions::from_mode(0o700)).unwrap();
        let Some(outcome) = outcome else {
            std::fs::remove_file(generated.join("probe")).unwrap();
            eprintln!("skipping: permission bits do not restrict this user");
            return;
        };
        assert_eq!(outcome, Err(EXIT_BUILD_FAILED));
        drop(generation);

        assert_eq!(aot_outputs(&generated), before);
    }

    /// Objects and the module a generation no longer names go only after it commits.
    #[test]
    fn retired_aot_outputs_are_deleted_after_the_generation_commits() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let generated = dir.path().join("generated");
        std::fs::create_dir_all(generated.join("src")).expect("create src");
        let aot_app = aot_app(dir.path(), &["factorial"]);
        let aot_manifest = aot_only_manifest(&aot_app, "aot-only");
        materialize_for_test(&aot_manifest, dir.path(), &generated).unwrap();
        let mut generation = GenerationBackup::new(&generated);
        let stale = emit_aot_generation(&aot_manifest, &generated, &mut generation).unwrap();
        generation.commit();
        stale.remove().unwrap();
        let objects = generated.join(".dreamvm/aot");
        assert!(objects.join("frozen_atoms.bin").is_file());

        // Switching to JIT retires every object, but only once the generation commits.
        let jit = aot_only_manifest(&aot_app, "jit");
        let mut generation = GenerationBackup::new(&generated);
        let stale = emit_aot_generation(&jit, &generated, &mut generation).unwrap();
        assert!(objects.join("frozen_atoms.bin").is_file());
        assert!(generated.join("src/aot_modules.rs").is_file());
        generation.commit();
        assert!(
            objects.join("frozen_atoms.bin").is_file(),
            "commit retires nothing"
        );
        stale.remove().unwrap();
        assert!(!objects.exists());
        assert!(!generated.join("src/aot_modules.rs").exists());
        assert_eq!(
            std::fs::read_to_string(generated.join("build.rs")).unwrap(),
            generate_static_build_rs()
        );
    }

    #[test]
    #[cfg(feature = "embedded-otp")]
    fn standalone_aot_emitter_rejects_a_malformed_carried_frozen_seed() {
        // The rejection lives at the emitter: a carried seed that does not
        // decode must fail AOT emission rather than silently rebuilding the
        // table from the runtime bundle (the base behavior).
        let dir = cargo_test_tempdir().expect("tempdir");
        let app_root = dir.path().join("mini_app");
        std::fs::create_dir_all(app_root.join("ebin")).expect("create ebin");
        std::fs::write(
            app_root.join("ebin/mini_app.app"),
            b"{application, mini_app, [{vsn, \"0.1.0\"}, {modules, [factorial]}, {applications, []}, {mod, {factorial, []}}]}.",
        )
        .expect("write .app");
        std::fs::write(
            app_root.join("ebin/factorial.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
        )
        .expect("write factorial.beam");
        let raw_toml = format!(
            "[project]\nruntime = \"otp\"\n\n\
             [[project.applications]]\nname = \"mini_app\"\nversion = \"0.1.0\"\npath = {:?}\n\n\
             [build]\ncodegen = \"aot-only\"\nsnapshot = false\n",
            app_root.display().to_string()
        );
        let manifest = BuildManifest::parse(&raw_toml).unwrap();
        let generated = dir.path().join("generated");
        std::fs::create_dir_all(generated.join("src")).expect("create src");
        materialize_for_test(&manifest, dir.path(), &generated).unwrap();

        let malformed: &'static [u8] =
            Box::leak(vec![0xd4, 0x21, 0x07, 0xff, 0x00].into_boxed_slice());
        let empty_excludes = std::collections::BTreeSet::new();
        let error = aot::emit_aot_artifacts(
            aot::AotEmitInputs {
                manifest: &manifest,
                crate_dir: &generated,
                has_beam_std: true,
                rust_target: "x86_64-unknown-linux-gnu",
                snapshot_frozen_atoms: None,
                carried_frozen_seed: Some(malformed),
                otp_archive_bytes: dreamvm_runner::embedded_otp_zip(),
                elixir_archive_bytes: None,
                extra_exclude_modules: &empty_excludes,
            },
            &mut GenerationBackup::new(&generated),
        )
        .expect_err("a malformed carried frozen seed must fail AOT emission");
        assert!(error.contains("frozen atom table"), "{error}");
        assert!(error.contains("does not decode"), "{error}");
    }

    #[test]
    #[cfg(feature = "embedded-otp")]
    fn carried_frozen_seed_decodes_for_seedless_profiles_and_names_the_fault() {
        // The decoder itself: a malformed table names the fault, the real
        // embedded table decodes, and profiles that carry no seed ignore the
        // carried bytes.
        let malformed: &'static [u8] =
            Box::leak(vec![0xd4, 0x21, 0x07, 0xff, 0x00].into_boxed_slice());
        let error = aot::decode_carried_frozen_seed(ManifestRuntimeProfile::Otp, Some(malformed))
            .expect_err("a malformed carried frozen seed must be rejected");
        assert!(error.contains("does not decode"), "{error}");
        assert!(error.contains("frozen atom table"), "{error}");

        assert!(
            aot::decode_carried_frozen_seed(ManifestRuntimeProfile::Otp, embedded_frozen_seed(),)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            aot::decode_carried_frozen_seed(ManifestRuntimeProfile::Minimal, Some(malformed)),
            Ok(None),
            "a profile that carries no seed must ignore the carried bytes"
        );
    }

    #[test]
    fn standalone_aot_bundle_errors_name_the_selected_codegen_mode() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let app_root = dir.path().join("mini_app");
        std::fs::create_dir_all(app_root.join("ebin")).expect("create ebin");
        std::fs::write(
            app_root.join("ebin/mini_app.app"),
            b"{application, mini_app, [{vsn, \"0.1.0\"}, {modules, [factorial]}, {applications, []}, {mod, {factorial, []}}]}.",
        )
        .expect("write .app");
        std::fs::write(
            app_root.join("ebin/factorial.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
        )
        .expect("write factorial.beam");

        // No materialization step runs, so the application archive is missing
        // and bundle preparation must fail naming the selected AOT mode.
        let generated = dir.path().join("generated");
        std::fs::create_dir_all(generated.join("src")).expect("create src");
        let empty_excludes = std::collections::BTreeSet::new();
        for mode in ["aot-only", "aot-closed"] {
            let raw_toml = format!(
                "[project]\nruntime = \"otp\"\n\n\
                 [[project.applications]]\nname = \"mini_app\"\nversion = \"0.1.0\"\npath = {:?}\n\n\
                 [build]\ncodegen = \"{mode}\"\nsnapshot = false\n",
                app_root.display().to_string()
            );
            let manifest = BuildManifest::parse(&raw_toml).unwrap();
            let error = aot::emit_aot_artifacts(
                aot::AotEmitInputs {
                    manifest: &manifest,
                    crate_dir: &generated,
                    has_beam_std: true,
                    rust_target: "x86_64-unknown-linux-gnu",
                    snapshot_frozen_atoms: None,
                    carried_frozen_seed: None,
                    otp_archive_bytes: Some(&[]),
                    elixir_archive_bytes: None,
                    extra_exclude_modules: &empty_excludes,
                },
                &mut GenerationBackup::new(&generated),
            )
            .expect_err("a missing application archive must fail AOT emission");
            assert!(
                error.contains("cannot read materialized application archive"),
                "the failure must be the archive read: {error}"
            );
            assert!(
                error.contains(&format!("--codegen {mode}")),
                "mode {mode} must appear in the bundle error: {error}"
            );
        }
    }

    #[test]
    fn runtime_none_and_non_beam_std_features_emit_run_assembled_and_reject_beam_payloads() {
        let manifest = BuildManifest::parse("[project]\nruntime = \"none\"\n").unwrap();
        assert!(!manifest.runtime.snapshot);
        let feats = generated_runner_features(&manifest);
        assert!(feats.iter().any(|f| f == "actors"));
        assert!(feats.iter().any(|f| f == "fiber"));
        assert!(!runner_includes_beam_std(&feats));

        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "aa11",
            "bb22",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main.contains("dreamvm_runner::run_assembled()"));
        assert!(!main.contains("ApplicationBundle"));
        assert!(!main.contains("compiled_runtime_bundle"));
        assert!(!main.contains("run_with_bundle"));

        // Each refusal names the table that owns the conflict, without the
        // old blanket `[rust]:` prefix.
        let none_apps = BuildManifest::parse(
            "[project]\nruntime = \"none\"\n[[project.applications]]\nname = \"app\"\npath = \"ebin\"\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            none_apps.contains("project.runtime = \"none\"") && !none_apps.contains("[rust]"),
            "the project.runtime refusal must name its owning table: {none_apps}"
        );
        let minimal_actors = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[build]\nruntime_features = [\"actors\"]\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            minimal_actors.contains("build.runtime_features") && !minimal_actors.contains("[rust]"),
            "the runtime_features refusal must name its owning table: {minimal_actors}"
        );
    }

    #[test]
    fn build_discovers_sibling_native_and_crates_libraries_and_their_companions() {
        let scratch = cargo_test_tempdir().unwrap();
        let root = scratch.path();
        for (path, name, module) in [
            ("native/fast-price", "fast-price", "fast_price"),
            ("native/tax", "tax", "tax"),
            ("crates/currency", "currency", "currency"),
        ] {
            let dir = root.join(path);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(
                dir.join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\
                     [dependencies]\ndreamvm = \"=0.1.0-dev\"\n"
                ),
            )
            .unwrap();
            std::fs::write(
                dir.join("src/lib.rs"),
                format!("#[bif(module = \"{module}\", arity = 0)]\nfn probe() {{}}\n"),
            )
            .unwrap();
        }

        let mut manifest = BuildManifest::parse("[project]\nruntime = \"minimal\"\n").unwrap();
        discover_rust_crates(&mut manifest, root).unwrap();
        let linked: Vec<_> = manifest
            .native
            .crates
            .iter()
            .map(|entry| entry.source_label())
            .collect();
        assert_eq!(
            linked,
            [
                "path:native/fast-price",
                "path:native/tax",
                "path:crates/currency"
            ]
        );
        let companions = resolve_companion_modules_for_manifest(&manifest, root).unwrap();
        let ebin = stage_companion_ebin(&companions, &Default::default(), root)
            .unwrap()
            .unwrap();
        for module in ["fast_price", "tax", "currency"] {
            assert!(ebin.join(format!("{module}.beam")).is_file());
        }

        manifest.rust.companion_modules = Some(Vec::new());
        let companions = resolve_companion_modules_for_manifest(&manifest, root).unwrap();
        assert!(companions.is_empty());
        assert!(
            stage_companion_ebin(&companions, &Default::default(), root)
                .unwrap()
                .is_none()
        );
        assert!(!ebin.exists());
    }

    #[test]
    fn companion_modules_discovers_bifs_from_explicit_rust_manifest() {
        let scratch = cargo_test_tempdir().expect("tempdir");
        let root = scratch.path();
        std::fs::create_dir_all(root.join("rust_bifs/src")).unwrap();
        std::fs::write(
            root.join("rust_bifs/Cargo.toml"),
            "[package]\nname = \"rust_bifs\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("rust_bifs/src/lib.rs"),
            "#[bif(module = \"explicit_mod\", arity = 2)]\nfn calc(_ctx: u8, _args: u8) {}\n",
        )
        .unwrap();

        let manifest = BuildManifest::parse(
            "[project]\nruntime = \"minimal\"\n[rust]\nmanifest = \"rust_bifs/Cargo.toml\"\ncompanion_modules = [\"explicit_mod\"]\n",
        )
        .unwrap();
        let companions = resolve_companion_modules_for_manifest(&manifest, root).unwrap();
        assert_eq!(companions.len(), 1);
        assert_eq!(companions[0].module, "explicit_mod");
        assert_eq!(companions[0].exports.len(), 1);
        assert_eq!(companions[0].exports[0].name, "calc");
        assert_eq!(companions[0].exports[0].arity, 2);
    }

    #[test]
    fn locked_assembled_resolution_accepts_pinned_nif_and_rejects_stale_user_lock() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let bundled_lock = br#"version = 4

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "serde_json"
version = "1.0.140"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
        let user_lock = br#"version = 4

[[package]]
name = "ported-nif-rustler"
version = "0.1.0"
dependencies = [
 "rustler",
 "rustler_logger",
 "serde",
]

[[package]]
name = "rustler"
version = "0.37.4"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "rustler_logger"
version = "0.4.3"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
        let user_lock_path = dir.path().join("Cargo.lock");
        std::fs::write(&user_lock_path, user_lock).unwrap();
        let (seed, allowed) =
            seed_assembled_cargo_lock(bundled_lock, Some(user_lock.as_slice())).unwrap();
        let seeded_path = dir.path().join("seeded.lock");
        std::fs::write(&seeded_path, &seed).unwrap();
        assert!(
            !lockfile_has_assembled_root(&seeded_path),
            "unfetched seed lockfile must not masquerade as a completed --eject lock"
        );

        let clean_resolved = br#"version = 4

[[package]]
name = "dreamvm-assembled"
version = "0.0.0"
dependencies = [
 "dreamvm-runner",
 "ported-nif-rustler",
]

[[package]]
name = "dreamvm-runner"
version = "0.1.0-dev"

[[package]]
name = "ported-nif-rustler"
version = "0.1.0"
dependencies = [
 "rustler",
 "rustler_logger",
 "serde",
]

[[package]]
name = "rustler"
version = "0.37.4"

[[package]]
name = "rustler_logger"
version = "0.4.3"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
        let resolved_path = dir.path().join("resolved.lock");
        std::fs::write(&resolved_path, clean_resolved).unwrap();
        assert!(lockfile_has_assembled_root(&resolved_path));
        let orig = (user_lock_path, user_lock.to_vec());
        verify_locked_resolution(clean_resolved, &allowed, b"version = 4\n", Some(&orig))
            .expect("pinned user + bundled resolution must pass --locked verification");

        let stale_user_dep_resolved = br#"version = 4

[[package]]
name = "dreamvm-assembled"
version = "0.0.0"

[[package]]
name = "ported-nif-rustler"
version = "0.1.0"
dependencies = [
 "rustler",
 "rustler_logger",
 "serde",
 "serde_json",
]

[[package]]
name = "serde_json"
version = "1.0.140"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
        let err = verify_locked_resolution(
            stale_user_dep_resolved,
            &allowed,
            b"version = 4\n",
            Some(&orig),
        )
        .expect_err("unlocked dependency added to user Cargo.toml must fail --locked");
        assert!(err.contains("serde_json"), "{err}");
    }

    #[test]
    fn locked_resolution_rejects_a_drifted_package_checksum() {
        let dir = cargo_test_tempdir().unwrap();
        let user_lock = |checksum: &str| {
            format!(
                "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.228\"\n\
                 source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
                 checksum = \"{checksum}\"\n"
            )
        };
        let pinned = user_lock(&"a".repeat(64));
        let path = dir.path().join("Cargo.lock");
        std::fs::write(&path, &pinned).unwrap();
        let mut allowed = BTreeSet::new();
        collect_external_packages_from_lock(&toml::from_str(&pinned).unwrap(), &mut allowed);
        let orig = (path, pinned.clone().into_bytes());

        let sdk_lock = "version = 4\n";
        verify_locked_resolution(
            pinned.as_bytes(),
            &allowed,
            sdk_lock.as_bytes(),
            Some(&orig),
        )
        .expect("an unchanged checksum passes");
        let error = verify_locked_resolution(
            user_lock(&"b".repeat(64)).as_bytes(),
            &allowed,
            sdk_lock.as_bytes(),
            Some(&orig),
        )
        .expect_err("a different checksum for a pinned package is drift");
        assert!(error.contains("serde 1.0.228"), "{error}");
        let unverified = pinned.replace(&format!("checksum = \"{}\"\n", "a".repeat(64)), "");
        verify_locked_resolution(
            unverified.as_bytes(),
            &allowed,
            sdk_lock.as_bytes(),
            Some(&orig),
        )
        .expect_err("a dropped checksum is drift");
    }

    /// A package only the SDK's own lock pins is held to its checksum too, with or without a
    /// project lock.
    #[test]
    fn locked_resolution_rejects_a_drifted_sdk_package_checksum() {
        let lock = |checksum: Option<&str>| {
            let checksum =
                checksum.map_or_else(String::new, |sum| format!("checksum = \"{sum}\"\n"));
            format!(
                "version = 4\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.15\"\n\
                 source = \"registry+https://github.com/rust-lang/crates.io-index\"\n{checksum}"
            )
        };
        let sdk_lock = lock(Some(&"a".repeat(64)));
        let mut allowed = BTreeSet::new();
        collect_external_packages_from_lock(&toml::from_str(&sdk_lock).unwrap(), &mut allowed);

        verify_locked_resolution(sdk_lock.as_bytes(), &allowed, sdk_lock.as_bytes(), None)
            .expect("an unchanged checksum passes");
        let changed = lock(Some(&"b".repeat(64)));
        let error =
            verify_locked_resolution(changed.as_bytes(), &allowed, sdk_lock.as_bytes(), None)
                .expect_err("a changed checksum on an SDK-only package is drift");
        assert!(error.contains("itoa 1.0.15"), "{error}");
        assert!(error.contains("bundled runtime"), "{error}");
        let dropped = lock(None);
        verify_locked_resolution(dropped.as_bytes(), &allowed, sdk_lock.as_bytes(), None)
            .expect_err("a dropped checksum on an SDK-only package is drift");
    }

    /// Two locks pinning the same package with different checksums cannot both match the
    /// resolution, whichever one it carries.
    #[test]
    fn locked_resolution_rejects_conflicting_lock_checksums() {
        let dir = cargo_test_tempdir().unwrap();
        let lock = |checksum: &str| {
            format!(
                "version = 4\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.15\"\n\
                 source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
                 checksum = \"{checksum}\"\n"
            )
        };
        let bundled = lock(&"a".repeat(64));
        let user = lock(&"b".repeat(64));
        let path = dir.path().join("Cargo.lock");
        std::fs::write(&path, &user).unwrap();
        let mut allowed = BTreeSet::new();
        collect_external_packages_from_lock(&toml::from_str(&bundled).unwrap(), &mut allowed);
        let orig = (path.clone(), user.clone().into_bytes());

        let error = verify_locked_resolution(
            bundled.as_bytes(),
            &allowed,
            bundled.as_bytes(),
            Some(&orig),
        )
        .expect_err("the user lock disagrees with the resolution");
        assert!(error.contains(&path.display().to_string()), "{error}");
        let error =
            verify_locked_resolution(user.as_bytes(), &allowed, bundled.as_bytes(), Some(&orig))
                .expect_err("the bundled lock disagrees with the resolution");
        assert!(error.contains("bundled runtime"), "{error}");
    }
}
