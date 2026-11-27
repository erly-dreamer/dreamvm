use std::sync::Arc;
use std::sync::Mutex;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use erly_dist::DistMessage;
use erly_etf::Term;

use erly_inspect::persistent_term::blocking::{PersistentTermClient, PersistentTermClientError};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (
    PersistentTermClient<MockAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = PersistentTermClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn build_failing_live() -> (
    PersistentTermClient<MockAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAdapter::failing();
    let live = PersistentTermClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// A valid `get_all` reply: single `{key, value}` entry.
fn get_all_reply() -> Term {
    let entry = Term::Tuple(vec![atom_term("my_key"), atom_term("my_value")]);
    proper_list(vec![entry])
}

/// A valid `info/0` reply map.
fn info_reply() -> Term {
    Term::Map(vec![
        (atom_term("count"), Term::SmallInteger(1)),
        (atom_term("memory"), Term::SmallInteger(64)),
    ])
}

/// The badarg EXIT reply shape for absent key.
fn badarg_exit_reply() -> Term {
    Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("badarg"), Term::Nil]),
        ]),
    ])
}

/// Extract the call target `(M, F)` from a `RegSend` envelope.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

/// Extract the argument-list arity from a `RegSend` envelope. The three
/// `persistent_term:get` positions in the sequence below carry zero, one,
/// and two arguments respectively, so an arity regression at the facade
/// must fail here even though the target pair is identical.
fn extract_call_arity(msg: &DistMessage) -> usize {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    // A zero-arity call encodes its args as the empty `Nil` term.
    if matches!(&request[3], Term::Nil) {
        return 0;
    }
    let Term::List { elements, tail } = &request[3] else {
        panic!("args are a list, got {:?}", request[3]);
    };
    assert!(
        matches!(tail.as_ref(), Term::Nil),
        "args list must be proper, got tail {tail:?}"
    );
    elements.len()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Four sequential calls record four envelopes in order with the correct
/// (module, function) pair (reentrant-in-sequence invariant).
///
/// Call sequence: get_all -> info -> get -> get_with_default.
#[test]
fn sequential_calls_send_four_envelopes_in_order() {
    let replies = vec![
        get_all_reply(),
        info_reply(),
        badarg_exit_reply(), // get/1 absent -> Ok(None)
        // get/2 framed by lists:zipwith -> [value]
        proper_list(vec![atom_term("my_default")]),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.get_all().expect("get_all");
    live.info().expect("info");
    live.get(atom_term("key1")).expect("get");
    live.get_with_default(atom_term("key2"), atom_term("default"))
        .expect("get_with_default");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "persistent_term");
    assert_eq!(f0, "get");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "persistent_term");
    assert_eq!(f1, "info");

    // The value probes are framed peer-side: get/1 via lists:map/2 and
    // get/2 via lists:zipwith/3.
    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "lists");
    assert_eq!(f2, "map");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "lists");
    assert_eq!(f3, "zipwith");

    // The three get positions carry zero, one, and two arguments: the
    // target pair alone cannot distinguish them.
    assert_eq!(extract_call_arity(&messages[0]), 0, "get_all arity");
    assert_eq!(
        extract_call_arity(&messages[2]),
        2,
        "get/1 arity (fun, [key])"
    );
    assert_eq!(
        extract_call_arity(&messages[3]),
        3,
        "get/2 arity (fun, [key], [default])"
    );
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// A decode error leaves the connection usable.
#[test]
fn decode_error_connection_remains_usable() {
    // First reply: an atom -- triggers UnexpectedReply for get_all.
    let bad = atom_term("not_a_list");
    // Second reply: valid empty get_all response.
    let good = Term::Nil;
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.get_all();
    assert!(
        matches!(
            first,
            Err(PersistentTermClientError::UnexpectedReply { .. })
        ),
        "first call should fail with UnexpectedReply, got {first:?}"
    );

    let second = live.get_all();
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `PersistentTermClientError::Adapter`.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.get_all().unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `peer()` returns the peer info that was passed at construction.
#[test]
fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
}

/// `info` send failure also surfaces as `PersistentTermClientError::Adapter`.
#[test]
fn info_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.info().unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `get` send failure also surfaces as `PersistentTermClientError::Adapter`.
#[test]
fn get_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.get(atom_term("k")).unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `get_with_default` send failure also surfaces as `PersistentTermClientError::Adapter`.
#[test]
fn get_with_default_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live
        .get_with_default(atom_term("k"), atom_term("d"))
        .unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `Status::Unknown -> PersistentTermClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call envelope,
/// then on the next `poll` emits `DistEvent::Closed`. `Rpc::on_event` handles
/// `Closed` by calling `on_disconnect()` internally, draining pending state;
/// `rpc.poll(pending_id)` then returns `Status::Unknown`, which
/// `drive_pending` surfaces as `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = PersistentTermClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.get_all();
    assert!(
        matches!(result, Err(PersistentTermClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}
