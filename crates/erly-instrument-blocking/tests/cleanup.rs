//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - `allocations` -> `carriers` -> `allocations` sequence on one
//!   `InstrumentClient` records three RPC envelopes in order
//!   (Behavioural guarantee 2: reentrant in sequence).
//! - Dropping `InstrumentClient` does not send any extra envelopes
//!   (no cleanup RPC -- both BIFs are read-only).
//! - After a `Decode` error, the next call still sends an envelope
//!   (connection remains usable per Behavioural guarantee 5).

use std::sync::Arc;
use std::sync::Mutex;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_instrument_blocking::{
    AllocationsOptions, CarriersOptions, InstrumentClient, InstrumentClientError,
};
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (InstrumentClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = InstrumentClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn valid_allocations_reply() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(128),
            Term::SmallInteger(0),
            Term::Map(vec![]),
        ]),
    ])
}

fn valid_carriers_reply() -> Term {
    // histogram_start must lie in [1, 268435456] per
    // instrument:overview/0 (OTP enforces this since v25); 128 is the
    // OTP default and matches the allocations fixture.
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![Term::SmallInteger(128), Term::Nil]),
    ])
}

fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple, got {message:?}");
    };
    assert_eq!(envelope.len(), 3, "envelope is a 3-tuple");
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 3, "request has at least 3 elements");
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Behavioural guarantee 2: multiple sequential calls on the same
/// `InstrumentClient` are supported. Three calls record three envelopes
/// in order.
#[test]
fn sequential_calls_send_three_envelopes_in_order() {
    let replies = vec![
        valid_allocations_reply(),
        valid_carriers_reply(),
        valid_allocations_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.allocations(&AllocationsOptions::default())
        .expect("alloc 1");
    live.carriers(&CarriersOptions::default())
        .expect("carriers");
    live.allocations(&AllocationsOptions::default())
        .expect("alloc 2");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "instrument");
    assert_eq!(f0, "allocations");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "instrument");
    assert_eq!(f1, "carriers");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "instrument");
    assert_eq!(f2, "allocations");
}

/// Drop does not send any cleanup RPC -- both BIFs are read-only.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        0,
        "Drop must not send any envelope (no cleanup RPC needed)"
    );
}

/// Behavioural guarantee 5: a `Decode` error leaves the connection
/// usable. The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let good = valid_allocations_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.allocations(&AllocationsOptions::default());
    assert!(
        matches!(first, Err(InstrumentClientError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.allocations(&AllocationsOptions::default());
    assert!(second.is_ok(), "second call should succeed; got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent (one per call)"
    );
}

/// `Status::Unknown` -> `InstrumentClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = InstrumentClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.allocations(&AllocationsOptions::default());
    assert!(
        matches!(result, Err(InstrumentClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}
