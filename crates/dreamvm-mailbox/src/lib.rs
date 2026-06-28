//! `dreamvm-mailbox` -- the selective-receive value vocabulary shared by the
//! unified process inbox.
//!
//! # What this crate is
//!
//! A small sans-io layer-5 crate holding the pure value types the BEAM
//! selective-receive machinery exchanges with its caller. The per-process
//! queue itself now lives in `dreamvm-process`'s unified `Inbox` -- one
//! arrival-ordered queue carrying both messages and typed signals
//! (`InboxEntry`). This crate carries only the result/sweep vocabulary that
//! `Inbox` returns, kept here (below `dreamvm-process`) so the types stay
//! pid-agnostic:
//!
//! - [`RecvResult`] -- the outcome of a selective-receive scan
//!   (`Consumed(Term)` on a match, `Suspend` on a miss).
//! - [`SweepAction`] / [`SweepRemoval`] -- the per-message fates of a
//!   self-mailbox sweep (a caller-side `receive Pat -> ... after 0` drain):
//!   `Keep`, `Remove`, `Forward(target)`.
//!
//! # Selective receive (where it lives now)
//!
//! BEAM's `receive` iterates the queue in arrival order: non-matching messages
//! stay in place; only the first matching message is removed; on a miss the
//! process suspends and re-scans from a save pointer (not the head) when a new
//! message arrives. That scan -- and the save pointer -- now live in
//! `dreamvm-process`'s `Inbox`, which skips interleaved signal entries so the
//! scan sees a pure-message view in arrival order. A miss yields
//! [`RecvResult::Suspend`]; suspension/wakeup is the caller's responsibility
//! (`dreamvm-process` / `dreamvm-sched`).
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

use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// The action an `Inbox` sweep predicate requests for one message.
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
    /// normal send path (which performs the C4 detach). The `Inbox` sweep
    /// only excises it and hands it back tagged with the target.
    Forward(F),
}

/// One non-`Keep` outcome returned by the `Inbox` sweep.
///
/// Carries the original queue index (in receive order, so the unified
/// `Inbox` can excise the matching message entry at that position), the
/// removed [`Term`], and whether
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

/// The outcome of an `Inbox::try_receive` call.
///
/// The caller (the interpreter dispatch loop, via `dreamvm-process`'s `Inbox`)
/// inspects this to decide whether to continue running the process or to
/// deschedule it.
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
