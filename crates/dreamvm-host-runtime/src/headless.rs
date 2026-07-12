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
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dreamvm_sched::{RunResult, Scheduler};

use crate::Node;
use crate::process_tier::{DEFAULT_THREAD_CEILING, ThreadTierPool};

/// Default upper bound for an explicit embedded shutdown drain.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// How an explicit embedded shutdown finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownOutcome {
    /// Kernel shutdown hooks ran and the scheduler reached a quiescent state.
    Drained,
    /// The configured deadline elapsed; remaining work was abandoned before
    /// the scheduler thread was joined.
    TimedOut,
    /// The scheduler thread stopped before it could acknowledge the request.
    SchedulerStopped,
}

struct ShutdownRequest {
    started: Instant,
    timeout: Option<Duration>,
    reply: std::sync::mpsc::SyncSender<ShutdownOutcome>,
}

/// A DREAM VM running persistently on a dedicated scheduler thread, with a
/// [`Node`] handle for off-VM callers.
///
/// Dropping it (or calling [`HeadlessVm::shutdown`]) stops the scheduler thread
/// and joins it.
pub struct HeadlessVm {
    node: Node,
    stop: Arc<AtomicBool>,
    shutdown_tx: Sender<ShutdownRequest>,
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
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<ShutdownRequest>();
        let thread = std::thread::Builder::new()
            .name("dreamvm-headless".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
                // Enter the runtime so `Handle::current()` resolves on this
                // thread (async-BIF offload; gen_server drive-task spawn).
                let _guard = handle.enter();
                while !stop_thread.load(Ordering::Relaxed) {
                    if let Ok(request) = shutdown_rx.try_recv() {
                        let outcome =
                            drain_for_shutdown(&mut scheduler, request.started, request.timeout);
                        let _ = request.reply.send(outcome);
                        return;
                    }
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
            shutdown_tx,
            thread: Some(thread),
            runtime: owned_runtime,
        }
    }

    /// The [`Node`] handle into this running VM. Cheap to clone; hand clones to
    /// as many tokio tasks / OS threads as need to reach the VM.
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Run the bounded embedded shutdown drain, then join the scheduler thread.
    pub fn shutdown(mut self) -> ShutdownOutcome {
        self.shutdown_with_timeout(None)
    }

    pub(crate) fn shutdown_with_timeout(&mut self, timeout: Option<Duration>) -> ShutdownOutcome {
        let Some(thread) = self.thread.take() else {
            return ShutdownOutcome::SchedulerStopped;
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        if self
            .shutdown_tx
            .send(ShutdownRequest {
                started: Instant::now(),
                timeout,
                reply: reply_tx,
            })
            .is_err()
        {
            let _ = thread.join();
            self.release_runtime();
            return ShutdownOutcome::SchedulerStopped;
        }
        let outcome = reply_rx.recv().unwrap_or(ShutdownOutcome::SchedulerStopped);
        let _ = thread.join();
        self.release_runtime();
        outcome
    }

    pub(crate) fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.release_runtime();
    }

    fn release_runtime(&mut self) {
        // Tear the runtime down AFTER the scheduler thread is joined (no drive
        // task references the scheduler now). `shutdown_background` is
        // non-blocking, so this is safe even when the VM is dropped from inside a
        // tokio task (a blocking `Runtime` drop would panic there).
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

fn drain_for_shutdown(
    scheduler: &mut Scheduler,
    started: Instant,
    requested: Option<Duration>,
) -> ShutdownOutcome {
    let mut timeout_ms = requested.map(|timeout| {
        let millis = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        if timeout.is_zero() { 0 } else { millis.max(1) }
    });
    let fallback_ms = u64::try_from(DEFAULT_SHUTDOWN_TIMEOUT.as_millis()).unwrap_or(u64::MAX);
    let hooks_completed =
        scheduler.apply_kernel_shutdown_hooks_bounded(&mut timeout_ms, started, fallback_ms);
    scheduler.begin_shutdown_drain();
    if !hooks_completed {
        return ShutdownOutcome::TimedOut;
    }

    let timeout = timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_SHUTDOWN_TIMEOUT);
    let deadline = started.checked_add(timeout);
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return ShutdownOutcome::TimedOut;
        }
        match scheduler.run_one() {
            RunResult::Drained | RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                return ShutdownOutcome::Drained;
            }
            _ => {}
        }
    }
}

impl Drop for HeadlessVm {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}
