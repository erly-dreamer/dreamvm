//! Loom model of the outer/inner `Inbox` split.
//!
//! # What this is, and is not
//!
//! The real `Inbox` lives in `dreamvm-process`, a higher crate that cannot build
//! under `--cfg loom` because it pulls Tokio transitively. This module is a
//! self-contained model of the concurrency-sensitive boundary: splitting the
//! single-threaded arrival-ordered deque into an outer thread-safe producer end
//! plus the existing inner consumer deque, joined by [`DecoupledInbox::ingest`]
//! that folds the outer buffer onto the inner tail before each receive scan.
//!
//! It is not wired into the real VM and reroutes nothing. Its job is to let the
//! `loom_decoupled_inbox` harness explore every interleaving of concurrent
//! producers against a consumer that ingests and runs a selective receive. It
//! checks that `ingest()` preserves the in-place signal-to-message arrival fold
//! and the `save_ptr` selective-receive invariants under concurrent enqueue.
//!
//! # Relation to the real `Inbox`
//!
//! The inner deque here reproduces the `dreamvm-process` `Inbox` arithmetic:
//! the same `save_ptr` park-on-miss and reset-on-consume, the same
//! `first_message_index_from` scan that skips signal entries, and the same
//! `take_next_queued_signal` (plain remove, no save-pointer adjust) paired with
//! `convert_signal_in_place` (insert at the same index) for the in-place fold,
//! plus `discard_signal_slot` for the deferred save-pointer settle. The payloads
//! are minimal stand-ins (`producer` and `seq` markers instead of `Term`s)
//! because loom executes no bytecode; the markers are what make per-producer FIFO
//! and arrival position observable in the assertions.
//!
//! The structural claim under test is that all cross-thread concurrency is
//! confined to the outer `Arc<Mutex<Vec<Entry>>>` (the same `Channel`-grade
//! transport already model-checked in [`crate::cross_sched`]). `ingest()` is the
//! single point that moves entries from outer to inner, and it only ever appends
//! at the inner tail. The `save_ptr` arithmetic and the signal-to-message fold
//! operate on the inner deque after ingest and are therefore strictly
//! single-threaded, byte-identical to the resident path. If that claim holds,
//! loom finds no losing, duplicating, or reordering interleaving; if it does
//! not, loom surfaces the exact one.

use std::collections::VecDeque;

// Under `cfg(loom)` the `Mutex`/`Arc` are loom's model-checked equivalents so
// the harness explores every lock/unlock interleaving; the normal build uses
// `std::sync`. Mirrors `crate::cross_sched`'s loom switch. Only the OUTER buffer
// is shared, so only it needs the switch -- the inner deque is consumer-private.
#[cfg(loom)]
use loom::sync::{Arc, Mutex};
#[cfg(not(loom))]
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Entry -- the unified arrival-ordered slot (a stand-in for InboxEntry)
// ---------------------------------------------------------------------------

/// Which signal lane an entry routes to at ingest. A `Kill` is the high-priority
/// direct-kill analogue that legitimately preempts queued messages and signals;
/// everything else rides the arrival-ordered deque.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigKind {
    /// A normal-priority signal (link/unlink/monitor/exit-prop): arrival-ordered.
    Normal,
    /// A direct kill: routed to the high-priority lane, drained before `entries`.
    Kill,
}

/// One slot in the unified arrival-ordered inbox (the prototype's `InboxEntry`).
///
/// `producer` identifies the sending scheduler/thread, `seq` is that producer's
/// program-order sequence number. Together they make per-producer FIFO and
/// arrival position observable in the loom assertions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A plain message delivered by `send`.
    Message {
        /// Sending scheduler/thread id (for per-producer FIFO assertions).
        producer: u32,
        /// The producer's program-order sequence number.
        seq: u32,
    },
    /// A typed control signal awaiting the receiver's next drain.
    Signal {
        /// Sending scheduler/thread id.
        producer: u32,
        /// The producer's program-order sequence number.
        seq: u32,
        /// Which lane the signal routes to at ingest (arrival-deque vs kill).
        kind: SigKind,
    },
}

impl Entry {
    fn is_kill(&self) -> bool {
        matches!(
            self,
            Entry::Signal {
                kind: SigKind::Kill,
                ..
            }
        )
    }
}

// ---------------------------------------------------------------------------
// Producer -- the OUTER, thread-safe append end (the new MPSC producer)
// ---------------------------------------------------------------------------

/// The cloneable producer end of a [`DecoupledInbox`]. Every sender (every other
/// scheduler) holds a clone; pushing never touches the inner consumer deque.
///
/// This is the cloneable handle a sharded `pid -> producer` directory hands out
/// so a producer survives process migration and can be reached without `&mut`
/// on the owning scheduler (the directory design is ADR 0022). Here we model the
/// handle directly; the directory itself (a `MigrationOverride` mirror) is out
/// of scope for the risk-retirement.
#[derive(Clone)]
pub struct Producer {
    outer: Arc<Mutex<Vec<Entry>>>,
}

impl Producer {
    /// Enqueue a message onto the outer buffer. Never blocks beyond a single
    /// `Vec::push` under the lock -- the same cost class as `Channel::send`.
    pub fn push_message(&self, producer: u32, seq: u32) {
        self.outer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Entry::Message { producer, seq });
    }

    /// Enqueue a signal onto the outer buffer. The kill-vs-normal routing happens
    /// at the consumer's `ingest`, not here -- the producer only appends in
    /// arrival order, exactly as a cross-thread `Send`/signal sender would.
    pub fn push_signal(&self, producer: u32, seq: u32, kind: SigKind) {
        self.outer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Entry::Signal {
                producer,
                seq,
                kind,
            });
    }
}

// ---------------------------------------------------------------------------
// DecoupledInbox -- OUTER producer buffer + INNER consumer deque + ingest()
// ---------------------------------------------------------------------------

/// The prototype inbox: a shared outer producer buffer folded into a private
/// inner arrival-ordered deque by [`DecoupledInbox::ingest`].
///
/// The inner deque (`entries` / `high_prio` / `save_ptr` / `message_count`)
/// mirrors `dreamvm-process::Inbox` one-for-one. The outer buffer is the new
/// thread-safe append end; the consumer owns this whole struct and is the SOLE
/// toucher of the inner deque, so the inner arithmetic stays single-threaded.
pub struct DecoupledInbox {
    /// The shared producer end. Senders (other threads) push here.
    outer: Arc<Mutex<Vec<Entry>>>,
    /// Messages and non-high-priority signals in true arrival order (inner).
    entries: VecDeque<Entry>,
    /// High-priority signals (direct kill); drained before `entries`.
    high_prio: VecDeque<Entry>,
    /// Selective-receive save pointer: physical index into `entries`.
    /// Invariant: `save_ptr <= entries.len()`.
    save_ptr: usize,
    /// O(1) cached count of `Message` entries in `entries`.
    message_count: usize,
}

impl DecoupledInbox {
    /// Construct an empty inbox with a fresh outer buffer.
    pub fn new() -> Self {
        Self {
            outer: Arc::new(Mutex::new(Vec::new())),
            entries: VecDeque::new(),
            high_prio: VecDeque::new(),
            save_ptr: 0,
            message_count: 0,
        }
    }

    /// Hand out a producer handle sharing this inbox's outer buffer.
    pub fn producer(&self) -> Producer {
        Producer {
            outer: Arc::clone(&self.outer),
        }
    }

    // -- the one new operation: fold outer -> inner tail --------------------

    /// Drain the outer producer buffer onto the inner deque BEFORE a receive
    /// scan, routing direct kills to the high-priority lane and every other
    /// entry to the arrival-ordered deque tail.
    ///
    /// This is the core addition. Two properties make it safe:
    ///
    /// 1. It is the ONLY bridge between the shared outer buffer and the private
    ///    inner deque. The lock is held only for the `mem::take`; routing then
    ///    runs lock-free on the taken `Vec`.
    /// 2. Non-kill entries are APPENDED AT THE TAIL (`push_back`). A tail append
    ///    is at an index `>= save_ptr` for any reachable `save_ptr` (which is
    ///    `<= entries.len()` before the append), so it can never shift the
    ///    message the save pointer addresses, never disturb a parked save
    ///    pointer's relationship to already-queued messages, and never reorder
    ///    the in-place fold's arrival positions. The outer `Vec` preserves each
    ///    producer's push order, and `mem::take` + ordered append preserves it,
    ///    so per-producer FIFO survives the fold.
    pub fn ingest(&mut self) {
        let taken: Vec<Entry> = {
            let mut guard = self
                .outer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for entry in taken {
            if entry.is_kill() {
                self.high_prio.push_back(entry);
            } else {
                if matches!(entry, Entry::Message { .. }) {
                    self.message_count += 1;
                }
                self.entries.push_back(entry);
            }
        }
    }

    // -- inner deque: same-scheduler direct push (the &mut fast path) --------

    /// Direct same-scheduler message push (the resident `&mut` fast path that
    /// never consults the outer buffer). Mirrors `Inbox::push_message`.
    pub fn push_message_direct(&mut self, producer: u32, seq: u32) {
        self.entries.push_back(Entry::Message { producer, seq });
        self.message_count += 1;
    }

    /// Direct same-scheduler signal push (the resident `&mut` fast path at the
    /// link/unlink/exit/monitor-DOWN signal sites). A non-kill signal appends at
    /// the arrival-ordered deque tail -- the SAME deque messages use, so a mixed
    /// message/signal stream keeps arrival order -- and a direct kill routes to the
    /// high-priority lane. Mirrors `Inbox::push_signal`.
    pub fn push_signal_direct(&mut self, producer: u32, seq: u32, kind: SigKind) {
        if matches!(kind, SigKind::Kill) {
            self.high_prio.push_back(Entry::Signal {
                producer,
                seq,
                kind,
            });
        } else {
            self.entries.push_back(Entry::Signal {
                producer,
                seq,
                kind,
            });
        }
    }

    // -- message side (verbatim from Inbox) ---------------------------------

    /// Number of queued messages (excludes signals).
    pub fn message_len(&self) -> usize {
        self.message_count
    }

    /// Current save-pointer position (physical index). For test/diagnostics.
    pub fn save_ptr(&self) -> usize {
        self.save_ptr
    }

    /// Physical index of the first message entry at or after `start`, if any.
    fn first_message_index_from(&self, start: usize) -> Option<usize> {
        (start..self.entries.len()).find(|&i| matches!(self.entries[i], Entry::Message { .. }))
    }

    /// Selective-receive scan with BEAM save-pointer semantics over the message
    /// entries. On the first match: remove it, reset save pointer to 0, return
    /// `Some(entry)`. On no match: park the save pointer at the deque end,
    /// return `None`. Verbatim arithmetic from `Inbox::try_receive`.
    ///
    /// # Panics
    ///
    /// Never panics. The index `i` passed to `remove` is found by scanning
    /// `self.entries` in the same call, so it always addresses a live slot.
    pub fn try_receive<F>(&mut self, matcher: F) -> Option<Entry>
    where
        F: Fn(u32, u32) -> bool,
    {
        let start = self.save_ptr;
        for i in start..self.entries.len() {
            if let Entry::Message { producer, seq } = self.entries[i]
                && matcher(producer, seq)
            {
                let removed = self.entries.remove(i).expect("index in-bounds");
                self.message_count -= 1;
                self.save_ptr = 0;
                return Some(removed);
            }
        }
        self.save_ptr = self.entries.len();
        None
    }

    /// Peek the current selective-receive candidate (first message at or after
    /// the save pointer) without removing it. Mirrors `Inbox::peek_current`.
    pub fn peek_current(&self) -> Option<Entry> {
        let i = self.first_message_index_from(self.save_ptr)?;
        Some(self.entries[i])
    }

    /// Advance the save pointer past the current candidate message (the
    /// `loop_rec_end` no-match step). Mirrors `Inbox::advance_save`.
    pub fn advance_save(&mut self) {
        self.save_ptr = match self.first_message_index_from(self.save_ptr) {
            Some(i) => i + 1,
            None => self.entries.len(),
        };
    }

    /// Reset the save pointer to the head (post-timeout rescan).
    pub fn reset_save(&mut self) {
        self.save_ptr = 0;
    }

    /// Drain all message entries in arrival order (signals discarded). Models
    /// `Inbox::drain_messages`; used by the harness to read the final order.
    pub fn drain_messages(self) -> Vec<Entry> {
        self.entries
            .into_iter()
            .filter(|e| matches!(e, Entry::Message { .. }))
            .collect()
    }

    /// Borrowing snapshot of queued message entries in arrival order.
    pub fn message_snapshot(&self) -> Vec<Entry> {
        self.entries
            .iter()
            .copied()
            .filter(|e| matches!(e, Entry::Message { .. }))
            .collect()
    }

    /// Arrival-ordered snapshot of the inner deque as `(kind, producer, seq)` --
    /// `'m'` for a message, `'s'` for a signal -- so a MIXED message/signal fold
    /// order is directly assertable (the signal-vs-message fold order at ingest).
    /// Excludes the high-priority (kill) lane, which legitimately preempts.
    pub fn entry_stream(&self) -> Vec<(char, u32, u32)> {
        self.entries
            .iter()
            .map(|e| match e {
                Entry::Message { producer, seq } => ('m', *producer, *seq),
                Entry::Signal { producer, seq, .. } => ('s', *producer, *seq),
            })
            .collect()
    }

    // -- signal side + the in-place fold (verbatim from Inbox) --------------

    /// Pop the next high-priority signal (a direct kill), if any. High-priority
    /// signals live OUTSIDE the arrival deque, so draining one never touches the
    /// save pointer. Mirrors `Inbox::pop_high_prio_signal`.
    pub fn pop_high_prio_signal(&mut self) -> Option<Entry> {
        self.high_prio.pop_front()
    }

    /// Take the first arrival-ordered signal entry out of the deque, returning
    /// its physical `index` alongside the entry. A PLAIN remove that deliberately
    /// does NOT adjust the save pointer -- the caller settles the slot exactly
    /// once via `convert_signal_in_place` (inverse insert) or `discard_signal_slot`
    /// (deferred adjust). Verbatim from `Inbox::take_next_queued_signal`.
    ///
    /// # Panics
    ///
    /// Never panics. The index `i` comes from `self.entries.iter().position(..)`
    /// in the same call, so it always addresses a live slot.
    pub fn take_next_queued_signal(&mut self) -> Option<(usize, Entry)> {
        let i = self
            .entries
            .iter()
            .position(|e| matches!(e, Entry::Signal { .. }))?;
        let sig = self.entries.remove(i).expect("index in-bounds");
        Some((i, sig))
    }

    /// Fold a drained signal's converted message into the slot the signal
    /// occupied (`*next_sig = msg`). The take's plain remove and this insert are
    /// positionally inverse, so the converted message lands at the signal's
    /// arrival position -- ahead of every later message, behind every earlier
    /// one. Verbatim from `Inbox::convert_signal_in_place`.
    pub fn convert_signal_in_place(&mut self, index: usize, producer: u32, seq: u32) {
        self.entries.insert(index, Entry::Message { producer, seq });
        self.message_count += 1;
    }

    /// Settle a non-converting drained signal: apply the save-pointer adjustment
    /// the take deferred. A signal removed strictly before the save pointer
    /// shifts the addressed message down by one, so the pointer follows.
    /// Verbatim from `Inbox::discard_signal_slot`.
    pub fn discard_signal_slot(&mut self, index: usize) {
        if index < self.save_ptr {
            self.save_ptr -= 1;
        }
    }

    /// Count of pending arrival-ordered signal entries (excludes high-prio).
    pub fn queued_signal_len(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, Entry::Signal { .. }))
            .count()
    }
}

impl Default for DecoupledInbox {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Single-threaded unit tests (run under `just gate`; not loom).
//
// These pin the prototype's inner arithmetic to the real Inbox's behaviour, so
// the loom harness is exercising a faithful model and not a divergent one. The
// loom interleaving proofs live in tests/loom_decoupled_inbox.rs.
// ---------------------------------------------------------------------------

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn msg(p: u32, s: u32) -> Entry {
        Entry::Message {
            producer: p,
            seq: s,
        }
    }

    #[test]
    fn ingest_appends_outer_in_order_onto_inner_tail() {
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1);
        p.push_message(1, 2);
        p.push_message(1, 3);
        assert_eq!(ib.message_len(), 0, "nothing visible before ingest");
        ib.ingest();
        assert_eq!(ib.message_len(), 3);
        assert_eq!(ib.message_snapshot(), vec![msg(1, 1), msg(1, 2), msg(1, 3)]);
    }

    #[test]
    fn ingest_after_parked_save_ptr_still_finds_new_message() {
        // The save_ptr/ingest invariant: a miss parks the pointer at the tail;
        // a later ingest appends past it; the new message is still found. This
        // is the single-threaded shape of the concurrent risk.
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1);
        ib.ingest();
        assert_eq!(ib.try_receive(|_, s| s == 99), None, "miss parks save_ptr");
        assert_eq!(ib.save_ptr(), 1);
        p.push_message(1, 2);
        ib.ingest();
        assert_eq!(
            ib.save_ptr(),
            1,
            "ingest tail-append does not move save_ptr"
        );
        assert_eq!(ib.try_receive(|_, s| s == 2), Some(msg(1, 2)));
    }

    #[test]
    fn ingest_routes_kill_to_high_prio_and_preempts() {
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_signal(1, 1, SigKind::Normal);
        p.push_message(1, 2);
        p.push_signal(1, 3, SigKind::Kill);
        ib.ingest();
        assert_eq!(ib.queued_signal_len(), 1, "normal signal in arrival deque");
        assert_eq!(ib.message_len(), 1);
        // Kill drains first via the high-prio lane.
        assert!(matches!(
            ib.pop_high_prio_signal(),
            Some(Entry::Signal {
                kind: SigKind::Kill,
                ..
            })
        ));
        assert!(ib.pop_high_prio_signal().is_none());
    }

    #[test]
    fn fold_places_converted_message_at_signal_arrival_slot() {
        // msg(1,1), SIG, msg(1,2) -> drain the signal, convert to msg(9,9):
        // result must be [1.1, 9.9, 1.2], not the tail. Verbatim of the real
        // Inbox's chunk-2 in-place fold test.
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1);
        p.push_signal(7, 7, SigKind::Normal);
        p.push_message(1, 2);
        ib.ingest();
        let (i, _sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(i, 1, "signal sits at its arrival slot");
        ib.convert_signal_in_place(i, 9, 9);
        assert_eq!(
            ib.drain_messages(),
            vec![msg(1, 1), msg(9, 9), msg(1, 2)],
            "converted message keeps the signal's arrival position",
        );
    }

    #[test]
    fn ingest_before_direct_push_preserves_sender_fifo_across_flip() {
        // The B.3 single-visibility-point mechanism (ADR 0022 point 4), single-
        // threaded shape: a sender's msg1 was staged cross-scheduler; the sender
        // then migrated co-resident and direct-pushes msg2. Folding the producer
        // (ingest) BEFORE the direct push keeps the sender's stream ordered.
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1); // msg1: staged cross-scheduler (un-ingested)
        ib.ingest(); // <-- the fix: fold staged entries first
        ib.push_message_direct(1, 2); // msg2: resident direct push
        assert_eq!(
            ib.message_snapshot(),
            vec![msg(1, 1), msg(1, 2)],
            "ingest-before-push keeps S's stream [1, 2] across the co-residency flip",
        );
    }

    #[test]
    fn direct_push_before_ingest_reorders_sender_fifo() {
        // Negative control: the pre-fix ordering (direct push, THEN a later
        // ingest folds the still-staged msg1 at the tail) reorders S's stream.
        // This is the exact defect the ingest-before-push closes.
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1); // msg1 staged
        ib.push_message_direct(1, 2); // msg2 direct-pushed AHEAD of the fold
        ib.ingest(); // folds msg1 to the tail -- behind msg2
        assert_eq!(
            ib.message_snapshot(),
            vec![msg(1, 2), msg(1, 1)],
            "without ingest-before-push, S's stream reorders to [2, 1]",
        );
    }

    #[test]
    fn ingest_before_direct_signal_keeps_message_ahead_of_signal() {
        // The signal-vs-message fold order at ingest (the prior dead-end the lead
        // wanted nailed). A sender staged a MESSAGE cross-scheduler (msg1), then
        // migrated co-resident and delivers a SIGNAL (e.g. a link-EXIT). With the
        // ingest-before-push fold, the staged message lands ahead of the signal in
        // the ONE arrival-ordered deque -- msg BEFORE sig -- because push_signal
        // appends a non-kill signal to the same tail messages use.
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1); // msg1 staged cross-scheduler
        ib.ingest(); // <-- the fix: fold staged entries first
        ib.push_signal_direct(1, 2, SigKind::Normal); // the resident signal push
        assert_eq!(
            ib.entry_stream(),
            vec![('m', 1, 1), ('s', 1, 2)],
            "ingest-before-push keeps the staged message ahead of the later signal",
        );
    }

    #[test]
    fn direct_signal_before_ingest_reorders_message_behind_signal() {
        // Negative control: the pre-fix ordering folds the still-staged message
        // BEHIND the signal -- the receiver would process the link-EXIT before the
        // earlier message (the gen:call-reply-vs-EXIT divergence, co-residency-flip
        // shape). This is the reorder the fold closes.
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1); // msg1 staged
        ib.push_signal_direct(1, 2, SigKind::Normal); // signal pushed AHEAD of the fold
        ib.ingest(); // folds msg1 to the tail -- behind the signal
        assert_eq!(
            ib.entry_stream(),
            vec![('s', 1, 2), ('m', 1, 1)],
            "without the fold, the resident signal reorders ahead of the staged message",
        );
    }

    #[test]
    fn staged_kill_signal_preempts_regardless_of_fold() {
        // A direct kill is the ONE signal exempt from arrival-order FIFO: it routes
        // to the high-priority lane and preempts, whether staged or pushed. So the
        // fold does not (and must not) reorder it into the arrival deque -- guarding
        // that the signal-vs-message fold change did not disturb kill preemption.
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1);
        p.push_signal(1, 2, SigKind::Kill);
        ib.ingest();
        // The kill is NOT in the arrival deque; only the message is.
        assert_eq!(ib.entry_stream(), vec![('m', 1, 1)]);
        assert!(matches!(
            ib.pop_high_prio_signal(),
            Some(Entry::Signal {
                kind: SigKind::Kill,
                ..
            })
        ));
    }

    #[test]
    fn discard_signal_slot_settles_save_ptr_like_remove() {
        let mut ib = DecoupledInbox::new();
        let p = ib.producer();
        p.push_message(1, 1);
        p.push_signal(2, 2, SigKind::Normal);
        ib.ingest();
        assert_eq!(ib.try_receive(|_, s| s == 99), None);
        assert_eq!(ib.save_ptr(), 2, "scanned msg + skipped signal -> ptr=2");
        let (i, _sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(i, 1);
        ib.discard_signal_slot(i);
        assert_eq!(ib.save_ptr(), 1, "discard before ptr pulls it back");
        let p = ib.producer();
        p.push_message(1, 3);
        ib.ingest();
        assert_eq!(ib.try_receive(|_, s| s == 3), Some(msg(1, 3)));
    }
}

// -- Mutex poisoning --------------------------------------------------------
//
// A contained panic (BIF, native process, fiber) can land while a scheduler
// holds one of this module's locks. `resilience.md` ("Mutex poisoning")
// requires a later acquisition to recover rather than re-raise: these critical
// sections are plain container operations, so the guarded value still
// satisfies its own invariants. Resolving the poison with `unwrap` would
// re-raise the contained panic on whatever thread arrived next, often outside
// any `catch_unwind`.

#[cfg(test)]
mod poisoning_tests {
    use super::*;

    #[test]
    fn poisoned_outer_buffer_does_not_disable_the_inbox() {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        producer.push_message(1, 1);

        let owner = producer.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.outer.lock().expect("outer buffer lock");
                panic!("poison the outer buffer");
            })
            .join()
            .is_err()
        );

        producer.push_message(1, 2);
        inbox.ingest();
        assert_eq!(inbox.message_len(), 2);
    }
}
