//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - `list_processes` -> `info` -> `info_items` sequence on one
//!   `ProcessInfoClient` records three RPC envelopes in order
//!   (Behavioural guarantee 2: reentrant in sequence).
//! - Dropping `ProcessInfoClient` does not send any extra envelopes
//!   (no cleanup RPC -- both BIFs are read-only).
//! - After a `DecodeItem` error, the next call still sends an envelope
//!   (connection remains usable per Behavioural guarantee 7).

use std::sync::Arc;
use std::sync::Mutex;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc};
use erly_process_info_blocking::{Item, ProcessInfoClient, ProcessInfoClientError};
use erly_symbols::Pid;

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (ProcessInfoClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = ProcessInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn synthetic_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 1, 0, 1)
}

/// Build a minimal valid pid-list reply (for `list_processes`).
fn pid_list_reply() -> Term {
    let p = synthetic_pid();
    Term::List {
        elements: vec![Term::Pid(p)],
        tail: Box::new(Term::Nil),
    }
}

/// Build a minimal valid process_info proplist reply with just status.
fn process_info_reply() -> Term {
    Term::List {
        elements: vec![Term::Tuple(vec![atom_term("status"), atom_term("waiting")])],
        tail: Box::new(Term::Nil),
    }
}

/// Extract the call target (M, F) from a RegSend envelope.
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

/// Behavioural guarantee 2: multiple sequential calls on the same
/// `ProcessInfoClient` are supported. Three calls record three envelopes
/// in order.
#[test]
fn sequential_calls_send_three_envelopes_in_order() {
    let replies = vec![pid_list_reply(), process_info_reply(), process_info_reply()];
    let (mut live, sent) = build_live_with_replies(replies);
    let pid = synthetic_pid();

    live.list_processes().expect("list_processes");
    live.info(pid.clone()).expect("info");
    live.info_items(pid, &[Item::Status]).expect("info_items");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "processes");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "process_info");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "erlang");
    assert_eq!(f2, "process_info");
}

/// Drop does not send any cleanup RPC -- process_info and processes are read-only.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        0,
        "Drop must not send any envelope (no cleanup RPC)"
    );
}

/// Behavioural guarantee 7: a `DecodeItem` error leaves the connection
/// usable. The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    let bad = Term::List {
        elements: vec![Term::Tuple(vec![
            atom_term("status"),
            Term::SmallInteger(99), // wrong shape
        ])],
        tail: Box::new(Term::Nil),
    };
    let good = Term::Atom(atom("undefined")); // dead pid -> Ok(None)
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);
    let pid = synthetic_pid();

    let first = live.info_items(pid.clone(), &[Item::Status]);
    assert!(
        matches!(first, Err(ProcessInfoClientError::DecodeItem { .. })),
        "first call should fail with DecodeItem, got {first:?}"
    );

    let second = live.info(pid);
    assert!(
        matches!(second, Ok(None)),
        "second call should return Ok(None); got {second:?}"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent (one per call), got {}",
        messages.len()
    );
}

/// `Status::Unknown` -> `ProcessInfoClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = ProcessInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.list_processes();
    assert!(
        matches!(result, Err(ProcessInfoClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// Multiple `DictionaryKey` items in one `info_items` call: each produces
/// a `DictionaryEntry` in `ProcessInfo::dictionary_keys`, preserving the
/// requested key and the per-position value from the reply proplist.
///
/// The reply from `erlang:process_info(Pid, [{dictionary, Ka}, {dictionary, Kb}])`
/// is `[{dictionary, Va}, {dictionary, Vb}]`; position `i` in the reply
/// maps to `DictionaryKey(Ki)` in the requested slice.
#[test]
fn multi_dictionary_key_items_accumulate_all_entries() {
    let key_a = atom_term("ka");
    let val_a = atom_term("va");
    let key_b = atom_term("kb");
    let val_b = atom_term("vb");

    // Synthesise the reply OTP would return for two dictionary-key items.
    // Per `erly-process-info`'s `{{dictionary, Key}, Value}` wire shape
    // for `DictionaryKey` items, the outer tag carries the requested key.
    let reply = Term::List {
        elements: vec![
            Term::Tuple(vec![
                Term::Tuple(vec![atom_term("dictionary"), key_a.clone()]),
                val_a.clone(),
            ]),
            Term::Tuple(vec![
                Term::Tuple(vec![atom_term("dictionary"), key_b.clone()]),
                val_b.clone(),
            ]),
        ],
        tail: Box::new(Term::Nil),
    };
    let (mut live, _sent) = build_live_with_replies(vec![reply]);
    let pid = synthetic_pid();

    let info = live
        .info_items(
            pid,
            &[
                Item::DictionaryKey(key_a.clone()),
                Item::DictionaryKey(key_b.clone()),
            ],
        )
        .expect("info_items")
        .expect("process still alive");

    assert_eq!(
        info.dictionary_keys.len(),
        2,
        "expected 2 DictionaryEntry values, got {}",
        info.dictionary_keys.len()
    );
    assert_eq!(info.dictionary_keys[0].key, key_a);
    assert_eq!(
        info.dictionary_keys[0].value,
        Some(val_a),
        "first entry value mismatch"
    );
    assert_eq!(info.dictionary_keys[1].key, key_b);
    assert_eq!(
        info.dictionary_keys[1].value,
        Some(val_b),
        "second entry value mismatch"
    );
}
