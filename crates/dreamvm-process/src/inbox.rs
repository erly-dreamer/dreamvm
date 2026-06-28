//! `Inbox` -- the unified, arrival-ordered per-process inbound queue.
//!
//! # What this module is
//!
//! BEAM keeps a process's inbound messages AND its non-message signals
//! (link-EXIT, monitor-DOWN, link/unlink, set-group-leader, system-task) in
//! ONE arrival-ordered queue (`erl_proc_sig_queue.c`). A signal that arrives
//! before a message is, at the receiver's next receive, folded into the
//! message queue AT ITS ARRIVAL POSITION -- so causal order is preserved.
//!
//! DREAM historically split this into two side-by-side containers (a
//! `dreamvm_mailbox::Mailbox` of `Term` plus a positionally-parallel
//! `mailbox_tokens` queue, and a separate `SignalQueue`). The split carried no
//! shared arrival ordering, so a signal drained AFTER a later message landed
//! behind it -- the residual documented in
//! `docs/design/signal-message-arrival-ordering.md`.
//!
//! [`Inbox`] is the unification: a single [`VecDeque`] of [`InboxEntry`] holds
//! messages and (non-high-priority) signals in true arrival order, because
//! both [`Inbox::push_message`] and [`Inbox::push_signal`] append to the same
//! deque. The seq_trace token folds into [`InboxEntry::Message`], retiring the
//! positional-lockstep `mailbox_tokens` footgun.
//!
//! # Chunk 1 (this commit) is a refactor only
//!
//! The unified deque is introduced BEHIND the existing API; the drain
//! ([`dreamvm_interp`]'s `drain_signals`) still pops signals via
//! [`Inbox::next_signal`] and *tail-appends* the converted Exit/DOWN message
//! via [`Inbox::push_message`] -- exactly as the two-container version did. The
//! arrival-position in-place fold is chunk 2. External behaviour is therefore
//! identical to the pre-unification VM; the arrival-order test stays RED.
//!
//! # High-priority queue stays separate
//!
//! A direct kill (`Signal::Exit { reason: Kill, link_exit: false }`)
//! legitimately preempts queued normal signals AND messages in OTP (the ALTACT
//! high-priority analogue). It is therefore NOT part of the arrival-ordered
//! deque; it lives in [`Inbox::high_prio`] and is drained first, matching the
//! prior `SignalQueue` two-queue model.
//!
//! # GC rootset
//!
//! Message terms are on-heap GC roots ([`Inbox::roots_mut`]); they are the same
//! slots the prior `Mailbox::roots_mut` yielded. Signal-carried heap terms are
//! detached off-heap at enqueue (`Process::push_signal` -> `Signal::detach_terms`,
//! the C4 escape) so they are heap-independent and are NOT roots -- unchanged
//! from the two-container version. See the module-level audit in the design doc.

use std::collections::VecDeque;

use dreamvm_term::Term;

use dreamvm_mailbox::{RecvResult, SweepAction, SweepRemoval};

use crate::process::SeqTraceToken;
use crate::signal_queue::{
    Signal, has_pending_observable_exit_over, is_high_priority, pending_fatal_exit_over,
};

// ---------------------------------------------------------------------------
// InboxEntry
// ---------------------------------------------------------------------------

/// One slot in the unified arrival-ordered inbox.
///
/// `Signal` is boxed so the enum stays small: the overwhelmingly common
/// `Message` variant is a tag + an 8-byte [`Term`] + a thin token pointer,
/// keeping the message-dominated hot path's per-element footprint at parity
/// with the prior `VecDeque<Term>` mailbox. Signals are rare, so the extra box
/// per signal is noise.
pub enum InboxEntry {
    /// A plain message delivered by `send`, with its optional seq_trace token.
    ///
    /// The token is boxed (and `None` for almost every message) for the same
    /// fan-out reason the prior parallel `mailbox_tokens` queue boxed it: a
    /// `None` slot is a single null pointer.
    Message {
        /// The message term (arrival order; what `receive` scans).
        term: Term,
        /// The seq_trace token snapshot attached at send time, if any.
        token: Option<Box<SeqTraceToken>>,
    },
    /// A typed control signal awaiting the receiver's next drain.
    Signal(Box<Signal>),
}

// ---------------------------------------------------------------------------
// Inbox
// ---------------------------------------------------------------------------

/// The unified per-process inbound queue: arrival-ordered messages + signals,
/// plus the separate high-priority kill queue.
///
/// The message-facing API (`push_message`, `try_receive`, `peek_current`,
/// `advance_save`, `consume_current`, `reset_save`, `peek_all`, `sweep`, ...)
/// presents the same selective-receive semantics the prior `Mailbox` did, but
/// over the MESSAGE entries of the unified deque -- signal entries are skipped
/// by the scan. The signal-facing API (`push_signal`, `next_signal`,
/// `pending_fatal_exit`, ...) presents the prior `SignalQueue` behaviour.
pub struct Inbox {
    /// Messages and non-high-priority signals in true arrival order.
    entries: VecDeque<InboxEntry>,
    /// High-priority signals (direct kill). Drained before `entries`; NOT part
    /// of the arrival-ordered deque (kill legitimately preempts).
    high_prio: VecDeque<Signal>,
    /// Selective-receive save pointer: a physical index into `entries` at which
    /// the next message scan begins.
    ///
    /// At a receive boundary the drain has already removed every signal entry
    /// (drain-before-scan), so `entries` is a pure message queue there and this
    /// index addresses messages directly -- identical to the prior
    /// `Mailbox::save_ptr`. The scan helpers nonetheless skip any signal entry
    /// defensively, so the pointer stays correct even when a signal is present
    /// (e.g. a native process inspecting its inbox before draining).
    ///
    /// Invariant: `save_ptr <= entries.len()`.
    save_ptr: usize,
    /// Cached count of [`InboxEntry::Message`] entries in `entries`, so
    /// `message_len` / `message_is_empty` stay O(1) on the hot path.
    message_count: usize,
}

impl Inbox {
    /// Construct an empty inbox.
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            high_prio: VecDeque::new(),
            save_ptr: 0,
            message_count: 0,
        }
    }

    // -- internal helpers ---------------------------------------------------

    /// Physical index of the first message entry at or after `start`, if any.
    #[inline]
    fn first_message_index_from(&self, start: usize) -> Option<usize> {
        (start..self.entries.len()).find(|&i| matches!(self.entries[i], InboxEntry::Message { .. }))
    }

    // -- message side -------------------------------------------------------

    /// Append a message (with optional boxed token) at the tail, in arrival
    /// order relative to any signals already queued.
    pub fn push_message(&mut self, term: Term, token: Option<Box<SeqTraceToken>>) {
        self.entries.push_back(InboxEntry::Message { term, token });
        self.message_count += 1;
    }

    /// Number of queued messages (excludes signals).
    pub fn message_len(&self) -> usize {
        self.message_count
    }

    /// Whether the inbox holds no messages (signals may still be queued).
    pub fn message_is_empty(&self) -> bool {
        self.message_count == 0
    }

    /// The current selective-receive save-pointer position (a physical index
    /// into the entry deque). Primarily for testing / diagnostics.
    pub fn save_ptr(&self) -> usize {
        self.save_ptr
    }

    /// Selective-receive scan with BEAM save-pointer semantics, over the
    /// message entries of the unified deque.
    ///
    /// Scans from the save pointer toward the tail, skipping signal entries.
    /// On the first matching message: removes it, resets the save pointer to 0,
    /// returns [`RecvResult::Consumed`]. On no match: advances the save pointer
    /// to the end of the deque and returns [`RecvResult::Suspend`]. The matched
    /// message's token is dropped (the token-aware path is
    /// [`Inbox::consume_current_message`]); the callers of this entry point
    /// carry no seq_trace token.
    pub fn try_receive<F>(&mut self, matcher: F) -> RecvResult
    where
        F: Fn(&Term) -> bool,
    {
        let start = self.save_ptr;
        for i in start..self.entries.len() {
            if let InboxEntry::Message { term, .. } = &self.entries[i]
                && matcher(term)
            {
                let InboxEntry::Message { term, .. } =
                    self.entries.remove(i).expect("index is in-bounds")
                else {
                    unreachable!("index matched Message above")
                };
                self.message_count -= 1;
                self.save_ptr = 0;
                return RecvResult::Consumed(term);
            }
        }
        // No match: advance the save pointer to the current end so the next
        // scan skips already-rejected messages (BEAM `m_buf` optimisation).
        self.save_ptr = self.entries.len();
        RecvResult::Suspend
    }

    /// Peek at the current selective-receive candidate message without removing
    /// it: the first message entry at or after the save pointer.
    ///
    /// Used by `loop_rec` to load the candidate into a register. Returns `None`
    /// when no message remains at or after the save pointer.
    pub fn peek_current(&self) -> Option<&Term> {
        let i = self.first_message_index_from(self.save_ptr)?;
        match &self.entries[i] {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => unreachable!("first_message_index_from yields a Message"),
        }
    }

    /// Advance the save pointer past the current candidate message.
    ///
    /// Called by `loop_rec_end` when the candidate did not match. The pointer
    /// moves to just past the current message (skipping any intervening signal
    /// entries), so the next `loop_rec` sees the following message.
    pub fn advance_save(&mut self) {
        self.save_ptr = match self.first_message_index_from(self.save_ptr) {
            Some(i) => i + 1,
            None => self.entries.len(),
        };
    }

    /// Remove the current candidate message (the first message at or after the
    /// save pointer) and return its boxed token, resetting the save pointer to
    /// the head.
    ///
    /// Returns `Some(token)` (with `token` possibly `None`) when a message was
    /// removed, or `None` when there was no current message. This is the
    /// token-aware counterpart of `loop_rec`'s `remove_message`; the message
    /// and its token are excised together, so no positional-lockstep companion
    /// queue can desync.
    pub fn consume_current_message(&mut self) -> Option<Option<Box<SeqTraceToken>>> {
        let i = self.first_message_index_from(self.save_ptr)?;
        let InboxEntry::Message { token, .. } = self.entries.remove(i).expect("in-bounds") else {
            unreachable!("first_message_index_from yields a Message")
        };
        self.message_count -= 1;
        self.save_ptr = 0;
        Some(token)
    }

    /// Remove the current candidate message, discarding its token.
    ///
    /// The token-agnostic shim for callers that never carry a seq_trace token.
    pub fn consume_current(&mut self) {
        let _ = self.consume_current_message();
    }

    /// Reset the save pointer to the head of the queue (post-timeout rescan).
    pub fn reset_save(&mut self) {
        self.save_ptr = 0;
    }

    /// Borrowing iterator over the queued message terms in arrival order
    /// (signals skipped). Non-consuming; does not touch the save pointer.
    pub fn message_iter(&self) -> impl Iterator<Item = &Term> {
        self.entries.iter().filter_map(|e| match e {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Snapshot of all message terms (arrival order), heap-independent under the
    /// C4 flip so introspection callers can hold the result past the owning
    /// process's next GC. Mirrors the prior `Mailbox::peek_all`.
    pub fn peek_all(&self) -> Vec<Term> {
        #[cfg(feature = "unsafe-arena")]
        {
            self.message_iter()
                .map(|t| t.copy_into(&mut dreamvm_term::Arena::off_heap()))
                .collect()
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            self.message_iter().cloned().collect()
        }
    }

    /// Iterate the message terms as in-place-rewritable `&mut Term` GC root
    /// slots (signals skipped). These are the on-heap message-queue roots OTP's
    /// `setup_rootset` lists; the copying collector rewrites each slot's
    /// relocated pointer in place.
    ///
    /// Signal-carried terms are deliberately absent: they are detached off-heap
    /// at enqueue (`Process::push_signal`), so they are heap-independent and not
    /// roots -- identical to the pre-unification rootset.
    pub fn roots_mut(&mut self) -> impl Iterator<Item = &mut Term> {
        self.entries.iter_mut().filter_map(|e| match e {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Drain all message terms in arrival order, consuming the message portion
    /// of the inbox. Signals (and the high-priority queue) are discarded.
    /// Process-teardown only; not a BEAM-observable operation.
    pub fn drain_messages(self) -> impl Iterator<Item = Term> {
        self.entries.into_iter().filter_map(|e| match e {
            InboxEntry::Message { term, .. } => Some(term),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Remove the first message (in arrival order) whose term satisfies `pred`,
    /// carrying its token away with it, and reset the save pointer. Returns
    /// `true` if a message was removed.
    ///
    /// Backs `demonitor(Ref, [flush])`'s already-converted-DOWN scrub. Because
    /// the token rides the entry, no parallel-queue bookkeeping is needed.
    pub fn flush_first_matching_message<F>(&mut self, pred: F) -> bool
    where
        F: Fn(&Term) -> bool,
    {
        let found = self.entries.iter().position(|e| match e {
            InboxEntry::Message { term, .. } => pred(term),
            InboxEntry::Signal(_) => false,
        });
        if let Some(i) = found {
            self.entries.remove(i);
            self.message_count -= 1;
            self.save_ptr = 0;
            true
        } else {
            false
        }
    }

    /// Synchronous self-mailbox sweep in receive order over the message
    /// entries: walk every message, ask `decide` for [`SweepAction`], and
    /// excise the non-`Keep` ones. Mirrors the prior `Mailbox::sweep` but the
    /// token folds away with the message, so no companion-queue excision is
    /// needed. The save pointer is reset to the head (full-queue rewrite).
    ///
    /// Returns each non-`Keep` message as a [`SweepRemoval`] in ascending
    /// message-index order. `index` is the message ordinal (signals do not
    /// count), which is what the prior caller used to align the now-retired
    /// token queue; it remains stable and ascending.
    pub fn sweep<F, D>(&mut self, mut decide: D) -> Vec<SweepRemoval<F>>
    where
        D: FnMut(&Term) -> SweepAction<F>,
    {
        let old = std::mem::take(&mut self.entries);
        let mut removed = Vec::new();
        let mut kept = VecDeque::with_capacity(old.len());
        let mut msg_index = 0usize;
        for entry in old {
            match entry {
                InboxEntry::Message { term, token } => match decide(&term) {
                    SweepAction::Keep => {
                        kept.push_back(InboxEntry::Message { term, token });
                        msg_index += 1;
                    }
                    action => {
                        removed.push(SweepRemoval {
                            index: msg_index,
                            term,
                            action,
                        });
                        self.message_count -= 1;
                        msg_index += 1;
                    }
                },
                // Signals are not swept; they keep their arrival position.
                signal @ InboxEntry::Signal(_) => kept.push_back(signal),
            }
        }
        self.entries = kept;
        self.save_ptr = 0;
        removed
    }

    // -- token introspection (seq_trace) -----------------------------------

    /// The boxed token of the `n`th message (arrival order, signals skipped),
    /// or `None` if there is no such message. The outer `Option` is "is there
    /// an `n`th message", the inner is "does it carry a token".
    pub fn message_token(&self, n: usize) -> Option<Option<&SeqTraceToken>> {
        self.message_iter_entries()
            .nth(n)
            .map(|token| token.as_deref())
    }

    /// Iterate the per-message token slots in arrival order (signals skipped).
    fn message_iter_entries(&self) -> impl Iterator<Item = &Option<Box<SeqTraceToken>>> {
        self.entries.iter().filter_map(|e| match e {
            InboxEntry::Message { token, .. } => Some(token),
            InboxEntry::Signal(_) => None,
        })
    }

    /// Clear the seq_trace token on every queued message (backs
    /// `system_flag(reset_seq_trace, true)`).
    pub fn clear_message_tokens(&mut self) {
        for entry in self.entries.iter_mut() {
            if let InboxEntry::Message { token, .. } = entry {
                *token = None;
            }
        }
    }

    // -- signal side --------------------------------------------------------

    /// Enqueue a signal, routing a direct kill to the high-priority queue and
    /// every other signal to the arrival-ordered deque (after any messages
    /// already queued). Does NOT detach the signal's terms -- detach is the
    /// caller's responsibility (`Process::push_signal`), matching the prior
    /// `SignalQueue::push`.
    pub fn push_signal(&mut self, signal: Signal) {
        if is_high_priority(&signal) {
            self.high_prio.push_back(signal);
        } else {
            self.entries.push_back(InboxEntry::Signal(Box::new(signal)));
        }
    }

    /// Remove the entry at physical index `i`, keeping the message-scan save
    /// pointer pinned to the same logical position.
    ///
    /// The save pointer is a physical index into `entries`. Removing an entry
    /// strictly before it shifts every following entry (the message it points
    /// at) down by one, so the pointer must decrement to keep addressing the
    /// same message. Removing an entry at or after the save pointer leaves it
    /// untouched. This is what lets a signal be drained from the middle of the
    /// deque without stranding the save pointer past a yet-to-be-scanned
    /// message -- the failure mode the two-container split could never hit
    /// (signals lived in a separate queue, so draining one never disturbed the
    /// mailbox save pointer).
    fn remove_entry(&mut self, i: usize) -> InboxEntry {
        let entry = self.entries.remove(i).expect("index in-bounds");
        if i < self.save_ptr {
            self.save_ptr -= 1;
        }
        entry
    }

    /// Dequeue the next signal in drain order: the high-priority queue first,
    /// then the FIRST signal entry in arrival order from the deque. Returns
    /// `None` when no signal is pending.
    ///
    /// Removing the signal from its arrival slot preserves the relative order
    /// of the surrounding messages and remaining signals.
    pub fn next_signal(&mut self) -> Option<Signal> {
        if let Some(sig) = self.high_prio.pop_front() {
            return Some(sig);
        }
        let i = self
            .entries
            .iter()
            .position(|e| matches!(e, InboxEntry::Signal(_)))?;
        match self.remove_entry(i) {
            InboxEntry::Signal(sig) => Some(*sig),
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// Pop the next high-priority signal (a direct kill), if any.
    ///
    /// High-priority signals live OUTSIDE the arrival-ordered deque -- a direct
    /// kill legitimately preempts queued messages and signals -- so draining one
    /// never touches the deque or the save pointer. A kill is untrappable, so it
    /// never converts to a message; the caller terminates the owner and is done.
    pub fn pop_high_prio_signal(&mut self) -> Option<Signal> {
        self.high_prio.pop_front()
    }

    /// Take the first arrival-ordered signal entry out of the deque for
    /// draining, returning its physical `index` alongside the owned [`Signal`].
    ///
    /// The removal is a PLAIN [`VecDeque::remove`] that deliberately does NOT
    /// adjust the save pointer. The caller drains the signal and then settles
    /// the slot exactly once, which is what keeps the save-pointer arithmetic
    /// trivial and free of off-by-one:
    ///
    /// - [`Inbox::convert_signal_in_place`] re-inserts the converted message at
    ///   the SAME `index`. The plain remove shifted every following entry down
    ///   by one; the insert shifts them back. The two are positionally inverse,
    ///   so the net layout is the original with the signal replaced by its
    ///   message in place, and the save pointer -- untouched by both -- still
    ///   addresses the same physical slot. This mirrors OTP `convert_to_msg`'s
    ///   `*next_sig = msg`.
    /// - [`Inbox::discard_signal_slot`] settles a non-converting signal (the
    ///   monitor/link/unlink mutations, or a silenced / discarded exit/down) by
    ///   applying the removal's deferred save-pointer adjustment.
    ///
    /// Deferring the adjustment off the removal is what lets the convert path be
    /// a true in-place swap while the discard path keeps the prior
    /// [`Inbox::remove_entry`] save-pointer semantics, with no double-adjust to
    /// get wrong at the `index == save_ptr - 1` boundary.
    pub fn take_next_queued_signal(&mut self) -> Option<(usize, Signal)> {
        let i = self
            .entries
            .iter()
            .position(|e| matches!(e, InboxEntry::Signal(_)))?;
        match self.entries.remove(i).expect("index in-bounds") {
            InboxEntry::Signal(sig) => Some((i, *sig)),
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// Fold a drained signal's converted message into the slot the signal
    /// occupied, mirroring OTP `convert_to_msg`'s `*next_sig = msg`.
    ///
    /// `index` is the slot [`Inbox::take_next_queued_signal`] removed the signal
    /// from. Re-inserting the message there reoccupies it: the take's plain
    /// remove and this insert are positionally inverse, so the net physical
    /// layout is the original with the signal now a message at its arrival
    /// position, and the save pointer (untouched by both operations) still
    /// addresses the same physical slot. The converted message therefore lands
    /// AHEAD of every message that arrived after the signal and BEHIND every
    /// message that arrived before it -- arrival order, not the tail.
    pub fn convert_signal_in_place(
        &mut self,
        index: usize,
        term: Term,
        token: Option<Box<SeqTraceToken>>,
    ) {
        self.entries
            .insert(index, InboxEntry::Message { term, token });
        self.message_count += 1;
    }

    /// Settle a non-converting drained signal: apply the save-pointer
    /// adjustment the [`Inbox::take_next_queued_signal`] removal deferred.
    ///
    /// A signal removed strictly before the save pointer shifts the message the
    /// pointer addresses down by one, so the pointer must follow it down to keep
    /// addressing the same message -- the invariant [`Inbox::remove_entry`]
    /// maintains. A signal at or after the pointer leaves it untouched. `index`
    /// is the original removal index and the save pointer is still its pre-take
    /// value (the take did not adjust it), so this reproduces `remove_entry`'s
    /// condition exactly.
    pub fn discard_signal_slot(&mut self, index: usize) {
        if index < self.save_ptr {
            self.save_ptr -= 1;
        }
    }

    /// Whether any signal is pending (either queue).
    pub fn signal_is_empty(&self) -> bool {
        self.high_prio.is_empty()
            && !self
                .entries
                .iter()
                .any(|e| matches!(e, InboxEntry::Signal(_)))
    }

    /// Total number of pending signals across both queues.
    pub fn signal_len(&self) -> usize {
        self.high_prio.len()
            + self
                .entries
                .iter()
                .filter(|e| matches!(e, InboxEntry::Signal(_)))
                .count()
    }

    /// Iterate queued signals in drain order (high-priority first, then the
    /// arrival-ordered deque signals). Read-only; does not consume.
    pub fn signal_iter(&self) -> impl Iterator<Item = &Signal> {
        self.high_prio
            .iter()
            .chain(self.entries.iter().filter_map(|e| match e {
                InboxEntry::Signal(s) => Some(&**s),
                InboxEntry::Message { .. } => None,
            }))
    }

    /// Whether a queued exit signal would terminate the owner at its next
    /// drain, given `trap_exit`. See
    /// [`crate::signal_queue::pending_fatal_exit_over`] for the decision table.
    pub fn pending_fatal_exit(&self, trap_exit: bool) -> bool {
        pending_fatal_exit_over(self.signal_iter(), trap_exit)
    }

    /// Whether a queued exit signal would be *observed* by the owner at its
    /// next drain (terminate, or with `trap_exit` become a message).
    pub fn has_pending_observable_exit(&self, trap_exit: bool) -> bool {
        has_pending_observable_exit_over(self.signal_iter(), trap_exit)
    }

    /// Remove the first `Signal::Down` whose `ref_id` matches `target_ref`
    /// (backs `demonitor(Ref, [flush])`'s in-flight-DOWN scrub). Down signals
    /// are never high-priority, so only the arrival-ordered deque is scanned.
    pub fn flush_down_signal(&mut self, target_ref: &erly_symbols::Ref) {
        let pos = self.entries.iter().position(|e| {
            matches!(
                e,
                InboxEntry::Signal(s)
                    if matches!(&**s, Signal::Down { ref_id, .. } if ref_id == target_ref)
            )
        });
        if let Some(i) = pos {
            self.remove_entry(i);
        }
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signals::ExitReason;
    use dreamvm_term::{Pid, ReprView};
    use erly_symbols::{Atom, Pid as SymPid};

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn msg_match(n: i64) -> impl Fn(&Term) -> bool {
        move |t: &Term| matches!(t.view(), ReprView::Int(v) if v == n)
    }

    fn any(_: &Term) -> bool {
        true
    }

    fn make_pid() -> Pid {
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        Pid::new(SymPid::new(node, 1, 0, 0))
    }

    fn exit_sig(reason: ExitReason, link_exit: bool) -> Signal {
        Signal::Exit {
            from: make_pid(),
            reason,
            link_exit,
            normal_kills: false,
            trace_token: None,
        }
    }

    // -- message FIFO + selective receive (parity with Mailbox) -------------

    #[test]
    fn messages_consume_in_fifo_order() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_message(int(2), None);
        ib.push_message(int(3), None);
        assert_eq!(ib.message_len(), 3);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(1)));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(2)));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(3)));
        assert_eq!(ib.try_receive(any), RecvResult::Suspend);
        assert!(ib.message_is_empty());
    }

    #[test]
    fn selective_receive_skips_non_matching() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_message(int(2), None);
        ib.push_message(int(3), None);
        assert_eq!(ib.try_receive(msg_match(2)), RecvResult::Consumed(int(2)));
        assert_eq!(ib.message_len(), 2);
        // 1 and 3 remain, in order.
        let rest: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(rest, vec![int(1), int(3)]);
    }

    #[test]
    fn save_ptr_advances_on_miss_and_resets_on_consume() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_message(int(2), None);
        ib.try_receive(|_| false);
        assert_eq!(ib.save_ptr(), 2, "miss parks save_ptr at the tail");
        ib.push_message(int(3), None);
        assert_eq!(ib.try_receive(msg_match(3)), RecvResult::Consumed(int(3)));
        assert_eq!(ib.save_ptr(), 0, "consume resets save_ptr");
    }

    #[test]
    fn loop_rec_peek_advance_consume_cycle() {
        let mut ib = Inbox::new();
        ib.push_message(int(10), None);
        ib.push_message(int(20), None);
        // peek head, reject, advance.
        assert_eq!(ib.peek_current(), Some(&int(10)));
        ib.advance_save();
        assert_eq!(ib.peek_current(), Some(&int(20)));
        // consume the second message, returns its (absent) token.
        assert_eq!(ib.consume_current_message(), Some(None));
        assert_eq!(ib.message_len(), 1);
        assert_eq!(ib.peek_current(), Some(&int(10)));
    }

    #[test]
    fn consume_current_returns_token() {
        let mut ib = Inbox::new();
        let tok = Box::new(SeqTraceToken {
            label: int(42),
            ..SeqTraceToken::default()
        });
        ib.push_message(int(1), Some(tok));
        let got = ib.consume_current_message().expect("a message");
        let got = got.expect("a token");
        assert_eq!(got.label, int(42));
    }

    // -- signals: drain order, high-prio preempt ----------------------------

    #[test]
    fn signals_drain_high_prio_then_arrival_order() {
        let mut ib = Inbox::new();
        // arrival: normal-exit signal, then a message, then a direct kill.
        ib.push_signal(exit_sig(ExitReason::Normal, false));
        ib.push_message(int(1), None);
        ib.push_signal(exit_sig(ExitReason::Kill, false)); // direct kill -> high prio
        assert_eq!(ib.signal_len(), 2);
        // kill drains first (preempt), then the normal-exit signal.
        assert!(matches!(
            ib.next_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert!(matches!(
            ib.next_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Normal,
                ..
            })
        ));
        assert!(ib.next_signal().is_none());
        // the message survives the signal drain, untouched.
        assert_eq!(ib.message_len(), 1);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(1)));
    }

    #[test]
    fn next_signal_removes_from_middle_preserving_message_order() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_signal(exit_sig(ExitReason::Normal, true)); // link-prop, not high prio
        ib.push_message(int(2), None);
        // drain the single signal; messages 1,2 keep order.
        assert!(ib.next_signal().is_some());
        assert!(ib.next_signal().is_none());
        let rest: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(rest, vec![int(1), int(2)]);
    }

    #[test]
    fn try_receive_skips_a_pending_signal_entry() {
        // A native process may scan messages with a signal still queued.
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        ib.push_message(int(7), None);
        // The matcher must never see the signal; it matches the message.
        assert_eq!(ib.try_receive(msg_match(7)), RecvResult::Consumed(int(7)));
        // The signal is still queued (try_receive does not drain signals).
        assert_eq!(ib.signal_len(), 1);
    }

    #[test]
    fn save_ptr_survives_signal_drain_between_receives() {
        // Regression for the dropped-DOWN/dropped-EXIT-message conformance
        // break: a receive scan that misses while a SIGNAL is queued parks the
        // save pointer at the physical end (which counts the signal entry).
        // Draining that signal shrinks the deque; if the save pointer is not
        // pulled back with it, the next-arriving message lands at an index the
        // stale pointer skips and the receive never sees it.
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(1)), true));
        assert_eq!(ib.try_receive(any), RecvResult::Suspend);
        assert_eq!(
            ib.save_ptr(),
            1,
            "miss parks save_ptr past the signal entry"
        );
        // Drain the signal (the interp / harness does this between receives).
        assert!(ib.next_signal().is_some());
        assert_eq!(
            ib.save_ptr(),
            0,
            "draining a signal before the save pointer pulls it back"
        );
        // The converted message now arrives; it MUST be found.
        ib.push_message(int(42), None);
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(42)));
    }

    #[test]
    fn save_ptr_tracks_message_across_interleaved_signal_drain() {
        // A message is already queued and rejected (save pointer parked past
        // it); a signal queued behind it is then drained. The save pointer must
        // shift to still sit AFTER the rejected message, so a later message is
        // found while the rejected one stays correctly unscanned.
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        assert_eq!(ib.try_receive(msg_match(99)), RecvResult::Suspend);
        assert_eq!(ib.save_ptr(), 2, "scanned msg(1) + skipped signal -> ptr=2");
        assert!(ib.next_signal().is_some());
        assert_eq!(
            ib.save_ptr(),
            1,
            "signal removed before ptr -> ptr decremented"
        );
        ib.push_message(int(2), None);
        assert_eq!(ib.try_receive(msg_match(2)), RecvResult::Consumed(int(2)));
    }

    #[test]
    fn pending_fatal_exit_matches_signalqueue_table() {
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(1)), true));
        assert!(ib.pending_fatal_exit(false));
        assert!(!ib.pending_fatal_exit(true));
    }

    #[test]
    fn flush_down_signal_removes_matching_ref() {
        let node = "nonode@nohost".parse::<Atom>().expect("atom");
        let r = erly_symbols::Ref::new(node, 0, &[7]).expect("ref");
        let mut ib = Inbox::new();
        ib.push_signal(Signal::Down {
            ref_id: r.clone(),
            pid: make_pid(),
            reason: Term::nil(),
        });
        assert_eq!(ib.signal_len(), 1);
        ib.flush_down_signal(&r);
        assert_eq!(ib.signal_len(), 0);
    }

    // -- arrival order is preserved by construction (chunk-1 substrate) -----

    #[test]
    fn push_message_and_push_signal_share_arrival_order() {
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(9)), true));
        ib.push_message(int(100), None);
        // The signal entry precedes the message entry in the deque: chunk 2
        // will exploit this to fold in-place. Here we just assert the signal is
        // physically ahead by draining it and confirming the message remains.
        assert!(matches!(ib.next_signal(), Some(Signal::Exit { .. })));
        assert_eq!(ib.try_receive(any), RecvResult::Consumed(int(100)));
    }

    // -- chunk 2: in-place signal->message fold -----------------------------

    #[test]
    fn take_then_convert_folds_message_at_signal_arrival_slot() {
        // Arrival order: msg(1), signal, msg(2). Draining the signal and
        // converting it to msg(99) must place 99 at the signal's OWN slot ->
        // [1, 99, 2], not the tail. This is the chunk-2 in-place fold (OTP
        // `convert_to_msg`'s `*next_sig = msg`).
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_signal(exit_sig(ExitReason::Abnormal(int(7)), true));
        ib.push_message(int(2), None);
        let (i, sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(i, 1, "signal sits at its arrival slot");
        assert!(matches!(sig, Signal::Exit { .. }));
        ib.convert_signal_in_place(i, int(99), None);
        assert_eq!(ib.message_len(), 3);
        let order: Vec<Term> = ib.drain_messages().collect();
        assert_eq!(
            order,
            vec![int(1), int(99), int(2)],
            "converted message keeps the signal's arrival position, not the tail"
        );
    }

    #[test]
    fn take_then_discard_settles_save_ptr_like_remove() {
        // A rejected message parks the save pointer past it AND a skipped signal
        // (ptr = 2). Taking + discarding the signal must pull the pointer back
        // to 1 so a later message is still found -- parity with the
        // `next_signal` / `remove_entry` path the non-converting drain replaces.
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        assert_eq!(ib.try_receive(msg_match(99)), RecvResult::Suspend);
        assert_eq!(ib.save_ptr(), 2, "scanned msg(1) + skipped signal -> ptr=2");
        let (i, _sig) = ib.take_next_queued_signal().expect("a queued signal");
        assert_eq!(i, 1);
        ib.discard_signal_slot(i);
        assert_eq!(
            ib.save_ptr(),
            1,
            "discarding a signal before the pointer pulls it back"
        );
        ib.push_message(int(2), None);
        assert_eq!(ib.try_receive(msg_match(2)), RecvResult::Consumed(int(2)));
    }

    #[test]
    fn high_prio_kill_drains_before_queued_signals_without_index() {
        // A direct kill preempts: it drains first via `pop_high_prio_signal`,
        // carrying no deque slot, while a normal-priority signal waits in the
        // arrival-ordered deque for `take_next_queued_signal`.
        let mut ib = Inbox::new();
        ib.push_signal(exit_sig(ExitReason::Normal, true)); // queued (link prop)
        ib.push_signal(exit_sig(ExitReason::Kill, false)); // direct kill -> high prio
        assert!(matches!(
            ib.pop_high_prio_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert!(ib.pop_high_prio_signal().is_none());
        let (i, sig) = ib.take_next_queued_signal().expect("the queued signal");
        assert_eq!(i, 0);
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Normal,
                ..
            }
        ));
    }

    // -- sweep folds tokens away (no lockstep) ------------------------------

    #[test]
    fn sweep_removes_messages_and_keeps_signals_in_place() {
        let mut ib = Inbox::new();
        ib.push_message(int(1), None);
        ib.push_signal(exit_sig(ExitReason::Normal, true));
        ib.push_message(int(2), None);
        ib.push_message(int(3), None);
        // Remove even messages.
        let removed: Vec<SweepRemoval<u32>> = ib.sweep(|t| match t.view() {
            ReprView::Int(n) if n % 2 == 0 => SweepAction::Remove,
            _ => SweepAction::Keep,
        });
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].index, 1, "message ordinal, signals not counted");
        assert_eq!(ib.message_len(), 2);
        assert_eq!(ib.signal_len(), 1, "signal kept in place");
    }

    #[test]
    fn flush_first_matching_message_removes_only_first() {
        let mut ib = Inbox::new();
        ib.push_message(int(5), None);
        ib.push_message(int(5), None);
        assert!(ib.flush_first_matching_message(msg_match(5)));
        assert_eq!(ib.message_len(), 1);
        assert!(ib.flush_first_matching_message(msg_match(5)));
        assert!(!ib.flush_first_matching_message(msg_match(5)));
    }
}
