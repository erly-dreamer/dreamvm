//! Native-to-BEAM message inbox.
//!
//! # What this is
//!
//! A per-VM MPSC buffer that native work pushes messages onto, and the
//! scheduler drains at slot entry to deliver them to a process mailbox. Most
//! messages target a pid directly (`prim_inet:async_accept/2` and `prim_tty`
//! select notifications). Emulator services can also target a local registered
//! name; the modern socket host uses that path for OTP's `socket_registry`
//! add/delete protocol.
//!
//! The mechanism is shape-agnostic. The default build carries a destination
//! plus a detached term delivered verbatim; the selected build retains one
//! owned message envelope for later destination import. `prim_tty`'s select watcher
//! (`dreamvm-bif-erlang::prim_tty::arm_select_watcher`) rides the same channel
//! for its `{select, TTY, Ref, ready_input}` notifications, the `enif_select`
//! equivalent.
//!
//! # Ownership and routing
//!
//! Each VM environment owns one [`NativeMessageInbox`] shared by its scheduler
//! siblings. A BIF captures that `Arc` before starting an asynchronous task;
//! the completed task pushes to the captured inbox. Each scheduler drains only
//! messages for pids it owns through [`drain_where`], leaving the rest for a
//! sibling. Different VMs never share an inbox, even when their local pid
//! numbers happen to match.
//!
//! The free-function surface resolves through a slot-local
//! installation. Off-slot callers use a per-thread fallback so isolated tests
//! do not share message state.
//!
//! # Placement
//!
//! The producer is a tokio task spawned inside `dreamvm-bif-inet` when
//! `prim_inet:async_accept/2` is called. The consumer is the scheduler
//! (`dreamvm-sched`). Both sides already depend on this crate; placing this
//! module here avoids any inverted edge, matching the same rationale as
//! [`crate::socket_delivery`] and [`crate::dist_inbox`].
//!
//! # Sans-IO
//!
//! No async, no I/O. Only `std::sync::Mutex` and `Arc`.
//!
//! # OTP shape
//!
//! `prim_inet:async_accept/2` calls `ctl_cmd(L, ?INET_REQ_ACCEPT, ...)`.
//! The C driver posts `{inet_async, ListenSocket, Ref, {ok, AcceptedSocket}}`
//! (on success) or `{inet_async, ListenSocket, Ref, {error, Reason}}` (on
//! failure) to the caller's mailbox via `async_reply`.
//!
//! OTP reference: `prim_inet:async_accept/2` and the `async_reply` delivery
//! path.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::Pid;
use erly_symbols::Atom;

#[cfg(feature = "term-heap-kernel-migration")]
use crate::cross_sched::OwnedMessageEnvelope;

/// Soft-cap depth at which the native-message inbox flags backlog on its
/// `soft_cap_hits` counter.
///
/// A *depth metric threshold*, not a hard bound. Messages here are owed replies
/// or emulator lifecycle notifications; dropping one can hang a caller or make
/// public state stale, so the inbox never drops. Blocking a Tokio producer
/// would stall the shared reactor. The number of outstanding native operations
/// and live resources naturally bounds ordinary depth, so a high-water gauge
/// plus this overflow counter makes abnormal backlog visible without changing
/// delivery semantics.
pub const NATIVE_MESSAGE_SOFT_CAP: usize = 4096;

/// One native message pending delivery to a pid.
#[derive(Debug, Clone)]
pub struct PidMessage {
    /// The local destination process.
    pub to: Pid,
    /// The fully formed term ready for insertion into the process mailbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub msg: OffHeapTerm,
    /// Complete immutable payload and delivery metadata.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub message: OwnedMessageEnvelope,
}

/// One native message pending delivery to a locally registered process.
#[derive(Debug, Clone)]
pub struct RegisteredMessage {
    /// The local registered process name resolved by the scheduler at drain
    /// time. Resolution at the consumer preserves per-VM name isolation.
    pub to: Atom,
    /// The fully formed message term ready for insertion into the mailbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub msg: OffHeapTerm,
    /// Complete immutable payload and delivery metadata.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub message: OwnedMessageEnvelope,
}

/// Per-VM native-message inbox backed by `Mutex<Vec>` queues.
///
/// A VM environment owns one inside an `Arc`, shared by its scheduler siblings.
/// Schedulers drain that same `Arc` directly at slot entry.
#[derive(Default)]
pub struct NativeMessageInbox {
    buf: Mutex<Vec<PidMessage>>,
    registered: Mutex<Vec<RegisteredMessage>>,
    /// Current queued pid-message count.
    ///
    /// Mirrors `buf.len()` so scheduler slot drains can skip the mutex on the
    /// common empty path.
    queued: AtomicUsize,
    registered_queued: AtomicUsize,
    /// Highest queued depth ever observed (monotonic gauge).
    high_water: AtomicUsize,
    /// Count of pushes that landed while the inbox was at or over
    /// [`NATIVE_MESSAGE_SOFT_CAP`] (monotonic).
    soft_cap_hits: AtomicU64,
}

impl NativeMessageInbox {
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
    /// [`NATIVE_MESSAGE_SOFT_CAP`] overflow counter). The completion is always
    /// enqueued -- never dropped -- because it is a reply owed to a specific
    /// waiting acceptor; see [`NATIVE_MESSAGE_SOFT_CAP`].
    pub fn push(
        &self,
        to: Pid,
        #[cfg(not(feature = "term-heap-kernel-migration"))] msg: OffHeapTerm,
        #[cfg(feature = "term-heap-kernel-migration")] message: OwnedMessageEnvelope,
    ) {
        let depth = {
            let mut buf = self
                .buf
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            buf.push(PidMessage {
                to,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                msg,
                #[cfg(feature = "term-heap-kernel-migration")]
                message,
            });
            buf.len()
        };
        self.queued.store(depth, Ordering::Relaxed);
        self.high_water.fetch_max(depth, Ordering::Relaxed);
        if depth >= NATIVE_MESSAGE_SOFT_CAP {
            self.soft_cap_hits.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Push one message addressed to a local registered process.
    ///
    /// The scheduler resolves `to` against its own VM's name authority. This is
    /// the native equivalent of an emulator service sending to a registered
    /// system process; it never consults another VM's name table.
    pub fn push_registered(
        &self,
        to: Atom,
        #[cfg(not(feature = "term-heap-kernel-migration"))] msg: OffHeapTerm,
        #[cfg(feature = "term-heap-kernel-migration")] message: OwnedMessageEnvelope,
    ) {
        let depth = {
            let mut buf = self
                .registered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            buf.push(RegisteredMessage {
                to,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                msg,
                #[cfg(feature = "term-heap-kernel-migration")]
                message,
            });
            buf.len()
        };
        self.registered_queued.store(depth, Ordering::Relaxed);
        let total = self.queued.load(Ordering::Relaxed) + depth;
        self.high_water.fetch_max(total, Ordering::Relaxed);
        if total >= NATIVE_MESSAGE_SOFT_CAP {
            self.soft_cap_hits.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Current number of undrained messages -- the live inbox depth
    /// (resilience metric).
    pub fn len(&self) -> usize {
        self.queued.load(Ordering::Relaxed) + self.registered_queued.load(Ordering::Relaxed)
    }

    /// Whether the inbox currently holds no messages.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Highest depth ever observed on this inbox (monotonic gauge).
    pub fn high_water(&self) -> usize {
        self.high_water.load(Ordering::Relaxed)
    }

    /// Count of pushes that landed while the inbox was at or over
    /// [`NATIVE_MESSAGE_SOFT_CAP`].
    pub fn soft_cap_hits(&self) -> u64 {
        self.soft_cap_hits.load(Ordering::Relaxed)
    }

    /// Drain all pending completions in one lock acquisition.
    pub fn drain(&self) -> Vec<PidMessage> {
        if self.queued.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }
        let mut buf = self
            .buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let drained = std::mem::take(&mut *buf);
        self.queued.store(buf.len(), Ordering::Relaxed);
        drained
    }

    /// Drain only the completions whose destination satisfies `keep`, leaving
    /// the rest queued for another scheduler's slot. See the [`drain_where`]
    /// free function for the multi-scheduler rationale.
    pub fn drain_where(&self, keep: impl Fn(&Pid) -> bool) -> Vec<PidMessage> {
        if self.queued.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }

        let mut buf = self
            .buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Ask `keep` about every queued message BEFORE taking ownership of the
        // buffer. A caller predicate is arbitrary code that can panic; deciding
        // first means a panic unwinds with the queue still intact, so the
        // recovered guard a later caller sees has lost nothing. Partitioning
        // afterwards is infallible.
        let selected: Vec<bool> = buf.iter().map(|c| keep(&c.to)).collect();
        // Partition in place: matching completions move to `taken`, the rest
        // stay (order-preserving for both, so per-destination FIFO holds).
        let mut taken = Vec::new();
        let mut remain = Vec::with_capacity(buf.len());
        for (c, chosen) in std::mem::take(&mut *buf).into_iter().zip(selected) {
            if chosen {
                taken.push(c);
            } else {
                remain.push(c);
            }
        }
        *buf = remain;
        self.queued.store(buf.len(), Ordering::Relaxed);
        taken
    }

    /// Remove queued pid messages that match `remove`, preserving the order of
    /// every remaining message.
    ///
    /// This is the native-ingress half of cancellation for protocols whose
    /// public contract promises that a canceled notification is absent when
    /// cancellation returns. A producer can race the scheduler drain, so the
    /// caller must still remove an already-delivered mailbox message through
    /// that protocol's ordinary receive path.
    pub fn remove_where(&self, remove: impl Fn(&PidMessage) -> bool) -> usize {
        if self.queued.load(Ordering::Relaxed) == 0 {
            return 0;
        }

        let mut buf = self
            .buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = buf.len();
        buf.retain(|message| !remove(message));
        let removed = before - buf.len();
        self.queued.store(buf.len(), Ordering::Relaxed);
        removed
    }

    /// Drain only registered-name messages whose destination satisfies
    /// `keep`, leaving messages for names owned by sibling schedulers queued.
    pub fn drain_registered_where(&self, keep: impl Fn(&Atom) -> bool) -> Vec<RegisteredMessage> {
        if self.registered_queued.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }

        let mut buf = self
            .registered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Decide before taking, so a panicking `keep` leaves the queue intact.
        // See [`Self::drain_where`].
        let selected: Vec<bool> = buf.iter().map(|message| keep(&message.to)).collect();
        let mut taken = Vec::new();
        let mut remain = Vec::with_capacity(buf.len());
        for (message, chosen) in std::mem::take(&mut *buf).into_iter().zip(selected) {
            if chosen {
                taken.push(message);
            } else {
                remain.push(message);
            }
        }
        *buf = remain;
        self.registered_queued.store(buf.len(), Ordering::Relaxed);
        taken
    }
}

thread_local! {
    /// The per-VM inbox installed by the Scheduler driving the current slot.
    /// `None` outside a slot (unit tests, daemon pre-slot wiring); the
    /// free-function shims fall back to [`fallback_inbox`] in that case so
    /// off-slot callers still see a functioning inbox.
    static CURRENT_INBOX: RefCell<Option<Arc<NativeMessageInbox>>> = const { RefCell::new(None) };
}

/// Install `inbox` as the per-VM native-message inbox for the running
/// scheduler slot. Paired with [`clear_current_inbox`] at slot end. The `Arc`
/// is cheap to clone; each Scheduler holds its own and installs the same `Arc`
/// every slot.
pub fn set_current_inbox(inbox: Arc<NativeMessageInbox>) {
    CURRENT_INBOX.with(|c| *c.borrow_mut() = Some(inbox));
}

/// Remove the per-VM inbox from the slot-scoped thread-local. Paired with
/// [`set_current_inbox`] at slot start.
pub fn clear_current_inbox() {
    CURRENT_INBOX.with(|c| *c.borrow_mut() = None);
}

/// The slot-scoped per-VM inbox, if a scheduler slot is currently active on
/// this thread.
pub fn current_inbox() -> Option<Arc<NativeMessageInbox>> {
    CURRENT_INBOX.with(|c| c.borrow().clone())
}

/// Per-thread fallback for off-slot callers (unit tests, daemon pre-slot
/// wiring).
///
/// Cross-VM isolation still holds *between schedulers*: each Scheduler carries
/// its own `Arc<NativeMessageInbox>` and installs it; only off-slot calls land
/// here. The fallback is **per OS thread** rather than process-wide so
/// parallel cargo-test threads don't share completion state -- preserving the
/// implicit isolation `cargo test` parallelism requires. This mirrors
/// [`crate::socket_delivery::fallback_registry`].
pub fn fallback_inbox() -> Arc<NativeMessageInbox> {
    thread_local! {
        static THREAD_FALLBACK: Arc<NativeMessageInbox> = Arc::new(NativeMessageInbox::new());
    }
    THREAD_FALLBACK.with(Arc::clone)
}

/// The slot-scoped current inbox, or the per-thread fallback when off-slot.
pub fn current_or_fallback() -> Arc<NativeMessageInbox> {
    current_inbox().unwrap_or_else(fallback_inbox)
}

/// Push one completed `async_accept` result onto the currently-installed
/// per-VM inbox.
///
/// Called from a tokio worker task after the accept future resolves.
/// See [`NativeMessageInbox::push`].
pub fn push(
    to: Pid,
    #[cfg(not(feature = "term-heap-kernel-migration"))] msg: OffHeapTerm,
    #[cfg(feature = "term-heap-kernel-migration")] message: OwnedMessageEnvelope,
) {
    current_or_fallback().push(
        to,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg,
        #[cfg(feature = "term-heap-kernel-migration")]
        message,
    );
}

/// Push a native message to a local registered process on the current VM.
pub fn push_registered(
    to: Atom,
    #[cfg(not(feature = "term-heap-kernel-migration"))] msg: OffHeapTerm,
    #[cfg(feature = "term-heap-kernel-migration")] message: OwnedMessageEnvelope,
) {
    current_or_fallback().push_registered(
        to,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg,
        #[cfg(feature = "term-heap-kernel-migration")]
        message,
    );
}

/// Drain all pending completions on the current per-VM inbox.
///
/// See [`NativeMessageInbox::drain`].
pub fn drain() -> Vec<PidMessage> {
    current_or_fallback().drain()
}

/// Drain only the completions whose destination process satisfies `keep`,
/// leaving the rest queued for another scheduler's slot.
///
/// # Why the destination filter exists (multi-scheduler correctness)
///
/// This inbox is per-VM (one buffer shared by the `N` sibling scheduler
/// threads of one VM), but the `prim_inet:async_accept/2` caller awaiting an
/// `{inet_async, ...}` reply lives in exactly one scheduler's resident Store.
/// A scheduler that drained a completion for a process it does not own would
/// find the destination absent from its local Store and drop the message, so
/// the accepted connection's reply is lost and the acceptor hangs.
///
/// `keep` lets each scheduler take only its own completions
/// (resident membership), leaving every other completion queued for the
/// owning scheduler. At `N == 1` the call site passes `|_| true`, so the
/// behaviour is byte-identical to [`drain`].
///
/// See [`NativeMessageInbox::drain_where`].
pub fn drain_where(keep: impl Fn(&Pid) -> bool) -> Vec<PidMessage> {
    current_or_fallback().drain_where(keep)
}

/// Drain registered-name messages accepted by `keep` from the current VM.
pub fn drain_registered_where(keep: impl Fn(&Atom) -> bool) -> Vec<RegisteredMessage> {
    current_or_fallback().drain_registered_where(keep)
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    fn test_pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
    }

    fn dummy_msg(tag: &str) -> OffHeapTerm {
        OffHeapTerm::detach(&dreamvm_term::Term::atom(
            erly_symbols::Atom::from_utf8(tag.as_bytes()).expect("atom"),
        ))
    }

    #[test]
    fn push_then_drain_round_trips() {
        let inbox = NativeMessageInbox::new();
        inbox.push(test_pid(1), dummy_msg("a"));
        inbox.push(test_pid(2), dummy_msg("b"));
        let drained = inbox.drain();
        assert_eq!(drained.len(), 2);
        assert!(inbox.drain().is_empty(), "second drain is empty");
    }

    #[test]
    fn drain_where_keeps_only_matching_and_requeues_rest() {
        let inbox = NativeMessageInbox::new();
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
    fn remove_where_preserves_unmatched_order_and_depth() {
        let inbox = NativeMessageInbox::new();
        inbox.push(test_pid(1), dummy_msg("keep-a"));
        inbox.push(test_pid(2), dummy_msg("remove"));
        inbox.push(test_pid(1), dummy_msg("keep-b"));

        let removed = inbox.remove_where(|message| message.to == test_pid(2));
        assert_eq!(removed, 1);
        assert_eq!(inbox.len(), 2);

        let remaining = inbox.drain();
        assert!(
            matches!(remaining[0].msg.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "keep-a")
        );
        assert!(
            matches!(remaining[1].msg.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "keep-b")
        );
    }

    #[test]
    fn two_inboxes_isolate() {
        // Two independent NativeMessageInbox instances (the per-VM isolation
        // invariant) must never see each other's completions -- even when the
        // destination pids collide, which is exactly the multi-VM-in-one-OS-
        // process case that surfaced as `{error, closed}`.
        let inbox_a = NativeMessageInbox::new();
        let inbox_b = NativeMessageInbox::new();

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

    #[test]
    fn registered_messages_are_filtered_and_isolated() {
        let inbox_a = NativeMessageInbox::new();
        let inbox_b = NativeMessageInbox::new();
        let registry = Atom::from_utf8(b"socket_registry").expect("atom");
        let logger = Atom::from_utf8(b"logger").expect("atom");

        inbox_a.push_registered(registry.clone(), dummy_msg("add"));
        inbox_a.push_registered(logger.clone(), dummy_msg("log"));
        inbox_b.push_registered(registry.clone(), dummy_msg("other_vm"));

        let socket_messages = inbox_a.drain_registered_where(|name| name == &registry);
        assert_eq!(socket_messages.len(), 1);
        assert_eq!(socket_messages[0].to, registry);
        assert_eq!(inbox_a.len(), 1, "unmatched local name stays queued");
        assert_eq!(inbox_b.len(), 1, "another VM's inbox is untouched");
        assert_eq!(
            inbox_a.drain_registered_where(|name| name == &logger).len(),
            1
        );
    }

    /// Flooding past the soft cap records the depth metrics without losing a
    /// single completion: the high-water gauge tracks the peak, the soft-cap
    /// counter fires, and a drain returns every acceptor reply (dropping one
    /// would hang its acceptor). Returning from the push loop proves no block.
    #[test]
    fn flood_past_soft_cap_records_metrics_without_dropping() {
        let inbox = NativeMessageInbox::new();
        let n = NATIVE_MESSAGE_SOFT_CAP + 128;
        for i in 0..n {
            inbox.push(test_pid((i % 512) as u32 + 1), dummy_msg("done"));
        }

        assert_eq!(
            inbox.len(),
            n,
            "every completion is retained (nothing dropped)"
        );
        assert!(
            inbox.high_water() >= NATIVE_MESSAGE_SOFT_CAP,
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
            inbox.high_water() >= NATIVE_MESSAGE_SOFT_CAP,
            "high-water is monotonic; drain does not reset it"
        );
    }

    #[test]
    fn slot_install_routes_push_to_installed_inbox() {
        // With an inbox installed for the slot, the push free function lands
        // in *that* inbox, not the per-thread fallback. Clearing the slot
        // reverts free-function pushes to the fallback.
        let inbox = Arc::new(NativeMessageInbox::new());
        set_current_inbox(Arc::clone(&inbox));
        push(test_pid(3), dummy_msg("slotted"));
        clear_current_inbox();

        let drained = inbox.drain();
        assert_eq!(drained.len(), 1, "push landed in the installed inbox");
        assert_eq!(drained[0].to, test_pid(3));
    }

    // -- Mutex poisoning ----------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_buffer_locks_do_not_disable_the_inbox() {
        let inbox = std::sync::Arc::new(NativeMessageInbox::new());

        let owner = std::sync::Arc::clone(&inbox);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.buf.lock().expect("pid buffer lock");
                panic!("poison the pid buffer");
            })
            .join()
            .is_err()
        );
        inbox.push(test_pid(1), dummy_msg("one"));
        assert_eq!(inbox.drain().len(), 1);

        let owner = std::sync::Arc::clone(&inbox);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.registered.lock().expect("registered buffer lock");
                panic!("poison the registered buffer");
            })
            .join()
            .is_err()
        );
        let name = erly_symbols::Atom::from_utf8(b"socket_registry").expect("atom");
        inbox.push_registered(name, dummy_msg("two"));
        assert_eq!(inbox.drain_registered_where(|_| true).len(), 1);
    }

    // A caller predicate is arbitrary code that runs inside the critical
    // section. `drain_where` and `drain_registered_where` therefore decide
    // against the intact queue before taking it apart, so a panicking
    // predicate leaves every queued message where a later caller finds it.
    #[test]
    fn a_panicking_drain_predicate_loses_no_queued_message() {
        let inbox = std::sync::Arc::new(NativeMessageInbox::new());
        inbox.push(test_pid(1), dummy_msg("one"));
        inbox.push(test_pid(2), dummy_msg("two"));

        let owner = std::sync::Arc::clone(&inbox);
        assert!(
            std::thread::spawn(move || {
                owner.drain_where(|_| panic!("predicate panics mid-drain"));
            })
            .join()
            .is_err()
        );

        assert_eq!(inbox.len(), 2);
        assert_eq!(inbox.drain_where(|_| true).len(), 2);
    }

    #[test]
    fn a_panicking_registered_drain_predicate_loses_no_queued_message() {
        let inbox = std::sync::Arc::new(NativeMessageInbox::new());
        let name = erly_symbols::Atom::from_utf8(b"socket_registry").expect("atom");
        inbox.push_registered(name.clone(), dummy_msg("one"));
        inbox.push_registered(name, dummy_msg("two"));

        let owner = std::sync::Arc::clone(&inbox);
        assert!(
            std::thread::spawn(move || {
                owner.drain_registered_where(|_| panic!("predicate panics mid-drain"));
            })
            .join()
            .is_err()
        );

        assert_eq!(inbox.drain_registered_where(|_| true).len(), 2);
    }
}
