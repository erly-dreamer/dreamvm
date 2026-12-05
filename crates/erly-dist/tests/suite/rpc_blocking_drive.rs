//! Unit tests for the blocking RPC drive loop.
//!
//! Each test drives a `mock_rpc()` state machine directly over an adapter
//! mock or local stub (no concrete transport): enqueue a call, send the
//! initial envelope, then `drive` to completion. The four exit paths
//! (reply, timeout, node-down, and adapter error) are each pinned.

use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, MockWaker, atom, atom_term, mock_rpc};
use erly_dist::rpc::{PendingId, Rpc};
use erly_dist::{Adapter, DistEvent, DistMessage};
use erly_etf::Term;

use erly_dist::blocking::rpc::{DriveError, drive};

/// Enqueue an `erlang:node()` call on `rpc` and send the initial envelope over
/// `adapter`, mirroring the `run_rpc` prelude.
fn start_call<A: Adapter>(adapter: &mut A, rpc: &mut Rpc) -> PendingId {
    let (pending_id, msg) = rpc.call(atom("erlang"), atom("node"), Term::Nil);
    adapter.send(msg).expect("initial send");
    pending_id
}

#[test]
fn returns_reply_on_ready() {
    let reply = atom_term("pong");
    let (mut adapter, _sent) = MockAdapter::new(vec![reply.clone()]);
    let mut rpc = mock_rpc();
    let pending_id = start_call(&mut adapter, &mut rpc);

    let got = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(5))
        .expect("drive should resolve to the reply");
    assert_eq!(got, reply);
}

#[test]
fn times_out_when_no_reply_arrives() {
    // Empty reply queue: the adapter never delivers a reply.
    let (mut adapter, _sent) = MockAdapter::new(vec![]);
    let mut rpc = mock_rpc();
    let pending_id = start_call(&mut adapter, &mut rpc);

    let err = drive(
        &mut adapter,
        &mut rpc,
        pending_id,
        Duration::from_millis(50),
    )
    .expect_err("drive should time out");
    assert!(matches!(err, DriveError::Timeout), "got {err:?}");
}

#[test]
fn timeout_cancels_pending_entry() {
    // After a timeout, `drive` must cancel the pending slot so that any
    // late-arriving reply finds no index entry and is silently dropped,
    // instead of leaving an Awaiting entry that accumulates in
    // `Rpc::pending` indefinitely (entry leak on every timed-out call).
    //
    // Verification: a fresh `cancel` on a still-Awaiting entry returns
    // `Status::Pending`; on an absent entry (already cancelled and removed)
    // it returns `Status::Unknown`. So a second `cancel` returning
    // `Status::Unknown` proves that `drive` already cancelled the slot
    // before returning.
    let (mut adapter, _sent) = MockAdapter::new(vec![]);
    let mut rpc = mock_rpc();
    let pending_id = start_call(&mut adapter, &mut rpc);

    let err = drive(
        &mut adapter,
        &mut rpc,
        pending_id,
        Duration::from_millis(10),
    )
    .expect_err("drive should time out");
    assert!(matches!(err, DriveError::Timeout), "got {err:?}");

    // A second cancel on the same id must return Status::Unknown, proving
    // drive already cancelled the slot (entry no longer in the pending
    // table).
    use erly_dist::rpc::Status;
    let second_cancel = rpc.cancel(pending_id);
    assert!(
        matches!(second_cancel, Status::Unknown),
        "expected Status::Unknown (entry cleaned by drive's cancel), got {second_cancel:?}"
    );
}

#[test]
fn node_down_when_connection_closes_mid_call() {
    // dropping_after_send emits DistEvent::Closed on the poll following the
    // initial send; Rpc::on_event(Closed) -> on_disconnect, so the pending
    // slot becomes Status::Unknown.
    let (mut adapter, _sent) = MockAdapter::dropping_after_send();
    let mut rpc = mock_rpc();
    let pending_id = start_call(&mut adapter, &mut rpc);

    let err = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(5))
        .expect_err("drive should report node down");
    assert!(matches!(err, DriveError::NodeDown), "got {err:?}");
}

#[test]
fn same_batch_reply_and_close_report_node_down() {
    // A MONITOR_P auto-reply and `DistEvent::Closed` in the SAME poll batch
    // must surface as `NodeDown`, not `Adapter(_)`, and the queued auto-reply
    // must never reach `adapter.send`: `on_disconnect` (fired by
    // `on_event(Closed)`) clears the outbound queue and the pending slot
    // before the drain loop runs, so the drive returns `NodeDown` from the
    // pending-slot poll and the outbound drain is empty. This pins the
    // combined post-close shape the cluster / -live wrappers rely on, not a
    // single drive branch.
    //
    // Stub adapter:
    //   - first poll emits a MONITOR_P targeting our self_pid (queues an
    //     auto-reply on the Rpc) AND a DistEvent::Closed in the same batch
    //   - send fails loudly if called (it must not be called)
    #[derive(Debug, thiserror::Error)]
    #[error("send must not be called after close")]
    struct SendForbidden;

    struct PostCloseStub {
        self_pid: erly_symbols::Pid,
        emitted: bool,
    }
    impl Adapter for PostCloseStub {
        type Error = SendForbidden;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, _: DistMessage) -> Result<(), Self::Error> {
            Err(SendForbidden)
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, Self::Error> {
            if self.emitted {
                return Ok(vec![]);
            }
            self.emitted = true;
            // The Rpc queues an auto-MONITOR_P_EXIT in response to an
            // inbound MONITOR_P against our self_pid. Combining it with
            // the Closed in the same batch exercises whether a queued
            // auto-reply can leak onto the closed channel via the drain.
            let ref_ = erly_symbols::Ref::new(
                erly_symbols::Atom::from_utf8(b"peer@host").unwrap(),
                1,
                &[1, 0, 0],
            )
            .expect("valid Ref");
            let peer_pid = erly_symbols::Pid::new(
                erly_symbols::Atom::from_utf8(b"peer@host").unwrap(),
                42,
                0,
                1,
            );
            Ok(vec![
                DistEvent::Message(Box::new(DistMessage::MonitorP {
                    from: peer_pid,
                    to: erly_dist::MonitorTarget::Pid(self.self_pid.clone()),
                    ref_,
                })),
                DistEvent::Closed {
                    reason: erly_dist::NodeDownReason::ConnectionClosed,
                },
            ])
        }
    }

    let mut rpc = mock_rpc();
    let mut adapter = PostCloseStub {
        self_pid: rpc.self_pid().clone(),
        emitted: false,
    };
    let (pending_id, _msg) = rpc.call(atom("erlang"), atom("node"), Term::Nil);

    let err = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(1))
        .expect_err("drive should report node down");
    assert!(
        matches!(err, DriveError::NodeDown),
        "must surface NodeDown, not Adapter(_); got {err:?}"
    );
}

#[test]
fn reply_wins_over_close_in_same_batch() {
    // A reply that arrived must be delivered even when DistEvent::Closed is
    // in the SAME poll batch. OTP's gen:call selects the reply arm before the
    // noconnection DOWN and demonitor(flush) purges the DOWN (gen.erl do_call),
    // so a reply the remote computed and sent is never lost to a simultaneous
    // nodedown. Pre-fix, on_event(Closed) -> on_disconnect drained the just-set
    // Ready entry and the close short-circuit returned NodeDown, silently
    // discarding the reply.
    #[derive(Debug, thiserror::Error)]
    #[error("send must not be called after close")]
    struct SendAfterClose;

    struct ReplyThenCloseSameBatch {
        reply: Term,
        alias: Option<(erly_symbols::Ref, erly_symbols::Pid)>,
        emitted: bool,
    }
    impl Adapter for ReplyThenCloseSameBatch {
        type Error = SendAfterClose;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
            // Capture the alias from the outgoing $gen_call so we can address
            // the synthetic reply back to it (same plumbing as MockAdapter).
            self.alias = dreamvm_test_support::otp_harness::mock::extract_alias(&msg);
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, Self::Error> {
            if self.emitted {
                return Ok(vec![]);
            }
            self.emitted = true;
            let (alias, from) = self.alias.clone().expect("alias captured on send");
            let tag = Term::List {
                elements: vec![Term::Atom(atom("alias"))],
                tail: Box::new(Term::Reference(alias.clone())),
            };
            let message = Term::Tuple(vec![tag, self.reply.clone()]);
            Ok(vec![
                DistEvent::Message(Box::new(DistMessage::AliasSend {
                    from,
                    alias,
                    message,
                    trace_token: None,
                })),
                DistEvent::Closed {
                    reason: erly_dist::NodeDownReason::ConnectionClosed,
                },
            ])
        }
    }

    let reply = atom_term("pong");
    let mut rpc = mock_rpc();
    let mut adapter = ReplyThenCloseSameBatch {
        reply: reply.clone(),
        alias: None,
        emitted: false,
    };
    let pending_id = start_call(&mut adapter, &mut rpc);

    let got = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(1))
        .expect("a reply that arrived must be delivered despite a same-batch close");
    assert_eq!(got, reply);
}

#[test]
fn reply_wins_over_deadline_after_outbound_drain() {
    // A reply that landed in the adapter's inbound queue while the loop was
    // sending an auto-reply (the inner `while let Some(out) = rpc.take_outbound()`
    // loop) must be delivered even when the deadline expired during that drain.
    // Pre-fix the loop went:
    //
    //   poll -> on_event -> rpc.poll -> drain outbound (peer reply arrives
    //     in OS buffer here) -> Instant::now() >= deadline -> rpc.cancel ->
    //     return Timeout
    //
    // throwing away the reply. OTP's gen:call selects the reply arm in the
    // same `receive` that observes the timeout (gen.erl do_call), so a reply
    // the remote already sent is never lost to a coincident deadline.
    //
    // Stub adapter that drives the race deterministically:
    //   - first poll: emit a MONITOR_P targeting self_pid. Rpc queues an
    //     auto-MONITOR_P_EXIT, which the loop drains via take_outbound + send.
    //   - on that auto-reply send: stash the synthetic reply addressed to
    //     the original $gen_call alias (captured during the initial send),
    //     then sleep past the remaining budget so the deadline check fires.
    //   - the synthetic reply is surfaced by a subsequent poll(ZERO); the
    //     pre-fix code never makes that call.
    use erly_dist::MonitorTarget;
    use erly_symbols::{Pid, Ref};

    #[derive(Debug, thiserror::Error)]
    #[error("stub: {0}")]
    struct StubError(&'static str);

    struct DeadlineRaceStub {
        self_pid: Pid,
        // Alias captured from the outgoing $gen_call (set on the first send,
        // before drive runs its loop), used to address the synthetic reply.
        rpc_alias: Option<(Ref, Pid)>,
        // The synthetic reply, surfaced on the poll AFTER the auto-reply
        // send (so the inbound-buffered reply lands during the drain).
        reply_pending: Option<Term>,
        // Concrete reply term so the test can assert it.
        reply_term: Term,
        // First poll emits the MonitorP exactly once.
        monitor_emitted: bool,
        // Deadline-burning sleep on the auto-reply send.
        burn_on_send: Duration,
    }

    impl Adapter for DeadlineRaceStub {
        type Error = StubError;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, msg: DistMessage) -> Result<(), StubError> {
            // Capture the alias from the initial $gen_call. The auto-
            // MONITOR_P_EXIT send (second call) is what burns the deadline.
            if self.rpc_alias.is_none() {
                self.rpc_alias = dreamvm_test_support::otp_harness::mock::extract_alias(&msg);
                return Ok(());
            }
            // Second send (auto-reply): the peer's reply arrives in the OS
            // buffer "during" this send. Model the buffer by queueing the
            // reply for the next poll, then sleep past the deadline so the
            // loop's post-drain check finds it expired.
            self.reply_pending = Some(self.reply_term.clone());
            std::thread::sleep(self.burn_on_send);
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, StubError> {
            // Reply queued by the auto-reply send wins on the next poll.
            if let Some(reply_term) = self.reply_pending.take() {
                let (alias, from) = self
                    .rpc_alias
                    .clone()
                    .expect("alias captured before reply is queued");
                let tag = Term::List {
                    elements: vec![Term::Atom(atom("alias"))],
                    tail: Box::new(Term::Reference(alias.clone())),
                };
                let message = Term::Tuple(vec![tag, reply_term]);
                return Ok(vec![DistEvent::Message(Box::new(DistMessage::AliasSend {
                    from,
                    alias,
                    message,
                    trace_token: None,
                }))]);
            }
            // First poll: emit a MonitorP so the Rpc queues an auto-reply.
            if !self.monitor_emitted {
                self.monitor_emitted = true;
                let peer = erly_symbols::Atom::from_utf8(b"peer@host").unwrap();
                let ref_ = Ref::new(peer.clone(), 1, &[1, 0, 0]).expect("valid Ref");
                let peer_pid = Pid::new(peer, 42, 0, 1);
                return Ok(vec![DistEvent::Message(Box::new(DistMessage::MonitorP {
                    from: peer_pid,
                    to: MonitorTarget::Pid(self.self_pid.clone()),
                    ref_,
                }))]);
            }
            Ok(vec![])
        }
    }

    let reply_term = atom_term("pong");
    let mut rpc = mock_rpc();
    let mut adapter = DeadlineRaceStub {
        self_pid: rpc.self_pid().clone(),
        rpc_alias: None,
        reply_pending: None,
        reply_term: reply_term.clone(),
        monitor_emitted: false,
        burn_on_send: Duration::from_millis(80),
    };
    let pending_id = start_call(&mut adapter, &mut rpc);

    // Budget < the send-side sleep: the deadline is guaranteed to fire
    // during the auto-reply drain, before the loop polls again.
    let got = drive(
        &mut adapter,
        &mut rpc,
        pending_id,
        Duration::from_millis(40),
    )
    .expect("a reply already in the inbound buffer must win over a coincident deadline");
    assert_eq!(got, reply_term);
}

#[test]
fn surfaces_adapter_poll_error() {
    // The shared harness has no poll-failing mode; a local adapter that fails
    // poll is the documented exception (a failure shape the harness does not
    // model). The typed error must survive into DriveError::Adapter.
    #[derive(Debug, thiserror::Error)]
    #[error("poll boom")]
    struct Boom;

    struct PollFails;
    impl Adapter for PollFails {
        type Error = Boom;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, _: DistMessage) -> Result<(), Boom> {
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, Boom> {
            Err(Boom)
        }
    }

    let mut adapter = PollFails;
    let mut rpc = mock_rpc();
    let (pending_id, _msg) = rpc.call(atom("erlang"), atom("node"), Term::Nil);

    let err = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(5))
        .expect_err("adapter poll error should surface");
    match err {
        DriveError::Adapter(Boom) => {}
        other => panic!("expected DriveError::Adapter, got {other:?}"),
    }
}

#[test]
fn surfaces_adapter_send_error() {
    // The loop's drain step (`while let Some(out) = rpc.take_outbound()`) sends
    // unsolicited replies the Rpc queues in reaction to inbound events -- e.g.
    // the `MONITOR_P_EXIT { noproc }` it answers when a peer monitors our
    // synthesised self_pid. Feed exactly that inbound, with a send-failing
    // adapter, to pin that the drain-send failure surfaces as Adapter.
    use erly_dist::{DistEvent, DistMessage, MonitorTarget};
    use erly_symbols::{Pid, Ref};

    #[derive(Debug, thiserror::Error)]
    #[error("send boom")]
    struct Boom;

    struct SendFails {
        event: Option<DistEvent>,
    }
    impl Adapter for SendFails {
        type Error = Boom;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, _: DistMessage) -> Result<(), Boom> {
            Err(Boom)
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, Boom> {
            // Deliver the MonitorP once, then go quiet.
            Ok(self.event.take().into_iter().collect())
        }
    }

    let mut rpc = mock_rpc();
    let (pending_id, _msg) = rpc.call(atom("erlang"), atom("node"), Term::Nil);

    // A peer monitoring our self_pid: Rpc::on_event queues MONITOR_P_EXIT,
    // which the drive loop then tries (and fails) to send.
    let peer = atom("peer@127.0.0.1");
    let monitor = DistMessage::MonitorP {
        from: Pid::new(peer.clone(), 1, 0, 1),
        to: MonitorTarget::Pid(rpc.self_pid().clone()),
        ref_: Ref::new(peer, 1, &[1, 2, 3]).expect("valid ref"),
    };
    let mut adapter = SendFails {
        event: Some(DistEvent::Message(Box::new(monitor))),
    };

    let err = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(5))
        .expect_err("adapter send error should surface");
    match err {
        DriveError::Adapter(Boom) => {}
        other => panic!("expected DriveError::Adapter, got {other:?}"),
    }
}

#[test]
fn unrepresentable_timeout_does_not_panic() {
    // A caller-supplied timeout beyond `Instant`'s representable range must
    // surface through the typed result, not an `Instant + Duration` overflow
    // panic: the deadline is computed after the request has crossed the
    // adapter, so the panic would fire mid-call on a valid request. The
    // saturating deadline caps at the acceptors' ten-year horizon; the
    // closing adapter resolves the call as NodeDown long before that.
    //
    // Fail-when-reverted: the naive add panics and the drive call never
    // returns a result at all.
    let (mut adapter, _sent) = MockAdapter::closing();
    let mut rpc = mock_rpc();
    let pending_id = start_call(&mut adapter, &mut rpc);

    let err = drive(&mut adapter, &mut rpc, pending_id, Duration::MAX)
        .expect_err("drive should resolve via the close, not panic");
    assert!(matches!(err, DriveError::NodeDown), "got {err:?}");
}

#[test]
fn adapter_poll_error_cancels_pending_entry() {
    // The ordinary adapter-error exit must retire the selected correlation,
    // same as the timeout exit does: the client maps the error and keeps its
    // private `Rpc`, so a retained entry would let a late reply resolve a
    // call the caller already saw fail. Verified the same way
    // `timeout_cancels_pending_entry` verifies its cleanup -- a second
    // `cancel` on an already-retired entry returns `Status::Unknown`, on a
    // retained one `Status::Pending`.
    //
    // Fail-when-reverted: with the pre-fix error arms the entry survives the
    // Adapter error, so the second cancel returns `Status::Pending`.
    #[derive(Debug, thiserror::Error)]
    #[error("poll boom")]
    struct Boom;

    struct PollFailsAfterFirst {
        failed: std::sync::atomic::AtomicBool,
    }
    impl Adapter for PollFailsAfterFirst {
        type Error = Boom;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, _: DistMessage) -> Result<(), Boom> {
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, Boom> {
            // First poll quiet, then fail: the failure lands after admission.
            if self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                Err(Boom)
            } else {
                Ok(vec![])
            }
        }
    }
    impl PollFailsAfterFirst {
        fn new() -> Self {
            Self {
                failed: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }

    let mut adapter = PollFailsAfterFirst::new();
    let mut rpc = mock_rpc();
    let pending_id = start_call(&mut adapter, &mut rpc);

    let err = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(5))
        .expect_err("adapter poll error should surface");
    assert!(matches!(err, DriveError::Adapter(_)), "got {err:?}");

    use erly_dist::rpc::Status;
    let second_cancel = rpc.cancel(pending_id);
    assert!(
        matches!(second_cancel, Status::Unknown),
        "expected Status::Unknown (entry retired by drive's error path), got {second_cancel:?}"
    );
}

#[test]
fn final_batch_auto_reply_is_sent_before_drive_returns() {
    // An event batch that both resolves the call and queues an automatic
    // response (the reply wins, but the peer's MONITOR_P against our
    // synthesised self_pid is processed in the same batch) must have that
    // response on the wire before the success return: the one-shot client
    // keeps the adapter and `Rpc` private and never drains after `drive`
    // returns, so a response left queued is never sent and the peer's
    // io_reply round trip hangs (`io.erl:1667`).
    //
    // Fail-when-reverted: the pre-fix loop returns on `Status::Ready` before
    // the outbound drain, so the adapter never receives the MONITOR_P_EXIT.
    use std::sync::{Arc, Mutex};

    #[derive(Debug, thiserror::Error)]
    #[error("recording adapter error")]
    struct NoError;

    struct ReplyThenMonitor {
        batch: Option<Vec<DistEvent>>,
        sent: Arc<Mutex<Vec<DistMessage>>>,
    }
    impl Adapter for ReplyThenMonitor {
        type Error = NoError;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, msg: DistMessage) -> Result<(), NoError> {
            self.sent.lock().unwrap().push(msg);
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, NoError> {
            Ok(self.batch.take().unwrap_or_default())
        }
    }

    use erly_dist::{DistMessage, MonitorTarget};
    use erly_symbols::{Pid, Ref};

    let mut rpc = mock_rpc();
    let peer_atom = atom("peer@127.0.0.1");

    // The reply carries the alias `rpc.call` stamped onto the request; the
    // mock's extract_alias pulls it back out of the outgoing RegSend so the
    // AliasSend correlates.
    let (pending_id, request) = rpc.call(atom("erlang"), atom("node"), Term::Nil);
    let (alias, from) = dreamvm_test_support::otp_harness::mock::extract_alias(&request)
        .expect("request carries the alias tag");
    let tag = Term::List {
        elements: vec![Term::Atom(atom("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    let reply_msg = DistMessage::AliasSend {
        from,
        alias,
        message: Term::Tuple(vec![tag, Term::Atom(atom("pong"))]),
        trace_token: None,
    };
    let monitor_msg = DistMessage::MonitorP {
        from: Pid::new(peer_atom.clone(), 1, 0, 1),
        to: MonitorTarget::Pid(rpc.self_pid().clone()),
        ref_: Ref::new(peer_atom, 1, &[1, 2, 3]).expect("valid ref"),
    };

    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut adapter = ReplyThenMonitor {
        batch: Some(vec![
            DistEvent::Message(Box::new(reply_msg)),
            DistEvent::Message(Box::new(monitor_msg)),
        ]),
        sent: Arc::clone(&sent),
    };
    // The initial request send goes through the same recording adapter.
    adapter.send(request).expect("initial send");

    let got = drive(&mut adapter, &mut rpc, pending_id, Duration::from_secs(5))
        .expect("drive should resolve to the reply");
    assert_eq!(got, Term::Atom(atom("pong")));

    let sent = sent.lock().unwrap();
    assert!(
        sent.iter()
            .any(|m| matches!(m, DistMessage::MonitorPExit { .. })),
        "the auto-reply queued by the resolving batch must be sent before \
         drive returns; recorded sends: {sent:?}"
    );
    // And the state machine itself holds nothing back.
    assert!(
        rpc.take_outbound().is_none(),
        "the outbound queue must be drained by the terminal exit"
    );
}
