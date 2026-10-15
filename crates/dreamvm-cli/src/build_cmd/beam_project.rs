//! BEAM-language build project adapters.
//!
//! Adapters compile and normalize project output into ordinary OTP application
//! trees. The parent build command passes those trees to the canonical packer,
//! which owns archive validation, limits, hashing, and encoding.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::{
    ApplicationSection, BeamProjectSection, BuildError, GleamProjectSection, MixProjectSection,
    Rebar3ProjectSection, read_bounded_file,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProducerCommand {
    program: PathBuf,
    args: Vec<std::ffi::OsString>,
    current_dir: PathBuf,
    env: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    env_remove: Vec<std::ffi::OsString>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedMixTool {
    program: PathBuf,
    prefix_args: Vec<std::ffi::OsString>,
}

impl ResolvedMixTool {
    fn invocation(&self, args: &[&str]) -> String {
        let mut invocation_args = self.prefix_args.clone();
        invocation_args.extend(args.iter().map(std::ffi::OsString::from));
        render_command(&self.program, &invocation_args)
    }
}

const PRODUCER_PACKAGE_CACHE_ENV: &str = "DREAM_BUILD_PACKAGE_CACHE";

#[cfg(unix)]
const PRODUCER_SUPERVISOR_ENV: &str = "DREAMVM_INTERNAL_PRODUCER_SUPERVISOR";
#[cfg(unix)]
const PRODUCER_STATUS_PATH_ENV: &str = "DREAMVM_INTERNAL_PRODUCER_STATUS_PATH";
#[cfg(unix)]
const PRODUCER_PID_PATH_ENV: &str = "DREAMVM_INTERNAL_PRODUCER_PID_PATH";

/// Enter the private producer-supervisor mode used by `dreamvm build`.
///
/// The supervisor is the same executable rather than a second installed
/// helper, which keeps generated DREAM applications self-contained. Its stdin
/// is a liveness pipe held by the build process. If that process disappears,
/// EOF wakes a watcher which stops the producer's isolated process group.
#[cfg(unix)]
pub(super) fn maybe_run_internal_producer_supervisor() -> Option<std::process::ExitCode> {
    (std::env::var_os(PRODUCER_SUPERVISOR_ENV).as_deref() == Some(std::ffi::OsStr::new("1")))
        .then(run_internal_producer_supervisor)
}

#[cfg(not(unix))]
pub(super) fn maybe_run_internal_producer_supervisor() -> Option<std::process::ExitCode> {
    None
}

#[cfg(unix)]
fn run_internal_producer_supervisor() -> std::process::ExitCode {
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let mut arguments = std::env::args_os().skip(1);
    let Some(program) = arguments.next() else {
        eprintln!("dreamvm build: internal producer supervisor received no program");
        return std::process::ExitCode::from(126);
    };
    let Some(status_path) = std::env::var_os(PRODUCER_STATUS_PATH_ENV).map(PathBuf::from) else {
        eprintln!("dreamvm build: internal producer supervisor received no status path");
        return std::process::ExitCode::from(126);
    };
    let Some(pid_path) = std::env::var_os(PRODUCER_PID_PATH_ENV).map(PathBuf::from) else {
        eprintln!("dreamvm build: internal producer supervisor received no pid path");
        return std::process::ExitCode::from(126);
    };

    let mut command = std::process::Command::new(&program);
    command
        .args(arguments)
        .env_remove(PRODUCER_SUPERVISOR_ENV)
        .env_remove(PRODUCER_STATUS_PATH_ENV)
        .env_remove(PRODUCER_PID_PATH_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .process_group(0);
    let mut producer = match command.spawn() {
        Ok(producer) => producer,
        Err(error) => {
            eprintln!(
                "dreamvm build: cannot start producer {}: {error}",
                Path::new(&program).display()
            );
            return std::process::ExitCode::from(126);
        }
    };
    let producer_group = rustix::process::Pid::from_child(&producer);

    // Start the liveness watcher before doing any fallible bookkeeping. Once
    // the producer exists, every return path must leave something able to stop
    // its group if the parent build process has gone away.
    let cancelled = Arc::new(AtomicBool::new(false));
    let watcher_cancelled = Arc::clone(&cancelled);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut byte = [0_u8; 1];
        loop {
            match stdin.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        watcher_cancelled.store(true, Ordering::Release);
        let _ = rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);
    });

    if let Err(error) = std::fs::write(&pid_path, producer.id().to_string()) {
        eprintln!(
            "dreamvm build: internal producer supervisor cannot publish {}: {error}",
            pid_path.display()
        );
        let _ = rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);
        let _ = producer.wait();
        return std::process::ExitCode::from(126);
    }

    let status = match producer.wait() {
        Ok(status) => status,
        Err(error) => {
            eprintln!(
                "dreamvm build: cannot wait for producer {}: {error}",
                Path::new(&program).display()
            );
            let _ =
                rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);
            return std::process::ExitCode::from(126);
        }
    };

    // A producer that leaves helpers behind does not own them past the command
    // boundary. This also closes inherited stdout/stderr writers before the
    // parent joins its capture threads.
    let _ = rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);

    if cancelled.load(Ordering::Acquire) {
        if let Some(directory) = status_path.parent() {
            let _ = std::fs::remove_dir_all(directory);
        }
        return std::process::ExitCode::from(1);
    }

    let exit_code = status
        .code()
        .map(|code| code.clamp(0, u8::MAX as i32) as u8)
        .unwrap_or_else(|| {
            status
                .signal()
                .map(|signal| 128_u8.saturating_add(signal as u8))
                .unwrap_or(1)
        });
    if let Err(error) = std::fs::write(&status_path, status.into_raw().to_string()) {
        eprintln!(
            "dreamvm build: internal producer supervisor cannot publish {}: {error}",
            status_path.display()
        );
        return std::process::ExitCode::from(126);
    }
    std::process::ExitCode::from(exit_code)
}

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

const PRODUCER_OUTPUT_LIMIT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
struct ProducerExecution {
    timeout: Duration,
    output_limit: usize,
}

impl ProducerExecution {
    fn new(timeout: Duration, output_limit: usize) -> Self {
        Self {
            timeout,
            output_limit,
        }
    }

    fn from_timeout_seconds(timeout_seconds: u64) -> Self {
        Self::new(
            Duration::from_secs(timeout_seconds),
            PRODUCER_OUTPUT_LIMIT_BYTES,
        )
    }
}

#[derive(Debug)]
struct ProducerOutput {
    status: ExitStatus,
    stdout: CapturedStream,
    stderr: CapturedStream,
}

#[cfg(unix)]
struct ProducerStatusChannel {
    _directory: tempfile::TempDir,
    status_path: PathBuf,
    pid_path: PathBuf,
}

struct SpawnedProducer {
    child: std::process::Child,
    #[cfg(unix)]
    process_group: rustix::process::Pid,
    #[cfg(unix)]
    liveness: Option<std::process::ChildStdin>,
    #[cfg(unix)]
    status_channel: Option<ProducerStatusChannel>,
}

impl SpawnedProducer {
    fn reported_status(&self, supervisor_status: ExitStatus) -> Result<ExitStatus, BuildError> {
        #[cfg(unix)]
        if let Some(channel) = &self.status_channel {
            use std::os::unix::process::ExitStatusExt as _;

            let raw = match std::fs::read_to_string(&channel.status_path) {
                Ok(raw) => raw,
                // A supervisor which could not start or wait for the real
                // producer has no child status to publish. Its own status and
                // captured diagnostic are authoritative in that case.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(supervisor_status);
                }
                Err(error) => {
                    return Err(BuildError::BadProducer(format!(
                        "cannot read the producer status from {}: {error}",
                        channel.status_path.display()
                    )));
                }
            };
            let raw = raw.trim().parse::<i32>().map_err(|error| {
                BuildError::BadProducer(format!(
                    "the producer supervisor wrote an invalid status to {}: {error}",
                    channel.status_path.display()
                ))
            })?;
            return Ok(ExitStatus::from_raw(raw));
        }

        Ok(supervisor_status)
    }
}

#[derive(Debug)]
struct CapturedStream {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_limit: usize,
    tail_limit: usize,
    total_bytes: u64,
}

impl CapturedStream {
    fn new(limit: usize) -> Self {
        let head_limit = limit / 2;
        Self {
            head: Vec::with_capacity(head_limit),
            tail: VecDeque::with_capacity(limit - head_limit),
            head_limit,
            tail_limit: limit - head_limit,
            total_bytes: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(bytes.len() as u64);
        let head_bytes = (self.head_limit - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..head_bytes]);
        if self.tail_limit == 0 {
            return;
        }
        for byte in &bytes[head_bytes..] {
            if self.tail.len() == self.tail_limit {
                self.tail.pop_front();
            }
            self.tail.push_back(*byte);
        }
    }

    fn retained_len(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    fn omitted_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.retained_len() as u64)
    }

    fn rendered(&self, stream: &str) -> Vec<u8> {
        let omitted = self.omitted_bytes();
        let mut rendered = Vec::with_capacity(self.retained_len() + 160);
        rendered.extend_from_slice(&self.head);
        if omitted > 0 {
            rendered.extend_from_slice(
                format!(
                    "\n[... {stream} truncated: {omitted} bytes omitted; {}-byte capture limit keeps the beginning and end ...]\n",
                    self.head_limit + self.tail_limit
                )
                .as_bytes(),
            );
        }
        rendered.extend(self.tail.iter().copied());
        rendered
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

impl ProducerCommand {
    fn mix(
        tool: &ResolvedMixTool,
        project: &Path,
        workspace: &MixProducerWorkspace,
        args: &[&str],
    ) -> Self {
        let mut command_args = tool.prefix_args.clone();
        command_args.extend(args.iter().map(std::ffi::OsString::from));
        Self {
            program: tool.program.clone(),
            args: command_args,
            current_dir: project.to_path_buf(),
            env: [
                (
                    std::ffi::OsString::from("MIX_ENV"),
                    std::ffi::OsString::from("prod"),
                ),
                (
                    std::ffi::OsString::from("MIX_BUILD_PATH"),
                    workspace.build_path.as_os_str().to_owned(),
                ),
                (
                    std::ffi::OsString::from("MIX_DEPS_PATH"),
                    workspace.deps_path.as_os_str().to_owned(),
                ),
            ]
            .into_iter()
            .collect(),
            env_remove: vec![std::ffi::OsString::from("MIX_BUILD_ROOT")],
        }
    }

    fn rebar3(program: PathBuf, project: &Path, profile: &str) -> Self {
        let args = if profile == "default" {
            ["compile"].into_iter().map(Into::into).collect()
        } else {
            ["as", profile, "compile"]
                .into_iter()
                .map(Into::into)
                .collect()
        };
        Self {
            program,
            args,
            current_dir: project.to_path_buf(),
            env: Default::default(),
            env_remove: vec![std::ffi::OsString::from("REBAR_BASE_DIR")],
        }
    }

    fn gleam(program: PathBuf, project: &Path) -> Self {
        Self {
            program,
            args: ["export", "erlang-shipment"]
                .into_iter()
                .map(Into::into)
                .collect(),
            current_dir: project.to_path_buf(),
            env: Default::default(),
            env_remove: Vec::new(),
        }
    }

    fn with_path(mut self, path: &std::ffi::OsStr) -> Self {
        self.env.insert("PATH".into(), path.to_owned());
        self
    }

    fn with_package_cache(
        mut self,
        cache: Option<&ProducerPackageCache>,
        manager: ProducerPackageManager,
    ) -> Self {
        if let Some(cache) = cache {
            cache.apply(&mut self, manager);
        }
        self
    }

    fn label(&self) -> String {
        render_command(&self.program, &self.args)
    }
}

fn render_command(program: &Path, args: &[std::ffi::OsString]) -> String {
    let args = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    if args.is_empty() {
        program.display().to_string()
    } else {
        format!("{} {args}", program.display())
    }
}

pub(super) fn produce(
    projects: &[BeamProjectSection],
    manifest_dir: &Path,
    build_workspace: &Path,
    package_cache_override: Option<&Path>,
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
    ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "rebar3")?;
    result?;

    discover_application_graph(
        &project.join("_build").join(&producer.profile).join("lib"),
        normalized_root,
        "rebar3",
        |name| name == ".rebar3",
        false,
    )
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
    ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "Gleam")?;
    result?;

    discover_application_graph(
        &project.join("build/erlang-shipment"),
        normalized_root,
        "Gleam",
        |name| matches!(name, "entrypoint.sh" | "entrypoint.ps1"),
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
) -> Result<Vec<ApplicationSection>, BuildError> {
    let project = resolve_project(manifest_dir, &producer.project, "Mix", "mix.exs")?;
    let tool = resolve_mix_tool(manifest_dir, producer.tool.as_deref(), host_path)?;
    let workspace = MixProducerWorkspace::create_beside(normalized_root)?;
    let lock_path = project.join("mix.lock");
    let lock_before = read_lock(&lock_path, "Mix")?;
    let has_dependencies = mix_project_has_dependencies(
        &tool,
        &project,
        &workspace,
        producer.timeout_seconds,
        producer_path,
        package_cache,
    )?;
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
        ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "Mix")?;
        deps_result?;
    }

    let compile = ProducerCommand::mix(&tool, &project, &workspace, &["compile"])
        .with_package_cache(package_cache, ProducerPackageManager::Mix)
        .with_path(producer_path);
    let compile_result = run_producer_command(&compile, producer.timeout_seconds);
    ensure_lock_unchanged(&lock_path, lock_before.as_deref(), "Mix")?;
    compile_result?;

    discover_mix_applications(&workspace.build_path, normalized_root)
}

fn resolve_manifest_path(manifest_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

fn resolve_tool(
    manifest_dir: &Path,
    tool: &Path,
    host_path: &std::ffi::OsStr,
    label: &str,
) -> Result<PathBuf, BuildError> {
    if tool.is_absolute() {
        return Ok(tool.to_path_buf());
    }
    if tool.components().count() > 1 {
        return Ok(manifest_dir.join(tool));
    }
    resolve_bare_tool(tool, host_path).ok_or_else(|| {
        BuildError::BadProducer(format!(
            "cannot find configured {label} tool {:?} on the build-host PATH; install it or set `tool` to an executable path",
            tool.as_os_str()
        ))
    })
}

const PRODUCER_TOOL_CACHE_ENV: &str = "DREAM_BUILD_TOOL_CACHE";
static CACHE_WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
struct PinnedTool {
    name: &'static str,
    label: &'static str,
    pin_key: &'static str,
    version_args: &'static [&'static str],
    version_prefix: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemotePayload {
    Executable,
    TarGz,
    Zip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteToolArtifact {
    url: String,
    sha256: &'static str,
    payload: RemotePayload,
}

const MAX_REMOTE_TOOL_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
const MAX_REMOTE_TOOL_EXECUTABLE_BYTES: u64 = 64 * 1024 * 1024;

const REBAR3_TOOL: PinnedTool = PinnedTool {
    name: "rebar3",
    label: "rebar3",
    pin_key: "rebar",
    version_args: &["version"],
    version_prefix: "rebar ",
};

const GLEAM_TOOL: PinnedTool = PinnedTool {
    name: "gleam",
    label: "Gleam",
    pin_key: "gleam",
    version_args: &["--version"],
    version_prefix: "gleam ",
};

fn resolve_external_tool(
    manifest_dir: &Path,
    configured: Option<&Path>,
    host_path: &std::ffi::OsStr,
    producer_path: &std::ffi::OsStr,
    tool: &PinnedTool,
) -> Result<PathBuf, BuildError> {
    if let Some(configured) = configured {
        return resolve_tool(manifest_dir, configured, host_path, tool.label);
    }

    let cache_root = configured_producer_tool_cache()?;
    let candidate = resolve_bare_tool(Path::new(tool.name), host_path);
    resolve_pinned_tool_from(tool, &cache_root, candidate.as_deref(), producer_path)
}

fn configured_producer_tool_cache() -> Result<PathBuf, BuildError> {
    select_producer_tool_cache(
        std::env::var_os(PRODUCER_TOOL_CACHE_ENV).as_deref(),
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
    .map_err(BuildError::BadProducer)
}

fn select_producer_tool_cache(
    configured: Option<&std::ffi::OsStr>,
    xdg_cache_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if let Some(root) = configured {
        if root.is_empty() {
            return Err(format!("{PRODUCER_TOOL_CACHE_ENV} must not be empty"));
        }
        return std::path::absolute(root).map_err(|error| {
            format!(
                "cannot resolve {PRODUCER_TOOL_CACHE_ENV}={}: {error}",
                Path::new(root).display()
            )
        });
    }
    if let Some(root) = xdg_cache_home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "XDG_CACHE_HOME must be absolute to store pinned producer tools, got {}; set {PRODUCER_TOOL_CACHE_ENV}=DIR",
                root.display()
            ));
        }
        return Ok(root.join("dreamvm/tools"));
    }
    if let Some(root) = home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "HOME must be absolute to store pinned producer tools, got {}; set {PRODUCER_TOOL_CACHE_ENV}=DIR",
                root.display()
            ));
        }
        return Ok(root.join(".cache/dreamvm/tools"));
    }
    Err(format!(
        "cannot choose a persistent producer-tool cache because XDG_CACHE_HOME and HOME are unset; set {PRODUCER_TOOL_CACHE_ENV}=DIR"
    ))
}

fn resolve_pinned_tool_from(
    tool: &PinnedTool,
    cache_root: &Path,
    candidate: Option<&Path>,
    producer_path: &std::ffi::OsStr,
) -> Result<PathBuf, BuildError> {
    resolve_pinned_tool(tool, cache_root, candidate, producer_path, true)
}

fn resolve_pinned_tool(
    tool: &PinnedTool,
    cache_root: &Path,
    candidate: Option<&Path>,
    producer_path: &std::ffi::OsStr,
    allow_download: bool,
) -> Result<PathBuf, BuildError> {
    let version = pinned_tool_version(tool.pin_key).ok_or_else(|| {
        BuildError::BadProducer(format!(
            "the DREAM distribution has no {} pin for {}; rebuild it from a complete source bundle",
            tool.pin_key, tool.label
        ))
    })?;
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let reference = cache_root
        .join("tools")
        .join(tool.name)
        .join(&version)
        .join(format!("{platform}.sha256"));

    let cache_problem = match cached_tool(cache_root, tool, &reference) {
        Ok(Some(path)) => return Ok(path),
        Ok(None) => None,
        Err(error) => Some(error),
    };

    let Some(candidate) = candidate else {
        if allow_download {
            return acquire_remote_tool(
                cache_root,
                tool,
                &version,
                &reference,
                producer_path,
            )
            .map_err(|remote_error| {
                let cache_detail = cache_problem
                    .map(|problem| format!(" The cached entry is unusable: {problem}."))
                    .unwrap_or_default();
                BuildError::BadProducer(format!(
                    "cannot acquire the pinned {} {version}.{cache_detail} {remote_error}. Set this [[beam_projects]] entry's `tool` to use a local executable",
                    tool.label
                ))
            });
        }
        let cache_detail = cache_problem
            .map(|problem| format!(" The cached entry is unusable: {problem}."))
            .unwrap_or_default();
        return Err(BuildError::BadProducer(format!(
            "the pinned {} {version} is not available in {} and `{}` was not found on the build-host PATH.{cache_detail} Run `mise install` and rebuild once to seed the cache, set {PRODUCER_TOOL_CACHE_ENV}=DIR to use another cache, or set this [[beam_projects]] entry's `tool` explicitly",
            tool.label,
            cache_root.display(),
            tool.name,
        )));
    };

    match verify_tool_version(tool, &version, candidate, producer_path) {
        Ok(()) => import_tool(cache_root, tool, &version, candidate, &reference),
        Err(candidate_error) if allow_download => acquire_remote_tool(
            cache_root,
            tool,
            &version,
            &reference,
            producer_path,
        )
        .map_err(|remote_error| {
            BuildError::BadProducer(format!(
                "cannot acquire the pinned {} {version}: the build-host executable is unusable ({candidate_error}); {remote_error}. Set this [[beam_projects]] entry's `tool` to use a local executable",
                tool.label
            ))
        }),
        Err(error) => Err(error),
    }
}

fn remote_tool_artifact(tool: &PinnedTool, version: &str) -> Result<RemoteToolArtifact, String> {
    // Keep these versions and published release-asset digests paired with the
    // repository pins. An unknown pin or platform fails closed.
    if tool.name == "rebar3" && version == "3.25.1" && std::env::consts::OS != "windows" {
        return Ok(RemoteToolArtifact {
            url: format!("https://github.com/erlang/rebar3/releases/download/{version}/rebar3"),
            sha256: "924576737f0d3098e1fa4691e6f542bf61036d234c61ebdc18aafef8e2bccf67",
            payload: RemotePayload::Executable,
        });
    }

    let (target, sha256, payload) = match (
        tool.name,
        version,
        std::env::consts::OS,
        std::env::consts::ARCH,
    ) {
        ("gleam", "1.16.0", "linux", "x86_64") => (
            "x86_64-unknown-linux-musl",
            "1ca1183719a32c2cfb15a845ff6192bd2cb4eaf4d8913bfad9662349f8d9a7ff",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "linux", "aarch64") => (
            "aarch64-unknown-linux-musl",
            "e7af3677a04a1b88f19896b7b351f407784c62e97078fe680f90a91a5da162d8",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "macos", "x86_64") => (
            "x86_64-apple-darwin",
            "25a76ae6299f8e45c10da6fc7b3592062c3fe9bd45a29078e197a975c590b327",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "macos", "aarch64") => (
            "aarch64-apple-darwin",
            "a1a2bb4611d379ad8d95c6ef5d0ba8e8e8a8ee1ec9e9619f9198898096eb0d41",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "windows", "x86_64") => (
            "x86_64-pc-windows-msvc",
            "72ea481f45d819536b068e31b601c96747aeaf44add97c9855d5c9bca2367175",
            RemotePayload::Zip,
        ),
        ("gleam", "1.16.0", "windows", "aarch64") => (
            "aarch64-pc-windows-msvc",
            "249730535ff673a8ff70d96ee4eafe2303f699d305ca3ec84a654b033bb1e74b",
            RemotePayload::Zip,
        ),
        _ => {
            return Err(format!(
                "DREAM has no checked official download for {} {version} on {}-{}",
                tool.label,
                std::env::consts::OS,
                std::env::consts::ARCH
            ));
        }
    };
    let extension = if payload == RemotePayload::Zip {
        "zip"
    } else {
        "tar.gz"
    };
    Ok(RemoteToolArtifact {
        url: format!(
            "https://github.com/gleam-lang/gleam/releases/download/v{version}/gleam-v{version}-{target}.{extension}"
        ),
        sha256,
        payload,
    })
}

fn acquire_remote_tool(
    cache_root: &Path,
    tool: &PinnedTool,
    version: &str,
    reference: &Path,
    producer_path: &std::ffi::OsStr,
) -> Result<PathBuf, String> {
    let artifact = remote_tool_artifact(tool, version)?;
    eprintln!(
        "dreamvm build: downloading pinned {} {version} from {}",
        tool.label, artifact.url
    );
    let archive = download_remote_tool(&artifact.url)?;
    let actual = sha256_hex(&archive);
    if actual != artifact.sha256 {
        return Err(format!(
            "downloaded {} has SHA-256 {actual}, expected {}",
            artifact.url, artifact.sha256
        ));
    }
    let executable = extract_remote_tool(tool, artifact.payload, &archive)?;
    let temporary = tempfile::Builder::new()
        .prefix("dreamvm-tool-")
        .tempdir()
        .map_err(|error| format!("cannot create a temporary tool directory: {error}"))?;
    let mut file_name = std::ffi::OsString::from(tool.name);
    file_name.push(std::env::consts::EXE_SUFFIX);
    let candidate = temporary.path().join(file_name);
    std::fs::write(&candidate, executable)
        .map_err(|error| format!("cannot stage {}: {error}", candidate.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("cannot make {} executable: {error}", candidate.display()))?;
    }
    verify_tool_version(tool, version, &candidate, producer_path)
        .map_err(|error| error.to_string())?;
    import_tool(cache_root, tool, version, &candidate, reference).map_err(|error| error.to_string())
}

fn download_remote_tool(url: &str) -> Result<Vec<u8>, String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5 * 60)))
        .user_agent("dreamvm-build")
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| format!("cannot download {url}: {error}"))?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_REMOTE_TOOL_ARCHIVE_BYTES as u64 + 1)
        .read_to_vec()
        .map_err(|error| format!("cannot read {url}: {error}"))
        .and_then(|bytes| {
            if bytes.len() > MAX_REMOTE_TOOL_ARCHIVE_BYTES {
                Err(format!(
                    "{url} exceeds the {} byte tool archive limit",
                    MAX_REMOTE_TOOL_ARCHIVE_BYTES
                ))
            } else {
                Ok(bytes)
            }
        })
}

fn extract_remote_tool(
    tool: &PinnedTool,
    payload: RemotePayload,
    bytes: &[u8],
) -> Result<Vec<u8>, String> {
    match payload {
        RemotePayload::Executable => read_remote_executable(bytes),
        RemotePayload::TarGz => extract_tar_gz_executable(tool, bytes),
        RemotePayload::Zip => extract_zip_executable(tool, bytes),
    }
}

fn read_remote_executable(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() as u64 > MAX_REMOTE_TOOL_EXECUTABLE_BYTES {
        return Err(format!(
            "downloaded executable exceeds the {MAX_REMOTE_TOOL_EXECUTABLE_BYTES} byte limit"
        ));
    }
    Ok(bytes.to_vec())
}

fn extract_tar_gz_executable(tool: &PinnedTool, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
    let mut archive = tar::Archive::new(decoder);
    let mut executable = None;
    for entry in archive
        .entries()
        .map_err(|error| format!("cannot read downloaded {} archive: {error}", tool.label))?
    {
        let mut entry = entry
            .map_err(|error| format!("cannot read downloaded {} entry: {error}", tool.label))?;
        let path = entry
            .path()
            .map_err(|error| format!("cannot read downloaded {} path: {error}", tool.label))?;
        if path != Path::new(tool.name) {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            return Err(format!("downloaded {} entry is not a file", tool.label));
        }
        if executable.is_some() {
            return Err(format!(
                "downloaded {} archive contains more than one {} entry",
                tool.label, tool.name
            ));
        }
        executable = Some(read_limited_executable(&mut entry, tool.label)?);
    }
    executable.ok_or_else(|| {
        format!(
            "downloaded {} archive does not contain {}",
            tool.label, tool.name
        )
    })
}

fn extract_zip_executable(tool: &PinnedTool, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("cannot read downloaded {} archive: {error}", tool.label))?;
    let mut file_name = String::from(tool.name);
    file_name.push_str(std::env::consts::EXE_SUFFIX);
    let mut file = archive.by_name(&file_name).map_err(|error| {
        format!(
            "downloaded {} archive does not contain {file_name}: {error}",
            tool.label
        )
    })?;
    if !file.is_file() {
        return Err(format!(
            "downloaded {} entry {file_name} is not a file",
            tool.label
        ));
    }
    read_limited_executable(&mut file, tool.label)
}

fn read_limited_executable(reader: &mut impl Read, label: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_REMOTE_TOOL_EXECUTABLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read downloaded {label} executable: {error}"))?;
    if bytes.len() as u64 > MAX_REMOTE_TOOL_EXECUTABLE_BYTES {
        return Err(format!(
            "downloaded {label} executable exceeds the {MAX_REMOTE_TOOL_EXECUTABLE_BYTES} byte limit"
        ));
    }
    Ok(bytes)
}

fn cached_tool(
    cache_root: &Path,
    tool: &PinnedTool,
    reference: &Path,
) -> Result<Option<PathBuf>, String> {
    let reference_type = match std::fs::symlink_metadata(reference) {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot inspect {}: {error}", reference.display())),
    };
    if !reference_type.is_file() || reference_type.is_symlink() {
        return Err(format!(
            "{} is not a regular provenance reference",
            reference.display()
        ));
    }
    let digest = std::fs::read_to_string(reference)
        .map_err(|error| format!("cannot read {}: {error}", reference.display()))?
        .trim()
        .to_string();
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "{} does not contain a SHA-256 digest",
            reference.display()
        ));
    }
    let object = tool_object_path(cache_root, tool.name, &digest);
    let object_type = std::fs::symlink_metadata(&object)
        .map_err(|error| format!("cannot inspect {}: {error}", object.display()))?
        .file_type();
    if !object_type.is_file() || object_type.is_symlink() {
        return Err(format!(
            "{} is not a regular cached object",
            object.display()
        ));
    }
    let actual = sha256_file(&object)
        .map_err(|error| format!("cannot read {}: {error}", object.display()))?;
    if actual != digest {
        return Err(format!(
            "{} has SHA-256 {actual}, expected {digest}",
            object.display()
        ));
    }
    if !executable_file(&object) {
        return Err(format!("{} is not executable", object.display()));
    }
    Ok(Some(object))
}

fn verify_tool_version(
    tool: &PinnedTool,
    version: &str,
    candidate: &Path,
    producer_path: &std::ffi::OsStr,
) -> Result<(), BuildError> {
    let output = std::process::Command::new(candidate)
        .args(tool.version_args)
        .env("PATH", producer_path)
        .output()
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {} candidate {}: {error}; set `tool` explicitly to bypass pinned acquisition",
                tool.label,
                candidate.display()
            ))
        })?;
    let rendered = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = format!("{}{version}", tool.version_prefix);
    let reports_expected_version = rendered.lines().any(|line| {
        line == expected
            || line
                .strip_prefix(&expected)
                .and_then(|tail| tail.chars().next())
                .is_some_and(char::is_whitespace)
    });
    if !output.status.success() || !reports_expected_version {
        return Err(BuildError::BadProducer(format!(
            "{} candidate {} does not report the pinned version {version}; got {:?}. Run `mise install`, fix PATH, or set this [[beam_projects]] entry's `tool` explicitly",
            tool.label,
            candidate.display(),
            rendered.trim()
        )));
    }
    Ok(())
}

fn import_tool(
    cache_root: &Path,
    tool: &PinnedTool,
    version: &str,
    candidate: &Path,
    reference: &Path,
) -> Result<PathBuf, BuildError> {
    let bytes = std::fs::read(candidate).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot read {} candidate {}: {error}",
            tool.label,
            candidate.display()
        ))
    })?;
    let digest = sha256_hex(&bytes);
    let object = tool_object_path(cache_root, tool.name, &digest);
    write_cached_executable(&object, &bytes, candidate).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot cache pinned {} {version} at {}: {error}",
            tool.label,
            object.display()
        ))
    })?;
    write_atomic(reference, format!("{digest}\n").as_bytes()).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot record pinned {} {version} provenance at {}: {error}",
            tool.label,
            reference.display()
        ))
    })?;
    Ok(object)
}

fn tool_object_path(cache_root: &Path, name: &str, digest: &str) -> PathBuf {
    let mut executable = std::ffi::OsString::from(name);
    executable.push(std::env::consts::EXE_SUFFIX);
    cache_root
        .join("objects/sha256")
        .join(digest)
        .join(executable)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(Sha256::digest(bytes))
}

/// Digest a file without holding its contents in memory.
///
/// The cached-tool verification path runs on every build that hits the cache
/// and only needs the digest, so it streams through a fixed buffer rather than
/// materialising the whole executable (`gleam` is tens of megabytes).
fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    std::io::copy(&mut reader, &mut hasher)?;
    Ok(hex_digest(hasher.finalize()))
}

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

fn write_cached_executable(path: &Path, bytes: &[u8], source: &Path) -> std::io::Result<()> {
    write_atomic(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let source_mode = std::fs::metadata(source)?.permissions().mode();
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(source_mode | 0o500);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().expect("cache entry has a parent");
    std::fs::create_dir_all(parent)?;
    let sequence = CACHE_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".dreamvm-write-{}-{sequence}", std::process::id()));
    std::fs::write(&temporary, bytes)?;
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(_error) if path.is_file() => {
            if std::fs::read(path)? == bytes {
                let _ = std::fs::remove_file(&temporary);
                Ok(())
            } else {
                std::fs::remove_file(path)?;
                std::fs::rename(&temporary, path)
            }
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

fn pinned_tool_version(key: &str) -> Option<String> {
    let text = include_str!("../../../../mise.toml");
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix(key) else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        if let Some(version) = rest.split('"').nth(1)
            && !version.is_empty()
        {
            return Some(version.to_string());
        }
    }
    None
}

fn resolve_mix_tool(
    manifest_dir: &Path,
    configured: Option<&Path>,
    host_path: &std::ffi::OsStr,
) -> Result<ResolvedMixTool, BuildError> {
    match configured {
        Some(tool) => Ok(ResolvedMixTool {
            program: resolve_tool(manifest_dir, tool, host_path, "Mix")?,
            prefix_args: Vec::new(),
        }),
        None => Ok(ResolvedMixTool {
            program: std::env::current_exe().map_err(|error| {
                BuildError::BadProducer(format!(
                    "cannot locate the current DREAM executable for the default Mix tool: {error}; set `tool` explicitly"
                ))
            })?,
            prefix_args: vec![std::ffi::OsString::from("mix")],
        }),
    }
}

fn resolve_bare_tool(tool: &Path, host_path: &std::ffi::OsStr) -> Option<PathBuf> {
    for directory in std::env::split_paths(host_path) {
        for name in executable_names(tool) {
            let candidate = directory.join(name);
            if executable_file(&candidate) {
                return std::path::absolute(candidate).ok();
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn executable_names(tool: &Path) -> Vec<std::ffi::OsString> {
    vec![tool.as_os_str().to_owned()]
}

#[cfg(windows)]
fn executable_names(tool: &Path) -> Vec<std::ffi::OsString> {
    if tool.extension().is_some() {
        return vec![tool.as_os_str().to_owned()];
    }
    let extensions = std::env::var_os("PATHEXT")
        .unwrap_or_else(|| std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD"));
    extensions
        .to_string_lossy()
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(|extension| {
            let mut name = tool.as_os_str().to_owned();
            name.push(extension);
            name
        })
        .collect()
}

#[cfg(unix)]
fn executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable_file(path: &Path) -> bool {
    path.is_file()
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
    if !project.join(marker).is_file() {
        return Err(BuildError::BadProducer(format!(
            "{label} project {} has no {marker}",
            project.display()
        )));
    }
    Ok(project)
}

fn read_optional_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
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

fn ensure_lock_unchanged(
    path: &Path,
    before: Option<&[u8]>,
    label: &str,
) -> Result<(), BuildError> {
    let after = read_optional_file(path).map_err(|error| {
        BuildError::BadProducer(format!("cannot re-read {}: {error}", path.display()))
    })?;
    if after.as_deref() != before {
        return Err(BuildError::BadProducer(format!(
            "{label} changed {}; review or restore the lock, then rebuild",
            path.display(),
        )));
    }
    Ok(())
}

fn run_producer_command(command: &ProducerCommand, timeout_seconds: u64) -> Result<(), BuildError> {
    let output = execute_producer_command(
        command,
        ProducerExecution::from_timeout_seconds(timeout_seconds),
    )?;
    if output.status.success() {
        std::io::Write::write_all(&mut std::io::stdout(), &output.stdout.rendered("stdout")).ok();
        std::io::Write::write_all(&mut std::io::stderr(), &output.stderr.rendered("stderr")).ok();
        return Ok(());
    }
    Err(producer_command_failure(command, &output))
}

fn execute_producer_command(
    command: &ProducerCommand,
    execution: ProducerExecution,
) -> Result<ProducerOutput, BuildError> {
    let mut producer = spawn_producer(command)?;
    let stdout = producer
        .child
        .stdout
        .take()
        .expect("piped producer stdout is available");
    let stderr = producer
        .child
        .stderr
        .take()
        .expect("piped producer stderr is available");
    let stdout_reader = capture_stream(stdout, execution.output_limit);
    let stderr_reader = capture_stream(stderr, execution.output_limit);

    let started = Instant::now();
    let supervisor_status = loop {
        match producer.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < execution.timeout => {
                let remaining = execution.timeout.saturating_sub(started.elapsed());
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Ok(None) => {
                let cleanup_error = terminate_producer(&mut producer).err();
                let (stdout, stderr) = finish_captures(stdout_reader, stderr_reader, command)?;
                return Err(producer_command_timeout(
                    command,
                    execution.timeout,
                    &stdout,
                    &stderr,
                    cleanup_error.as_ref(),
                ));
            }
            Err(error) => {
                let _ = terminate_producer(&mut producer);
                let _ = finish_captures(stdout_reader, stderr_reader, command);
                return Err(BuildError::BadProducer(format!(
                    "cannot wait for `{}` in {}: {error}",
                    command.label(),
                    command.current_dir.display()
                )));
            }
        }
    };

    #[cfg(unix)]
    {
        // The direct unit-test path owns the producer group itself. In normal
        // CLI use the supervisor already stopped the nested producer group;
        // this harmlessly makes the supervisor boundary just as strict.
        let _ = rustix::process::kill_process_group(
            producer.process_group,
            rustix::process::Signal::KILL,
        );
    }
    let (stdout, stderr) = finish_captures(stdout_reader, stderr_reader, command)?;
    let status = producer.reported_status(supervisor_status)?;
    Ok(ProducerOutput {
        status,
        stdout,
        stderr,
    })
}

fn spawn_producer(command: &ProducerCommand) -> Result<SpawnedProducer, BuildError> {
    #[cfg(unix)]
    if !cfg!(test) {
        return spawn_supervised_producer(command);
    }

    // A lib-test executable runs Rust's test harness rather than `run()`, so
    // it cannot enter the private supervisor mode. Unit tests keep exercising
    // the direct deadline/group machinery; CLI integration tests exercise the
    // supervisor and its parent-liveness protocol.

    let mut process = std::process::Command::new(&command.program);
    process
        .args(&command.args)
        .current_dir(&command.current_dir)
        .envs(&command.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in &command.env_remove {
        process.env_remove(name);
    }

    // A producer may start compilers or helper VMs. Give the command its own
    // process group so a deadline can clean up the complete build operation,
    // not only the immediate shell or launcher.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }

    let child = process.spawn().map_err(|error| {
        let hint = if error.kind() == std::io::ErrorKind::NotFound {
            "; install the producer tool or set this [[beam_projects]] entry's `tool` to an executable"
        } else {
            ""
        };
        BuildError::BadProducer(format!(
            "cannot run `{}` in {}: {error}{hint}",
            command.label(),
            command.current_dir.display()
        ))
    })?;
    Ok(SpawnedProducer {
        #[cfg(unix)]
        process_group: rustix::process::Pid::from_child(&child),
        child,
        #[cfg(unix)]
        liveness: None,
        #[cfg(unix)]
        status_channel: None,
    })
}

#[cfg(unix)]
fn spawn_supervised_producer(command: &ProducerCommand) -> Result<SpawnedProducer, BuildError> {
    use std::os::unix::process::CommandExt as _;

    let executable = std::env::current_exe().map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot locate this executable to supervise `{}`: {error}",
            command.label()
        ))
    })?;
    let directory = tempfile::Builder::new()
        .prefix(".dreamvm-producer-")
        .tempdir()
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create producer supervision state for `{}`: {error}",
                command.label()
            ))
        })?;
    let status_path = directory.path().join("status");
    let pid_path = directory.path().join("pid");

    let mut process = std::process::Command::new(executable);
    process
        .arg(&command.program)
        .args(&command.args)
        .current_dir(&command.current_dir)
        .envs(&command.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for name in &command.env_remove {
        process.env_remove(name);
    }
    // Apply the private protocol variables last so a producer manifest cannot
    // accidentally shadow or remove the supervisor handshake.
    process
        .env(PRODUCER_SUPERVISOR_ENV, "1")
        .env(PRODUCER_STATUS_PATH_ENV, &status_path)
        .env(PRODUCER_PID_PATH_ENV, &pid_path);

    let mut child = process.spawn().map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot start the producer supervisor for `{}` in {}: {error}",
            command.label(),
            command.current_dir.display()
        ))
    })?;
    let process_group = rustix::process::Pid::from_child(&child);
    let liveness = child
        .stdin
        .take()
        .expect("piped producer-supervisor stdin is available");
    Ok(SpawnedProducer {
        child,
        process_group,
        liveness: Some(liveness),
        status_channel: Some(ProducerStatusChannel {
            _directory: directory,
            status_path,
            pid_path,
        }),
    })
}

fn capture_stream(
    mut reader: impl Read + Send + 'static,
    limit: usize,
) -> std::thread::JoinHandle<std::io::Result<CapturedStream>> {
    std::thread::spawn(move || {
        let mut captured = CapturedStream::new(limit);
        let mut buffer = [0_u8; 8192];
        loop {
            match reader.read(&mut buffer)? {
                0 => return Ok(captured),
                count => captured.push(&buffer[..count]),
            }
        }
    })
}

fn finish_capture(
    reader: std::thread::JoinHandle<std::io::Result<CapturedStream>>,
    command: &ProducerCommand,
    stream: &str,
) -> Result<CapturedStream, BuildError> {
    reader
        .join()
        .map_err(|_| {
            BuildError::BadProducer(format!(
                "the {stream} reader for `{}` panicked",
                command.label()
            ))
        })?
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot read {stream} from `{}`: {error}",
                command.label()
            ))
        })
}

fn finish_captures(
    stdout_reader: std::thread::JoinHandle<std::io::Result<CapturedStream>>,
    stderr_reader: std::thread::JoinHandle<std::io::Result<CapturedStream>>,
    command: &ProducerCommand,
) -> Result<(CapturedStream, CapturedStream), BuildError> {
    // Join both readers before returning either error. The child is already
    // stopped here, so leaving one detached would only obscure a second pipe
    // failure and make cleanup harder to reason about.
    let stdout = finish_capture(stdout_reader, command, "stdout");
    let stderr = finish_capture(stderr_reader, command, "stderr");
    Ok((stdout?, stderr?))
}

fn terminate_producer(producer: &mut SpawnedProducer) -> std::io::Result<()> {
    #[cfg(unix)]
    if producer.liveness.take().is_some() {
        // Closing the liveness pipe asks the supervisor to stop and reap its
        // producer group. Give that normal path a short bounded window before
        // applying the hard fallback below.
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        loop {
            match producer.child.try_wait() {
                Ok(Some(_)) => return Ok(()),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) | Err(_) => break,
            }
        }

        // The supervisor publishes the nested producer group immediately
        // after spawn. This fallback keeps cleanup complete even if the
        // supervisor itself becomes unresponsive after that point.
        if let Some(channel) = &producer.status_channel
            && let Ok(raw) = std::fs::read_to_string(&channel.pid_path)
            && let Ok(raw) = raw.trim().parse::<i32>()
            && let Some(group) = rustix::process::Pid::from_raw(raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }

    #[cfg(unix)]
    let group_result =
        rustix::process::kill_process_group(producer.process_group, rustix::process::Signal::KILL);
    let child_result = producer.child.kill();
    #[cfg(unix)]
    if group_result.is_err() && child_result.is_err() {
        return child_result;
    }
    #[cfg(not(unix))]
    child_result?;
    producer.child.wait().map(|_| ())
}

fn producer_command_failure(command: &ProducerCommand, output: &ProducerOutput) -> BuildError {
    BuildError::BadProducer(format!(
        "`{}` failed with {}\nstdout:\n{}\nstderr:\n{}",
        command.label(),
        output.status,
        String::from_utf8_lossy(&output.stdout.rendered("stdout")),
        String::from_utf8_lossy(&output.stderr.rendered("stderr"))
    ))
}

fn producer_command_timeout(
    command: &ProducerCommand,
    timeout: Duration,
    stdout: &CapturedStream,
    stderr: &CapturedStream,
    cleanup_error: Option<&std::io::Error>,
) -> BuildError {
    let duration = if timeout == Duration::from_secs(1) {
        "1 second".to_string()
    } else if timeout.subsec_nanos() == 0 {
        format!("{} seconds", timeout.as_secs())
    } else {
        format!("{} ms", timeout.as_millis())
    };
    let cleanup = cleanup_error
        .map(|error| format!("\nDREAM could not confirm producer cleanup: {error}"))
        .unwrap_or_default();
    BuildError::BadProducer(format!(
        "`{}` timed out after {duration} in {}{cleanup}\nstdout:\n{}\nstderr:\n{}",
        command.label(),
        command.current_dir.display(),
        String::from_utf8_lossy(&stdout.rendered("stdout")),
        String::from_utf8_lossy(&stderr.rendered("stderr"))
    ))
}

fn mix_project_has_dependencies(
    tool: &ResolvedMixTool,
    project: &Path,
    workspace: &MixProducerWorkspace,
    timeout_seconds: u64,
    producer_path: &std::ffi::OsStr,
    package_cache: Option<&ProducerPackageCache>,
) -> Result<bool, BuildError> {
    let command = ProducerCommand::mix(tool, project, workspace, &["deps", "--all"])
        .with_package_cache(package_cache, ProducerPackageManager::Mix)
        .with_path(producer_path);
    let output = execute_producer_command(
        &command,
        ProducerExecution::from_timeout_seconds(timeout_seconds),
    )?;
    if !output.status.success() {
        return Err(producer_command_failure(&command, &output));
    }
    if output.stdout.omitted_bytes() > 0 {
        return Err(BuildError::BadProducer(format!(
            "`{}` produced more than {} bytes on stdout; DREAM cannot determine the locked dependency set from truncated output",
            command.label(),
            PRODUCER_OUTPUT_LIMIT_BYTES
        )));
    }
    let stdout = output.stdout.rendered("stdout");
    Ok(mix_deps_output_has_entries(&stdout))
}

fn mix_deps_output_has_entries(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .any(|line| line.trim_start().starts_with("* "))
}

fn discover_mix_applications(
    build_path: &Path,
    normalized_root: &Path,
) -> Result<Vec<ApplicationSection>, BuildError> {
    discover_application_graph(
        &build_path.join("lib"),
        normalized_root,
        "Mix",
        |_| false,
        true,
    )
}

fn discover_application_graph(
    root: &Path,
    normalized_root: &Path,
    label: &str,
    ignore: impl Fn(&str) -> bool,
    include_consolidated: bool,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let entries = std::fs::read_dir(root).map_err(|error| {
        BuildError::BadProducer(format!(
            "{label} produced no application graph at {}: {error}",
            root.display()
        ))
    })?;
    let mut roots = entries.collect::<Result<Vec<_>, _>>().map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
    })?;
    roots.sort_by_key(std::fs::DirEntry::file_name);
    let mut applications = Vec::with_capacity(roots.len());
    for entry in roots {
        if entry.file_name().to_str().is_some_and(&ignore) {
            continue;
        }
        if !entry
            .file_type()
            .map_err(|error| {
                BuildError::BadProducer(format!(
                    "cannot inspect {}: {error}",
                    entry.path().display()
                ))
            })?
            .is_dir()
        {
            return Err(BuildError::BadProducer(format!(
                "unexpected non-directory in {label} application graph: {}",
                entry.path().display()
            )));
        }
        applications.push(discover_application(
            &entry.path(),
            normalized_root,
            label,
            include_consolidated,
        )?);
    }
    if applications.is_empty() {
        return Err(BuildError::BadProducer(format!(
            "{label} application graph {} is empty",
            root.display()
        )));
    }
    applications.sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
    Ok(applications)
}

fn discover_application(
    root: &Path,
    normalized_root: &Path,
    label: &str,
    include_consolidated: bool,
) -> Result<ApplicationSection, BuildError> {
    validate_application_layout(root, label, include_consolidated)?;
    let ebin = root.join("ebin");
    if !ebin.is_dir() {
        return Err(BuildError::BadProducer(format!(
            "{label} application {} has no ebin directory",
            root.display()
        )));
    }
    let mut app_resources = std::fs::read_dir(&ebin)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?;
    app_resources.retain(|entry| {
        entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "app")
    });
    app_resources.sort_by_key(std::fs::DirEntry::file_name);
    if app_resources.len() != 1 {
        return Err(BuildError::BadProducer(format!(
            "{label} application {} must contain exactly one ebin/*.app resource; found {}",
            root.display(),
            app_resources.len()
        )));
    }
    let resource_path = app_resources[0].path();
    let bytes = read_bounded_file(
        &resource_path,
        dreamvm_code_server::MAX_APP_RESOURCE_BYTES as u64,
        ".app resource limit",
    )
    .map_err(|error| {
        BuildError::BadProducer(format!("cannot read {}: {error}", resource_path.display()))
    })?;
    let resource = erly_app_resource::from_source_bytes(&bytes).map_err(|error| {
        BuildError::BadProducer(format!("{}: {error}", resource_path.display()))
    })?;
    let version = match resource.vsn {
        Some(erly_app_resource::Vsn::Literal(version)) => version,
        _ => {
            return Err(BuildError::BadProducer(format!(
                "{} must contain a literal version",
                resource_path.display()
            )));
        }
    };
    let name = resource.name.as_str().to_string();
    if root.file_name().and_then(|value| value.to_str()) != Some(name.as_str()) {
        return Err(BuildError::BadProducer(format!(
            "{label} output directory {} does not match .app identity {name:?}",
            root.display()
        )));
    }
    let has_beam = std::fs::read_dir(&ebin)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "beam")
        });
    if !has_beam {
        return Err(BuildError::BadProducer(format!(
            "{label} application {name:?} has no compiled ebin/*.beam output"
        )));
    }
    let normalized = normalized_root.join(&name);
    normalize_application(root, &normalized, label, include_consolidated)?;
    Ok(ApplicationSection {
        name,
        version,
        path: normalized,
    })
}

fn validate_application_layout(
    root: &Path,
    label: &str,
    include_consolidated: bool,
) -> Result<(), BuildError> {
    let entries = std::fs::read_dir(root).map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
        })?;
        let name = entry.file_name();
        if name != "ebin"
            && name != "priv"
            && !(include_consolidated && name == "consolidated")
            && name != ".mix"
            && name != "src"
            && name != "include"
            && name != "mix.rebar.config"
        {
            return Err(BuildError::BadProducer(format!(
                "{label} application {} contains unsupported output {}; only complete ebin/ and priv/ trees can be bundled",
                root.display(),
                entry.path().display()
            )));
        }
    }
    reject_unsupported_native_assets(&root.join("ebin"), label, false)?;
    let consolidated = root.join("consolidated");
    if consolidated.exists() {
        reject_unsupported_native_assets(&consolidated, label, false)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        reject_unsupported_native_assets(&canonical_priv, label, true)?;
    }
    Ok(())
}

fn normalize_application(
    root: &Path,
    normalized: &Path,
    label: &str,
    include_consolidated: bool,
) -> Result<(), BuildError> {
    let ebin = normalized.join("ebin");
    std::fs::create_dir_all(&ebin).map_err(|error| {
        BuildError::BadProducer(format!("cannot create {}: {error}", ebin.display()))
    })?;
    copy_application_tree(&root.join("ebin"), &ebin, label)?;
    let consolidated = root.join("consolidated");
    if include_consolidated && consolidated.is_dir() {
        copy_mix_consolidated(&consolidated, &ebin)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        copy_application_tree(&canonical_priv, &normalized.join("priv"), label)?;
    }
    Ok(())
}

fn copy_mix_consolidated(source: &Path, ebin: &Path) -> Result<(), BuildError> {
    let mut entries = std::fs::read_dir(source)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|value| value.to_str()) != Some("beam")
        {
            return Err(BuildError::BadProducer(format!(
                "Mix consolidated output must contain only .beam files: {}",
                entry.path().display()
            )));
        }
        let destination = ebin.join(entry.file_name());
        if destination.exists() {
            return Err(BuildError::BadProducer(format!(
                "Mix application output would create duplicate normalized path {}",
                destination.display()
            )));
        }
        std::fs::copy(entry.path(), &destination).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot normalize consolidated module {} to {}: {error}",
                entry.path().display(),
                destination.display()
            ))
        })?;
    }
    Ok(())
}

fn copy_application_tree(source: &Path, destination: &Path, label: &str) -> Result<(), BuildError> {
    std::fs::create_dir_all(destination).map_err(|error| {
        BuildError::BadProducer(format!("cannot create {}: {error}", destination.display()))
    })?;
    let mut entries = std::fs::read_dir(source)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_symlink() {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains an internal symbolic link, which cannot be normalized safely: {}",
                entry.path().display()
            )));
        }
        let target = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_application_tree(&entry.path(), &target, label)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains an unsupported filesystem entry: {}",
                entry.path().display()
            )));
        }
        if target.exists() {
            return Err(BuildError::BadProducer(format!(
                "{label} application output would create duplicate normalized path {}",
                target.display()
            )));
        }
        std::fs::copy(entry.path(), &target).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot normalize {} to {}: {error}",
                entry.path().display(),
                target.display()
            ))
        })?;
    }
    Ok(())
}

pub(super) fn reject_unsupported_native_assets(
    directory: &Path,
    label: &str,
    reject_executables: bool,
) -> Result<(), BuildError> {
    if !directory.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(directory).map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", directory.display()))
    })? {
        let entry = entry.map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", directory.display()))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_symlink() {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains a symbolic link, which is not a normalized bundle input: {}",
                entry.path().display()
            )));
        }
        if file_type.is_dir() {
            reject_unsupported_native_assets(&entry.path(), label, reject_executables)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains an unsupported filesystem entry: {}",
                entry.path().display()
            )));
        }
        let extension = entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let native_extension = matches!(
            extension.as_str(),
            "so" | "dylib" | "dll" | "exe" | "a" | "o"
        );
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            entry
                .metadata()
                .map_err(|error| {
                    BuildError::BadProducer(format!(
                        "cannot inspect {}: {error}",
                        entry.path().display()
                    ))
                })?
                .permissions()
                .mode()
                & 0o111
                != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        if native_extension || (executable && reject_executables) {
            return Err(BuildError::BadProducer(format!(
                "{label} application contains unsupported native asset or executable port {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy_tree(source: &Path, destination: &Path) {
        std::fs::create_dir_all(destination).unwrap();
        for entry in std::fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let target = destination.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    fn assert_canonical_packer_accepts(applications: &[ApplicationSection]) {
        for application in applications {
            let archive = super::super::pack_application(
                &application.name,
                &application.version,
                &application.path,
            )
            .unwrap();
            assert!(!archive.is_empty());
        }
    }

    #[cfg(unix)]
    fn mise_tool(name: &str) -> Option<PathBuf> {
        let output = std::process::Command::new("mise")
            .args(["which", name])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
    }

    #[cfg(unix)]
    fn pinned_rebar3() -> Option<PathBuf> {
        let output = std::process::Command::new("mise")
            .args(["where", "elixir"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let root = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let versions = std::fs::read_dir(root.join(".mix/elixir")).ok()?;
        versions
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("rebar3"))
            .find(|path| path.is_file())
    }

    fn write_compiled_application(project: &Path, name: &str) {
        let ebin = project.join("_build/prod/lib").join(name).join("ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        std::fs::write(
            ebin.join(format!("{name}.app")),
            format!("{{application, {name}, [{{vsn, \"1.0.0\"}}, {{modules, [{name}]}}]}}."),
        )
        .unwrap();
        std::fs::write(ebin.join(format!("{name}.beam")), b"FOR1fixture").unwrap();
    }

    #[cfg(unix)]
    fn write_executable(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;

        std::fs::write(path, body).unwrap();
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn mix_command_plan_is_structured_and_forces_production() {
        let normalized = tempfile::tempdir().unwrap();
        let workspace = MixProducerWorkspace::create_beside(normalized.path()).unwrap();
        let tool = ResolvedMixTool {
            program: PathBuf::from("/opt/pinned/bin/mix"),
            prefix_args: Vec::new(),
        };
        let command = ProducerCommand::mix(
            &tool,
            Path::new("/srv/ledger"),
            &workspace,
            &["deps.get", "--check-locked"],
        );
        assert_eq!(command.program, Path::new("/opt/pinned/bin/mix"));
        assert_eq!(
            command.args,
            ["deps.get", "--check-locked"].map(std::ffi::OsString::from)
        );
        assert_eq!(command.current_dir, Path::new("/srv/ledger"));
        assert_eq!(
            command.env.get(std::ffi::OsStr::new("MIX_ENV")),
            Some(&std::ffi::OsString::from("prod"))
        );
        assert_eq!(
            command.env.get(std::ffi::OsStr::new("MIX_BUILD_PATH")),
            Some(&workspace.build_path.as_os_str().to_owned())
        );
        assert_eq!(
            command.env.get(std::ffi::OsStr::new("MIX_DEPS_PATH")),
            Some(&workspace.deps_path.as_os_str().to_owned())
        );
        assert_eq!(
            command.env_remove,
            [std::ffi::OsString::from("MIX_BUILD_ROOT")]
        );

        let cache_root = tempfile::tempdir().unwrap();
        let cache = ProducerPackageCache {
            root: cache_root.path().to_path_buf(),
        };
        let cached = command
            .clone()
            .with_package_cache(Some(&cache), ProducerPackageManager::Mix);
        assert_eq!(
            cached.env.get(std::ffi::OsStr::new("HEX_HOME")),
            Some(&cache_root.path().join("hex").into_os_string())
        );

        let compile =
            ProducerCommand::mix(&tool, Path::new("/srv/ledger"), &workspace, &["compile"]);
        assert_eq!(compile.args, ["compile"].map(std::ffi::OsString::from));
        assert!(mix_deps_output_has_entries(
            b"* telemetry 1.4.1 (Hex package)\n"
        ));
        assert!(!mix_deps_output_has_entries(b""));
    }

    #[test]
    fn omitted_mix_tool_routes_through_the_current_dream_executable() {
        let normalized = tempfile::tempdir().unwrap();
        let workspace = MixProducerWorkspace::create_beside(normalized.path()).unwrap();
        let tool = resolve_mix_tool(
            Path::new("/unused"),
            None,
            &std::env::var_os("PATH").unwrap_or_default(),
        )
        .unwrap();
        let command =
            ProducerCommand::mix(&tool, Path::new("/srv/ledger"), &workspace, &["compile"]);

        assert_eq!(command.program, std::env::current_exe().unwrap());
        assert_eq!(
            command.args,
            ["mix", "compile"].map(std::ffi::OsString::from)
        );
        assert_eq!(
            tool.invocation(&["deps.get"]),
            format!(
                "{} mix deps.get",
                std::env::current_exe().unwrap().display()
            )
        );

        let explicit = resolve_mix_tool(
            Path::new("/srv/ledger"),
            Some(Path::new("tools/pinned-mix")),
            &std::env::var_os("PATH").unwrap_or_default(),
        )
        .unwrap();
        let command = ProducerCommand::mix(
            &explicit,
            Path::new("/srv/ledger"),
            &workspace,
            &["compile"],
        );
        assert_eq!(command.program, Path::new("/srv/ledger/tools/pinned-mix"));
        assert_eq!(command.args, ["compile"].map(std::ffi::OsString::from));
        assert_eq!(
            explicit.invocation(&["deps.get"]),
            "/srv/ledger/tools/pinned-mix deps.get"
        );
    }

    #[cfg(unix)]
    #[test]
    fn explicit_bare_mix_tool_resolves_before_dream_prepends_its_private_path() {
        let host = tempfile::tempdir().unwrap();
        let mix = host.path().join("mix");
        write_executable(&mix, "#!/bin/sh\nexit 0\n");
        let host_path = std::env::join_paths([host.path()]).unwrap();

        let resolved =
            resolve_mix_tool(Path::new("/unused"), Some(Path::new("mix")), &host_path).unwrap();

        assert_eq!(resolved.program, std::path::absolute(mix).unwrap());
        assert!(resolved.prefix_args.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn bare_producer_tool_must_be_executable() {
        let host = tempfile::tempdir().unwrap();
        std::fs::write(host.path().join("gleam"), b"not executable").unwrap();
        let host_path = std::env::join_paths([host.path()]).unwrap();

        let error = resolve_tool(
            Path::new("/unused"),
            Path::new("gleam"),
            &host_path,
            "Gleam",
        )
        .unwrap_err();

        assert!(error.to_string().contains("build-host PATH"));
    }

    #[test]
    fn producer_tool_cache_uses_xdg_then_home() {
        assert!(
            select_producer_tool_cache(Some(std::ffi::OsStr::new("local-cache")), None, None,)
                .unwrap()
                .is_absolute()
        );
        assert_eq!(
            select_producer_tool_cache(
                None,
                Some(std::ffi::OsStr::new("/var/cache/alice")),
                Some(std::ffi::OsStr::new("/home/alice")),
            )
            .unwrap(),
            Path::new("/var/cache/alice/dreamvm/tools")
        );
        assert_eq!(
            select_producer_tool_cache(None, None, Some(std::ffi::OsStr::new("/home/alice")),)
                .unwrap(),
            Path::new("/home/alice/.cache/dreamvm/tools")
        );
        let error = select_producer_tool_cache(None, None, None).unwrap_err();
        assert!(error.contains(PRODUCER_TOOL_CACHE_ENV));
    }

    #[test]
    fn producer_package_cache_is_explicit_and_cli_override_wins() {
        assert_eq!(select_producer_package_cache(None, None).unwrap(), None);

        let environment = std::ffi::OsStr::new("environment-cache");
        let selected = select_producer_package_cache(None, Some(environment))
            .unwrap()
            .unwrap();
        assert!(selected.is_absolute());
        assert!(selected.ends_with("environment-cache"));

        let selected =
            select_producer_package_cache(Some(Path::new("cli-cache")), Some(environment))
                .unwrap()
                .unwrap();
        assert!(selected.ends_with("cli-cache"));
        assert!(!selected.ends_with("environment-cache"));

        let error =
            select_producer_package_cache(None, Some(std::ffi::OsStr::new(""))).unwrap_err();
        assert!(error.contains(PRODUCER_PACKAGE_CACHE_ENV));
    }

    #[cfg(unix)]
    #[test]
    fn omitted_tool_is_pinned_cached_and_reused_without_the_host_install() {
        let host = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let gleam = host.path().join("gleam");
        write_executable(&gleam, "#!/bin/sh\necho 'gleam 1.16.0'\n");
        let path = std::env::join_paths([host.path()]).unwrap();

        let acquired =
            resolve_pinned_tool_from(&GLEAM_TOOL, cache.path(), Some(&gleam), &path).unwrap();
        assert!(acquired.starts_with(cache.path().join("objects/sha256")));
        assert_eq!(
            std::fs::read(&acquired).unwrap(),
            std::fs::read(&gleam).unwrap()
        );

        std::fs::remove_file(&gleam).unwrap();
        let reused = resolve_pinned_tool_from(&GLEAM_TOOL, cache.path(), None, &path).unwrap();
        assert_eq!(reused, acquired);
    }

    #[cfg(unix)]
    #[test]
    fn corrupted_cached_tool_fails_with_an_offline_recovery_hint() {
        let host = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let gleam = host.path().join("gleam");
        write_executable(&gleam, "#!/bin/sh\necho 'gleam 1.16.0'\n");
        let path = std::env::join_paths([host.path()]).unwrap();
        let acquired =
            resolve_pinned_tool_from(&GLEAM_TOOL, cache.path(), Some(&gleam), &path).unwrap();
        std::fs::write(&acquired, b"damaged").unwrap();

        let error = resolve_pinned_tool(&GLEAM_TOOL, cache.path(), None, &path, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("cached entry is unusable"), "{error}");
        assert!(error.contains("SHA-256"), "{error}");
        assert!(error.contains("mise install"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn offline_acquisition_rejects_a_host_tool_that_does_not_match_the_pin() {
        let host = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let gleam = host.path().join("gleam");
        write_executable(&gleam, "#!/bin/sh\necho 'gleam 1.15.0'\n");
        let path = std::env::join_paths([host.path()]).unwrap();

        let error = resolve_pinned_tool(&GLEAM_TOOL, cache.path(), Some(&gleam), &path, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("pinned version 1.16.0"), "{error}");
        assert!(error.contains("gleam 1.15.0"), "{error}");
        assert!(std::fs::read_dir(cache.path()).unwrap().next().is_none());
    }

    #[test]
    fn producer_tool_versions_come_from_the_repository_pins() {
        assert_eq!(pinned_tool_version("rebar").as_deref(), Some("3.25.1"));
        assert_eq!(pinned_tool_version("gleam").as_deref(), Some("1.16.0"));
    }

    #[test]
    fn pinned_tool_downloads_name_an_official_checked_asset() {
        let rebar = remote_tool_artifact(&REBAR3_TOOL, "3.25.1");
        if std::env::consts::OS == "windows" {
            assert!(rebar.is_err());
        } else {
            let rebar = rebar.unwrap();
            assert_eq!(rebar.payload, RemotePayload::Executable);
            assert!(rebar.url.starts_with("https://github.com/erlang/rebar3/"));
            assert_eq!(rebar.sha256.len(), 64);
        }

        let gleam = remote_tool_artifact(&GLEAM_TOOL, "1.16.0");
        if matches!(std::env::consts::ARCH, "x86_64" | "aarch64")
            && matches!(std::env::consts::OS, "linux" | "macos" | "windows")
        {
            let gleam = gleam.unwrap();
            assert!(
                gleam
                    .url
                    .starts_with("https://github.com/gleam-lang/gleam/")
            );
            assert_eq!(gleam.sha256.len(), 64);
        } else {
            assert!(gleam.is_err());
        }
    }

    #[test]
    fn gleam_tarball_extraction_reads_only_the_named_regular_file() {
        use std::io::Write as _;

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        {
            let mut archive = tar::Builder::new(&mut encoder);
            let bytes = b"gleam compiler";
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            archive
                .append_data(&mut header, "gleam", bytes.as_slice())
                .unwrap();
            archive.finish().unwrap();
        }
        encoder.flush().unwrap();
        let tarball = encoder.finish().unwrap();

        assert_eq!(
            extract_remote_tool(&GLEAM_TOOL, RemotePayload::TarGz, &tarball).unwrap(),
            b"gleam compiler"
        );
    }

    #[test]
    fn gleam_zip_extraction_reads_only_the_named_regular_file() {
        use std::io::Write as _;

        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive
            .start_file(
                format!("gleam{}", std::env::consts::EXE_SUFFIX),
                zip::write::FileOptions::default(),
            )
            .unwrap();
        archive.write_all(b"gleam compiler").unwrap();
        let archive = archive.finish().unwrap().into_inner();

        assert_eq!(
            extract_remote_tool(&GLEAM_TOOL, RemotePayload::Zip, &archive).unwrap(),
            b"gleam compiler"
        );
    }

    #[test]
    fn remote_tool_download_has_a_bounded_http_body() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntool")
                .unwrap();
        });

        assert_eq!(
            download_remote_tool(&format!("http://{address}/tool")).unwrap(),
            b"tool"
        );
        server.join().unwrap();
    }

    #[test]
    fn rebar3_and_gleam_command_plans_are_structured() {
        let cache_root = tempfile::tempdir().unwrap();
        let cache = ProducerPackageCache {
            root: cache_root.path().to_path_buf(),
        };
        let rebar = ProducerCommand::rebar3(
            PathBuf::from("/opt/rebar3"),
            Path::new("/srv/ledger"),
            "default",
        );
        assert_eq!(rebar.args, ["compile"].map(std::ffi::OsString::from));
        assert_eq!(rebar.current_dir, Path::new("/srv/ledger"));
        assert!(rebar.env.is_empty());
        assert_eq!(
            rebar.env_remove,
            [std::ffi::OsString::from("REBAR_BASE_DIR")]
        );
        let cached_rebar = rebar
            .clone()
            .with_package_cache(Some(&cache), ProducerPackageManager::Rebar3);
        assert_eq!(
            cached_rebar
                .env
                .get(std::ffi::OsStr::new("REBAR_CACHE_DIR")),
            Some(&cache_root.path().join("rebar3").into_os_string())
        );

        let prod =
            ProducerCommand::rebar3(PathBuf::from("rebar3"), Path::new("/srv/ledger"), "prod");
        assert_eq!(
            prod.args,
            ["as", "prod", "compile"].map(std::ffi::OsString::from)
        );

        let gleam = ProducerCommand::gleam(PathBuf::from("/opt/gleam"), Path::new("/srv/rules"));
        assert_eq!(
            gleam.args,
            ["export", "erlang-shipment"].map(std::ffi::OsString::from)
        );
        assert_eq!(gleam.current_dir, Path::new("/srv/rules"));
        assert!(gleam.env.is_empty());
        let cached_gleam = gleam.with_package_cache(Some(&cache), ProducerPackageManager::Gleam);
        assert_eq!(
            cached_gleam.env.get(std::ffi::OsStr::new("XDG_CACHE_HOME")),
            Some(&cache_root.path().as_os_str().to_owned())
        );
    }

    #[cfg(unix)]
    #[test]
    fn rebar3_clean_copy_produces_an_ordered_application_graph_with_priv() {
        let Some(tool) = pinned_rebar3() else {
            eprintln!("skip: pinned rebar3 from the mise Elixir install is unavailable");
            return;
        };
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build-projects/rebar3");
        let project = tempfile::tempdir().unwrap();
        copy_tree(&source, project.path());
        let lock_before = std::fs::read(project.path().join("rebar.lock")).unwrap();
        let normalized = tempfile::tempdir().unwrap();

        let applications = run_rebar3_producer(
            &Rebar3ProjectSection {
                project: project.path().to_path_buf(),
                tool: Some(tool),
                profile: "default".to_string(),
                timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            },
            Path::new("/unused"),
            normalized.path(),
            &std::env::var_os("PATH").unwrap_or_default(),
            &std::env::var_os("PATH").unwrap_or_default(),
            None,
        )
        .unwrap();

        assert_eq!(
            applications
                .iter()
                .map(|application| application.name.as_str())
                .collect::<Vec<_>>(),
            ["dream_rebar_dep", "dream_rebar_fixture"]
        );
        assert_canonical_packer_accepts(&applications);
        assert!(
            normalized
                .path()
                .join("dream_rebar_fixture/priv/message.txt")
                .is_file()
        );
        assert_eq!(
            std::fs::read(project.path().join("rebar.lock")).unwrap(),
            lock_before
        );
    }

    #[cfg(unix)]
    #[test]
    fn gleam_clean_copy_exports_locked_dependencies_and_priv() {
        let Some(tool) = mise_tool("gleam") else {
            eprintln!("skip: pinned Gleam tool is unavailable");
            return;
        };
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build-projects/gleam");
        let fixture = tempfile::tempdir().unwrap();
        copy_tree(&source, fixture.path());
        let project = fixture.path().join("app");
        let lock_before = std::fs::read(project.join("manifest.toml")).unwrap();
        let normalized = tempfile::tempdir().unwrap();

        let applications = run_gleam_producer(
            &GleamProjectSection {
                project: project.clone(),
                tool: Some(tool),
                timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            },
            Path::new("/unused"),
            normalized.path(),
            &std::env::var_os("PATH").unwrap_or_default(),
            &std::env::var_os("PATH").unwrap_or_default(),
            None,
        )
        .unwrap();

        assert_eq!(
            applications
                .iter()
                .map(|application| application.name.as_str())
                .collect::<Vec<_>>(),
            [
                "dream_gleam_dep",
                "dream_gleam_fixture",
                "gleam_erlang",
                "gleam_otp",
                "gleam_stdlib"
            ]
        );
        assert_canonical_packer_accepts(&applications);
        assert!(
            normalized
                .path()
                .join("dream_gleam_fixture/priv/message.txt")
                .is_file()
        );
        assert_eq!(
            std::fs::read(project.join("manifest.toml")).unwrap(),
            lock_before
        );
    }

    #[test]
    fn mix_discovery_is_deterministic_and_uses_app_identity() {
        let project = tempfile::tempdir().unwrap();
        let normalized = tempfile::tempdir().unwrap();
        for (name, version) in [("zebra", "2.0.0"), ("ant", "1.0.0")] {
            let ebin = project
                .path()
                .join("_build/prod/lib")
                .join(name)
                .join("ebin");
            std::fs::create_dir_all(&ebin).unwrap();
            std::fs::write(
                ebin.join(format!("{name}.app")),
                format!(
                    "{{application, {name}, [{{vsn, \"{version}\"}}, {{modules, [{name}]}}]}}."
                ),
            )
            .unwrap();
            std::fs::write(ebin.join(format!("{name}.beam")), b"FOR1fixture").unwrap();
        }
        let consolidated = project.path().join("_build/prod/lib/ant/consolidated");
        std::fs::create_dir_all(&consolidated).unwrap();
        std::fs::write(consolidated.join("Elixir.Protocol.beam"), b"FOR1protocol").unwrap();
        let applications =
            discover_mix_applications(&project.path().join("_build/prod"), normalized.path())
                .unwrap();
        assert_eq!(
            applications
                .iter()
                .map(|application| (application.name.as_str(), application.version.as_str()))
                .collect::<Vec<_>>(),
            vec![("ant", "1.0.0"), ("zebra", "2.0.0")]
        );
        assert!(
            normalized
                .path()
                .join("ant/ebin/Elixir.Protocol.beam")
                .is_file()
        );
    }

    #[cfg(unix)]
    #[test]
    fn mix_producer_isolates_build_dependencies_and_package_objects() {
        let project = tempfile::tempdir().unwrap();
        let normalized = tempfile::tempdir().unwrap();
        let package_root = tempfile::tempdir().unwrap();
        let package_cache = ProducerPackageCache {
            root: package_root.path().to_path_buf(),
        };
        std::fs::write(
            project.path().join("mix.exs"),
            "defmodule Probe.MixProject do\nend\n",
        )
        .unwrap();
        write_compiled_application(project.path(), "ambient_state");
        std::fs::create_dir_all(project.path().join("deps/ambient_state")).unwrap();

        let mix = project.path().join("mix-fixture");
        write_executable(
            &mix,
            r#"#!/bin/sh
if [ "$1 $2" = "deps --all" ]; then
  exit 0
fi
if [ "$1" = "compile" ]; then
  if [ -z "$MIX_BUILD_PATH" ] || [ -z "$MIX_DEPS_PATH" ]; then
    printf 'DREAM did not provide isolated Mix paths\n' >&2
    exit 41
  fi
  if [ -z "$HEX_HOME" ]; then
    printf 'DREAM did not provide an isolated Hex package cache\n' >&2
    exit 43
  fi
  case "$MIX_BUILD_PATH:$MIX_DEPS_PATH" in
    *"$PWD"*)
      printf 'Mix paths point into the source project\n' >&2
      exit 42
      ;;
  esac
  mkdir -p "$MIX_BUILD_PATH/lib/probe/ebin"
  printf '{application, probe, [{vsn, "1.0.0"}, {modules, [probe]}]}.' > "$MIX_BUILD_PATH/lib/probe/ebin/probe.app"
  printf FOR1fixture > "$MIX_BUILD_PATH/lib/probe/ebin/probe.beam"
fi
"#,
        );

        let applications = run_mix_producer(
            &MixProjectSection {
                project: project.path().to_path_buf(),
                tool: Some(mix),
                timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            },
            Path::new("/unused"),
            normalized.path(),
            &std::env::var_os("PATH").unwrap_or_default(),
            &std::env::var_os("PATH").unwrap_or_default(),
            Some(&package_cache),
        )
        .unwrap();

        assert_eq!(
            applications
                .iter()
                .map(|application| application.name.as_str())
                .collect::<Vec<_>>(),
            ["probe"]
        );
        assert!(
            project
                .path()
                .join("_build/prod/lib/ambient_state")
                .is_dir()
        );
        assert!(project.path().join("deps/ambient_state").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn mix_producer_accepts_a_reviewed_lock_without_git_metadata() {
        let project = tempfile::tempdir().unwrap();
        let normalized = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join("mix.exs"),
            "defmodule Probe.MixProject do\nend\n",
        )
        .unwrap();
        std::fs::write(project.path().join("mix.lock"), "%{}\n").unwrap();
        write_compiled_application(project.path(), "probe");
        let mix = project.path().join("mix-fixture");
        write_executable(
            &mix,
            r#"#!/bin/sh
if [ "$1 $2" = "deps --all" ]; then
  echo '* telemetry'
elif [ "$1" = "compile" ]; then
  mkdir -p "$MIX_BUILD_PATH/lib/probe/ebin"
  printf '{application, probe, [{vsn, "1.0.0"}, {modules, [probe]}]}.' > "$MIX_BUILD_PATH/lib/probe/ebin/probe.app"
  printf FOR1fixture > "$MIX_BUILD_PATH/lib/probe/ebin/probe.beam"
fi
"#,
        );

        let applications = run_mix_producer(
            &MixProjectSection {
                project: project.path().to_path_buf(),
                tool: Some(mix),
                timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            },
            Path::new("/unused"),
            normalized.path(),
            &std::env::var_os("PATH").unwrap_or_default(),
            &std::env::var_os("PATH").unwrap_or_default(),
            None,
        )
        .unwrap();

        assert_eq!(applications[0].name, "probe");
        assert_eq!(
            std::fs::read(project.path().join("mix.lock")).unwrap(),
            b"%{}\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_dependency_inspection_is_not_hidden_by_partial_output() {
        let project = tempfile::tempdir().unwrap();
        let mix = project.path().join("mix-fixture");
        write_executable(&mix, "#!/bin/sh\necho '* partial dependency'\nexit 17\n");

        let tool = ResolvedMixTool {
            program: mix,
            prefix_args: Vec::new(),
        };
        let normalized = tempfile::tempdir().unwrap();
        let workspace = MixProducerWorkspace::create_beside(normalized.path()).unwrap();
        let error = mix_project_has_dependencies(
            &tool,
            project.path(),
            &workspace,
            crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            &std::env::var_os("PATH").unwrap_or_default(),
            None,
        )
        .unwrap_err();

        assert!(error.to_string().contains("failed with"));
        assert!(error.to_string().contains("partial dependency"));
    }

    #[cfg(unix)]
    #[test]
    fn missing_mix_lock_names_the_resolved_recovery_command() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("mix.exs"), "# fixture\n").unwrap();
        let mix = project.path().join("private-mix");
        write_executable(&mix, "#!/bin/sh\nprintf '* local_dependency 1.0.0\\n'\n");
        let normalized = tempfile::tempdir().unwrap();

        let error = run_mix_producer(
            &MixProjectSection {
                project: project.path().to_path_buf(),
                tool: Some(mix.clone()),
                timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            },
            Path::new("/unused"),
            normalized.path(),
            &std::env::var_os("PATH").unwrap_or_default(),
            &std::env::var_os("PATH").unwrap_or_default(),
            None,
        )
        .unwrap_err()
        .to_string();

        assert!(
            error.contains(&format!("run `{} deps.get`", mix.display())),
            "{error}"
        );
        assert!(!error.contains("run `mix deps.get`"), "{error}");
    }

    #[test]
    fn missing_gleam_manifest_names_the_resolved_recovery_command() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("gleam.toml"), "name = \"probe\"\n").unwrap();
        let gleam = project.path().join("private-gleam");
        let normalized = tempfile::tempdir().unwrap();

        let error = run_gleam_producer(
            &GleamProjectSection {
                project: project.path().to_path_buf(),
                tool: Some(gleam.clone()),
                timeout_seconds: crate::build_cmd::DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            },
            Path::new("/unused"),
            normalized.path(),
            &std::env::var_os("PATH").unwrap_or_default(),
            &std::env::var_os("PATH").unwrap_or_default(),
            None,
        )
        .unwrap_err()
        .to_string();

        assert!(
            error.contains(&format!("run `{} deps download`", gleam.display())),
            "{error}"
        );
        assert!(!error.contains("run `gleam deps download`"), "{error}");
    }

    #[test]
    fn missing_producer_tool_error_points_to_the_manifest_override() {
        let fixture = tempfile::tempdir().unwrap();
        let command = ProducerCommand {
            program: fixture.path().join("missing-mix"),
            args: vec![std::ffi::OsString::from("compile")],
            current_dir: fixture.path().to_path_buf(),
            env: Default::default(),
            env_remove: Vec::new(),
        };

        let error = execute_producer_command(
            &command,
            ProducerExecution::new(std::time::Duration::from_secs(1), 1024),
        )
        .unwrap_err();
        let error = error.to_string();
        assert!(error.contains("cannot run"), "{error}");
        assert!(error.contains("[[beam_projects]]"), "{error}");
        assert!(error.contains("`tool`"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn producer_deadline_stops_the_child_and_its_process_group() {
        let fixture = tempfile::tempdir().unwrap();
        let tool = fixture.path().join("slow-producer");
        let descendant_marker = fixture.path().join("descendant-survived");
        write_executable(
            &tool,
            "#!/bin/sh\n(sleep 1; printf survived > \"$1\") &\nprintf before-timeout\nprintf error-before-timeout >&2\nsleep 30\n",
        );
        let command = ProducerCommand {
            program: tool,
            args: vec![descendant_marker.as_os_str().to_owned()],
            current_dir: fixture.path().to_path_buf(),
            env: Default::default(),
            env_remove: Vec::new(),
        };

        let started = std::time::Instant::now();
        let error = execute_producer_command(
            &command,
            ProducerExecution::new(std::time::Duration::from_millis(100), 1024),
        )
        .unwrap_err();

        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(
            error.to_string().contains("timed out after 100 ms"),
            "{error}"
        );
        assert!(error.to_string().contains("before-timeout"));
        assert!(error.to_string().contains("error-before-timeout"));
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(
            !descendant_marker.exists(),
            "the timed-out producer left a descendant running"
        );
    }

    #[cfg(unix)]
    #[test]
    fn noisy_producer_keeps_bounded_head_and_tail_diagnostics() {
        let fixture = tempfile::tempdir().unwrap();
        let tool = fixture.path().join("noisy-producer");
        write_executable(
            &tool,
            "#!/bin/sh\nprintf stdout-head-\ni=0; while [ $i -lt 200 ]; do printf x; i=$((i + 1)); done\nprintf '%s' '-stdout-tail'\nprintf stderr-head- >&2\ni=0; while [ $i -lt 200 ]; do printf y >&2; i=$((i + 1)); done\nprintf '%s' '-stderr-tail' >&2\nexit 17\n",
        );
        let command = ProducerCommand {
            program: tool,
            args: Vec::new(),
            current_dir: fixture.path().to_path_buf(),
            env: Default::default(),
            env_remove: Vec::new(),
        };

        let output = execute_producer_command(
            &command,
            ProducerExecution::new(std::time::Duration::from_secs(2), 64),
        )
        .unwrap();
        assert!(output.stdout.retained_len() <= 64);
        assert!(output.stderr.retained_len() <= 64);

        let error = producer_command_failure(&command, &output).to_string();
        assert!(error.contains("stdout-head"), "{error}");
        assert!(error.contains("stdout-tail"), "{error}");
        assert!(error.contains("stderr-head"), "{error}");
        assert!(error.contains("stderr-tail"), "{error}");
        assert!(error.contains("bytes omitted"), "{error}");
        assert!(error.contains("64-byte capture limit"), "{error}");
    }

    #[test]
    fn mix_discovery_rejects_incomplete_and_native_outputs() {
        let project = tempfile::tempdir().unwrap();
        let normalized = tempfile::tempdir().unwrap();
        let root = project.path().join("_build/prod/lib/probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        let build_path = project.path().join("_build/prod");
        let incomplete = discover_mix_applications(&build_path, normalized.path()).unwrap_err();
        assert!(incomplete.to_string().contains("no compiled ebin/*.beam"));

        std::fs::write(root.join("ebin/probe.beam"), b"FOR1fixture").unwrap();
        std::fs::create_dir_all(root.join("priv")).unwrap();
        std::fs::write(root.join("priv/probe.so"), b"native").unwrap();
        let native = discover_mix_applications(&build_path, normalized.path()).unwrap_err();
        assert!(native.to_string().contains("unsupported native asset"));
    }

    #[cfg(unix)]
    #[test]
    fn mix_discovery_rejects_an_executable_port_behind_a_priv_link() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let project = tempfile::tempdir().unwrap();
        let normalized = tempfile::tempdir().unwrap();
        let root = project.path().join("_build/prod/lib/probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(root.join("ebin/probe.beam"), b"FOR1fixture").unwrap();

        let priv_target = project.path().join("priv-target");
        std::fs::create_dir_all(&priv_target).unwrap();
        let executable = priv_target.join("worker");
        std::fs::write(&executable, b"#!/bin/sh\n").unwrap();
        let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&executable, permissions).unwrap();
        symlink(&priv_target, root.join("priv")).unwrap();

        let error =
            discover_mix_applications(&project.path().join("_build/prod"), normalized.path())
                .unwrap_err();
        assert!(error.to_string().contains("unsupported native asset"));
        assert!(error.to_string().contains("worker"));
    }

    #[test]
    fn mix_lock_snapshot_detects_mutation() {
        let project = tempfile::tempdir().unwrap();
        let lock = project.path().join("mix.lock");
        std::fs::write(&lock, b"%{}\n").unwrap();
        let before = std::fs::read(&lock).unwrap();
        ensure_lock_unchanged(&lock, Some(&before), "Mix").unwrap();
        std::fs::write(&lock, b"%{changed: true}\n").unwrap();
        let error = ensure_lock_unchanged(&lock, Some(&before), "Mix").unwrap_err();
        assert!(error.to_string().contains("restore the lock"));
    }
}
