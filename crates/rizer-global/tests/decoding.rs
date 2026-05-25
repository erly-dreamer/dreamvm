//! Unit tests for `global` BIF RPC reply decoding.
//!
//! Covers:
//! - `registered_names` list: empty, non-empty (atoms + tuples), non-list shape.
//! - `whereis_name` reply: pid (Some), `undefined` atom (None), non-pid/non-undefined shape.
//!
//! Per ADR 0017's test-allocation discipline, decoder edge-case tests live
//! in the codec crate and call `parse_*_reply` directly with hand-built
//! `Term` values. Lifecycle, reply-envelope unwrapping, and real-OTP
//! integration tests live in `rizer-global-blocking`.

use rizer_etf::Term;
use rizer_global::{GlobalError, parse_registered_names_reply, parse_whereis_name_reply};
use rizer_otp_harness::mock::{atom, atom_term, proper_list};
use rizer_symbols::Pid;

const REGISTERED_NAMES: &str = "global:registered_names";
const WHEREIS_NAME: &str = "global:whereis_name";

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn pid_term() -> Term {
    Term::Pid(make_pid())
}

// ---------------------------------------------------------------------------
// registered_names
// ---------------------------------------------------------------------------

#[test]
fn registered_names_empty_list() {
    let reply = Term::Nil;
    let names = parse_registered_names_reply(reply, REGISTERED_NAMES).expect("registered_names");
    assert!(names.is_empty());
}

#[test]
fn registered_names_atom_names() {
    let reply = proper_list(vec![atom_term("my_server"), atom_term("other_server")]);
    let names = parse_registered_names_reply(reply, REGISTERED_NAMES).expect("registered_names");
    assert_eq!(names.len(), 2);
    assert_eq!(names[0], atom_term("my_server"));
    assert_eq!(names[1], atom_term("other_server"));
}

#[test]
fn registered_names_tuple_name() {
    // Names are arbitrary terms; tuple names are legal.
    let tuple_name = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(17)]);
    let reply = proper_list(vec![tuple_name.clone()]);
    let names = parse_registered_names_reply(reply, REGISTERED_NAMES).expect("registered_names");
    assert_eq!(names.len(), 1);
    assert_eq!(names[0], tuple_name);
}

#[test]
fn registered_names_preserves_order() {
    let n1 = atom_term("alpha");
    let n2 = atom_term("beta");
    let n3 = Term::SmallInteger(99);
    let reply = proper_list(vec![n1.clone(), n2.clone(), n3.clone()]);
    let names = parse_registered_names_reply(reply, REGISTERED_NAMES).expect("registered_names");
    assert_eq!(names, vec![n1, n2, n3]);
}

#[test]
fn registered_names_non_list_is_unexpected_reply() {
    // A non-list tuple that is NOT a badrpc envelope -> UnexpectedReply.
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let err = parse_registered_names_reply(reply, REGISTERED_NAMES).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn registered_names_atom_non_list_is_unexpected_reply() {
    let reply = atom_term("error");
    let err = parse_registered_names_reply(reply, REGISTERED_NAMES).expect_err("should fail");
    assert!(matches!(err, GlobalError::UnexpectedReply { .. }));
}

#[test]
fn registered_names_preserves_non_atom_terms_verbatim() {
    // Any term type is a valid name; verify integers pass through.
    let int_name = Term::Integer(1337);
    let reply = proper_list(vec![int_name.clone()]);
    let names = parse_registered_names_reply(reply, REGISTERED_NAMES).expect("registered_names");
    assert_eq!(names[0], int_name);
}

// ---------------------------------------------------------------------------
// whereis_name
// ---------------------------------------------------------------------------

#[test]
fn whereis_name_pid_reply_returns_some_pid() {
    let pid = make_pid();
    let reply = Term::Pid(pid.clone());
    let result = parse_whereis_name_reply(reply, WHEREIS_NAME).expect("whereis_name");
    assert_eq!(result, Some(pid));
}

#[test]
fn whereis_name_undefined_atom_returns_none() {
    let reply = atom_term("undefined");
    let result = parse_whereis_name_reply(reply, WHEREIS_NAME).expect("whereis_name");
    assert_eq!(result, None);
}

#[test]
fn whereis_name_other_atom_is_unexpected_reply() {
    // A different atom (not `undefined`) is not a valid reply shape.
    let reply = atom_term("badrpc");
    let err = parse_whereis_name_reply(reply, WHEREIS_NAME).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn whereis_name_tuple_is_unexpected_reply() {
    // A non-badrpc tuple is not a valid reply shape.
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let err = parse_whereis_name_reply(reply, WHEREIS_NAME).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply for tuple shape, got {err:?}"
    );
}

#[test]
fn whereis_name_integer_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let err = parse_whereis_name_reply(reply, WHEREIS_NAME).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply for integer, got {err:?}"
    );
}

#[test]
fn whereis_name_nil_is_unexpected_reply() {
    let reply = Term::Nil;
    let err = parse_whereis_name_reply(reply, WHEREIS_NAME).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply for nil, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// UnexpectedReply carries the offending term verbatim
// ---------------------------------------------------------------------------

#[test]
fn unexpected_reply_carries_the_bad_term() {
    let bad = Term::Tuple(vec![atom_term("x")]);
    let err = parse_registered_names_reply(bad.clone(), REGISTERED_NAMES).expect_err("should fail");
    let GlobalError::UnexpectedReply { term, .. } = err else {
        panic!("expected UnexpectedReply");
    };
    assert_eq!(*term, bad);
}

#[test]
fn whereis_name_unexpected_reply_carries_the_bad_term() {
    let bad = atom_term("not_undefined");
    let err = parse_whereis_name_reply(bad.clone(), WHEREIS_NAME).expect_err("should fail");
    let GlobalError::UnexpectedReply { term, .. } = err else {
        panic!("expected UnexpectedReply");
    };
    assert_eq!(*term, bad);
}

// ---------------------------------------------------------------------------
// whereis_name with a real pid vs undefined: the only two valid shapes
// ---------------------------------------------------------------------------

#[test]
fn whereis_name_pid_and_undefined_are_only_ok_shapes() {
    // Pid -> Some.
    let r1 = parse_whereis_name_reply(pid_term(), WHEREIS_NAME);
    assert!(r1.is_ok());
    assert!(r1.unwrap().is_some());

    // undefined -> None.
    let r2 = parse_whereis_name_reply(atom_term("undefined"), WHEREIS_NAME);
    assert!(r2.is_ok());
    assert!(r2.unwrap().is_none());

    // Anything else -> Err.
    let r3 = parse_whereis_name_reply(atom_term("anything_else"), WHEREIS_NAME);
    assert!(r3.is_err());
}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface GlobalError::BadRpc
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
fn registered_names_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_registered_names_reply(reply, REGISTERED_NAMES).unwrap_err();
    assert!(
        matches!(
            err,
            GlobalError::BadRpc {
                call: "global:registered_names",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn registered_names_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_registered_names_reply(badrpc(reason.clone()), REGISTERED_NAMES).unwrap_err();
    let GlobalError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn whereis_name_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_whereis_name_reply(reply, WHEREIS_NAME).unwrap_err();
    assert!(
        matches!(
            err,
            GlobalError::BadRpc {
                call: "global:whereis_name",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn whereis_name_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_whereis_name_reply(badrpc(reason.clone()), WHEREIS_NAME).unwrap_err();
    let GlobalError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}
