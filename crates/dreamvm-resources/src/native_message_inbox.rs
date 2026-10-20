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
//! messages for pids it owns through [`NativeMessageInbox::drain_where`], leaving the rest for a
//! sibling and discarding messages for pids that no longer exist. Different VMs never share an inbox, even when their local pid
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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_term::Pid;
use erly_symbols::Atom;

use crate::cross_sched::OwnedMessageEnvelope;

/// What a draining scheduler does with a queued message for one local pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainDisposition {
    /// The pid is resident on this scheduler: deliver the message now.
    Take,
    /// The pid may be resident on a sibling scheduler: leave it queued.
    Leave,
    /// The pid is gone from the VM: drop the message. It can never be delivered.
    Discard,
}

impl From<bool> for DrainDisposition {
    /// `true` takes the message, `false` leaves it queued.
    fn from(take: bool) -> Self {
        if take { Self::Take } else { Self::Leave }
    }
}

/// One native message pending delivery to a pid.
#[derive(Debug, Clone)]
pub struct PidMessage {
    /// The local destination process.
    pub to: Pid,
    /// The fully formed term ready for insertion into the process mailbox.
    /// Complete immutable payload and delivery metadata.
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
    /// Complete immutable payload and delivery metadata.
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
    /// The completion is always enqueued -- never dropped -- because it is a
    /// reply owed to a specific waiting acceptor (or an emulator lifecycle
    /// notification), and blocking a Tokio producer would stall the shared
    /// reactor. The number of outstanding native operations bounds the depth.
    pub fn push(&self, to: Pid, message: OwnedMessageEnvelope) {
        let mut buf = self
            .buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        buf.push(PidMessage { to, message });
        self.queued.store(buf.len(), Ordering::Release);
    }

    /// Push one message addressed to a local registered process.
    ///
    /// The scheduler resolves `to` against its own VM's name authority. This is
    /// the native equivalent of an emulator service sending to a registered
    /// system process; it never consults another VM's name table.
    pub fn push_registered(&self, to: Atom, message: OwnedMessageEnvelope) {
        let mut buf = self
            .registered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        buf.push(RegisteredMessage { to, message });
        self.registered_queued.store(buf.len(), Ordering::Release);
    }

    /// Current number of undrained messages -- the live inbox depth
    /// (resilience metric).
    pub fn len(&self) -> usize {
        self.queued.load(Ordering::Relaxed) + self.registered_queued.load(Ordering::Relaxed)
    }

    /// Whether the inbox currently holds no messages.
    pub fn is_empty(&self) -> bool {
        self.queued.load(Ordering::Acquire) == 0
            && self.registered_queued.load(Ordering::Acquire) == 0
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

    /// Drain only the completions that `classify` takes, leaving the rest
    /// queued for another scheduler's slot (see the module docs for the
    /// multi-scheduler rationale) and dropping those it discards. A message for
    /// a process that has exited is resident on no scheduler, so without
    /// `Discard` it would stay queued, and be rescanned, for the VM's lifetime.
    pub fn drain_where(&self, classify: impl Fn(&Pid) -> DrainDisposition) -> Vec<PidMessage> {
        if self.queued.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }

        let mut buf = self
            .buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Ask `classify` about every queued message BEFORE taking ownership of
        // the buffer. A caller predicate is arbitrary code that can panic;
        // deciding first means a panic unwinds with the queue still intact, so
        // the recovered guard a later caller sees has lost nothing.
        // Partitioning afterwards is infallible.
        let selected: Vec<DrainDisposition> = buf.iter().map(|c| classify(&c.to)).collect();
        if selected.iter().all(|d| *d == DrainDisposition::Leave) {
            // Preserve the previous nonempty scan's capacity target without
            // repartitioning messages belonging to another scheduler.
            buf.shrink_to_fit();
            self.queued.store(buf.len(), Ordering::Relaxed);
            return Vec::new();
        }
        // Partition by disposition; taken and kept messages stay
        // order-preserving, so per-destination FIFO holds.
        let mut taken = Vec::new();
        let mut discarded = Vec::new();
        let mut remain = Vec::with_capacity(buf.len());
        for (c, disposition) in std::mem::take(&mut *buf).into_iter().zip(selected) {
            match disposition {
                DrainDisposition::Take => taken.push(c),
                DrainDisposition::Leave => remain.push(c),
                DrainDisposition::Discard => discarded.push(c),
            }
        }
        *buf = remain;
        self.queued.store(buf.len(), Ordering::Relaxed);
        drop(buf);
        drop(discarded);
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
        if !selected.contains(&true) {
            // Preserve the previous nonempty scan's capacity target without
            // repartitioning messages belonging to another scheduler.
            buf.shrink_to_fit();
            self.registered_queued.store(buf.len(), Ordering::Relaxed);
            return Vec::new();
        }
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

#[cfg(test)]
mod quiet_readiness_tests {
    use super::*;
    use crate::{SelectedMessageFrom, StagedToken};
    use dreamvm_term::{OwnedTerm, VmIdentityDomain};
    use std::sync::Arc;

    fn message(value: i64) -> OwnedMessageEnvelope {
        OwnedMessageEnvelope::new(
            OwnedTerm::portable_small(value).expect("small test message"),
            StagedToken::Preserve,
            false,
            SelectedMessageFrom::Atom(Atom::known("system")),
        )
    }

    #[test]
    fn raw_native_queues_remain_visible_after_cross_thread_publication() {
        let inbox = Arc::new(NativeMessageInbox::new());
        let pid = VmIdentityDomain::new().mint_pid(1, 0).expect("local pid");
        assert!(inbox.is_empty());
        let producer = {
            let inbox = Arc::clone(&inbox);
            let pid = pid.clone();
            std::thread::spawn(move || {
                inbox.push(pid, message(1));
                inbox.push_registered(Atom::known("server"), message(2));
            })
        };
        producer.join().expect("producer publishes both messages");
        assert!(!inbox.is_empty(), "the live raw queue blocks native quiet");
        assert_eq!(inbox.drain().len(), 1);
        assert!(
            !inbox.is_empty(),
            "the registered suffix still blocks quiet"
        );
        assert_eq!(inbox.drain_registered_where(|_| true).len(), 1);
        assert!(inbox.is_empty());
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

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "native_message_inbox_perf.rs"]
mod perf;
