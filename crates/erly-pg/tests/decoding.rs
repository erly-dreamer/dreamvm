//! Unit tests for `pg` BIF RPC reply decoding.
//!
//! Covers:
//! - `which_groups` list: empty, non-empty (atoms + tuples), non-list shape.
//! - `get_members` / `get_local_members` list: empty, pid elements, non-pid
//!   elements, non-list shape.
//! - Shared decoder: `parse_get_local_members_reply` is the same function as
//!   `parse_get_members_reply`, re-exported under a local-members name.
//!
//! Per ADR 0017's test-allocation discipline, decoder edge-case tests live
//! in the codec crate and call `parse_*_reply` directly with hand-built
//! `Term` values. Lifecycle, reply-envelope unwrapping, and real-OTP
//! integration tests live in `erly-pg-blocking`.

use erly_etf::Term;
use erly_otp_harness::mock::{atom, atom_term, proper_list};
use erly_pg::{
    LeaveOutcome, PgError, TermDescription, parse_get_local_members_reply, parse_get_members_reply,
    parse_join_reply, parse_leave_reply, parse_which_groups_reply,
};
use erly_symbols::Pid;

const WHICH_GROUPS: &str = "pg:which_groups";
const GET_MEMBERS: &str = "pg:get_members";
const GET_LOCAL_MEMBERS: &str = "pg:get_local_members";
const JOIN: &str = "pg:join/3";
const LEAVE: &str = "pg:leave/3";

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn pid_term() -> Term {
    Term::Pid(make_pid())
}

// ---------------------------------------------------------------------------
// which_groups
// ---------------------------------------------------------------------------

#[test]
fn which_groups_empty_list() {
    let reply = Term::Nil;
    let groups = parse_which_groups_reply(reply, WHICH_GROUPS).expect("which_groups");
    assert!(groups.is_empty());
}

#[test]
fn which_groups_atom_groups() {
    let reply = proper_list(vec![atom_term("workers"), atom_term("managers")]);
    let groups = parse_which_groups_reply(reply, WHICH_GROUPS).expect("which_groups");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], atom_term("workers"));
    assert_eq!(groups[1], atom_term("managers"));
}

#[test]
fn which_groups_tuple_group() {
    // Groups are arbitrary terms; tuple groups are legal.
    let tuple_group = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(1)]);
    let reply = proper_list(vec![tuple_group.clone()]);
    let groups = parse_which_groups_reply(reply, WHICH_GROUPS).expect("which_groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0], tuple_group);
}

#[test]
fn which_groups_preserves_order() {
    let g1 = atom_term("alpha");
    let g2 = atom_term("beta");
    let g3 = Term::SmallInteger(99);
    let reply = proper_list(vec![g1.clone(), g2.clone(), g3.clone()]);
    let groups = parse_which_groups_reply(reply, WHICH_GROUPS).expect("which_groups");
    assert_eq!(groups, vec![g1, g2, g3]);
}

#[test]
fn which_groups_non_list_is_unexpected_reply() {
    // A non-list, non-badrpc tuple -> UnexpectedReply.
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let err = parse_which_groups_reply(reply, WHICH_GROUPS).expect_err("should fail");
    assert!(
        matches!(err, PgError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn which_groups_atom_non_list_is_unexpected_reply() {
    let reply = atom_term("error");
    let err = parse_which_groups_reply(reply, WHICH_GROUPS).expect_err("should fail");
    assert!(matches!(err, PgError::UnexpectedReply { .. }));
}

// ---------------------------------------------------------------------------
// get_members
// ---------------------------------------------------------------------------

#[test]
fn get_members_empty_list() {
    let reply = Term::Nil;
    let pids = parse_get_members_reply(reply, GET_MEMBERS).expect("get_members");
    assert!(pids.is_empty());
}

#[test]
fn get_members_single_pid() {
    let pid = make_pid();
    let reply = proper_list(vec![Term::Pid(pid.clone())]);
    let pids = parse_get_members_reply(reply, GET_MEMBERS).expect("get_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

#[test]
fn get_members_multiple_pids() {
    let p1 = make_pid();
    let p2 = Pid::new(atom("peer@example"), 42, 7, 3);
    let reply = proper_list(vec![Term::Pid(p1.clone()), Term::Pid(p2.clone())]);
    let pids = parse_get_members_reply(reply, GET_MEMBERS).expect("get_members");
    assert_eq!(pids, vec![p1, p2]);
}

#[test]
fn get_members_non_pid_element_is_decode_member() {
    // A list containing an atom instead of a pid.
    let reply = proper_list(vec![pid_term(), atom_term("not_a_pid")]);
    let err = parse_get_members_reply(reply, GET_MEMBERS).expect_err("should fail");
    assert!(
        matches!(
            err,
            PgError::DecodeMember {
                call: "pg:get_members",
                ..
            }
        ),
        "expected DecodeMember, got {err:?}"
    );
}

#[test]
fn get_members_non_list_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_get_members_reply(reply, GET_MEMBERS).expect_err("should fail");
    assert!(matches!(err, PgError::UnexpectedReply { .. }));
}

#[test]
fn get_members_tuple_is_unexpected_reply() {
    // A non-list, non-badrpc tuple -> UnexpectedReply.
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let err = parse_get_members_reply(reply, GET_MEMBERS).expect_err("should fail");
    assert!(
        matches!(err, PgError::UnexpectedReply { .. }),
        "expected UnexpectedReply for tuple shape, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// get_local_members -- shared decoder re-export
// ---------------------------------------------------------------------------

#[test]
fn get_local_members_empty_list() {
    let reply = Term::Nil;
    let pids = parse_get_local_members_reply(reply, GET_LOCAL_MEMBERS).expect("get_local_members");
    assert!(pids.is_empty());
}

#[test]
fn get_local_members_single_pid() {
    let pid = make_pid();
    let reply = proper_list(vec![Term::Pid(pid.clone())]);
    let pids = parse_get_local_members_reply(reply, GET_LOCAL_MEMBERS).expect("get_local_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

#[test]
fn get_local_members_non_pid_is_decode_member() {
    let reply = proper_list(vec![Term::SmallInteger(42)]);
    let err = parse_get_local_members_reply(reply, GET_LOCAL_MEMBERS).expect_err("should fail");
    assert!(
        matches!(
            err,
            PgError::DecodeMember {
                call: "pg:get_local_members",
                ..
            }
        ),
        "expected DecodeMember, got {err:?}"
    );
}

#[test]
fn get_local_members_non_list_is_unexpected_reply() {
    let reply = atom_term("error");
    let err = parse_get_local_members_reply(reply, GET_LOCAL_MEMBERS).expect_err("should fail");
    assert!(
        matches!(
            err,
            PgError::UnexpectedReply {
                call: "pg:get_local_members",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// TermDescription coverage (via DecodeMember paths)
// ---------------------------------------------------------------------------

#[test]
fn decode_member_description_for_atom() {
    let reply = proper_list(vec![atom_term("not_a_pid")]);
    let err = parse_get_members_reply(reply, GET_MEMBERS).expect_err("should fail");
    if let PgError::DecodeMember { got, .. } = err {
        assert!(matches!(got, TermDescription::Atom(_)));
    } else {
        panic!("expected DecodeMember");
    }
}

#[test]
fn decode_member_description_for_integer() {
    let reply = proper_list(vec![Term::SmallInteger(99)]);
    let err = parse_get_members_reply(reply, GET_MEMBERS).expect_err("should fail");
    if let PgError::DecodeMember { got, .. } = err {
        assert!(matches!(got, TermDescription::Integer(99)));
    } else {
        panic!("expected DecodeMember");
    }
}

#[test]
fn decode_member_description_for_tuple() {
    let reply = proper_list(vec![Term::Tuple(vec![atom_term("a"), atom_term("b")])]);
    let err = parse_get_members_reply(reply, GET_MEMBERS).expect_err("should fail");
    if let PgError::DecodeMember { got, .. } = err {
        assert!(matches!(got, TermDescription::Tuple(2)));
    } else {
        panic!("expected DecodeMember");
    }
}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface PgError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). Without first-check detection,
// a {badrpc, nodedown} tuple would surface as UnexpectedReply -- typed
// source discarded.
//
// Note: which_groups against an unknown scope also surfaces as
// {badrpc, {'EXIT', {badarg, _}}}; that shape now routes to BadRpc as well.
// ===========================================================================

/// Build a `{badrpc, Reason}` envelope.
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn binary_reason() -> (Term, *const u8) {
    let bytes = vec![1, 2, 3, 4];
    let allocation = bytes.as_ptr();
    (Term::Binary(bytes), allocation)
}

fn assert_binary_reason_moved(err: PgError, call: &'static str, allocation: *const u8) {
    let PgError::BadRpc {
        call: got_call,
        reason,
    } = err
    else {
        panic!("expected BadRpc");
    };
    assert_eq!(got_call, call);
    let Term::Binary(bytes) = reason.as_ref() else {
        panic!("expected binary reason");
    };
    assert_eq!(bytes.as_ptr(), allocation);
}

#[test]
fn which_groups_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_which_groups_reply(reply, WHICH_GROUPS).unwrap_err();
    assert!(
        matches!(
            err,
            PgError::BadRpc {
                call: "pg:which_groups",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn which_groups_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_which_groups_reply(badrpc(reason), WHICH_GROUPS).unwrap_err();
    assert_binary_reason_moved(err, WHICH_GROUPS, allocation);
}

#[test]
fn which_groups_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_which_groups_reply(badrpc(reason.clone()), WHICH_GROUPS).unwrap_err();
    let PgError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn get_members_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_members_reply(reply, GET_MEMBERS).unwrap_err();
    assert!(
        matches!(
            err,
            PgError::BadRpc {
                call: "pg:get_members",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_members_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_get_members_reply(badrpc(reason), GET_MEMBERS).unwrap_err();
    assert_binary_reason_moved(err, GET_MEMBERS, allocation);
}

#[test]
fn get_members_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_get_members_reply(badrpc(reason.clone()), GET_MEMBERS).unwrap_err();
    let PgError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn get_local_members_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_local_members_reply(reply, GET_LOCAL_MEMBERS).unwrap_err();
    assert!(
        matches!(
            err,
            PgError::BadRpc {
                call: "pg:get_local_members",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_local_members_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_get_local_members_reply(badrpc(reason.clone()), GET_LOCAL_MEMBERS).unwrap_err();
    let PgError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn which_groups_improper_list_surfaces_unexpected_reply() {
    // OTP never sends improper lists for this BIF, but the decoder must
    // reject the shape rather than silently dropping the tail.
    let reply = Term::List {
        elements: vec![atom_term("a"), atom_term("b")],
        tail: Box::new(atom_term("not_nil")),
    };
    let err = parse_which_groups_reply(reply, WHICH_GROUPS).unwrap_err();
    assert!(
        matches!(err, PgError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn get_members_improper_list_surfaces_unexpected_reply() {
    let reply = Term::List {
        elements: vec![],
        tail: Box::new(atom_term("not_nil")),
    };
    let err = parse_get_members_reply(reply, GET_MEMBERS).unwrap_err();
    assert!(
        matches!(err, PgError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn get_local_members_improper_list_surfaces_unexpected_reply() {
    let reply = Term::List {
        elements: vec![],
        tail: Box::new(atom_term("not_nil")),
    };
    let err = parse_get_local_members_reply(reply, GET_LOCAL_MEMBERS).unwrap_err();
    assert!(
        matches!(
            err,
            PgError::UnexpectedReply {
                call: "pg:get_local_members",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ===========================================================================
// join
// ===========================================================================

#[test]
fn join_ok_reply_returns_unit() {
    parse_join_reply(atom_term("ok"), JOIN).expect("join/3 ok");
}

#[test]
fn join_non_ok_atom_is_unexpected_reply() {
    let err = parse_join_reply(atom_term("error"), JOIN).expect_err("should fail");
    assert!(matches!(err, PgError::UnexpectedReply { .. }));
}

#[test]
fn join_non_atom_reply_is_unexpected_reply() {
    let err = parse_join_reply(pid_term(), JOIN).expect_err("should fail");
    assert!(matches!(err, PgError::UnexpectedReply { .. }));
}

#[test]
fn join_nolocal_badrpc_surfaces_bad_rpc() {
    // A non-local pid makes ensure_local raise error({nolocal, Pid}); over
    // rpc that arrives as {badrpc, {'EXIT', {{nolocal, _}, _}}}.
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![
            Term::Tuple(vec![atom_term("nolocal"), pid_term()]),
            Term::Nil,
        ]),
    ]);
    let err = parse_join_reply(badrpc(reason.clone()), JOIN).unwrap_err();
    let PgError::BadRpc { call, reason: got } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(call, JOIN);
    assert_eq!(*got, reason);
}

#[test]
fn join_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_join_reply(badrpc(reason), JOIN).unwrap_err();
    assert_binary_reason_moved(err, JOIN, allocation);
}

// ===========================================================================
// leave
// ===========================================================================

#[test]
fn leave_ok_reply_returns_left() {
    let outcome = parse_leave_reply(atom_term("ok"), LEAVE).expect("leave/3 ok");
    assert_eq!(outcome, LeaveOutcome::Left);
}

#[test]
fn leave_not_joined_reply_returns_not_joined() {
    let outcome = parse_leave_reply(atom_term("not_joined"), LEAVE).expect("leave/3 not_joined");
    assert_eq!(outcome, LeaveOutcome::NotJoined);
}

#[test]
fn leave_other_atom_is_unexpected_reply() {
    let err = parse_leave_reply(atom_term("error"), LEAVE).expect_err("should fail");
    assert!(matches!(err, PgError::UnexpectedReply { .. }));
}

#[test]
fn leave_non_atom_reply_is_unexpected_reply() {
    let err = parse_leave_reply(Term::SmallInteger(1), LEAVE).expect_err("should fail");
    assert!(matches!(err, PgError::UnexpectedReply { .. }));
}

#[test]
fn leave_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_leave_reply(badrpc(reason), LEAVE).unwrap_err();
    assert_binary_reason_moved(err, LEAVE, allocation);
}

#[test]
fn leave_badrpc_nodedown_surfaces_bad_rpc() {
    let err = parse_leave_reply(badrpc(atom_term("nodedown")), LEAVE).unwrap_err();
    assert!(
        matches!(
            err,
            PgError::BadRpc {
                call: "pg:leave/3",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}
