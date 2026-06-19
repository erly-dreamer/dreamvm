//! `dreamvm-mailbox` -- untyped FIFO mailbox with BEAM-equivalent
//! selective-receive semantics.
//!
//! # What this crate is
//!
//! The per-process message queue for DREAM. Every BEAM process carries one
//! [`Mailbox`]; messages arrive at the tail in send-order; a `receive`
//! expression scans from the save-pointer forward, removing the first message
//! that matches the supplied predicate.
//!
//! # Selective receive
//!
//! BEAM's `receive` iterates the mailbox in arrival order. Non-matching
//! messages stay in place; only the first matching message is removed. When
//! no message matches the process suspends until a new message arrives, then
//! re-scans starting from the save pointer (not from the head). The save
//! pointer avoids redundant re-scans of messages that have already been seen
//! and rejected.
//!
//! [`Mailbox::try_receive`] implements this scan. On a miss, the caller
//! receives [`RecvResult::Suspend`] and is responsible for rescheduling the
//! process (via `dreamvm-process` / `dreamvm-sched`). The mailbox itself is
//! pure data; it does not perform scheduling or I/O.
//!
//! # Save-pointer optimisation
//!
//! After a scan that finds no match, the save pointer is advanced to the end
//! of the queue. When new messages arrive and the process re-enters the
//! receive loop, the scan resumes from the save pointer rather than the head.
//! Only new messages (those appended after the last failed scan) are re-scanned
//! immediately; the already-rejected prefix is skipped. The save pointer is
//! reset to 0 when a message is successfully consumed (BEAM semantics: each
//! successful receive restarts from the head of whatever remains).
//!
//! OTP references: `erts/emulator/beam/erl_proc_sig_queue.h` --
//! `erts_msgq_set_save_first` / `_next` / `_end`, `unlink_msg_set_save_first`;
//! `erts/emulator/beam/emu/msg_instrs.tab` -- `loop_rec`, `remove_message`,
//! `loop_rec_end`, `timeout` dispatch sites.
//!
//! # Scope doc
//!
//! `docs/crates/dreamvm-mailbox.md`.
//!
//! # Layer
//!
//! Layer 5. Depends on `dreamvm-term` (layer 4). No async, no I/O.
//! Per ADR 0002 (sans-io).

use std::collections::VecDeque;

use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// The action a [`Mailbox::sweep`] predicate requests for one message.
///
/// A sweep is a synchronous, self-mailbox pass: the running process walks its
/// OWN mailbox in receive (FIFO) order and decides, per message, one of three
/// fates. This is the primitive behind a caller-side `receive Pat -> ... after 0`
/// drain -- the only mailbox-rewrite shape OTP ever performs (OTP never mutates
/// another process's mailbox cross-process). Two consumers motivate it:
///
/// - `pg`'s `demonitor/2` flush: drop stale `{'DOWN', ...}` messages
///   ([`SweepAction::Remove`]).
/// - `inet`'s `controlling_process/2` ownership handoff: re-send buffered
///   `{tcp, ...}` / `{udp, ...}` data to the new controlling process
///   ([`SweepAction::Forward`]).
///
/// The action is generic over the forward target type `F` so that this crate
/// (layer 5, below `dreamvm-process`) never has to name a pid type. The
/// `dreamvm-process` wrapper instantiates `F` as `erly_symbols::Pid` and routes
/// each forward through `ProcessTable::send`, inheriting the C4 off-heap detach
/// and cross-scheduler routing rather than hand-rolling the enqueue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepAction<F> {
    /// Leave the message in place. Receive-order relative to other kept
    /// messages is preserved; the receive cursor is undisturbed.
    Keep,
    /// Remove the message from the mailbox and drop it. No term crosses a
    /// process boundary, so no off-heap detach is needed.
    Remove,
    /// Remove the message here and re-send it to `F`. The term crosses into
    /// another process's mailbox, so the caller MUST route it through the
    /// normal send path (which performs the C4 detach). [`Mailbox::sweep`]
    /// only excises it and hands it back tagged with the target.
    Forward(F),
}

/// One non-`Keep` outcome returned by [`Mailbox::sweep`].
///
/// Carries the original queue index (so a positionally-parallel companion
/// queue -- e.g. `dreamvm-process`'s `mailbox_tokens` -- can be kept in
/// lockstep by excising the same indices), the removed [`Term`], and whether
/// it was a [`SweepAction::Remove`] (term dropped) or [`SweepAction::Forward`]
/// (term to be re-sent to the carried target).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepRemoval<F> {
    /// The message's index in the mailbox queue at the time of the sweep, in
    /// receive (arrival) order. Removals are returned in ascending index
    /// order, so a companion queue can be excised back-to-front without index
    /// invalidation.
    pub index: usize,
    /// The removed message term.
    pub term: Term,
    /// The fate the predicate chose: `Remove` (drop) or `Forward(target)`.
    /// `Keep` never appears here -- kept messages stay in the mailbox.
    pub action: SweepAction<F>,
}

/// The outcome of a [`Mailbox::try_receive`] call.
///
/// The caller (the interpreter dispatch loop or a future `dreamvm-process`
/// receive helper) inspects this to decide whether to continue running the
/// process or to deschedule it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecvResult {
    /// A matching message was found and removed from the mailbox.
    ///
    /// The matched [`Term`] is returned by value; the caller binds it to
    /// the receive pattern variable without a second lookup or side channel.
    ///
    /// The process should continue executing at the instruction immediately
    /// after the `receive` expression.
    Consumed(Term),
    /// No message in the mailbox matched the predicate.
    ///
    /// The process should be suspended (descheduled) until a new message
    /// arrives. Suspension and wakeup are the caller's responsibility;
    /// this crate is sans-io.
    Suspend,
}

/// Per-process untyped FIFO mailbox with BEAM-equivalent selective receive.
///
/// Messages are [`Term`] values stored in arrival order. The public API
/// covers the two BEAM-facing operations:
///
/// - [`Mailbox::push`] -- enqueue a new message at the tail.
/// - [`Mailbox::try_receive`] -- scan from the save pointer; remove and
///   return the first matching message; advance the save pointer on miss.
///
/// # Thread safety
///
/// `Mailbox` is single-threaded. Cross-process delivery (including
/// multi-producer enqueue under concurrency) is handled by `dreamvm-process`
/// (B1), which will wrap the mailbox appropriately. At v0.2 `Mailbox` is
/// used single-threaded by the interpreter.
///
/// # Example
///
/// ```rust
/// use dreamvm_mailbox::{Mailbox, RecvResult};
/// use dreamvm_term::{ReprView, Term};
///
/// let mut mb = Mailbox::new();
/// mb.push(Term::int(1));
/// mb.push(Term::int(2));
/// mb.push(Term::int(3));
///
/// // Selective receive: only integers >= 2.
/// let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n >= 2));
/// assert_eq!(result, RecvResult::Consumed(Term::int(2)));
/// assert_eq!(mb.len(), 2); // 1 and 3 remain
/// ```
pub struct Mailbox {
    /// Messages in arrival order.
    queue: VecDeque<Term>,
    /// Save pointer: the index in `queue` at which the next scan should begin.
    ///
    /// BEAM's `m_buf` optimisation. After a failed scan the save pointer
    /// advances to `queue.len()` (end of queue at scan time). New messages
    /// appended via `push` appear beyond the old end; on re-entry the scan
    /// picks up from `save_ptr` and sees only the new messages.
    ///
    /// Invariant: `save_ptr <= queue.len()`.
    save_ptr: usize,
}

impl Mailbox {
    /// Construct an empty mailbox.
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            save_ptr: 0,
        }
    }

    /// Enqueue a message at the tail of the mailbox.
    ///
    /// O(1) amortised. Does not affect the save pointer; the newly appended
    /// message will be seen by the next [`Mailbox::try_receive`] scan if the
    /// save pointer is at or before the position of the new message.
    pub fn push(&mut self, msg: Term) {
        self.queue.push_back(msg);
    }

    /// Number of messages currently in the mailbox.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Returns `true` if the mailbox has no messages.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Returns the current save-pointer position.
    ///
    /// This is the queue index at which the next scan will begin. A value
    /// of 0 means the full queue will be scanned; a value equal to `len()`
    /// means only messages appended after the last failed scan will be seen.
    ///
    /// Primarily useful for testing and diagnostics; callers should not rely
    /// on the exact numeric value for correctness (it is an implementation
    /// detail of the save-pointer optimisation).
    pub fn save_ptr(&self) -> usize {
        self.save_ptr
    }

    /// Selective-receive scan with BEAM save-pointer semantics.
    ///
    /// Scans the queue in arrival order starting from the save pointer.
    /// Returns the first message for which `matcher` returns `true`,
    /// removes it from the queue, resets the save pointer to 0, and
    /// returns [`RecvResult::Consumed`].
    ///
    /// If no message matches, the save pointer is advanced to the current
    /// end of the queue (so the next scan sees only messages appended after
    /// this call) and [`RecvResult::Suspend`] is returned.
    ///
    /// # BEAM semantics
    ///
    /// This mirrors BEAM's `receive` expression scan:
    ///
    /// 1. Scan from save pointer toward the tail.
    /// 2. On match: remove the message, reset save pointer to 0, continue.
    /// 3. On no match: advance save pointer to end, deschedule the process.
    ///
    /// # Parameters
    ///
    /// - `matcher`: called for each candidate message in scan order.
    ///   Must be pure with respect to the mailbox -- it must not modify
    ///   the mailbox during the scan.
    ///
    /// # Example
    ///
    /// ```rust
    /// use dreamvm_mailbox::{Mailbox, RecvResult};
    /// use dreamvm_term::{ReprView, Term};
    ///
    /// let mut mb = Mailbox::new();
    /// mb.push(Term::int(1));
    /// mb.push(Term::int(2));
    ///
    /// let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 2));
    /// assert_eq!(result, RecvResult::Consumed(Term::int(2)));
    /// assert_eq!(mb.len(), 1); // only 1 remains
    /// ```
    pub fn try_receive<F>(&mut self, matcher: F) -> RecvResult
    where
        F: Fn(&Term) -> bool,
    {
        // Search from save_ptr toward the tail.
        let start = self.save_ptr;
        for i in start..self.queue.len() {
            if matcher(&self.queue[i]) {
                // Remove the matched message, preserving order of the rest.
                let term = self.queue.remove(i).expect("index is in-bounds");
                // Reset the save pointer: BEAM rescans from the head after
                // each successful receive.
                self.save_ptr = 0;
                return RecvResult::Consumed(term);
            }
        }
        // No match found. Advance save pointer to the current end so the
        // next scan skips already-rejected messages.
        //
        // BEAM advances the save pointer one message at a time via
        // `erts_msgq_set_save_next` on each `loop_rec_end` dispatch
        // (msg_instrs.tab:259). DREAM jumps directly to the end because
        // the scan is single-threaded `&mut self` -- no new messages can
        // arrive mid-scan -- so the terminal state is identical: save
        // pointer at the end of the queue when the process suspends.
        self.save_ptr = self.queue.len();
        RecvResult::Suspend
    }

    /// Peek at the message at the current save-pointer position.
    ///
    /// Returns `Some(&term)` if there is a message at the save pointer, or
    /// `None` if the save pointer is at or past the end of the queue.
    ///
    /// Used by `loop_rec` to load the current candidate message into a
    /// register without removing it from the mailbox.
    ///
    /// OTP reference: `msg_instrs.tab` `loop_rec/2` -- the message is
    /// loaded into a register but not yet consumed.
    pub fn peek_current(&self) -> Option<&Term> {
        self.queue.get(self.save_ptr)
    }

    /// Advance the save pointer by one past the current message.
    ///
    /// Called by `loop_rec_end` when the current message did not match any
    /// pattern clause. The save pointer advances so the next `loop_rec` call
    /// sees the next message in the queue.
    ///
    /// Clamped at `queue.len()` so it never goes out of bounds.
    ///
    /// OTP reference: `msg_instrs.tab` `loop_rec_end/1` --
    /// `erts_msgq_set_save_next`.
    pub fn advance_save(&mut self) {
        if self.save_ptr < self.queue.len() {
            self.save_ptr += 1;
        }
    }

    /// Remove the message at the current save-pointer position.
    ///
    /// Used by `remove_message` after a successful pattern match. Removes the
    /// message that was peeked by the preceding `loop_rec`, then resets the
    /// save pointer to 0 (BEAM semantics: restart from the head for the next
    /// receive).
    ///
    /// No-op if the save pointer is out of range (defensive; should not occur
    /// in correct Erlang bytecode).
    ///
    /// OTP reference: `msg_instrs.tab` `remove_message/0` --
    /// `erts_msgq_unlink_msg` then `erts_msgq_set_save_first`.
    pub fn consume_current(&mut self) {
        if self.save_ptr < self.queue.len() {
            self.queue.remove(self.save_ptr);
            self.save_ptr = 0;
        }
    }

    /// Reset the save pointer to the head of the queue.
    ///
    /// Called when a `receive` times out. After a timeout the next receive
    /// must rescan the whole queue from the front, so any messages that
    /// arrived before the timeout (and were skipped during the timed-out
    /// scan) are reconsidered. Without this reset the save pointer would
    /// remain at the queue tail and a subsequent receive would miss every
    /// pre-timeout message.
    ///
    /// OTP reference: `msg_instrs.tab` `timeout()` and `TIMEOUT_VALUE()` --
    /// both call `erts_msgq_set_save_first(c_p)` before any message is
    /// consumed.
    pub fn reset_save(&mut self) {
        self.save_ptr = 0;
    }

    /// Borrowing iterator over the queued messages in arrival order.
    ///
    /// Does NOT consume the messages, clone them, or touch the save pointer.
    /// Intended for read-only accounting that must not allocate -- chiefly the
    /// scheduler's `max_heap_size` fold, which sums each on-heap message's
    /// `Term::heap_word_size` (OTP `erl_gc.c:616-625` walks the message queue
    /// the same way, summing `erts_msg_attached_data_size` per message).
    pub fn iter(&self) -> impl Iterator<Item = &Term> {
        self.queue.iter()
    }

    /// Return a snapshot of all messages in the mailbox (arrival order).
    ///
    /// Does NOT consume the messages or advance the save pointer. Intended
    /// for `process_info(Pid, messages)` which must report the current queue
    /// contents without disturbing the receive state.
    ///
    /// OTP citation: `erl_bif_info.c` `process_info_2` key `messages` --
    /// returns the mailbox contents without affecting the process's receive
    /// state.
    pub fn peek_all(&self) -> Vec<Term> {
        // C4 flip: under the copying collector a cons `clone` is a word copy
        // (shares the process's region cells), so a plain `cloned()` would return
        // terms that DANGLE once the owning process's heap is reclaimed -- and
        // `peek_all`'s callers (introspection, tests reading a parked process's
        // mailbox) hold the result past that point. Detach into the
        // heap-independent off-heap `Box`-RAII form so the returned terms are
        // genuinely owned and outlive the process (the same escape discipline as
        // an exit reason / return value, design section 3). Flip-OFF `clone` is
        // already an independent deep copy, so this is `clone` there.
        #[cfg(feature = "unsafe-arena")]
        {
            self.queue
                .iter()
                .map(|t| t.copy_into(&mut dreamvm_term::Arena::off_heap()))
                .collect()
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            self.queue.iter().cloned().collect()
        }
    }

    /// Iterate the queued messages as in-place-rewritable `&mut Term` slots.
    ///
    /// The on-heap message queue is a GC root (OTP `setup_rootset`,
    /// `erl_gc.c:2585`): a term reachable only from the mailbox must survive a
    /// collection. The collector reaches each message as a `&mut Term` slot so
    /// the copying scan (C4 S2/S3) can rewrite the slot's relocated pointer in
    /// place. The current structural collector only reads through these slots;
    /// the mutability is the seam the later Cheney scan needs.
    pub fn roots_mut(&mut self) -> impl Iterator<Item = &mut Term> {
        self.queue.iter_mut()
    }

    /// Drain all messages from the mailbox, consuming it.
    ///
    /// Returns the messages in arrival order. The save pointer is discarded.
    /// Intended for process teardown; not a BEAM-observable operation.
    pub fn drain(self) -> impl Iterator<Item = Term> {
        self.queue.into_iter()
    }

    /// Synchronous self-mailbox sweep in receive (FIFO) order.
    ///
    /// Walks every message in arrival order and asks `decide` for one of three
    /// fates ([`SweepAction`]):
    ///
    /// - [`SweepAction::Keep`]: the message stays in the mailbox. Kept messages
    ///   retain their relative arrival order -- the same order a real
    ///   `receive Pat -> ... after 0` would leave them in -- so the receive
    ///   cursor it presents to the next `try_receive` is undisturbed.
    /// - [`SweepAction::Remove`]: the message is excised and returned, for the
    ///   caller to drop (the `pg` flush case).
    /// - [`SweepAction::Forward(target)`]: the message is excised and returned
    ///   tagged with `target`, for the caller to re-send (the `inet`
    ///   ownership-handoff case). This crate does NOT send -- it cannot reach a
    ///   process table, and the forwarded term must cross a process boundary
    ///   with a C4 off-heap detach that only the send path performs. The
    ///   `dreamvm-process` wrapper owns that step.
    ///
    /// Returns every non-`Keep` message as a [`SweepRemoval`] in ascending
    /// original-index order, so a positionally-parallel companion queue (the
    /// process's `mailbox_tokens`) can be kept in lockstep by excising the same
    /// indices back-to-front. The save pointer is reset to the head, because
    /// the sweep is a full-queue pass that rewrites the queue contents: the
    /// next receive must rescan from the front (the same reset
    /// [`Mailbox::reset_save`] applies after a timeout).
    ///
    /// # Why a full rebuild rather than in-place `remove`
    ///
    /// `VecDeque::remove` is O(n) per call, so removing k messages in a scan
    /// degrades to O(n*k). Building the kept queue in one pass is O(n) and, more
    /// importantly, makes the "keep relative order" guarantee structural rather
    /// than dependent on index-shift bookkeeping during mutation. This mirrors
    /// `dreamvm-process`'s existing `flush_down_message`, which drains and
    /// rebuilds for exactly the same lockstep reason.
    ///
    /// # OTP reference
    ///
    /// OTP implements both consumers as caller-side selective receives:
    /// `pg`'s `demonitor` flush (`lib/kernel/src/pg.erl`) and `inet`'s
    /// `controlling_process/2` buffer drain (`lib/kernel/src/inet.erl`,
    /// `tcp_sync_input`/`udp_sync_input`). Neither rewrites another process's
    /// mailbox; both `receive ... after 0` over their own. This primitive is
    /// the in-VM form of that idiom.
    pub fn sweep<F, D>(&mut self, mut decide: D) -> Vec<SweepRemoval<F>>
    where
        D: FnMut(&Term) -> SweepAction<F>,
    {
        let old = std::mem::take(&mut self.queue);
        let mut removed = Vec::new();
        // `kept` reuses one fresh allocation; in the common all-Keep case it
        // ends up holding every message and `removed` stays empty.
        let mut kept = VecDeque::with_capacity(old.len());
        for (index, term) in old.into_iter().enumerate() {
            match decide(&term) {
                SweepAction::Keep => kept.push_back(term),
                action => removed.push(SweepRemoval {
                    index,
                    term,
                    action,
                }),
            }
        }
        self.queue = kept;
        // A full-queue rewrite invalidates any in-flight save pointer; the next
        // receive rescans from the head, matching post-timeout `reset_save`.
        self.save_ptr = 0;
        removed
    }
}

impl Default for Mailbox {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_term::ReprView;

    use super::*;

    /// Convenience: construct an integer Term.
    fn int(n: i64) -> Term {
        Term::int(n)
    }

    /// Convenience: always-true matcher.
    fn any(_: &Term) -> bool {
        true
    }

    // -----------------------------------------------------------------------
    // Empty mailbox
    // -----------------------------------------------------------------------

    #[test]
    fn empty_mailbox_try_receive_returns_suspend() {
        let mut mb = Mailbox::new();
        let result = mb.try_receive(any);
        assert_eq!(
            result,
            RecvResult::Suspend,
            "empty mailbox must return Suspend"
        );
        assert!(mb.is_empty(), "mailbox must still be empty after no-match");
    }

    #[test]
    fn empty_mailbox_save_ptr_is_zero() {
        let mb = Mailbox::new();
        assert_eq!(mb.save_ptr(), 0);
    }

    // -----------------------------------------------------------------------
    // Single message -- consume path
    // -----------------------------------------------------------------------

    #[test]
    fn single_message_with_always_true_matcher_is_consumed() {
        let mut mb = Mailbox::new();
        mb.push(int(42));

        let result = mb.try_receive(any);
        assert_eq!(result, RecvResult::Consumed(int(42)));
        assert!(
            mb.is_empty(),
            "mailbox must be empty after consuming sole message"
        );
        assert_eq!(mb.save_ptr(), 0, "save pointer resets to 0 after consume");
    }

    #[test]
    fn single_message_with_non_matching_predicate_returns_suspend() {
        let mut mb = Mailbox::new();
        mb.push(int(1));

        let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 999));
        assert_eq!(result, RecvResult::Suspend);
        assert_eq!(mb.len(), 1, "non-matching message must remain");
    }

    // -----------------------------------------------------------------------
    // FIFO ordering
    // -----------------------------------------------------------------------

    #[test]
    fn fifo_ordering_always_true_matcher_returns_messages_in_arrival_order() {
        let mut mb = Mailbox::new();
        mb.push(int(10));
        mb.push(int(20));
        mb.push(int(30));

        // First receive: should return 10.
        let result = mb.try_receive(any);
        assert_eq!(result, RecvResult::Consumed(int(10)));
        assert_eq!(mb.len(), 2, "two messages remain after first consume");

        // Second receive: should return 20.
        let result = mb.try_receive(any);
        assert_eq!(result, RecvResult::Consumed(int(20)));
        assert_eq!(mb.len(), 1, "one message remains after second consume");

        // Third receive: should return 30.
        let result = mb.try_receive(any);
        assert_eq!(result, RecvResult::Consumed(int(30)));
        assert!(mb.is_empty(), "mailbox empty after consuming all messages");
    }

    // -----------------------------------------------------------------------
    // Selective receive -- basic
    // -----------------------------------------------------------------------

    #[test]
    fn selective_receive_skips_non_matching_and_returns_first_match() {
        // Queue: 1, 2, 3. Matcher: only even numbers.
        // First try_receive should return 2; 1 and 3 remain.
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));
        mb.push(int(3));

        let is_even = |t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 == 0);

        let result = mb.try_receive(is_even);
        assert_eq!(result, RecvResult::Consumed(int(2)));
        assert_eq!(mb.len(), 2, "1 and 3 must remain after consuming 2");

        // Second try_receive with same predicate: no even numbers remain.
        let result = mb.try_receive(is_even);
        assert_eq!(
            result,
            RecvResult::Suspend,
            "no even numbers in [1, 3]; must Suspend"
        );
    }

    // -----------------------------------------------------------------------
    // Non-matching scan preserves order
    // -----------------------------------------------------------------------

    #[test]
    fn non_matching_scan_preserves_queue_order_of_remaining_messages() {
        // Queue: 1, 2, 3, 4. Matcher: n >= 3. First match is 3.
        // Remaining queue after first consume must be [1, 2, 4] in that order.
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));
        mb.push(int(3));
        mb.push(int(4));

        let ge3 = |t: &Term| matches!(t.view(), ReprView::Int(n) if n >= 3);

        let result = mb.try_receive(ge3);
        assert_eq!(result, RecvResult::Consumed(int(3)));
        assert_eq!(mb.len(), 3, "three messages remain: 1, 2, 4");

        // Verify order: drain remaining and check.
        let remaining: Vec<i64> = mb
            .drain()
            .map(|t| match t.view() {
                ReprView::Int(n) => n,
                _ => panic!("unexpected variant"),
            })
            .collect();
        assert_eq!(
            remaining,
            vec![1, 2, 4],
            "remaining messages must be [1, 2, 4] in arrival order"
        );
    }

    // -----------------------------------------------------------------------
    // Save-pointer optimisation
    // -----------------------------------------------------------------------

    #[test]
    fn save_ptr_advances_to_end_on_failed_scan() {
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));

        let never = |_: &Term| false;
        mb.try_receive(never);

        assert_eq!(
            mb.save_ptr(),
            2,
            "save pointer must advance to queue.len() == 2 after failed scan"
        );
    }

    #[test]
    fn save_ptr_resets_to_zero_after_successful_consume() {
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));

        // First: fail the scan to advance the save pointer.
        mb.try_receive(|_| false);
        assert_eq!(mb.save_ptr(), 2);

        // Push a new message (now at index 2).
        mb.push(int(3));

        // Successful receive of 3 (the only one the scan sees from save_ptr=2).
        let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 3));
        assert_eq!(result, RecvResult::Consumed(int(3)));
        assert_eq!(
            mb.save_ptr(),
            0,
            "save pointer resets to 0 after successful consume"
        );
    }

    #[test]
    fn save_ptr_skips_already_rejected_messages_on_rescan() {
        // Queue: [1, 2]. Fail scan (save_ptr advances to 2).
        // Push 3. Re-scan from save_ptr=2, only 3 is visible.
        // Predicate matches 3. Queue becomes [1, 2] (save_ptr=0).
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));

        mb.try_receive(|_| false); // save_ptr = 2
        assert_eq!(mb.save_ptr(), 2);

        mb.push(int(3));

        // Scan from save_ptr=2. Message at index 2 is int(3) which matches.
        let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 3));
        assert_eq!(result, RecvResult::Consumed(int(3)));
        assert_eq!(mb.len(), 2);
        assert_eq!(mb.save_ptr(), 0);

        // Remaining: [1, 2] in arrival order.
        let remaining: Vec<i64> = mb
            .drain()
            .map(|t| match t.view() {
                ReprView::Int(n) => n,
                _ => panic!("unexpected variant"),
            })
            .collect();
        assert_eq!(remaining, vec![1, 2]);
    }

    // -----------------------------------------------------------------------
    // Timeout reset -- reset_save rescans from the head
    // -----------------------------------------------------------------------

    #[test]
    fn reset_save_after_timeout_rescans_skipped_messages() {
        // BEAM semantics: a receive that times out resets the save pointer to
        // the head (erts_msgq_set_save_first). A subsequent receive must then
        // reconsider messages that were skipped during the timed-out scan.
        //
        // Queue: [1, 2]. A failed scan (the timed-out receive) advances the
        // save pointer to 2. Without reset_save, a second receive starts at
        // index 2 and never sees 1 or 2 -- BEAM-compat divergence. After
        // reset_save the second receive matches 1 from the head.
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));

        // Timed-out scan: nothing matched, save pointer advanced to the tail.
        let timed_out = mb.try_receive(|_| false);
        assert_eq!(timed_out, RecvResult::Suspend);
        assert_eq!(
            mb.save_ptr(),
            2,
            "failed scan advances save pointer to tail"
        );

        // Timeout fires: rescan from the head on the next receive.
        mb.reset_save();
        assert_eq!(
            mb.save_ptr(),
            0,
            "reset_save returns the save pointer to the head"
        );

        // The next receive now sees the pre-timeout messages again.
        let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 1));
        assert_eq!(
            result,
            RecvResult::Consumed(int(1)),
            "after timeout reset the receive must reconsider pre-timeout messages"
        );
        assert_eq!(mb.len(), 1, "only the matched message is removed");
    }

    // -----------------------------------------------------------------------
    // Multiple try_receive calls -- mixed matching and non-matching
    // -----------------------------------------------------------------------

    #[test]
    fn multiple_selective_receives_interleaved_with_pushes() {
        // Scenario: push 1, 3, 5, 7. Receive all odd numbers in a loop.
        // Then push 2 and receive it.
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(3));
        mb.push(int(5));
        mb.push(int(7));

        let is_odd = |t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 != 0);

        // Drain all four odd numbers in FIFO order.
        for expected in [1i64, 3, 5, 7] {
            let result = mb.try_receive(is_odd);
            assert_eq!(
                result,
                RecvResult::Consumed(int(expected)),
                "expected to consume {expected}"
            );
        }
        assert!(mb.is_empty());

        // Push an even number and receive it.
        mb.push(int(2));
        let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n % 2 == 0));
        assert_eq!(result, RecvResult::Consumed(int(2)));
        assert!(mb.is_empty());
    }

    #[test]
    fn selective_receive_second_call_returns_none_when_no_more_matches() {
        // Queue: [1, 2, 3]. Even-only matcher.
        // First call consumes 2. Second call finds no match.
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));
        mb.push(int(3));

        let is_even = |t: &Term| matches!(t.view(), ReprView::Int(n) if n % 2 == 0);

        mb.try_receive(is_even); // consumes 2
        let second = mb.try_receive(is_even);
        assert_eq!(second, RecvResult::Suspend, "no even numbers in [1, 3]");
    }

    // -----------------------------------------------------------------------
    // len / is_empty / default
    // -----------------------------------------------------------------------

    #[test]
    fn len_and_is_empty_track_queue_size() {
        let mut mb = Mailbox::new();
        assert_eq!(mb.len(), 0);
        assert!(mb.is_empty());

        mb.push(int(1));
        assert_eq!(mb.len(), 1);
        assert!(!mb.is_empty());

        mb.push(int(2));
        assert_eq!(mb.len(), 2);

        mb.try_receive(any);
        assert_eq!(mb.len(), 1);
    }

    #[test]
    fn default_produces_empty_mailbox() {
        let mb = Mailbox::default();
        assert!(mb.is_empty());
        assert_eq!(mb.save_ptr(), 0);
    }

    // -----------------------------------------------------------------------
    // iter(): borrowing read-only accounting accessor (M1)
    // -----------------------------------------------------------------------

    #[test]
    fn iter_yields_messages_in_arrival_order_without_consuming() {
        let mut mb = Mailbox::new();
        mb.push(int(10));
        mb.push(int(20));
        mb.push(int(30));

        let seen: Vec<i64> = mb
            .iter()
            .map(|t| match t.view() {
                ReprView::Int(n) => n,
                _ => panic!("unexpected variant"),
            })
            .collect();
        assert_eq!(seen, vec![10, 20, 30], "iter() preserves arrival order");
        // iter() is non-consuming and does not touch the save pointer.
        assert_eq!(mb.len(), 3, "iter() must not consume messages");
        assert_eq!(mb.save_ptr(), 0, "iter() must not move the save pointer");
    }

    #[test]
    fn iter_word_size_sum_grows_with_message_structure() {
        // The M1 max_heap_size fold sums Term::heap_word_size over iter().
        // A mailbox of larger terms must sum to more words than one of
        // immediates -- this is exactly the undercount the placeholder hid.
        let mut small = Mailbox::new();
        small.push(int(1));
        small.push(int(2));
        let small_words: u64 = small.iter().map(|t| t.heap_word_size()).sum();

        let mut big = Mailbox::new();
        big.push(Term::tuple(vec![int(1), int(2), int(3), int(4)]));
        big.push(Term::tuple(vec![int(5), int(6), int(7), int(8)]));
        let big_words: u64 = big.iter().map(|t| t.heap_word_size()).sum();

        assert_eq!(small.len(), big.len(), "same message count");
        assert!(
            big_words > small_words,
            "word-size fold must weight larger terms more ({big_words} > {small_words}); \
             the old len()-based placeholder counted both as 2 words"
        );
    }

    // -----------------------------------------------------------------------
    // sweep(): synchronous self-mailbox pass (Keep / Remove / Forward)
    // -----------------------------------------------------------------------

    /// A pid-shaped stand-in for the forward target. `sweep` is generic over
    /// the target type and never inspects it, so a plain integer is a faithful
    /// (and dependency-free) `F` for the mailbox-level tests. `dreamvm-process`
    /// exercises the real `erly_symbols::Pid` forward path.
    type FakePid = u32;

    /// Drain a mailbox to a Vec of its integer payloads (arrival order).
    fn ints(mb: Mailbox) -> Vec<i64> {
        mb.drain()
            .map(|t| match t.view() {
                ReprView::Int(n) => n,
                _ => panic!("unexpected variant"),
            })
            .collect()
    }

    /// Read an integer payload out of a Term.
    fn as_int(t: &Term) -> i64 {
        match t.view() {
            ReprView::Int(n) => n,
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn sweep_empty_mailbox_is_a_noop() {
        let mut mb = Mailbox::new();
        let removed = mb.sweep(|_| -> SweepAction<FakePid> { SweepAction::Remove });
        assert!(removed.is_empty(), "empty mailbox yields no removals");
        assert!(mb.is_empty(), "mailbox stays empty");
        assert_eq!(mb.save_ptr(), 0);
    }

    #[test]
    fn sweep_all_keep_leaves_mailbox_and_order_untouched() {
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));
        mb.push(int(3));

        let removed = mb.sweep(|_| -> SweepAction<FakePid> { SweepAction::Keep });

        assert!(removed.is_empty(), "all-Keep removes nothing");
        assert_eq!(mb.len(), 3, "every message stays in the mailbox");
        assert_eq!(
            ints(mb),
            vec![1, 2, 3],
            "all-Keep preserves arrival order exactly"
        );
    }

    #[test]
    fn sweep_remove_excises_only_matched_and_preserves_kept_order() {
        // Queue [1, 2, 3, 4, 5]. Remove the even ones; keep the odds.
        let mut mb = Mailbox::new();
        for n in 1..=5 {
            mb.push(int(n));
        }

        let removed = mb.sweep(|t| -> SweepAction<FakePid> {
            if as_int(t) % 2 == 0 {
                SweepAction::Remove
            } else {
                SweepAction::Keep
            }
        });

        // Removed: 2 (index 1) and 4 (index 3), in ascending index order.
        let removed_view: Vec<(usize, i64)> = removed
            .iter()
            .map(|r| {
                assert_eq!(r.action, SweepAction::Remove, "only Remove actions here");
                (r.index, as_int(&r.term))
            })
            .collect();
        assert_eq!(
            removed_view,
            vec![(1, 2), (3, 4)],
            "removals carry original index in ascending order"
        );

        // Kept: 1, 3, 5 in their original relative order.
        assert_eq!(
            ints(mb),
            vec![1, 3, 5],
            "kept messages retain arrival order after Remove sweep"
        );
    }

    #[test]
    fn sweep_forward_excises_and_tags_target_leaving_kept_in_place() {
        // Queue [10, 20, 30]. Forward 20 to pid 99; keep the rest.
        let mut mb = Mailbox::new();
        mb.push(int(10));
        mb.push(int(20));
        mb.push(int(30));

        let removed = mb.sweep(|t| {
            if as_int(t) == 20 {
                SweepAction::Forward(99u32)
            } else {
                SweepAction::Keep
            }
        });

        assert_eq!(removed.len(), 1, "exactly one forward");
        assert_eq!(removed[0].index, 1, "20 was at index 1");
        assert_eq!(as_int(&removed[0].term), 20);
        assert_eq!(
            removed[0].action,
            SweepAction::Forward(99),
            "forward carries its target pid for the caller to re-send"
        );

        assert_eq!(
            ints(mb),
            vec![10, 30],
            "forwarded message is excised; the rest keep order"
        );
    }

    #[test]
    fn sweep_interleaved_keep_remove_forward_in_one_pass() {
        // A realistic mix exercising all three actions and asserting both the
        // surviving mailbox order and the removal stream order.
        //
        // Queue: 1 2 3 4 5 6
        //   1 -> Keep      3 -> Forward(7)   5 -> Keep
        //   2 -> Remove    4 -> Keep         6 -> Remove
        let mut mb = Mailbox::new();
        for n in 1..=6 {
            mb.push(int(n));
        }

        let removed = mb.sweep(|t| match as_int(t) {
            2 | 6 => SweepAction::Remove,
            3 => SweepAction::Forward(7u32),
            _ => SweepAction::Keep,
        });

        // Removals in ascending index order: 2@1 (Remove), 3@2 (Forward), 6@5 (Remove).
        let removed_view: Vec<(usize, i64, SweepAction<FakePid>)> = removed
            .into_iter()
            .map(|r| (r.index, as_int(&r.term), r.action))
            .collect();
        assert_eq!(
            removed_view,
            vec![
                (1, 2, SweepAction::Remove),
                (2, 3, SweepAction::Forward(7)),
                (5, 6, SweepAction::Remove),
            ],
            "removal stream is ascending by original index with correct actions"
        );

        // Surviving mailbox keeps 1, 4, 5 in arrival order.
        assert_eq!(
            ints(mb),
            vec![1, 4, 5],
            "kept messages keep their relative receive order across a mixed sweep"
        );
    }

    #[test]
    fn sweep_resets_save_pointer_to_head() {
        // A prior failed scan parks the save pointer at the tail. A sweep is a
        // full-queue rewrite, so it must reset to the head -- the next receive
        // has to reconsider everything that survived from the front.
        let mut mb = Mailbox::new();
        mb.push(int(1));
        mb.push(int(2));
        mb.push(int(3));

        mb.try_receive(|_| false); // save_ptr -> 3 (tail)
        assert_eq!(mb.save_ptr(), 3);

        mb.sweep(|t| -> SweepAction<FakePid> {
            if as_int(t) == 2 {
                SweepAction::Remove
            } else {
                SweepAction::Keep
            }
        });

        assert_eq!(
            mb.save_ptr(),
            0,
            "sweep resets the save pointer so the next receive rescans from head"
        );

        // The surviving head message (1) is now matchable from the front.
        let result = mb.try_receive(|t| as_int(t) == 1);
        assert_eq!(result, RecvResult::Consumed(int(1)));
    }

    #[test]
    fn sweep_then_try_receive_sees_kept_messages_in_receive_order() {
        // End-to-end: after a Remove sweep, the mailbox behaves exactly like a
        // mailbox that had only ever received the kept messages.
        let mut mb = Mailbox::new();
        for n in [1, 2, 3, 4] {
            mb.push(int(n));
        }

        // Drop the evens.
        mb.sweep(|t| -> SweepAction<FakePid> {
            if as_int(t) % 2 == 0 {
                SweepAction::Remove
            } else {
                SweepAction::Keep
            }
        });

        // Receiving "any" must hand back 1 then 3 in order.
        assert_eq!(mb.try_receive(any), RecvResult::Consumed(int(1)));
        assert_eq!(mb.try_receive(any), RecvResult::Consumed(int(3)));
        assert_eq!(
            mb.try_receive(any),
            RecvResult::Suspend,
            "nothing left after the two kept messages"
        );
    }
}
