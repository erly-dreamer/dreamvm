//! Async mock adapter for unit tests of crates generic over
//! [`erly_dist::AsyncAdapter`].
//!
//! [`MockAsyncAdapter`] mirrors [`crate::otp_harness::mock::MockAdapter`] but
//! implements [`erly_dist::AsyncAdapter`] -- the runtime-neutral async trait
//! generated from `LocalAsyncAdapter` by `trait-variant` -- instead of the
//! blocking [`erly_dist::blocking::Adapter`]. It is gated behind the
//! `mock-tokio` feature so crates that only need the blocking mock don't pull
//! in tokio, which this mock uses only for its cooperative yield and test
//! drivers.
//!
//! The adapter performs no I/O and never sleeps: `send` and `enqueue` return
//! without awaiting, while `poll` always awaits one `tokio::task::yield_now`
//! before dispatching. That gives async callers the same "at least one
//! scheduler yield per poll" posture the blocking mock gets from the OS
//! scheduler, without promising anything about which other task runs first.
//! Tests that need real blocking semantics use real connections.
//!
//! See [`crate::otp_harness::mock`] for the alias-extraction and reply-synthesis
//! helpers shared with the blocking mock; this module reuses them to
//! keep the two mocks in sync.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError, NodeDownReason};
use erly_etf::Term;
use erly_symbols::{Pid, Ref};

use crate::otp_harness::mock::extract_alias;

// ---------------------------------------------------------------------------
// MockAsyncError
// ---------------------------------------------------------------------------

/// Adapter error type for [`MockAsyncAdapter`].
#[derive(Debug)]
pub struct MockAsyncError(pub &'static str);

impl fmt::Display for MockAsyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock-async: {}", self.0)
    }
}

impl std::error::Error for MockAsyncError {}

// ---------------------------------------------------------------------------
// Mode
// ---------------------------------------------------------------------------

/// Internal mode variants (same shapes as the blocking mock).
enum Mode {
    /// Standard reply-driven behaviour.
    Replies {
        pending_alias: Option<(Ref, Pid)>,
        replies: VecDeque<Term>,
    },
    /// `send` always returns `Err`.
    Failing,
    /// Records sends, emits `Closed` once on the next `poll` after a send.
    DroppingAfterSend { closed_emitted: bool },
    /// Emits `Closed` on the first `poll`, unconditionally.
    Closing {
        closed_emitted: bool,
        reason: NodeDownReason,
    },
    /// Replies mode for the first N sends, then drops.
    RepliesThenDrop {
        pending_alias: Option<(Ref, Pid)>,
        replies: VecDeque<Term>,
        closed_emitted: bool,
    },
    /// Replies mode for the first N successful reply events, then `poll`
    /// panics. Models a driver-task panic late in a call sequence -- used by
    /// async-client tests that need to verify panic propagation surfaces as
    /// `DriverGone` to the caller.
    PanicAfterNReplies {
        pending_alias: Option<(Ref, Pid)>,
        replies: VecDeque<Term>,
        replies_delivered: usize,
        panic_after: usize,
    },
    /// Emits a caller-supplied event batch on the first `poll` (prepended
    /// ahead of the synthesised reply), then behaves like [`Mode::Replies`].
    ///
    /// Models a peer-initiated event (for example, a `MONITOR_P` against the
    /// synthesised `self_pid`) arriving in the same poll batch as the reply
    /// to the in-flight call, so the drive loop must process the injected
    /// event, drain the resulting auto-reply, AND still resolve the call.
    InjectThenReply {
        injected: Option<Vec<DistEvent>>,
        pending_alias: Option<(Ref, Pid)>,
        replies: VecDeque<Term>,
    },
}

// ---------------------------------------------------------------------------
// MockAsyncAdapter
// ---------------------------------------------------------------------------

/// Recording async adapter for unit tests of async RPC drivers and clients.
///
/// Implements [`erly_dist::AsyncAdapter`] with the same mode semantics as
/// [`crate::otp_harness::mock::MockAdapter`]. No method performs blocking I/O:
/// `send` and `enqueue` record and return without awaiting, and `poll` always
/// cooperatively yields once before returning its events (see the module
/// docs) -- it never promises scheduler ordering beyond that yield.
///
/// `send()` records outgoing [`DistMessage`]s into a shared
/// `Arc<Mutex<Vec<_>>>`. `poll()` pops one reply from the queue (in `Replies`
/// mode) or emits lifecycle events (`Closed`), never performing I/O.
///
/// Use the constructor that matches the scenario under test:
/// - [`MockAsyncAdapter::new`] -- standard reply queue.
/// - [`MockAsyncAdapter::failing`] -- send always fails.
/// - [`MockAsyncAdapter::dropping_after_send`] -- close after first send.
/// - [`MockAsyncAdapter::closing`] -- close on first poll.
/// - [`MockAsyncAdapter::replies_then_drop`] -- N replies then close.
/// - [`MockAsyncAdapter::panic_after_n_replies`] -- N replies then `poll` panics.
pub struct MockAsyncAdapter {
    sent: Arc<Mutex<Vec<DistMessage>>>,
    /// Flags reported by [`AsyncAdapter::negotiated_flags`]. Defaults to
    /// [`DFlags::default`] (which includes `DFLAG_SPAWN`); override via
    /// [`MockAsyncAdapter::with_negotiated_flags`] to exercise callers that
    /// branch on the negotiated capability set (e.g. spawn-request gating).
    negotiated_flags: DFlags,
    mode: Mode,
}

impl MockAsyncAdapter {
    /// Build a `MockAsyncAdapter` in reply mode.
    ///
    /// Each `poll()` delivers the next reply from `replies` as an `AliasSend`
    /// using the alias captured from the most recent outgoing `$gen_call`
    /// (a named `RegSend` or a pid-targeted `Send`; both go through the
    /// shared `extract_alias` helper).
    pub fn new(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            negotiated_flags: DFlags::default(),
            mode: Mode::Replies {
                pending_alias: None,
                replies: VecDeque::from(replies),
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAsyncAdapter` whose `send` always returns an error.
    pub fn failing() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            negotiated_flags: DFlags::default(),
            mode: Mode::Failing,
        };
        (adapter, sent)
    }

    /// Build a `MockAsyncAdapter` that emits `Closed` after the first send.
    pub fn dropping_after_send() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            negotiated_flags: DFlags::default(),
            mode: Mode::DroppingAfterSend {
                closed_emitted: false,
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAsyncAdapter` that emits `Closed` on the first `poll`.
    pub fn closing() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        Self::closing_with_reason(NodeDownReason::ConnectionClosed)
    }

    /// Like [`MockAsyncAdapter::closing`] but with an explicit close reason.
    pub fn closing_with_reason(reason: NodeDownReason) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            negotiated_flags: DFlags::default(),
            mode: Mode::Closing {
                closed_emitted: false,
                reason,
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAsyncAdapter` that delivers the scripted `replies` -- at
    /// most one per `poll`, synthesised as an `AliasSend` once an alias has
    /// been captured from an outgoing `RegSend` -- until the script is
    /// exhausted. A `poll` that finds the script exhausted and at least one
    /// send already recorded emits `Closed`; `send` stays accepted (and
    /// recorded) until that event, and returns `Err` afterwards.
    pub fn replies_then_drop(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            negotiated_flags: DFlags::default(),
            mode: Mode::RepliesThenDrop {
                pending_alias: None,
                replies: VecDeque::from(replies),
                closed_emitted: false,
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAsyncAdapter` that emits `injected` on the first `poll`
    /// (alongside the synthesised reply), then replies normally.
    ///
    /// Used to drive a peer-initiated event into the caller's drive loop in
    /// the same batch as the in-flight call's reply -- for example a
    /// `MONITOR_P` against the synthesised `self_pid`, which the `Rpc` state
    /// machine answers with a queued `MONITOR_P_EXIT` auto-reply. A correct
    /// drive loop drains that auto-reply via `take_outbound` and `send`s it,
    /// which this mock records into the shared `sent` buffer.
    pub fn inject_then_reply(
        injected: Vec<DistEvent>,
        replies: Vec<Term>,
    ) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            negotiated_flags: DFlags::default(),
            mode: Mode::InjectThenReply {
                injected: Some(injected),
                pending_alias: None,
                replies: VecDeque::from(replies),
            },
        };
        (adapter, sent)
    }

    /// Build a `MockAsyncAdapter` that replies normally for the first `n`
    /// reply events, then panics from the next `poll()` call.
    ///
    /// Used by async-client tests that verify panic propagation through the
    /// driver task surfaces as `DriverGone` to callers. `replies` must
    /// contain at least `n` terms; the remainder (if any) is never consumed
    /// because the panic from `poll()` aborts the driver task.
    ///
    /// The panic message names the constructor so a stray panic during a
    /// different test is unambiguous in the test harness output.
    pub fn panic_after_n_replies(
        n: usize,
        replies: Vec<Term>,
    ) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Self {
            sent: sent.clone(),
            negotiated_flags: DFlags::default(),
            mode: Mode::PanicAfterNReplies {
                pending_alias: None,
                replies: VecDeque::from(replies),
                replies_delivered: 0,
                panic_after: n,
            },
        };
        (adapter, sent)
    }

    /// Override the flags reported by [`AsyncAdapter::negotiated_flags`].
    ///
    /// Tests exercising callers that gate on a negotiated capability (for
    /// example, the dist pool deciding whether erpc / `spawn_request` is
    /// available) clear or set the relevant [`DFlag`](erly_dist::DFlag)
    /// here -- e.g. `flags.clear(DFlag::Spawn)` for a peer that did not
    /// negotiate `DFLAG_SPAWN`.
    pub fn with_negotiated_flags(mut self, flags: DFlags) -> Self {
        self.negotiated_flags = flags;
        self
    }
}

impl MockAsyncAdapter {
    /// The mode-dependent record-the-message step shared by
    /// [`AsyncAdapter::send`] and [`AsyncAdapter::enqueue`]. The mock has no
    /// socket, so the two differ only in that `send` is `async`.
    fn record_send(&mut self, msg: DistMessage) -> Result<(), MockAsyncError> {
        match &mut self.mode {
            Mode::Failing => Err(MockAsyncError("send failure")),
            Mode::Replies { pending_alias, .. } => {
                *pending_alias = extract_alias(&msg);
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::DroppingAfterSend { closed_emitted } => {
                if *closed_emitted {
                    return Err(MockAsyncError("send after channel close"));
                }
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::Closing { closed_emitted, .. } => {
                if *closed_emitted {
                    return Err(MockAsyncError("send after channel close"));
                }
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::RepliesThenDrop {
                pending_alias,
                replies,
                closed_emitted,
            } => {
                if *closed_emitted {
                    return Err(MockAsyncError("send after channel close"));
                }
                if replies.is_empty() {
                    *pending_alias = None;
                } else {
                    *pending_alias = extract_alias(&msg);
                }
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::InjectThenReply { pending_alias, .. } => {
                *pending_alias = extract_alias(&msg);
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
            Mode::PanicAfterNReplies { pending_alias, .. } => {
                *pending_alias = extract_alias(&msg);
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }
        }
    }
}

impl AsyncAdapter for MockAsyncAdapter {
    type Error = MockAsyncError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), MockAsyncError> {
        self.record_send(msg)
    }

    /// Records the message exactly as [`AsyncAdapter::send`] does: the mock
    /// has no socket, so nothing is ever left queued.
    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<MockAsyncError>> {
        self.record_send(msg).map_err(EnqueueError::Fatal)
    }

    /// Always `Ok(0)`: [`AsyncAdapter::enqueue`] left nothing to flush.
    fn try_flush(&mut self) -> Result<usize, MockAsyncError> {
        Ok(0)
    }

    /// Always `0`: the mock records messages rather than buffering bytes.
    fn pending_write_bytes(&self) -> usize {
        0
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, MockAsyncError> {
        // Yield once to the tokio scheduler before returning. This is critical
        // for drive_loop tests: without a yield, a mock that has no events
        // returns Ok([]) instantly and the select! loop tight-spins without
        // ever letting the cmd channel arm (or the spawning task) run.
        //
        // The blocking MockAdapter never blocks (it returns immediately too),
        // but blocking adapters yield at the OS scheduler boundary via the
        // real DistConnection::poll syscall. Calling yield_now() here gives
        // async callers the same "at least one scheduler yield per poll"
        // behaviour without introducing a real sleep.
        tokio::task::yield_now().await;

        match &mut self.mode {
            Mode::Failing => Ok(vec![]),
            Mode::Replies {
                pending_alias,
                replies,
            } => Ok(synthesise_alias_reply(pending_alias, replies)),
            Mode::DroppingAfterSend { closed_emitted } => {
                if !*closed_emitted && !self.sent.lock().unwrap().is_empty() {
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
                    Ok(vec![DistEvent::Closed {
                        reason: reason.clone(),
                    }])
                } else {
                    Ok(vec![])
                }
            }
            Mode::RepliesThenDrop {
                pending_alias,
                replies,
                closed_emitted,
            } => {
                if !replies.is_empty() {
                    Ok(synthesise_alias_reply(pending_alias, replies))
                } else if !*closed_emitted && !self.sent.lock().unwrap().is_empty() {
                    *closed_emitted = true;
                    Ok(vec![DistEvent::Closed {
                        reason: NodeDownReason::ConnectionClosed,
                    }])
                } else {
                    Ok(vec![])
                }
            }
            Mode::InjectThenReply {
                injected,
                pending_alias,
                replies,
            } => {
                let mut batch = injected.take().unwrap_or_default();
                batch.extend(synthesise_alias_reply(pending_alias, replies));
                Ok(batch)
            }
            Mode::PanicAfterNReplies {
                pending_alias,
                replies,
                replies_delivered,
                panic_after,
            } => {
                if *replies_delivered >= *panic_after {
                    panic!(
                        "MockAsyncAdapter::panic_after_n_replies({}) triggered \
                         after {} successful replies",
                        panic_after, replies_delivered
                    );
                }
                let batch = synthesise_alias_reply(pending_alias, replies);
                if !batch.is_empty() {
                    *replies_delivered += 1;
                }
                Ok(batch)
            }
        }
    }

    fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Synthesise one `AliasSend` reply from the queue.
///
/// Returns `vec![]` if either the alias has not been captured yet (no send has
/// fired) or the reply queue is empty. Unlike the blocking mock's helper this
/// does NOT pop the reply when the alias is absent -- doing so would lose the
/// reply in the async driver's poll-then-send ordering (the driver polls the
/// adapter before draining its own outbound queue, so the alias is not
/// captured until after the first `poll` returns).
fn synthesise_alias_reply(
    pending_alias: &mut Option<(Ref, Pid)>,
    replies: &mut VecDeque<Term>,
) -> Vec<DistEvent> {
    use erly_symbols::Atom;
    // Peek: only consume the reply if the alias is already available.
    let Some((alias, from)) = pending_alias.take() else {
        return vec![];
    };
    let Some(reply_term) = replies.pop_front() else {
        // Alias captured but queue empty (shouldn't happen in well-formed
        // tests). Put the alias back so the most recent send's captured
        // state is preserved. Reply queues are fixed at construction time
        // and cannot refill; a later send simply overwrites the slot.
        *pending_alias = Some((alias, from));
        return vec![];
    };
    let tag = Term::List {
        elements: vec![Term::Atom(Atom::from_utf8(b"alias").expect("static atom"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    let message = Term::Tuple(vec![tag, reply_term]);
    vec![DistEvent::Message(Box::new(DistMessage::AliasSend {
        from,
        alias,
        message,
        trace_token: None,
    }))]
}

// ---------------------------------------------------------------------------
// Test-fixture builders (async counterparts of mock:: helpers)
// ---------------------------------------------------------------------------

/// Canonical test [`erly_dist::rpc::LocalCaller`] for async tests.
///
/// Delegates to [`crate::otp_harness::mock::mock_local_caller`] for consistency.
pub fn mock_local_caller() -> erly_dist::rpc::LocalCaller {
    crate::otp_harness::mock::mock_local_caller()
}

/// Canonical test [`erly_dist::rpc::Rpc`] state for async tests.
pub fn mock_rpc() -> erly_dist::rpc::Rpc {
    crate::otp_harness::mock::mock_rpc()
}

/// Canonical test [`erly_dist::PeerInfo`] for async tests.
pub fn mock_peer_info() -> erly_dist::PeerInfo {
    crate::otp_harness::mock::mock_peer_info()
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use erly_dist::rpc::{GenServerTarget, Rpc};
    use erly_dist::{AsyncAdapter, DistEvent};
    use erly_etf::Term;

    use super::{MockAsyncAdapter, mock_rpc};
    use crate::otp_harness::mock::atom;

    fn make_named_call(rpc: &mut Rpc, target: &str, request: Term) -> erly_dist::DistMessage {
        let (_pending_id, msg) = rpc.gen_server_call(GenServerTarget::Named(atom(target)), request);
        msg
    }

    #[tokio::test]
    async fn replies_mode_delivers_alias_send() {
        let reply = Term::Atom(atom("ok"));
        let (mut adapter, sent) = MockAsyncAdapter::new(vec![reply]);
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).await.expect("send ok");
        let events = adapter.poll().await.expect("poll ok");
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], DistEvent::Message(_)));
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn empty_replies_queue_yields_no_events() {
        let (mut adapter, _sent) = MockAsyncAdapter::new(vec![]);
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).await.expect("send ok");
        let events = adapter.poll().await.expect("poll ok");
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn failing_mode_send_returns_err() {
        let (mut adapter, sent) = MockAsyncAdapter::failing();
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        assert!(adapter.send(msg).await.is_err());
        assert!(sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn failing_mode_poll_yields_no_events() {
        let (mut adapter, _sent) = MockAsyncAdapter::failing();
        let events = adapter.poll().await.expect("poll ok");
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn inject_then_reply_prepends_injected_events() {
        let injected = DistEvent::Closed {
            reason: erly_dist::NodeDownReason::ConnectionClosed,
        };
        let reply = Term::Atom(atom("ok"));
        let (mut adapter, _sent) = MockAsyncAdapter::inject_then_reply(vec![injected], vec![reply]);
        let mut rpc = mock_rpc();

        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).await.expect("send ok");
        let events = adapter.poll().await.expect("poll ok");

        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], DistEvent::Closed { .. }));
        assert!(matches!(events[1], DistEvent::Message(_)));

        let events = adapter.poll().await.expect("second poll");
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn closing_mode_first_poll_yields_closed() {
        let (mut adapter, _sent) = MockAsyncAdapter::closing();
        let events = adapter.poll().await.expect("poll ok");
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], DistEvent::Closed { .. }));
    }

    #[tokio::test]
    async fn closing_mode_subsequent_poll_empty() {
        let (mut adapter, _sent) = MockAsyncAdapter::closing();
        let _ = adapter.poll().await.expect("first poll");
        let events = adapter.poll().await.expect("second poll");
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn dropping_after_send_emits_closed() {
        let (mut adapter, _sent) = MockAsyncAdapter::dropping_after_send();
        let mut rpc = mock_rpc();
        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).await.expect("send ok");
        let events = adapter.poll().await.expect("poll ok");
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], DistEvent::Closed { .. }));
    }

    #[tokio::test]
    async fn with_negotiated_flags_overrides_default() {
        use erly_dist::{DFlag, DFlags};
        // Default DFlags do NOT include `Published` (the hidden-by-default
        // pitfall recorded in AGENTS.md). Force it on and verify the
        // override propagates through `negotiated_flags()`.
        let custom = DFlags::default().set(DFlag::Published);
        let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
        let adapter = adapter.with_negotiated_flags(custom);
        assert_eq!(
            adapter.negotiated_flags(),
            custom,
            "with_negotiated_flags should override the default"
        );
    }

    #[tokio::test]
    async fn panic_after_n_replies_delivers_then_panics() {
        let reply = Term::Atom(atom("ok_reply"));
        let (mut adapter, _sent) =
            MockAsyncAdapter::panic_after_n_replies(1, vec![reply, Term::Atom(atom("unused"))]);
        let mut rpc = mock_rpc();

        // First send + poll: reply delivered normally.
        let msg1 = make_named_call(&mut rpc, "server", Term::Atom(atom("req_1")));
        adapter.send(msg1).await.expect("first send ok");
        let events1 = adapter.poll().await.expect("first poll");
        assert!(matches!(events1[0], DistEvent::Message(_)));

        // Second send + poll: panic_after threshold reached, next poll panics.
        // Drive the panicking poll on a tokio task so JoinError captures it.
        let msg2 = make_named_call(&mut rpc, "server", Term::Atom(atom("req_2")));
        adapter.send(msg2).await.expect("second send ok");
        let handle = tokio::spawn(async move {
            let _ = adapter.poll().await;
        });
        let join_result = handle.await;
        let Err(join_error) = join_result else {
            panic!("second poll should have panicked, got {join_result:?}");
        };
        assert!(
            join_error.is_panic(),
            "expected a panic, got {join_error:?}"
        );
        // The panic payload must be the configured threshold panic, not an
        // incidental panic anywhere inside the spawned poll.
        let payload = join_error.into_panic();
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .expect("panic payload should be a formatted string");
        assert!(
            message.contains("panic_after_n_replies(1)"),
            "panic should name the configured threshold, got {message:?}"
        );
    }

    #[tokio::test]
    async fn replies_then_drop_delivers_then_closes() {
        let reply = Term::Atom(atom("ok_reply"));
        let (mut adapter, sent) = MockAsyncAdapter::replies_then_drop(vec![reply]);
        let mut rpc = mock_rpc();

        let msg = make_named_call(&mut rpc, "server", Term::Atom(atom("req")));
        adapter.send(msg).await.expect("send ok");
        let events1 = adapter.poll().await.expect("reply poll");
        assert!(matches!(events1[0], DistEvent::Message(_)));

        // The script is exhausted and the request is already recorded, so the
        // next poll closes without any further send.
        let events2 = adapter.poll().await.expect("closing poll");
        assert!(matches!(events2[0], DistEvent::Closed { .. }));
        let events3 = adapter.poll().await.expect("post-close poll");
        assert!(events3.is_empty(), "the close is emitted exactly once");
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn send_after_replies_then_drop_close_is_rejected() {
        let reply = Term::Atom(atom("ok_reply"));
        let (mut adapter, sent) = MockAsyncAdapter::replies_then_drop(vec![reply]);
        let mut rpc = mock_rpc();

        adapter
            .send(make_named_call(&mut rpc, "server", Term::Atom(atom("req"))))
            .await
            .expect("send ok");
        let events1 = adapter.poll().await.expect("reply poll");
        assert!(matches!(events1[0], DistEvent::Message(_)));
        let events2 = adapter.poll().await.expect("closing poll");
        assert!(matches!(events2[0], DistEvent::Closed { .. }));

        assert!(
            adapter
                .send(make_named_call(
                    &mut rpc,
                    "server",
                    Term::Atom(atom("late"))
                ))
                .await
                .is_err(),
            "send after the emitted Closed must be rejected"
        );
        assert_eq!(
            sent.lock().unwrap().len(),
            1,
            "a rejected send is not recorded"
        );
    }
}
