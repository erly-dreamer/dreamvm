//! Original native net-kernel producer cancellation and completion fence.
//!
//! The transport owner and host child share this one lifecycle. The child
//! driver is outside its auxiliary-task count, so quiescing producers cannot
//! wait on the transport-stop reply that the same driver awaits.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Notify;

/// A completion fence for one restartable native `net_kernel` incarnation.
///
/// Stopping rejects new connection-reply tasks, wakes the drive loop, and
/// waits through each supervised task's panic/cancellation translation. Once
/// [`Self::stop`] returns, its ordinary drive and reply producers are retired.
/// The supervised child may still publish its original generation-bound
/// terminal completion after transport shutdown. This fence does not join
/// that child or authorize terminating it recursively.
#[derive(Clone)]
#[doc(hidden)]
pub struct NetKernelHostLifecycle {
    state: Arc<NetKernelHostLifecycleState>,
}

struct NetKernelHostLifecycleState {
    stopping: AtomicBool,
    active_tasks: AtomicUsize,
    changed: Notify,
}

/// One original auxiliary producer's completion credit.
#[doc(hidden)]
pub struct NetKernelHostTaskGuard {
    lifecycle: NetKernelHostLifecycle,
}

impl NetKernelHostLifecycle {
    /// Create an accepting lifecycle for one native incarnation.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(NetKernelHostLifecycleState {
                stopping: AtomicBool::new(false),
                active_tasks: AtomicUsize::new(0),
                changed: Notify::new(),
            }),
        }
    }

    /// Reserve a producer credit unless this incarnation is stopping.
    ///
    /// Admission and `stop` form a store-then-load handshake over two atomics
    /// (`active_tasks`/`stopping`). Acquire/Release does not order a store
    /// before a later load of another location, so every access on that pair
    /// is `SeqCst`; otherwise `stop` could see no tasks while a task saw no stop.
    pub fn begin_task(&self) -> Option<NetKernelHostTaskGuard> {
        if self.state.stopping.load(Ordering::SeqCst) {
            return None;
        }
        self.state.active_tasks.fetch_add(1, Ordering::SeqCst);
        if self.state.stopping.load(Ordering::SeqCst) {
            self.finish_task();
            return None;
        }
        Some(NetKernelHostTaskGuard {
            lifecycle: self.clone(),
        })
    }

    fn finish_task(&self) {
        let previous = self.state.active_tasks.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(previous > 0, "net_kernel task count underflow");
        self.state.changed.notify_waiters();
    }

    /// Wait until this incarnation selects stop.
    pub async fn cancelled(&self) {
        loop {
            if self.state.stopping.load(Ordering::SeqCst) {
                return;
            }
            let changed = self.state.changed.notified();
            if self.state.stopping.load(Ordering::SeqCst) {
                return;
            }
            changed.await;
        }
    }

    /// Stop admission and wake the original producers without joining them.
    pub fn begin_stop(&self) {
        self.state.stopping.store(true, Ordering::SeqCst);
        self.state.changed.notify_waiters();
    }

    /// Whether this original incarnation has selected stop.
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.state.stopping.load(Ordering::SeqCst)
    }

    /// Stop task admission and wait until every task and watcher has settled.
    ///
    /// This fences production but does not apply already-enqueued host effects.
    /// The scheduler-owning caller must drain them before terminating the
    /// supervisor pid used as their sender.
    pub async fn stop(&self) {
        self.begin_stop();
        loop {
            if self.state.active_tasks.load(Ordering::SeqCst) == 0 {
                return;
            }
            let changed = self.state.changed.notified();
            if self.state.active_tasks.load(Ordering::SeqCst) == 0 {
                return;
            }
            changed.await;
        }
    }
}

impl Drop for NetKernelHostTaskGuard {
    fn drop(&mut self) {
        self.lifecycle.finish_task();
    }
}

impl Default for NetKernelHostLifecycle {
    fn default() -> Self {
        Self::new()
    }
}
