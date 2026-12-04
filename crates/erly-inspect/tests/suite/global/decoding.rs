use dreamvm_test_support::otp_harness::mock::{atom, atom_term, proper_list};
use erly_etf::Term;
use erly_inspect::global::{
    GlobalError, parse_del_lock_reply, parse_disconnect_reply, parse_info_reply,
    parse_re_register_name_reply, parse_register_name_reply, parse_registered_names_reply,
    parse_set_lock_reply, parse_sync_reply, parse_unregister_name_reply, parse_whereis_name_reply,
};
use erly_symbols::{NodeName, Pid};

const REGISTERED_NAMES: &str = "global:registered_names";
const WHEREIS_NAME: &str = "global:whereis_name";
const REGISTER_NAME: &str = "global:register_name";
const UNREGISTER_NAME: &str = "global:unregister_name";
const RE_REGISTER_NAME: &str = "global:re_register_name";
const SET_LOCK: &str = "global:set_lock/1";
const DEL_LOCK: &str = "global:del_lock/1";
const SYNC: &str = "global:sync/0";
const DISCONNECT: &str = "global:disconnect/0";
const INFO: &str = "global:info/0";

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn pid_term() -> Term {
    Term::Pid(make_pid())
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

// ---------------------------------------------------------------------------
// sync, disconnect, and info
// ---------------------------------------------------------------------------

#[test]
fn sync_ok_returns_unit() {
    parse_sync_reply(atom_term("ok"), SYNC).expect("sync");
}

#[test]
fn sync_error_preserves_reason() {
    let reason = Term::Tuple(vec![
        atom_term("global_groups_definition_error"),
        atom_term("bad_config"),
    ]);
    let err = parse_sync_reply(Term::Tuple(vec![atom_term("error"), reason.clone()]), SYNC)
        .expect_err("sync should fail");
    assert_eq!(
        err,
        GlobalError::SyncFailed {
            call: SYNC,
            reason: Box::new(reason),
        }
    );
}

#[test]
fn sync_rejects_malformed_reply() {
    let reply = atom_term("true");
    let err = parse_sync_reply(reply.clone(), SYNC).expect_err("sync should reject reply");
    assert_eq!(
        err,
        GlobalError::UnexpectedReply {
            call: SYNC,
            term: Box::new(reply),
        }
    );
}

#[test]
fn sync_badrpc_takes_precedence() {
    let reason = atom_term("nodedown");
    let err = parse_sync_reply(badrpc(reason.clone()), SYNC).expect_err("sync should fail");
    assert_eq!(
        err,
        GlobalError::BadRpc {
            call: SYNC,
            reason: Box::new(reason),
        }
    );
}

#[test]
fn disconnect_decodes_empty_list() {
    let nodes = parse_disconnect_reply(Term::Nil, DISCONNECT).expect("disconnect");
    assert!(nodes.is_empty());
}

#[test]
fn disconnect_decodes_node_names_in_order() {
    let reply = proper_list(vec![atom_term("a@127.0.0.1"), atom_term("b@127.0.0.1")]);
    let nodes = parse_disconnect_reply(reply, DISCONNECT).expect("disconnect");
    assert_eq!(
        nodes,
        vec![
            NodeName::parse("a@127.0.0.1").expect("valid node"),
            NodeName::parse("b@127.0.0.1").expect("valid node"),
        ]
    );
}

#[test]
fn disconnect_rejects_improper_list() {
    let reply = Term::List {
        elements: vec![atom_term("a@127.0.0.1")],
        tail: Box::new(atom_term("tail")),
    };
    let err =
        parse_disconnect_reply(reply, DISCONNECT).expect_err("disconnect should reject reply");
    assert!(matches!(err, GlobalError::UnexpectedReply { .. }));
}

#[test]
fn disconnect_rejects_non_atom_element() {
    let reply = proper_list(vec![Term::SmallInteger(1)]);
    let err =
        parse_disconnect_reply(reply, DISCONNECT).expect_err("disconnect should reject reply");
    assert_eq!(
        err,
        GlobalError::UnexpectedReply {
            call: DISCONNECT,
            term: Box::new(Term::SmallInteger(1)),
        }
    );
}

#[test]
fn disconnect_rejects_invalid_node_name() {
    let reply = proper_list(vec![atom_term("missing-at-sign")]);
    let err =
        parse_disconnect_reply(reply, DISCONNECT).expect_err("disconnect should reject reply");
    assert!(matches!(err, GlobalError::UnexpectedReply { .. }));
}

#[test]
fn disconnect_badrpc_surfaces_bad_rpc() {
    let reason = atom_term("nodedown");
    let err = parse_disconnect_reply(badrpc(reason.clone()), DISCONNECT)
        .expect_err("disconnect should fail");
    assert_eq!(
        err,
        GlobalError::BadRpc {
            call: DISCONNECT,
            reason: Box::new(reason),
        }
    );
}

#[test]
fn info_preserves_opaque_state_term() {
    let state = Term::Tuple(vec![
        atom_term("state"),
        Term::SmallInteger(1),
        proper_list(vec![atom_term("known")]),
    ]);
    assert_eq!(parse_info_reply(state.clone(), INFO).expect("info"), state);
}

#[test]
fn info_badrpc_surfaces_bad_rpc() {
    let reason = atom_term("undef");
    let err = parse_info_reply(badrpc(reason.clone()), INFO).expect_err("info should fail");
    assert_eq!(
        err,
        GlobalError::BadRpc {
            call: INFO,
            reason: Box::new(reason),
        }
    );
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

/// An improper outer list (proper name prefix + non-Nil tail) must be
/// rejected as `UnexpectedReply`, not silently returned as the decoded
/// prefix: a nonempty tail means the reply is not a complete name list.
#[test]
fn registered_names_improper_outer_list_is_unexpected_reply() {
    let reply = Term::List {
        elements: vec![atom_term("my_server")],
        tail: Box::new(atom_term("bad")),
    };
    let err = parse_registered_names_reply(reply, REGISTERED_NAMES).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply for improper outer list, got {err:?}"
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

// ---------------------------------------------------------------------------
// register_name
// ---------------------------------------------------------------------------

#[test]
fn register_name_yes_returns_true() {
    let reply = atom_term("yes");
    let result = parse_register_name_reply(reply, REGISTER_NAME).expect("register_name");
    assert!(result);
}

#[test]
fn register_name_no_returns_false() {
    let reply = atom_term("no");
    let result = parse_register_name_reply(reply, REGISTER_NAME).expect("register_name");
    assert!(!result);
}

#[test]
fn register_name_other_atom_is_unexpected_reply() {
    let reply = atom_term("maybe");
    let err = parse_register_name_reply(reply, REGISTER_NAME).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn register_name_non_atom_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let err = parse_register_name_reply(reply, REGISTER_NAME).expect_err("should fail");
    assert!(matches!(err, GlobalError::UnexpectedReply { .. }));
}

// ---------------------------------------------------------------------------
// unregister_name
// ---------------------------------------------------------------------------

#[test]
fn unregister_name_ok_returns_unit() {
    let reply = atom_term("ok");
    parse_unregister_name_reply(reply, UNREGISTER_NAME).expect("unregister_name");
}

#[test]
fn unregister_name_other_atom_is_unexpected_reply() {
    let reply = atom_term("yes");
    let err = parse_unregister_name_reply(reply, UNREGISTER_NAME).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// re_register_name
// ---------------------------------------------------------------------------

#[test]
fn re_register_name_yes_returns_unit() {
    let reply = atom_term("yes");
    parse_re_register_name_reply(reply, RE_REGISTER_NAME).expect("re_register_name");
}

#[test]
fn re_register_name_no_is_unexpected_reply() {
    // re_register_name/2 never returns `no` per the OTP -spec; a decoder
    // seeing it anyway must not silently accept it.
    let reply = atom_term("no");
    let err = parse_re_register_name_reply(reply, RE_REGISTER_NAME).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// set_lock
// ---------------------------------------------------------------------------

#[test]
fn set_lock_true_returns_true() {
    let reply = atom_term("true");
    let result = parse_set_lock_reply(reply, SET_LOCK).expect("set_lock");
    assert!(result);
}

#[test]
fn set_lock_false_returns_false() {
    let reply = atom_term("false");
    let result = parse_set_lock_reply(reply, SET_LOCK).expect("set_lock");
    assert!(!result);
}

#[test]
fn set_lock_other_atom_is_unexpected_reply() {
    let reply = atom_term("maybe");
    let err = parse_set_lock_reply(reply, SET_LOCK).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// del_lock
// ---------------------------------------------------------------------------

#[test]
fn del_lock_true_returns_unit() {
    let reply = atom_term("true");
    parse_del_lock_reply(reply, DEL_LOCK).expect("del_lock");
}

#[test]
fn del_lock_false_is_unexpected_reply() {
    // del_lock/1,2 never returns `false` per the OTP -spec (`'true'`
    // literal type); a decoder seeing it anyway must not silently accept.
    let reply = atom_term("false");
    let err = parse_del_lock_reply(reply, DEL_LOCK).expect_err("should fail");
    assert!(
        matches!(err, GlobalError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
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
fn registered_names_badrpc_moves_reason_from_owned_reply() {
    let payload = vec![1, 2, 3, 4];
    let payload_ptr = payload.as_ptr();
    let reason = Term::Tuple(vec![atom_term("EXIT"), Term::Binary(payload)]);

    let err = parse_registered_names_reply(badrpc(reason), REGISTERED_NAMES).unwrap_err();
    let GlobalError::BadRpc { reason, .. } = err else {
        panic!("expected BadRpc");
    };
    let Term::Tuple(fields) = reason.as_ref() else {
        panic!("expected EXIT tuple");
    };
    let Term::Binary(payload) = &fields[1] else {
        panic!("expected binary reason payload");
    };

    assert_eq!(payload.as_ptr(), payload_ptr);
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

#[test]
fn register_name_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_register_name_reply(reply, REGISTER_NAME).unwrap_err();
    assert!(
        matches!(
            err,
            GlobalError::BadRpc {
                call: "global:register_name",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn unregister_name_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_unregister_name_reply(reply, UNREGISTER_NAME).unwrap_err();
    assert!(
        matches!(
            err,
            GlobalError::BadRpc {
                call: "global:unregister_name",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn re_register_name_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_re_register_name_reply(reply, RE_REGISTER_NAME).unwrap_err();
    assert!(
        matches!(
            err,
            GlobalError::BadRpc {
                call: "global:re_register_name",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn set_lock_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_set_lock_reply(reply, SET_LOCK).unwrap_err();
    assert!(
        matches!(
            err,
            GlobalError::BadRpc {
                call: "global:set_lock/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn del_lock_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_del_lock_reply(reply, DEL_LOCK).unwrap_err();
    assert!(
        matches!(
            err,
            GlobalError::BadRpc {
                call: "global:del_lock/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}
