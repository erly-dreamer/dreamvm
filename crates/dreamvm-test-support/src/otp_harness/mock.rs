//! Mock-adapter scaffolding for unit tests of crates generic over
//! [`erly_dist::blocking::Adapter`].
//!
//! [`MockAdapter`] implements [`erly_dist::blocking::Adapter`] and
//! records every outgoing [`DistMessage`] into a shared buffer the test
//! can inspect. Behaviour modes (canned replies, send failure,
//! close-on-poll, ticking, slow drain, exit-signal injection, etc.)
//! cover the lifecycle and reply-unwrapping shapes such crates need to
//! assert without booting a real BEAM peer.
//!
//! Per-test wiring looks roughly like:
//!
//! ```ignore
//! use dreamvm_test_support::otp_harness::mock::{mock_peer_info, mock_rpc, MockAdapter};
//!
//! fn build_live(replies: Vec<Term>) -> (MyLive<MockAdapter>, _) {
//!     let (adapter, sent) = MockAdapter::new(replies);
//!     let live = MyLive::with_adapter(adapter, mock_rpc(), mock_peer_info());
//!     (live, sent)
//! }
//! ```
//!
//! The harness intentionally does not construct the caller's `Live`
//! type itself: that constructor is caller-specific (one per crate)
//! and the rest of the scaffolding is what every caller duplicates.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_dist::blocking::Adapter;
use erly_dist::rpc::{LocalCaller, Rpc};
use erly_dist::{AdapterWaker, DFlags, DistEvent, DistMessage, NodeDownReason, PeerInfo};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// MockWaker
// ---------------------------------------------------------------------------

/// No-op waker for [`MockAdapter`].
///
/// `MockAdapter::poll` blocks only on its idle path: when a mode has no
/// event ready it sleeps for the caller's `timeout` before returning `[]`
/// (see the `poll` docs). `MockWaker::wake` is a no-op; it cannot
/// interrupt that sleep and exists so `MockAdapter` satisfies the
/// `Adapter::Waker` associated-type contract. Tests that need
/// prompt idle wakeups should poll with a small `timeout` instead.
#[derive(Clone)]
pub struct MockWaker;

impl AdapterWaker for MockWaker {
    fn wake(&self) {
        // No-op: MockAdapter::poll sleeps out its idle timeout; nothing to
        // interrupt. Use a small poll timeout for prompt idle checks.
    }
}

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
/// Records every `DistMessage` accepted by `send` into a shared
/// `Arc<Mutex<Vec<_>>>` the caller can inspect (a `send` that fails,
/// in `Failing` mode or after the channel has closed, returns
/// `Err` and is not recorded), and returns one
/// canned reply per outgoing `$gen_call` (named `RegSend` or
/// pid-targeted `Send`) from its `replies` queue,
/// re-using the outgoing alias for the inbound `AliasSend` so the
/// upstream `Rpc` state machine pairs the request with the reply.
///
/// Implements [`erly_dist::blocking::Adapter`]. Each constructor
/// selects a behaviour mode (canned replies, send failure, close on
/// poll, ticking, slow drain, exit-signal injection, and more).
pub struct MockAdapter {
    sent: Arc<Mutex<Vec<DistMessage>>>,
    mode: Mode,
    negotiated_flags: DFlags,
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
    /// Reply-mode until a `poll` observes an empty reply queue. A send
    /// captures the outgoing alias only while canned replies remain queued
    /// (one is consumed per `poll`); the first `poll` that finds the queue
    /// empty after a recorded send emits [`DistEvent::Closed`] exactly
    /// once. With no recorded send, polls return `[]`. Models a multi-RPC
    /// install flow where the first N RPCs complete normally and the last
    /// RPC's reply is lost to a dist-channel close.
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
    /// callers that always send before polling. This mode fires
    /// `Closed` unconditionally on the first poll, which suits pool-
    /// style callers (e.g. `erly-dist-pool-blocking`) that drive owned
    /// adapters via `poll` in their lifecycle loop without ever calling
    /// `send` on the adapter being closed.
    Closing {
        closed_emitted: bool,
        reason: NodeDownReason,
    },
    /// Every `poll` emits a single [`DistEvent::Tick`]. Models a healthy
    /// idle peer that sends periodic dist ticks (every `net_ticktime/4`)
    /// without application traffic. Pool-style callers use it to assert
    /// that inbound ticks count as liveness and keep an `Up` peer's
    /// silence timer fresh.
    Ticking,
    /// One-shot exit-signal delivery. The first `poll` emits a single
    /// `DistEvent::Message(Box<DistMessage::Exit { .. }>)`; subsequent
    /// polls return `[]`. `send` silently records into `sent` -- no
    /// alias capture, no reply.
    ///
    /// Used by `erly-node-blocking` / `erly-rpc` tests that need to verify
    /// `trap_exit = true` vs `trap_exit = false` caller routing without
    /// booting a real OTP peer.
    WithExit { pending: Option<(Pid, Pid, Term)> },
    /// One-shot multi-pid fanout delivery. The first `poll` drains
    /// `pending` and emits all N `DistEvent::Message` events at once;
    /// subsequent polls return `[]`. `send` silently records into
    /// `sent` -- no alias capture, no reply.
    ///
    /// Used by `erly-node-blocking` mailbox-routing tests that need to
    /// verify each `Mailbox` observes the right subset of messages from
    /// a single inbound batch.
    Fanout { pending: Option<Vec<(Pid, Term)>> },
    /// Slow-peer latency model. Each `send` records the message into
    /// `sent` and adds `per_send_polls` to a `pending_polls` counter.
    /// Each `poll` saturating-decrements `pending_polls` by 1 and
    /// returns `[]`. `poll` never emits events.
    ///
    /// The counter models a caller's drain loop: a `send_blocking`-
    /// style caller sends then polls repeatedly until "drained" (here,
    /// until `pending_polls` reaches zero). With `per_send_polls = N`,
    /// each send requires N subsequent poll calls to drain, giving the
    /// mock a measurable poll-count latency without blocking the send
    /// itself (the `Adapter::send` signature is synchronous).
    SlowDrain {
        per_send_polls: u32,
        pending_polls: u32,
    },
    /// One-shot inbound `'$gen_call'` delivery. The first `poll` emits
    /// a single `DistEvent::Message(Box<DistMessage::RegSend { .. }>)`
    /// carrying a `{'$gen_call', {From, [alias | Tag]}, Payload}` envelope
    /// addressed to `target`; subsequent polls return `[]`. `send`
    /// silently records into `sent` -- this is how the caller's reply
    /// (sent via `Node::reply_gen_call`) is captured.
    ///
    /// The fabricated `From` pid and alias `Tag` ref are returned to the
    /// caller at construction time (see [`MockAdapter::with_inbound_call`]).
    ///
    /// Boxed to keep the enum footprint in line with the other variants
    /// (`DistMessage` is large; without boxing it would dominate the enum
    /// size and trigger `clippy::large_enum_variant`).
    InboundCall { pending: Option<Box<DistMessage>> },
}

impl MockAdapter {
    /// Override the distribution capabilities reported by this mock.
    ///
    /// The default is [`DFlags::default`], matching a modern OTP peer.
    pub fn with_negotiated_flags(mut self, flags: DFlags) -> Self {
        self.negotiated_flags = flags;
        self
    }

    /// Build a `MockAdapter` and return a shared handle to the
    /// recorded-sends vector.
    ///
    /// Each subsequent `send` call appends one entry to `sent`; each
    /// subsequent `poll` pops one reply from `replies` and delivers it
    /// as an `AliasSend` carrying the alias extracted from the most
    /// recent `RegSend`. If the queue is empty, `poll` returns `[]`.
    pub fn new(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Replies {
                pending_alias: None,
                replies: VecDeque::from(replies),
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` whose `send` always returns
    /// `Err(MockError("send failure"))`.
    ///
    /// Returned alongside the same `sent`-handle shape as
    /// [`MockAdapter::new`] so callers can swap one for the other
    /// without restructuring their test builders. The handle stays
    /// empty in practice (sends fail before reaching the recorder),
    /// but exists so the signatures line up.
    ///
    /// Use this for per-error-variant tests that need to assert the
    /// live wrapper surfaces an adapter-send failure as its own
    /// `Adapter(_)` error variant.
    pub fn failing() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Failing,
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that records one outgoing send and then
    /// emits [`DistEvent::Closed`] on the next `poll`, modelling a dist
    /// channel closing mid-RPC. The companion [`Rpc::on_event`] handles
    /// `Closed` by calling [`Rpc::on_disconnect`] internally, so the
    /// caller's next `Rpc::poll(pending_id)` returns
    /// [`Status::Unknown`] and `drive_pending`-style loops surface
    /// `NodeDown`.
    ///
    /// Use for tests covering the `Status::Unknown -> NodeDown`
    /// routing path in a live wrapper.
    ///
    /// [`Rpc::on_event`]: erly_dist::rpc::Rpc::on_event
    /// [`Rpc::on_disconnect`]: erly_dist::rpc::Rpc::on_disconnect
    /// [`Status::Unknown`]: erly_dist::rpc::Status::Unknown
    pub fn dropping_after_send() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::DroppingAfterSend {
                closed_emitted: false,
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that emits [`DistEvent::Closed`] on the
    /// first `poll`, unconditionally -- no prior `send` required.
    ///
    /// Distinct from [`MockAdapter::dropping_after_send`]: that
    /// constructor predicates the close event on a send having fired,
    /// which suits RPC-style callers that always send before polling.
    /// This constructor fires `Closed` on the first poll regardless,
    /// which suits pool-style callers (e.g. `erly-dist-pool-blocking`) that
    /// drive owned adapters via `poll` in their lifecycle loop without
    /// calling `send` on the adapter being closed. `send` silently
    /// records into `sent` so non-pool callers that send before
    /// polling still get a usable handle.
    ///
    /// Subsequent polls return `[]`. The close carries
    /// [`NodeDownReason::ConnectionClosed`]; use
    /// [`MockAdapter::closing_with_reason`] to model a different reason.
    pub fn closing() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        Self::closing_with_reason(NodeDownReason::ConnectionClosed)
    }

    /// Like [`MockAdapter::closing`] but the emitted [`DistEvent::Closed`]
    /// carries `reason`. Lets pool-style callers assert that an OTP
    /// nodedown reason (e.g. `NetTickTimeout`) maps onto the right
    /// caller-facing down-reason.
    pub fn closing_with_reason(reason: NodeDownReason) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Closing {
                closed_emitted: false,
                reason,
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` whose every `poll` emits a single
    /// [`DistEvent::Tick`], modelling a healthy idle peer that sends
    /// periodic dist ticks without application traffic.
    ///
    /// Pool-style callers (`erly-dist-pool-blocking`) use this to assert that
    /// inbound ticks register as liveness -- e.g. that a peer ticking
    /// faster than the periodic-liveness-probe interval is never probed.
    /// `send` silently records into `sent`.
    pub fn ticking() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Ticking,
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that delivers one inbound `'$gen_call'`
    /// envelope addressed to `target` on the first `poll`, then returns
    /// `[]` on all subsequent polls.
    ///
    /// **Caller test pattern.** The caller calls `Node::poll`, which
    /// returns a `NodeEvent::GenCall { envelope, .. }` (or routes through a
    /// mailbox subscription); the test then calls `Node::reply_gen_call` with
    /// the envelope and the expected reply term. That call dispatches either a
    /// `DistMessage::AliasSend` (OTP 24+ alias path) or a `DistMessage::Send`
    /// (legacy mref path) back through the adapter's `send`, which records it
    /// in the shared `sent` handle. The test then asserts against `sent`.
    ///
    /// **4-tuple return.** Returns `(adapter, sent, fabricated_from,
    /// fabricated_tag)`:
    ///
    /// - `sent` -- shared `Vec<DistMessage>` recording every `send` call.
    /// - `fabricated_from` -- the synthetic peer pid embedded as `From` in
    ///   the envelope's `{From, Tag}` pair. `reply_gen_call` routes via this
    ///   pid's node name to find the dist connection, so the caller does not
    ///   normally need to inspect it beyond asserting the reply target.
    /// - `fabricated_tag` -- the alias `[alias | Ref]` cons cell embedded as
    ///   `Tag`. For the OTP 24+ alias path the caller's
    ///   `Node::reply_gen_call` sends back a `DistMessage::AliasSend` whose
    ///   `alias` field matches the `Ref` inside this list; the test can assert
    ///   the captured reply by destructuring `sent`.
    ///
    /// **Wire shape.** `poll` emits
    /// `DistEvent::Message(Box<DistMessage::RegSend { from, to_name: target,
    /// message: {'$gen_call', {From, [alias | Tag]}, payload}, trace_token:
    /// None }>)`. The `from` (dist-layer pid) and the envelope `From` are the
    /// same fabricated pid. Uses op 6 (`DOP_REG_SEND`), not op 16
    /// (`DOP_REG_SEND_TT`); `trace_token` is always `None`. The alias path
    /// (`[alias | Ref]`) is the modern OTP 24+ shape per `gen.erl:254` --
    /// `Node::reply_gen_call` handles both paths, but the mock picks the
    /// modern path so tests exercise the primary code route.
    ///
    /// **Fabricated identity.** The synthetic peer pid uses node
    /// `mockpeer@nohost` with creation 1; the alias ref uses the same node
    /// name with creation 1 and ids `[1, 2, 3]`. Both are deterministic so
    /// tests can pin them in assertions.
    ///
    /// **`send` behaviour.** Silently records every outgoing `DistMessage`
    /// into `sent`. No alias is captured and no reply is synthesised; the test
    /// asserts the recorded messages directly.
    ///
    /// **One-shot.** The first `poll` emits the `RegSend` event; all
    /// subsequent polls return `[]`.
    pub fn with_inbound_call(
        target: Atom,
        payload: Term,
    ) -> (Self, Arc<Mutex<Vec<DistMessage>>>, Pid, Term) {
        let mock_node = atom("mockpeer@nohost");

        // Fabricate a stable peer pid: mockpeer@nohost, id=100, serial=0, creation=1.
        let from_pid = Pid::new(mock_node.clone(), 100, 0, 1);

        // Fabricate a stable alias ref: mockpeer@nohost, creation=1, ids=[1,2,3].
        let tag_ref = Ref::new(mock_node, 1, &[1, 2, 3]).expect("valid ref ids");

        // OTP 24+ alias tag: [alias | Ref] (improper list).
        let tag_term = Term::List {
            elements: vec![Term::Atom(atom("alias"))],
            tail: Box::new(Term::Reference(tag_ref.clone())),
        };

        // '$gen_call' envelope: {'$gen_call', {From, Tag}, Payload}.
        let envelope = Term::Tuple(vec![
            Term::Atom(atom("$gen_call")),
            Term::Tuple(vec![Term::Pid(from_pid.clone()), tag_term.clone()]),
            payload,
        ]);

        let message = DistMessage::RegSend {
            from: from_pid.clone(),
            to_name: target,
            message: envelope,
            trace_token: None,
        };

        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::InboundCall {
                pending: Some(Box::new(message)),
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent, from_pid, tag_term)
    }

    /// Build a `MockAdapter` that replies from `replies` until a `poll`
    /// finds the queue empty after a recorded send, then emits
    /// [`DistEvent::Closed`] exactly once (a send captures an alias only
    /// while replies remain; with no recorded send, polls return `[]`).
    ///
    /// Use for testing the orphan-aware error path of multi-RPC
    /// install flows: the first N RPCs of the sequence complete
    /// normally, the final (orphan-zone) RPC's reply is lost to a
    /// dist-channel close, and the caller is expected to surface
    /// its "orphan with disconnect-fired" error variant.
    pub fn replies_then_drop(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::RepliesThenDrop {
                pending_alias: None,
                replies: VecDeque::from(replies),
                closed_emitted: false,
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` whose sends debit an internal poll budget,
    /// modelling a peer whose sends need several polls to settle.
    ///
    /// **Counter semantics.** Each `send` adds `per_send_polls` to the
    /// internal `pending_polls` counter; each `poll` decrements it by 1
    /// (saturating). `poll` always returns `[]`: the counter is internal
    /// bookkeeping with no poll-observable event, so a caller bounds its
    /// own drain loop with its own deadline or budget rather than any
    /// completion signal from this adapter (the `Adapter::send` signature
    /// is synchronous, so latency is expressed as poll-count rather than
    /// wall-time blocking).
    ///
    /// **Accumulation.** Two sends with `per_send_polls = 3` leave
    /// `pending_polls = 6`. Polls saturate at zero. `send` always records
    /// into `sent` and returns `Ok(())`.
    ///
    /// **`per_send_polls = 0`.** The counter stays at zero after each
    /// send; the first `poll` observes `pending_polls == 0` without
    /// decrementing it (saturating-sub from zero is zero). Models a
    /// peer whose sends drain immediately.
    pub fn with_slow_drain(per_send_polls: u32) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::SlowDrain {
                per_send_polls,
                pending_polls: 0,
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that delivers messages addressed to N
    /// local pids in a single `poll`, for `erly-node-blocking`
    /// mailbox-routing tests. Distinctness of the supplied pids is a
    /// caller-owned test condition: the constructor delivers exactly the
    /// pairs it is given.
    ///
    /// **Caller test pattern.** Construct with a `Vec<(Pid, Term)>`
    /// where each pair is a destination pid and its message. Call
    /// `poll` once; it returns all N `DistEvent::Message` events in
    /// order. The caller routes each message to the right `Mailbox`
    /// and the test asserts each `Mailbox` observed only its own
    /// subset. Subsequent polls return `[]`.
    ///
    /// **Wire shape.** Each `(to, message)` pair emits
    /// `DistEvent::Message(Box<DistMessage::Send { to, message,
    /// trace_token: None }>)`, corresponding to OTP `DOP_SEND` (op 2),
    /// wire shape `{2, Unused, ToPid}` + payload. Reference:
    /// `erl_dist_protocol.md` `SEND` / `SEND_TT`. `trace_token` is
    /// always `None` -- op 2, not op 12 (`DOP_SEND_TT`). Use a
    /// purpose-built test to exercise the trace-token path.
    ///
    /// **`send` behaviour.** Silently records into the shared `sent`
    /// handle; no alias is captured. This mode does not model an RPC
    /// scenario, so there is no reply-synthesising step.
    ///
    /// **One-shot, all-at-once.** The first `poll` drains the entire
    /// `pairs` vec and returns all N events in one batch; subsequent
    /// polls return `[]`. An empty `pairs` input yields `[]` on every
    /// poll.
    pub fn with_fanout(pairs: Vec<(Pid, Term)>) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::Fanout {
                pending: Some(pairs),
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }

    /// Build a `MockAdapter` that emits one [`DistMessage::Exit`] signal on
    /// the first `poll`, then returns `[]` on all subsequent polls.
    ///
    /// **Caller test pattern.** Lets `erly-node-blocking` / `erly-rpc`
    /// subscription tests verify `trap_exit = true` vs `trap_exit = false`
    /// caller-side routing without booting a real OTP peer. The test
    /// constructs `MockAdapter::with_exit(from_pid, to_pid, reason)`, calls
    /// `poll`, then asserts the caller's handler received (or propagated)
    /// the exit signal correctly.
    ///
    /// **Wire shape.** `DistMessage::Exit { from, to, reason, trace_token }`
    /// corresponds to OTP `DOP_EXIT` (op 3), 4-tuple
    /// `{3, FromPid, ToPid, Reason}`. Reference:
    /// `erl_dist_protocol.md` `EXIT` / `EXIT_TT`. The `trace_token` is
    /// always `None` here -- op 3, not op 13 (`DOP_EXIT_TT`). Use a
    /// purpose-built test if you need to exercise the trace-token path.
    ///
    /// **`send` behaviour.** Silently records into the shared `sent`
    /// handle; no alias is captured. This mode does not model an RPC
    /// scenario, so there is no reply-synthesising step.
    ///
    /// **One-shot.** The first `poll` emits the exit event; all subsequent
    /// polls return `[]`.
    ///
    /// **Signature choice.** Three-arg `(from, to, reason)` rather than
    /// a two-arg shape because:
    /// (a) the wire `Exit` variant carries all three fields,
    /// (b) caller tests need control over the `to` slot to assert their
    ///     subscription-routing logic,
    /// (c) it matches the pattern used by other modes that wrap
    ///     multi-field `DistMessage` variants (e.g. `RegSend`).
    pub fn with_exit(from: Pid, to: Pid, reason: Term) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            mode: Mode::WithExit {
                pending: Some((from, to, reason)),
            },
            negotiated_flags: DFlags::default(),
        };
        (adapter, sent)
    }
}

#[cfg(test)]
impl MockAdapter {
    /// Returns the current `pending_polls` counter for [`Mode::SlowDrain`].
    ///
    /// Only available in `#[cfg(test)]`. Panics if called on a non-`SlowDrain`
    /// adapter.
    pub fn _test_pending_polls(&self) -> u32 {
        match &self.mode {
            Mode::SlowDrain { pending_polls, .. } => *pending_polls,
            _ => panic!("_test_pending_polls called on non-SlowDrain adapter"),
        }
    }
}

impl Adapter for MockAdapter {
    type Error = MockError;
    type Waker = MockWaker;

    fn waker(&self) -> MockWaker {
        MockWaker
    }

    fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        match &mut self.mode {
            Mode::Failing => Err(MockError("send failure")),
            Mode::Replies { pending_alias, .. } => {
                *pending_alias = extract_alias(&msg);
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::DroppingAfterSend { closed_emitted } => {
                // Match real `DistConnection::send`: once the close has been
                // signalled to the caller (via the prior poll's `Closed`
                // event), subsequent sends fail immediately rather than
                // hanging in a drive loop waiting for a reply that will
                // never come. See `erly-dist::blocking::connection`'s
                // `send`, which returns `DistBlockingError::Closed` when
                // the socket has been taken.
                if *closed_emitted {
                    return Err(MockError("send after channel close"));
                }
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::Closing { closed_emitted, .. } => {
                if *closed_emitted {
                    return Err(MockError("send after channel close"));
                }
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::Ticking => {
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::WithExit { .. } => {
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::Fanout { .. } => {
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::SlowDrain {
                per_send_polls,
                pending_polls,
            } => {
                self.sent.lock().unwrap().push(msg);
                *pending_polls = pending_polls.saturating_add(*per_send_polls);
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
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::InboundCall { .. } => {
                // Capture the caller's reply without synthesising anything back.
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
        }
    }

    /// Diverges from real `Adapter` impls in several intentional ways:
    ///
    /// **Blocks when idle.** When a mode has no event ready (empty reply
    /// queue, post-close, etc.), `poll` sleeps for `timeout` before returning
    /// `Ok(vec![])`. This mirrors real `DistConnection::poll`, which blocks
    /// until I/O arrives or the timeout fires. Without the sleep, pool-style
    /// callers whose worker threads call `poll` in a tight loop would
    /// busy-spin at full CPU speed, starving sibling workers and causing
    /// non-deterministic event-ordering races under parallel test load.
    /// `timeout == Duration::ZERO` skips the sleep so `poll_events(ZERO)`
    /// callers remain non-blocking.
    ///
    /// **Modes that return events return immediately.** When an event IS
    /// available (pending reply, Tick, first Closed, one-shot message),
    /// `poll` returns it without sleeping. The sleep only applies to the
    /// "nothing to return right now" path.
    ///
    /// **Never returns `Err(PeerNotResponding)`.** Real
    /// `DistConnection::poll` returns `Err(PeerNotResponding)` when no
    /// inbound data arrives within `net_ticktime`. The mock has no clock
    /// and no tick machinery; callers that test the `PeerNotResponding`
    /// path need a real connection or a purpose-built stub.
    ///
    /// **Never emits `BadFrame`.** Real `poll` can surface decode errors
    /// (including unknown or obsolete opcodes) as `DistEvent::BadFrame { .. }`
    /// (fatal, followed by `Closed`). The mock only emits `Message`, `Tick`,
    /// and `Closed`. Tests for `BadFrame` require a real connection.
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
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        match &mut self.mode {
            Mode::Failing => idle(timeout),
            Mode::Ticking => Ok(vec![DistEvent::Tick]),
            Mode::WithExit { pending } => {
                let Some((from, to, reason)) = pending.take() else {
                    return idle(timeout);
                };
                Ok(vec![DistEvent::Message(Box::new(DistMessage::Exit {
                    from,
                    to,
                    reason,
                    trace_token: None,
                }))])
            }
            Mode::Fanout { pending } => {
                let Some(pairs) = pending.take() else {
                    return idle(timeout);
                };
                let events = pairs
                    .into_iter()
                    .map(|(to, message)| {
                        DistEvent::Message(Box::new(DistMessage::Send {
                            to,
                            message,
                            trace_token: None,
                        }))
                    })
                    .collect();
                Ok(events)
            }
            Mode::DroppingAfterSend { closed_emitted } => {
                if !*closed_emitted && !self.sent.lock().unwrap().is_empty() {
                    *closed_emitted = true;
                    Ok(vec![DistEvent::Closed {
                        reason: NodeDownReason::ConnectionClosed,
                    }])
                } else {
                    idle(timeout)
                }
            }
            Mode::Closing {
                closed_emitted,
                reason,
            } => {
                if !*closed_emitted {
                    *closed_emitted = true;
                    Ok(vec![DistEvent::Closed {
                        reason: reason.clone(),
                    }])
                } else {
                    idle(timeout)
                }
            }
            Mode::SlowDrain { pending_polls, .. } => {
                *pending_polls = pending_polls.saturating_sub(1);
                idle(timeout)
            }
            Mode::InboundCall { pending } => {
                let Some(msg) = pending.take() else {
                    return idle(timeout);
                };
                Ok(vec![DistEvent::Message(msg)])
            }
            Mode::Replies {
                pending_alias,
                replies,
            } => {
                let r = synthesise_alias_reply(pending_alias, replies)?;
                if r.is_empty() {
                    return idle(timeout);
                }
                Ok(r)
            }
            Mode::RepliesThenDrop {
                pending_alias,
                replies,
                closed_emitted,
            } => {
                if !replies.is_empty() {
                    let r = synthesise_alias_reply(pending_alias, replies)?;
                    if r.is_empty() {
                        return idle(timeout);
                    }
                    Ok(r)
                } else if !*closed_emitted && !self.sent.lock().unwrap().is_empty() {
                    *closed_emitted = true;
                    Ok(vec![DistEvent::Closed {
                        reason: NodeDownReason::ConnectionClosed,
                    }])
                } else {
                    idle(timeout)
                }
            }
        }
    }
}

/// Sleep for `timeout` (if non-zero) then return `Ok(vec![])`.
///
/// Called by `MockAdapter::poll` when a mode has no event ready. The sleep
/// makes the mock behave like a real blocking adapter: the caller blocks for
/// the requested timeout rather than spinning at full CPU speed.
fn idle(timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
    if !timeout.is_zero() {
        std::thread::sleep(timeout);
    }
    Ok(vec![])
}

/// Synthesise one `AliasSend` reply from the queue.
///
/// Peeks the alias FIRST; only consumes the reply if the alias is already
/// captured. Mirroring the async sibling's approach: in the blocking mock
/// the send fires before poll, so the alias is always available when there
/// are replies. But defensive ordering prevents a lost reply if a caller
/// calls poll before send (in which case we simply return `[]` and leave
/// the reply queued for the next poll after send fires).
fn synthesise_alias_reply(
    pending_alias: &mut Option<(Ref, Pid)>,
    replies: &mut VecDeque<Term>,
) -> Result<Vec<DistEvent>, MockError> {
    let Some((alias, from)) = pending_alias.take() else {
        return Ok(vec![]);
    };
    let Some(reply_term) = replies.pop_front() else {
        // Alias captured but queue empty (shouldn't happen in well-formed
        // tests). Put the alias back so the most recent send's captured
        // state is preserved. Reply queues are fixed at construction time
        // and cannot refill; a later send simply overwrites the slot.
        *pending_alias = Some((alias, from));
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
/// dist message produced by `erly-rpc`.
///
/// Matches two shapes:
///
/// - `RegSend` -- registered-name `gen_server_call`. The dist-layer
///   `from` field carries the sender pid; the alias is in the payload
///   at `{label, {From, [Tag | AliasRef]}, Request}[1][1].tail`.
///
/// - `Send` -- pid-targeted `gen_server_call`
///   (`GenServerTarget::Pid`). There is no dist-layer `from` field;
///   the sender pid is embedded in the message body at
///   `{'$gen_call', {From, [Tag | AliasRef]}, Request}[1][0]`.
///   Both the alias and the `from` pid are extracted from the body.
///
/// Returns `None` for any other shape (so an envelope this helper
/// does not understand is dropped silently and `poll` returns `[]`,
/// mirroring the original per-crate helper's behaviour).
pub fn extract_alias(msg: &DistMessage) -> Option<(Ref, Pid)> {
    let (from, message) = match msg {
        DistMessage::RegSend { from, message, .. } => (from.clone(), message),
        DistMessage::Send { message, .. } => {
            // The sender pid is embedded in the $gen_call envelope body:
            // message = {'$gen_call', {From, [alias | AliasRef]}, Request}
            // Extract From from message[1][0].
            let Term::Tuple(elems) = message else {
                return None;
            };
            let Term::Tuple(from_with_alias) = elems.get(1)? else {
                return None;
            };
            let Term::Pid(from_pid) = from_with_alias.first()? else {
                return None;
            };
            (from_pid.clone(), message)
        }
        _ => return None,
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
    Some((alias_ref.clone(), from))
}

// ---------------------------------------------------------------------------
// Test-fixture builders
// ---------------------------------------------------------------------------

/// Canonical test [`LocalCaller`] -- `erly@127.0.0.1`, creation = 1.
///
/// Matches what every per-crate duplicate used. A caller that needs
/// a different identity for a specific test constructs one inline; the
/// canonical default is plenty for the lifecycle and reply-unwrapping
/// suites every live-wrapper crate ships.
pub fn mock_local_caller() -> LocalCaller {
    LocalCaller::try_from_raw(
        NodeName::parse("erly@127.0.0.1").expect("valid node name"),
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

    use erly_dist::DistEvent;
    use erly_dist::blocking::Adapter;
    use erly_dist::rpc::{GenServerTarget, Rpc};
    use erly_etf::Term;

    use super::{MockAdapter, atom, mock_rpc};

    const NO_WAIT: Duration = Duration::ZERO;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// Build a `RegSend` carrying a proper `$gen_call` envelope by
    /// calling [`Rpc::gen_server_call`] on the caller-owned `rpc`.
    /// Returns the outgoing dist message; the pending id is discarded
    /// (these helpers only exercise the adapter, not reply correlation).
    fn make_named_call(rpc: &mut Rpc, target: &str, request: Term) -> erly_dist::DistMessage {
        let (_pending_id, msg) = rpc.gen_server_call(GenServerTarget::Named(atom(target)), request);
        msg
    }

    /// Build a `Send` carrying a proper `$gen_call` envelope for a
    /// pid-targeted call. Uses a dummy `nonode@nohost` pid as the target.
    fn make_pid_call(rpc: &mut Rpc, request: Term) -> erly_dist::DistMessage {
        use erly_dist::DistMessage;
        use erly_symbols::Pid;
        let target_pid = Pid::new(atom("nonode@nohost"), 0, 0, 1);
        let (_pending_id, msg) = rpc.gen_server_call(GenServerTarget::Pid(target_pid), request);
        assert!(matches!(msg, DistMessage::Send { .. }), "expected Send");
        msg
    }

    // -----------------------------------------------------------------------
    // Closing mode
    // -----------------------------------------------------------------------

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

    // -----------------------------------------------------------------------
    // Replies mode
    // -----------------------------------------------------------------------

    #[test]
    fn replies_mode_delivers_replies_in_queue_order() {
        let reply_a = Term::Atom(atom("reply_a"));
        let reply_b = Term::Atom(atom("reply_b"));
        let (mut adapter, sent) = MockAdapter::new(vec![reply_a.clone(), reply_b.clone()]);
        let mut rpc = mock_rpc();

        // First call: send RegSend, poll to receive AliasSend reply.
        let msg_a = make_named_call(&mut rpc, "server", Term::Atom(atom("req_a")));
        adapter.send(msg_a).expect("send ok");
        let events_a = adapter.poll(NO_WAIT).expect("poll ok");
        assert_eq!(events_a.len(), 1, "expected one event for reply_a");
        assert!(
            matches!(events_a[0], DistEvent::Message(_)),
            "expected Message event, got {events_a:?}"
        );

        // Second call: same sequence for reply_b.
        let msg_b = make_named_call(&mut rpc, "server", Term::Atom(atom("req_b")));
        adapter.send(msg_b).expect("send ok");
        let events_b = adapter.poll(NO_WAIT).expect("poll ok");
        assert_eq!(events_b.len(), 1, "expected one event for reply_b");
        assert!(
            matches!(events_b[0], DistEvent::Message(_)),
            "expected Message event, got {events_b:?}"
        );

        // Both sends should have been recorded.
        assert_eq!(sent.lock().unwrap().len(), 2, "expected two recorded sends");
    }

    #[test]
    fn replies_mode_empty_queue_yields_empty_events() {
        let (mut adapter, _sent) = MockAdapter::new(vec![]);
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).expect("send ok");
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert!(
            events.is_empty(),
            "expected no events with empty reply queue, got {events:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Failing mode
    // -----------------------------------------------------------------------

    #[test]
    fn failing_mode_send_returns_err() {
        let (mut adapter, sent) = MockAdapter::failing();
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        let result = adapter.send(msg);
        assert!(result.is_err(), "expected send to fail, got Ok");
        // Nothing should have been recorded (send fails before reaching recorder).
        assert!(
            sent.lock().unwrap().is_empty(),
            "sent handle should be empty"
        );
    }

    #[test]
    fn failing_mode_poll_yields_empty() {
        let (mut adapter, _sent) = MockAdapter::failing();
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert!(
            events.is_empty(),
            "expected empty events in Failing mode, got {events:?}"
        );
    }

    // -----------------------------------------------------------------------
    // DroppingAfterSend mode
    // -----------------------------------------------------------------------

    #[test]
    fn dropping_after_send_emits_closed_after_send() {
        let (mut adapter, _sent) = MockAdapter::dropping_after_send();
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).expect("send ok");
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert_eq!(events.len(), 1, "expected one event after send");
        assert!(
            matches!(events[0], DistEvent::Closed { .. }),
            "expected Closed, got {events:?}"
        );
    }

    #[test]
    fn dropping_after_send_no_send_no_close() {
        let (mut adapter, _sent) = MockAdapter::dropping_after_send();
        // Poll without a prior send: no close event yet.
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert!(
            events.is_empty(),
            "expected empty before any send, got {events:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Ticking mode
    // -----------------------------------------------------------------------

    #[test]
    fn ticking_mode_every_poll_yields_tick() {
        let (mut adapter, _sent) = MockAdapter::ticking();
        for _ in 0..3 {
            let events = adapter.poll(NO_WAIT).expect("poll ok");
            assert_eq!(events.len(), 1, "expected one event per poll");
            assert!(
                matches!(events[0], DistEvent::Tick),
                "expected Tick, got {events:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // RepliesThenDrop mode
    // -----------------------------------------------------------------------

    #[test]
    fn replies_then_drop_delivers_replies_then_closes() {
        let reply = Term::Atom(atom("ok_reply"));
        let (mut adapter, sent) = MockAdapter::replies_then_drop(vec![reply.clone()]);
        let mut rpc = mock_rpc();

        // First send: gets a reply.
        let msg1 = make_named_call(&mut rpc, "server", Term::Atom(atom("req_1")));
        adapter.send(msg1).expect("first send ok");
        let events1 = adapter.poll(NO_WAIT).expect("first poll ok");
        assert_eq!(events1.len(), 1, "expected reply event for first call");
        assert!(
            matches!(events1[0], DistEvent::Message(_)),
            "expected Message, got {events1:?}"
        );

        // Second send (N+1 = trailing): reply queue now empty; next poll yields Closed.
        let msg2 = make_named_call(&mut rpc, "server", Term::Atom(atom("req_2")));
        adapter.send(msg2).expect("trailing send ok");
        let events2 = adapter.poll(NO_WAIT).expect("trailing poll ok");
        assert_eq!(events2.len(), 1, "expected one event for trailing send");
        assert!(
            matches!(events2[0], DistEvent::Closed { .. }),
            "expected Closed after reply queue drained, got {events2:?}"
        );

        // Both sends recorded.
        assert_eq!(sent.lock().unwrap().len(), 2, "expected two recorded sends");
    }

    // -----------------------------------------------------------------------
    // WithExit mode
    // -----------------------------------------------------------------------

    #[test]
    fn with_exit_emits_one_exit_then_empty() {
        use erly_dist::DistMessage;
        use erly_symbols::Pid;

        let from = Pid::new(atom("peer@127.0.0.1"), 1, 0, 3);
        let to = Pid::new(atom("erly@127.0.0.1"), 2, 0, 1);
        let reason = Term::Atom(atom("shutdown"));

        let (mut adapter, _sent) = MockAdapter::with_exit(from.clone(), to.clone(), reason.clone());

        // First poll: one exit event.
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert_eq!(events.len(), 1, "expected one event on first poll");
        match &events[0] {
            DistEvent::Message(msg) => match msg.as_ref() {
                DistMessage::Exit {
                    from: f,
                    to: t,
                    reason: r,
                    trace_token,
                } => {
                    assert_eq!(f, &from, "from pid mismatch");
                    assert_eq!(t, &to, "to pid mismatch");
                    assert_eq!(r, &reason, "reason mismatch");
                    assert!(trace_token.is_none(), "trace_token should be None (op 3)");
                }
                other => panic!("expected DistMessage::Exit, got {other:?}"),
            },
            other => panic!("expected DistEvent::Message, got {other:?}"),
        }

        // Second poll: empty.
        let events2 = adapter.poll(NO_WAIT).expect("second poll ok");
        assert!(
            events2.is_empty(),
            "expected empty on subsequent poll, got {events2:?}"
        );
    }

    #[test]
    fn with_exit_send_is_silently_recorded() {
        use erly_symbols::Pid;

        let from = Pid::new(atom("peer@127.0.0.1"), 1, 0, 3);
        let to = Pid::new(atom("erly@127.0.0.1"), 2, 0, 1);
        let reason = Term::Atom(atom("kill"));

        let (mut adapter, sent) = MockAdapter::with_exit(from, to, reason);

        // Construct and send any DistMessage -- RegSend is convenient.
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).expect("send should succeed");

        // Recorded in the shared handle.
        assert_eq!(sent.lock().unwrap().len(), 1, "expected one recorded send");
    }

    #[test]
    fn with_exit_poll_still_works_after_send() {
        use erly_dist::DistMessage;
        use erly_symbols::Pid;

        let from = Pid::new(atom("peer@127.0.0.1"), 1, 0, 3);
        let to = Pid::new(atom("erly@127.0.0.1"), 2, 0, 1);
        let reason = Term::Atom(atom("normal"));

        let (mut adapter, _sent) = MockAdapter::with_exit(from, to, reason);

        // Send something first (caller may call send before polling).
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).expect("send ok");

        // Poll still delivers the exit event -- not gated on send state.
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert_eq!(events.len(), 1, "expected exit event after send");
        assert!(
            matches!(events[0], DistEvent::Message(ref m) if matches!(m.as_ref(), DistMessage::Exit { .. })),
            "expected DistMessage::Exit, got {events:?}"
        );
    }

    // -----------------------------------------------------------------------
    // WithInboundCall mode
    // -----------------------------------------------------------------------

    #[test]
    fn with_inbound_call_emits_gen_call_envelope_on_first_poll() {
        use erly_dist::DistMessage;

        let target = atom("my_server");
        let payload = Term::Atom(atom("do_something"));

        let (mut adapter, _sent, fabricated_from, fabricated_tag) =
            MockAdapter::with_inbound_call(target.clone(), payload.clone());

        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert_eq!(events.len(), 1, "expected one event on first poll");

        match &events[0] {
            DistEvent::Message(msg) => match msg.as_ref() {
                DistMessage::RegSend {
                    from,
                    to_name,
                    message,
                    trace_token,
                } => {
                    assert_eq!(from, &fabricated_from, "dist-layer from pid mismatch");
                    assert_eq!(to_name, &target, "to_name mismatch");
                    assert!(trace_token.is_none(), "trace_token should be None (op 6)");

                    // Verify envelope shape: {'$gen_call', {From, Tag}, Payload}.
                    match message {
                        Term::Tuple(elems) if elems.len() == 3 => {
                            assert_eq!(
                                elems[0],
                                Term::Atom(atom("$gen_call")),
                                "first element must be '$gen_call'"
                            );
                            match &elems[1] {
                                Term::Tuple(from_tag) if from_tag.len() == 2 => {
                                    assert_eq!(
                                        from_tag[0],
                                        Term::Pid(fabricated_from.clone()),
                                        "envelope From pid mismatch"
                                    );
                                    assert_eq!(
                                        from_tag[1], fabricated_tag,
                                        "envelope Tag mismatch"
                                    );
                                }
                                other => panic!("expected {{From, Tag}} 2-tuple, got {other:?}"),
                            }
                            assert_eq!(elems[2], payload, "payload mismatch");
                        }
                        other => panic!("expected 3-tuple message, got {other:?}"),
                    }
                }
                other => panic!("expected DistMessage::RegSend, got {other:?}"),
            },
            other => panic!("expected DistEvent::Message, got {other:?}"),
        }
    }

    #[test]
    fn with_inbound_call_subsequent_polls_empty() {
        let (mut adapter, _sent, _, _) =
            MockAdapter::with_inbound_call(atom("server"), Term::Atom(atom("req")));

        // First poll: consumes the pending message.
        let events1 = adapter.poll(NO_WAIT).expect("first poll ok");
        assert_eq!(events1.len(), 1, "expected one event on first poll");

        // Second and third polls: empty.
        let events2 = adapter.poll(NO_WAIT).expect("second poll ok");
        assert!(
            events2.is_empty(),
            "expected empty on second poll, got {events2:?}"
        );
        let events3 = adapter.poll(NO_WAIT).expect("third poll ok");
        assert!(
            events3.is_empty(),
            "expected empty on third poll, got {events3:?}"
        );
    }

    #[test]
    fn with_inbound_call_send_captures_reply() {
        use erly_dist::DistMessage;
        use erly_symbols::Ref;

        let (mut adapter, sent, fabricated_from, _fabricated_tag) =
            MockAdapter::with_inbound_call(atom("server"), Term::Atom(atom("get_state")));

        // Simulate what Node::reply_gen_call sends: an AliasSend carrying
        // the reply. (Real code sends this; we hand-roll it here to verify
        // the send path captures it without a full Node setup.)
        let reply_ref = Ref::new(atom("mockpeer@nohost"), 1, &[1, 2, 3]).unwrap();
        let alias_term = Term::List {
            elements: vec![Term::Atom(atom("alias"))],
            tail: Box::new(Term::Reference(reply_ref.clone())),
        };
        let reply_payload = Term::Atom(atom("idle"));
        let reply_message = Term::Tuple(vec![alias_term, reply_payload]);
        let reply_msg = DistMessage::AliasSend {
            from: fabricated_from,
            alias: reply_ref,
            message: reply_message,
            trace_token: None,
        };

        adapter.send(reply_msg).expect("send ok");

        let recorded = sent.lock().unwrap();
        assert_eq!(recorded.len(), 1, "expected one recorded reply");
        assert!(
            matches!(recorded[0], DistMessage::AliasSend { .. }),
            "expected AliasSend in sent, got {:?}",
            recorded[0]
        );
    }

    #[test]
    fn with_inbound_call_envelope_is_three_tuple_with_gen_call_atom() {
        // Structural assertion: the envelope is a proper 3-tuple with
        // '$gen_call' atom at position 0, without exercising reply routing.
        use erly_dist::DistMessage;

        let (mut adapter, _sent, _, _) =
            MockAdapter::with_inbound_call(atom("target"), Term::Integer(42));

        let events = adapter.poll(NO_WAIT).expect("poll ok");
        let event = events.into_iter().next().expect("expected an event");
        match event {
            DistEvent::Message(msg) => match *msg {
                DistMessage::RegSend { message, .. } => {
                    let Term::Tuple(elems) = &message else {
                        panic!("message is not a tuple");
                    };
                    assert_eq!(elems.len(), 3, "expected 3-tuple envelope");
                    assert_eq!(
                        elems[0],
                        Term::Atom(atom("$gen_call")),
                        "element 0 must be '$gen_call'"
                    );
                    // element 1 is {From, Tag}, element 2 is the payload.
                    assert!(
                        matches!(&elems[1], Term::Tuple(ft) if ft.len() == 2),
                        "element 1 must be a 2-tuple {{From, Tag}}"
                    );
                    assert_eq!(elems[2], Term::Integer(42), "element 2 is the payload");
                }
                other => panic!("expected RegSend, got {other:?}"),
            },
            other => panic!("expected DistEvent::Message, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // WithFanout mode
    // -----------------------------------------------------------------------

    #[test]
    fn with_fanout_emits_all_events_on_first_poll_then_empty() {
        use erly_dist::DistMessage;
        use erly_symbols::Pid;

        let pid_a = Pid::new(atom("erly@127.0.0.1"), 1, 0, 1);
        let pid_b = Pid::new(atom("erly@127.0.0.1"), 2, 0, 1);
        let pid_c = Pid::new(atom("erly@127.0.0.1"), 3, 0, 1);
        let msg_a = Term::Atom(atom("msg_a"));
        let msg_b = Term::Atom(atom("msg_b"));
        let msg_c = Term::Atom(atom("msg_c"));

        let pairs = vec![
            (pid_a.clone(), msg_a.clone()),
            (pid_b.clone(), msg_b.clone()),
            (pid_c.clone(), msg_c.clone()),
        ];
        let (mut adapter, _sent) = MockAdapter::with_fanout(pairs);

        // First poll: all three events in order.
        let events = adapter.poll(NO_WAIT).expect("first poll ok");
        assert_eq!(events.len(), 3, "expected 3 events on first poll");

        match &events[0] {
            DistEvent::Message(m) => match m.as_ref() {
                DistMessage::Send {
                    to,
                    message,
                    trace_token,
                } => {
                    assert_eq!(to, &pid_a, "event[0] to mismatch");
                    assert_eq!(message, &msg_a, "event[0] message mismatch");
                    assert!(
                        trace_token.is_none(),
                        "event[0] trace_token should be None (op 2)"
                    );
                }
                other => panic!("expected DistMessage::Send at [0], got {other:?}"),
            },
            other => panic!("expected DistEvent::Message at [0], got {other:?}"),
        }
        match &events[1] {
            DistEvent::Message(m) => match m.as_ref() {
                DistMessage::Send { to, message, .. } => {
                    assert_eq!(to, &pid_b, "event[1] to mismatch");
                    assert_eq!(message, &msg_b, "event[1] message mismatch");
                }
                other => panic!("expected DistMessage::Send at [1], got {other:?}"),
            },
            other => panic!("expected DistEvent::Message at [1], got {other:?}"),
        }
        match &events[2] {
            DistEvent::Message(m) => match m.as_ref() {
                DistMessage::Send { to, message, .. } => {
                    assert_eq!(to, &pid_c, "event[2] to mismatch");
                    assert_eq!(message, &msg_c, "event[2] message mismatch");
                }
                other => panic!("expected DistMessage::Send at [2], got {other:?}"),
            },
            other => panic!("expected DistEvent::Message at [2], got {other:?}"),
        }

        // Second poll: empty.
        let events2 = adapter.poll(NO_WAIT).expect("second poll ok");
        assert!(
            events2.is_empty(),
            "expected empty on subsequent poll, got {events2:?}"
        );
    }

    #[test]
    fn with_fanout_empty_input_yields_empty_polls() {
        let (mut adapter, _sent) = MockAdapter::with_fanout(vec![]);

        // First poll: empty even though it hasn't been called before.
        let events1 = adapter.poll(NO_WAIT).expect("first poll ok");
        assert!(
            events1.is_empty(),
            "expected empty on first poll with empty input, got {events1:?}"
        );

        // Second poll: still empty.
        let events2 = adapter.poll(NO_WAIT).expect("second poll ok");
        assert!(
            events2.is_empty(),
            "expected empty on second poll with empty input, got {events2:?}"
        );
    }

    #[test]
    fn with_fanout_send_is_silently_recorded() {
        use erly_symbols::Pid;

        let pid = Pid::new(atom("erly@127.0.0.1"), 1, 0, 1);
        let (mut adapter, sent) = MockAdapter::with_fanout(vec![(pid, Term::Atom(atom("hello")))]);

        // Send a DistMessage -- should record silently.
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).expect("send should succeed");

        assert_eq!(sent.lock().unwrap().len(), 1, "expected one recorded send");
    }

    // -----------------------------------------------------------------------
    // WithSlowDrain mode
    // -----------------------------------------------------------------------

    #[test]
    fn with_slow_drain_zero_polls_drains_immediately() {
        // per_send_polls = 0: pending_polls stays 0 after send; no
        // decrement budget is needed -- the first poll observes 0.
        let (mut adapter, sent) = MockAdapter::with_slow_drain(0);
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).expect("send ok");
        assert_eq!(sent.lock().unwrap().len(), 1, "message should be recorded");
        // One poll should still return empty (no events in this mode).
        let events = adapter.poll(NO_WAIT).expect("poll ok");
        assert!(events.is_empty(), "expected empty events, got {events:?}");
        // Counter stays at 0 (saturating-sub from 0 is 0).
        assert_eq!(
            adapter._test_pending_polls(),
            0,
            "pending_polls should remain 0 after zero-budget send + poll"
        );
    }

    #[test]
    fn with_slow_drain_three_polls_per_send() {
        // Each send adds 3 to pending_polls; each poll decrements by 1.
        let (mut adapter, sent) = MockAdapter::with_slow_drain(3);
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).expect("send ok");
        assert_eq!(sent.lock().unwrap().len(), 1, "message recorded after send");
        assert_eq!(
            adapter._test_pending_polls(),
            3,
            "pending_polls should be 3 after one send with per_send_polls=3"
        );
        // Three polls drain the counter.
        for i in (0..3).rev() {
            let events = adapter.poll(NO_WAIT).expect("poll ok");
            assert!(events.is_empty(), "poll should return [] in SlowDrain mode");
            assert_eq!(
                adapter._test_pending_polls(),
                i,
                "pending_polls should be {i} after {} poll(s)",
                3 - i
            );
        }
    }

    #[test]
    fn with_slow_drain_two_sends_accumulate() {
        // Two sends with per_send_polls=2 add 4 total; 3 polls leave 1.
        let (mut adapter, sent) = MockAdapter::with_slow_drain(2);
        let mut rpc = mock_rpc();
        let msg_a = make_named_call(&mut rpc, "server", Term::Atom(atom("req_a")));
        let msg_b = make_named_call(&mut rpc, "server", Term::Atom(atom("req_b")));
        adapter.send(msg_a).expect("first send ok");
        adapter.send(msg_b).expect("second send ok");
        assert_eq!(sent.lock().unwrap().len(), 2, "both messages recorded");
        assert_eq!(
            adapter._test_pending_polls(),
            4,
            "pending_polls should be 4 after two sends with per_send_polls=2"
        );
        for _ in 0..3 {
            let events = adapter.poll(NO_WAIT).expect("poll ok");
            assert!(events.is_empty(), "poll should always return []");
        }
        assert_eq!(
            adapter._test_pending_polls(),
            1,
            "pending_polls should be 1 after 3 polls from budget of 4"
        );
    }

    #[test]
    fn with_slow_drain_send_records_message() {
        let (mut adapter, sent) = MockAdapter::with_slow_drain(5);
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("my_request")));
        // The recorded envelope must equal the sent message, not merely
        // share its variant (the original is moved into `send`).
        let expected = msg.clone();
        adapter.send(msg).expect("send ok");
        let recorded = sent.lock().unwrap();
        assert_eq!(recorded.len(), 1, "expected one recorded send");
        assert_eq!(
            &recorded[0], &expected,
            "recorded message should equal the sent RegSend envelope"
        );
    }

    // -----------------------------------------------------------------------
    // extract_alias: pid-targeted Send
    // -----------------------------------------------------------------------

    #[test]
    fn extract_alias_handles_pid_targeted_send() {
        use super::extract_alias;
        use erly_dist::DistMessage;

        let mut rpc = mock_rpc();
        let msg = make_pid_call(&mut rpc, Term::Atom(atom("request")));
        let result = extract_alias(&msg);
        assert!(
            result.is_some(),
            "extract_alias should succeed for DistMessage::Send, got None"
        );
        // Verify it doesn't match the RegSend-only path either.
        let non_send = DistMessage::Send {
            to: erly_symbols::Pid::new(atom("nonode@nohost"), 0, 0, 1),
            message: Term::Atom(atom("not_a_gen_call")),
            trace_token: None,
        };
        assert!(
            extract_alias(&non_send).is_none(),
            "extract_alias on non-gen_call Send should return None"
        );
    }

    #[test]
    fn extract_alias_handles_regsend() {
        // Named-target `$gen_call` produces a `RegSend`; the `from` pid comes
        // from the dist envelope's own field, not the embedded body, but the
        // alias still lives at `message[1][1]` (tail of the alias list).
        use super::extract_alias;
        use erly_dist::DistMessage;

        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("request")));
        assert!(
            matches!(msg, DistMessage::RegSend { .. }),
            "named target should produce RegSend"
        );
        let (alias, from) = extract_alias(&msg).expect("extract_alias should succeed for RegSend");
        // Two exact predicates over the outgoing envelope's own positions:
        // the sender must be the envelope's dist-level from-field AND the
        // reply-to pid embedded in the body, and the alias must be the exact
        // reference at `{label, {From, [Tag | Alias]}, Request}[1][1]`'s tail.
        let DistMessage::RegSend {
            from: dist_from,
            message,
            ..
        } = &msg
        else {
            panic!("named target should produce RegSend");
        };
        assert_eq!(
            &from, dist_from,
            "extracted sender must be the RegSend dist-level from-field"
        );
        let Term::Tuple(elems) = message else {
            panic!("$gen_call body must be a tuple, got {message:?}");
        };
        let Some(Term::Tuple(from_with_alias)) = elems.get(1) else {
            panic!("$gen_call position 1 must be the {{From, Tag}} pair, got {elems:?}");
        };
        let Some(Term::Pid(reply_to)) = from_with_alias.first() else {
            panic!("reply-to position must be a pid, got {from_with_alias:?}");
        };
        assert_eq!(
            &from, reply_to,
            "dist-level sender must match the body's embedded reply-to pid"
        );
        let Some(Term::List { elements, tail }) = from_with_alias.get(1) else {
            panic!("tag position must be the alias list, got {from_with_alias:?}");
        };
        assert_eq!(
            elements.len(),
            1,
            "alias list must hold exactly the tag, got {elements:?}"
        );
        let Term::Reference(embedded_alias) = tail.as_ref() else {
            panic!("alias tail must be a reference, got {tail:?}");
        };
        assert_eq!(
            &alias, embedded_alias,
            "extracted alias must be the body's exact tail reference"
        );
    }
}
