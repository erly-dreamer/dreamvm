//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `all_loaded -> which -> module_status -> purge ->
//!   soft_purge` on one `CodeClient` records five RPC envelopes in order
//!   with the correct (module, function) pair each time.
//! - Dropping `CodeClient` does not send any extra envelopes.
//! - After a codec error, the next call still sends a fresh envelope
//!   (connection remains usable).
//! - A `MockAdapter::failing()` adapter surfaces as
//!   `CodeClientError::Adapter`.
//! - A channel close after send surfaces as `NodeDown`.

use std::sync::Arc;
use std::sync::Mutex;

use erly_code_blocking::{CodeClient, CodeClientError};
use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list};

fn make_module() -> erly_symbols::Atom {
    atom("kernel")
}

/// A valid `all_loaded` reply: single entry, preloaded.
fn all_loaded_reply() -> Term {
    let entry = Term::Tuple(vec![atom_term("kernel"), atom_term("preloaded")]);
    proper_list(vec![entry])
}

/// A valid `which` reply: `preloaded`.
fn which_reply() -> Term {
    atom_term("preloaded")
}

/// A valid `module_status` reply: `loaded`.
fn module_status_reply() -> Term {
    atom_term("loaded")
}

/// A valid `purge` reply: `false` (no old code existed).
fn purge_reply() -> Term {
    atom_term("false")
}

/// A valid `soft_purge` reply: `true` (purge succeeded).
fn soft_purge_reply() -> Term {
    atom_term("true")
}

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (CodeClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Extract the call target `(M, F)` from a RegSend envelope.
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

/// Five sequential calls record five envelopes in order with the correct
/// (module, function) pair (reentrant-in-sequence invariant).
#[test]
fn sequential_calls_send_five_envelopes_in_order() {
    let m = make_module();
    let replies = vec![
        all_loaded_reply(),
        which_reply(),
        module_status_reply(),
        purge_reply(),
        soft_purge_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.all_loaded().expect("all_loaded");
    live.which(&m).expect("which");
    live.module_status(&m).expect("module_status");
    live.purge(&m).expect("purge");
    live.soft_purge(&m).expect("soft_purge");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let expected_fns = [
        "all_loaded",
        "which",
        "module_status",
        "purge",
        "soft_purge",
    ];
    for (i, expected_fn) in expected_fns.iter().enumerate() {
        let (m_name, f_name) = extract_call_target(&messages[i]);
        assert_eq!(m_name, "code", "envelope {i} module should be `code`");
        assert_eq!(
            f_name, *expected_fn,
            "envelope {i} function should be `{expected_fn}`"
        );
    }
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// A codec error leaves the connection usable; the next call sends a fresh
/// envelope.
#[test]
fn codec_error_connection_remains_usable() {
    // First reply: something completely wrong.
    let bad = Term::SmallInteger(42);
    // Second reply: valid `all_loaded` reply.
    let good = all_loaded_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.all_loaded();
    assert!(
        matches!(first, Err(CodeClientError::Codec(_))),
        "first call should fail with Codec error, got {first:?}"
    );

    let second = live.all_loaded();
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `CodeClientError::Adapter`.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (adapter, _) = MockAdapter::failing();
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let err = live.all_loaded().unwrap_err();
    assert!(
        matches!(err, CodeClientError::Adapter(_)),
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

/// `Status::Unknown` -> `CodeClientError::NodeDown` routing path.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.all_loaded();
    assert!(
        matches!(result, Err(CodeClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// Unknown `module_status` atom surfaces as `Codec(UnknownAtomValue)`.
#[test]
fn unknown_module_status_atom_surfaces_as_codec_error() {
    let m = make_module();
    let (mut live, _) = build_live_with_replies(vec![atom_term("totally_unknown_status")]);
    let err = live.module_status(&m).unwrap_err();
    assert!(
        matches!(err, CodeClientError::Codec(_)),
        "expected Codec error for unknown atom, got {err:?}"
    );
}
