//! Mock-adapter scaffolding for unit tests of the phase-9.5 live
//! wrapper crates.
//!
//! Six crates (`rizer-process-info`, `rizer-system-info`,
//! `rizer-app-runtime`, `rizer-trace-live`, `rizer-instrument-live`,
//! `rizer-msacc-live`) each drove an `Adapter`-generic `Live`
//! connection type and unit-tested it with a `RecordingAdapter` that
//! captured outgoing envelopes and returned canned reply terms. The
//! shape was mechanical: extract the alias-reply tag from each
//! `RegSend`, then deliver a follow-up `AliasSend` carrying the canned
//! reply.
//!
//! This module hoists that shape behind the `mock` feature so consumers
//! drop the per-crate duplicate. A consumer's per-test wiring looks
//! roughly like:
//!
//! ```ignore
//! use rizer_otp_harness::mock::{mock_peer_info, mock_rpc, MockAdapter};
//!
//! fn build_live(replies: Vec<Term>) -> (MyLive<MockAdapter>, _) {
//!     let (adapter, sent) = MockAdapter::new(replies);
//!     let live = MyLive::with_adapter(adapter, mock_rpc(), mock_peer_info());
//!     (live, sent)
//! }
//! ```
//!
//! The harness intentionally does not construct the `Live` type itself:
//! that constructor is consumer-specific (one per crate) and the rest
//! of the scaffolding is what every crate was duplicating.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, NodeDownReason, PeerInfo};
use rizer_erldist_blocking::Adapter;
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// MockError
// ---------------------------------------------------------------------------

/// Adapter error type for [`MockAdapter`].
///
/// Wraps a static string slice; tests that want to assert a particular
/// failure path construct it directly.
#[derive(Debug)]
pub struct MockError(pub &'static str);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock: {}", self.0)
    }
}

impl std::error::Error for MockError {}

// ---------------------------------------------------------------------------
// MockAdapter
// ---------------------------------------------------------------------------

/// Recording control-plane adapter for unit tests.
///
/// Records every `DistMessage` sent through `send` into a shared
/// `Rc<RefCell<Vec<_>>>` the consumer can inspect, and returns one
/// canned reply per outgoing `RegSend` from its `replies` queue,
/// re-using the outgoing alias for the inbound `AliasSend` so the
/// upstream `Rpc` state machine pairs the request with the reply.
///
/// Implements [`rizer_erldist_blocking::Adapter`] (which the
/// phase-9.5 live-wrapper crates are generic over via
/// `Live<A: Adapter>`).
pub struct MockAdapter {
    sent: Rc<RefCell<Vec<DistMessage>>>,
    mode: Mode,
}

/// Behaviour modes for [`MockAdapter`].
///
/// Each constructor on `MockAdapter` selects one mode; the variants
/// carry mode-specific state inline rather than as adapter-level
/// fields, so adding a fourth mode does not grow the struct's field
/// count.
enum Mode {
    /// Standard reply-driven behaviour. Each `poll` pops one reply
    /// from `replies` and delivers it as an `AliasSend` carrying the
    /// alias extracted from the most recent `RegSend`. If the queue
    /// is empty, `poll` returns `[]`.
    Replies {
        pending_alias: Option<(Ref, Pid)>,
        replies: VecDeque<Term>,
    },
    /// `send` always returns `Err(MockError("send failure"))`. `poll`
    /// returns `[]`.
    Failing,
    /// `send` records the message but does not capture the alias. The
    /// next `poll` emits `DistEvent::Closed` exactly once; subsequent
    /// polls return `[]`. The bool tracks whether the close event has
    /// already been emitted.
    DroppingAfterSend { closed_emitted: bool },
    /// Replies-mode for the first `replies.len()` sends, then on the
    /// next send (the (N+1)th) records the envelope but does NOT
    /// capture an alias; the subsequent `poll` emits
    /// [`DistEvent::Closed`] exactly once. Models the multi-RPC
    /// install flow where the first N RPCs complete normally and the
    /// last RPC's reply is lost to a dist-channel close. Used by
    /// phase-9.5 install / lifecycle wrappers that have to assert the
    /// orphan-aware error path on the trailing RPC of a sequence.
    RepliesThenDrop {
        pending_alias: Option<(Ref, Pid)>,
        replies: VecDeque<Term>,
        closed_emitted: bool,
    },
    /// `send` silently records the message. The first `poll` emits
    /// [`DistEvent::Closed`] regardless of whether a prior `send` has
    /// occurred; subsequent polls return `[]`.
    ///
    /// Differs from `DroppingAfterSend`: that mode predicates the
    /// close event on a send having fired first, which suits RPC-style
    /// consumers that always send before polling. This mode fires
    /// `Closed` unconditionally on the first poll, which suits pool-
    /// style consumers (e.g. `rizer-dist-pool`) that drive owned
    /// adapters via `poll` in their lifecycle loop without ever calling
    /// `send` on the adapter being closed.
    Closing {
        closed_emitted: bool,
        reason: NodeDownReason,
    },
    /// Every `poll` emits a single [`DistEvent::Tick`]. Models a healthy
    /// idle peer that sends periodic dist ticks (every `net_ticktime/4`)
    /// without application traffic. Pool-style consumers use it to assert
    /// that inbound ticks count as liveness and keep an `Up` peer's
    /// silence timer fresh.
    Ticking,
}

impl MockAdapter {
    /// Build a `MockAdapter` and return a shared handle to the
    /// recorded-sends vector.
    ///
    /// Each subsequent `send` call appends one entry to `sent`; each
    /// subsequent `poll` pops one reply from `replies` and delivers it
    /// as an `AliasSend` carrying the alias extracted from the most
    /// recent `RegSend`. If the queue is empty, `poll` returns `[]`.
    pub fn new(replies: Vec<Term>) -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Replies {
                pending_alias: None,
                replies: VecDeque::from(replies),
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` whose `send` always returns
    /// `Err(MockError("send failure"))`.
    ///
    /// Returned alongside the same `sent`-handle shape as
    /// [`MockAdapter::new`] so consumers can swap one for the other
    /// without restructuring their test builders. The handle stays
    /// empty in practice (sends fail before reaching the recorder),
    /// but exists so the signatures line up.
    ///
    /// Use this for per-error-variant tests that need to assert the
    /// live wrapper surfaces an adapter-send failure as its own
    /// `Adapter(_)` error variant.
    pub fn failing() -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Failing,
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that records one outgoing send and then
    /// emits [`DistEvent::Closed`] on the next `poll`, modelling a dist
    /// channel closing mid-RPC. The companion [`Rpc::on_event`] handles
    /// `Closed` by calling [`Rpc::on_disconnect`] internally, so the
    /// consumer's next `Rpc::poll(pending_id)` returns
    /// [`Status::Unknown`] and `drive_pending`-style loops surface
    /// `NodeDown`.
    ///
    /// Use for per-error-variant tests covering the
    /// `Status::Unknown -> NodeDown` routing path in each phase-9.5
    /// live wrapper.
    ///
    /// [`Rpc::on_event`]: rizer_rpc::Rpc::on_event
    /// [`Rpc::on_disconnect`]: rizer_rpc::Rpc::on_disconnect
    /// [`Status::Unknown`]: rizer_rpc::Status::Unknown
    pub fn dropping_after_send() -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::DroppingAfterSend {
                closed_emitted: false,
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that emits [`DistEvent::Closed`] on the
    /// first `poll`, unconditionally -- no prior `send` required.
    ///
    /// Distinct from [`MockAdapter::dropping_after_send`]: that
    /// constructor predicates the close event on a send having fired,
    /// which suits RPC-style consumers that always send before polling.
    /// This constructor fires `Closed` on the first poll regardless,
    /// which suits pool-style consumers (e.g. `rizer-dist-pool`) that
    /// drive owned adapters via `poll` in their lifecycle loop without
    /// calling `send` on the adapter being closed. `send` silently
    /// records into `sent` so non-pool consumers that send before
    /// polling still get a usable handle.
    ///
    /// Subsequent polls return `[]`. The close carries
    /// [`NodeDownReason::ConnectionClosed`]; use
    /// [`MockAdapter::closing_with_reason`] to model a different reason.
    pub fn closing() -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        Self::closing_with_reason(NodeDownReason::ConnectionClosed)
    }

    /// Like [`MockAdapter::closing`] but the emitted [`DistEvent::Closed`]
    /// carries `reason`. Lets pool-style consumers assert that an OTP
    /// nodedown reason (e.g. `NetTickTimeout`) maps onto the right
    /// consumer-facing down-reason.
    pub fn closing_with_reason(reason: NodeDownReason) -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Closing {
                closed_emitted: false,
                reason,
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` whose every `poll` emits a single
    /// [`DistEvent::Tick`], modelling a healthy idle peer that sends
    /// periodic dist ticks without application traffic.
    ///
    /// Pool-style consumers (`rizer-dist-pool`) use this to assert that
    /// inbound ticks register as liveness -- e.g. that a peer ticking
    /// faster than the periodic-liveness-probe interval is never probed.
    /// `send` silently records into `sent`.
    pub fn ticking() -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Ticking,
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that replies normally for the first
    /// `replies.len()` sends, then on the next send (the (N+1)th)
    /// records the envelope but does NOT capture an alias; the
    /// subsequent `poll` emits [`DistEvent::Closed`] exactly once.
    ///
    /// Use for testing the orphan-aware error path of multi-RPC
    /// install flows (rizer-anchor, future phase-9.5 wrappers): the
    /// first N RPCs of the sequence complete normally, the final
    /// (orphan-zone) RPC's reply is lost to a dist-channel close,
    /// and the consumer is expected to surface its "orphan with
    /// disconnect-fired" error variant.
    pub fn replies_then_drop(replies: Vec<Term>) -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::RepliesThenDrop {
                pending_alias: None,
                replies: VecDeque::from(replies),
                closed_emitted: false,
            },
        };
        (adapter, sent)
    }
}

impl Adapter for MockAdapter {
    type Error = MockError;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        match &mut self.mode {
            Mode::Failing => Err(MockError("send failure")),
            Mode::Replies { pending_alias, .. } => {
                *pending_alias = extract_alias(&msg);
                self.sent.borrow_mut().push(msg);
                Ok(())
            }
            Mode::DroppingAfterSend { closed_emitted } => {
                // Match real `DistConnection::send`: once the close has been
                // signalled to the consumer (via the prior poll's `Closed`
                // event), subsequent sends fail immediately rather than
                // hanging in a drive loop waiting for a reply that will
                // never come. See `rizer-erldist-blocking::connection`'s
                // `send`, which returns `DistBlockingError::Closed` when
                // the socket has been taken.
                if *closed_emitted {
                    return Err(MockError("send after channel close"));
                }
                self.sent.borrow_mut().push(msg);
                Ok(())
            }
            Mode::Closing { closed_emitted, .. } => {
                if *closed_emitted {
                    return Err(MockError("send after channel close"));
                }
                self.sent.borrow_mut().push(msg);
                Ok(())
            }
            Mode::Ticking => {
                self.sent.borrow_mut().push(msg);
                Ok(())
            }
            Mode::RepliesThenDrop {
                pending_alias,
                replies,
                closed_emitted,
            } => {
                if *closed_emitted {
                    return Err(MockError("send after channel close"));
                }
                if replies.is_empty() {
                    // Trailing (N+1)th send: do NOT capture the alias,
                    // so poll cannot synthesise a reply; the next poll
                    // emits Closed instead.
                    *pending_alias = None;
                } else {
                    *pending_alias = extract_alias(&msg);
                }
                self.sent.borrow_mut().push(msg);
                Ok(())
            }
        }
    }

    /// Diverges from real `Adapter` impls in several intentional ways:
    ///
    /// **Never blocks.** In all modes, returns immediately rather than
    /// waiting up to `timeout`. When a mode has no event ready (empty reply
    /// queue, post-close, etc.) returns `Ok(vec![])` without sleeping.
    /// Consumers' `drive_pending`-style loops enforce their own deadlines
    /// via `Instant::now()` checks; this matches how consumers already use
    /// the trait against a real `DistConnection` (where `poll` *does*
    /// block). Tests asserting "no reply" should still pass a small
    /// `timeout` and rely on the consumer's deadline accounting to surface
    /// the timeout error; the adapter returning early is a feature.
    ///
    /// **Never returns `Err(PeerNotResponding)`.** Real
    /// `DistConnection::poll` returns `Err(PeerNotResponding)` when no
    /// inbound data arrives within `net_ticktime`. The mock has no clock
    /// and no tick machinery; consumers that test the `PeerNotResponding`
    /// path need a real connection or a purpose-built stub.
    ///
    /// **Never emits `BadFrame` or `UnsupportedOp`.** Real `poll` can
    /// surface decode errors as `DistEvent::BadFrame { .. }` (fatal,
    /// followed by `Closed`) and unknown opcodes as `UnsupportedOp { .. }`.
    /// The mock only emits `Message`, `Tick`, and `Closed`. Tests for
    /// these event variants require a real connection.
    ///
    /// **No backpressure.** Real `DistConnection::send` returns
    /// `Err(WriteBufferFull)` when the internal write buffer would
    /// exceed `TickConfig::max_pending_writes_bytes`. The mock has no
    /// write buffer and no cap; every `send` in open modes succeeds.
    /// Tests that verify backpressure-surfacing paths cannot exercise
    /// them through the mock.
    ///
    /// **Tick events not combinable with reply traffic.** The `Ticking`
    /// mode emits one `DistEvent::Tick` per `poll`, but is a separate
    /// mode from `Replies`. A single `MockAdapter` instance cannot
    /// interleave application replies and tick events. Tests that need
    /// to assert tick-and-reply interleaving require a real connection.
    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        match &mut self.mode {
            Mode::Failing => Ok(vec![]),
            Mode::Ticking => Ok(vec![DistEvent::Tick]),
            Mode::DroppingAfterSend { closed_emitted } => {
                if !*closed_emitted && !self.sent.borrow().is_empty() {
                    *closed_emitted = true;
                    Ok(vec![DistEvent::Closed {
                        reason: NodeDownReason::ConnectionClosed,
                    }])
                } else {
                    Ok(vec![])
                }
            }
            Mode::Closing {
                closed_emitted,
                reason,
            } => {
                if !*closed_emitted {
                    *closed_emitted = true;
                    Ok(vec![DistEvent::Closed { reason: *reason }])
                } else {
                    Ok(vec![])
                }
            }
            Mode::Replies {
                pending_alias,
                replies,
            } => synthesise_alias_reply(pending_alias, replies),
            Mode::RepliesThenDrop {
                pending_alias,
                replies,
                closed_emitted,
            } => {
                if !replies.is_empty() {
                    synthesise_alias_reply(pending_alias, replies)
                } else if !*closed_emitted && !self.sent.borrow().is_empty() {
                    *closed_emitted = true;
                    Ok(vec![DistEvent::Closed {
                        reason: NodeDownReason::ConnectionClosed,
                    }])
                } else {
                    Ok(vec![])
                }
            }
        }
    }
}

/// Pop the next reply off `replies` and emit it as an `AliasSend` event
/// using the captured `pending_alias`. Returns `Ok(vec![])` if either is
/// empty (i.e. the consumer polled before sending, or all replies are
/// consumed).
fn synthesise_alias_reply(
    pending_alias: &mut Option<(Ref, Pid)>,
    replies: &mut VecDeque<Term>,
) -> Result<Vec<DistEvent>, MockError> {
    let Some(reply_term) = replies.pop_front() else {
        return Ok(vec![]);
    };
    let Some((alias, from)) = pending_alias.take() else {
        return Ok(vec![]);
    };
    let tag = Term::List {
        elements: vec![Term::Atom(atom("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    let message = Term::Tuple(vec![tag, reply_term]);
    Ok(vec![DistEvent::Message(Box::new(DistMessage::AliasSend {
        from,
        alias,
        message,
        trace_token: None,
    }))])
}

// ---------------------------------------------------------------------------
// Alias extraction
// ---------------------------------------------------------------------------

/// Extract the alias-reply tag and originating pid from an outgoing
/// `RegSend` envelope produced by `rizer-rpc`.
///
/// `rizer-rpc` encodes outgoing calls as a `RegSend` whose payload
/// `{label, {From, [Tag | AliasRef]}, Request}` carries the
/// alias-reference at the tail of an improper list. Returns `None`
/// for any other shape (so an envelope this helper does not
/// understand is dropped silently and `poll` returns `[]`, mirroring
/// the original per-crate helper's behaviour).
pub fn extract_alias(msg: &DistMessage) -> Option<(Ref, Pid)> {
    let DistMessage::RegSend { from, message, .. } = msg else {
        return None;
    };
    let Term::Tuple(elems) = message else {
        return None;
    };
    let Term::Tuple(from_with_alias) = elems.get(1)? else {
        return None;
    };
    let Term::List { elements, tail } = from_with_alias.get(1)? else {
        return None;
    };
    if elements.len() != 1 {
        return None;
    }
    let Term::Reference(alias_ref) = tail.as_ref() else {
        return None;
    };
    Some((alias_ref.clone(), from.clone()))
}

// ---------------------------------------------------------------------------
// Test-fixture builders
// ---------------------------------------------------------------------------

/// Canonical test [`LocalCaller`] -- `rizer@127.0.0.1`, creation = 1.
///
/// Matches what every per-crate duplicate used. A consumer that needs
/// a different identity for a specific test constructs one inline; the
/// canonical default is plenty for the lifecycle and reply-unwrapping
/// suites every live-wrapper crate ships.
pub fn mock_local_caller() -> LocalCaller {
    LocalCaller::try_from_raw(
        NodeName::parse("rizer@127.0.0.1").expect("valid node name"),
        1,
    )
    .expect("nonzero literal")
}

/// Canonical test [`Rpc`] state built from [`mock_local_caller`].
pub fn mock_rpc() -> Rpc {
    Rpc::new(mock_local_caller(), false)
}

/// Canonical test [`PeerInfo`] -- `target@127.0.0.1`, creation = 7.
pub fn mock_peer_info() -> PeerInfo {
    PeerInfo {
        name: NodeName::parse("target@127.0.0.1").expect("valid node name"),
        creation: 7,
    }
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

/// Build a UTF-8 atom from a `&str`. Panics if the atom would exceed
/// the OTP atom cap; statically-known test atoms always fit.
pub fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits the OTP cap")
}

/// Build a `Term::Atom` from a `&str`.
pub fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// Wrap `val` in a `{ok, Val}` 2-tuple. The canonical OTP envelope
/// for "successful reply carrying a payload" -- ubiquitous across
/// the BIFs the live-wrapper crates wrap.
pub fn ok_reply(val: Term) -> Term {
    Term::Tuple(vec![atom_term("ok"), val])
}

/// Build a proper Erlang list term from a `Vec<Term>`. Returns
/// `Term::Nil` for an empty input; otherwise a `Term::List` with
/// a `Nil` tail (i.e. an actually-proper list).
///
/// Improper lists (lists with a non-nil tail, e.g. the alias-reply
/// envelope `[Tag | AliasRef]`) are constructed inline by callers
/// that need them; this helper covers the common case.
pub fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Encode `s` as an Erlang charlist (list of codepoint integers).
///
/// Each character is emitted as `Term::Integer(c as i32)` so the
/// full Unicode range round-trips (the previous per-crate variant
/// truncated to `u8`, which silently corrupted any non-ASCII test
/// data). Empty strings produce `Term::Nil`.
pub fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.chars().map(|c| Term::Integer(c as i32)).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Encode `s` as an Erlang binary (`Term::Binary`).
pub fn binary_str(s: &str) -> Term {
    Term::Binary(s.as_bytes().to_vec())
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rizer_erldist::DistEvent;
    use rizer_erldist_blocking::Adapter;

    use super::MockAdapter;

    const NO_WAIT: Duration = Duration::ZERO;

    #[test]
    fn closing_first_poll_yields_closed() {
        let (mut adapter, _sent) = MockAdapter::closing();
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert_eq!(events.len(), 1);
        assert!(
            matches!(events[0], DistEvent::Closed { .. }),
            "expected Closed, got {events:?}"
        );
    }

    #[test]
    fn closing_subsequent_poll_yields_empty() {
        let (mut adapter, _sent) = MockAdapter::closing();
        let _ = adapter.poll(NO_WAIT).expect("first poll ok");
        let events = adapter.poll(NO_WAIT).expect("second poll ok");
        assert!(
            events.is_empty(),
            "expected empty after close, got {events:?}"
        );
    }
}
