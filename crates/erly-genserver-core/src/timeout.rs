//! The gen_server receive-timeout, expressed over the substrate timer ops.
//!
//! OTP's `gen_server` arms a timeout by returning an integer alongside a
//! `noreply` / `reply` (or from `init`): `{noreply, State, Timeout}`,
//! `{reply, Reply, State, Timeout}`, `{ok, State, Timeout}`. The atom `timeout`
//! is delivered to [`handle_info`](crate::GenServer::handle_info) **iff** no
//! other message arrives first -- OTP implements this as `receive ... after
//! Time -> ... timeout` (gen_server.erl:2328-2334), so any arriving message
//! makes the `receive` return and the `after` never fires.
//!
//! A sans-io substrate has no `receive ... after`, so the core emulates the leg
//! with the two [`NodeSubstrate`] timer ops: arm a **wrapped** self-timer on
//! return, cancel it on the next delivered message, and drop a stale timer fire
//! by ref -- exactly the recipe the timer-contract follow-on names
//! (`docs/crates/erly-node-substrate.md`). This mirrors OTP's *other* timeout
//! path, the `erlang:start_timer`-backed named-timeout, whose `decode_msg`
//! recognises `{timeout, TRef, Tag}` and drops a stale `{timeout, _Stale, Tag}`
//! (gen_server.erl:2373-2388) -- the same real-timer-plus-real-message shape a
//! foreign substrate is forced into.
//!
//! The engine lives substrate-side: only a timer-hosting substrate (DREAM's
//! per-scheduler wheel, or the conformance stub's deterministic wheel) honours
//! [`NodeSubstrate::start_timer`]. The shipped erly node runtimes inherit the
//! trait's [`TimerError::Unsupported`] default, so a Rust gen_server that
//! returns a timeout on them fails loud at [`TimeoutTimer::arm`] rather than
//! silently dropping the requested timeout.

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SubstrateEvent, TimerError};
use erly_symbols::{Atom, Pid, Ref};

/// A gen_server receive-timeout, as returned by
/// [`GenServer::init_timeout`](crate::GenServer::init_timeout).
///
/// Mirrors OTP's `?is_rel_timeout` domain (gen_server.erl:248-250): `infinity`
/// (no timer) or a non-negative integer millisecond deadline. The negative /
/// non-integer "bad timeout" case OTP rejects with `{bad_return_value, _}` is
/// unrepresentable here -- `u64` admits no negative, and the value is typed, not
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

/// The private third element of a gen_server receive-timeout timer message.
///
/// A self-armed timeout is delivered wrapped as `{timeout, Ref, $gen_timeout}`
/// (the [`NodeSubstrate::start_timer`] `wrapped = true` shape). The sentinel
/// lets a drive loop tell its own receive-timeout fire from an arbitrary user
/// message or another party's `erlang:start_timer` delivery, the role OTP's
/// per-server `Tag` plays in `{timeout, TRef, Tag}` (gen_server.erl:2380-2384).
///
/// OTP's `Tag` is a per-process unique ref; a fixed private atom is weaker in
/// theory but equivalent in practice: receive-timeouts are armed **to self** by
/// the drive loop alone, so only this server's own fires ever carry it, and the
/// live-vs-stale decision turns on the ref, not the sentinel.
fn timeout_sentinel() -> Atom {
    Atom::known("$gen_timeout")
}

fn timeout_atom() -> Atom {
    Atom::known("timeout")
}

/// If `term` is a self-armed receive-timeout fire (`{timeout, Ref,
/// $gen_timeout}`), return its ref. A user's own `{timeout, Ref, Msg}` (from
/// `erlang:start_timer`) carries the user's `Msg`, not the sentinel, so it is
/// **not** recognised here and flows to `handle_info` unchanged.
fn decode_timeout_fire(term: &Term) -> Option<Ref> {
    let els = match term {
        Term::Tuple(e) if e.len() == 3 => e,
        _ => return None,
    };
    match (&els[0], &els[1], &els[2]) {
        (Term::Atom(head), Term::Reference(r), Term::Atom(sentinel))
            if head == &timeout_atom() && sentinel == &timeout_sentinel() =>
        {
            Some(r.clone())
        }
        _ => None,
    }
}

/// What a drive loop should do with an inbound event, after arbitrating it
/// against the pending receive-timeout. Produced by [`TimeoutTimer::intercept`].
pub enum TimerVerdict {
    /// Dispatch this event through the callbacks as usual.
    ///
    /// For a live receive-timeout fire this carries the synthesised
    /// `SubstrateEvent::Message(timeout)` -- OTP delivers the bare atom
    /// `timeout` to `handle_info`, indistinguishable from a real message, so the
    /// drive loop dispatches it exactly like one.
    ///
    /// The event is boxed to keep this variant's stack footprint near the
    /// dataless `Stale` arm (`SubstrateEvent` is large), the same reason
    /// [`ApplyResult::StopWithReply`](crate::ApplyResult) boxes its envelope;
    /// `TimerVerdict` is consumed immediately in the drive loop, so the
    /// indirection is negligible.
    Deliver(Box<SubstrateEvent>),
    /// A stale timer fire raced in after its timeout was superseded or
    /// cancelled: drop it (OTP's `{timeout, _Stale, Tag}` no-op,
    /// gen_server.erl:2382-2384).
    Stale,
}

/// The single in-flight receive-timeout a drive loop carries across iterations.
///
/// One timeout is pending at a time -- OTP's `gen_server` arms exactly one
/// `after` per loop turn. A foreign driver (DREAM) owns one of these per hosted
/// gen_server and threads every inbound event through [`intercept`](Self::intercept)
/// before dispatch, then [`arm`](Self::arm)s whatever the applied outcome
/// requested.
#[derive(Debug, Default)]
pub struct TimeoutTimer {
    pending: Option<Ref>,
}

impl TimeoutTimer {
    /// A fresh tracker with no pending timeout.
    pub fn new() -> Self {
        Self { pending: None }
    }

    /// Whether a receive-timeout is currently armed (test / introspection aid).
    pub fn is_armed(&self) -> bool {
        self.pending.is_some()
    }

    /// Arbitrate an inbound event against the pending receive-timeout, applying
    /// OTP's `decode_msg` timer rules (gen_server.erl:2373-2388):
    ///
    /// - this server's **live** fire (`{timeout, Ref, sentinel}`, `Ref` matches
    ///   the pending timer) -> [`TimerVerdict::Deliver`] of the synthesised
    ///   `timeout` info message; the pending timer is spent, so it is cleared.
    /// - a **stale** fire (sentinel matches, ref does not) ->
    ///   [`TimerVerdict::Stale`]; drop it, matching OTP's `{timeout, _Stale,
    ///   Tag} -> loop(...)` no-op.
    /// - a `SysCall` -> [`TimerVerdict::Deliver`] **without** cancelling: OTP
    ///   threads the `Timer` through system-message handling unchanged
    ///   (`system_continue` resumes `loop/5` with the same `Timer`), so a `sys`
    ///   message never disarms a pending receive-timeout.
    /// - any other message -> cancel the pending timer (OTP `decode_msg`'s `_ ->
    ///   cancel_timer(Timer)`) and [`TimerVerdict::Deliver`].
    pub fn intercept<S: NodeSubstrate>(
        &mut self,
        substrate: &mut S,
        owner: &Pid,
        event: SubstrateEvent,
    ) -> TimerVerdict {
        if let SubstrateEvent::Message(term) = &event
            && let Some(fire_ref) = decode_timeout_fire(term)
        {
            return match &self.pending {
                Some(pending) if pending == &fire_ref => {
                    self.pending = None;
                    TimerVerdict::Deliver(Box::new(SubstrateEvent::Message(Term::Atom(
                        timeout_atom(),
                    ))))
                }
                _ => TimerVerdict::Stale,
            };
        }

        // A sys message is handled without touching the receive-timeout: OTP
        // resumes the loop with the same Timer after `sys:handle_system_msg`.
        if matches!(event, SubstrateEvent::SysCall { .. }) {
            return TimerVerdict::Deliver(Box::new(event));
        }

        // Any other delivered message supersedes a pending timeout.
        self.cancel(substrate, owner);
        TimerVerdict::Deliver(Box::new(event))
    }

    /// Arm a fresh receive-timeout `after_ms` out, delivering the atom `timeout`
    /// to `owner`. Any still-pending timer is cancelled first (one timeout in
    /// flight, matching OTP's single `after`).
    ///
    /// # Panics
    ///
    /// Panics if the substrate has no timer engine
    /// ([`TimerError::Unsupported`]): a gen_server that returns a timeout on a
    /// timer-less substrate is a **misconfiguration**, and failing loud beats
    /// silently dropping a requested timeout (the anti-pattern the timer
    /// contract names). This is the crate's `panic!`-on-invariant posture -- the
    /// drive loop has no error channel to a callback that has already returned.
    /// Also panics on a substrate-side arm failure ([`TimerError::Substrate`]),
    /// surfacing it rather than losing the timeout; on the shipped erly runtimes
    /// this arm never runs (they report `Unsupported` first).
    pub fn arm<S: NodeSubstrate>(&mut self, substrate: &mut S, owner: &Pid, after_ms: u64) {
        self.cancel(substrate, owner);
        match substrate.start_timer(
            owner.clone(),
            owner.clone(),
            after_ms,
            Term::Atom(timeout_sentinel()),
            true,
        ) {
            Ok(timer) => self.pending = Some(timer),
            Err(TimerError::Unsupported) => panic!(
                "gen_server returned a receive-timeout on a substrate with no timer engine \
                 (NodeSubstrate::start_timer reported Unsupported); a receive-timeout requires \
                 a timer-hosting substrate (DREAM's wheel), not the shipped erly node runtimes"
            ),
            Err(TimerError::Substrate(e)) => {
                panic!("gen_server receive-timeout arm failed at the substrate: {e}")
            }
        }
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
