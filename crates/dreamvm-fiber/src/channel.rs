//! The ambient per-poll fiber channel (the resume protocol's transport).
//!
//! Mirrors the shipped per-poll ambient-arena mechanism (`#47`:
//! `set_current_arena` before the poll, cleared after): the POLLER -- which
//! holds `&mut Process` -- installs this thread-local channel around each
//! poll of a fiber-carrying trap; the fiber's suspend verbs, running INSIDE
//! that poll on the coroutine stack, read their completion payload from it
//! and write their park DESIRE to it. The future itself never touches the
//! `Process`; the poller applies the desire to process state after a
//! `Pending` poll (ADR 0031 mailbox-await, timer arm, ...), exactly as A5's
//! scheduler-side resolution already works.
//!
//! Plain `thread_local` + `RefCell`: fibers poll at slot cadence, so there
//! is no perf case for raw pointers here, and the slot is empty except
//! inside a fiber poll on the owning scheduler thread.

use std::cell::RefCell;

use dreamvm_term::{OffHeapTerm, Pid, Ref, Term};

/// What the parked verb's completion delivers INTO a resume: the payload the
/// scheduler resolved on the fiber's behalf while it was parked.
#[derive(Debug)]
pub enum Resume {
    /// First poll: no verb is parked; the body (or its next segment) just runs.
    Start,
    /// A mailbox await resolved: the message the scheduler's slot-entry
    /// `take_matching` removed from the inbox (ADR 0031), already detached
    /// (the fiber tier spawns with `message_queue_data = off_heap`).
    Message(Term),
    /// A deadline-bearing await expired with no match.
    TimedOut,
    /// A timer (`sleep`) fired.
    TimerFired,
    /// A non-value VM effect (`send`) completed: the fiber resumes and
    /// continues (the effect-surface counterpart of `Message`, carrying no
    /// payload). The effect took place scheduler-side while the fiber was
    /// parked one slot -- the honest first-cut latency of routing effects
    /// through the ambient channel rather than a captured ingress sender.
    EffectDone,
    /// A `self_pid` query resolved: the fiber's own pid, which the poller knows
    /// (it polls by pid). Cached on the `Fiber` after the first query.
    SelfPid(Pid),
    /// A `call` failed before a reply arrived: the server was not monitorable
    /// (`noproc`) or died mid-call (a `DOWN` reason). The verb maps this to
    /// `CallError`.
    CallFailed(Term),
    /// A `multi_call` scatter/gather finished: the poller accumulated every
    /// reply and failure over the shared deadline (`gen_server:multi_call`
    /// shape). `replies` carries each answering server + its bare reply term
    /// (the verb decodes `R::Reply`); `failed` carries the servers that were
    /// unmonitorable, died, or did not answer in time.
    MultiCallDone {
        /// `(server, detached bare reply term)` per answered call, in arrival
        /// order. The reply is carried as an [`OffHeapTerm`] so its backing
        /// survives the multi-slot gather AND the resume hand-off -- the verb
        /// decodes `R::Reply` from it while it still owns it.
        replies: Vec<(Pid, OffHeapTerm)>,
        /// Servers with no usable reply (noproc / `DOWN` / deadline).
        failed: Vec<Pid>,
    },
}

/// What a suspending verb asks the POLLER to arm before parking: the park
/// desire, applied to `Process` state by the code that holds `&mut Process`.
///
/// Two mailbox forms, resolved by DIFFERENT shipped seams (ADR 0033, the D3
/// mailbox adjudication):
///
/// - [`MailboxAny`](Self::MailboxAny) -- the plain `receive Msg -> Msg end`:
///   take the HEAD of the queue regardless of shape. Resolved scheduler-side
///   by `Inbox::try_receive` (head-of-queue FIFO), delivering the BARE term.
///   A5's `mailbox_await` is ref-SELECTIVE by construction and cannot express
///   this, so this is a distinct take-first resolution arm beside it.
/// - [`MailboxRefs`](Self::MailboxRefs) -- `recv_refs` / the gen_call reply
///   await: take the first message carrying one of `refs` at the fixed OTP
///   reply position. Maps 1:1 onto the A5 `MailboxAwait` machinery
///   (`take_matching`); the `{ok, Msg}` A5 wrap is unwrapped at the fiber
///   boundary so the verb delivers the bare reply.
#[derive(Debug)]
pub enum Desire {
    /// Park on the mailbox until ANY message arrives (head of queue).
    MailboxAny {
        /// Relative timeout in monotonic milliseconds, or `None` for an
        /// `infinity` `recv`. `Some(ms)` is a `recv_for` resolving to
        /// [`Resume::TimedOut`].
        deadline_ms: Option<u64>,
    },
    /// Park until a message carrying one of `refs` at the fixed reply position
    /// arrives (`recv_refs`, the gen_call reply await). `deadline_ms` is a
    /// relative timeout resolving to [`Resume::TimedOut`].
    MailboxRefs {
        /// The watched refs, by equality at the fixed OTP reply positions.
        refs: Vec<Ref>,
        /// Relative timeout in monotonic milliseconds, or `None` for `infinity`.
        deadline_ms: Option<u64>,
    },
    /// Park until the timer fires (`sleep`).
    SleepMs(u64),
    /// `self_pid`: ask the poller (which knows the pid it polls by) for this
    /// fiber's own pid. Resolves to [`Resume::SelfPid`] on the next poll.
    SelfPid,
    /// `pg_monitor` setup: arm the process's PG kernel-mask bit so subsequent
    /// `{Ref, join|leave, Group, Pids}` deltas classify as
    /// `Delivery::PgJoin`/`PgLeave` (the C7 mask-gated classify). Resolves to
    /// [`Resume::EffectDone`]; the `{subscribe, ..}` gen_call rides a separate
    /// [`GenCall`](Self::GenCall) after it (so deltas from subscription onward
    /// are already recognised).
    ArmPgMask,
    /// `send`: hand a fire-and-forget message out. The poller resolves `dest`
    /// (a pid term or a locally-registered-name atom) and delivers `msg` under
    /// its `&mut Scheduler`, then resumes with [`Resume::EffectDone`]. Both
    /// terms are already encoded by the verb.
    Send {
        /// The destination: a pid term or a registered-name atom term.
        dest: Term,
        /// The already-encoded message term.
        msg: Term,
    },
    /// `call`: the gen_call client wire-out + reply await, resolved
    /// scheduler-side. The poller mints a monitor ref, monitors `server`, sends
    /// the `{'$gen_call', {self, Mref}, req}` envelope (OTP local-infinity
    /// plain-ref From -- the C2 in-scheduler adjudication), and parks the fiber
    /// on the reply/`DOWN` ref. Resolves to [`Resume::Message`] (the bare
    /// reply), [`Resume::CallFailed`] (the server died / is not monitorable), or
    /// [`Resume::TimedOut`].
    GenCall {
        /// The server: a pid term or a registered-name atom term.
        server: Term,
        /// The already-encoded request term (the `Req` of the envelope).
        req: Term,
        /// Relative reply timeout in monotonic ms, or `None` for `infinity`.
        deadline_ms: Option<u64>,
    },
    /// `multi_call`: scatter the SAME `req` to every server (each its own
    /// gen_call wire-out) and gather all replies scheduler-side under one shared
    /// `deadline_ms`. Resolves to [`Resume::MultiCallDone`]. The gather rides the
    /// same A5 machinery `GenCall` does, over the whole ref set, accumulating
    /// across polls.
    MultiCall {
        /// The servers: pid terms or registered-name atom terms.
        servers: Vec<Term>,
        /// The already-encoded request term, sent to every server.
        req: Term,
        /// Shared relative deadline in monotonic ms, or `None` for `infinity`.
        deadline_ms: Option<u64>,
    },
}

thread_local! {
    /// The per-poll slot. `None` outside a fiber poll; `Some` only between
    /// the poller's install and clear on the owning scheduler thread.
    static FIBER_CHANNEL: RefCell<Option<ChannelState>> = const { RefCell::new(None) };
}

#[derive(Debug)]
struct ChannelState {
    resume: Option<Resume>,
    desire: Option<Desire>,
}

/// Poller side: install the channel with the resume payload for this poll.
/// Call immediately before polling a fiber-carrying trap, on the owning
/// scheduler thread. Panics if a channel is already installed (nested fiber
/// polls cannot happen: one scheduler thread polls one trap at a time).
pub fn install(resume: Resume) {
    FIBER_CHANNEL.with(|c| {
        let mut slot = c.borrow_mut();
        assert!(
            slot.is_none(),
            "fiber channel already installed: nested fiber polls are impossible \
             by construction (one scheduler thread, one trap poll at a time)"
        );
        *slot = Some(ChannelState {
            resume: Some(resume),
            desire: None,
        });
    });
}

/// Poller side: tear the channel down after the poll, returning the park
/// desire the verb wrote (if the poll returned `Pending`). Always call in a
/// matched pair with [`install`], including on the panic path (the caller
/// wraps the poll in `catch_unwind` and clears in both arms).
pub fn take_down() -> Option<Desire> {
    FIBER_CHANNEL.with(|c| c.borrow_mut().take().and_then(|s| s.desire))
}

/// Verb side (inside the poll, on the coroutine stack; the `Fiber` handle
/// consumes these -- public so the handle and the crate integration tests
/// share one surface): take this resume's
/// completion payload. Panics outside an installed channel -- a suspend verb
/// running outside a fiber poll is a wiring bug, never user error.
pub fn take_resume() -> Resume {
    FIBER_CHANNEL.with(|c| {
        c.borrow_mut()
            .as_mut()
            .expect("fiber verb ran outside an installed fiber channel")
            .resume
            .take()
            .expect("resume payload already taken this poll")
    })
}

/// Verb side: record the park desire for the poller to apply, then the verb
/// yields. Panics outside an installed channel (wiring bug) or if a desire
/// was already recorded this poll (one park per poll by construction).
pub fn record_desire(desire: Desire) {
    FIBER_CHANNEL.with(|c| {
        let mut slot = c.borrow_mut();
        let state = slot
            .as_mut()
            .expect("fiber verb ran outside an installed fiber channel");
        assert!(
            state.desire.is_none(),
            "a park desire was already recorded this poll (one park per poll)"
        );
        state.desire = Some(desire);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_take_resume_record_desire_round_trip() {
        install(Resume::Start);
        assert!(matches!(take_resume(), Resume::Start));
        record_desire(Desire::SleepMs(5));
        let desire = take_down();
        assert!(matches!(desire, Some(Desire::SleepMs(5))));
        // The slot is empty again: a fresh install succeeds.
        install(Resume::TimerFired);
        assert!(matches!(take_resume(), Resume::TimerFired));
        assert!(take_down().is_none(), "no desire recorded => None");
    }

    #[test]
    fn a_completed_poll_leaves_no_desire() {
        install(Resume::Message(Term::int(1)));
        let _ = take_resume();
        // The body completed without parking: no desire.
        assert!(take_down().is_none());
    }

    #[test]
    #[should_panic(expected = "already installed")]
    fn nested_install_is_a_loud_bug() {
        install(Resume::Start);
        install(Resume::Start);
    }
}
