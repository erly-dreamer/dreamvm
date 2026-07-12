//! Embedded mode (v0.8 E7): DREAM as a crate a Rust binary links.
//!
//! Every other interop chapter assumes consumer code compiles INTO the `dreamvm`
//! binary. This one is the inverse deployment `14-embedding.md` ratifies: **DREAM
//! links INTO a Rust binary the way SQLite links into an app.** The host owns
//! `main()` and process lifetime; [`Dream`] is a value whose [`Dream::stop`] (and
//! [`Drop`], as the loud fallback) runs the shutdown.
//!
//! ```no_run
//! use dreamvm_host_runtime::{Dream, DreamConfig};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let dream = Dream::start(DreamConfig::headless())?;
//!     let _node = dream.node(); // the same `Node` handle the off-VM callers use
//!
//!     // ... the host app runs; Rust processes spawn via `node.spawn_*`,
//!     //     native gen_servers supervise, typed calls route ...
//!
//!     dream.stop(); // graceful: join the scheduler thread, tear the runtime down
//!     Ok(())
//! }
//! ```
//!
//! # What this promotes
//!
//! [`Dream::start`] is the production constructor: it composes the layer-7 boot
//! wiring (`dreamvm::Vm::build_persistent_scheduler` -- code path, loaded modules,
//! OTP logger ETS) with the layer-8 persistent wrapper ([`HeadlessVm`]) that keeps
//! the scheduler alive on its own thread and hands back a [`Node`]. The mechanics
//! are unchanged from `HeadlessVm`; embedding adds a config surface and lifecycle
//! contract, not a new runtime.
//!
//! # The two runtime-ownership modes (inherited verbatim from [`HeadlessVm`])
//!
//! Both first-class, chosen by whether the config carries a tokio handle:
//!
//! - **DREAM owns its runtime** (default; [`DreamConfig::headless`] with no
//!   handle): zero assumptions about the host, torn down at [`Dream::stop`].
//! - **The host lends a runtime** ([`DreamConfig::tokio_handle`]): the
//!   embedded-in-an-async-app case. DREAM's tasks land on the host's runtime,
//!   whose shutdown ordering MUST outlive `stop()` (stated, not discovered).
//!
//! # The idle-cost contract
//!
//! An embedded DREAM the host is not currently calling costs a memory floor and
//! binary size, never host-path performance: no hooks in host code paths (nothing
//! the host does routes through the VM unless it calls in), and -- critically --
//! **no global-allocator takeover**. This module lives in `dreamvm-host-runtime`
//! (which sets no `#[global_allocator]`), NOT in `dreamvm-cli` (which does, as a
//! *binary* default). The host's allocator choice stands. See the E7 report for
//! the crate-home derivation.
//!
//! # Honest limits (v1)
//!
//! - **One [`Dream`] per process.** Per-VM statics (the atom registry,
//!   persistent-term, immediate-atom table) make concurrent multi-instance a real
//!   project, not a flag: a second [`Dream::start`] while one is live returns
//!   [`BootError::AlreadyRunning`]. A sequential start-after-stop is permitted --
//!   the statics are quiescent once the first `Dream` has stopped.
//! - **Headless profile only, this increment.** [`DreamConfig::headless`] is the
//!   "Lua mode": embedded logic + native supervision, no distribution, no EPMD.
//!   The full-cluster-citizen profile (`DreamConfig::node`) needs the daemon's
//!   distribution wiring, which the promoted headless seam deliberately excludes
//!   (`headless.rs`: "minus distribution / EPMD / signal handling"). It is not
//!   faked here; see the E7 report.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::headless::HeadlessVm;
use crate::node::Node;
use crate::process_tier::DEFAULT_THREAD_CEILING;

/// Process-global guard enforcing the one-`Dream`-per-process rule. Set on a
/// successful [`Dream::start`], cleared when the [`Dream`] is dropped (via
/// [`Dream::stop`] or the fallback [`Drop`]). A concurrent second start observes
/// `true` and is refused; a sequential start after the first has stopped succeeds.
static DREAM_RUNNING: AtomicBool = AtomicBool::new(false);

/// Why an embedded [`Dream::start`] refused to boot.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// The binary was compiled with `panic = "abort"`. The native-call contract
    /// rides unwinding -- a Rust panic inside a `#[bif]` body or a native process
    /// must unwind to the catch at the call boundary, not abort the whole VM
    /// (05-lifecycle.md). This is the same refusal `dreamvm build` makes at
    /// generation time, checked here at `Dream::start` for an embedder compiling
    /// their own binary.
    #[error(
        "DREAM refuses to start under panic=abort: the native-call contract \
         requires unwinding (05-lifecycle.md). Remove `-C panic=abort` from \
         RUSTFLAGS and set `panic = \"unwind\"` in your binary's release profile."
    )]
    PanicAbort,

    /// A [`Dream`] is already running in this process. Per-VM statics make
    /// concurrent multi-instance a real project, not a flag (14-embedding.md's
    /// known-limitations posture); stop the live one first, or run a single VM.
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
}

/// The boot profile: which substrate a [`Dream`] brings up.
///
/// Only the headless profile ships this increment. The full-cluster-citizen
/// (`node`) profile is deliberately absent, not stubbed -- it needs distribution
/// machinery the promoted headless seam excludes (see the module docs + E7 report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BootProfile {
    /// No distribution, no EPMD, minimal boot set: embedded logic + native
    /// supervision only. The "Lua mode" (14-embedding.md rung 1).
    Headless,
}

/// Programmatic boot configuration for [`Dream::start`] -- the config STRUCT is
/// the `dream.toml` schema reached in code (14-embedding.md).
///
/// Construct a profile (`DreamConfig::headless()`), then layer knobs with the
/// builder methods.
#[derive(Clone)]
pub struct DreamConfig {
    profile: BootProfile,
    /// A host-lent tokio runtime handle. `Some` selects the host-owns-the-runtime
    /// mode; `None` (default) makes DREAM own its runtime.
    tokio_handle: Option<tokio::runtime::Handle>,
    /// The P6 thread-tier pool ceiling: the max concurrent
    /// [`Node::spawn_thread`] OS-thread processes before a spawn is refused.
    thread_ceiling: usize,
    /// `:`-separated OTP-style LIBRARY dirs (the `ERL_LIBS` rule). `None` (the
    /// default) means an empty code path: no BEAM module is resolvable at all.
    erl_libs: Option<String>,
}

impl DreamConfig {
    /// The headless profile: no distribution, no EPMD, an empty module set --
    /// embedded logic + native supervision inside one Rust binary. Most embedders
    /// start and stay here (14-embedding.md's adoption ladder, rung 1).
    pub fn headless() -> Self {
        Self {
            profile: BootProfile::Headless,
            tokio_handle: None,
            thread_ceiling: DEFAULT_THREAD_CEILING,
            erl_libs: None,
        }
    }

    /// Put BEAM code on the embedded VM's code path.
    ///
    /// **Without this, no BEAM module is resolvable at all** -- not `lists`, not
    /// `gen_server`, not `erl_eval`. A bare [`DreamConfig::headless`] VM hosts
    /// native Rust processes and nothing else, which is the right floor for the
    /// "Lua mode" embedder but a surprise for anyone who expects to reach OTP.
    ///
    /// `erl_libs` is a `:`-separated list of OTP-style LIBRARY directories -- the
    /// `ERL_LIBS` rule, where each entry holds `<app>/ebin` children. So an OTP
    /// install is `<root>/lib`, and Elixir rides the same path:
    ///
    /// ```no_run
    /// # use dreamvm_host_runtime::{Dream, DreamConfig};
    /// // OTP only: `lists`, `gen_server`, `compile`, `erl_eval` all resolve.
    /// let dream = Dream::start(
    ///     DreamConfig::headless().erl_libs("/usr/lib/erlang/lib"),
    /// ).unwrap();
    ///
    /// // OTP + Elixir.
    /// let dream = Dream::start(
    ///     DreamConfig::headless().erl_libs("/usr/lib/erlang/lib:/usr/lib/elixir/lib"),
    /// ).unwrap();
    /// # let _ = dream;
    /// ```
    ///
    /// Modules lazy-load from here on first reference, exactly as in the daemon.
    /// This does NOT boot the application controller or any OTP application (see
    /// the module docs): code becomes *reachable*, not *started*.
    pub fn erl_libs(mut self, erl_libs: impl Into<String>) -> Self {
        self.erl_libs = Some(erl_libs.into());
        self
    }

    /// Lend DREAM the host's tokio runtime instead of DREAM building its own (the
    /// embedded-in-an-async-app case). DREAM's async work -- offloaded async BIFs,
    /// native gen_server drive tasks -- lands on `handle`'s runtime.
    ///
    /// The host's runtime and its shutdown ordering MUST outlive the [`Dream`]:
    /// [`Dream::stop`] joins the scheduler thread but does NOT tear down a lent
    /// runtime (the host owns it).
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Set the thread-tier pool ceiling (default [`DEFAULT_THREAD_CEILING`]): the
    /// maximum number of concurrent OS-thread ([`Node::spawn_thread`]) processes
    /// before a spawn returns `PoolSaturated`.
    pub fn thread_ceiling(mut self, ceiling: usize) -> Self {
        self.thread_ceiling = ceiling;
        self
    }
}

/// A running, embedded DREAM VM.
///
/// Obtained from [`Dream::start`]. Hand [`Dream::node`] clones to as many host
/// threads / tokio tasks as need to reach the VM. Dropping the `Dream` (or calling
/// [`Dream::stop`]) stops the scheduler thread and clears the one-per-process
/// guard.
pub struct Dream {
    vm: HeadlessVm,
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
        // The panic-strategy check is FIRST: it is a compile-time property of the
        // binary, so a bad profile fails loud before any state is claimed.
        check_panic_strategy(cfg!(panic = "abort"))?;

        // Claim the one-per-process guard. `compare_exchange` makes the check +
        // set atomic against a racing second `start`.
        DREAM_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| BootError::AlreadyRunning)?;

        // From here on any early return MUST release the guard, or a failed start
        // would wedge the process. Build under a guard-releasing closure.
        let vm = match Self::boot(&config) {
            Ok(vm) => vm,
            Err(e) => {
                DREAM_RUNNING.store(false, Ordering::Release);
                return Err(e);
            }
        };

        Ok(Self { vm })
    }

    /// Build the [`HeadlessVm`] for `config`'s profile + runtime-ownership mode.
    fn boot(config: &DreamConfig) -> Result<HeadlessVm, BootError> {
        // Seed the scheduler on a dedicated thread. The transient `dreamvm::Vm`
        // owns a current-thread tokio runtime it does NOT use for this path
        // (`build_persistent_scheduler` only reads the code path + modules), but
        // dropping a tokio `Runtime` inside an async context panics -- and
        // `Dream::start` is a first-class call from an embedder's async `main`
        // (the lent-runtime mode). Constructing AND dropping the `Vm` on its own
        // thread keeps that drop off any caller's async context. `Scheduler` is
        // `Send` (HeadlessVm already moves it onto its drive thread), so it
        // returns across the join.
        let profile = config.profile;
        let erl_libs = config.erl_libs.clone();
        let scheduler = std::thread::spawn(move || match profile {
            // Headless: a minimal boot set, and a code path only if the embedder
            // asked for one (`DreamConfig::erl_libs`). Without it the module set
            // is empty and no BEAM module resolves.
            BootProfile::Headless => {
                let mut vm = dreamvm::Vm::new();
                if let Some(erl_libs) = erl_libs {
                    // The code server's own ERL_LIBS rule: each library dir's
                    // `<app>/ebin` children. One owner, no second lookup path.
                    let sources = dreamvm_code_server::CodePathSources {
                        erl_libs: Some(erl_libs),
                        ..Default::default()
                    };
                    vm.configure_code_path(dreamvm_code_server::CodePath::from_sources(&sources));
                }
                vm.build_persistent_scheduler()
            }
        })
        .join()
        .map_err(|_| BootError::BootPanicked)?;

        let vm = match &config.tokio_handle {
            // Host lends a runtime: DREAM's tasks ride the host's handle.
            Some(handle) => HeadlessVm::spawn_with_handle(scheduler, handle.clone()),
            // DREAM owns a runtime (default).
            None => HeadlessVm::spawn_with_thread_ceiling(scheduler, config.thread_ceiling),
        };
        Ok(vm)
    }

    /// The [`Node`] handle into the running VM. Cheap to clone.
    pub fn node(&self) -> &Node {
        self.vm.node()
    }

    /// Stop the VM gracefully: join the scheduler thread and (in the DREAM-owns
    /// mode) tear down the runtime, then release the one-per-process guard.
    ///
    /// Consuming `self` runs the same teardown [`Drop`] would; calling `stop`
    /// makes the shutdown point explicit in the host's `main`.
    pub fn stop(self) {
        // Dropping `self` fires `Drop`, which joins the scheduler thread (via
        // `HeadlessVm`'s own `Drop`) and clears the guard.
    }
}

impl Drop for Dream {
    fn drop(&mut self) {
        // `self.vm`'s own `Drop` stops + joins the scheduler thread and tears down
        // an owned runtime; it runs after this body. Release the process guard so a
        // fresh `Dream::start` can succeed once this VM is gone.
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
