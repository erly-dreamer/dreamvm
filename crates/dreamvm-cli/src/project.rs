//! Project discovery and preparation shared by `run`, `dev`, `test`, `check`,
//! and `build`.
//!
//! A directory containing `dreamvm.toml` (found by walking upward from the
//! current directory to the repository root) is a DREAM project. This module
//! resolves its configuration once and owns the steps every workstation
//! command repeats: classifying the project shape, compiling its BEAM
//! subprojects, building `[rust]` leaf crates for in-process loading, writing
//! companion `.beam` stubs, and exporting the resolved context to child
//! processes.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use dreamvm_build::companion_stubs::CompanionModuleInput;
use dreamvm_host_runtime::config::unified::{
    BeamProjectKind, EffectiveDreamConfig, ManifestSearch, MixBuild, ProjectRuntime,
    ResolvedDreamConfig, SubcommandKind, UnifiedCliOverrides, UnifiedEnvOverrides,
    load_and_resolve_unified, rebar3_profile,
};
use dreamvm_host_runtime::dev_reload::builder::{build_dev_leaf_cdylib_with, manifest_inside};
use dreamvm_host_runtime::dev_reload::{
    DevReloadRegistry, DiscoveredLeafCrate, discover_leaf_rust_crates, parse_leaf_manifest,
};
use dreamvm_runner::toolchain::{self, MixOutput};

use crate::beam_fixtures::{self, BeamFixtures};
use crate::companions::{self, Generation, LeafExports, StagedGeneration};
use crate::mix_graph::{GraphLeaf, MixGraph, MixGraphId, canonical};

/// Process-list variable naming leaf `cdylib`s a child `dreamvm` loads at startup.
pub(crate) const PRELOAD_CDYLIBS_ENV: &str = "DREAMVM_PRELOAD_CDYLIBS";

/// A loaded `dreamvm.toml` project.
pub(crate) struct Project {
    /// Absolute path of the `dreamvm.toml` (or standalone runtime config) file.
    pub manifest_path: PathBuf,
    /// Absolute path of the explicit Rung 3 runtime configuration overlay
    /// (`--config` / `DREAMVM_CONFIG`), when one was applied.
    pub runtime_config_path: Option<PathBuf>,
    /// Absolute directory that relative manifest paths resolve against.
    pub dir: PathBuf,
    /// Resolved configuration for the selected subcommand and profile.
    pub resolved: ResolvedDreamConfig,
    /// Whether `dreamvm.local.toml` was ignored.
    pub locked: bool,
}

/// One BEAM subproject (`[project] beam` or `[[project.beam_projects]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BeamProject {
    pub kind: BeamProjectKind,
    /// Producer directory (contains `mix.exs`, `rebar.config`, or `gleam.toml`).
    pub dir: PathBuf,
    /// Explicit build tool executable.
    pub tool: Option<PathBuf>,
}

/// A Cargo binary target the project runs as its outer program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CargoBinary {
    pub manifest: PathBuf,
    pub package: Option<String>,
    pub bin: String,
}

/// How a project starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectShape {
    /// A Cargo binary owns `main` (optionally with managed BEAM subprojects).
    RustBinary(CargoBinary),
    /// A BEAM runtime owns the entry point (Mix, rebar3, Gleam, prebuilt
    /// applications, or `[rust]` leaf crates under a BEAM runtime).
    Beam,
    /// A Rust library with no binary target under `runtime = "none"`.
    RustLibrary(PathBuf),
    /// Neither Rust nor BEAM sources are configured.
    Empty,
}

/// Rust leaf crates prepared for loading into a BEAM-outer VM.
#[derive(Debug, Default)]
pub(crate) struct NativePrep {
    /// Built leaf `cdylib`s, in discovery order.
    pub cdylibs: Vec<PathBuf>,
    /// Directory of companion stubs and ecosystem fixtures, when there are any.
    pub companion_ebin: Option<PathBuf>,
    /// The stubs in `companion_ebin`.
    pub companions: Vec<CompanionModuleInput>,
    /// The Mix projects the crates were found in.
    pub graphs: Vec<MixGraphId>,
    /// Keeps the files of the generation from being removed.
    pub in_use: Option<std::fs::File>,
}

/// What [`NativePrep`] is made from.
pub(crate) struct NativeInputs {
    /// The directory whose `.dreamvm/companions` holds the result.
    pub dir: PathBuf,
    /// The directory whose Cargo configuration selects the target directory.
    pub cargo_dir: PathBuf,
    pub leaves: Vec<GraphLeaf>,
    /// `[rust] companion_modules`.
    pub companion_modules: Option<Vec<String>>,
    /// The directory of `[rust] manifest`, scanned for listed companion
    /// modules that no compiled crate can describe.
    pub rust_dir: Option<PathBuf>,
    /// Compiled BEAM directories a companion stub must not shadow.
    pub ebins: Vec<PathBuf>,
    /// The Mix projects among the inputs, whose compiled modules and source
    /// files a stub must not shadow either.
    pub graphs: Vec<MixGraph>,
}

impl Project {
    /// Find and resolve the project: an explicit manifest, then
    /// `DREAMVM_CONFIG`, then `dreamvm.toml` upward from the current directory.
    ///
    /// Returns `Ok(None)` when no manifest is named and none is found.
    ///
    /// # Errors
    ///
    /// Returns a message when a named manifest is missing or any configuration
    /// layer fails to parse or validate.
    pub(crate) fn discover(
        manifest: Option<&Path>,
        config: Option<&Path>,
        profile: Option<&str>,
        locked: bool,
        subcommand: SubcommandKind,
    ) -> Result<Option<Self>, String> {
        let cwd = std::env::current_dir()
            .map_err(|error| format!("cannot read the current directory: {error}"))?;
        Self::discover_in(&cwd, manifest, config, profile, locked, subcommand)
    }

    /// [`Project::discover`] walking upward from `start_dir` instead of the
    /// current directory.
    ///
    /// # Errors
    ///
    /// As [`Project::discover`].
    pub(crate) fn discover_in(
        start_dir: &Path,
        manifest: Option<&Path>,
        config: Option<&Path>,
        profile: Option<&str>,
        locked: bool,
        subcommand: SubcommandKind,
    ) -> Result<Option<Self>, String> {
        let env = UnifiedEnvOverrides::from_process_env().map_err(|error| error.to_string())?;
        let cli = UnifiedCliOverrides {
            profile: profile.map(str::to_owned),
            manifest_path: manifest.map(Path::to_path_buf),
            config_path: config.map(Path::to_path_buf),
            locked,
            ..UnifiedCliOverrides::default()
        };
        Self::resolve(start_dir, subcommand, &cli, &env)
    }

    /// [`Project::discover_in`] with the environment `lookup` reads, or from
    /// the files around `start_dir` alone when `ambient` is false, ignoring
    /// what an enclosing `dreamvm` exported for another project.
    ///
    /// # Errors
    ///
    /// As [`Project::discover`].
    pub(crate) fn discover_with(
        start_dir: &Path,
        subcommand: SubcommandKind,
        ambient: bool,
        lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Option<Self>, String> {
        let exported = [
            "DREAMVM_MANIFEST",
            "DREAMVM_CONFIG",
            "DREAMVM_PROFILE",
            "DREAMVM_PROJECT_LOCKED",
        ];
        let lookup = |name: &str| lookup(name).filter(|_| ambient || !exported.contains(&name));
        let env = UnifiedEnvOverrides::from_lookup(lookup).map_err(|error| error.to_string())?;
        let cli = UnifiedCliOverrides {
            locked: lookup("DREAMVM_PROJECT_LOCKED").is_some_and(|value| value == "1"),
            ..UnifiedCliOverrides::default()
        };
        Self::resolve(start_dir, subcommand, &cli, &env)
    }

    fn resolve(
        start_dir: &Path,
        subcommand: SubcommandKind,
        cli: &UnifiedCliOverrides,
        env: &UnifiedEnvOverrides,
    ) -> Result<Option<Self>, String> {
        let loaded =
            load_and_resolve_unified(start_dir, ManifestSearch::Upward, subcommand, cli, env)
                .map_err(|error| error.to_string())?;
        let Some(manifest_path) = loaded.file else {
            return Ok(None);
        };
        let (dir, resolved) = (loaded.dir, loaded.resolved);
        let runtime_config_path = resolved.runtime_config_path.clone();
        let project = Self {
            manifest_path,
            runtime_config_path,
            dir,
            resolved,
            locked: cli.locked,
        };
        if let Some(manifest) = &project.config().rust_manifest {
            let path = project.path(manifest);
            if !path.is_file() {
                return Err(format!(
                    "configured [rust] manifest {} is missing or is not a file",
                    path.display()
                ));
            }
        }
        Ok(Some(project))
    }

    pub(crate) fn config(&self) -> &EffectiveDreamConfig {
        &self.resolved.effective
    }

    pub(crate) fn profile(&self) -> &str {
        &self.resolved.active_profile
    }

    /// `[toolchain] otp_root` and `elixir_root`, resolved against the file
    /// that set them.
    pub(crate) fn toolchain_roots(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let eff = self.config();
        let anchor = |key, root: &Option<PathBuf>| {
            root.as_deref()
                .map(|root| self.resolved.anchor_path(key, root, &self.dir))
        };
        (
            anchor("toolchain.otp_root", &eff.toolchain_otp_root),
            anchor("toolchain.elixir_root", &eff.toolchain_elixir_root),
        )
    }

    /// `path` resolved against the project directory.
    pub(crate) fn path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.dir.join(path)
        }
    }

    /// Every configured BEAM subproject (`[project] beam` or `[[project.beam_projects]]`).
    pub(crate) fn beam_projects(&self) -> Vec<BeamProject> {
        self.config()
            .beam_projects
            .iter()
            .map(|spec| BeamProject {
                kind: spec.kind,
                dir: spec.project_dir(&self.dir),
                tool: spec.tool.as_deref().map(|tool| self.path(tool)),
            })
            .collect()
    }

    /// The directory whose Cargo configuration Rust builds use: that of
    /// `[rust] manifest`, else the project directory.
    pub(crate) fn cargo_dir(&self) -> PathBuf {
        self.rust_manifest()
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(|| self.dir.clone(), Path::to_path_buf)
    }

    /// `[rust] manifest`, or `Cargo.toml` beside `dreamvm.toml`.
    pub(crate) fn rust_manifest(&self) -> Option<PathBuf> {
        match &self.config().rust_manifest {
            Some(manifest) => Some(self.path(manifest)).filter(|path| path.is_file()),
            None => Some(self.dir.join("Cargo.toml")).filter(|path| path.is_file()),
        }
    }

    /// The Cargo binary target: `[rust] bin`, else the manifest's first
    /// `[[bin]]` or its `src/main.rs`.
    pub(crate) fn cargo_binary(&self) -> Option<CargoBinary> {
        cargo_binary_in(&self.rust_manifest()?, self.config().rust_bin.as_deref())
    }

    /// Whether BEAM code (a subproject, prebuilt applications, or code paths) is configured.
    pub(crate) fn has_beam_code(&self) -> bool {
        let eff = self.config();
        !self.beam_projects().is_empty()
            || !eff.applications.is_empty()
            || !eff.code_paths.is_empty()
            || !eff.start_apps.is_empty()
            || eff.project_entry.is_some()
    }

    pub(crate) fn shape(&self) -> ProjectShape {
        if let Some(binary) = self.cargo_binary() {
            ProjectShape::RustBinary(binary)
        } else if self.has_beam_code() || self.config().runtime != ProjectRuntime::None {
            ProjectShape::Beam
        } else if let Some(manifest) = self.rust_manifest() {
            ProjectShape::RustLibrary(manifest)
        } else {
            ProjectShape::Empty
        }
    }

    /// Library directories (each holding `<app>/ebin`) the BEAM subprojects
    /// compile into under `mix_env` (`dev`, `test`, or `prod`).
    pub(crate) fn beam_lib_dirs(&self, mix_env: &str) -> Vec<PathBuf> {
        self.config()
            .beam_lib_dirs(&self.dir, &MixBuild::new(mix_env).with_process_build_path())
    }

    /// Every `ebin` directory below the compiled library directories and code paths.
    pub(crate) fn ebin_dirs(&self, mix_env: &str) -> Vec<PathBuf> {
        let mut ebins = Vec::new();
        for lib in self.beam_lib_dirs(mix_env) {
            let Ok(entries) = std::fs::read_dir(&lib) else {
                continue;
            };
            let mut apps: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path().join("ebin"))
                .filter(|ebin| ebin.is_dir())
                .collect();
            apps.sort();
            ebins.extend(apps);
        }
        for path in &self.config().code_paths {
            let path = self
                .resolved
                .anchor_path("project.code_paths", path, &self.dir);
            if path.is_dir() {
                ebins.push(path);
            }
        }
        ebins
    }

    /// Configured `[project].code_paths` entries that are not directories.
    pub(crate) fn missing_code_paths(&self) -> Vec<PathBuf> {
        self.config()
            .code_paths
            .iter()
            .map(|path| {
                self.resolved
                    .anchor_path("project.code_paths", path, &self.dir)
            })
            .filter(|path| !path.is_dir())
            .collect()
    }

    /// Declared `[[project.applications]]` entries as `(application name, ebin)`.
    pub(crate) fn application_ebins(&self) -> Vec<(String, PathBuf)> {
        self.config()
            .applications
            .iter()
            .map(|app| (app.name.clone(), self.dir.join(&app.path).join("ebin")))
            .collect()
    }

    /// Declared `[[project.applications]]` entries whose `ebin` directory is absent, as
    /// `(application name, expected ebin)`.
    pub(crate) fn missing_application_ebins(&self) -> Vec<(String, PathBuf)> {
        let mut ebins = self.application_ebins();
        ebins.retain(|(_, ebin)| !ebin.is_dir());
        ebins
    }

    /// Fetch dependencies when needed and compile every BEAM subproject.
    ///
    /// # Errors
    ///
    /// As [`compile_beam_projects`].
    pub(crate) fn compile_beam(
        &self,
        mix_env: &str,
        envs: &[(String, OsString)],
        native: Option<&NativePrep>,
    ) -> Result<(), String> {
        compile_beam_projects(&self.beam_projects(), mix_env, envs, native)?;
        // A first build compiles modules that were not there to check before.
        match native {
            Some(native) => {
                companions::check_collisions(&native.companions, &self.ebin_dirs(mix_env))
            }
            None => Ok(()),
        }
    }

    /// The `[rust]` leaf library crates a BEAM-outer project loads into its VM:
    /// `native/*` and `crates/*`, plus `[rust] manifest` when it is a library.
    ///
    /// # Errors
    ///
    /// Returns why a leaf manifest could not be read, parsed or placed in a
    /// Cargo workspace.
    pub(crate) fn leaf_crates(&self) -> Result<Vec<DiscoveredLeafCrate>, String> {
        let mut leaves = discover_leaf_rust_crates(&self.dir)?;
        for project in self.beam_projects() {
            if project.dir != self.dir {
                leaves.extend(discover_leaf_rust_crates(&project.dir)?);
            }
        }
        // Only `[rust] manifest` may lead out of the project through a link.
        let explicit_manifest = self.config().rust_manifest.is_some();
        let manifest = match self.config().rust_manifest {
            Some(ref manifest) => Some(self.path(manifest)),
            None => manifest_inside(&self.dir, &self.dir),
        };
        if let Some(manifest) = &manifest {
            leaves.extend(parse_leaf_manifest(manifest)?);
        }
        let mut seen = Vec::new();
        leaves.retain(|leaf| {
            let configured = explicit_manifest && manifest.as_ref() == Some(&leaf.manifest_path);
            let keep = (configured || leaf.uses_dream_sdk || leaf.uses_rustler)
                && !seen.contains(&leaf.manifest_path);
            seen.push(leaf.manifest_path.clone());
            keep
        });
        Ok(leaves)
    }

    /// Fetch Mix dependencies that were never fetched, then build the Rust
    /// crates of the project and its active Mix packages, with their companion
    /// `.beam` stubs. `task` is the Mix task, with its arguments, that will run
    /// with them.
    ///
    /// # Errors
    ///
    /// Returns the compiler diagnostics of the first crate that fails to
    /// build, or why its companions cannot be published.
    pub(crate) fn prepare_native(
        &self,
        mix_env: &str,
        task: &[String],
    ) -> Result<NativePrep, String> {
        for project in self.beam_projects() {
            if project.kind == BeamProjectKind::Mix {
                let build = MixBuild::new(mix_env).with_process_build_path();
                fetch_mix_deps(&project, &build, &self.child_env(mix_env, None))?;
            }
        }
        self.native_inputs(mix_env, task)?.prepare()
    }

    /// The crates [`Project::prepare_native`] builds.
    ///
    /// # Errors
    ///
    /// As [`Project::leaf_crates`], and when Mix cannot read a project.
    pub(crate) fn native_inputs(
        &self,
        mix_env: &str,
        task: &[String],
    ) -> Result<NativeInputs, String> {
        let graphs = self
            .beam_projects()
            .iter()
            .filter(|project| {
                project.kind == BeamProjectKind::Mix && project.dir.join("mix.exs").is_file()
            })
            .map(|project| probe_mix(&project.dir, mix_env, task))
            .collect::<Result<Vec<_>, _>>()?;
        self.native_inputs_with(mix_env, graphs)
    }

    /// [`Project::native_inputs`] for Mix projects already resolved to `graphs`.
    ///
    /// # Errors
    ///
    /// As [`Project::leaf_crates`].
    pub(crate) fn native_inputs_with(
        &self,
        mix_env: &str,
        graphs: Vec<MixGraph>,
    ) -> Result<NativeInputs, String> {
        let mut leaves: Vec<GraphLeaf> = self
            .leaf_crates()?
            .into_iter()
            .map(|leaf| GraphLeaf {
                leaf,
                fetched: false,
            })
            .collect();
        for graph in &graphs {
            leaves.extend(graph.leaf_crates()?);
        }
        // The same crate may be spelled two ways; the first spelling wins.
        let mut seen = std::collections::BTreeSet::new();
        leaves.retain(|found| seen.insert(canonical(&found.leaf.manifest_path)));
        let mut inputs = self.inputs_for(mix_env, leaves);
        inputs.graphs = graphs;
        Ok(inputs)
    }

    /// This project's settings applied to `leaves`.
    pub(crate) fn inputs_for(&self, mix_env: &str, leaves: Vec<GraphLeaf>) -> NativeInputs {
        NativeInputs {
            dir: self.dir.clone(),
            cargo_dir: self.cargo_dir(),
            leaves,
            companion_modules: self.config().rust_companion_modules.clone(),
            rust_dir: self
                .rust_manifest()
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
            ebins: self.ebin_dirs(mix_env),
            graphs: Vec::new(),
        }
    }

    /// Environment a child process needs to reproduce this project's context:
    /// `DREAMVM_MANIFEST`, optional `DREAMVM_CONFIG` (only when a Rung 3
    /// runtime overlay is active), `DREAMVM_PROFILE`, `DREAMVM_PROJECT_LOCKED`,
    /// `DREAMVM_BEAM_LIB_DIRS`, configured runtime roots, and preloaded leaf
    /// crates. [`mix_command`] adds what only Mix needs.
    pub(crate) fn child_env(
        &self,
        mix_env: &str,
        native: Option<&NativePrep>,
    ) -> Vec<(String, OsString)> {
        let mut envs = vec![
            (
                "DREAMVM_MANIFEST".to_owned(),
                self.manifest_path.clone().into_os_string(),
            ),
            ("DREAMVM_PROFILE".to_owned(), OsString::from(self.profile())),
        ];
        if let Some(ref config_path) = self.runtime_config_path {
            envs.push((
                "DREAMVM_CONFIG".to_owned(),
                config_path.clone().into_os_string(),
            ));
        }
        if self.locked {
            envs.push(("DREAMVM_PROJECT_LOCKED".to_owned(), OsString::from("1")));
        }
        let lib_dirs = self.beam_lib_dirs(mix_env);
        if std::env::var_os("DREAMVM_BEAM_LIB_DIRS").is_none()
            && !lib_dirs.is_empty()
            && let Ok(joined) = std::env::join_paths(&lib_dirs)
        {
            envs.push(("DREAMVM_BEAM_LIB_DIRS".to_owned(), joined));
        }
        let eff = self.config();
        for (var, key, root) in [
            (
                "DREAMVM_OTP_ROOT",
                "toolchain.otp_root",
                &eff.toolchain_otp_root,
            ),
            (
                "DREAMVM_ELIXIR_ROOT",
                "toolchain.elixir_root",
                &eff.toolchain_elixir_root,
            ),
        ] {
            if let Some(root) = root
                && std::env::var_os(var).is_none()
            {
                let root = self.resolved.anchor_path(key, root, &self.dir);
                envs.push((var.to_owned(), root.into_os_string()));
            }
        }
        if let Some(native) = native
            && let Ok(Some(list)) = native.preload_list()
        {
            envs.push((PRELOAD_CDYLIBS_ENV.to_owned(), list));
        }
        envs
    }
}

impl BeamProject {
    /// [`Project::prepare_native`] for a project with no `dreamvm.toml`. Only
    /// Mix projects have their Rust crates found this way.
    ///
    /// # Errors
    ///
    /// As [`Project::prepare_native`].
    pub(crate) fn prepare_native(
        &self,
        mix_env: &str,
        task: &[String],
    ) -> Result<NativePrep, String> {
        if self.kind != BeamProjectKind::Mix {
            return Ok(NativePrep::default());
        }
        let build = MixBuild::new(mix_env).with_process_build_path();
        fetch_mix_deps(self, &build, &[])?;
        NativeInputs::for_mix(&self.dir, probe_mix(&self.dir, mix_env, task)?)?.prepare()
    }
}

/// The Mix graph of `mix_dir` for `task` under `mix_env`.
fn probe_mix(mix_dir: &Path, mix_env: &str, task: &[String]) -> Result<MixGraph, String> {
    MixGraph::probe(mix_dir, task, &[("MIX_ENV", mix_env)])
        .map_err(|error| error.in_project(mix_dir))
}

/// Says that Mix cannot read `mix_dir`, so its dependencies' crates are skipped.
pub(crate) fn note_unreadable_mix(mix_dir: &Path, reason: &str) {
    eprintln!(
        "dreamvm: skipping Rust crates of Mix dependencies; Mix cannot read {}: {reason}",
        mix_dir.display()
    );
}

impl NativeInputs {
    /// `leaves` with the default settings, for a project in `dir` with no
    /// `dreamvm.toml` of its own.
    pub(crate) fn new(dir: &Path, leaves: Vec<GraphLeaf>) -> Self {
        Self {
            dir: dir.to_path_buf(),
            cargo_dir: dir.to_path_buf(),
            leaves,
            companion_modules: None,
            rust_dir: None,
            ebins: Vec::new(),
            graphs: Vec::new(),
        }
    }

    /// The crates of a Mix project with no `dreamvm.toml` of its own.
    ///
    /// # Errors
    ///
    /// As [`MixGraph::leaf_crates`].
    pub(crate) fn for_mix(mix_dir: &Path, graph: MixGraph) -> Result<Self, String> {
        let mut inputs = Self::new(mix_dir, graph.leaf_crates()?);
        inputs.graphs = vec![graph];
        Ok(inputs)
    }

    /// Build the crates, read what they register, and publish both the
    /// libraries and their companion stubs as one immutable generation.
    ///
    /// # Errors
    ///
    /// Returns a message when a crate fails to build or load, two crates
    /// conflict, or the generation cannot be published. An
    /// [optional](GraphLeaf::optional) crate that fails to build is reported
    /// and left out.
    pub(crate) fn prepare(&self) -> Result<NativePrep, String> {
        if self.leaves.is_empty() {
            let modules = self.companion_modules(&[], true)?;
            let generation = self.publish_companions(&modules, std::iter::empty())?;
            let (companion_ebin, in_use) = generation
                .map(|generation| (generation.ebin, generation.in_use))
                .unzip();
            return Ok(NativePrep {
                cdylibs: Vec::new(),
                companion_ebin: companion_ebin.flatten(),
                companions: modules,
                graphs: self.graph_ids(),
                in_use,
            });
        }
        let mut names = std::collections::BTreeMap::new();
        for GraphLeaf { leaf, .. } in &self.leaves {
            if let Some(other) = names.insert(&leaf.crate_ident, &leaf.manifest_path) {
                return Err(format!(
                    "two Rust crates are named `{}`: {} and {}; rename one of them",
                    leaf.crate_ident,
                    other.display(),
                    leaf.manifest_path.display()
                ));
            }
        }

        let dirs = LeafBuildDirs::for_cargo_dir(&self.cargo_dir)?;
        let mut staged = StagedGeneration::new(&self.dir)?;
        let mut libraries = Vec::new();
        for found in &self.leaves {
            let leaf = &found.leaf;
            if found.optional() && leaf.crate_type_without_rlib.is_some() {
                eprintln!(
                    "dreamvm: not loading dependency crate `{}`: it builds only a C library \
                     (`crate-type = [\"cdylib\"]`)",
                    leaf.package_name
                );
                continue;
            }
            eprintln!("dreamvm: building Rust crate `{}`", leaf.package_name);
            let built = build_dev_leaf_cdylib_with(
                leaf,
                &dirs.dream_crates_dir,
                &dirs.work_dir,
                &dirs.cargo_target_dir,
                |cdylib, metadata| {
                    let fixtures = beam_fixtures::for_leaf(metadata, &leaf.manifest_path)?;
                    Ok((staged.add_cdylib(cdylib)?, fixtures))
                },
            );
            match built {
                Ok((cdylib, fixtures)) => {
                    staged.add_fixtures(&fixtures)?;
                    libraries.push((leaf, cdylib));
                }
                Err(diagnostics) => {
                    let mut message = format!("Rust crate `{}` failed to build", leaf.package_name);
                    for d in &diagnostics {
                        message.push_str(&format!(
                            "\n  {}:{}:{}: {}",
                            d.file, d.line, d.column, d.message
                        ));
                    }
                    if !found.optional() {
                        return Err(message);
                    }
                    eprintln!("dreamvm: continuing without a dependency's crate: {message}");
                }
            }
        }

        let exports = self.read_exports(&libraries, &dirs.work_dir)?;
        let modules = self.companion_modules(&exports, true)?;
        self.check_collisions(&modules)?;
        staged.add_stubs(&modules)?;
        let generation = staged.publish()?;
        Ok(NativePrep {
            cdylibs: generation.cdylibs,
            companion_ebin: generation.ebin,
            companions: modules,
            graphs: self.graph_ids(),
            in_use: Some(generation.in_use),
        })
    }

    fn graph_ids(&self) -> Vec<MixGraphId> {
        self.graphs.iter().map(MixGraph::id).collect()
    }

    /// Refuse a stub that would hide a module the project compiles, whether or
    /// not it has been compiled yet, or one of the runtime's.
    fn check_collisions(&self, modules: &[CompanionModuleInput]) -> Result<(), String> {
        let mut ebins = self.ebins.clone();
        ebins.extend(self.graphs.iter().flat_map(MixGraph::ebin_dirs));
        companions::check_collisions(modules, &ebins)?;
        self.graphs
            .iter()
            .try_for_each(|graph| companions::check_source_collisions(modules, graph))
    }

    /// What each library registers, read by loading it into this process once
    /// its ABI stamp is verified.
    fn read_exports(
        &self,
        libraries: &[(&DiscoveredLeafCrate, PathBuf)],
        work_dir: &Path,
    ) -> Result<Vec<LeafExports>, String> {
        if libraries.is_empty() {
            return Ok(Vec::new());
        }
        let scratch = tempfile::Builder::new()
            .prefix("exports-")
            .tempdir_in(work_dir)
            .map_err(|error| format!("cannot write {}: {error}", work_dir.display()))?;
        let registry = new_leaf_registry(scratch.path());
        libraries
            .iter()
            .map(|(leaf, library)| {
                registry
                    .load_crate_generation(&leaf.crate_ident, library)
                    .map(|report| LeafExports::from_report(leaf, &report))
                    .map_err(|error| {
                        format!("cannot load Rust crate `{}`: {error}", leaf.package_name)
                    })
            })
            .collect()
    }

    /// The companion stubs for `exports`. `complete` says every crate that
    /// could be compiled is in `exports`; otherwise, and when there is no
    /// loadable crate at all, listed modules fall back to the Rust sources.
    ///
    /// # Errors
    ///
    /// As [`companions::companion_modules`].
    pub(crate) fn companion_modules(
        &self,
        exports: &[LeafExports],
        complete: bool,
    ) -> Result<Vec<CompanionModuleInput>, String> {
        let selection = self.companion_modules.as_deref();
        let listed = match selection {
            Some(listed) if !listed.is_empty() && (!complete || self.leaves.is_empty()) => listed,
            _ => return companions::companion_modules(selection, exports),
        };
        companions::check_owners(exports)?;
        let mut roots: Vec<PathBuf> = self
            .leaves
            .iter()
            .map(|found| found.leaf.crate_dir.clone())
            .collect();
        roots.extend(self.rust_dir.clone().filter(|dir| !roots.contains(dir)));
        crate::companion_discovery::discover_companion_modules(listed, &roots)
    }

    /// Publish companion stubs and fixtures without libraries.
    ///
    /// # Errors
    ///
    /// Returns a message when they collide with another module or cannot be written.
    pub(crate) fn publish_companions<'a>(
        &self,
        modules: &[CompanionModuleInput],
        fixtures: impl Iterator<Item = &'a BeamFixtures>,
    ) -> Result<Option<Generation>, String> {
        self.check_collisions(modules)?;
        let mut fixtures = fixtures.filter(|files| !files.is_empty()).peekable();
        if modules.is_empty() && fixtures.peek().is_none() {
            companions::clear(&self.dir)?;
            return Ok(None);
        }
        let mut staged = StagedGeneration::new(&self.dir)?;
        staged.add_stubs(modules)?;
        for files in fixtures {
            staged.add_fixtures(files)?;
        }
        staged.publish().map(Some)
    }
}

impl NativePrep {
    pub(crate) fn is_empty(&self) -> bool {
        self.cdylibs.is_empty() && self.companion_ebin.is_none()
    }

    /// The `DREAMVM_PRELOAD_CDYLIBS` value, when there are crates to load.
    ///
    /// # Errors
    ///
    /// Returns a message when a path contains the list separator.
    pub(crate) fn preload_list(&self) -> Result<Option<OsString>, String> {
        if self.cdylibs.is_empty() {
            return Ok(None);
        }
        std::env::join_paths(&self.cdylibs)
            .map(Some)
            .map_err(|error| format!("cannot list the Rust crates to load: {error}"))
    }

    /// The `ERL_AFLAGS` text that loads the companion modules before Mix
    /// prunes the code path. Only Mix needs it: other children find the
    /// companion `ebin` on their code path.
    pub(crate) fn companion_aflags(&self) -> Option<String> {
        self.companion_ebin.as_deref().map(companion_erl_aflags)
    }
}

/// [`companion_erl_flags`] for `ebin` as `ERL_AFLAGS` text. Each character
/// that would split or quote a launcher argument is backslash-escaped, which
/// OTP's `erl` and the `dreamvm` launchers both read literally.
pub(crate) fn companion_erl_aflags(ebin: &Path) -> String {
    let mut aflags = String::new();
    for flag in companion_erl_flags(ebin) {
        for c in flag.chars() {
            if c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '#') {
                aflags.push('\\');
            }
            aflags.push(c);
        }
        aflags.push(' ');
    }
    aflags.truncate(aflags.trim_end().len());
    aflags
}

/// `generated` flags ahead of the `user`'s own `ERL_AFLAGS`, so a user
/// `-extra` still comes after them.
pub(crate) fn join_aflags(generated: &str, user: Option<OsString>) -> OsString {
    let mut aflags = OsString::from(generated);
    if let Some(user) = user {
        aflags.push(" ");
        aflags.push(user);
    }
    aflags
}

/// `erl` flags that put the companion `ebin` on the code path and load its
/// modules at boot. Mix prunes every code path outside the project's
/// dependencies before it compiles, so a module that is only on the path
/// disappears; a loaded module stays loaded and keeps its `code:which/1` path.
pub(crate) fn companion_erl_flags(ebin: &Path) -> Vec<String> {
    let mut modules: Vec<String> = std::fs::read_dir(ebin)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            (path.extension()? == "beam").then(|| path.file_stem()?.to_str().map(str::to_owned))?
        })
        .map(|module| format!("'{}'", module.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect();
    modules.sort();
    vec![
        "-pa".to_owned(),
        ebin.to_string_lossy().into_owned(),
        "-eval".to_owned(),
        format!("code:ensure_modules_loaded([{}]).", modules.join(",")),
    ]
}

/// The binary target of the Cargo manifest at `manifest`: `bin` when given, else the package's
/// `default-run` binary, else its first binary target as Cargo discovers them (`[[bin]]`,
/// `src/main.rs`, `src/bin/*`, honoring `autobins`). A virtual workspace root has none.
pub(crate) fn cargo_binary_in(manifest: &Path, bin: Option<&str>) -> Option<CargoBinary> {
    if let Some(bin) = bin {
        let doc: toml::Value = toml::from_str(&std::fs::read_to_string(manifest).ok()?).ok()?;
        let package = doc
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            .map(str::to_owned);
        return Some(CargoBinary {
            manifest: manifest.to_path_buf(),
            package,
            bin: bin.to_owned(),
        });
    }
    let manifest_dir = manifest.parent()?;
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(manifest.file_name()?)
        .current_dir(manifest_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let canonical = manifest.canonicalize().ok()?;
    let package = metadata
        .get("packages")?
        .as_array()?
        .iter()
        .find(|package| {
            package
                .get("manifest_path")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|path| Path::new(path) == canonical)
        })?;
    let bins: Vec<&str> = package
        .get("targets")?
        .as_array()?
        .iter()
        .filter(|target| {
            target
                .get("kind")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
        })
        .filter_map(|target| target.get("name")?.as_str())
        .collect();
    let default_run = package
        .get("default_run")
        .and_then(serde_json::Value::as_str);
    let bin = default_run.or_else(|| bins.first().copied())?;
    Some(CargoBinary {
        manifest: manifest.to_path_buf(),
        package: package.get("name")?.as_str().map(str::to_owned),
        bin: bin.to_owned(),
    })
}

/// Fetch dependencies when needed and compile each BEAM subproject.
///
/// `mix_env` selects `MIX_ENV` for Mix and the matching rebar3 profile; Mix
/// compiles against the companion modules of `native`.
///
/// # Errors
///
/// Returns a message naming the subproject and command that failed.
pub(crate) fn compile_beam_projects(
    projects: &[BeamProject],
    mix_env: &str,
    envs: &[(String, OsString)],
    native: Option<&NativePrep>,
) -> Result<(), String> {
    let companion_flags = native
        .and_then(|native| native.companion_ebin.as_deref())
        .map(|ebin| join_aflags(&companion_erl_aflags(ebin), crate::mix_cmd::user_aflags()));
    let mut producer_env = envs.to_vec();
    producer_env.extend(companion_flags.map(|flags| ("ERL_AFLAGS".to_owned(), flags)));
    for project in projects {
        match project.kind {
            BeamProjectKind::Mix => {
                let build = MixBuild::new(mix_env).with_process_build_path();
                fetch_mix_deps(project, &build, envs)?;
                let tool = project.tool.as_deref();
                let mut command = mix_command(&project.dir, tool, &build, envs, native)?;
                command.stdin(Stdio::null());
                toolchain::compile_with_command(command, &project.dir, MixOutput::Inherit)
                    .map_err(|error| error.to_string())?;
            }
            BeamProjectKind::Rebar3 => {
                let profile = rebar3_profile(mix_env);
                let args: Vec<&str> = if profile == "default" {
                    vec!["compile"]
                } else {
                    vec!["as", profile, "compile"]
                };
                run_beam_tool(project, "rebar3", &args, &producer_env)?;
            }
            BeamProjectKind::Gleam => run_beam_tool(project, "gleam", &["build"], &producer_env)?,
        }
    }
    Ok(())
}

/// Run `mix deps.get` for a locked project whose dependencies were never fetched.
fn fetch_mix_deps(
    project: &BeamProject,
    build: &MixBuild,
    envs: &[(String, OsString)],
) -> Result<(), String> {
    if project.dir.join("deps").is_dir() || !project.dir.join("mix.lock").is_file() {
        return Ok(());
    }
    let mut command = mix_command(&project.dir, project.tool.as_deref(), build, envs, None)?;
    command.arg("deps.get").stdin(Stdio::null());
    toolchain::run_mix_task(command, "deps.get", &project.dir, MixOutput::Inherit)
        .map_err(|error| error.to_string())
}

/// Apply resolved project environment variables to a child command, clearing
/// any inherited ambient `DREAMVM_CONFIG` when `envs` carries no Rung 3
/// runtime overlay, and the Rust crates an enclosing `dreamvm mix` prepared
/// for its own project.
pub(crate) fn apply_child_env(command: &mut Command, envs: &[(String, OsString)]) {
    for name in [
        "DREAMVM_CONFIG",
        PRELOAD_CDYLIBS_ENV,
        crate::mix_cmd::RECEIPT_ENV,
    ] {
        command.env_remove(name);
    }
    match crate::mix_cmd::user_aflags() {
        Some(aflags) => command.env("ERL_AFLAGS", aflags),
        None => command.env_remove("ERL_AFLAGS"),
    };
    command.envs(envs.iter().map(|(k, v)| (k, v)));
}

/// Mix in `dir` with `envs`, building into `build`: `tool` when the project
/// names its own Mix executable, else this executable. Mix runs with the
/// companion modules of `native` loaded, and with a receipt that keeps it from
/// preparing the project's Rust crates again.
///
/// # Errors
///
/// Returns a message when this executable cannot be located, or a prepared
/// file has disappeared.
pub(crate) fn mix_command(
    dir: &Path,
    tool: Option<&Path>,
    build: &MixBuild,
    envs: &[(String, OsString)],
    native: Option<&NativePrep>,
) -> Result<Command, String> {
    let mut command =
        toolchain::mix_command(dir, build, tool).map_err(|error| error.to_string())?;
    apply_child_env(&mut command, envs);
    if let Some(generated) = native.and_then(NativePrep::companion_aflags) {
        let aflags = join_aflags(&generated, crate::mix_cmd::user_aflags());
        command.env("ERL_AFLAGS", aflags);
    }
    if let Some(receipt) = crate::mix_cmd::child_receipt(dir, &build.env, envs, native)? {
        command.env(crate::mix_cmd::RECEIPT_ENV, receipt);
    }
    Ok(command)
}

/// A `dreamvm` command (this executable) running in `dir` with `envs`.
pub(crate) fn self_command(dir: &Path, envs: &[(String, OsString)]) -> Result<Command, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot locate this executable: {error}"))?;
    let mut command = Command::new(exe);
    command.current_dir(dir);
    apply_child_env(&mut command, envs);
    Ok(command)
}

/// Run a child command to completion, returning its exit code.
///
/// # Errors
///
/// Returns a message when the command cannot be started.
pub(crate) fn run_child(mut command: Command, label: &str) -> Result<i32, String> {
    let status = command
        .status()
        .map_err(|error| format!("cannot start {label}: {error}"))?;
    Ok(status.code().unwrap_or(1))
}

fn run_beam_tool(
    project: &BeamProject,
    tool: &str,
    args: &[&str],
    envs: &[(String, OsString)],
) -> Result<(), String> {
    let program = match &project.tool {
        Some(tool) => tool.clone(),
        None => find_on_path(tool).ok_or_else(|| {
            format!("`{tool}` was not found on PATH; install it (for example with `mise install`) or set `tool` in dreamvm.toml")
        })?,
    };
    let label = format!("`{tool} {}` in {}", args.join(" "), project.dir.display());
    let code = run_with_beam_shims(&program, args, &project.dir, envs, Stdio::null(), &label)?;
    if code == 0 {
        Ok(())
    } else {
        Err(format!("{label} failed with exit status {code}"))
    }
}

/// Run an external BEAM build tool with this executable's `erl`, `erlc`, and
/// related commands first on `PATH`. `stdin` is the tool's standard input: build tools get
/// [`Stdio::null`], and a tool that runs the user's program passes [`Stdio::inherit`].
///
/// # Errors
///
/// Returns a message when the command cannot be started.
pub(crate) fn run_with_beam_shims(
    program: &Path,
    args: &[&str],
    dir: &Path,
    envs: &[(String, OsString)],
    stdin: Stdio,
    label: &str,
) -> Result<i32, String> {
    let env_store = dreamvm_resources::env_store::EnvStore::from_host();
    let _shims = dreamvm_host_runtime::install_child_commands(
        &env_store,
        &dreamvm_host_runtime::ChildCommandPolicy::current_executable(),
        false,
    )
    .map_err(|error| format!("cannot install BEAM command shims: {error}"))?;
    let mut command = Command::new(program);
    command.args(args).current_dir(dir).stdin(stdin);
    apply_child_env(&mut command, envs);
    if let Some(path) = env_store.get("PATH") {
        command.env("PATH", path);
    }
    run_child(command, label)
}

/// Find `tool` on `PATH`, skipping entries that resolve to this executable and files that are
/// not launchable (like `execvp`, the search goes on past a file this process cannot execute).
/// The result is absolute even when `PATH` names a relative directory, so a command that runs
/// from another directory still finds it.
pub(crate) fn find_on_path(tool: &str) -> Option<PathBuf> {
    let this = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    find_executable_in(tool, &std::env::var_os("PATH")?, this.as_deref())
}

fn find_executable_in(
    tool: &str,
    search_path: &std::ffi::OsStr,
    this: Option<&Path>,
) -> Option<PathBuf> {
    let names = executable_names(tool, std::env::var("PATHEXT").ok().as_deref());
    std::env::split_paths(search_path)
        // `absolute` also completes entries `is_absolute` rejects on Windows, like `C:tools`.
        // An empty entry names the current directory.
        .filter_map(|dir| {
            if dir.as_os_str().is_empty() {
                std::env::current_dir().ok()
            } else {
                std::path::absolute(dir).ok()
            }
        })
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .filter(|candidate| is_launchable_file(candidate))
        .find(|candidate| this.is_none() || candidate.canonicalize().ok().as_deref() != this)
}

/// The file names `tool` can have on disk, in lookup order: the name itself on Unix, and on
/// Windows the name with each `PATHEXT` extension (so a `.cmd` or `.bat` wrapper is found, not
/// only a `.exe`).
#[cfg(unix)]
fn executable_names(tool: &str, _pathext: Option<&str>) -> Vec<String> {
    vec![tool.to_owned()]
}

#[cfg(not(unix))]
fn executable_names(tool: &str, pathext: Option<&str>) -> Vec<String> {
    let extensions = pathext
        .filter(|list| !list.trim().is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    extensions
        .split(';')
        .map(str::trim)
        .filter(|extension| extension.starts_with('.') && extension.len() > 1)
        .map(|extension| format!("{tool}{extension}"))
        .collect()
}

/// A regular file this process may execute: the execute permission that applies to its user
/// and group, not merely any execute bit another user holds.
#[cfg(unix)]
fn is_launchable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
        && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn is_launchable_file(path: &Path) -> bool {
    path.is_file()
}

/// The target directory Cargo itself would use from `cargo_dir`, which
/// honours `CARGO_TARGET_DIR` and `build.target-dir` in `.cargo/config.toml`,
/// or `<cargo_dir>/_build/dream-dev-target` when no `Cargo.toml` is in
/// `cargo_dir` or a parent.
///
/// # Errors
///
/// Returns Cargo's diagnostic when a manifest is in reach but `cargo metadata`
/// fails, for example on a malformed `Cargo.toml` or `.cargo/config.toml`.
pub(crate) fn cargo_target_dir(cargo_dir: &Path) -> Result<PathBuf, String> {
    if !cargo_dir
        .ancestors()
        .any(|dir| dir.join("Cargo.toml").is_file())
    {
        return Ok(cargo_dir.join("_build/dream-dev-target"));
    }
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(cargo_dir)
        .output()
        .map_err(|error| format!("cannot run `cargo metadata`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo metadata` in {} failed:\n{}",
            cargo_dir.display(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        ));
    }
    serde_json::from_slice::<serde_json::Value>(&output.stdout)
        .ok()
        .and_then(|metadata| {
            metadata
                .get("target_directory")?
                .as_str()
                .map(PathBuf::from)
        })
        .ok_or_else(|| "`cargo metadata` printed no target_directory".to_owned())
}

/// Directories used to build leaf crates for in-process loading.
pub(crate) struct LeafBuildDirs {
    pub cargo_target_dir: PathBuf,
    pub work_dir: PathBuf,
    pub dream_crates_dir: PathBuf,
}

impl LeafBuildDirs {
    /// Cargo's target directory as seen from `cargo_dir`, the directory of the
    /// project's Cargo manifest (see [`cargo_target_dir`]), its
    /// `dream-dev-rustler` work directory, and the DREAM crate sources the
    /// wrappers link against.
    ///
    /// # Errors
    ///
    /// Returns a message when Cargo cannot report its target directory, the
    /// work directory cannot be created, or the DREAM sources cannot be
    /// located or extracted.
    pub(crate) fn for_cargo_dir(cargo_dir: &Path) -> Result<Self, String> {
        let cargo_target_dir = cargo_target_dir(cargo_dir)?;
        Self::for_target_dir(cargo_target_dir)
    }

    pub(crate) fn for_target_dir(cargo_target_dir: PathBuf) -> Result<Self, String> {
        let work_dir = cargo_target_dir.join("dream-dev-rustler");
        std::fs::create_dir_all(&work_dir)
            .map_err(|error| format!("cannot create {}: {error}", work_dir.display()))?;
        let dream_crates_dir = resolve_dream_crates_dir(&work_dir)?;
        Ok(Self {
            cargo_target_dir,
            work_dir,
            dream_crates_dir,
        })
    }
}

fn resolve_dream_crates_dir(work_dir: &Path) -> Result<PathBuf, String> {
    let has_shim = |dir: &Path| dir.join("dreamvm-rustler-shim/Cargo.toml").is_file();
    if let Ok(explicit) = std::env::var("DREAMVM_DEV_CRATES_DIR")
        && !explicit.trim().is_empty()
        && has_shim(Path::new(&explicit))
    {
        return Ok(PathBuf::from(explicit));
    }
    if let Some(crates_dir) = Path::new(env!("CARGO_MANIFEST_DIR")).parent()
        && has_shim(crates_dir)
    {
        return Ok(crates_dir.to_path_buf());
    }
    let extracted_root = work_dir.join("runtime-source");
    let crates_dir = extracted_root.join(".dreamvm/source/dreamvm/crates");
    // Another `dreamvm` may still be unpacking them.
    let _lock = companions::lock_file(&work_dir.join("runtime-source.lock"))?;
    if !has_shim(&crates_dir) {
        std::fs::create_dir_all(&extracted_root)
            .map_err(|error| format!("cannot create the runtime source directory: {error}"))?;
        crate::build_cmd::materialize_runtime_source(&extracted_root)?;
    }
    Ok(crates_dir)
}

/// A dev-reload registry wired to the Rustler host entry points linked into
/// this executable.
pub(crate) fn new_leaf_registry(generations_dir: &Path) -> DevReloadRegistry {
    dreamvm_rustler_shim::__private::dev_reload_registry(generations_dir)
}

/// The registry of the crates [`preload_cdylibs`] loads, and the
/// directory holding their libraries.
static PRELOADED: OnceLock<(Arc<DevReloadRegistry>, tempfile::TempDir)> = OnceLock::new();

/// The registry that loaded this process's preloaded crates, if any.
pub(crate) fn preloaded_registry() -> Option<Arc<DevReloadRegistry>> {
    let (registry, _) = PRELOADED.get()?;
    (!registry.loaded_crates().is_empty()).then(|| Arc::clone(registry))
}

/// Whether [`preload_cdylibs`] loaded a crate into this process.
pub(crate) fn has_preloaded_crates() -> bool {
    preloaded_registry().is_some()
}

/// Load the leaf `cdylib`s named by `DREAMVM_PRELOAD_CDYLIBS` so their BIFs,
/// services, and NIF modules are registered before any VM boots.
///
/// # Errors
///
/// Returns a message naming the library that failed to load.
pub(crate) fn preload_cdylibs_from_env() -> Result<(), String> {
    match std::env::var_os(PRELOAD_CDYLIBS_ENV).filter(|list| !list.is_empty()) {
        Some(list) => preload_cdylibs(std::env::split_paths(&list)),
        None => Ok(()),
    }
}

/// [`preload_cdylibs_from_env`] for the libraries `cdylibs`.
///
/// # Errors
///
/// Returns a message naming the library that failed to load.
pub(crate) fn preload_cdylibs(cdylibs: impl Iterator<Item = PathBuf>) -> Result<(), String> {
    let mut cdylibs = cdylibs.peekable();
    if cdylibs.peek().is_none() {
        return Ok(());
    }
    let (registry, _generations) = match PRELOADED.get() {
        Some(pair) => pair,
        None => {
            let generations = tempfile::Builder::new()
                .prefix("dreamvm-preload-")
                .tempdir()
                .map_err(|error| format!("cannot create a preload directory: {error}"))?;
            let reg = Arc::new(new_leaf_registry(generations.path()));
            let _ = PRELOADED.set((reg, generations));
            PRELOADED
                .get()
                .expect("PRELOADED was just initialized or populated concurrently")
        }
    };
    for cdylib in cdylibs {
        // The generation is in use until this process exits.
        std::mem::forget(companions::hold_library(&cdylib));
        let name = DiscoveredLeafCrate::crate_ident_of_cdylib(&cdylib).unwrap_or("leaf");
        registry
            .load_crate_generation(name, &cdylib)
            .map_err(|error| format!("cannot load Rust crate {}: {error}", cdylib.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_application_ebins_are_listed_directly() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("dreamvm.toml"),
            "[project]\nname = \"app\"\nruntime = \"otp\"\n\
             [[project.applications]]\nname = \"inets\"\npath = \"vendor/inets-1.0\"\n",
        );
        let project = Project::discover(
            Some(&tmp.path().join("dreamvm.toml")),
            None,
            None,
            true,
            SubcommandKind::Run,
        )
        .unwrap()
        .unwrap();
        let ebin = tmp.path().join("vendor/inets-1.0/ebin");
        assert_eq!(
            project.application_ebins(),
            vec![("inets".to_owned(), ebin.clone())]
        );
        assert_eq!(project.missing_application_ebins().len(), 1);
        std::fs::create_dir_all(&ebin).unwrap();
        assert!(project.missing_application_ebins().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn path_lookup_continues_past_a_file_that_cannot_launch() {
        use std::os::unix::fs::PermissionsExt as _;
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let blocked = first.path().join("rebar3");
        std::fs::write(&blocked, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o644)).unwrap();
        let usable = second.path().join("rebar3");
        std::fs::write(&usable, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&usable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let search = std::env::join_paths([first.path(), second.path()]).unwrap();

        assert_eq!(
            find_executable_in("rebar3", &search, None),
            Some(usable.clone())
        );
        // This executable's own entry is still skipped.
        assert_eq!(find_executable_in("rebar3", &search, Some(&usable)), None);
        // With nothing launchable the lookup reports absence, not the blocked file.
        let only_blocked = std::env::join_paths([first.path()]).unwrap();
        assert_eq!(find_executable_in("rebar3", &only_blocked, None), None);
    }

    #[cfg(unix)]
    #[test]
    fn path_lookup_requires_execute_permission_for_this_user() {
        use std::os::unix::fs::PermissionsExt as _;
        if rustix::process::geteuid().is_root() {
            return; // root may execute any file that has an execute bit
        }
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        // The group and others may execute it; the owner (this user) may not, so `execvp`
        // would fail with EACCES here.
        let foreign = first.path().join("rebar3");
        std::fs::write(&foreign, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o611)).unwrap();
        let usable = second.path().join("rebar3");
        std::fs::write(&usable, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&usable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let search = std::env::join_paths([first.path(), second.path()]).unwrap();

        assert_eq!(find_executable_in("rebar3", &search, None), Some(usable));
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_path_entry_is_found_as_an_absolute_path() {
        use std::os::unix::fs::PermissionsExt as _;
        let cwd = std::env::current_dir().unwrap();
        let bin = tempfile::tempdir_in(&cwd).unwrap();
        let tool = bin.path().join("rebar3");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        // `PATH` names the directory relative to the working directory.
        let relative = Path::new(bin.path().file_name().unwrap());
        let search = std::env::join_paths([relative]).unwrap();

        let found = find_executable_in("rebar3", &search, None).expect("found");
        assert!(found.is_absolute(), "{}", found.display());
        assert_eq!(found, tool);
    }

    #[cfg(windows)]
    #[test]
    fn windows_lookup_tries_every_pathext_extension() {
        assert_eq!(
            executable_names("mix", Some(".EXE; .BAT;.CMD;bogus")),
            ["mix.EXE", "mix.BAT", "mix.CMD"]
        );
        assert_eq!(executable_names("mix", None)[1], "mix.EXE");
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn load(dir: &Path) -> Project {
        Project::discover(
            Some(&dir.join("dreamvm.toml")),
            None,
            None,
            false,
            SubcommandKind::Run,
        )
        .expect("manifest resolves")
        .expect("manifest found")
    }

    #[test]
    fn configured_ecosystem_only_leaf_supplies_beam_fixtures() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("native/app");
        let ecosystem = tmp.path().join("native/ecosystem");
        let manifest = app.join("Cargo.toml");
        write(&app.join("src/lib.rs"), "");
        write(
            &manifest,
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\
             [dependencies]\necosystem = { path = \"../ecosystem\" }\n",
        );
        write(&ecosystem.join("src/lib.rs"), "");
        write(
            &ecosystem.join("Cargo.toml"),
            "[package]\nname = \"ecosystem\"\nversion = \"0.1.0\"\n\
             [package.metadata.dreamvm]\nbeam_fixtures = [\"arith.beam\"]\n",
        );
        let bytes = dreamvm_test_support::fixtures::fixture_bytes("arith");
        std::fs::write(ecosystem.join("arith.beam"), bytes).unwrap();

        let config = tmp.path().join("dreamvm.toml");
        let project = "[project]\nname = \"app\"\nruntime = \"otp\"\n";
        write(&config, project);
        assert!(load(tmp.path()).leaf_crates().unwrap().is_empty());

        write(
            &config,
            &format!("{project}[rust]\nmanifest = \"native/app/Cargo.toml\"\n"),
        );
        let inputs = load(tmp.path())
            .native_inputs_with("dev", Vec::new())
            .unwrap();
        assert_eq!(inputs.leaves.len(), 1);
        let leaf = &inputs.leaves[0].leaf;
        assert_eq!(leaf.manifest_path, manifest);
        assert!(!leaf.uses_dream_sdk && !leaf.uses_rustler);
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&leaf.manifest_path)
            .exec()
            .unwrap();
        let fixtures =
            beam_fixtures::for_leaf(serde_json::to_value(metadata).unwrap(), &leaf.manifest_path)
                .unwrap();
        assert_eq!(fixtures.get("arith.beam").map(Vec::as_slice), Some(bytes));
    }

    #[test]
    fn ecosystem_beam_fixtures_are_published_and_cannot_escape_the_package() {
        let tmp = tempfile::tempdir().unwrap();
        let package = tmp.path().join("ecosystem");
        write(&package.join("src/lib.rs"), "");
        let manifest = package.join("Cargo.toml");
        let bytes = dreamvm_test_support::fixtures::fixture_bytes("arith");
        std::fs::create_dir_all(package.join("fixtures")).unwrap();
        std::fs::write(package.join("fixtures/arith.beam"), bytes).unwrap();
        std::fs::write(tmp.path().join("escape.beam"), bytes).unwrap();

        let resolve = |path: &str| {
            write(
                &manifest,
                &format!(
                    "[package]\nname = \"ecosystem-example\"\nversion = \"0.1.0\"\n\
                     [package.metadata.dreamvm]\nbeam_fixtures = [{path:?}]\n",
                ),
            );
            let metadata = cargo_metadata::MetadataCommand::new()
                .manifest_path(&manifest)
                .exec()
                .unwrap();
            beam_fixtures::for_leaf(serde_json::to_value(metadata).unwrap(), &manifest)
        };
        let fixtures = resolve("fixtures/arith.beam").unwrap();
        let inputs = NativeInputs::new(tmp.path(), Vec::new());
        let published = inputs
            .publish_companions(&[], [&fixtures].into_iter())
            .unwrap()
            .unwrap();
        let ebin = published.ebin.unwrap();
        assert_eq!(std::fs::read(ebin.join("arith.beam")).unwrap(), bytes);
        for path in [
            "fixtures/readme.txt",
            "fixtures/.beam",
            "fixtures/..beam",
            "fixtures/...beam",
        ] {
            std::fs::write(package.join(path), bytes).unwrap();
        }
        let absolute = tmp.path().join("escape.beam");
        for path in [
            "../escape.beam",
            absolute.to_str().unwrap(),
            "fixtures/readme.txt",
            "fixtures/.beam",
            "fixtures/..beam",
            "fixtures/...beam",
            "C:arith.beam",
            r"fixtures\arith.beam",
        ] {
            let error = resolve(path).unwrap_err();
            assert!(error.contains("invalid beam_fixtures path"), "{error}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("escape.beam"), package.join("link.beam"))
                .unwrap();
            let error = resolve("link.beam").unwrap_err();
            assert!(error.contains("invalid beam_fixtures path"), "{error}");
        }
    }

    #[test]
    fn duplicate_beam_fixtures_must_have_identical_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = tmp.path().join("Cargo.toml");
        let bytes = dreamvm_test_support::fixtures::fixture_bytes("arith");
        for (dir, name, dependencies) in [
            (
                tmp.path().to_path_buf(),
                "app",
                "[dependencies]\necosystem = { path = \"ecosystem\" }\n",
            ),
            (tmp.path().join("ecosystem"), "ecosystem", ""),
        ] {
            write(&dir.join("src/lib.rs"), "");
            write(
                &dir.join("Cargo.toml"),
                &format!(
                    "[package]\nname = {name:?}\nversion = \"0.1.0\"\n\
                     [package.metadata.dreamvm]\nbeam_fixtures = [\"arith.beam\"]\n{dependencies}",
                ),
            );
            std::fs::write(dir.join("arith.beam"), bytes).unwrap();
        }
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&manifest)
            .exec()
            .unwrap();
        let metadata = serde_json::to_value(metadata).unwrap();
        let fixtures = beam_fixtures::for_leaf(metadata.clone(), &manifest).unwrap();
        assert_eq!(
            fixtures,
            BeamFixtures::from([("arith.beam".to_owned(), bytes.to_vec())])
        );

        std::fs::write(
            tmp.path().join("ecosystem/arith.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
        )
        .unwrap();
        let error = beam_fixtures::for_leaf(metadata, &manifest).unwrap_err();
        assert!(
            error.contains("conflicting BEAM fixtures named \"arith.beam\""),
            "{error}"
        );
    }

    #[test]
    fn liveview_example_publishes_its_declared_beam_fixtures() {
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/10-phoenix-rust-liveview");
        let manifest = example.join("native/pulse_views/Cargo.toml");
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&manifest)
            .other_options(vec!["--locked".to_owned()])
            .exec()
            .unwrap();
        let fixtures =
            beam_fixtures::for_leaf(serde_json::to_value(metadata).unwrap(), &manifest).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let inputs = NativeInputs::new(tmp.path(), Vec::new());
        let published = inputs
            .publish_companions(&[], [&fixtures].into_iter())
            .unwrap()
            .unwrap();
        let ebin = published.ebin.unwrap();
        for name in [
            "Elixir.DreamVM.LiveView.beam",
            "Elixir.DreamVM.LiveView.Adapter.beam",
        ] {
            assert!(ebin.join(name).is_file(), "{name}");
        }
    }

    /// `dreamvm dev` goes on when a crate does not compile.
    #[test]
    fn an_incomplete_build_still_refuses_two_owners_of_one_module() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("src/lib.rs"),
            "#[bif(module = \"shared\", typed)]\nfn a() -> i64 { 1 }\n",
        );
        let mut inputs = NativeInputs::new(tmp.path(), Vec::new());
        inputs.rust_dir = Some(tmp.path().to_path_buf());
        inputs.companion_modules = Some(vec!["shared".to_owned()]);
        let one = LeafExports::for_test("one", "shared");
        let two = LeafExports::for_test("two", "shared");
        let modules = inputs.companion_modules(std::slice::from_ref(&one), false);
        assert_eq!(modules.unwrap().len(), 1);
        let error = inputs.companion_modules(&[one, two], false).unwrap_err();
        assert!(
            error.contains("both define the BEAM module `shared`"),
            "{error}"
        );
    }

    #[test]
    fn missing_configured_rust_manifest_is_rejected_for_native_and_mixed_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("native/service/Cargo.toml");
        for project in [
            "runtime = 'none'\n",
            "runtime = 'otp'\nbeam = { kind = 'rebar3' }\n",
        ] {
            write(
                &tmp.path().join("dreamvm.toml"),
                &format!(
                    "[project]\nname = 'app'\n{project}[rust]\nmanifest = 'native/service/Cargo.toml'\n"
                ),
            );
            let error = Project::discover_with(tmp.path(), SubcommandKind::Test, false, |_| None)
                .err()
                .expect("missing Rust manifest must fail discovery");
            assert!(error.contains("configured [rust] manifest"), "{error}");
            assert!(error.contains(missing.to_str().unwrap()), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_configured_manifest_may_lead_out_of_the_project() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        for name in ["group/linked", "manifest", "configured"] {
            write(&outside.join(name).join("src/lib.rs"), "");
            write(
                &outside.join(name).join("Cargo.toml"),
                &format!(
                    "[workspace]\n[package]\nname = {:?}\nversion = \"0.1.0\"\n[dependencies]\n\
                     dreamvm = \"=0.1.0-dev\"\n",
                    name.replace('/', "-")
                ),
            );
        }
        let app = tmp.path().join("app");
        write(&app.join("src/lib.rs"), "");
        symlink(outside.join("group"), app.join("native")).unwrap();
        symlink(outside.join("manifest/Cargo.toml"), app.join("Cargo.toml")).unwrap();
        let project = "[project]\nname = \"app\"\nruntime = \"elixir\"\n";
        write(&app.join("dreamvm.toml"), project);
        let found = || -> Vec<String> {
            let inputs = load(&app).native_inputs_with("dev", Vec::new()).unwrap();
            let names = inputs
                .leaves
                .into_iter()
                .map(|found| found.leaf.package_name);
            names.collect()
        };
        assert_eq!(found(), Vec::<String>::new());
        write(
            &app.join("dreamvm.toml"),
            &format!("{project}[rust]\nmanifest = \"../outside/configured/Cargo.toml\"\n"),
        );
        assert_eq!(found(), ["configured"]);
    }

    #[test]
    fn cargo_binary_projects_are_rust_outer() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("dreamvm.toml"),
            "[project]\nname = \"svc\"\nruntime = \"none\"\n",
        );
        write(
            &tmp.path().join("Cargo.toml"),
            "[package]\nname = \"svc\"\nversion = \"0.1.0\"\n",
        );
        write(&tmp.path().join("src/main.rs"), "fn main() {}\n");
        let project = load(tmp.path());
        assert!(matches!(
            project.shape(),
            ProjectShape::RustBinary(CargoBinary { ref bin, .. }) if bin == "svc"
        ));
        assert_eq!(project.profile(), "dev");
    }

    #[test]
    fn rust_bin_selects_the_binary_target() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("dreamvm.toml"),
            "[project]\nname = \"svc\"\nruntime = \"none\"\n\n[rust]\nbin = \"server\"\n",
        );
        write(
            &tmp.path().join("Cargo.toml"),
            "[package]\nname = \"svc\"\nversion = \"0.1.0\"\n",
        );
        let project = load(tmp.path());
        assert!(matches!(
            project.shape(),
            ProjectShape::RustBinary(CargoBinary { ref bin, .. }) if bin == "server"
        ));
    }

    #[test]
    fn a_cargo_binary_owns_main_even_with_a_managed_mix_project() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("dreamvm.toml"),
            "[project]\nname = \"svc\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\", project = \"beam\" }\n",
        );
        write(
            &tmp.path().join("Cargo.toml"),
            "[package]\nname = \"svc\"\nversion = \"0.1.0\"\n",
        );
        write(&tmp.path().join("src/main.rs"), "fn main() {}\n");
        let project = load(tmp.path());
        assert!(matches!(project.shape(), ProjectShape::RustBinary(_)));
        assert_eq!(project.beam_projects()[0].dir, tmp.path().join("beam"));
    }

    #[test]
    fn library_only_and_beam_projects_are_classified() {
        let lib = tempfile::tempdir().unwrap();
        write(
            &lib.path().join("dreamvm.toml"),
            "[project]\nname = \"lib\"\nruntime = \"none\"\n",
        );
        write(
            &lib.path().join("Cargo.toml"),
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n",
        );
        write(&lib.path().join("src/lib.rs"), "\n");
        assert!(matches!(
            load(lib.path()).shape(),
            ProjectShape::RustLibrary(_)
        ));

        let beam = tempfile::tempdir().unwrap();
        write(
            &beam.path().join("dreamvm.toml"),
            "[project]\nname = \"app\"\nruntime = \"otp\"\nbeam = { kind = \"rebar3\" }\n",
        );
        let project = load(beam.path());
        assert_eq!(project.shape(), ProjectShape::Beam);
        assert_eq!(
            project.beam_lib_dirs("test"),
            [beam.path().join("_build/test/lib")]
        );
    }

    #[test]
    fn child_env_carries_the_resolved_manifest_and_profile() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("dreamvm.toml"),
            "[project]\nname = \"app\"\nruntime = \"elixir\"\nbeam = { kind = \"mix\", project = \"beam\" }\n",
        );
        let project = Project::discover(
            Some(&tmp.path().join("dreamvm.toml")),
            None,
            None,
            true,
            SubcommandKind::Test,
        )
        .unwrap()
        .unwrap();
        let envs = project.child_env("test", None);
        let get = |key: &str| envs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(get("DREAMVM_PROFILE"), Some(OsString::from("test")));
        assert_eq!(get("DREAMVM_PROJECT_LOCKED"), Some(OsString::from("1")));
        assert_eq!(
            get("DREAMVM_MANIFEST"),
            Some(tmp.path().join("dreamvm.toml").into_os_string())
        );
        assert_eq!(get("DREAMVM_CONFIG"), None);
        if std::env::var_os("DREAMVM_BEAM_LIB_DIRS").is_none() {
            assert_eq!(
                get("DREAMVM_BEAM_LIB_DIRS"),
                Some(tmp.path().join("beam/_build/test/lib").into_os_string())
            );
        }
    }

    #[test]
    fn child_env_preserves_profile_local_precedence_and_explicit_config_overlay() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = tmp.path().join("dreamvm.toml");
        let local = tmp.path().join("dreamvm.local.toml");
        let overlay = tmp.path().join("ops_overlay.toml");
        write(
            &manifest,
            "[project]\nname = \"app\"\nruntime = \"otp\"\n\n\
             [logging]\nlevel = \"info\"\n\n\
             [vm]\nschedulers = 2\nasync_threads = 2\n\n\
             [profiles.dev]\nlogging = { level = \"debug\" }\n",
        );
        write(&local, "[vm]\nasync_threads = 6\n");
        write(&overlay, "[vm]\nschedulers = 9\n");

        // Without an explicit `--config` overlay, `child_env` exports `DREAMVM_MANIFEST`
        // (Rung 7) and omits `DREAMVM_CONFIG`, so child VMs keep `[profiles.dev]` (Rung 6)
        // and `dreamvm.local.toml` (Rung 4) ahead of base `dreamvm.toml` (Rung 7).
        let project_plain = Project::discover_in(
            tmp.path(),
            Some(&manifest),
            None,
            Some("dev"),
            false,
            SubcommandKind::Run,
        )
        .unwrap()
        .unwrap();
        let plain_env = project_plain.child_env("dev", None);
        let plain_map: std::collections::HashMap<String, OsString> =
            plain_env.into_iter().collect();
        assert_eq!(
            plain_map.get("DREAMVM_MANIFEST"),
            Some(&manifest.clone().into_os_string())
        );
        assert!(!plain_map.contains_key("DREAMVM_CONFIG"));

        let child_env_plain =
            UnifiedEnvOverrides::from_lookup(|k| plain_map.get(k).cloned()).unwrap();
        let child_loaded_plain = load_and_resolve_unified(
            tmp.path(),
            ManifestSearch::StartDirOnly,
            SubcommandKind::Run,
            &UnifiedCliOverrides::default(),
            &child_env_plain,
        )
        .unwrap();
        assert_eq!(child_loaded_plain.resolved.effective.log_level, "debug");
        assert_eq!(child_loaded_plain.resolved.effective.async_threads, 6);
        assert_eq!(child_loaded_plain.resolved.effective.schedulers, Some(2));

        // With an explicit `--config` overlay, `child_env` exports BOTH `DREAMVM_MANIFEST`
        // and `DREAMVM_CONFIG`, preserving the Rung 3 overlay alongside Rung 4/6/7 layers.
        let project_with_overlay = Project::discover_in(
            tmp.path(),
            Some(&manifest),
            Some(&overlay),
            Some("dev"),
            false,
            SubcommandKind::Run,
        )
        .unwrap()
        .unwrap();
        let overlay_env = project_with_overlay.child_env("dev", None);
        let overlay_map: std::collections::HashMap<String, OsString> =
            overlay_env.into_iter().collect();
        assert_eq!(
            overlay_map.get("DREAMVM_MANIFEST"),
            Some(&manifest.clone().into_os_string())
        );
        assert_eq!(
            overlay_map.get("DREAMVM_CONFIG"),
            Some(&overlay.clone().into_os_string())
        );

        let child_env_overlay =
            UnifiedEnvOverrides::from_lookup(|k| overlay_map.get(k).cloned()).unwrap();
        let child_loaded_overlay = load_and_resolve_unified(
            tmp.path(),
            ManifestSearch::StartDirOnly,
            SubcommandKind::Run,
            &UnifiedCliOverrides::default(),
            &child_env_overlay,
        )
        .unwrap();
        assert_eq!(child_loaded_overlay.resolved.effective.log_level, "debug");
        assert_eq!(child_loaded_overlay.resolved.effective.async_threads, 6);
        assert_eq!(child_loaded_overlay.resolved.effective.schedulers, Some(9));
    }

    #[test]
    fn a_named_manifest_that_is_missing_fails_loudly() {
        let tmp = tempfile::tempdir().unwrap();
        let error = Project::discover(
            Some(&tmp.path().join("missing.toml")),
            None,
            None,
            false,
            SubcommandKind::Run,
        )
        .err()
        .expect("missing manifest is an error");
        assert!(error.contains("missing.toml"), "{error}");
    }

    #[test]
    fn cargo_target_dir_follows_the_cargo_config_target_dir() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("Cargo.toml"),
            "[package]\nname = \"svc\"\nversion = \"0.1.0\"\n",
        );
        write(&tmp.path().join("src/lib.rs"), "\n");
        write(
            &tmp.path().join(".cargo/config.toml"),
            "[build]\ntarget-dir = \"shared-target\"\n",
        );
        let expected = match std::env::var_os("CARGO_TARGET_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => tmp.path().join("shared-target"),
        };
        assert_eq!(cargo_target_dir(tmp.path()), Ok(expected));
    }

    #[test]
    fn cargo_target_dir_without_a_manifest_stays_in_the_project_build_dir() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            cargo_target_dir(tmp.path()),
            Ok(tmp.path().join("_build/dream-dev-target"))
        );
    }

    #[test]
    fn companion_aflags_precede_the_users_and_escape_their_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let ebin = tmp.path().join("companion ebin");
        write(&ebin.join("fast_bif.beam"), "");
        let aflags = join_aflags(&companion_erl_aflags(&ebin), Some("-extra user_arg".into()));
        let aflags = aflags.to_string_lossy();
        let escaped_ebin = ebin.display().to_string().replace(' ', "\\ ");
        assert_eq!(
            aflags,
            format!(
                "-pa {escaped_ebin} -eval code:ensure_modules_loaded([\\'fast_bif\\']). -extra user_arg"
            )
        );
    }

    #[test]
    fn a_nested_rust_manifest_selects_its_own_cargo_configuration() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("dreamvm.toml"),
            "[project]\nname = \"app\"\nruntime = \"otp\"\n\n[rust]\nmanifest = \"nested/Cargo.toml\"\n",
        );
        write(
            &tmp.path().join("nested/Cargo.toml"),
            "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n",
        );
        write(&tmp.path().join("nested/src/lib.rs"), "\n");
        write(
            &tmp.path().join("nested/.cargo/config.toml"),
            "[build]\ntarget-dir = \"nested-target\"\n",
        );
        let project = load(tmp.path());
        assert_eq!(project.cargo_dir(), tmp.path().join("nested"));
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            assert_eq!(
                cargo_target_dir(&project.cargo_dir()),
                Ok(tmp.path().join("nested/nested-target"))
            );
        }
    }

    #[test]
    fn a_cargo_metadata_failure_is_reported_rather_than_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("Cargo.toml"), "[package\n");
        let error = cargo_target_dir(tmp.path()).expect_err("a broken manifest is an error");
        assert!(error.contains("Cargo.toml"), "{error}");
    }
}
