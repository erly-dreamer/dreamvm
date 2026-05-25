//! Unit tests for the blocking RPC drive loop.
//!
//! Each test drives a `mock_rpc()` over a `MockAdapter` exactly as the `-live`
//! client crates do: enqueue a call, send the initial envelope, then `drive`
//! to completion. The four exit paths -- reply, timeout, node-down, and
//! adapter error -- are each pinned.

use std::time::Duration;

use rizer_erldist::{Adapter, DistEvent, DistMessage};
use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, MockWaker, atom, atom_term, mock_rpc};
use rizer_rpc::{PendingId, Rpc};

use rizer_rpc_blocking::{DriveError, drive};

/// Enqueue an `erlang:node()` call on `rpc` and send the initial envelope over
/// `adapter`, mirroring the `run_rpc` prelude in every `-live` client.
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
    // late-arriving reply is silently dropped instead of accumulating in
    // `Rpc::pending` indefinitely (entry leak on every timed-out call).
    //
    // Verification: `Rpc::cancel` is idempotent -- calling it on an
    // already-Cancelled entry inserts the tombstone again and returns
    // `Status::Unknown`.  Calling it on a still-Awaiting entry returns
    // `Status::Pending`.  So a second `cancel` returning `Status::Unknown`
    // proves that `drive` already cancelled the slot before returning.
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
    // drive already inserted the Cancelled tombstone.
    use rizer_rpc::Status;
    let second_cancel = rpc.cancel(pending_id);
    assert!(
        matches!(second_cancel, Status::Unknown),
        "expected Status::Unknown (entry already Cancelled by drive), got {second_cancel:?}"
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
fn node_down_short_circuits_outbound_drain_after_close() {
    // After `on_event(Closed)` fires, any auto-reply the Rpc would queue
    // (e.g. MONITOR_P_EXIT for a peer monitor) must NOT be attempted via
    // `adapter.send` -- the adapter rejects post-close sends with its
    // own typed error, which would surface as `DriveError::Adapter`
    // instead of `DriveError::NodeDown`, breaking the consistent
    // post-close shape the cluster / -live wrappers rely on.
    //
    // Stub adapter:
    //   - first poll emits a MONITOR_P targeting our self_pid (queues an
    //     auto-reply on the Rpc) AND a DistEvent::Closed in the same batch
    //   - send fails loudly if called (it must not be called)
    #[derive(Debug, thiserror::Error)]
    #[error("send must not be called after close")]
    struct SendForbidden;

    struct PostCloseStub {
        self_pid: rizer_symbols::Pid,
        emitted: bool,
    }
    impl Adapter for PostCloseStub {
        type Error = SendForbidden;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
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
            // the Closed in the same batch lets the outbound drain
            // attempt to send the auto-reply on a closed channel.
            let ref_ = rizer_symbols::Ref::new(
                rizer_symbols::Atom::from_utf8(b"peer@host").unwrap(),
                1,
                &[1, 0, 0],
            )
            .expect("valid Ref");
            let peer_pid = rizer_symbols::Pid::new(
                rizer_symbols::Atom::from_utf8(b"peer@host").unwrap(),
                42,
                0,
                1,
            );
            Ok(vec![
                DistEvent::Message(Box::new(DistMessage::MonitorP {
                    from: peer_pid,
                    to: rizer_erldist::MonitorTarget::Pid(self.self_pid.clone()),
                    ref_,
                })),
                DistEvent::Closed {
                    reason: rizer_erldist::NodeDownReason::ConnectionClosed,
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
    use rizer_erldist::{DistEvent, DistMessage, MonitorTarget};
    use rizer_symbols::{Pid, Ref};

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
