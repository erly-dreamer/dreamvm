use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, MockError, atom_term, mock_peer_info, mock_rpc,
};
use erly_dist::blocking::ConnectOptions;
use erly_dist::{DFlags, DistMessage, HandshakeIdentity, HandshakeRole, NodeDownReason};
use erly_etf::Term;
use erly_symbols::NodeName;

use erly_inspect::cluster::blocking::{ClusterClient, ClusterClientError};
use erly_inspect::cluster::{ReplyParseError, SessionError};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (ClusterClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = ClusterClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn build_failing_live() -> (ClusterClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::failing();
    let live = ClusterClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// A valid probe reply: a bare atom (`erlang:node/0` returns the node name).
fn probe_reply() -> Term {
    atom_term("peer@host")
}

/// A valid process_list reply: a proper list of one Pid.
fn process_list_reply() -> Term {
    use erly_symbols::{Atom, Pid};
    let node = Atom::from_utf8(b"peer@host").expect("atom");
    let pid = Pid::new(node, 42, 0, 1);
    Term::List {
        elements: vec![Term::Pid(pid)],
        tail: Box::new(Term::Nil),
    }
}

/// Extract the RPC call target `(module, function)` from a `RegSend` envelope.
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

/// `code_which` maps a `non_existing` reply to `None` and targets `code:which`.
#[test]
fn code_which_non_existing_returns_none() {
    use erly_symbols::Atom;
    let (mut live, sent) = build_live_with_replies(vec![atom_term("non_existing")]);
    let loc = live
        .code_which(Atom::known("no_such_module"))
        .expect("code_which");
    assert!(loc.is_none(), "non_existing maps to None");
    let msgs = sent.lock().unwrap();
    assert_eq!(msgs.len(), 1, "exactly one RPC envelope sent");
    let (m, f) = extract_call_target(&msgs[0]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "which"));
}

/// `code_which` maps a `preloaded` reply to `Some(ModuleSource::Preloaded)`.
#[test]
fn code_which_preloaded_returns_some() {
    use erly_inspect::cluster::blocking::ModuleSource;
    use erly_symbols::Atom;
    let (mut live, _sent) = build_live_with_replies(vec![atom_term("preloaded")]);
    let loc = live.code_which(Atom::known("erlang")).expect("code_which");
    assert_eq!(loc, Some(ModuleSource::Preloaded));
}

/// `peer()` returns the peer info that was passed at construction.
#[test]
fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
    assert_eq!(peer.creation, 7, "mock_peer_info creation must round-trip");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// `close()` does not send any cleanup RPC.
#[test]
fn close_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    live.close();
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "close() must not send any envelope");
}

/// `set_timeout` is callable (compile-time shape check).
#[test]
fn set_timeout_is_callable() {
    let (mut live, _) = build_live_with_replies(vec![]);
    live.set_timeout(Duration::from_secs(10));
}

/// `probe` round-trip: sends `erlang:node/0` and returns the atom.
#[test]
fn probe_round_trip_sends_node_call() {
    let (mut live, sent) = build_live_with_replies(vec![probe_reply()]);
    let result = live.probe();
    assert!(result.is_ok(), "probe should succeed, got {result:?}");
    assert_eq!(result.unwrap().as_str(), "peer@host");

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1, "probe sends exactly one envelope");
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "erlang");
    assert_eq!(f, "node");
}

/// Two sequential calls (probe + process_list) send two envelopes in order.
#[test]
fn sequential_calls_send_envelopes_in_order() {
    let replies = vec![probe_reply(), process_list_reply()];
    let (mut live, sent) = build_live_with_replies(replies);

    live.probe().expect("probe");
    live.process_list().expect("process_list");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "node");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "processes");
}

/// `MockAdapter::failing()` surfaces as `ClusterClientError::Adapter`.
///
/// `SessionError::Adapter(e)` is promoted to the top-level `Adapter` variant
/// with its call label and boxed typed source.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.probe().unwrap_err();
    let ClusterClientError::Adapter { call, source } = err else {
        panic!("expected top-level Adapter, got {err:?}");
    };
    assert_eq!(call, "probe");
    assert!(source.downcast_ref::<MockError>().is_some());
}

/// `process_list` preserves its own call label on adapter failure.
#[test]
fn process_list_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.process_list().unwrap_err();
    let ClusterClientError::Adapter { call, source } = err else {
        panic!("expected top-level Adapter, got {err:?}");
    };
    assert_eq!(call, "process_list");
    assert!(source.downcast_ref::<MockError>().is_some());
}

/// `MockAdapter::dropping_after_send` surfaces as `ClusterClientError::NodeDown`.
///
/// `dropping_after_send` emits `DistEvent::Closed` on the first `poll`,
/// causing `Rpc::on_event` to mark all pending ids unknown. The `Session`
/// drive loop sees `Status::Unknown` -> `SessionError::NodeDown`, which
/// `map_session_error` promotes to `ClusterClientError::NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = ClusterClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.probe();
    assert!(
        matches!(
            result,
            Err(ClusterClientError::NodeDown {
                call: "probe",
                reason: Some(NodeDownReason::ConnectionClosed),
            })
        ),
        "expected NodeDown {{ call: \"probe\", reason: ConnectionClosed }}, got {result:?}"
    );
}

/// A decode error leaves the connection usable for subsequent calls.
///
/// The first reply is a well-formed RPC answer the probe parser rejects
/// (an integer where an atom is expected): the badrpc guard passes it
/// through and the reply parser surfaces `BadReply`, the named
/// decoder-failure branch. The second probe succeeds.
#[test]
fn decode_error_connection_remains_usable() {
    // `probe` expects an atom; an integer reaches the reply parser and
    // triggers the decoder branch, not the `{badrpc, _}` envelope path.
    let bad = Term::SmallInteger(123);
    // Second reply: valid probe atom.
    let good = probe_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.probe();
    let Err(ClusterClientError::Cluster { call, source }) = &first else {
        panic!("first probe with bad reply should fail with the mapped error, got {first:?}");
    };
    assert_eq!(*call, "probe");
    assert!(
        matches!(
            source,
            SessionError::BadReply {
                reason: ReplyParseError::UnexpectedShape {
                    context: "node reply",
                    ..
                }
            }
        ),
        "expected the decoder-failure branch, got {source:?}"
    );

    let second = live.probe();
    assert!(
        second.is_ok(),
        "second probe should succeed, got {second:?}"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

// ---------------------------------------------------------------------------
// connect -- zero-creation guard
// ---------------------------------------------------------------------------

/// `ClusterClient::connect` with a `creation == 0` identity returns
/// `Err(ClusterClientError::ZeroCreation)` before attempting the network
/// handshake. Before the fix this path panicked via `.expect()` inside
/// `connect` (reachable only after a successful dist handshake; moving
/// the check before the network call makes it exercisable without a peer).
///
/// Revert the guard and this test panics instead of returning an Err.
#[test]
fn connect_with_zero_creation_returns_typed_error() {
    let local = HandshakeIdentity::new(
        NodeName::parse("erly@127.0.0.1").unwrap(),
        0, // creation == 0: invalid for distribution-tier RPC
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("nonexistent@127.0.0.1").unwrap();
    let result = ClusterClient::connect(&local, &peer, "cookie", &ConnectOptions::default());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("expected ZeroCreation error, but connect succeeded"),
    };
    assert!(
        matches!(err, ClusterClientError::ZeroCreation(_)),
        "expected ZeroCreation error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Error-mapping invariants
// ---------------------------------------------------------------------------

/// `SessionError::Timeout` maps to `ClusterClientError::RpcTimeout { call }`.
#[test]
fn session_timeout_maps_to_rpc_timeout() {
    use erly_inspect::cluster::SessionError;
    use erly_inspect::cluster::blocking::error::map_session_error;

    let err: SessionError<erly_dist::blocking::DistBlockingError> = SessionError::Timeout;
    let live_err = map_session_error(err, "process_list");
    assert!(
        matches!(
            live_err,
            ClusterClientError::RpcTimeout {
                call: "process_list"
            }
        ),
        "expected RpcTimeout, got {live_err:?}"
    );
}

/// `SessionError::NodeDown` maps to `ClusterClientError::NodeDown { call }`.
#[test]
fn session_node_down_maps_to_node_down() {
    use erly_inspect::cluster::SessionError;
    use erly_inspect::cluster::blocking::error::map_session_error;

    let err: SessionError<erly_dist::blocking::DistBlockingError> =
        SessionError::NodeDown { reason: None };
    let live_err = map_session_error(err, "probe");
    assert!(
        matches!(live_err, ClusterClientError::NodeDown { call: "probe", .. }),
        "expected NodeDown, got {live_err:?}"
    );
}

/// `SessionError::Cluster(_)` retains the originating call.
#[test]
fn session_cluster_error_retains_call() {
    use erly_inspect::cluster::blocking::error::map_session_error;
    use erly_inspect::cluster::{ClusterError, SessionError};

    let inner: SessionError<erly_dist::blocking::DistBlockingError> =
        SessionError::Cluster(ClusterError::InvalidArgument { reason: "test" });
    let live_err = map_session_error(inner, "process_list");
    assert!(
        matches!(
            live_err,
            ClusterClientError::Cluster {
                call: "process_list",
                source: SessionError::Cluster(
                    erly_inspect::cluster::blocking::ClusterError::InvalidArgument {
                        reason: "test"
                    }
                )
            }
        ),
        "expected contextual Cluster(InvalidArgument) retaining the reason, got {live_err:?}"
    );
    assert!(live_err.to_string().contains("during process_list"));
}

/// `SessionError::BadReply` retains the originating call and the typed
/// parser reason.
#[test]
fn session_bad_reply_retains_call() {
    use erly_inspect::cluster::blocking::error::map_session_error;
    use erly_inspect::cluster::{ReplyParseError, SessionError, TermDescription};

    let inner: SessionError<erly_dist::blocking::DistBlockingError> = SessionError::BadReply {
        reason: ReplyParseError::UnexpectedShape {
            context: "test reply",
            got: TermDescription::Atom("unexpected".into()),
        },
    };
    let live_err = map_session_error(inner, "registered");
    let ClusterClientError::Cluster {
        call,
        source: SessionError::BadReply { reason },
    } = &live_err
    else {
        panic!("expected contextual BadReply, got {live_err:?}");
    };
    assert_eq!(*call, "registered");
    // The mapper preserves the injected parser reason verbatim.
    assert_eq!(
        reason,
        &ReplyParseError::UnexpectedShape {
            context: "test reply",
            got: TermDescription::Atom("unexpected".into()),
        },
        "mapped BadReply must retain the structured parser reason"
    );
    assert!(live_err.to_string().contains("during registered"));
}

/// `SessionError::BadRpc(_)` retains the originating call and reason.
#[test]
fn session_bad_rpc_retains_call() {
    use erly_inspect::cluster::SessionError;
    use erly_inspect::cluster::blocking::error::map_session_error;

    let inner: SessionError<erly_dist::blocking::DistBlockingError> =
        SessionError::BadRpc(atom_term("undef"));
    let live_err = map_session_error(inner, "process_list");
    let ClusterClientError::Cluster {
        call,
        source: SessionError::BadRpc(reason),
    } = &live_err
    else {
        panic!("expected contextual BadRpc, got {live_err:?}");
    };
    assert_eq!(*call, "process_list");
    assert_eq!(
        reason,
        &atom_term("undef"),
        "the transferred BadRpc reason must be preserved"
    );
    assert!(live_err.to_string().contains("during process_list"));
}
