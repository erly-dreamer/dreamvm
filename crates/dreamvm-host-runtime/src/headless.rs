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
//! `Dream::start`; it is the mechanics, not the embedding API. Single node,
//! single scheduler: an async BIF invoked by eval'd code runs inline (no
//! multi-thread offload), exactly the `run_scheduled` semantics.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use dreamvm_sched::{RunResult, Scheduler};

use crate::Node;

/// A DREAM VM running persistently on a dedicated scheduler thread, with a
/// [`Node`] handle for off-VM callers.
///
/// Dropping it (or calling [`HeadlessVm::shutdown`]) stops the scheduler thread
/// and joins it.
pub struct HeadlessVm {
    node: Node,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HeadlessVm {
    /// Take a seeded scheduler (from `dreamvm::Vm::build_persistent_scheduler`)
    /// and keep it alive on a dedicated thread, handing back a handle carrying a
    /// [`Node`] into it.
    ///
    /// The `Node`'s senders are cloned off the scheduler BEFORE it moves onto its
    /// thread; the thread then owns it for the VM's lifetime.
    pub fn spawn(mut scheduler: Scheduler) -> Self {
        let node = Node::new(scheduler.eval_handle());

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("dreamvm-headless".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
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

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for HeadlessVm {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}
