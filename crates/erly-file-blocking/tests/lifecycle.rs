//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `read_file -> list_dir -> read_file_info` on one `FileClient`
//!   records three RPC envelopes in order with the correct
//!   (module, function) pair each time (reentrant in sequence).
//! - Dropping `FileClient` does not send any extra envelopes.
//! - After a codec error, the next call still sends a fresh envelope
//!   (connection remains usable).
//! - A `MockAdapter::failing()` adapter surfaces as `FileClientError::Adapter`.
//! - A channel close after send surfaces as `NodeDown`.

use std::sync::Arc;
use std::sync::Mutex;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_file_blocking::{FileClient, FileClientError};
use erly_otp_harness::mock::{
    MockAdapter, atom_term, mock_peer_info, mock_rpc, ok_reply, proper_list,
};

/// A valid `read_file` reply: small binary.
fn read_file_reply() -> Term {
    ok_reply(Term::Binary(b"hello\n".to_vec()))
}

/// A valid `list_dir` reply: empty list.
fn list_dir_reply() -> Term {
    ok_reply(Term::Nil)
}

/// A valid `read_file_info` reply.
fn read_file_info_reply() -> Term {
    let time = Term::Tuple(vec![
        Term::Tuple(vec![
            Term::Integer(2024),
            Term::Integer(1),
            Term::Integer(1),
        ]),
        Term::Tuple(vec![Term::Integer(0), Term::Integer(0), Term::Integer(0)]),
    ]);
    ok_reply(Term::Tuple(vec![
        atom_term("file_info"),
        Term::Integer(6),
        atom_term("regular"),
        atom_term("read"),
        time.clone(),
        time.clone(),
        time,
        Term::Integer(0o644),
        Term::Integer(1),
        Term::Integer(8),
        Term::Integer(0),
        Term::Integer(12345),
        Term::Integer(1000),
        Term::Integer(1000),
    ]))
}

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (FileClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = FileClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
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

/// Three sequential calls record three envelopes in order with the correct
/// (module, function) pair (reentrant-in-sequence invariant).
///
/// Call sequence: read_file -> list_dir -> read_file_info.
#[test]
fn sequential_calls_send_three_envelopes_in_order() {
    let replies = vec![read_file_reply(), list_dir_reply(), read_file_info_reply()];
    let (mut live, sent) = build_live_with_replies(replies);

    live.read_file("/etc/hostname").expect("read_file");
    live.list_dir("/tmp").expect("list_dir");
    live.read_file_info("/etc/hostname")
        .expect("read_file_info");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "file");
    assert_eq!(f0, "read_file");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "file");
    assert_eq!(f1, "list_dir");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "file");
    assert_eq!(f2, "read_file_info");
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
    // First reply: a non-tuple -> decode error (UnexpectedReply).
    let bad = atom_term("badrpc");
    // Second reply: valid empty list.
    let good = list_dir_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.list_dir("/tmp");
    assert!(
        matches!(first, Err(FileClientError::Codec(_))),
        "first call should fail with Codec error, got {first:?}"
    );

    let second = live.list_dir("/tmp");
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `FileClientError::Adapter`.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (adapter, _) = MockAdapter::failing();
    let mut live = FileClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let err = live.read_file("/etc/hostname").unwrap_err();
    assert!(
        matches!(err, FileClientError::Adapter(_)),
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

/// `Status::Unknown` -> `FileClientError::NodeDown` routing path.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = FileClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.read_file("/etc/hostname");
    assert!(
        matches!(result, Err(FileClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// `read_file_with_max` with a zero cap always returns FileTooLarge for
/// non-empty files (even though the reply succeeds codec-wise).
#[test]
fn read_file_with_max_zero_returns_too_large_for_nonempty() {
    // The mock returns a binary with one byte; cap of 0 should reject it.
    let reply = ok_reply(Term::Binary(vec![42u8]));
    let (mut live, _) = build_live_with_replies(vec![reply]);
    let err = live.read_file_with_max("/tmp/x", 0).unwrap_err();
    assert!(
        matches!(
            err,
            FileClientError::Codec(erly_file::FileError::FileTooLarge { .. })
        ),
        "expected FileTooLarge, got {err:?}"
    );
}

/// `read_file_with_max` with an exact-fit cap succeeds.
#[test]
fn read_file_with_max_exact_fit_succeeds() {
    let data = vec![0u8; 100];
    let reply = ok_reply(Term::Binary(data.clone()));
    let (mut live, _) = build_live_with_replies(vec![reply]);
    let result = live.read_file_with_max("/tmp/x", 100).expect("exact fit");
    assert_eq!(result.len(), 100);
}

/// `list_dir` polls in-order; multiple entries decode correctly.
#[test]
fn list_dir_with_entries_returns_decoded_names() {
    use erly_otp_harness::mock::charlist;
    let reply = ok_reply(proper_list(vec![charlist("etc"), charlist("tmp")]));
    let (mut live, _) = build_live_with_replies(vec![reply]);
    let result = live.list_dir("/").expect("list_dir");
    assert_eq!(result, vec!["etc".to_owned(), "tmp".to_owned()]);
}
