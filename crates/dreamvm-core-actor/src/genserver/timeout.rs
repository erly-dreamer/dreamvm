//! The gen_server receive-timeout, expressed over the substrate timer ops.
//!
//! OTP's `gen_server` arms a timeout by returning an integer alongside a
//! `noreply` / `reply` (or from `init`): `{noreply, State, Timeout}`,
//! `{reply, Reply, State, Timeout}`, `{ok, State, Timeout}`. The atom `timeout`
//! is delivered to [`handle_info`](crate::genserver::GenServer::handle_info) **iff** no
//! other message arrives first; OTP implements this as `receive ... after
//! Time -> ... timeout` (gen_server.erl:2328-2334), so any arriving message
//! makes the `receive` return and the `after` never fires.
//!
//! A substrate has no `receive ... after`, so the core emulates the leg with
//! the two [`NodeSubstrate`] timer ops: arm a **wrapped** self-timer on
//! return, cancel it on the next delivered message, and drop a stale timer fire
//! by ref. This mirrors OTP's *other* timeout path, the
//! `erlang:start_timer`-backed named-timeout, whose `decode_msg` recognises
//! `{timeout, TRef, Tag}` and drops a stale `{timeout, _Stale, Tag}`
//! (gen_server.erl:2373-2388): the same real-timer-plus-real-message shape a
//! custom substrate is forced into.
//!
//! A custom substrate supplies the timer engine through
//! [`NodeSubstrate::start_timer`]. The drive loop receives any arm error so it
//! can handle it under its own shutdown policy.

use crate::substrate::{NodeSubstrate, SubstrateEvent, TimerError};
use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

/// A gen_server receive-timeout, as returned by
/// [`GenServer::init_timeout`](crate::genserver::GenServer::init_timeout).
///
/// Mirrors OTP's `?is_rel_timeout` domain (gen_server.erl:248-250): `infinity`
/// (no timer) or a non-negative integer millisecond deadline. The negative /
/// non-integer "bad timeout" case OTP rejects with `{bad_return_value, _}` is
/// unrepresentable here; `u64` admits no negative, and the value is typed, not
/// a term.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timeout {
    /// No receive-timeout: block on the mailbox with no deadline (OTP
    /// `infinity`, and the plain `{ok, State}` / `{noreply, State}` returns).
    Infinity,
    /// Arm a receive-timeout `after_ms` milliseconds out. If no other message
    /// arrives first, the atom `timeout` is delivered to `handle_info`.
    /// `after_ms == 0` is OTP's immediate-timeout-iff-mailbox-empty case: a
    /// queued message is processed first (and cancels the timeout); an empty
    /// mailbox takes the timeout at once (gen_server.erl:2328-2334, `after 0`).
    After {
        /// Milliseconds until the timeout fires.
        after_ms: u64,
    },
}

fn timeout_atom() -> Atom {
    Atom::known("timeout")
}

/// Read a wrapped timer fire carrying this server's private tag.
fn decode_timeout_fire<'a>(term: &'a Term, tag: &Ref) -> Option<&'a Ref> {
    let Term::Tuple(elements) = term else {
        return None;
    };
    match elements.as_slice() {
        [
            Term::Atom(head),
            Term::Reference(timer),
            Term::Reference(owner_tag),
        ] if head == &timeout_atom() && owner_tag == tag => Some(timer),
        _ => None,
    }
}

/// What a drive loop should do with an inbound event, after arbitrating it
/// against the pending receive-timeout. Produced by [`TimeoutTimer::intercept`].
pub enum TimerVerdict {
    /// Dispatch this event through the callbacks as usual.
    ///
    /// A live receive-timeout fire has been replaced in place with
    /// `SubstrateEvent::Message(timeout)`.
    Deliver,
    /// A stale timer fire raced in after its timeout was superseded or
    /// cancelled: drop it (OTP's `{timeout, _Stale, Tag}` no-op,
    /// gen_server.erl:2382-2384).
    Stale,
}

/// The single in-flight receive-timeout a drive loop carries across iterations.
///
/// One timeout is pending at a time; OTP's `gen_server` arms exactly one
/// `after` per loop turn. A drive loop owns one of these per hosted
/// gen_server and threads every inbound event through [`intercept`](Self::intercept)
/// before dispatch, then [`arm`](Self::arm)s whatever the applied outcome
/// requested.
#[derive(Debug, Default)]
pub struct TimeoutTimer {
    pending: Option<Ref>,
    tag: Option<Ref>,
}

impl TimeoutTimer {
    /// A fresh tracker with no pending timeout.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a receive-timeout is currently armed (test / introspection aid).
    pub fn is_armed(&self) -> bool {
        self.pending.is_some()
    }

    /// Arbitrate an inbound event against the pending receive-timeout, applying
    /// OTP's `decode_msg` timer rules (gen_server.erl:2373-2388):
    ///
    /// - this server's **live** fire (`{timeout, Ref, Tag}`, `Ref` matches
    ///   the pending timer) -> [`TimerVerdict::Deliver`] with the synthesised
    ///   `timeout` info message; the pending timer is spent, so it is cleared.
    /// - a **stale** fire (the server tag matches, ref does not) ->
    ///   [`TimerVerdict::Stale`]; drop it, matching OTP's `{timeout, _Stale,
    ///   Tag} -> loop(...)` no-op.
    /// - a `SysCall` -> [`TimerVerdict::Deliver`] **without** cancelling: OTP
    ///   threads the `Timer` through system-message handling unchanged
    ///   (`system_continue` resumes `loop/5` with the same `Timer`), so a `sys`
    ///   message never disarms a pending receive-timeout.
    /// - a `SpawnRequest` is transport work ignored by the GenServer, so it
    ///   also preserves the timer.
    /// - any other message -> cancel the pending timer (OTP `decode_msg`'s `_ ->
    ///   cancel_timer(Timer)`) and [`TimerVerdict::Deliver`].
    pub fn intercept<S: NodeSubstrate>(
        &mut self,
        substrate: &mut S,
        owner: &Pid,
        event: &mut SubstrateEvent,
    ) -> TimerVerdict {
        if let SubstrateEvent::Message(term) = &*event
            && let Some(tag) = &self.tag
            && let Some(fire_ref) = decode_timeout_fire(term, tag)
        {
            return match &self.pending {
                Some(pending) if pending == fire_ref => {
                    self.pending = None;
                    *event = SubstrateEvent::Message(Term::Atom(timeout_atom()));
                    TimerVerdict::Deliver
                }
                _ => TimerVerdict::Stale,
            };
        }

        // A sys message is handled without touching the receive-timeout: OTP
        // resumes the loop with the same Timer after `sys:handle_system_msg`.
        if matches!(
            event,
            SubstrateEvent::SysCall { .. } | SubstrateEvent::SpawnRequest { .. }
        ) {
            return TimerVerdict::Deliver;
        }

        // Any other delivered message supersedes a pending timeout.
        self.cancel(substrate, owner);
        TimerVerdict::Deliver
    }

    /// Arm a fresh receive timeout. If arming fails, the previous timeout
    /// remains tracked. After success, cancellation of the prior timer is
    /// best effort because its fire may already be queued.
    pub fn arm<S: NodeSubstrate>(
        &mut self,
        substrate: &mut S,
        owner: &Pid,
        after_ms: u64,
    ) -> Result<(), TimerError<S::Error>> {
        let tag = self
            .tag
            .get_or_insert_with(|| substrate.local_ref())
            .clone();
        let timer = substrate.start_timer(
            owner.clone(),
            owner.clone(),
            after_ms,
            Term::Reference(tag),
            true,
        )?;
        if let Some(prior) = self.pending.replace(timer) {
            let _ = substrate.cancel_timer(owner.clone(), &prior);
        }
        Ok(())
    }

    /// Cancel the pending timeout, if any. Best-effort: a `None` read-back means
    /// it had already fired (its stale fire will be dropped by
    /// [`intercept`](Self::intercept)), matching OTP's async `cancel_timer`.
    fn cancel<S: NodeSubstrate>(&mut self, substrate: &mut S, owner: &Pid) {
        if let Some(timer) = self.pending.take() {
            let _ = substrate.cancel_timer(owner.clone(), &timer);
        }
    }
}
