//! Reply-shape unwrapping tests.
//!
//! Exercises all reply paths without going through the network. Uses a
//! `ReplyAdapter` that injects canned reply terms as proper alias-send
//! events so the `Rpc` state machine can match them.
//!
//! Per the scope doc DoD:
//! - `available()` `true` / `false` atom handling.
//! - `available()` malformed (integer reply) -> `UnexpectedReply`.
//! - `start` returns `true` -> proceeds; reply not `true` -> `UnexpectedReply`.
//! - `stats` returns a valid msacc_data list -> decoded `MsaccData`.
//! - `stats` returns malformed shape -> `UnexpectedReply` or `Decode`.
//! - `Decode` error does not invalidate the connection.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::DistMessage;
use rizer_etf::Term;
use rizer_msacc_live::{MsaccLive, MsaccLiveError};
use rizer_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};

fn build_live(replies: Vec<Term>) -> (MsaccLive<MockAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = MsaccLive::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Build a minimal valid msacc_data list with one scheduler thread.
///
/// Shape: `[#{'$type' => msacc_data, type => scheduler, id => 1,
///            counters => #{sleep => 0}}]`
fn valid_msacc_data_list() -> Term {
    let thread_map = Term::Map(vec![
        (atom_term("$type"), atom_term("msacc_data")),
        (atom_term("type"), atom_term("scheduler")),
        (atom_term("id"), Term::SmallInteger(1)),
        (
            atom_term("counters"),
            Term::Map(vec![(atom_term("sleep"), Term::SmallInteger(0))]),
        ),
    ]);
    Term::List {
        elements: vec![thread_map],
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// available() tests
// ---------------------------------------------------------------------------

#[test]
fn available_true_atom_returns_ok_true() {
    let (mut live, _sent) = build_live(vec![atom_term("true")]);
    let result = live.available();
    assert!(
        matches!(result, Ok(true)),
        "expected Ok(true), got {result:?}"
    );
}

#[test]
fn available_false_atom_returns_ok_false() {
    let (mut live, _sent) = build_live(vec![atom_term("false")]);
    let result = live.available();
    assert!(
        matches!(result, Ok(false)),
        "expected Ok(false), got {result:?}"
    );
}

#[test]
fn available_integer_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(1)]);
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:available",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn available_tuple_reply_is_unexpected() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("nope")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:available",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() -- start reply checks
// ---------------------------------------------------------------------------

#[test]
fn sample_start_not_true_yields_unexpected_reply() {
    // start/1 returns false -> UnexpectedReply (spec says -> true always)
    let (mut live, _sent) = build_live(vec![atom_term("false")]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:start",
                ..
            }
        ),
        "expected UnexpectedReply for start, got {err:?}"
    );
}

#[test]
fn sample_start_integer_reply_yields_unexpected_reply() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(0)]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:start",
                ..
            }
        ),
        "expected UnexpectedReply for start integer reply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// stats() / sample() -- stats reply decoding
// ---------------------------------------------------------------------------

#[test]
fn stats_valid_list_decodes_to_msacc_data() {
    let (mut live, _sent) = build_live(vec![valid_msacc_data_list()]);
    let result = live.stats();
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    let data = result.unwrap();
    assert_eq!(data.threads().len(), 1);
}

#[test]
fn stats_empty_list_decodes_to_zero_thread_msacc_data() {
    let (mut live, _sent) = build_live(vec![Term::Nil]);
    let result = live.stats();
    assert!(result.is_ok(), "expected Ok(MsaccData) for empty list");
    assert_eq!(result.unwrap().threads().len(), 0);
}

#[test]
fn stats_malformed_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("garbage")]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn stats_tuple_reply_is_unexpected() {
    // instrument-live style {ok, _} does NOT apply to msacc:stats/0
    let bad = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply for tuple reply, got {err:?}"
    );
}

#[test]
fn stats_improper_list_reply_is_unexpected() {
    // An improper list (tail != Nil) is not a valid reply shape.
    // BG 6: "Anything that is not a proper list (or Nil for an empty result)
    // is UnexpectedReply." The wrapper must catch this before parse_term.
    let improper = Term::List {
        elements: vec![atom_term("scheduler")],
        tail: Box::new(atom_term("not_nil")),
    };
    let (mut live, _sent) = build_live(vec![improper]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply for improper list, got {err:?}"
    );
}

#[test]
fn stats_list_with_malformed_thread_map_yields_decode() {
    // A list, but containing something that is not a valid thread map.
    let bad_thread = Term::SmallInteger(42);
    let bad_list = Term::List {
        elements: vec![bad_thread],
        tail: Box::new(Term::Nil),
    };
    let (mut live, _sent) = build_live(vec![bad_list]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::Decode {
                call: "msacc:stats",
                ..
            }
        ),
        "expected Decode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() success path
// ---------------------------------------------------------------------------

#[test]
fn sample_valid_flow_returns_msacc_data() {
    // Two replies queued: true (from start/1), then the data list (from stats/0).
    let (mut live, _sent) = build_live(vec![atom_term("true"), valid_msacc_data_list()]);
    let result = live.sample(Duration::from_millis(1));
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    assert_eq!(result.unwrap().threads().len(), 1);
}

// ---------------------------------------------------------------------------
// Decode error does not invalidate the connection (BG 5)
// ---------------------------------------------------------------------------

#[test]
fn decode_error_does_not_prevent_subsequent_call() {
    // First stats() call gets a malformed list -> Decode.
    // Second stats() call gets a valid list -> Ok.
    let bad_thread = Term::SmallInteger(99);
    let bad_list = Term::List {
        elements: vec![bad_thread],
        tail: Box::new(Term::Nil),
    };
    let good = valid_msacc_data_list();
    let (mut live, _sent) = build_live(vec![bad_list, good]);

    let first = live.stats();
    assert!(
        matches!(first, Err(MsaccLiveError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.stats();
    assert!(
        second.is_ok(),
        "second call on same MsaccLive should succeed; got {second:?}"
    );
}
