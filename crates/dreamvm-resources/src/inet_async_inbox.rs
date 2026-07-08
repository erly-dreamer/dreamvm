//! Async-completion inbox for `prim_inet:async_accept/2` (and `prim_tty`'s
//! `enif_select` notifications).
//!
//! # What this is
//!
//! A per-VM MPSC buffer that async accept tasks push
//! `{inet_async, ListenSocket, Ref, Result}` completions onto, and the
//! scheduler drains at slot entry to deliver them to the waiting caller's
//! mailbox.
//!
//! The mechanism is shape-agnostic (a `(Pid, Term)` pair delivered
//! verbatim), and `prim_tty`'s select watcher (`dreamvm-bif-erlang::
//! prim_tty::arm_select_watcher`) rides the same channel for its
//! `{select, TTY, Ref, ready_input}` notifications -- the `enif_select`
//! equivalent. If a third non-inet producer appears, rename this module
//! to reflect the generic task-to-mailbox delivery role.
//!
//! # Per-VM ownership (mirrors [`crate::socket_delivery`]'s Phase 2 lift)
//!
//! This inbox used to live behind a process-wide `OnceLock<Mutex<Vec>>`
//! static, making it a single point of cross-VM contamination: two
//! `Scheduler`s in the same OS process (the cargo-test-parallelism case, and
//! any multi-VM-per-process scenario) shared one buffer. Because each
//! `Scheduler::new` mints pids from its *own* `PidGenerator` under the same
//! `nonode@nohost` node atom, the two VMs' pid namespaces collide on
//! `(id, serial)`, and `ProcessTable::contains` normalises a pid's creation
//! away before lookup ([`dreamvm_process::ProcessTable::localize_pid_for_lookup`]).
//! So scheduler A's `contains` could match a completion addressed to scheduler
//! B's like-numbered pid, steal it, and deliver it to A's unrelated process --
//! B's listener then sees `{error, closed}`. That was the intermittent
//! cross-test failure the eldap / ftp lanes worked around by serialising.
//!
//! Lifting the inbox to per-VM closes the seam structurally: each `Scheduler`
//! carries its own `Arc<InetAsyncInbox>` (shared across the N sibling
//! schedulers of ONE VM via `Environment`) and installs it into the
//! slot-scoped thread-local [`CURRENT_INBOX`] around every dispatch step,
//! mirroring `socket_delivery::CURRENT_REGISTRY`. The push free function
//! resolves to *this* VM's inbox; off-slot callers fall back to a per-thread
//! instance so parallel cargo-test threads still isolate.
//!
//! Within ONE VM at `+S>1` the routing was already correct (the N siblings
//! share one `Arc<PidGenerator>`, so every local pid is globally unique and
//! lives in exactly one sibling's table; [`drain_where`] with
//! `ProcessTable::contains` routes each completion to its owner). The per-VM
//! lift is about multi-VM-in-one-process isolation, not `+S>1` correctness.
//!
//! # Why it lives here (layer placement)
//!
//! The producer is a tokio task spawned inside `dreamvm-bif-inet` (layer 6)
//! when `prim_inet:async_accept/2` is called. The consumer is the scheduler
//! (`dreamvm-sched`, layer 7). Both sides already depend on
//! `dreamvm-resources` (layer 5); placing this module here avoids any
//! inverted edge, matching the same rationale as [`crate::socket_delivery`]
//! and [`crate::dist_inbox`].
//!
//! # Sans-IO
//!
//! No async, no I/O. Only `std::sync::Mutex` and `Arc`. Per ADR 0002 the
//! layer-5 crates are foundation tier.
//!
//! # OTP shape
//!
//! `prim_inet:async_accept/2` calls `ctl_cmd(L, ?INET_REQ_ACCEPT, ...)`.
//! The C driver posts `{inet_async, ListenSocket, Ref, {ok, AcceptedSocket}}`
//! (on success) or `{inet_async, ListenSocket, Ref, {error, Reason}}` (on
//! failure) to the caller's mailbox (`async_reply` in `inet_drv.c`).
//!
//! OTP source: `erts/emulator/drivers/common/inet_drv.c` `async_reply`;
//! `erts/preloaded/src/prim_inet.erl` `async_accept/2`.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_term::{Pid, Term};

/// Soft-cap depth at which the inet-async inbox flags backlog on its
/// `soft_cap_hits` counter (resilience metric, item #203).
///
/// A *depth metric threshold*, not a hard bound. A completion here is a fully
/// formed `{inet_async, LSock, Ref, Result}` reply owed to a specific waiting
/// acceptor: dropping it hangs that acceptor forever, so the inbox never drops.
/// Blocking the producer is not an option either -- the producer is a tokio
/// accept-worker task, and a blocking park there stalls the shared reactor (the
/// `Handle::block_on`-in-a-worker anti-pattern). In practice the depth is
/// naturally bounded by the number of outstanding `prim_inet:async_accept/2`
/// calls, which user code controls, so an observed high-water gauge plus this
/// overflow counter is the proportionate resilience surface: it makes a backlog
/// visible without changing the accept protocol.
pub const INET_ASYNC_SOFT_CAP: usize = 4096;

/// One completed `async_accept` result pending delivery to the caller.
#[derive(Debug, Clone)]
pub struct InetAsyncCompletion {
    /// The process that called `prim_inet:async_accept/2` and awaits the
    /// `{inet_async, ListenSocket, Ref, Result}` message.
    pub to: Pid,
    /// The fully-formed `{inet_async, ListenSocket, Ref, Result}` term ready
    /// for insertion into the caller's mailbox.
    pub msg: Term,
}

/// Per-VM async-completion inbox backed by a `Mutex<Vec>`.
///
/// Each `Scheduler` owns one inside an `Arc` (shared across the N siblings of
/// one VM via `Environment`), installs it into [`CURRENT_INBOX`] for the slot,
/// and drains its own `Arc` directly at slot entry.
#[derive(Default)]
pub struct InetAsyncInbox {
    buf: Mutex<Vec<InetAsyncCompletion>>,
    /// Current queued completion count.
    ///
    /// Mirrors `buf.len()` so scheduler slot drains can skip the mutex on the
    /// common no-completion path.
    queued: AtomicUsize,
    /// Highest queued depth ever observed (monotonic gauge, item #203).
    high_water: AtomicUsize,
    /// Count of pushes that landed while the inbox was at or over
    /// [`INET_ASYNC_SOFT_CAP`] (monotonic).
    soft_cap_hits: AtomicU64,
}

impl InetAsyncInbox {
    /// Create an empty per-VM inbox.
    pub fn new() -> Self {
        Self::default()
    }

    /// Push one completed result.
    ///
    /// Called from a tokio worker task after the accept future resolves.
    /// Never blocks beyond the time to acquire the mutex (no I/O, no `.await`).
    ///
    /// Records the resilience depth metrics (high-water gauge and the
    /// [`INET_ASYNC_SOFT_CAP`] overflow counter). The completion is always
    /// enqueued -- never dropped -- because it is a reply owed to a specific
    /// waiting acceptor; see [`INET_ASYNC_SOFT_CAP`].
    pub fn push(&self, to: Pid, msg: Term) {
        let depth = {
            let mut buf = self.buf.lock().expect("inet_async_inbox poisoned");
            buf.push(InetAsyncCompletion { to, msg });
            buf.len()
        };
        self.queued.store(depth, Ordering::Relaxed);
        self.high_water.fetch_max(depth, Ordering::Relaxed);
        if depth >= INET_ASYNC_SOFT_CAP {
            self.soft_cap_hits.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Current number of undrained completions -- the live inbox depth
    /// (resilience metric, item #203).
    pub fn len(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }

    /// Whether the inbox currently holds no completions.
    pub fn is_empty(&self) -> bool {
        self.buf
            .lock()
            .expect("inet_async_inbox poisoned")
            .is_empty()
    }

    /// Highest depth ever observed on this inbox (monotonic gauge).
    pub fn high_water(&self) -> usize {
        self.high_water.load(Ordering::Relaxed)
    }

    /// Count of pushes that landed while the inbox was at or over
    /// [`INET_ASYNC_SOFT_CAP`].
    pub fn soft_cap_hits(&self) -> u64 {
        self.soft_cap_hits.load(Ordering::Relaxed)
    }

    /// Drain all pending completions in one lock acquisition.
    pub fn drain(&self) -> Vec<InetAsyncCompletion> {
        if self.queued.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }
        let mut buf = self.buf.lock().expect("inet_async_inbox poisoned");
        let drained = std::mem::take(&mut *buf);
        self.queued.store(buf.len(), Ordering::Relaxed);
        drained
    }

    /// Drain only the completions whose destination satisfies `keep`, leaving
    /// the rest queued for another scheduler's slot. See the [`drain_where`]
    /// free function for the multi-scheduler rationale.
    pub fn drain_where(&self, keep: impl Fn(&Pid) -> bool) -> Vec<InetAsyncCompletion> {
        if self.queued.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }

        let mut buf = self.buf.lock().expect("inet_async_inbox poisoned");
        // Partition in place: matching completions move to `taken`, the rest
        // stay (order-preserving for both, so per-destination FIFO holds).
        let mut taken = Vec::new();
        let mut remain = Vec::with_capacity(buf.len());
        for c in std::mem::take(&mut *buf) {
            if keep(&c.to) {
                taken.push(c);
            } else {
                remain.push(c);
            }
        }
        *buf = remain;
        self.queued.store(buf.len(), Ordering::Relaxed);
        taken
    }
}

thread_local! {
    /// The per-VM inbox installed by the Scheduler driving the current slot.
    /// `None` outside a slot (unit tests, daemon pre-slot wiring); the
    /// free-function shims fall back to [`fallback_inbox`] in that case so
    /// off-slot callers still see a functioning inbox.
    static CURRENT_INBOX: RefCell<Option<Arc<InetAsyncInbox>>> = const { RefCell::new(None) };
}

/// Install `inbox` as the per-VM async-completion inbox for the running
/// scheduler slot. Paired with [`clear_current_inbox`] at slot end. The `Arc`
/// is cheap to clone; each Scheduler holds its own and installs the same `Arc`
/// every slot.
pub fn set_current_inbox(inbox: Arc<InetAsyncInbox>) {
    CURRENT_INBOX.with(|c| *c.borrow_mut() = Some(inbox));
}

/// Remove the per-VM inbox from the slot-scoped thread-local. Paired with
/// [`set_current_inbox`] at slot start.
pub fn clear_current_inbox() {
    CURRENT_INBOX.with(|c| *c.borrow_mut() = None);
}

/// The slot-scoped per-VM inbox, if a scheduler slot is currently active on
/// this thread.
pub fn current_inbox() -> Option<Arc<InetAsyncInbox>> {
    CURRENT_INBOX.with(|c| c.borrow().clone())
}

/// Per-thread fallback for off-slot callers (unit tests, daemon pre-slot
/// wiring).
///
/// Cross-VM isolation still holds *between schedulers*: each Scheduler carries
/// its own `Arc<InetAsyncInbox>` and installs it; only off-slot legacy paths
/// land here. The fallback is **per OS thread** rather than process-wide so
/// parallel cargo-test threads don't share completion state -- preserving the
/// implicit isolation `cargo test` parallelism requires. This mirrors
/// [`crate::socket_delivery::fallback_registry`].
pub fn fallback_inbox() -> Arc<InetAsyncInbox> {
    thread_local! {
        static THREAD_FALLBACK: Arc<InetAsyncInbox> = Arc::new(InetAsyncInbox::new());
    }
    THREAD_FALLBACK.with(Arc::clone)
}

/// The slot-scoped current inbox, or the per-thread fallback when off-slot.
pub fn current_or_fallback() -> Arc<InetAsyncInbox> {
    current_inbox().unwrap_or_else(fallback_inbox)
}

/// Push one completed `async_accept` result onto the currently-installed
/// per-VM inbox.
///
/// Called from a tokio worker task after the accept future resolves.
/// See [`InetAsyncInbox::push`].
pub fn push(to: Pid, msg: Term) {
    current_or_fallback().push(to, msg);
}

/// Drain all pending completions on the current per-VM inbox.
///
/// See [`InetAsyncInbox::drain`].
pub fn drain() -> Vec<InetAsyncCompletion> {
    current_or_fallback().drain()
}

/// Drain only the completions whose destination process satisfies `keep`,
/// leaving the rest queued for another scheduler's slot.
///
/// # Why the destination filter exists (multi-scheduler correctness)
///
/// This inbox is per-VM (one buffer shared by the `N` sibling scheduler
/// threads of one VM), but the `prim_inet:async_accept/2` caller awaiting an
/// `{inet_async, ...}` reply lives in exactly one scheduler's process table.
/// A scheduler that drained a completion for a process it does not own would
/// find the destination absent from its local table and drop the message --
/// the accepted connection's reply is lost and the acceptor hangs.
///
/// `keep` lets each scheduler take only its own completions
/// (`ProcessTable::contains`), leaving every other completion queued for the
/// owning scheduler. At `N == 1` the call site passes `|_| true`, so the
/// behaviour is byte-identical to [`drain`].
///
/// See [`InetAsyncInbox::drain_where`].
pub fn drain_where(keep: impl Fn(&Pid) -> bool) -> Vec<InetAsyncCompletion> {
    current_or_fallback().drain_where(keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
    }

    fn dummy_msg(tag: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(tag.as_bytes()).expect("atom"))
    }

    #[test]
    fn push_then_drain_round_trips() {
        let inbox = InetAsyncInbox::new();
        inbox.push(test_pid(1), dummy_msg("a"));
        inbox.push(test_pid(2), dummy_msg("b"));
        let drained = inbox.drain();
        assert_eq!(drained.len(), 2);
        assert!(inbox.drain().is_empty(), "second drain is empty");
    }

    #[test]
    fn drain_where_keeps_only_matching_and_requeues_rest() {
        let inbox = InetAsyncInbox::new();
        inbox.push(test_pid(1), dummy_msg("mine"));
        inbox.push(test_pid(2), dummy_msg("theirs"));
        inbox.push(test_pid(1), dummy_msg("mine2"));

        let mine = inbox.drain_where(|to| to == &test_pid(1));
        assert_eq!(mine.len(), 2, "only pid-1 completions taken");
        assert_eq!(mine[0].to, test_pid(1));
        assert_eq!(mine[1].to, test_pid(1));

        // The foreign completion stays queued for its owner.
        let theirs = inbox.drain_where(|to| to == &test_pid(2));
        assert_eq!(theirs.len(), 1, "pid-2's completion was left behind");
        assert_eq!(theirs[0].to, test_pid(2));
    }

    #[test]
    fn two_inboxes_isolate() {
        // Two independent InetAsyncInbox instances (the per-VM isolation
        // invariant) must never see each other's completions -- even when the
        // destination pids collide, which is exactly the multi-VM-in-one-OS-
        // process case that surfaced as `{error, closed}`.
        let inbox_a = InetAsyncInbox::new();
        let inbox_b = InetAsyncInbox::new();

        // Same pid number in both: pre-lift, a shared global + creation-
        // normalising lookup let one VM steal the other's like-numbered
        // completion. Per-VM inboxes make the collision irrelevant.
        inbox_a.push(test_pid(7), dummy_msg("alpha"));
        inbox_b.push(test_pid(7), dummy_msg("beta"));

        let drained_a = inbox_a.drain_where(|_| true);
        let drained_b = inbox_b.drain_where(|_| true);

        assert_eq!(drained_a.len(), 1, "VM A drained only its own completion");
        assert!(
            matches!(drained_a[0].msg.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "alpha"),
            "VM A sees only its own payload"
        );
        assert_eq!(drained_b.len(), 1, "VM B drained only its own completion");
        assert!(
            matches!(drained_b[0].msg.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "beta"),
            "VM B sees only its own payload"
        );
    }

    /// Flooding past the soft cap records the depth metrics without losing a
    /// single completion: the high-water gauge tracks the peak, the soft-cap
    /// counter fires, and a drain returns every acceptor reply (dropping one
    /// would hang its acceptor). Returning from the push loop proves no block.
    #[test]
    fn flood_past_soft_cap_records_metrics_without_dropping() {
        let inbox = InetAsyncInbox::new();
        let n = INET_ASYNC_SOFT_CAP + 128;
        for i in 0..n {
            inbox.push(test_pid((i % 512) as u32 + 1), dummy_msg("done"));
        }

        assert_eq!(
            inbox.len(),
            n,
            "every completion is retained (nothing dropped)"
        );
        assert!(
            inbox.high_water() >= INET_ASYNC_SOFT_CAP,
            "high-water reached at least the soft cap: {}",
            inbox.high_water()
        );
        assert!(
            inbox.soft_cap_hits() > 0,
            "pushes past the soft cap are counted"
        );

        let drained = inbox.drain();
        assert_eq!(drained.len(), n, "drain returns all flooded completions");
        assert!(inbox.is_empty(), "inbox empty after drain");
        assert!(
            inbox.high_water() >= INET_ASYNC_SOFT_CAP,
            "high-water is monotonic; drain does not reset it"
        );
    }

    #[test]
    fn slot_install_routes_push_to_installed_inbox() {
        // With an inbox installed for the slot, the push free function lands
        // in *that* inbox, not the per-thread fallback. Clearing the slot
        // reverts free-function pushes to the fallback.
        let inbox = Arc::new(InetAsyncInbox::new());
        set_current_inbox(Arc::clone(&inbox));
        push(test_pid(3), dummy_msg("slotted"));
        clear_current_inbox();

        let drained = inbox.drain();
        assert_eq!(drained.len(), 1, "push landed in the installed inbox");
        assert_eq!(drained[0].to, test_pid(3));
    }
}
