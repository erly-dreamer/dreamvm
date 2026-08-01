//! Unit tests for `net_kernel` BIF RPC reply decoding.
//!
//! Covers:
//! - `nodename` reply: bare atom (happy path), non-atom (UnexpectedReply).
//! - `get_state` reply: full state (static/dynamic, shortnames/longnames),
//!   `#{started => no}` (distribution off), unknown atom in `started` field
//!   (DecodeState), unknown atom in `name_type` field (DecodeState), unknown
//!   atom in `name_domain` field (DecodeState), missing `started` key
//!   (MissingStateKey), missing `name` when started (MissingStateKey),
//!   missing `name_type` when started (MissingStateKey),
//!   missing `name_domain` when started (MissingStateKey), non-atom `name`
//!   value (UnexpectedReply), non-map reply (UnexpectedReply), started=no
//!   with name absent (success).
//! - `get_net_ticktime` reply: bare pos_integer (Seconds), bare BigInt
//!   (Seconds), `{ongoing_change_to, pos_integer()}` (ChangingTo),
//!   `{ongoing_change_to, BigInt}` (ChangingTo), `ignored` atom (Ignored),
//!   non-integer bare value (UnexpectedReply), wrong tuple tag
//!   (UnexpectedReply), non-pos int in tuple (UnexpectedReply), atom reply
//!   other than ignored (UnexpectedReply), bare SmallInteger(0) and Integer(0)
//!   (UnexpectedReply), negative Integer and BigInt (UnexpectedReply).
//! - `get_state` short-circuit: `started => no` with extra keys present is
//!   short-circuited -- extras are ignored, decoder returns the Stopped state.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `NetKernelClient`. Lifecycle, reply-envelope
//! unwrapping, and real-OTP integration tests live in `erly-net-kernel-blocking`.

use erly_etf::{BigInt, Sign, Term};
use erly_net_kernel::{
    AllowOutcome, AllowedNodes, DistState, NameDomain, NameType, NetKernelError, NetTicktime,
    NetTicktimeChange, NodenameOutcome, SetoptsOutcome, StartedKind, parse_allow_reply,
    parse_allowed_reply, parse_dflag_unicode_io_reply, parse_get_net_ticktime_reply,
    parse_get_state_reply, parse_nodename_reply, parse_set_net_ticktime_reply, parse_setopts_reply,
};
use erly_otp_harness::mock::atom_term;
use erly_symbols::Atom;

const NODENAME: &str = "net_kernel:nodename";
const GET_STATE: &str = "net_kernel:get_state";
const GET_NET_TICKTIME: &str = "net_kernel:get_net_ticktime";
const SET_NET_TICKTIME: &str = "net_kernel:set_net_ticktime";
const ALLOW: &str = "net_kernel:allow";
const SETOPTS: &str = "net_kernel:setopts";
const DFLAG_UNICODE_IO: &str = "net_kernel:dflag_unicode_io";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a `#{started => Started, name => Name, name_type => NT,
/// name_domain => ND}` map term.
fn full_state_map(started: &str, name: &str, name_type: &str, name_domain: &str) -> Term {
    Term::Map(vec![
        (atom_term("started"), atom_term(started)),
        (atom_term("name"), atom_term(name)),
        (atom_term("name_type"), atom_term(name_type)),
        (atom_term("name_domain"), atom_term(name_domain)),
    ])
}

/// Build a `#{started => no}` map term.
fn no_state_map() -> Term {
    Term::Map(vec![(atom_term("started"), atom_term("no"))])
}

// ===========================================================================
// nodename
// ===========================================================================

#[test]
fn nodename_atom_reply_returns_named() {
    let reply = atom_term("peer@host");
    let result = parse_nodename_reply(reply, NODENAME).expect("nodename");
    match result {
        NodenameOutcome::Named(a) => assert_eq!(a.as_str(), "peer@host"),
        NodenameOutcome::Ignored => panic!("expected Named, got Ignored"),
    }
}

#[test]
fn nodename_ignored_atom_returns_ignored() {
    // OTP's retry_request_maybe/1 returns the bare atom `ignored` when the
    // gen_server is unavailable (net_kernel.erl:760-771). This must map to
    // NodenameOutcome::Ignored, not NodenameOutcome::Named(Atom::known("ignored")).
    let reply = atom_term("ignored");
    let result = parse_nodename_reply(reply, NODENAME).expect("nodename ignored");
    assert!(
        matches!(result, NodenameOutcome::Ignored),
        "expected NodenameOutcome::Ignored, got {result:?}"
    );
}

#[test]
fn nodename_integer_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let err = parse_nodename_reply(reply, NODENAME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn nodename_tuple_reply_is_unexpected_reply() {
    // A non-badrpc tuple is not a valid reply shape.
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let err = parse_nodename_reply(reply, NODENAME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn nodename_unexpected_reply_carries_the_bad_term() {
    let bad = Term::SmallInteger(1);
    let err = parse_nodename_reply(bad.clone(), NODENAME).expect_err("should fail");
    if let NetKernelError::UnexpectedReply { term, .. } = err {
        assert_eq!(*term, bad);
    } else {
        panic!("expected UnexpectedReply");
    }
}

// ===========================================================================
// get_state
// ===========================================================================

#[test]
fn get_state_full_static_shortnames() {
    let reply = full_state_map("static", "peer@host", "static", "shortnames");
    let state = parse_get_state_reply(reply, GET_STATE).expect("get_state");
    assert_eq!(state.started, StartedKind::Static);
    assert_eq!(state.name, Some(Atom::known("peer@host")));
    assert_eq!(state.name_type, Some(NameType::Static));
    assert_eq!(state.name_domain, Some(NameDomain::Shortnames));
}

#[test]
fn get_state_dynamic_longnames() {
    let reply = full_state_map("dynamic", "peer@fully.qualified", "dynamic", "longnames");
    let state = parse_get_state_reply(reply, GET_STATE).expect("get_state");
    assert_eq!(state.started, StartedKind::Dynamic);
    assert_eq!(state.name_type, Some(NameType::Dynamic));
    assert_eq!(state.name_domain, Some(NameDomain::Longnames));
}

#[test]
fn get_state_started_no_returns_no_state() {
    let reply = no_state_map();
    let state = parse_get_state_reply(reply, GET_STATE).expect("get_state");
    assert_eq!(
        state,
        DistState {
            started: StartedKind::No,
            name: None,
            name_type: None,
            name_domain: None,
        }
    );
}

#[test]
fn get_state_unknown_started_atom_is_decode_state() {
    let reply = Term::Map(vec![(atom_term("started"), atom_term("maybe"))]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::DecodeState { field, .. } if field == "started"),
        "expected DecodeState(started), got {err:?}"
    );
}

#[test]
fn get_state_unknown_name_type_atom_is_decode_state() {
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("future_type")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::DecodeState { field, .. } if field == "name_type"),
        "expected DecodeState(name_type), got {err:?}"
    );
}

#[test]
fn get_state_unknown_name_domain_atom_is_decode_state() {
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), atom_term("future_domain")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::DecodeState { field, .. } if field == "name_domain"),
        "expected DecodeState(name_domain), got {err:?}"
    );
}

#[test]
fn get_state_missing_started_key_is_missing_state_key() {
    let reply = Term::Map(vec![
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::MissingStateKey { key, .. } if key == "started"),
        "expected MissingStateKey(started), got {err:?}"
    );
}

#[test]
fn get_state_missing_name_type_when_started_is_missing_state_key() {
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::MissingStateKey { key, .. } if key == "name_type"),
        "expected MissingStateKey(name_type), got {err:?}"
    );
}

#[test]
fn get_state_missing_name_domain_when_started_is_missing_state_key() {
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("static")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::MissingStateKey { key, .. } if key == "name_domain"),
        "expected MissingStateKey(name_domain), got {err:?}"
    );
}

#[test]
fn get_state_non_map_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_state_dynamic_name_undefined_preserved() {
    // When started in dynamic mode but no peer has connected, name = undefined.
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("dynamic")),
        (atom_term("name"), atom_term("undefined")),
        (atom_term("name_type"), atom_term("dynamic")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let state = parse_get_state_reply(reply, GET_STATE).expect("get_state");
    assert_eq!(state.started, StartedKind::Dynamic);
    assert_eq!(state.name, Some(Atom::known("undefined")));
}

#[test]
fn get_state_non_atom_name_value_is_unexpected_reply() {
    // name => SmallInteger(42) is not a valid atom; must surface as a
    // structural mismatch because name is not an enum-discriminant field.
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), Term::SmallInteger(42)),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_state_non_atom_started_value_is_decode_state() {
    // started => SmallInteger(42) must surface as DecodeState, not
    // MissingStateKey. Previously, map_get_atom collapsed absent and
    // wrong-type into None, so a non-atom value was misclassified.
    let reply = Term::Map(vec![(atom_term("started"), Term::SmallInteger(42))]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::DecodeState { field, .. } if field == "started"),
        "expected DecodeState(started), got {err:?}"
    );
}

#[test]
fn get_state_non_atom_name_type_value_is_decode_state() {
    // name_type => SmallInteger(42) must surface as DecodeState, not
    // MissingStateKey. Regression for the absent-vs-wrong-type conflation.
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), Term::SmallInteger(42)),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::DecodeState { field, .. } if field == "name_type"),
        "expected DecodeState(name_type), got {err:?}"
    );
}

#[test]
fn get_state_non_atom_name_domain_value_is_decode_state() {
    // name_domain => SmallInteger(42) must surface as DecodeState, not
    // MissingStateKey. Regression for the absent-vs-wrong-type conflation.
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), Term::SmallInteger(42)),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::DecodeState { field, .. } if field == "name_domain"),
        "expected DecodeState(name_domain), got {err:?}"
    );
}

// ===========================================================================
// get_net_ticktime
// ===========================================================================

#[test]
fn get_net_ticktime_small_int_returns_seconds() {
    let reply = Term::SmallInteger(60);
    let result = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect("get_net_ticktime");
    assert_eq!(result, NetTicktime::Seconds(60));
}

#[test]
fn get_net_ticktime_large_int_returns_seconds() {
    let reply = Term::Integer(120);
    let result = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect("get_net_ticktime");
    assert_eq!(result, NetTicktime::Seconds(120));
}

#[test]
fn get_net_ticktime_ignored_atom_returns_ignored() {
    let reply = atom_term("ignored");
    let result = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect("get_net_ticktime");
    assert_eq!(result, NetTicktime::Ignored);
}

#[test]
fn get_net_ticktime_ongoing_change_to_tuple_returns_changing_to() {
    let reply = Term::Tuple(vec![
        atom_term("ongoing_change_to"),
        Term::SmallInteger(120),
    ]);
    let result = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect("get_net_ticktime");
    assert_eq!(result, NetTicktime::ChangingTo(120));
}

#[test]
fn get_net_ticktime_wrong_tuple_tag_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("unknown_tag"), Term::SmallInteger(60)]);
    let err = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_net_ticktime_non_pos_int_in_tuple_is_unexpected_reply() {
    // The inner value must be a pos_integer; 0 is not valid.
    let reply = Term::Tuple(vec![atom_term("ongoing_change_to"), Term::SmallInteger(0)]);
    let err = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_net_ticktime_unknown_atom_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_net_ticktime_list_reply_is_unexpected_reply() {
    let reply = Term::Nil;
    let err = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_net_ticktime_negative_int_is_unexpected_reply() {
    // pos_integer() means > 0; negative values are invalid.
    let reply = Term::Integer(-60);
    let err = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_net_ticktime_negative_bigint_is_unexpected_reply() {
    // Negative BigInt takes the same pos_integer rejection path as negative
    // Integer, but through the BigInt arm in term_to_u64.
    let reply = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![60],
    });
    let err = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn get_net_ticktime_bigint_returns_seconds() {
    // 5_000_000_000 exceeds i32::MAX; ETF encodes it as BigInt.
    // Little-endian base-256 digits for 5_000_000_000 = 0x12A05F200:
    // [0x00, 0xF2, 0x05, 0x2A, 0x01]
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0xF2, 0x05, 0x2A, 0x01],
    });
    let result = parse_get_net_ticktime_reply(big, GET_NET_TICKTIME).expect("bigint ticktime");
    assert_eq!(result, NetTicktime::Seconds(5_000_000_000));
}

#[test]
fn get_net_ticktime_ongoing_change_to_bigint_returns_changing_to() {
    // {ongoing_change_to, 5_000_000_000} with BigInt inner value.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0xF2, 0x05, 0x2A, 0x01],
    });
    let reply = Term::Tuple(vec![atom_term("ongoing_change_to"), big]);
    let result =
        parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).expect("bigint ongoing_change_to");
    assert_eq!(result, NetTicktime::ChangingTo(5_000_000_000));
}

#[test]
fn get_state_missing_name_when_started_is_missing_state_key() {
    // When started != no, the `name` key is required. A missing name must
    // surface as MissingStateKey rather than silently setting name = None.
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let err = parse_get_state_reply(reply, GET_STATE).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::MissingStateKey { key, .. } if key == "name"),
        "expected MissingStateKey(name), got {err:?}"
    );
}

#[test]
fn get_state_started_no_with_name_absent_succeeds() {
    // When started = no, name is absent from the reply map; decoder
    // short-circuits and returns name: None without requiring the key.
    let reply = no_state_map();
    let state = parse_get_state_reply(reply, GET_STATE).expect("started=no");
    assert_eq!(state.started, StartedKind::No);
    assert_eq!(state.name, None);
}

#[test]
fn get_state_ignored_atom_returns_started_no() {
    // OTP race path: whereis(net_kernel) returns a pid, but the gen_server
    // crashes between the whereis check and gen_server:call completing.
    // request/1 catches the exit and calls retry_request_maybe/1, which
    // returns the bare atom `ignored` for static-name nodes.
    // get_state/0's `_ -> request(get_state)` branch (net_kernel.erl:337-338)
    // does NOT map ignored -> #{started => no} (unlike the `undefined` branch
    // at lines 330-333), so the bare atom passes through.
    // The decoder maps it to the distribution-unavailable DistState to
    // distinguish it from genuine wire corruption in UnexpectedReply.
    let reply = atom_term("ignored");
    let state = parse_get_state_reply(reply, GET_STATE).expect("get_state ignored");
    assert_eq!(
        state.started,
        StartedKind::No,
        "ignored sentinel should map to StartedKind::No"
    );
    assert!(
        state.name.is_none(),
        "name should be None for ignored state"
    );
    assert!(
        state.name_type.is_none(),
        "name_type should be None for ignored state"
    );
    assert!(
        state.name_domain.is_none(),
        "name_domain should be None for ignored state"
    );
}

// ===========================================================================
// allowed
// ===========================================================================

const ALLOWED: &str = "net_kernel:allowed";

/// Helper: build `{ok, [...nodes...]}` tuple reply.
fn ok_nodes(nodes: Vec<&str>) -> Term {
    let elements = nodes.iter().map(|n| atom_term(n)).collect();
    let list = Term::List {
        elements,
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![atom_term("ok"), list])
}

#[test]
fn allowed_ok_empty_list_returns_open() {
    // {ok, []} means any node with matching cookie may connect.
    // Per net_kernel.erl:270-271 (doc comment) and handler lines 1222-1223.
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let result = parse_allowed_reply(reply, ALLOWED).expect("allowed open");
    assert!(
        matches!(result, AllowedNodes::Open),
        "expected AllowedNodes::Open, got {result:?}"
    );
}

#[test]
fn allowed_ok_single_node_returns_restricted() {
    // {ok, ['peer@host']}
    let reply = ok_nodes(vec!["peer@host"]);
    let result = parse_allowed_reply(reply, ALLOWED).expect("allowed single");
    match result {
        AllowedNodes::Restricted(nodes) => {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].as_str(), "peer@host");
        }
        other => panic!("expected Restricted, got {other:?}"),
    }
}

#[test]
fn allowed_ok_multiple_nodes_returns_restricted() {
    // {ok, ['a@host', 'b@host']}
    let reply = ok_nodes(vec!["a@host", "b@host"]);
    let result = parse_allowed_reply(reply, ALLOWED).expect("allowed multi");
    match result {
        AllowedNodes::Restricted(nodes) => {
            assert_eq!(nodes.len(), 2);
            let strs: Vec<&str> = nodes.iter().map(|a| a.as_str()).collect();
            assert!(strs.contains(&"a@host"), "should contain a@host: {strs:?}");
            assert!(strs.contains(&"b@host"), "should contain b@host: {strs:?}");
        }
        other => panic!("expected Restricted, got {other:?}"),
    }
}

#[test]
fn allowed_ignored_atom_returns_ignored() {
    // bare atom `ignored` from retry_request_maybe/1.
    let reply = atom_term("ignored");
    let result = parse_allowed_reply(reply, ALLOWED).expect("allowed ignored");
    assert!(
        matches!(result, AllowedNodes::Ignored),
        "expected AllowedNodes::Ignored, got {result:?}"
    );
}

#[test]
fn allowed_non_ok_tuple_is_unexpected_reply() {
    // {error, something} is not a valid reply shape.
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("something")]);
    let err = parse_allowed_reply(reply, ALLOWED).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn allowed_bare_integer_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let err = parse_allowed_reply(reply, ALLOWED).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn allowed_non_atom_in_node_list_is_unexpected_reply() {
    // {ok, [42]} -- a non-atom in the node list.
    let reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::List {
            elements: vec![Term::SmallInteger(42)],
            tail: Box::new(Term::Nil),
        },
    ]);
    let err = parse_allowed_reply(reply, ALLOWED).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply for non-atom in node list, got {err:?}"
    );
}

// ===========================================================================
// dflag_unicode_io
// ===========================================================================

#[test]
fn dflag_unicode_io_true_atom_returns_true() {
    let reply = atom_term("true");
    let result = parse_dflag_unicode_io_reply(reply, DFLAG_UNICODE_IO).expect("dflag_unicode_io");
    assert!(result, "true atom must decode to bool true");
}

#[test]
fn dflag_unicode_io_false_atom_returns_false() {
    let reply = atom_term("false");
    let result = parse_dflag_unicode_io_reply(reply, DFLAG_UNICODE_IO).expect("dflag_unicode_io");
    assert!(!result, "false atom must decode to bool false");
}

#[test]
fn dflag_unicode_io_ignored_atom_is_unexpected_reply() {
    // dflag_unicode_io/1 is a C BIF (not gen_server-backed); the bare atom
    // `ignored` is not part of its documented reply shape. If a future OTP
    // build returned `ignored`, surfacing it as UnexpectedReply rather than
    // coercing to bool keeps the decoder from fabricating a typed value
    // from a sentinel the BIF does not produce today.
    let reply = atom_term("ignored");
    let err = parse_dflag_unicode_io_reply(reply, DFLAG_UNICODE_IO).expect_err("should fail");
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply for `ignored`, got {err:?}"
    );
}

#[test]
fn dflag_unicode_io_unknown_atom_is_unexpected_reply() {
    let reply = atom_term("maybe");
    let err = parse_dflag_unicode_io_reply(reply, DFLAG_UNICODE_IO).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn dflag_unicode_io_non_atom_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let err = parse_dflag_unicode_io_reply(reply, DFLAG_UNICODE_IO).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn dflag_unicode_io_tuple_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("extra")]);
    let err = parse_dflag_unicode_io_reply(reply, DFLAG_UNICODE_IO).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

// ===========================================================================
// get_net_ticktime -- bare zero cases
// ===========================================================================

#[test]
fn get_net_ticktime_bare_zero_is_unexpected_reply() {
    // OTP spec is pos_integer() so 0 is not valid. Both SmallInteger and
    // Integer encodings of 0 must surface as UnexpectedReply; the decoder
    // must not coerce zero to a Seconds(0) or Ignored.
    let small_zero = Term::SmallInteger(0);
    let err = parse_get_net_ticktime_reply(small_zero, GET_NET_TICKTIME)
        .expect_err("SmallInteger(0) should fail");
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply for SmallInteger(0), got {err:?}"
    );

    let int_zero = Term::Integer(0);
    let err = parse_get_net_ticktime_reply(int_zero, GET_NET_TICKTIME)
        .expect_err("Integer(0) should fail");
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply for Integer(0), got {err:?}"
    );
}

// ===========================================================================
// get_state -- short-circuit with extra keys
// ===========================================================================

#[test]
fn get_state_started_no_with_extra_keys_is_short_circuited() {
    // When started = no, the decoder short-circuits immediately after reading
    // the `started` key. Extra keys (name, name_type, etc.) must be silently
    // ignored; the decoder must not attempt to read or validate them.
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("no")),
        (atom_term("name"), atom_term("foo")),
        (atom_term("name_type"), atom_term("static")),
    ]);
    let state = parse_get_state_reply(reply, GET_STATE).expect("started=no with extras");
    assert_eq!(
        state,
        DistState {
            started: StartedKind::No,
            name: None,
            name_type: None,
            name_domain: None,
        },
        "started=no should short-circuit; extra keys must not affect the result"
    );
}

// ===========================================================================
// set_net_ticktime
// ===========================================================================

#[test]
fn set_net_ticktime_unchanged_atom_returns_unchanged() {
    let reply = atom_term("unchanged");
    let result = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::Unchanged);
}

#[test]
fn set_net_ticktime_change_initiated_atom_returns_change_initiated() {
    let reply = atom_term("change_initiated");
    let result = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::ChangeInitiated);
}

#[test]
fn set_net_ticktime_ignored_atom_returns_ignored() {
    let reply = atom_term("ignored");
    let result = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::Ignored);
}

#[test]
fn set_net_ticktime_ongoing_change_to_tuple_returns_ongoing_change_to() {
    let reply = Term::Tuple(vec![atom_term("ongoing_change_to"), Term::SmallInteger(65)]);
    let result = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::OngoingChangeTo(65));
}

#[test]
fn set_net_ticktime_ongoing_change_to_bigint_returns_ongoing_change_to() {
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0xF2, 0x05, 0x2A, 0x01],
    });
    let reply = Term::Tuple(vec![atom_term("ongoing_change_to"), big]);
    let result =
        parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect("set_net_ticktime bigint");
    assert_eq!(result, NetTicktimeChange::OngoingChangeTo(5_000_000_000));
}

#[test]
fn set_net_ticktime_wrong_tuple_tag_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("unknown_tag"), Term::SmallInteger(65)]);
    let err = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn set_net_ticktime_non_pos_int_in_tuple_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("ongoing_change_to"), Term::SmallInteger(0)]);
    let err = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn set_net_ticktime_unknown_atom_is_unexpected_reply() {
    let reply = atom_term("something_else");
    let err = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn set_net_ticktime_bare_integer_is_unexpected_reply() {
    // Unlike get_net_ticktime/0, set_net_ticktime/1,2 never returns a bare
    // integer -- the closest reply is the ongoing_change_to tuple.
    let reply = Term::SmallInteger(65);
    let err = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

// ===========================================================================
// allow
// ===========================================================================

#[test]
fn allow_ok_atom_returns_allowed() {
    let reply = atom_term("ok");
    let result = parse_allow_reply(reply, ALLOW).expect("allow");
    assert_eq!(result, AllowOutcome::Allowed);
}

#[test]
fn allow_error_atom_returns_rejected() {
    let reply = atom_term("error");
    let result = parse_allow_reply(reply, ALLOW).expect("allow");
    assert_eq!(result, AllowOutcome::Rejected);
}

#[test]
fn allow_ignored_atom_returns_ignored() {
    let reply = atom_term("ignored");
    let result = parse_allow_reply(reply, ALLOW).expect("allow");
    assert_eq!(result, AllowOutcome::Ignored);
}

#[test]
fn allow_unknown_atom_is_unexpected_reply() {
    let reply = atom_term("maybe");
    let err = parse_allow_reply(reply, ALLOW).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn allow_non_atom_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let err = parse_allow_reply(reply, ALLOW).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

#[test]
fn allow_tuple_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("extra")]);
    let err = parse_allow_reply(reply, ALLOW).expect_err("should fail");
    assert!(matches!(err, NetKernelError::UnexpectedReply { .. }));
}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface NetKernelError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). Without first-check detection,
// a {badrpc, nodedown} tuple would surface as UnexpectedReply -- typed
// source discarded.
// ===========================================================================

/// Build a `{badrpc, Reason}` envelope.
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

#[test]
fn nodename_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_nodename_reply(reply, NODENAME).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:nodename",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn nodename_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_nodename_reply(badrpc(reason.clone()), NODENAME).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn get_state_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_state_reply(reply, GET_STATE).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:get_state",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_state_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_get_state_reply(badrpc(reason.clone()), GET_STATE).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn get_net_ticktime_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_net_ticktime_reply(reply, GET_NET_TICKTIME).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:get_net_ticktime",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_net_ticktime_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_get_net_ticktime_reply(badrpc(reason.clone()), GET_NET_TICKTIME).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn allowed_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_allowed_reply(reply, ALLOWED).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:allowed",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn allowed_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_allowed_reply(badrpc(reason.clone()), ALLOWED).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn dflag_unicode_io_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_dflag_unicode_io_reply(reply, DFLAG_UNICODE_IO).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:dflag_unicode_io",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn dflag_unicode_io_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_dflag_unicode_io_reply(badrpc(reason.clone()), DFLAG_UNICODE_IO).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn set_net_ticktime_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_set_net_ticktime_reply(reply, SET_NET_TICKTIME).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:set_net_ticktime",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn set_net_ticktime_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_set_net_ticktime_reply(badrpc(reason.clone()), SET_NET_TICKTIME).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn allow_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_allow_reply(reply, ALLOW).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:allow",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn allow_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_allow_reply(badrpc(reason.clone()), ALLOW).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

// ---------------------------------------------------------------------------
// setopts
// ---------------------------------------------------------------------------

#[test]
fn setopts_ok_atom_returns_ok() {
    let result = parse_setopts_reply(atom_term("ok"), SETOPTS).expect("ok");
    assert_eq!(result, SetoptsOutcome::Ok);
}

#[test]
fn setopts_ignored_atom_returns_ignored() {
    let result = parse_setopts_reply(atom_term("ignored"), SETOPTS).expect("ignored");
    assert_eq!(result, SetoptsOutcome::Ignored);
}

/// `{error, noconnection}` -- the target node was not connected.
#[test]
fn setopts_error_noconnection_returns_error() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("noconnection")]);
    let result = parse_setopts_reply(reply, SETOPTS).expect("error");
    assert_eq!(result, SetoptsOutcome::Error(Atom::known("noconnection")));
}

/// `{error, einval}` -- an inet:posix() reason atom is preserved.
#[test]
fn setopts_error_posix_returns_error() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("einval")]);
    let result = parse_setopts_reply(reply, SETOPTS).expect("error");
    assert_eq!(result, SetoptsOutcome::Error(Atom::known("einval")));
}

/// `{error, enotsup}` -- a listen-socket module lacked `setopts`.
#[test]
fn setopts_error_enotsup_returns_error() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("enotsup")]);
    let result = parse_setopts_reply(reply, SETOPTS).expect("error");
    assert_eq!(result, SetoptsOutcome::Error(Atom::known("enotsup")));
}

/// An unknown bare atom is not a valid `setopts` reply shape.
#[test]
fn setopts_unknown_atom_is_unexpected_reply() {
    let err = parse_setopts_reply(atom_term("weird"), SETOPTS).unwrap_err();
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `{error, {nested, term}}` -- a non-atom `Reason` is a structural
/// mismatch; we do not coerce it.
#[test]
fn setopts_error_non_atom_reason_is_unexpected_reply() {
    let reply = Term::Tuple(vec![
        atom_term("error"),
        Term::Tuple(vec![atom_term("nested"), atom_term("term")]),
    ]);
    let err = parse_setopts_reply(reply, SETOPTS).unwrap_err();
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// A wrong 2-tuple tag (`{ok, foo}`) is not a valid `setopts` reply.
#[test]
fn setopts_wrong_tuple_tag_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("foo")]);
    let err = parse_setopts_reply(reply, SETOPTS).unwrap_err();
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn setopts_bare_integer_is_unexpected_reply() {
    let err = parse_setopts_reply(Term::SmallInteger(1), SETOPTS).unwrap_err();
    assert!(
        matches!(err, NetKernelError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn setopts_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_setopts_reply(reply, SETOPTS).unwrap_err();
    assert!(
        matches!(
            err,
            NetKernelError::BadRpc {
                call: "net_kernel:setopts",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn setopts_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_setopts_reply(badrpc(reason.clone()), SETOPTS).unwrap_err();
    let NetKernelError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}
