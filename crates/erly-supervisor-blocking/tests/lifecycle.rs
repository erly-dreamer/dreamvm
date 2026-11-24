//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `which_children -> count_children -> get_childspec` on
//!   one `SupervisorClient` records three RPC envelopes in order with the
//!   correct (module, function) pair each time (reentrant in sequence).
//! - Dropping `SupervisorClient` does not send any extra envelopes.
//! - After an `UnexpectedReply` decode error, the next call still sends a
//!   fresh envelope (connection remains usable).
//! - A `MockAdapter::failing()` adapter surfaces as
//!   `SupervisorClientError::Adapter`.
//! - `MockAdapter::dropping_after_send` surfaces as
//!   `SupervisorClientError::NodeDown` (`Status::Unknown -> NodeDown` path).

use std::sync::Arc;
use std::sync::Mutex;

use erly_dist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc, proper_list};

use erly_supervisor_blocking::{SupervisorClient, SupervisorClientError};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (SupervisorClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn build_failing_live() -> (SupervisorClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::failing();
    let live = SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// A valid `which_children` reply: single worker entry.
fn which_children_reply() -> Term {
    let entry = Term::Tuple(vec![
        atom_term("worker1"),
        atom_term("undefined"),
        atom_term("worker"),
        proper_list(vec![atom_term("worker_mod")]),
    ]);
    proper_list(vec![entry])
}

/// A valid `count_children` reply.
fn count_children_reply() -> Term {
    proper_list(vec![
        Term::Tuple(vec![atom_term("specs"), Term::SmallInteger(1_u8)]),
        Term::Tuple(vec![atom_term("active"), Term::SmallInteger(0_u8)]),
        Term::Tuple(vec![atom_term("supervisors"), Term::SmallInteger(0_u8)]),
        Term::Tuple(vec![atom_term("workers"), Term::SmallInteger(1_u8)]),
    ])
}

/// A valid `get_childspec` reply: not_found.
fn get_childspec_not_found_reply() -> Term {
    Term::Tuple(vec![atom_term("error"), atom_term("not_found")])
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Three sequential calls record three envelopes in order with the correct
/// (module, function) pair (reentrant-in-sequence invariant).
///
/// Call sequence: which_children -> count_children -> get_childspec.
#[test]
fn sequential_calls_send_three_envelopes_in_order() {
    let replies = vec![
        which_children_reply(),
        count_children_reply(),
        get_childspec_not_found_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    let sup = atom_term("my_sup");
    live.which_children(sup.clone()).expect("which_children");
    live.count_children(sup.clone()).expect("count_children");
    live.get_childspec(sup, atom_term("child1"))
        .expect("get_childspec");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "supervisor");
    assert_eq!(f0, "which_children");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "supervisor");
    assert_eq!(f1, "count_children");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "supervisor");
    assert_eq!(f2, "get_childspec");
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
    // First reply: a non-list atom -- triggers UnexpectedReply for
    // which_children. Avoid the `{badrpc, _}` shape so the upstream
    // `erly_dist::rpc::is_badrpc` detection does not intercept this as a
    // remote crash; the contract under test is "decoder rejects wrong
    // shape and connection survives," not "BadRpc envelope routing."
    let bad = atom_term("not_a_list");
    // Second reply: valid empty children list.
    let good = Term::Nil;
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.which_children(atom_term("my_sup"));
    assert!(
        matches!(first, Err(SupervisorClientError::UnexpectedReply { .. })),
        "first call should fail with UnexpectedReply, got {first:?}"
    );

    let second = live.which_children(atom_term("my_sup"));
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `SupervisorClientError::Adapter`.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.which_children(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::Adapter(_)),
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

/// `count_children` send failure also surfaces as `SupervisorClientError::Adapter`.
#[test]
fn count_children_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.count_children(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `get_childspec` send failure also surfaces as `SupervisorClientError::Adapter`.
#[test]
fn get_childspec_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live
        .get_childspec(atom_term("s"), atom_term("c"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `Status::Unknown -> SupervisorClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.which_children(atom_term("my_sup"));
    assert!(
        matches!(result, Err(SupervisorClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// Compile-level proof that `start_child_typed` is reachable by a consumer
/// holding only this crate.
///
/// Every type the call needs -- `ChildSpec`, the `ChildStart` its only
/// constructor takes, `Restart`, `Shutdown`, `ChildSpecType`, `Atom`,
/// `Term`, `StartChildResult` -- is named through `erly_supervisor_blocking`
/// and nothing else. `ChildSpec::new(id, start)` is `ChildSpec`'s only
/// constructor, so while `ChildStart` was not re-exported here the method
/// could not be called at all without a second `erly-supervisor`
/// dependency. A `pub use` with nothing exercising it is how that
/// regresses, so this test spells every name the long way on purpose.
#[test]
fn start_child_typed_is_callable_through_this_crate_alone() {
    let start = erly_supervisor_blocking::ChildStart::new(
        erly_supervisor_blocking::Atom::known("my_module"),
        erly_supervisor_blocking::Atom::known("start_link"),
        vec![erly_supervisor_blocking::Term::Nil],
    );
    let spec = erly_supervisor_blocking::ChildSpec::new(
        erly_supervisor_blocking::Term::Atom(erly_supervisor_blocking::Atom::known("worker1")),
        start,
    )
    .with_restart(erly_supervisor_blocking::Restart::Permanent)
    .with_shutdown(erly_supervisor_blocking::Shutdown::Millis(5000))
    .with_child_type(erly_supervisor_blocking::ChildSpecType::Worker);

    // `{ok, undefined}` -- the ignore case, so the proof needs no Pid.
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("undefined")]);
    let (mut live, sent) = build_live_with_replies(vec![reply]);

    let result = live
        .start_child_typed(atom_term("my_sup"), &spec)
        .expect("start_child_typed ok");

    assert_eq!(
        result,
        erly_supervisor_blocking::StartChildResult::Started { child: None }
    );
    assert_eq!(
        sent.lock().expect("sent lock").len(),
        1,
        "the typed spec encoded into exactly one outgoing envelope"
    );
}
