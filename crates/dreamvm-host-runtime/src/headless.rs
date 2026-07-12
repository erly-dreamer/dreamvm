//! The persistent headless boot (v0.8 C3): a running scheduler owned by a
//! dedicated thread, handing back a [`Node`] and a shutdown handle.
//!
//! A [`Node`] is meaningless against the stateless per-call `dreamvm::Vm::call`
//! path (each builds a throwaway scheduler and drops it): off-VM `eval` needs a
//! scheduler that stays ALIVE to drain the ingress and run the runner.
//! [`HeadlessVm::spawn`] takes a scheduler seeded by
//! `dreamvm::Vm::build_persistent_scheduler` (the boot wiring -- code path,
//! modules, logger ETS) and keeps it alive on its own thread driving `run_one`
//! + idle-park, minus distribution / EPMD / signal handling.
//!
//! Layer note: the boot WIRING lives in the `dreamvm` crate (layer 7, it owns
//! module loading), but the persistent WRAPPER lives here (layer 8) because a
//! `Node` cannot be named from layer 7. The two compose: layer 7 builds the
//! `Scheduler`, layer 8 pairs it with a `Node` and a drive thread.
//!
//! This is the internal seam E7 (embedded mode) later promotes to
//! `Dream::start` -- E7 INHERITS this two-mode runtime shape verbatim; it adds
//! the boot profiles + config surface, not a new runtime contract. Single node,
//! single scheduler.
//!
//! The scheduler thread is ENTERED into a multi-thread tokio runtime so
//! `Handle::current()` resolves on it: an async BIF invoked by eval'd code
//! offloads (rather than running inline), and a `Node::spawn_gen_server` factory
//! can launch its gen_server drive task -- the same wiring the daemon's
//! `drive_scheduler` thread uses, minus distribution / EPMD / signals. The
//! runtime follows `14-embedding.md`'s ratified TWO-MODE contract, both
//! first-class:
//!
//! - [`HeadlessVm::spawn`] -- DREAM OWNS the runtime (default; zero assumptions
//!   about the host; torn down at shutdown via `shutdown_background`).
//! - [`HeadlessVm::spawn_with_handle`] -- the host LENDS a runtime via a
//!   `tokio::runtime::Handle` (the embedded-in-an-async-app case; DREAM's tasks
//!   land on the host's runtime, whose shutdown ordering must outlive this VM).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use dreamvm_sched::{RunResult, Scheduler};

use crate::Node;
use crate::process_tier::{DEFAULT_THREAD_CEILING, ThreadTierPool};

/// A DREAM VM running persistently on a dedicated scheduler thread, with a
/// [`Node`] handle for off-VM callers.
///
/// Dropping it (or calling [`HeadlessVm::shutdown`]) stops the scheduler thread
/// and joins it.
pub struct HeadlessVm {
    node: Node,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// The runtime the scheduler thread is entered into (async BIF offload +
    /// gen_server drive tasks). Kept alive for the VM's lifetime; torn down AFTER
    /// the scheduler thread is joined, via `shutdown_background` so the teardown
    /// never blocks (a blocking `Runtime` drop is forbidden inside an async
    /// context -- an embedder may well drop the VM from a tokio task).
    runtime: Option<tokio::runtime::Runtime>,
}

impl HeadlessVm {
    /// Take a seeded scheduler (from `dreamvm::Vm::build_persistent_scheduler`)
    /// and keep it alive on a dedicated thread, handing back a handle carrying a
    /// [`Node`] into it. DREAM OWNS its tokio runtime (the default mode of the
    /// ratified two-mode embedding contract, `14-embedding.md`: zero assumptions
    /// about the host).
    ///
    /// The `Node`'s senders are cloned off the scheduler BEFORE it moves onto its
    /// thread; the thread then owns it for the VM's lifetime.
    pub fn spawn(scheduler: Scheduler) -> Self {
        Self::spawn_with_thread_ceiling(scheduler, DEFAULT_THREAD_CEILING)
    }

    /// [`spawn`](Self::spawn) with an explicit thread-tier pool ceiling (P6): the
    /// maximum number of concurrent [`Node::spawn_process`](crate::Node) OS-thread
    /// processes before a spawn returns `PoolSaturated`. The default
    /// ([`spawn`](Self::spawn)) is `128`.
    pub fn spawn_with_thread_ceiling(scheduler: Scheduler, thread_ceiling: usize) -> Self {
        // A multi-thread runtime the scheduler thread enters: async BIFs offload
        // onto it, and a spawned gen_server's drive task rides it.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("headless tokio runtime builds");
        let handle = runtime.handle().clone();
        Self::spawn_inner(scheduler, handle, Some(runtime), thread_ceiling)
    }

    /// Take a seeded scheduler and drive it on a dedicated thread that enters a
    /// LENT tokio runtime `handle` (the host-owns-the-runtime mode of the
    /// `14-embedding.md` contract: `.tokio_handle(h)` -- DREAM's tasks land on the
    /// host's runtime). The host's runtime + its shutdown ordering MUST outlive
    /// this VM (`stop()`/`Drop` joins the scheduler thread but does NOT tear down
    /// the lent runtime -- the host owns it).
    pub fn spawn_with_handle(scheduler: Scheduler, handle: tokio::runtime::Handle) -> Self {
        Self::spawn_with_handle_and_thread_ceiling(scheduler, handle, DEFAULT_THREAD_CEILING)
    }

    pub(crate) fn spawn_with_handle_and_thread_ceiling(
        scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        thread_ceiling: usize,
    ) -> Self {
        Self::spawn_inner(scheduler, handle, None, thread_ceiling)
    }

    /// Shared spine: clone the `Node`'s senders, then drive the scheduler on a
    /// dedicated thread entered into `handle`. `owned_runtime` is `Some` only when
    /// DREAM built the runtime (torn down at shutdown); `None` for a lent handle.
    fn spawn_inner(
        mut scheduler: Scheduler,
        handle: tokio::runtime::Handle,
        owned_runtime: Option<tokio::runtime::Runtime>,
        thread_ceiling: usize,
    ) -> Self {
        let node = Node::new(
            scheduler.eval_handle(),
            scheduler.spawn_child_sender(),
            ThreadTierPool::new(thread_ceiling),
        );

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("dreamvm-headless".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
                // Enter the runtime so `Handle::current()` resolves on this
                // thread (async-BIF offload; gen_server drive-task spawn).
                let _guard = handle.enter();
                while !stop_thread.load(Ordering::Relaxed) {
                    // Idle: park briefly so an arriving eval op wakes us within the
                    // backstop rather than busy-spinning a core.
                    if let RunResult::Drained = scheduler.run_one() {
                        scheduler.park_for_io_public(1);
                    }
                }
            })
            .expect("spawn headless scheduler thread");

        Self {
            node,
            stop,
            thread: Some(thread),
            runtime: owned_runtime,
        }
    }

    /// The [`Node`] handle into this running VM. Cheap to clone; hand clones to
    /// as many tokio tasks / OS threads as need to reach the VM.
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Stop the scheduler thread and join it. Idempotent with `Drop`.
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    pub(crate) fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Tear the runtime down AFTER the scheduler thread is joined (no drive
        // task references the scheduler now). `shutdown_background` is
        // non-blocking, so this is safe even when the VM is dropped from inside a
        // tokio task (a blocking `Runtime` drop would panic there).
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Drop for HeadlessVm {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}
