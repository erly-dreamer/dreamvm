//! Run DREAM inside a Rust program.
//!
//! The host owns `main()` and process lifetime. [`Vm`] owns the scheduler
//! thread, and [`Vm::node`] provides the typed handle used to call into it.
//!
//! ```no_run
//! use dreamvm_host_runtime::{Vm, VmConfig};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let vm = Vm::start_blocking(VmConfig::new())?;
//!     let _node = vm.node(); // the same `Node` handle the off-VM callers use
//!
//!     // ... the host app runs; Rust processes spawn via `node.spawn_*`,
//!     //     native gen_servers supervise, typed calls route ...
//!
//!     let outcome = vm.stop_blocking();
//!     println!("DREAM stopped: {outcome:?}");
//!     Ok(())
//! }
//! ```
//!
//! [`VmConfig::new`] starts one local scheduler with an empty BEAM code path.
//! Use [`SchedulerTopology`](crate::SchedulerTopology) when BEAM work should
//! run across several scheduler workers.
//! Add OTP-style library directories with [`VmConfig::library_dir`] when
//! BEAM modules need to be loadable, or install an immutable runtime payload
//! with [`VmConfig::runtime_bundle`]. The VM takes a one-time host
//! environment snapshot by default; [`VmConfig::beam_environment`] selects
//! an empty or explicit environment instead. [`VmConfig::child_commands`]
//! makes selected child tools resolve to the embedding executable without
//! changing the Rust process environment. Distribution, EPMD, and signal
//! handling are not installed implicitly. OTP and Elixir runtime profiles boot
//! their base applications; [`VmConfig::start_application`] starts
//! application code from either a bundle or filesystem code path.
//!
//! # Runtime ownership
//!
//! DREAM owns a Tokio runtime by default. A host may lend one with
//! [`VmConfig::tokio_handle`]; that runtime must outlive the [`Vm`]. DREAM
//! does not replace the host's global allocator.
//!
//! `Vm::start_blocking` and `Vm::stop_blocking` accept ordinary OS threads
//! and `tokio::task::spawn_blocking`. Startup constructs the VM on a dedicated
//! thread with the scheduler's stack size. A direct call from a
//! multi-thread Tokio task hands its worker off for the duration. A direct call
//! on a current-thread runtime, DREAM scheduler slot, or fiber panics. Prefer
//! [`Vm::start`] and [`Vm::stop`] in async code.
//!
//! # Limits
//!
//! - Multiple local VMs may coexist in one process, but this does not configure
//!   distribution or turn them into a cluster.
//! - [`Vm::stop`] drains registered application masters, but detached and
//!   unsupervised processes are outside that contract.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::boot_error::{BeamBootError, BootError};
use crate::child_commands::{ChildCommandGuard, ChildCommandPolicy, install_child_commands};
use crate::node::Node;
use crate::process_tier::DEFAULT_THREAD_CEILING;
pub use crate::scheduler_runtime::ShutdownOutcome;
use crate::scheduler_runtime::{
    RuntimeService, SchedulerRuntime, SchedulerRuntimeService, SchedulerRuntimeStartError,
};

/// An immutable set of already-built OTP applications for one embedded VM.
pub use dreamvm_code_server::ApplicationBundle;
/// Validation failure while binding an already-built application archive.
pub use dreamvm_code_server::ApplicationBundleError;
/// Invalid structure in a parsed OTP boot script.
pub use dreamvm_code_server::BootScriptError;
/// One validated OTP application archive, ready to add to an
/// [`ApplicationBundle`].
pub use dreamvm_code_server::EmbeddedApplication;
/// Immutable per-VM runtime content and its explicit selection.
pub use dreamvm_code_server::{
    RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeProfile,
};
/// Failure while reading the `kernel.app` descriptor required for OTP boot.
pub use dreamvm_sched::AppKeysLoadError;
/// Failure produced while the live BEAM boot driver executes application
/// startup instructions.
pub use dreamvm_sched::BootExecError;

/// Initial environment visible to BEAM code and VM-spawned child programs.
///
/// The default, [`BeamEnvironment::host_snapshot`], snapshots the host process's
/// native environment when [`Vm::start`] is called. Use [`Self::empty`] for
/// isolation or [`Self::from_pairs`] for a deterministic replacement:
///
/// ```
/// use dreamvm_host_runtime::{BeamEnvironment, VmConfig};
///
/// let environment = BeamEnvironment::from_pairs([
///     ("APP_MODE", "test"),
///     ("LANG", "C"),
/// ])?;
/// let config = VmConfig::new().beam_environment(environment);
/// # Ok::<(), dreamvm_host_runtime::BeamEnvironmentError>(())
/// ```
///
/// BEAM `os:getenv`, `os:putenv`, and `os:unsetenv` operate on this VM-owned
/// copy. Programs launched by BEAM ports or `os:cmd` inherit its current
/// contents. Direct Rust code, including NIF code that calls [`mod@std::env`],
/// continues to see the host process environment; VM mutations never change it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BeamEnvironment {
    source: BeamEnvironmentSource,
}

/// Why an explicit BEAM environment could not be constructed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BeamEnvironmentError {
    /// Portable child-process environments require a non-empty key.
    #[error("BEAM environment keys must not be empty")]
    EmptyKey,
    /// Environment keys cannot contain the key/value separator.
    #[error("BEAM environment key {key:?} contains '='")]
    KeyContainsEquals {
        /// The rejected key.
        key: std::ffi::OsString,
    },
    /// OS child-process APIs cannot represent a NUL in an environment key.
    #[error("BEAM environment key contains a NUL byte")]
    KeyContainsNul,
    /// OS child-process APIs cannot represent a NUL in an environment value.
    #[error("BEAM environment value for {key:?} contains a NUL byte")]
    ValueContainsNul {
        /// The key whose value was rejected.
        key: std::ffi::OsString,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum BeamEnvironmentSource {
    #[default]
    HostSnapshot,
    Explicit(Vec<(std::ffi::OsString, std::ffi::OsString)>),
}

impl BeamEnvironment {
    /// Snapshot the host process environment when [`Vm::start`] is called.
    #[must_use]
    pub fn host_snapshot() -> Self {
        Self::default()
    }

    /// Start with no environment variables.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            source: BeamEnvironmentSource::Explicit(Vec::new()),
        }
    }

    /// Start with an explicit replacement set of environment variables.
    ///
    /// This does not merge with the host environment. If a key occurs more
    /// than once, its last value wins.
    ///
    /// # Errors
    ///
    /// Returns [`BeamEnvironmentError`] when a key is empty, contains `=` or a
    /// NUL byte, or when a value contains a NUL byte. Those inputs cannot be
    /// represented portably by the child-process environment APIs that consume
    /// this set.
    pub fn from_pairs<I, K, V>(pairs: I) -> Result<Self, BeamEnvironmentError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<std::ffi::OsString>,
        V: Into<std::ffi::OsString>,
    {
        let pairs = pairs
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .map(|(key, value)| {
                validate_environment_pair(&key, &value)?;
                Ok((key, value))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            source: BeamEnvironmentSource::Explicit(pairs),
        })
    }

    fn store(&self) -> Arc<dreamvm_resources::env_store::EnvStore> {
        let store = match &self.source {
            BeamEnvironmentSource::HostSnapshot => {
                dreamvm_resources::env_store::EnvStore::from_host()
            }
            BeamEnvironmentSource::Explicit(pairs) => {
                dreamvm_resources::env_store::EnvStore::from_pairs(pairs.iter().cloned())
            }
        };
        Arc::new(store)
    }
}

fn validate_environment_pair(
    key: &std::ffi::OsStr,
    value: &std::ffi::OsStr,
) -> Result<(), BeamEnvironmentError> {
    if key.is_empty() {
        return Err(BeamEnvironmentError::EmptyKey);
    }
    if native_string_contains(key, 0) {
        return Err(BeamEnvironmentError::KeyContainsNul);
    }
    if native_string_contains(key, b'=' as u32) {
        return Err(BeamEnvironmentError::KeyContainsEquals { key: key.into() });
    }
    if native_string_contains(value, 0) {
        return Err(BeamEnvironmentError::ValueContainsNul { key: key.into() });
    }
    Ok(())
}

#[cfg(unix)]
fn native_string_contains(value: &std::ffi::OsStr, needle: u32) -> bool {
    use std::os::unix::ffi::OsStrExt;

    u8::try_from(needle)
        .ok()
        .is_some_and(|needle| value.as_bytes().contains(&needle))
}

#[cfg(windows)]
fn native_string_contains(value: &std::ffi::OsStr, needle: u32) -> bool {
    use std::os::windows::ffi::OsStrExt;

    u16::try_from(needle)
        .ok()
        .is_some_and(|needle| value.encode_wide().any(|unit| unit == needle))
}

#[cfg(not(any(unix, windows)))]
fn native_string_contains(value: &std::ffi::OsStr, needle: u32) -> bool {
    char::from_u32(needle).is_some_and(|needle| value.to_string_lossy().contains(needle))
}

/// The deterministic set of missing targets reported by embedded VM boot.
///
/// Each target uses the canonical [`erly_symbols::Mfa`] identity type. Targets
/// are sorted by module, function, and arity. Use [`Self::iter`] or
/// [`Self::as_slice`] to build application-specific diagnostics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeImportTargets(Vec<erly_symbols::Mfa>);

impl NativeImportTargets {
    pub(crate) fn from_registrations(
        registrations: impl IntoIterator<Item = &'static dreamvm_nif::imports::BeamImportRegistration>,
    ) -> Self {
        let mut targets = registrations
            .into_iter()
            .map(|registration| {
                erly_symbols::Mfa::new(
                    erly_symbols::Atom::known(registration.module),
                    erly_symbols::Atom::known(registration.function),
                    registration.arity,
                )
            })
            .collect::<Vec<_>>();
        targets.sort_unstable();
        targets.dedup();
        Self(targets)
    }

    /// Borrow the missing targets in deterministic order.
    #[must_use]
    pub fn as_slice(&self) -> &[erly_symbols::Mfa] {
        &self.0
    }

    /// Iterate over missing targets in deterministic order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &erly_symbols::Mfa> {
        self.0.iter()
    }

    /// Return the number of missing targets.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Return whether no targets are missing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for NativeImportTargets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, target) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            target.fmt(f)?;
        }
        Ok(())
    }
}

impl<'a> IntoIterator for &'a NativeImportTargets {
    type Item = &'a erly_symbols::Mfa;
    type IntoIter = std::slice::Iter<'a, erly_symbols::Mfa>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl IntoIterator for NativeImportTargets {
    type Item = erly_symbols::Mfa;
    type IntoIter = std::vec::IntoIter<erly_symbols::Mfa>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

type RuntimeServiceError = Box<dyn std::error::Error + Send + Sync>;
type RuntimeServicePreflight =
    dyn Fn(crate::SchedulerTopology) -> Result<(), RuntimeServiceError> + Send + Sync;
type RuntimeServiceBuilder = dyn Fn(
        &mut dreamvm_sched::Scheduler,
        &tokio::runtime::Handle,
    ) -> Result<RuntimeService, RuntimeServiceError>
    + Send
    + Sync;

#[derive(Clone)]
struct RuntimeServiceFactory {
    preflight: Arc<RuntimeServicePreflight>,
    build: Arc<RuntimeServiceBuilder>,
}

/// Programmatic boot configuration for [`Vm::start`].
///
/// [`VmConfig::new`] starts with one local scheduler and an empty BEAM code
/// path. It snapshots the host environment at [`Vm::start`]. Builder methods
/// select the host runtime, code path, BEAM environment, atom and process
/// limits, and shutdown policy the application needs. By default the resulting
/// [`Vm`] owns its Tokio runtime; [`VmConfig::tokio_handle`] borrows one from
/// the host instead.
#[derive(Clone)]
pub struct VmConfig {
    /// Checked BEAM scheduler-worker counts for this VM.
    scheduler_topology: crate::SchedulerTopology,
    /// A host-lent tokio runtime handle. `Some` selects the host-owns-the-runtime
    /// mode; `None` (default) makes DREAM own its runtime.
    tokio_handle: Option<tokio::runtime::Handle>,
    /// The thread-tier pool ceiling: the maximum number of concurrent
    /// [`Node::spawn_process`] OS-thread processes before a spawn is refused.
    thread_ceiling: usize,
    /// VM-local atom admission limit.
    atom_limit: dreamvm_atom_table::AtomLimit,
    /// VM-wide live-process admission limit.
    process_limit: dreamvm_process::ProcessLimit,
    /// VM-wide retained cleanup budget for abandoned distributed spawns.
    distributed_spawn_cleanup_limit: dreamvm_process::DistributedSpawnCleanupLimit,
    /// VM-wide defaults for pending messages and signals.
    pending_work_limits: dreamvm_process::PendingWorkLimits,
    /// OTP-style library directories whose `<app>/ebin` children feed the code
    /// path. An empty list adds no filesystem code path; a runtime bundle may
    /// still supply BEAM modules.
    library_dirs: Vec<PathBuf>,
    /// Immutable runtime content linked into or supplied by the host.
    runtime_bundle: RuntimeBundle,
    /// Applications the embedder explicitly asked OTP to start after the
    /// runtime profile's own base applications.
    start_applications: Vec<String>,
    /// Initial VM-owned environment.
    beam_environment: BeamEnvironment,
    /// Command names which VM-spawned programs resolve to this executable.
    child_commands: Option<ChildCommandPolicy>,
    /// Native-import reload posture for this VM.
    strict_imports: bool,
    /// Whether this VM is constructed with the pillar-3 virtual-clock test
    /// capability. Default `false`: a production VM installs no virtual clock,
    /// so every time read keeps its real-OS path and [`Vm::test_clock`] refuses.
    virtual_clock_capable: bool,
    /// Explicit overall shutdown deadline. `None` lets the kernel
    /// `shutdown_timeout` environment value win, then falls back to five seconds.
    shutdown_timeout: Option<Duration>,
    /// Higher-layer VM service construction, kept out of the application facade.
    runtime_service_factories: Vec<RuntimeServiceFactory>,
}

impl VmConfig {
    /// Configure one local scheduler with an empty BEAM code path.
    ///
    /// DREAM owns the Tokio runtime unless [`Self::tokio_handle`] supplies one.
    /// No distribution, EPMD client, signal handler, or BEAM library path is
    /// installed implicitly.
    #[must_use]
    pub fn new() -> Self {
        Self {
            scheduler_topology: crate::SchedulerTopology::single(),
            tokio_handle: None,
            thread_ceiling: DEFAULT_THREAD_CEILING,
            atom_limit: dreamvm_atom_table::AtomLimit::default(),
            process_limit: dreamvm_process::ProcessLimit::default(),
            distributed_spawn_cleanup_limit: Default::default(),
            pending_work_limits: dreamvm_process::PendingWorkLimits::new(),
            library_dirs: Vec::new(),
            runtime_bundle: RuntimeBundle::minimal(ApplicationBundle::empty()),
            start_applications: Vec::new(),
            beam_environment: BeamEnvironment::default(),
            child_commands: None,
            strict_imports: false,
            virtual_clock_capable: false,
            shutdown_timeout: None,
            runtime_service_factories: Vec::new(),
        }
    }

    /// Select the BEAM scheduler workers owned by this VM.
    ///
    /// The default is one reported-online scheduler. Every configured worker
    /// gets a dedicated OS thread, drives its complete local event loop, and is
    /// joined when the VM stops or startup rolls back. Under the current pinned
    /// fallback, the online count is observable configuration state rather than
    /// an execution or placement gate. Native async, thread, and fiber process
    /// homes retain their own execution contracts.
    ///
    /// Named distribution supports this topology: one coordinator owns peer
    /// connections while sibling workers publish ordered distribution work.
    #[must_use]
    pub fn scheduler_topology(mut self, topology: crate::SchedulerTopology) -> Self {
        self.scheduler_topology = topology;
        self
    }

    /// Set the maximum number of atom names admitted by this VM.
    ///
    /// The limit covers loaded BEAM names and atoms created dynamically by
    /// BEAM or Rust code. Scheduler workers in this VM share one table; other
    /// [`Vm`] instances keep independent admission counts. Packed atom
    /// identities remain process-wide and are not a tenant-isolation boundary.
    #[must_use]
    pub fn atom_limit(mut self, limit: dreamvm_atom_table::AtomLimit) -> Self {
        self.atom_limit = limit;
        self
    }

    /// Set the maximum number of live processes in this VM.
    ///
    /// The limit covers BEAM processes, every native process home, and
    /// runtime-owned helper processes across all scheduler workers. A rejected
    /// spawn returns [`SpawnError::ProcessLimitReached`](crate::SpawnError), or
    /// raises `error:system_limit` for BEAM code. Other [`Vm`] instances keep
    /// independent limits.
    #[must_use]
    pub fn process_limit(mut self, limit: dreamvm_process::ProcessLimit) -> Self {
        self.process_limit = limit;
        self
    }

    /// Set the VM-wide retained-cleanup budget for distributed spawns.
    ///
    /// A linked or monitored remote spawn may still complete after its local
    /// requester exits or abandons the request. DREAM retains enough state to
    /// remove that remote relationship when the reply arrives. If this budget
    /// is full, DREAM tears down the connection which owns the new relationship
    /// instead of evicting older cleanup or allowing the registry to grow.
    #[must_use]
    pub fn distributed_spawn_cleanup_limit(
        mut self,
        limit: dreamvm_process::DistributedSpawnCleanupLimit,
    ) -> Self {
        self.distributed_spawn_cleanup_limit = limit;
        self
    }

    /// Put BEAM code on the embedded VM's code path.
    ///
    /// Use this for applications installed on the filesystem. A bare
    /// [`VmConfig::new`] hosts native Rust processes without BEAM modules;
    /// [`Self::runtime_bundle`] is the immutable alternative to a filesystem
    /// code path.
    ///
    /// Each directory contains application directories with `<app>/ebin`
    /// children. For example, an OTP installation contributes its `<root>/lib`
    /// directory. Elixir can contribute its own `lib` directory alongside it:
    ///
    /// ```no_run
    /// # use dreamvm_host_runtime::{Vm, VmConfig};
    /// // OTP only: `lists`, `gen_server`, `compile`, `erl_eval` all resolve.
    /// let vm = Vm::start_blocking(
    ///     VmConfig::new().library_dir("/usr/lib/erlang/lib"),
    /// ).unwrap();
    ///
    /// // OTP + Elixir.
    /// let vm = Vm::start_blocking(
    ///     VmConfig::new().library_dirs([
    ///         "/usr/lib/erlang/lib",
    ///         "/usr/lib/elixir/lib",
    ///     ]),
    /// ).unwrap();
    /// # let _ = vm;
    /// ```
    ///
    /// Modules lazy-load from here on first reference, exactly as in the daemon.
    /// This does not boot the application controller or any OTP application by
    /// itself. Add [`Self::start_application`] when a filesystem-backed
    /// application should start before [`Vm::start`] returns.
    #[must_use]
    pub fn library_dir(mut self, directory: impl Into<PathBuf>) -> Self {
        self.library_dirs.push(directory.into());
        self
    }

    /// Add several OTP-style library directories to the filesystem code path.
    ///
    /// Directories are expanded in the supplied order. Within each directory,
    /// application `ebin` children are sorted so startup is reproducible.
    #[must_use]
    pub fn library_dirs<I, P>(mut self, directories: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.library_dirs
            .extend(directories.into_iter().map(Into::into));
        self
    }

    /// Replace the filesystem library directories from an `ERL_LIBS` value.
    ///
    /// This compatibility helper accepts the environment-variable shape and
    /// splits it with the current platform's path separator. Rust applications
    /// should normally use [`Self::library_dir`] or [`Self::library_dirs`] so
    /// paths remain typed and non-Unicode paths are preserved.
    #[must_use]
    pub fn erl_libs(mut self, erl_libs: impl AsRef<std::ffi::OsStr>) -> Self {
        self.library_dirs = std::env::split_paths(erl_libs.as_ref()).collect();
        self
    }

    /// Install one explicit, immutable runtime bundle in this VM.
    ///
    /// The same [`RuntimeBundle`] shape is consumed by generated CLI binaries.
    /// Selection is owned by this configuration; no process-global runtime
    /// mode or archive registry is consulted. The OTP profile starts `kernel`
    /// and `stdlib`; the Elixir profile also starts `elixir`. A minimal bundle
    /// stays load-only unless [`Self::start_application`] names an application.
    #[must_use]
    pub fn runtime_bundle(mut self, bundle: RuntimeBundle) -> Self {
        self.runtime_bundle = bundle;
        self
    }

    /// Start an OTP application before [`Vm::start`] returns.
    ///
    /// DREAM starts dependencies through `application:ensure_all_started/1`.
    /// The application and its `.app` resource must be available through the
    /// runtime bundle or [`Self::library_dir`]. Repeating a name is harmless; the
    /// first occurrence determines startup order. A returned application startup
    /// error makes [`Vm::start`] fail with [`BootError::Beam`] at
    /// [`crate::BeamBootStage::ApplicationBoot`].
    ///
    /// OTP and Elixir runtime profiles already start their base applications.
    /// Use this for application code carried beside the runtime, or when a
    /// filesystem code path should be more than load-only.
    #[must_use]
    pub fn start_application(mut self, application: impl Into<String>) -> Self {
        let application = application.into();
        if !self.start_applications.contains(&application) {
            self.start_applications.push(application);
        }
        self
    }

    /// Start several OTP applications in the supplied order.
    ///
    /// This is the repeated form of [`Self::start_application`]. Dependencies
    /// are still resolved by OTP, so callers normally name only their top-level
    /// application.
    #[must_use]
    pub fn start_applications<I, S>(mut self, applications: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for application in applications {
            let application = application.into();
            if !self.start_applications.contains(&application) {
                self.start_applications.push(application);
            }
        }
        self
    }

    /// Set the initial environment for BEAM code and VM-spawned children.
    ///
    /// This replaces the default host snapshot. See [`BeamEnvironment`] for
    /// the isolation boundary and available sources.
    #[must_use]
    pub fn beam_environment(mut self, environment: BeamEnvironment) -> Self {
        self.beam_environment = environment;
        self
    }

    /// Expose child-command entry points through the embedding executable.
    ///
    /// Mix tasks and aliases sometimes start `mix`, `elixir`, `erl`, or another
    /// build tool as a child program. This policy prepends a private command
    /// directory to this VM's `PATH`, so those programs re-enter the bundled
    /// application even when the host has no BEAM tools installed. It does not
    /// modify the Rust process environment or another VM's environment.
    ///
    /// The application is responsible for dispatching the selected basenames.
    /// `ChildCommandPolicy::current_executable()` selects the standard DREAM
    /// compatibility commands; call
    /// `dreamvm_cli::dispatch_compat_tool_with_bundle` before the application's
    /// ordinary argument parser to handle those names. Application-defined
    /// entries such as `rebar3` need their own argv-zero dispatch.
    #[must_use]
    pub fn child_commands(mut self, policy: ChildCommandPolicy) -> Self {
        self.child_commands = Some(policy);
        self
    }

    /// Choose whether module loads may remove exports declared by typed imports.
    ///
    /// When enabled, a breaking load is rejected and the previous module
    /// generation remains active. When disabled, the load succeeds and later
    /// calls to the missing import return `ImportError::Undef`.
    ///
    /// The default is `false`: normal BEAM hot-code loading may remove an
    /// imported export, and the next typed call returns `ImportError::Undef`.
    /// Configuration is explicit and per VM; DREAM does not read process
    /// environment variables to choose this policy.
    #[must_use]
    pub fn strict_imports(mut self, enabled: bool) -> Self {
        self.strict_imports = enabled;
        self
    }

    /// Grant this VM the pillar-3 virtual-clock test capability.
    ///
    /// When enabled, [`Vm::test_clock`] returns a [`TestClock`](crate::TestClock) whose
    /// freeze/advance/unfreeze verbs drive this VM's virtual monotonic time, so
    /// a `receive ... after` deadline (and `erlang:monotonic_time`,
    /// `os:system_time`, timer firing) observe virtual time instead of the OS
    /// clock. The default is `false`: a production VM installs no virtual clock
    /// and its time-read fast path is unchanged. Intended for tests; the surface
    /// is invisible to pure-BEAM code either way.
    #[must_use]
    pub fn virtual_clock_capable(mut self, enabled: bool) -> Self {
        self.virtual_clock_capable = enabled;
        self
    }

    /// Run DREAM's async work on the host's Tokio runtime instead of creating a
    /// separate runtime.
    ///
    /// Offloaded async BIFs and native gen_server drive tasks run on `handle`.
    /// The runtime must outlive the [`Vm`]. [`Vm::stop`] joins the
    /// scheduler thread but does not shut down the host-owned runtime.
    #[must_use]
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Set the maximum number of concurrent thread-home processes.
    ///
    /// The default is [`DEFAULT_THREAD_CEILING`]. Once the pool reaches this
    /// limit, [`Node::spawn_process`] returns `ThreadPoolSaturated`. A ceiling of zero
    /// disables the thread home while leaving async tasks and fibers available.
    #[must_use]
    pub fn thread_ceiling(mut self, ceiling: usize) -> Self {
        self.thread_ceiling = ceiling;
        self
    }

    /// Set VM-wide pending-message and pending-signal defaults.
    ///
    /// Processes terminate through ordinary teardown when either configured
    /// count reaches its finite threshold. An absent threshold preserves OTP's
    /// unbounded behavior. Process-local limits may tighten these defaults.
    #[must_use]
    pub fn pending_work_limits(mut self, limits: dreamvm_process::PendingWorkLimits) -> Self {
        self.pending_work_limits = limits;
        self
    }

    /// Set the cooperative deadline for graceful work performed by
    /// [`Vm::stop`].
    ///
    /// Without an explicit value, DREAM honors a positive kernel
    /// `shutdown_timeout` setting and otherwise uses five seconds. A zero
    /// duration requests immediate teardown and returns
    /// [`ShutdownOutcome::TimedOut`].
    /// The deadline cannot preempt Rust code which blocks the scheduler thread;
    /// shutdown still waits for that thread to join.
    #[must_use]
    pub fn shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = Some(timeout);
        self
    }

    pub(crate) fn attach_runtime_service<F, S, E>(mut self, factory: F) -> Self
    where
        F: Fn(&mut dreamvm_sched::Scheduler, &tokio::runtime::Handle) -> Result<S, E>
            + Send
            + Sync
            + 'static,
        S: SchedulerRuntimeService,
        E: std::error::Error + Send + Sync + 'static,
    {
        self.runtime_service_factories.push(RuntimeServiceFactory {
            preflight: Arc::new(|_| Ok(())),
            build: Arc::new(move |scheduler, runtime| {
                factory(scheduler, runtime)
                    .map(|service| Box::new(service) as RuntimeService)
                    .map_err(|error| Box::new(error) as RuntimeServiceError)
            }),
        });
        self
    }

    pub(crate) fn prepend_runtime_service<F, S, E>(mut self, factory: F) -> Self
    where
        F: Fn(&mut dreamvm_sched::Scheduler, &tokio::runtime::Handle) -> Result<S, E>
            + Send
            + Sync
            + 'static,
        S: SchedulerRuntimeService,
        E: std::error::Error + Send + Sync + 'static,
    {
        self.runtime_service_factories.insert(
            0,
            RuntimeServiceFactory {
                preflight: Arc::new(|_| Ok(())),
                build: Arc::new(move |scheduler, runtime| {
                    factory(scheduler, runtime)
                        .map(|service| Box::new(service) as RuntimeService)
                        .map_err(|error| Box::new(error) as RuntimeServiceError)
                }),
            },
        );
        self
    }

    pub(crate) fn attach_checked_runtime_service<P, F, S, E>(
        mut self,
        preflight: P,
        factory: F,
    ) -> Self
    where
        P: Fn(crate::SchedulerTopology) -> Result<(), E> + Send + Sync + 'static,
        F: Fn(&mut dreamvm_sched::Scheduler, &tokio::runtime::Handle) -> Result<S, E>
            + Send
            + Sync
            + 'static,
        S: SchedulerRuntimeService,
        E: std::error::Error + Send + Sync + 'static,
    {
        self.runtime_service_factories.push(RuntimeServiceFactory {
            preflight: Arc::new(move |topology| {
                preflight(topology).map_err(|error| Box::new(error) as RuntimeServiceError)
            }),
            build: Arc::new(move |scheduler, runtime| {
                factory(scheduler, runtime)
                    .map(|service| Box::new(service) as RuntimeService)
                    .map_err(|error| Box::new(error) as RuntimeServiceError)
            }),
        });
        self
    }
}

impl Default for VmConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// A running, embedded DREAM VM.
///
/// Obtained from [`Vm::start`]. Hand [`Vm::node`] clones to as many host
/// threads or Tokio tasks as need to reach the VM. Each `Vm` owns its
/// scheduler and configured runtime resources independently. [`Vm::stop`]
/// performs a bounded graceful drain. Dropping `Vm` stops and joins only that
/// instance, but skips the kernel hooks and application-master drain.
pub struct Vm {
    runtime: SchedulerRuntime,
    shutdown_timeout: Option<Duration>,
    _child_commands: Option<ChildCommandGuard>,
    /// The pillar-3 clock handle, `Some` only when the config granted the
    /// virtual-clock capability. Captured at construction so [`Self::test_clock`]
    /// answers without reaching into the running scheduler.
    test_clock: Option<crate::TestClock>,
}

impl Vm {
    /// Start an embedded DREAM VM from `config`.
    ///
    /// # Errors
    ///
    /// - [`BootError::PanicAbort`] if the binary is compiled `panic = "abort"`
    ///   (the native-call contract requires unwinding).
    /// - [`BootError::Beam`] if application startup, `kernel.app`, application
    ///   names, child commands, native imports, or a VM-local runtime service
    ///   fails. [`crate::BeamBootError::stage`] classifies the exact stage.
    /// - [`BootError::Runtime`] if the scheduler's runtime or thread cannot be
    ///   created.
    /// - [`BootError::BootPanicked`] if runtime construction panics before the
    ///   scheduler starts.
    /// - [`BootError::HostTaskCancelled`] or [`BootError::HostTaskPanicked`] if
    ///   Tokio cannot return the blocking startup task's result.
    ///
    /// # Cancellation
    ///
    /// Cancelling startup does not leak a VM. Construction finishes on the
    /// runtime's blocking pool and the unobserved `Vm` is then dropped.
    pub async fn start(config: VmConfig) -> Result<Self, BootError> {
        tokio::task::spawn_blocking(move || Self::start_blocking(config))
            .await
            .map_err(classify_start_task_error)?
    }

    /// Start an embedded VM and block until its scheduler is ready.
    ///
    /// This is the blocking form of [`Self::start`] for callers outside an
    /// async runtime. VM construction runs on a dedicated startup thread with
    /// the scheduler's stack size, so the caller need not provide a BEAM-sized
    /// stack. A borrowed Tokio runtime remains available during construction.
    ///
    /// # Errors
    ///
    /// Returns the same [`BootError`] variants as [`Self::start`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while boot runs.
    pub fn start_blocking(config: VmConfig) -> Result<Self, BootError> {
        crate::blocking::run(|| {
            check_panic_strategy(cfg!(panic = "abort"))?;
            let caller_runtime = tokio::runtime::Handle::try_current().ok();
            std::thread::scope(|scope| {
                let startup = std::thread::Builder::new()
                    .name("dreamvm-startup".to_owned())
                    .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        // Keep borrowed host-runtime context while constructing all
                        // scheduler state on its canonical stack. Only the completed
                        // public handle crosses back to the caller.
                        let _entered = caller_runtime.as_ref().map(|handle| handle.enter());
                        let shutdown_timeout = config.shutdown_timeout;
                        let (runtime, child_commands, test_clock) = Self::boot(config)?;
                        Ok(Self {
                            runtime,
                            shutdown_timeout,
                            _child_commands: child_commands,
                            test_clock,
                        })
                    })
                    .map_err(|source| BootError::Runtime {
                        source: crate::scheduler_runtime::SchedulerRuntimeError::StartupThread {
                            source,
                        },
                    })?;
                startup.join().unwrap_or(Err(BootError::BootPanicked))
            })
        })
    }

    /// Build the [`SchedulerRuntime`] for the requested runtime-ownership mode.
    #[allow(clippy::type_complexity)]
    fn boot(
        config: VmConfig,
    ) -> Result<
        (
            SchedulerRuntime,
            Option<ChildCommandGuard>,
            Option<crate::TestClock>,
        ),
        BootError,
    > {
        for factory in &config.runtime_service_factories {
            (factory.preflight)(config.scheduler_topology)
                .map_err(|source| BootError::from(BeamBootError::from_runtime_service(source)))?;
        }
        let library_dirs = config.library_dirs;
        let runtime_bundle = config.runtime_bundle;
        let runtime_profile = runtime_bundle.profile();
        let start_applications = config.start_applications;
        let has_library_dirs = !library_dirs.is_empty();

        let mut code_path = dreamvm_code_server::CodePath::new();
        if has_library_dirs {
            let sources = dreamvm_code_server::CodePathSources {
                library_dirs,
                ..Default::default()
            };
            code_path = dreamvm_code_server::CodePath::from_sources(&sources);
        }
        runtime_bundle.install(&mut code_path);

        // Only the build callbacks cross onto the scheduler thread. Keep the
        // original config owner until boot returns because factory captures
        // can have observable destructor timing; preflight callbacks have
        // already run and do not need a second owner in the boot closure.
        let runtime_service_builders = config
            .runtime_service_factories
            .iter()
            .map(|factory| Arc::clone(&factory.build))
            .collect::<Vec<_>>();
        let atom_limit = config.atom_limit;
        let environment = config.beam_environment.store();
        let child_commands = config
            .child_commands
            .as_ref()
            .map(|policy| install_child_commands(&environment, policy, false))
            .transpose()
            .map_err(|source| BootError::from(BeamBootError::from_child_commands(source)))?
            .flatten();
        let code_path_for_scheduler = code_path.clone();
        let mut scheduler = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Scheduler assembly owns no async runtime. The low-level
            // synchronous `dreamvm::Vm` composes this same seed with a private
            // current-thread runtime, but embedded startup lends or creates its
            // long-lived runtime below and must not construct a disposable one.
            let mut seed = dreamvm::SchedulerSeed::with_atom_limit(atom_limit);
            seed.configure_runtime_limits(dreamvm_sched::SchedulerRuntimeLimits::new(
                config.process_limit,
                config.pending_work_limits,
                config.distributed_spawn_cleanup_limit,
            ));
            if !code_path_for_scheduler.is_empty() {
                seed.configure_code_path(code_path_for_scheduler);
            }
            seed.build_persistent_scheduler_with_environment(environment)
        }))
        .map_err(|_| BootError::BootPanicked)?
        .map_err(|source| {
            let source: Box<dyn std::error::Error + Send + Sync> = match source {
                dreamvm::VmError::ClockInitialization(clock) => Box::new(clock),
                dreamvm::VmError::ModuleActivation(activation) => Box::new(activation),
                // VmError also names interpreter control states with Rc roots.
                // Construction cannot publish those states across this boundary.
                other => Box::new(std::io::Error::other(other.to_string())),
            };
            BootError::from(BeamBootError::from_runtime_service(source))
        })?;

        let latched_root = if std::env::var_os("DREAM_ROOT").is_none()
            && std::env::var_os("DREAM_OTP_ROOT").is_none()
            && !has_library_dirs
        {
            runtime_bundle
                .otp_archive()
                .and_then(|a| a.materialize_to_disk().ok())
                .map(|p| p.to_string_lossy().into_owned())
        } else {
            None
        }
        .unwrap_or_else(|| {
            dreamvm_interp::resolve_dream_root(Some(&code_path), Some(&*scheduler.init_args()))
        });

        let current = Arc::clone(&*scheduler.init_args());
        let updated = current
            .as_ref()
            .clone()
            .with_installation_root(latched_root);
        scheduler.set_init_args(updated);

        scheduler
            .native_import_state()
            .set_strict_imports(config.strict_imports);

        let validation = crate::validate_native_registrations(&mut scheduler);
        if validation.imports.should_fail_boot() {
            return Err(BootError::from(BeamBootError::from_missing_native_imports(
                NativeImportTargets::from_registrations(validation.imports.missing.iter().copied()),
            )));
        }

        // Pillar-3 virtual clock: grant the capability (and capture its control
        // handle) before the scheduler moves onto its thread. The flag lives on
        // the shared VmRegistries, so it covers every sibling worker. A
        // production VM leaves this `None` and installs no virtual clock.
        let test_clock = config
            .virtual_clock_capable
            .then(|| scheduler.enable_virtual_clock());

        let boot = move |scheduler: &mut dreamvm_sched::Scheduler,
                         handle: &tokio::runtime::Handle| {
            crate::install_compiled_native_child_factories(scheduler, handle);
            let mut service = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut services = Vec::with_capacity(runtime_service_builders.len());
                for build in &runtime_service_builders {
                    match build.as_ref()(scheduler, handle) {
                        Ok(service) => services.push(service),
                        Err(source) => {
                            while let Some(service) = services.pop() {
                                service.abort(scheduler, handle);
                            }
                            return Err(BootError::from(BeamBootError::from_runtime_service(
                                source,
                            )));
                        }
                    }
                }
                Ok(crate::scheduler_runtime::RuntimeServiceSet::boxed(services))
            }))
            .map_err(|_| BootError::BootPanicked)??;

            let applications = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                boot_applications(scheduler, runtime_profile, start_applications)
            }))
            .map_err(|_| BootError::BootPanicked)
            .and_then(|result| result);
            if let Err(error) = applications {
                if let Some(service) = service.take() {
                    service.abort(scheduler, handle);
                }
                return Err(error);
            }
            Ok(service)
        };
        let runtime = match &config.tokio_handle {
            // Host lends a runtime: DREAM's tasks ride the host's handle.
            Some(handle) => SchedulerRuntime::try_spawn_with_handle_topology_and_service(
                scheduler,
                handle.clone(),
                config.scheduler_topology,
                config.thread_ceiling,
                boot,
            ),
            // DREAM owns a runtime (default).
            None => SchedulerRuntime::try_spawn_with_topology_and_service(
                scheduler,
                config.scheduler_topology,
                config.thread_ceiling,
                boot,
            ),
        }
        .map_err(|error| match error {
            SchedulerRuntimeStartError::Runtime(source) => BootError::Runtime { source },
            SchedulerRuntimeStartError::Service { source } => source,
        })?;
        Ok((runtime, child_commands, test_clock))
    }

    /// The [`Node`] handle into the running VM. Cheap to clone.
    #[must_use]
    pub fn node(&self) -> &Node {
        self.runtime.node()
    }

    /// The pillar-3 [`TestClock`](crate::TestClock) for this VM.
    ///
    /// Freeze, advance, or unfreeze this VM's virtual time to test timeouts
    /// deterministically. Available only when the VM was built with
    /// [`VmConfig::virtual_clock_capable`]; a production VM returns
    /// [`ClockCapabilityError`](crate::ClockCapabilityError).
    ///
    /// # Errors
    ///
    /// Returns [`ClockCapabilityError`](crate::ClockCapabilityError) when the VM
    /// lacks the virtual-clock capability.
    pub fn test_clock(&self) -> Result<crate::TestClock, crate::ClockCapabilityError> {
        self.test_clock.clone().ok_or(crate::ClockCapabilityError)
    }

    /// Run a bounded graceful drain, join the scheduler thread, and release an
    /// owned Tokio runtime.
    ///
    /// The scheduler first settles work which is already runnable, then applies
    /// the kernel `shutdown_func` and `shutdown_timeout` hooks. It sends
    /// `shutdown` to registered application masters and drives the teardown
    /// until it quiesces or the cooperative deadline expires.
    /// [`ShutdownOutcome::TimedOut`] means remaining work was abandoned. The
    /// deadline cannot preempt Rust code which blocks the scheduler thread, and
    /// this method still waits for that thread to join. This is an
    /// application-master drain, not a promise that every detached or
    /// unsupervised process ran a termination callback. A scheduler-thread
    /// panic is reported separately as [`ShutdownOutcome::SchedulerPanicked`].
    ///
    /// Consuming `self` makes the graceful shutdown point explicit in the
    /// host's `main`. In contrast, [`Drop`] performs immediate teardown without
    /// the kernel hooks or application-master drain.
    ///
    /// # Cancellation
    ///
    /// Once polled, shutdown continues to own and stop the VM even if the
    /// awaiting task is cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ShutdownError`] if Tokio cancels the blocking shutdown
    /// task or that task panics before returning a scheduler outcome.
    pub async fn stop(self) -> Result<ShutdownOutcome, crate::ShutdownError> {
        crate::scheduler_runtime::finish_async_shutdown(
            tokio::task::spawn_blocking(move || self.stop_blocking()).await,
        )
    }

    /// Perform the same bounded drain as [`Self::stop`] and block until the
    /// scheduler thread has joined.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while shutdown runs.
    pub fn stop_blocking(mut self) -> ShutdownOutcome {
        crate::blocking::run(|| self.runtime.shutdown_with_timeout(self.shutdown_timeout))
    }
}

fn classify_start_task_error(source: tokio::task::JoinError) -> BootError {
    if source.is_cancelled() {
        BootError::HostTaskCancelled { source }
    } else {
        BootError::HostTaskPanicked { source }
    }
}

fn boot_applications(
    scheduler: &mut dreamvm_sched::Scheduler,
    profile: RuntimeProfile,
    requested: Vec<String>,
) -> Result<(), BootError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
    use dreamvm_sched::{
        BootExecutor, ensure_prim_loader_config, kernel_app_keys_from_code_path,
        pack_app_descriptor_etf,
    };
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    let mut applications = Vec::new();
    let needs_application_system = profile != RuntimeProfile::Minimal || !requested.is_empty();
    if needs_application_system {
        applications.extend(["kernel".to_owned(), "stdlib".to_owned()]);
    }
    if profile == RuntimeProfile::Elixir {
        applications.push("elixir".to_owned());
    }
    for application in requested {
        if !applications.contains(&application) {
            applications.push(application);
        }
    }
    if applications.is_empty() {
        return Ok(());
    }

    ensure_prim_loader_config(scheduler)
        .map_err(|source| BootError::from(BeamBootError::from_application_boot(source)))?;
    scheduler.remove_synthetic_otp_logger_ets();
    let atoms = scheduler.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&scheduler.code_path(), &atoms)
        .map_err(|source| BootError::from(BeamBootError::from_kernel_application(source)))?;
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .map_err(|source| BootError::from(BeamBootError::from_kernel_application(source)))?;

    let atom = |name: &str| {
        Atom::from_utf8(name.as_bytes()).map_err(|source| {
            BootError::from(BeamBootError::from_invalid_application_name(
                name.to_owned(),
                source,
            ))
        })
    };
    // The application boot driver captures its registered group leader at entry.
    // Bring up the durable relay and stderr in a preceding driver, before any
    // application master or kernel process is published. Kernel user_sup owns
    // user startup, so its name must remain available here.
    BootExecutor::new(scheduler)
        .run(&BootScript {
            name: "embedded_init_relay".into(),
            version: "1.0".into(),
            instructions: vec![
                BootInstruction::Apply(ApplyEntry {
                    module: atom("dreamvm_user_io")?,
                    function: atom("ensure_init_relay")?,
                    args: vec![],
                }),
                // Kernel standard_error:start_link is replaced only because
                // this canonical I/O server is installed before kernel boot.
                BootInstruction::Apply(ApplyEntry {
                    module: atom("dreamvm_user_io")?,
                    function: atom("ensure_kernel_io_no_user")?,
                    args: vec![],
                }),
            ],
        })
        .map_err(|source| BootError::from(BeamBootError::from_application_boot(source)))?;
    dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(scheduler)
        .map_err(|source| BootError::from(BeamBootError::from_application_boot(source)))?;

    let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
        name: atom("application_controller")?,
        module: atom("application_controller")?,
        function: atom("start")?,
        args: vec![packed_kernel],
    })];
    instructions.extend(dreamvm_logging::make_logger_preamble(true));
    for application in &applications {
        instructions.push(BootInstruction::Apply(ApplyEntry {
            module: atom("dreamvm_boot_driver")?,
            function: atom("ensure_application_started")?,
            args: vec![EtfTerm::Atom(atom(application)?)],
        }));
    }

    let script = BootScript {
        name: "embedded_applications".into(),
        version: "1.0".into(),
        instructions,
    };
    let init_args = std::sync::Arc::clone(&*scheduler.init_args());
    scheduler.set_init_args(
        init_args
            .as_ref()
            .clone()
            .with_script_id(script.name.clone(), script.version.clone()),
    );
    BootExecutor::new(scheduler)
        .run(&script)
        .map_err(|source| BootError::from(BeamBootError::from_application_boot(source)))
}

impl Drop for Vm {
    fn drop(&mut self) {
        self.runtime.stop_and_join();
    }
}

/// The panic-strategy boot check, factored from [`Vm::start`] so both arms are
/// unit-testable without compiling a second binary under `panic = "abort"`.
///
/// `is_abort` is `cfg!(panic = "abort")` at the call site -- a compile-time
/// property of the whole binary (panic strategy is a per-artifact codegen option,
/// so an embedder building with `-C panic=abort` compiles this crate with it too).
fn check_panic_strategy(is_abort: bool) -> Result<(), BootError> {
    if is_abort {
        return Err(BootError::PanicAbort);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn async_start_distinguishes_cancelled_and_panicked_host_tasks() {
        let cancelled = tokio::spawn(std::future::pending::<()>());
        cancelled.abort();
        assert!(matches!(
            classify_start_task_error(cancelled.await.unwrap_err()),
            BootError::HostTaskCancelled { source } if source.is_cancelled()
        ));

        let panicked = tokio::spawn(async { panic!("injected startup task panic") });
        assert!(matches!(
            classify_start_task_error(panicked.await.unwrap_err()),
            BootError::HostTaskPanicked { source } if source.is_panic()
        ));
    }

    #[test]
    fn missing_native_import_targets_are_canonical_and_sorted() {
        static SECOND: dreamvm_nif::imports::BeamImportRegistration =
            dreamvm_nif::imports::BeamImportRegistration {
                module: "sample",
                function: "zebra",
                arity: 1,
            };
        static FIRST: dreamvm_nif::imports::BeamImportRegistration =
            dreamvm_nif::imports::BeamImportRegistration {
                module: "sample",
                function: "alpha",
                arity: 2,
            };

        let targets = NativeImportTargets::from_registrations([&SECOND, &FIRST, &FIRST]);

        assert_eq!(targets.len(), 2);
        assert_eq!(targets.as_slice()[0], "sample:alpha/2".parse().unwrap());
        assert_eq!(targets.as_slice()[1], "sample:zebra/1".parse().unwrap());
        assert_eq!(targets.to_string(), "sample:alpha/2, sample:zebra/1");
    }

    #[test]
    fn panic_strategy_check_refuses_abort_and_permits_unwind() {
        // The refusal arm: an embedder compiled `panic = "abort"` is turned away
        // with the native-contract diagnostic.
        assert!(matches!(
            check_panic_strategy(true),
            Err(BootError::PanicAbort)
        ));
        // The permit arm: the default `panic = "unwind"` boots.
        assert!(check_panic_strategy(false).is_ok());
    }

    #[test]
    fn strict_import_policy_is_explicit_and_per_config() {
        assert!(!VmConfig::new().strict_imports);
        assert!(VmConfig::new().strict_imports(true).strict_imports);
        assert!(!VmConfig::new().strict_imports(false).strict_imports);
    }

    #[test]
    fn queue_backstops_are_explicit_and_per_config() {
        let unbounded = VmConfig::new();
        let bounded_limits = dreamvm_process::PendingWorkLimits::new()
            .try_with_pending_messages(1_000)
            .unwrap()
            .try_with_pending_signals(250)
            .unwrap();
        let bounded = VmConfig::new().pending_work_limits(bounded_limits);

        assert!(unbounded.pending_work_limits.is_empty());
        assert_eq!(bounded.pending_work_limits, bounded_limits);
    }

    #[test]
    fn resource_admission_is_explicit_and_per_config() {
        let default = VmConfig::new();
        let bounded = VmConfig::new()
            .atom_limit(dreamvm_atom_table::AtomLimit::new(32_768).expect("supported atom limit"))
            .process_limit(dreamvm_process::ProcessLimit::new(4_096).expect("nonzero limit"))
            .distributed_spawn_cleanup_limit(
                dreamvm_process::DistributedSpawnCleanupLimit::new(128)
                    .expect("nonzero cleanup limit"),
            );

        assert_eq!(default.atom_limit, dreamvm_atom_table::AtomLimit::DEFAULT);
        assert_eq!(bounded.atom_limit.get(), 32_768);
        assert_eq!(
            default.process_limit,
            dreamvm_process::ProcessLimit::DEFAULT
        );
        assert_eq!(bounded.process_limit.get(), 4_096);
        assert_eq!(
            default.distributed_spawn_cleanup_limit,
            dreamvm_process::DistributedSpawnCleanupLimit::default()
        );
        assert_eq!(bounded.distributed_spawn_cleanup_limit.get(), 128);
    }

    #[test]
    fn explicit_environment_configs_own_independent_stores() {
        let alpha = VmConfig::new().beam_environment(
            BeamEnvironment::from_pairs([("MODE", "alpha"), ("MODE", "last-wins")]).unwrap(),
        );
        let beta = VmConfig::new()
            .beam_environment(BeamEnvironment::from_pairs([("MODE", "beta")]).unwrap());

        let alpha_store = alpha.beam_environment.store();
        let beta_store = beta.beam_environment.store();
        alpha_store.put("ONLY_ALPHA", "yes");

        assert_eq!(
            alpha_store.get("MODE").as_deref(),
            Some(std::ffi::OsStr::new("last-wins"))
        );
        assert_eq!(
            alpha_store.get("ONLY_ALPHA").as_deref(),
            Some(std::ffi::OsStr::new("yes"))
        );
        assert_eq!(
            beta_store.get("MODE").as_deref(),
            Some(std::ffi::OsStr::new("beta"))
        );
        assert_eq!(beta_store.get("ONLY_ALPHA"), None);
    }

    #[cfg(unix)]
    #[test]
    fn explicit_environment_preserves_native_strings() {
        use std::ffi::{OsStr, OsString};
        use std::os::unix::ffi::OsStringExt;

        let key = OsString::from_vec(vec![b'B', b'A', b'D', 0xff]);
        let value = OsString::from_vec(vec![b'V', 0xfe]);
        let environment = BeamEnvironment::from_pairs([(key.clone(), value.clone())])
            .expect("Unix environment bytes without NUL or '=' are valid");
        let store = environment.store();

        assert_eq!(store.get(OsStr::new(&key)), Some(value));
    }

    #[cfg(unix)]
    #[test]
    fn erl_libs_preserves_non_unicode_paths() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let first = PathBuf::from("/tmp/dreamvm-erlang-lib");
        let second = PathBuf::from(OsString::from_vec(b"/tmp/dreamvm-erlang-lib-\xff".to_vec()));
        let value = std::env::join_paths([&first, &second]).expect("valid ERL_LIBS path list");

        let config = VmConfig::new().erl_libs(value);

        assert_eq!(config.library_dirs, vec![first, second]);
    }

    #[test]
    fn explicit_environment_rejects_values_children_cannot_inherit() {
        assert_eq!(
            BeamEnvironment::from_pairs([("", "value")]),
            Err(BeamEnvironmentError::EmptyKey)
        );
        assert_eq!(
            BeamEnvironment::from_pairs([("BAD=KEY", "value")]),
            Err(BeamEnvironmentError::KeyContainsEquals {
                key: "BAD=KEY".into()
            })
        );
        assert_eq!(
            BeamEnvironment::from_pairs([("BAD\0KEY", "value")]),
            Err(BeamEnvironmentError::KeyContainsNul)
        );
        assert_eq!(
            BeamEnvironment::from_pairs([("KEY", "bad\0value")]),
            Err(BeamEnvironmentError::ValueContainsNul { key: "KEY".into() })
        );
    }
}
