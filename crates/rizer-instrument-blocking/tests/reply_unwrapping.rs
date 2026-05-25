//! Reply-shape unwrapping tests.
//!
//! Exercises the `{ok, Term}` / `{error, not_enabled}` / malformed /
//! decode-mismatch paths without going through the network. Uses a
//! `ReplyAdapter` that injects canned reply terms as proper alias-send
//! events so the `Rpc` state machine can match them.
//!
//! Per the scope doc DoD: "Reply unwrapping: `{ok, Term}` -> decoded
//! value, `{error, not_enabled}` -> `NotEnabled`, malformed shape ->
//! `UnexpectedReply`, decoded but mismatched ETF -> `Decode { source:
//! InstrumentError::_ }`."

use std::cell::RefCell;
use std::rc::Rc;

use rizer_erldist::DistMessage;
use rizer_etf::Term;
use rizer_instrument_blocking::{
    AllocationsOptions, CarriersOptions, InstrumentClient, InstrumentClientError,
};
use rizer_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};

fn build_live(
    replies: Vec<Term>,
) -> (InstrumentClient<MockAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = InstrumentClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Build a minimal valid `{ok, {HistStart, UnscannedSize, #{}}}` allocations term.
fn valid_allocations_term() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(128), // histogram_start
            Term::SmallInteger(0),   // unscanned_size
            Term::Map(vec![]),       // empty origins map
        ]),
    ])
}

/// Build a minimal valid `{ok, {HistStart, []}}` carriers term.
fn valid_carriers_term() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(128), // histogram_start (OTP default, range [1, 268435456])
            Term::Nil,               // empty carriers list
        ]),
    ])
}

fn not_enabled_term() -> Term {
    Term::Tuple(vec![atom_term("error"), atom_term("not_enabled")])
}

// ---------------------------------------------------------------------------
// Tests: allocations reply shapes
// ---------------------------------------------------------------------------

#[test]
fn allocations_ok_decodes_successfully() {
    let (mut live, _sent) = build_live(vec![valid_allocations_term()]);
    let result = live.allocations(&AllocationsOptions::default());
    assert!(result.is_ok(), "expected Ok(Allocations), got {result:?}");
}

#[test]
fn allocations_not_enabled_surfaces_typed_variant() {
    let (mut live, _sent) = build_live(vec![not_enabled_term()]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentClientError::NotEnabled {
                call: "instrument:allocations"
            }
        ),
        "expected NotEnabled, got {err:?}"
    );
}

#[test]
fn allocations_bare_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("garbage")]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentClientError::UnexpectedReply {
                call: "instrument:allocations",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn allocations_bad_inner_term_yields_decode_error() {
    // `{ok, junk}` -- passes the envelope check but fails the parser.
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentClientError::Decode {
                call: "instrument:allocations",
                ..
            }
        ),
        "expected Decode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: carriers reply shapes
// ---------------------------------------------------------------------------

#[test]
fn carriers_ok_decodes_successfully() {
    let (mut live, _sent) = build_live(vec![valid_carriers_term()]);
    let result = live.carriers(&CarriersOptions::default());
    assert!(result.is_ok(), "expected Ok(Carriers), got {result:?}");
}

#[test]
fn carriers_not_enabled_surfaces_typed_variant() {
    let (mut live, _sent) = build_live(vec![not_enabled_term()]);
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentClientError::NotEnabled {
                call: "instrument:carriers"
            }
        ),
        "expected NotEnabled, got {err:?}"
    );
}

#[test]
fn carriers_bare_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("garbage")]);
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentClientError::UnexpectedReply {
                call: "instrument:carriers",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn carriers_bad_inner_term_yields_decode_error() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentClientError::Decode {
                call: "instrument:carriers",
                ..
            }
        ),
        "expected Decode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadRpc detection
// ---------------------------------------------------------------------------

#[test]
fn allocations_badrpc_nodedown_surfaces_badrpc_variant() {
    // {badrpc, nodedown} -- remote node went away mid-call.
    let term = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let (mut live, _sent) = build_live(vec![term]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    match err {
        InstrumentClientError::BadRpc { call, reason } => {
            assert_eq!(call, "instrument:allocations");
            // reason should be the `nodedown` atom.
            assert!(
                matches!(*reason, Term::Atom(_)),
                "expected Atom reason, got {reason:?}"
            );
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

#[test]
fn allocations_badrpc_exit_tuple_surfaces_badrpc_variant() {
    // {badrpc, {'EXIT', badarg}} -- the shape rpc:call/4 emits when the BIF
    // crashes with badarg (e.g. histogram_width 0 triggering dispatch_gather).
    let exit_tuple = Term::Tuple(vec![atom_term("EXIT"), atom_term("badarg")]);
    let term = Term::Tuple(vec![atom_term("badrpc"), exit_tuple]);
    let (mut live, _sent) = build_live(vec![term]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    match err {
        InstrumentClientError::BadRpc { call, reason } => {
            assert_eq!(call, "instrument:allocations");
            assert!(
                matches!(*reason, Term::Tuple(_)),
                "expected EXIT tuple as reason, got {reason:?}"
            );
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

#[test]
fn carriers_badrpc_nodedown_surfaces_badrpc_variant() {
    let term = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let (mut live, _sent) = build_live(vec![term]);
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    match err {
        InstrumentClientError::BadRpc { call, .. } => {
            assert_eq!(call, "instrument:carriers");
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Decode-error does not invalidate connection (Behavioural guarantee 5)
// ---------------------------------------------------------------------------

#[test]
fn decode_error_does_not_prevent_subsequent_call() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let good = valid_allocations_term();
    let (mut live, _sent) = build_live(vec![bad, good]);

    let first = live.allocations(&AllocationsOptions::default());
    assert!(
        matches!(first, Err(InstrumentClientError::Decode { .. })),
        "first call should fail with Decode"
    );

    let second = live.allocations(&AllocationsOptions::default());
    assert!(
        second.is_ok(),
        "second call on same InstrumentClient should succeed; got {second:?}"
    );
}
