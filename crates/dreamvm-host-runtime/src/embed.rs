//! Run DREAM inside a Rust program.
//!
//! The host owns `main()` and process lifetime. [`Dream`] owns the scheduler
//! thread, and [`Dream::node`] provides the typed handle used to call into it.
//!
//! ```no_run
//! use dreamvm_host_runtime::{Dream, DreamConfig};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let dream = Dream::start(DreamConfig::new())?;
//!     let _node = dream.node(); // the same `Node` handle the off-VM callers use
//!
//!     // ... the host app runs; Rust processes spawn via `node.spawn_*`,
//!     //     native gen_servers supervise, typed calls route ...
//!
//!     let outcome = dream.stop();
//!     println!("DREAM stopped: {outcome:?}");
//!     Ok(())
//! }
//! ```
//!
//! [`DreamConfig::new`] starts one local scheduler with an empty BEAM code path.
//! Add OTP-style library directories with [`DreamConfig::erl_libs`] when BEAM
//! modules need to be loadable, or install an immutable application payload
//! with [`DreamConfig::application_bundle`]. Distribution, EPMD, signal
//! handling, and full OTP application boot are not installed implicitly.
//!
//! # Runtime ownership
//!
//! DREAM owns a Tokio runtime by default. A host may lend one with
//! [`DreamConfig::tokio_handle`]; that runtime must outlive the [`Dream`]. DREAM
//! does not replace the host's global allocator.
//!
//! # Limits
//!
//! - One [`Dream`] per process. A second live instance returns
//!   [`BootError::AlreadyRunning`].
//! - [`Dream::stop`] drains registered application masters, but detached and
//!   unsupervised processes are outside that contract.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::node::Node;
use crate::process_tier::DEFAULT_THREAD_CEILING;
use crate::scheduler_runtime::SchedulerRuntime;
pub use crate::scheduler_runtime::ShutdownOutcome;

/// An immutable set of already-built OTP applications for one embedded VM.
pub use dreamvm_code_server::ApplicationBundle;
/// Validation failure while binding an already-built application archive.
pub use dreamvm_code_server::ApplicationBundleError;
/// One validated OTP application archive, ready to add to an
/// [`ApplicationBundle`].
pub use dreamvm_code_server::EmbeddedApplication;

/// Process-global guard enforcing the one-`Dream`-per-process rule.
///
/// The guard remains set until the scheduler has stopped and joined. This keeps
/// a racing [`Dream::start`] from overlapping with teardown of the previous VM.
static DREAM_RUNNING: AtomicBool = AtomicBool::new(false);

/// Why an embedded [`Dream::start`] refused to boot.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// The binary was compiled with `panic = "abort"`. Native panic isolation
    /// requires unwinding at the call boundary.
    #[error(
        "DREAM refuses to start under panic=abort: the native-call contract \
         requires unwinding. Remove `-C panic=abort` from \
         RUSTFLAGS and set `panic = \"unwind\"` in your binary's release profile."
    )]
    PanicAbort,

    /// A [`Dream`] is already running or shutting down in this process.
    #[error(
        "a DREAM VM is already running in this process (one Dream per process; \
         stop the live one before starting another)"
    )]
    AlreadyRunning,

    /// The boot itself panicked (module wiring / scheduler seed). Surfaced as a
    /// typed error rather than propagating the panic so a failed `Dream::start`
    /// unwinds cleanly and releases the one-per-process guard.
    #[error("DREAM boot panicked before the VM came up")]
    BootPanicked,

    /// A typed import names a loaded BEAM module which does not export the
    /// declared function and arity.
    #[error("DREAM boot found missing native import targets: {targets}")]
    MissingNativeImports {
        /// Comma-separated `module:function/arity` targets which were absent.
        targets: String,
    },
}

/// Programmatic boot configuration for [`Dream::start`].
///
/// [`DreamConfig::new`] starts with one local scheduler and an empty BEAM code
/// path. Builder methods add the host runtime, code path, process limits, and
/// shutdown policy the application needs.
#[derive(Clone)]
pub struct DreamConfig {
    /// A host-lent tokio runtime handle. `Some` selects the host-owns-the-runtime
    /// mode; `None` (default) makes DREAM own its runtime.
    tokio_handle: Option<tokio::runtime::Handle>,
    /// The thread-tier pool ceiling: the maximum number of concurrent
    /// [`Node::spawn_process`] OS-thread processes before a spawn is refused.
    thread_ceiling: usize,
    /// `:`-separated OTP-style LIBRARY dirs (the `ERL_LIBS` rule). `None` (the
    /// default) means an empty code path: no BEAM module is resolvable at all.
    erl_libs: Option<String>,
    /// Immutable applications linked into or supplied by the host.
    application_bundle: ApplicationBundle,
    /// Explicit overall shutdown deadline. `None` lets the kernel
    /// `shutdown_timeout` environment value win, then falls back to five seconds.
    shutdown_timeout: Option<Duration>,
}

impl DreamConfig {
    /// Configure one local scheduler with an empty BEAM code path.
    ///
    /// DREAM owns the Tokio runtime unless [`Self::tokio_handle`] supplies one.
    /// No distribution, EPMD client, signal handler, or BEAM library path is
    /// installed implicitly.
    pub fn new() -> Self {
        Self {
            tokio_handle: None,
            thread_ceiling: DEFAULT_THREAD_CEILING,
            erl_libs: None,
            application_bundle: ApplicationBundle::empty(),
            shutdown_timeout: None,
        }
    }

    /// Put BEAM code on the embedded VM's code path.
    ///
    /// Without this, no BEAM module is resolvable -- not `lists`, not
    /// `gen_server`, not `erl_eval`. A bare [`DreamConfig::new`] VM hosts
    /// native Rust processes and nothing else.
    ///
    /// `erl_libs` is a `:`-separated list of OTP-style LIBRARY directories -- the
    /// `ERL_LIBS` rule, where each entry holds `<app>/ebin` children. So an OTP
    /// install is `<root>/lib`, and Elixir rides the same path:
    ///
    /// ```no_run
    /// # use dreamvm_host_runtime::{Dream, DreamConfig};
    /// // OTP only: `lists`, `gen_server`, `compile`, `erl_eval` all resolve.
    /// let dream = Dream::start(
    ///     DreamConfig::new().erl_libs("/usr/lib/erlang/lib"),
    /// ).unwrap();
    ///
    /// // OTP + Elixir.
    /// let dream = Dream::start(
    ///     DreamConfig::new().erl_libs("/usr/lib/erlang/lib:/usr/lib/elixir/lib"),
    /// ).unwrap();
    /// # let _ = dream;
    /// ```
    ///
    /// Modules lazy-load from here on first reference, exactly as in the daemon.
    /// This does not boot the application controller or any OTP application.
    /// Code becomes reachable, not started.
    pub fn erl_libs(mut self, erl_libs: impl Into<String>) -> Self {
        self.erl_libs = Some(erl_libs.into());
        self
    }

    /// Install immutable OTP application code and resources in this VM.
    ///
    /// Build an [`EmbeddedApplication`] from the generated archive bytes, add
    /// it to an [`ApplicationBundle`], and pass that bundle here. The same
    /// handle shape is consumed by generated CLI applications. It is owned by
    /// this configuration and copied into the VM's code path without
    /// process-global registration.
    /// This makes modules and `.app`/`priv` files reachable; it does not start
    /// the OTP application controller or application callbacks.
    pub fn application_bundle(mut self, bundle: ApplicationBundle) -> Self {
        self.application_bundle = bundle;
        self
    }

    /// Lend DREAM the host's tokio runtime instead of DREAM building its own (the
    /// embedded-in-an-async-app case). DREAM's async work -- offloaded async BIFs,
    /// native gen_server drive tasks -- lands on `handle`'s runtime.
    ///
    /// The host's runtime must outlive the [`Dream`]. [`Dream::stop`] joins the
    /// scheduler thread but does not tear down a lent
    /// runtime (the host owns it).
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Set the thread-tier pool ceiling (default [`DEFAULT_THREAD_CEILING`]): the
    /// maximum number of concurrent OS-thread ([`Node::spawn_process`]) processes
    /// before a spawn returns `PoolSaturated`.
    pub fn thread_ceiling(mut self, ceiling: usize) -> Self {
        self.thread_ceiling = ceiling;
        self
    }

    /// Bound the graceful work performed by [`Dream::stop`].
    ///
    /// Without an explicit value, DREAM honors a positive kernel
    /// `shutdown_timeout` setting and otherwise uses five seconds. A zero
    /// duration requests immediate teardown and returns
    /// [`ShutdownOutcome::TimedOut`].
    pub fn shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = Some(timeout);
        self
    }
}

impl Default for DreamConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// A running, embedded DREAM VM.
///
/// Obtained from [`Dream::start`]. Hand [`Dream::node`] clones to as many host
/// threads / tokio tasks as need to reach the VM. Dropping the `Dream` (or calling
/// [`Dream::stop`]) stops the scheduler thread and clears the one-per-process
/// guard.
pub struct Dream {
    runtime: SchedulerRuntime,
    shutdown_timeout: Option<Duration>,
}

impl Dream {
    /// Start an embedded DREAM VM from `config`.
    ///
    /// # Errors
    ///
    /// - [`BootError::PanicAbort`] if the binary is compiled `panic = "abort"`
    ///   (the native-call contract requires unwinding).
    /// - [`BootError::AlreadyRunning`] if another [`Dream`] is already live in
    ///   this process (one per process).
    pub fn start(config: DreamConfig) -> Result<Self, BootError> {
        // Check before claiming process-global state.
        check_panic_strategy(cfg!(panic = "abort"))?;

        // Claim the one-per-process guard. `compare_exchange` makes the check +
        // set atomic against a racing second `start`.
        DREAM_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| BootError::AlreadyRunning)?;

        // From here on any early return MUST release the guard, or a failed start
        // would wedge the process. Build under a guard-releasing closure.
        let runtime = match Self::boot(&config) {
            Ok(runtime) => runtime,
            Err(e) => {
                DREAM_RUNNING.store(false, Ordering::Release);
                return Err(e);
            }
        };

        Ok(Self {
            runtime,
            shutdown_timeout: config.shutdown_timeout,
        })
    }

    /// Build the [`SchedulerRuntime`] for the requested runtime-ownership mode.
    fn boot(config: &DreamConfig) -> Result<SchedulerRuntime, BootError> {
        // Seed the scheduler on a dedicated thread. The transient `dreamvm::Vm`
        // owns a current-thread tokio runtime it does NOT use for this path
        // (`build_persistent_scheduler` only reads the code path + modules), but
        // dropping a tokio `Runtime` inside an async context panics -- and
        // `Dream::start` is a first-class call from an embedder's async `main`
        // (the lent-runtime mode). Constructing AND dropping the `Vm` on its own
        // thread keeps that drop off any caller's async context. `Scheduler` is
        // `Send` (SchedulerRuntime already moves it onto its drive thread), so it
        // returns across the join.
        let erl_libs = config.erl_libs.clone();
        let application_bundle = config.application_bundle.clone();
        let mut scheduler = std::thread::spawn(move || {
            let mut vm = dreamvm::Vm::new();
            let mut code_path = dreamvm_code_server::CodePath::new();
            if let Some(erl_libs) = erl_libs {
                // The code server owns the ERL_LIBS rule: each library dir's
                // `<app>/ebin` children. Do not fork that lookup here.
                let sources = dreamvm_code_server::CodePathSources {
                    erl_libs: Some(erl_libs),
                    ..Default::default()
                };
                code_path = dreamvm_code_server::CodePath::from_sources(&sources);
            }
            application_bundle.install(&mut code_path);
            if !code_path.is_empty() {
                vm.configure_code_path(code_path);
            }
            vm.build_persistent_scheduler()
        })
        .join()
        .map_err(|_| BootError::BootPanicked)?;

        let validation = crate::validate_native_registrations(&mut scheduler);
        if validation.imports.should_fail_boot() {
            return Err(BootError::MissingNativeImports {
                targets: validation
                    .imports
                    .missing
                    .iter()
                    .map(|reg| format!("{}:{}/{}", reg.module, reg.function, reg.arity))
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        }

        let runtime = match &config.tokio_handle {
            // Host lends a runtime: DREAM's tasks ride the host's handle.
            Some(handle) => SchedulerRuntime::spawn_with_handle_and_thread_ceiling(
                scheduler,
                handle.clone(),
                config.thread_ceiling,
            ),
            // DREAM owns a runtime (default).
            None => SchedulerRuntime::spawn_with_thread_ceiling(scheduler, config.thread_ceiling),
        };
        Ok(runtime)
    }

    /// The [`Node`] handle into the running VM. Cheap to clone.
    pub fn node(&self) -> &Node {
        self.runtime.node()
    }

    /// Run a bounded graceful drain, join the scheduler thread, and release an
    /// owned Tokio runtime.
    ///
    /// The scheduler first applies the kernel `shutdown_func` and
    /// `shutdown_timeout` hooks, then sends `shutdown` to registered application
    /// masters and drives runnable work until it quiesces or the deadline
    /// expires. [`ShutdownOutcome::TimedOut`] means remaining work was abandoned.
    /// This is an application-master drain, not a promise that every detached or
    /// unsupervised process ran a termination callback.
    ///
    /// Consuming `self` runs the same teardown [`Drop`] would; calling `stop`
    /// makes the shutdown point explicit in the host's `main`.
    pub fn stop(mut self) -> ShutdownOutcome {
        self.runtime.shutdown_with_timeout(self.shutdown_timeout)
    }
}

impl Drop for Dream {
    fn drop(&mut self) {
        // Finish teardown before permitting another process-global VM to start.
        self.runtime.stop_and_join();
        DREAM_RUNNING.store(false, Ordering::Release);
    }
}

/// The panic-strategy boot check, factored from [`Dream::start`] so both arms are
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
}
