//! BEAM-language build project adapters.
//!
//! Adapters compile and normalize project output into ordinary OTP application
//! trees. The parent build command passes those trees to the canonical packer,
//! which owns archive validation, limits, hashing, and encoding.
//!
//! This module orchestrates the producers. `exec` runs producer commands under
//! a deadline with bounded output capture, `supervisor` is the re-executed
//! process-group owner, `tools` resolves and caches the pinned producer tools,
//! and `applications` discovers and normalizes the application graph.

use std::path::{Path, PathBuf};

use super::{
    ApplicationSection, BeamProjectSection, BuildError, GleamProjectSection, MixProjectSection,
    Rebar3ProjectSection, hex_digest, read_bounded_file, sha256_hex,
};

mod applications;
mod exec;
mod supervisor;
mod tools;

pub(super) use applications::reject_unsupported_native_assets;
use applications::{
    discover_application_graph, discover_mix_applications, mix_project_has_dependencies,
};
use exec::{ProducerCommand, render_command, run_producer_command};
pub(super) use supervisor::maybe_run_internal_producer_supervisor;
use tools::{GLEAM_TOOL, REBAR3_TOOL, ResolvedMixTool, resolve_external_tool, resolve_mix_tool};

const PRODUCER_PACKAGE_CACHE_ENV: &str = "DREAMVM_BUILD_PACKAGE_CACHE";

/// Optional package-object cache shared by all producers in one build.
///
/// This deliberately does not replace Mix, rebar3, or Gleam's package
/// managers. It gives each one a stable, application-independent location for
/// downloaded package objects instead of requiring the user's default cache.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProducerPackageCache {
    root: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProducerPackageManager {
    Mix,
    Rebar3,
    Gleam,
}

impl ProducerPackageCache {
    fn configured(override_path: Option<&Path>) -> Result<Option<Self>, BuildError> {
        let environment = std::env::var_os(PRODUCER_PACKAGE_CACHE_ENV);
        let Some(root) = select_producer_package_cache(override_path, environment.as_deref())
            .map_err(BuildError::BadProducer)?
        else {
            return Ok(None);
        };
        std::fs::create_dir_all(&root).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create package cache {}: {error}",
                root.display()
            ))
        })?;
        Ok(Some(Self { root }))
    }

    fn apply(&self, command: &mut ProducerCommand, manager: ProducerPackageManager) {
        let (name, value) = match manager {
            ProducerPackageManager::Mix => ("HEX_HOME", self.root.join("hex")),
            ProducerPackageManager::Rebar3 => ("REBAR_CACHE_DIR", self.root.join("rebar3")),
            // Gleam derives `<XDG_CACHE_HOME>/gleam/hex/hexpm/packages`.
            ProducerPackageManager::Gleam => ("XDG_CACHE_HOME", self.root.clone()),
        };
        command.env.insert(name.into(), value.into_os_string());
    }
}

fn select_producer_package_cache(
    override_path: Option<&Path>,
    environment: Option<&std::ffi::OsStr>,
) -> Result<Option<PathBuf>, String> {
    let configured = override_path.map(Path::as_os_str).or(environment);
    let Some(configured) = configured else {
        return Ok(None);
    };
    if configured.is_empty() {
        return Err(format!("{PRODUCER_PACKAGE_CACHE_ENV} must not be empty"));
    }
    std::path::absolute(configured).map(Some).map_err(|error| {
        format!(
            "cannot resolve package cache {}: {error}",
            Path::new(configured).display()
        )
    })
}

/// Keeps DREAM's standard language-tool names available to external producers.
///
/// rebar3 is an escript and Gleam starts `escript` while compiling Erlang
/// targets. Their selected executables are build-host inputs, but those
/// recursive Erlang commands can run through the distribution executable
/// which is already performing assembly.
struct ProducerToolEnvironment {
    _guard: dreamvm_host_runtime::ChildCommandGuard,
    host_path: std::ffi::OsString,
    path: std::ffi::OsString,
}

impl ProducerToolEnvironment {
    fn install() -> Result<Self, BuildError> {
        // Producer selection belongs to the host build environment. Preserve
        // its PATH explicitly, including Windows' case-insensitive `Path`
        // spelling, before the runtime child-command policy adds DREAM's
        // recursive language-tool entries.
        let host_path = std::env::var_os("PATH").unwrap_or_default();
        let environment = dreamvm_resources::env_store::EnvStore::from_pairs([(
            std::ffi::OsString::from("PATH"),
            host_path.clone(),
        )]);
        let guard = dreamvm_host_runtime::install_child_commands(
            &environment,
            &dreamvm_host_runtime::ChildCommandPolicy::current_executable(),
            false,
        )
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot prepare DREAM's Erlang tools for BEAM project producers: {error}"
            ))
        })?
        .expect("the standard DREAM child-command policy is not empty");
        let path = environment
            .get("PATH")
            .expect("installing child commands always supplies PATH");
        Ok(Self {
            _guard: guard,
            host_path,
            path,
        })
    }
}

/// Per-producer paths for mutable Mix output.
///
/// Mix still owns dependency resolution and may read its configured package
/// caches, but project-local `_build` and `deps` trees are never build inputs.
struct MixProducerWorkspace {
    _root: tempfile::TempDir,
    build_path: PathBuf,
    deps_path: PathBuf,
}

impl MixProducerWorkspace {
    fn create_beside(normalized_root: &Path) -> Result<Self, BuildError> {
        let parent = normalized_root.parent().unwrap_or(normalized_root);
        let root = tempfile::Builder::new()
            .prefix(".dreamvm-mix-")
            .tempdir_in(parent)
            .map_err(|error| {
                BuildError::BadProducer(format!(
                    "cannot create an isolated Mix workspace in {}: {error}",
                    parent.display()
                ))
            })?;
        let absolute_root = std::path::absolute(root.path()).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot resolve isolated Mix workspace {}: {error}",
                root.path().display()
            ))
        })?;
        let build_path = absolute_root.join("build/prod");
        let deps_path = absolute_root.join("deps");
        std::fs::create_dir_all(&build_path).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create isolated Mix build path {}: {error}",
                build_path.display()
            ))
        })?;
        std::fs::create_dir_all(&deps_path).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create isolated Mix dependency path {}: {error}",
                deps_path.display()
            ))
        })?;
        Ok(Self {
            _root: root,
            build_path,
            deps_path,
        })
    }
}

pub(super) struct ProducedApplications {
    applications: Vec<ApplicationSection>,
    _normalized_roots: Option<tempfile::TempDir>,
}

impl ProducedApplications {
    pub(super) fn applications(&self) -> &[ApplicationSection] {
        &self.applications
    }
}

/// Run every producer. `companion_ebin` holds the companion stubs and the
/// LiveView adapter, which Mix compiles against (loaded through `ERL_AFLAGS`,
/// since Mix prunes code paths outside the project's dependencies).
pub(super) fn produce(
    projects: &[BeamProjectSection],
    manifest_dir: &Path,
    build_workspace: &Path,
    package_cache_override: Option<&Path>,
    companion_ebin: Option<&Path>,
) -> Result<ProducedApplications, BuildError> {
    let tool_environment = (!projects.is_empty())
        .then(ProducerToolEnvironment::install)
        .transpose()?;
    let normalized_roots = (!projects.is_empty())
        .then(|| {
            tempfile::Builder::new()
                .prefix(".dreamvm-applications-")
                .tempdir_in(build_workspace)
        })
        .transpose()
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create normalized application roots in {}: {error}",
                build_workspace.display()
            ))
        })?;
    let package_cache = (!projects.is_empty())
        .then(|| ProducerPackageCache::configured(package_cache_override))
        .transpose()?
        .flatten();
    let mut applications = Vec::new();
    for (index, producer) in projects.iter().enumerate() {
        let producer_path = tool_environment
            .as_ref()
            .expect("non-empty producer list has a tool environment")
            .path
            .as_os_str();
        let host_path = tool_environment
            .as_ref()
            .expect("non-empty producer list has a tool environment")
            .host_path
            .as_os_str();
        let staging = normalized_roots
            .as_ref()
            .expect("non-empty producer list has staging")
            .path()
            .join(index.to_string());
        match producer {
            BeamProjectSection::Mix(producer) => {
                applications.extend(run_mix_producer(
                    producer,
                    manifest_dir,
                    &staging,
                    host_path,
                    producer_path,
                    package_cache.as_ref(),
                    companion_ebin,
                )?);
            }
            BeamProjectSection::Rebar3(producer) => {
                applications.extend(run_rebar3_producer(
                    producer,
                    manifest_dir,
                    &staging,
                    host_path,
                    producer_path,
                    package_cache.as_ref(),
                )?);
            }
            BeamProjectSection::Gleam(producer) => {
                applications.extend(run_gleam_producer(
                    producer,
                    manifest_dir,
                    &staging,
                    host_path,
                    producer_path,
                    package_cache.as_ref(),
                )?);
            }
        }
    }
    Ok(ProducedApplications {
        applications,
        _normalized_roots: normalized_roots,
    })
}

fn run_rebar3_producer(
    producer: &Rebar3ProjectSection,
    manifest_dir: &Path,
    normalized_root: &Path,
    host_path: &std::ffi::OsStr,
    producer_path: &std::ffi::OsStr,
    package_cache: Option<&ProducerPackageCache>,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let project = resolve_project(manifest_dir, &producer.project, "rebar3", "rebar.config")?;
    let tool = resolve_external_tool(
        manifest_dir,
        producer.tool.as_deref(),
        host_path,
        producer_path,
        &REBAR3_TOOL,
    )?;
    let lock_path = project.join("rebar.lock");
    let lock_before = read_lock(&lock_path, "rebar3")?;
    let command = ProducerCommand::rebar3(tool, &project, &producer.profile)
        .with_package_cache(package_cache, ProducerPackageManager::Rebar3)
        .with_path(producer_path);
    let result = run_producer_command(&command, producer.timeout_seconds);
    ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "rebar3", result)?;

    discover_application_graph(
        &project.join("_build").join(&producer.profile).join("lib"),
        normalized_root,
        "rebar3",
        rebar3_bookkeeping,
        false,
    )
}

/// rebar3 keeps its own bookkeeping directory beside the applications in `_build/<profile>/lib`.
fn rebar3_bookkeeping(name: &str, kind: &std::fs::FileType) -> bool {
    name == ".rebar3" && kind.is_dir()
}

/// Gleam's exporter writes its entrypoint scripts as files beside the applications.
fn gleam_bookkeeping(name: &str, kind: &std::fs::FileType) -> bool {
    kind.is_file() && matches!(name, "entrypoint.sh" | "entrypoint.ps1")
}

fn run_gleam_producer(
    producer: &GleamProjectSection,
    manifest_dir: &Path,
    normalized_root: &Path,
    host_path: &std::ffi::OsStr,
    producer_path: &std::ffi::OsStr,
    package_cache: Option<&ProducerPackageCache>,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let project = resolve_project(manifest_dir, &producer.project, "Gleam", "gleam.toml")?;
    let tool = resolve_external_tool(
        manifest_dir,
        producer.tool.as_deref(),
        host_path,
        producer_path,
        &GLEAM_TOOL,
    )?;
    let lock_path = project.join("manifest.toml");
    let lock_before = read_lock(&lock_path, "Gleam")?;
    if lock_before.is_none() {
        let recovery = render_command(&tool, &["deps".into(), "download".into()]);
        return Err(BuildError::BadProducer(format!(
            "Gleam project {} has no {}; run `{recovery}`, review the manifest, and rebuild",
            project.display(),
            lock_path.display()
        )));
    }
    let command = ProducerCommand::gleam(tool, &project)
        .with_package_cache(package_cache, ProducerPackageManager::Gleam)
        .with_path(producer_path);
    let result = run_producer_command(&command, producer.timeout_seconds);
    ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "Gleam", result)?;

    discover_application_graph(
        &project.join("build/erlang-shipment"),
        normalized_root,
        "Gleam",
        gleam_bookkeeping,
        false,
    )
}

fn run_mix_producer(
    producer: &MixProjectSection,
    manifest_dir: &Path,
    normalized_root: &Path,
    host_path: &std::ffi::OsStr,
    producer_path: &std::ffi::OsStr,
    package_cache: Option<&ProducerPackageCache>,
    companion_ebin: Option<&Path>,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let project = resolve_project(manifest_dir, &producer.project, "Mix", "mix.exs")?;
    let tool = resolve_mix_tool(manifest_dir, producer.tool.as_deref(), host_path)?;
    let workspace = MixProducerWorkspace::create_beside(normalized_root)?;
    let lock_path = project.join("mix.lock");
    let lock_before = read_lock(&lock_path, "Mix")?;
    let inspection = mix_project_has_dependencies(
        &tool,
        &project,
        &workspace,
        producer.timeout_seconds,
        producer_path,
        package_cache,
    );
    let has_dependencies =
        ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "Mix", inspection)?;
    if lock_before.is_none() && has_dependencies {
        let recovery = tool.invocation(&["deps.get"]);
        return Err(BuildError::BadProducer(format!(
            "Mix project {} declares dependencies but has no {}; run `{recovery}`, review the resulting lock, and rebuild",
            project.display(),
            lock_path.display()
        )));
    }

    if has_dependencies {
        let deps =
            ProducerCommand::mix(&tool, &project, &workspace, &["deps.get", "--check-locked"])
                .with_package_cache(package_cache, ProducerPackageManager::Mix)
                .with_path(producer_path);
        let deps_result = run_producer_command(&deps, producer.timeout_seconds);
        ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "Mix", deps_result)?;
    }

    let mut compile = ProducerCommand::mix(&tool, &project, &workspace, &["compile"])
        .with_package_cache(package_cache, ProducerPackageManager::Mix)
        .with_path(producer_path);
    if let Some(ebin) = companion_ebin {
        let generated = crate::project::companion_erl_aflags(ebin);
        let aflags = crate::project::join_aflags(&generated, crate::mix_cmd::user_aflags());
        compile = compile.with_env("ERL_AFLAGS", aflags);
    }
    let compile_result = run_producer_command(&compile, producer.timeout_seconds);
    ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "Mix", compile_result)?;

    discover_mix_applications(&workspace.build_path, normalized_root)
}

fn resolve_manifest_path(manifest_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

fn resolve_project(
    manifest_dir: &Path,
    configured: &Path,
    label: &str,
    marker: &str,
) -> Result<PathBuf, BuildError> {
    let project = resolve_manifest_path(manifest_dir, configured);
    let project = std::fs::canonicalize(&project).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot resolve {label} project {}: {error}",
            project.display()
        ))
    })?;
    let marker_path = project.join(marker);
    match std::fs::metadata(&marker_path) {
        Ok(metadata) if metadata.is_file() => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(BuildError::BadProducer(format!(
                "{label} project {} has no {marker}",
                project.display()
            )));
        }
        Err(error) => {
            return Err(BuildError::BadProducer(format!(
                "cannot inspect the {marker} of {label} project {}: {error}",
                project.display()
            )));
        }
        Ok(_) => {
            return Err(BuildError::BadProducer(format!(
                "{label} project {} has no {marker}",
                project.display()
            )));
        }
    }
    Ok(project)
}

/// The largest lock snapshot a producer check will read, in bytes. Real
/// `mix.lock`, `rebar.lock`, and Gleam `manifest.toml` files are far smaller;
/// the bound keeps a pathological lock from being slurped once as the baseline
/// and again on every re-read.
const PRODUCER_LOCK_SNAPSHOT_LIMIT_BYTES: u64 = 16 * 1024 * 1024;

fn read_optional_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match read_bounded_file(
        path,
        PRODUCER_LOCK_SNAPSHOT_LIMIT_BYTES,
        "lock snapshot limit",
    ) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_lock(path: &Path, label: &str) -> Result<Option<Vec<u8>>, BuildError> {
    read_optional_file(path).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot read {label} lock {}: {error}",
            path.display()
        ))
    })
}

/// Pass `producer_result` through once `path` is confirmed unchanged from
/// `before`; a moved or unreadable lock is reported alongside any producer failure.
fn ensure_lock_unchanged<T>(
    path: &Path,
    before: Option<&[u8]>,
    label: &str,
    producer_result: Result<T, BuildError>,
) -> Result<T, BuildError> {
    // A failed re-read is combined with the producer outcome exactly like a
    // changed lock: the captured command output stays the primary diagnostic.
    let after = match read_optional_file(path) {
        Ok(after) => after,
        Err(error) => {
            let reread =
                BuildError::BadProducer(format!("cannot re-read {}: {error}", path.display()));
            return match producer_result {
                Err(producer_error) => Err(BuildError::BadProducer(format!(
                    "{producer_error}\nwhile the command above ran, {reread}"
                ))),
                Ok(_) => Err(reread),
            };
        }
    };
    if after.as_deref() == before {
        return producer_result;
    }
    let lock_changed = format!(
        "{label} changed {}; review or restore the lock, then rebuild",
        path.display(),
    );
    match producer_result {
        // The captured producer failure (with its command output) explains why
        // the lock moved, so it stays the primary diagnostic.
        Err(producer_error) => Err(BuildError::BadProducer(format!(
            "{producer_error}\nwhile the command above ran, the {lock_changed}"
        ))),
        Ok(_) => Err(BuildError::BadProducer(lock_changed)),
    }
}

#[cfg(test)]
mod tests;
