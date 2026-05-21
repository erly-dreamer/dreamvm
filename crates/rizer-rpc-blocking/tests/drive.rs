//! Unit tests for the blocking RPC drive loop.
//!
//! Each test drives a `mock_rpc()` over a `MockAdapter` exactly as the `-live`
//! client crates do: enqueue a call, send the initial envelope, then `drive`
//! to completion. The four exit paths -- reply, timeout, node-down, and
//! adapter error -- are each pinned.

use std::time::Duration;

use rizer_erldist::{Adapter, DistEvent, DistMessage};
use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom, atom_term, mock_rpc};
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
