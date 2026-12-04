use dreamvm_test_support::otp_harness::mock::{atom, atom_term, proper_list};
use erly_etf::Term;
use erly_inspect::supervisor::{
    ChildCounts, ChildModules, ChildMutationReason, ChildSpecValidation, ChildState, ChildType,
    StartChildResult, SupervisorError, TermDescription, parse_check_childspecs_reply,
    parse_count_children_reply, parse_delete_child_reply, parse_get_callback_module_reply,
    parse_get_childspec_reply, parse_restart_child_reply, parse_start_child_reply,
    parse_stop_reply, parse_terminate_child_reply, parse_which_child_reply,
    parse_which_children_reply,
};
use erly_symbols::Pid;

const WHICH_CHILDREN: &str = "supervisor:which_children";
const WHICH_CHILD: &str = "supervisor:which_child";
const COUNT_CHILDREN: &str = "supervisor:count_children";
const GET_CHILDSPEC: &str = "supervisor:get_childspec";
const RESTART_CHILD: &str = "supervisor:restart_child";
const TERMINATE_CHILD: &str = "supervisor:terminate_child";
const DELETE_CHILD: &str = "supervisor:delete_child";
const STOP: &str = "supervisor:stop";
const GET_CALLBACK_MODULE: &str = "supervisor:get_callback_module";

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn pid_term() -> Term {
    Term::Pid(make_pid())
}

/// Build a valid `{Id, Child, Type, Modules}` tuple.
fn child_tuple(id: Term, child: Term, typ: &str, modules: Term) -> Term {
    Term::Tuple(vec![id, child, atom_term(typ), modules])
}

/// Build a `{atom, NonNegInt}` proplist pair using `SmallInteger`.
fn count_pair(key: &str, val: u8) -> Term {
    Term::Tuple(vec![atom_term(key), Term::SmallInteger(val)])
}

/// Build a `{atom, Integer}` proplist pair using `Integer` (32-bit).
fn count_pair_integer(key: &str, val: i32) -> Term {
    Term::Tuple(vec![atom_term(key), Term::Integer(val)])
}

/// Build the standard four-counter proplist reply.
fn count_children_reply(specs: u8, active: u8, supervisors: u8, workers: u8) -> Term {
    proper_list(vec![
        count_pair("specs", specs),
        count_pair("active", active),
        count_pair("supervisors", supervisors),
        count_pair("workers", workers),
    ])
}

// ===========================================================================
// which_children
// ===========================================================================

#[test]
fn which_children_empty_list() {
    let reply = Term::Nil;
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert!(result.is_empty());
}

#[test]
fn which_child_found_decodes_child_info() {
    let pid = make_pid();
    let reply = Term::Tuple(vec![
        atom_term("ok"),
        child_tuple(
            atom_term("my_worker"),
            Term::Pid(pid.clone()),
            "worker",
            proper_list(vec![atom_term("my_mod")]),
        ),
    ]);
    let child = parse_which_child_reply(reply, WHICH_CHILD)
        .expect("which_child")
        .expect("found");
    assert_eq!(child.id, atom_term("my_worker"));
    assert_eq!(child.child, ChildState::Pid(pid));
    assert_eq!(child.child_type, ChildType::Worker);
    assert_eq!(child.modules, ChildModules::Static(vec![atom("my_mod")]));
}

#[test]
fn which_child_not_found_returns_none() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    assert_eq!(
        parse_which_child_reply(reply, WHICH_CHILD).expect("which_child"),
        None
    );
}

#[test]
fn which_child_simple_one_for_one_is_typed_strategy_error() {
    // A simple_one_for_one supervisor answers a non-pid Id with
    // {error, simple_one_for_one} (supervisor.erl handle_call arm at
    // lines 1182-1185). That documented strategy error must not surface
    // as a wire-shape mismatch.
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("simple_one_for_one")]);
    match parse_which_child_reply(reply, WHICH_CHILD) {
        Err(SupervisorError::ChildMutationFailed { call, reason }) => {
            assert_eq!(call, WHICH_CHILD);
            assert_eq!(reason, ChildMutationReason::SimpleOneForOne);
        }
        other => panic!("expected ChildMutationFailed(SimpleOneForOne), got {other:?}"),
    }
}

#[test]
fn which_child_malformed_child_is_decode_child() {
    let reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![atom_term("too_short")]),
    ]);
    assert!(matches!(
        parse_which_child_reply(reply, WHICH_CHILD),
        Err(SupervisorError::DecodeChild { .. })
    ));
}

#[test]
fn which_child_unexpected_error_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("noproc")]);
    assert!(matches!(
        parse_which_child_reply(reply, WHICH_CHILD),
        Err(SupervisorError::UnexpectedReply { .. })
    ));
}

#[test]
fn which_child_badrpc_is_detected_before_shape_decode() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    assert!(matches!(
        parse_which_child_reply(reply, WHICH_CHILD),
        Err(SupervisorError::BadRpc { .. })
    ));
}

#[test]
fn check_childspecs_decodes_valid_and_invalid() {
    assert_eq!(
        parse_check_childspecs_reply(atom_term("ok"), "supervisor:check_childspecs").unwrap(),
        ChildSpecValidation::Valid
    );
    let reason = Term::Tuple(vec![atom_term("invalid_child_spec"), Term::Integer(7)]);
    assert_eq!(
        parse_check_childspecs_reply(
            Term::Tuple(vec![atom_term("error"), reason.clone()]),
            "supervisor:check_childspecs",
        )
        .unwrap(),
        ChildSpecValidation::Invalid { reason }
    );
}

#[test]
fn check_childspecs_rejects_malformed_and_detects_badrpc() {
    assert!(matches!(
        parse_check_childspecs_reply(Term::Nil, "supervisor:check_childspecs"),
        Err(SupervisorError::UnexpectedReply { .. })
    ));
    assert!(matches!(
        parse_check_childspecs_reply(
            Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]),
            "supervisor:check_childspecs",
        ),
        Err(SupervisorError::BadRpc { .. })
    ));
}

#[test]
fn which_children_single_worker_pid() {
    let pid = make_pid();
    let entry = child_tuple(
        atom_term("my_worker"),
        Term::Pid(pid.clone()),
        "worker",
        proper_list(vec![atom_term("my_module")]),
    );
    let reply = proper_list(vec![entry]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(result.len(), 1);
    let info = &result[0];
    assert_eq!(info.id, atom_term("my_worker"));
    assert_eq!(info.child, ChildState::Pid(pid));
    assert_eq!(info.child_type, ChildType::Worker);
    assert_eq!(
        info.modules,
        ChildModules::Static(vec![erly_symbols::Atom::from_utf8(b"my_module").unwrap()])
    );
}

#[test]
fn which_children_supervisor_type() {
    let entry = child_tuple(
        atom_term("child_sup"),
        pid_term(),
        "supervisor",
        proper_list(vec![atom_term("child_sup_mod")]),
    );
    let reply = proper_list(vec![entry]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(result[0].child_type, ChildType::Supervisor);
}

#[test]
fn which_children_undefined_id_preserved_verbatim() {
    // simple_one_for_one supervisors return `undefined` for id; standard
    // supervisors may also use {id => undefined, ...} child specs. In
    // both cases the literal atom must be preserved, not mapped to None.
    let entry = child_tuple(
        atom_term("undefined"),
        pid_term(),
        "worker",
        proper_list(vec![atom_term("worker_mod")]),
    );
    let reply = proper_list(vec![entry]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(
        result[0].id,
        atom_term("undefined"),
        "undefined id must be preserved verbatim on the wire"
    );
}

#[test]
fn which_children_compound_id_preserved_verbatim() {
    let id = Term::Tuple(vec![
        atom_term("pool"),
        proper_list(vec![Term::SmallInteger(7), atom_term("blue")]),
    ]);
    let entry = child_tuple(
        id.clone(),
        pid_term(),
        "worker",
        proper_list(vec![atom_term("worker_mod")]),
    );
    let reply = proper_list(vec![entry]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(result[0].id, id);
}

#[test]
fn which_children_child_state_restarting() {
    let entry = child_tuple(
        atom_term("slow_child"),
        atom_term("restarting"),
        "worker",
        proper_list(vec![atom_term("slow_mod")]),
    );
    let reply = proper_list(vec![entry]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(result[0].child, ChildState::Restarting);
}

#[test]
fn which_children_child_state_undefined() {
    // Temporary children that have exited show `undefined` for the child pid.
    let entry = child_tuple(
        atom_term("temp_child"),
        atom_term("undefined"),
        "worker",
        proper_list(vec![atom_term("temp_mod")]),
    );
    let reply = proper_list(vec![entry]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(result[0].child, ChildState::Undefined);
}

#[test]
fn which_children_dynamic_modules() {
    // gen_event handlers use `dynamic` for their module list.
    let entry = child_tuple(
        atom_term("event_mgr"),
        pid_term(),
        "worker",
        atom_term("dynamic"),
    );
    let reply = proper_list(vec![entry]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(result[0].modules, ChildModules::Dynamic);
}

#[test]
fn which_children_multiple_entries_preserved_in_order() {
    let e1 = child_tuple(
        atom_term("child_a"),
        pid_term(),
        "worker",
        atom_term("dynamic"),
    );
    let e2 = child_tuple(
        atom_term("child_b"),
        atom_term("restarting"),
        "supervisor",
        proper_list(vec![atom_term("child_b_mod")]),
    );
    let reply = proper_list(vec![e1, e2]);
    let result = parse_which_children_reply(reply, WHICH_CHILDREN).expect("which_children");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].id, atom_term("child_a"));
    assert_eq!(result[1].id, atom_term("child_b"));
}

#[test]
fn which_children_non_list_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(matches!(err, SupervisorError::UnexpectedReply { .. }));
}

#[test]
fn which_children_tuple_reply_is_unexpected_reply() {
    // A 2-tuple that is NOT a badrpc envelope is UnexpectedReply.
    // (badrpc tuples now surface as BadRpc; tested in the badrpc section below.)
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("something")]);
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(matches!(err, SupervisorError::UnexpectedReply { .. }));
}

#[test]
fn which_children_non_tuple_entry_is_decode_child() {
    let reply = proper_list(vec![atom_term("not_a_tuple")]);
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(matches!(err, SupervisorError::DecodeChild { .. }));
}

#[test]
fn which_children_wrong_arity_tuple_is_decode_child() {
    // 3-tuple instead of 4-tuple.
    let entry = Term::Tuple(vec![atom_term("id"), pid_term(), atom_term("worker")]);
    let reply = proper_list(vec![entry]);
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(matches!(
        err,
        SupervisorError::DecodeChild {
            got: TermDescription::Tuple(3),
            ..
        }
    ));
}

#[test]
fn which_children_bad_child_type_is_decode_child() {
    let entry = child_tuple(
        atom_term("id"),
        pid_term(),
        "unknown_type",
        atom_term("dynamic"),
    );
    let reply = proper_list(vec![entry]);
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(matches!(
        err,
        SupervisorError::DecodeChild {
            got: TermDescription::Tuple(4),
            ..
        }
    ));
}

#[test]
fn which_children_bad_child_state_is_decode_child() {
    // An integer is not a valid Child field.
    let entry = Term::Tuple(vec![
        atom_term("id"),
        Term::SmallInteger(99),
        atom_term("worker"),
        atom_term("dynamic"),
    ]);
    let reply = proper_list(vec![entry]);
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(matches!(err, SupervisorError::DecodeChild { .. }));
}

#[test]
fn which_children_modules_non_atom_list_is_decode_child() {
    // The modules list must contain atoms; an integer inside it is invalid.
    let bad_modules = proper_list(vec![Term::SmallInteger(1)]);
    let entry = child_tuple(atom_term("id"), pid_term(), "worker", bad_modules);
    let reply = proper_list(vec![entry]);
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(matches!(err, SupervisorError::DecodeChild { .. }));
}

#[test]
fn which_children_unexpected_reply_carries_the_bad_term() {
    let bad = atom_term("not_a_list");
    let err = parse_which_children_reply(bad.clone(), WHICH_CHILDREN).expect_err("should fail");
    if let SupervisorError::UnexpectedReply { term, .. } = err {
        assert_eq!(*term, bad);
    } else {
        panic!("expected UnexpectedReply");
    }
}

#[test]
fn which_children_improper_list_is_unexpected_reply() {
    // An improper tail would silently drop child entries, so the reply
    // must be a complete proper list.
    let entry = child_tuple(
        atom_term("id"),
        pid_term(),
        "worker",
        proper_list(vec![atom_term("my_mod")]),
    );
    let reply = Term::List {
        elements: vec![entry],
        tail: Box::new(atom_term("tail")),
    };
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(
        matches!(err, SupervisorError::UnexpectedReply { .. }),
        "expected UnexpectedReply for improper children list, got {err:?}"
    );
}

#[test]
fn which_children_improper_modules_list_is_decode_child() {
    // A truncated static modules list would misreport the callback module
    // set, so an improper tail is rejected for the entry.
    let bad_modules = Term::List {
        elements: vec![atom_term("my_mod")],
        tail: Box::new(atom_term("tail")),
    };
    let entry = child_tuple(atom_term("id"), pid_term(), "worker", bad_modules);
    let reply = proper_list(vec![entry]);
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).expect_err("should fail");
    assert!(
        matches!(err, SupervisorError::DecodeChild { .. }),
        "expected DecodeChild for improper modules list, got {err:?}"
    );
}

// ===========================================================================
// count_children
// ===========================================================================

#[test]
fn count_children_happy_path() {
    let reply = count_children_reply(3, 2, 1, 2);
    let counts = parse_count_children_reply(reply, COUNT_CHILDREN).expect("count_children");
    assert_eq!(counts.specs, 3);
    assert_eq!(counts.active, 2);
    assert_eq!(counts.supervisors, 1);
    assert_eq!(counts.workers, 2);
}

#[test]
fn count_children_all_zeros() {
    let reply = count_children_reply(0, 0, 0, 0);
    let counts = parse_count_children_reply(reply, COUNT_CHILDREN).expect("count_children");
    assert_eq!(
        counts,
        ChildCounts {
            specs: 0,
            active: 0,
            supervisors: 0,
            workers: 0
        }
    );
}

#[test]
fn count_children_integer_term_accepted() {
    // Counters may arrive as Term::Integer (i32) rather than SmallInteger
    // (u8) on nodes with many processes; both shapes must decode correctly.
    let reply = proper_list(vec![
        count_pair_integer("specs", 256),
        count_pair_integer("active", 255),
        count_pair_integer("supervisors", 10),
        count_pair_integer("workers", 245),
    ]);
    let counts = parse_count_children_reply(reply, COUNT_CHILDREN).expect("count_children");
    assert_eq!(counts.specs, 256);
    assert_eq!(counts.active, 255);
    assert_eq!(counts.supervisors, 10);
    assert_eq!(counts.workers, 245);
}

#[test]
fn count_children_unknown_extra_key_tolerated() {
    // A hypothetical future OTP version might add a fifth counter.
    let reply = proper_list(vec![
        count_pair("specs", 1),
        count_pair("active", 1),
        count_pair("supervisors", 0),
        count_pair("workers", 1),
        count_pair("future_counter", 0),
    ]);
    let counts = parse_count_children_reply(reply, COUNT_CHILDREN).expect("count_children");
    assert_eq!(counts.specs, 1);
    assert_eq!(counts.workers, 1);
}

#[test]
fn count_children_repeated_key_keeps_first_value() {
    // First occurrence wins per OTP's proplist lookup convention, and the
    // filled slot is skipped before the duplicate's value is decoded: a
    // later row with a non-integer value must not fail the reply.
    let reply = proper_list(vec![
        count_pair("specs", 3),
        Term::Tuple(vec![atom_term("specs"), atom_term("junk")]),
        count_pair("active", 2),
        count_pair("supervisors", 1),
        count_pair("workers", 2),
    ]);
    let counts = parse_count_children_reply(reply, COUNT_CHILDREN).expect("count_children");
    assert_eq!(counts.specs, 3, "first occurrence wins");
}

#[test]
fn count_children_missing_specs_key_is_missing_count_key() {
    // Deliberately omit `specs`.
    let reply = proper_list(vec![
        count_pair("active", 1),
        count_pair("supervisors", 0),
        count_pair("workers", 1),
    ]);
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(
        matches!(err, SupervisorError::MissingCountKey { key, .. } if key == "specs"),
        "expected MissingCountKey(specs), got {err:?}"
    );
}

#[test]
fn count_children_missing_active_key_is_missing_count_key() {
    let reply = proper_list(vec![
        count_pair("specs", 1),
        count_pair("supervisors", 0),
        count_pair("workers", 1),
    ]);
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(
        matches!(err, SupervisorError::MissingCountKey { key, .. } if key == "active"),
        "expected MissingCountKey(active), got {err:?}"
    );
}

#[test]
fn count_children_non_list_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(matches!(err, SupervisorError::UnexpectedReply { .. }));
}

#[test]
fn count_children_nil_reply_surfaces_missing_keys() {
    // An empty proplist should surface as MissingCountKey, not UnexpectedReply.
    let reply = Term::Nil;
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(matches!(err, SupervisorError::MissingCountKey { .. }));
}

#[test]
fn count_children_improper_list_is_unexpected_reply() {
    // An improper tail could hide a counter entry, so the reply must be a
    // complete proper list.
    let reply = Term::List {
        elements: vec![count_pair("specs", 1)],
        tail: Box::new(atom_term("tail")),
    };
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(
        matches!(err, SupervisorError::UnexpectedReply { .. }),
        "expected UnexpectedReply for improper count list, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// count_children: malformed value vs missing key distinction (F-0002)
// ---------------------------------------------------------------------------

/// A string value where a non-negative integer is required must surface
/// `MalformedCountValue`, NOT `MissingCountKey`.
#[test]
fn count_children_string_value_is_malformed_not_missing() {
    let reply = proper_list(vec![
        Term::Tuple(vec![atom_term("specs"), atom_term("not_an_integer")]),
        count_pair("active", 1),
        count_pair("supervisors", 0),
        count_pair("workers", 1),
    ]);
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(
        matches!(
            err,
            SupervisorError::MalformedCountValue { key: "specs", .. }
        ),
        "expected MalformedCountValue(specs), got {err:?}"
    );
}

/// A negative integer is not a valid counter value; must surface
/// `MalformedCountValue`, NOT `MissingCountKey`.
#[test]
fn count_children_negative_value_is_malformed_not_missing() {
    // Term::Integer is i32; -1 is negative, must be rejected.
    let reply = proper_list(vec![
        Term::Tuple(vec![atom_term("specs"), Term::Integer(-1)]),
        count_pair("active", 1),
        count_pair("supervisors", 0),
        count_pair("workers", 1),
    ]);
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(
        matches!(
            err,
            SupervisorError::MalformedCountValue { key: "specs", .. }
        ),
        "expected MalformedCountValue(specs) for negative value, got {err:?}"
    );
}

/// Omitting `active` while all other keys are present must surface
/// `MissingCountKey { key: "active" }`, not a malformed-value error.
#[test]
fn count_children_missing_active_key_is_missing_not_malformed() {
    let reply = proper_list(vec![
        count_pair("specs", 2),
        count_pair("supervisors", 1),
        count_pair("workers", 1),
    ]);
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(
        matches!(err, SupervisorError::MissingCountKey { key: "active", .. }),
        "expected MissingCountKey(active), got {err:?}"
    );
}

/// A non-tuple entry in the proplist must surface `UnexpectedReply`, not
/// silently skip or surface `MissingCountKey`.
#[test]
fn count_children_non_tuple_entry_is_unexpected_reply() {
    let reply = proper_list(vec![
        atom_term("not_a_tuple"),
        count_pair("specs", 1),
        count_pair("active", 1),
        count_pair("supervisors", 0),
        count_pair("workers", 1),
    ]);
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).expect_err("should fail");
    assert!(
        matches!(err, SupervisorError::UnexpectedReply { .. }),
        "expected UnexpectedReply for a non-tuple entry, got {err:?}"
    );
}

// ===========================================================================
// get_childspec
// ===========================================================================

#[test]
fn get_childspec_ok_returns_some_spec() {
    let spec = atom_term("my_spec");
    let reply = Term::Tuple(vec![atom_term("ok"), spec.clone()]);
    let result = parse_get_childspec_reply(reply, GET_CHILDSPEC).expect("get_childspec");
    assert_eq!(result, Some(spec));
}

#[test]
fn get_childspec_not_found_returns_none() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let result = parse_get_childspec_reply(reply, GET_CHILDSPEC).expect("get_childspec");
    assert_eq!(result, None);
}

#[test]
fn get_childspec_spec_is_returned_verbatim() {
    // The spec term is opaque; any shape should pass through unchanged.
    let spec = Term::Tuple(vec![atom_term("id"), Term::SmallInteger(1)]);
    let reply = Term::Tuple(vec![atom_term("ok"), spec.clone()]);
    let result = parse_get_childspec_reply(reply, GET_CHILDSPEC).expect("get_childspec");
    assert_eq!(result, Some(spec));
}

#[test]
fn get_childspec_non_tuple_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_get_childspec_reply(reply, GET_CHILDSPEC).expect_err("should fail");
    assert!(matches!(err, SupervisorError::UnexpectedReply { .. }));
}

#[test]
fn get_childspec_error_non_not_found_is_unexpected_reply() {
    // {error, simple_one_for_one} is not a valid reply for get_childspec.
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("simple_one_for_one")]);
    let err = parse_get_childspec_reply(reply, GET_CHILDSPEC).expect_err("should fail");
    assert!(matches!(err, SupervisorError::UnexpectedReply { .. }));
}

#[test]
fn get_childspec_wrong_tag_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("wrong"), atom_term("stuff")]);
    let err = parse_get_childspec_reply(reply, GET_CHILDSPEC).expect_err("should fail");
    assert!(matches!(err, SupervisorError::UnexpectedReply { .. }));
}

#[test]
fn get_childspec_nil_reply_is_unexpected_reply() {
    let reply = Term::Nil;
    let err = parse_get_childspec_reply(reply, GET_CHILDSPEC).expect_err("should fail");
    assert!(matches!(err, SupervisorError::UnexpectedReply { .. }));
}

#[test]
fn get_childspec_ok_map_spec_passes_through() {
    // OTP-26+ returns ChildSpec as a map; the Term::Map variant should
    // round-trip through the opaque decoder unchanged.
    let payload = vec![1, 2, 3, 4];
    let payload_ptr = payload.as_ptr();
    let spec = Term::Map(vec![(atom_term("id"), Term::Binary(payload))]);
    let reply = Term::Tuple(vec![atom_term("ok"), spec]);
    let result = parse_get_childspec_reply(reply, GET_CHILDSPEC)
        .expect("get_childspec")
        .expect("present spec");

    let Term::Map(pairs) = &result else {
        panic!("expected map spec");
    };
    let Term::Binary(payload) = &pairs[0].1 else {
        panic!("expected binary child id");
    };
    assert_eq!(payload, &[1, 2, 3, 4]);
    assert_eq!(payload.as_ptr(), payload_ptr);
}

// ===========================================================================
// restart_child / terminate_child / delete_child (destructive verbs)
// ===========================================================================

fn fresh_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 7, 0, 1)
}

#[test]
fn restart_child_ok_two_tuple_returns_pid() {
    let pid = fresh_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let ok = parse_restart_child_reply(reply, RESTART_CHILD).expect("ok");
    assert_eq!(ok.child, Some(pid));
    assert_eq!(ok.info, None);
}

#[test]
fn restart_child_ok_three_tuple_returns_pid_and_info() {
    let pid = fresh_pid();
    let info = atom_term("some_info");
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone()), info.clone()]);
    let ok = parse_restart_child_reply(reply, RESTART_CHILD).expect("ok");
    assert_eq!(ok.child, Some(pid));
    assert_eq!(ok.info, Some(info));
}

#[test]
fn restart_child_moves_info_from_owned_reply() {
    let payload = vec![1, 2, 3, 4];
    let payload_ptr = payload.as_ptr();
    let info = Term::Tuple(vec![atom_term("info"), Term::Binary(payload)]);
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(fresh_pid()), info]);

    let ok = parse_restart_child_reply(reply, RESTART_CHILD).expect("ok");
    let Some(Term::Tuple(fields)) = &ok.info else {
        panic!("expected tuple info");
    };
    let Term::Binary(payload) = &fields[1] else {
        panic!("expected binary info payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

/// `{ok, undefined}` -- child's start function returned `ignore`.
/// OTP's `handle_call({restart_child, ...}, ...)` reuses
/// `handle_do_start_child_i_result` (`supervisor.erl:1116-1122`), which
/// maps `ignore` to `{ok, undefined}` (lines 1049-1054). Mirrors
/// `start_child_ok_two_tuple_undefined_is_started_none`.
#[test]
fn restart_child_ok_two_tuple_undefined_is_child_none() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("undefined")]);
    let ok = parse_restart_child_reply(reply, RESTART_CHILD).expect("ok");
    assert_eq!(ok.child, None);
    assert_eq!(ok.info, None);
}

/// `{ok, undefined, Info}` -- symmetric 3-tuple ignore-with-info shape.
/// Mirrors `start_child_ok_three_tuple_undefined_is_started_with_info_none`.
#[test]
fn restart_child_ok_three_tuple_undefined_is_child_none_with_info() {
    let info = atom_term("extra");
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("undefined"), info.clone()]);
    let ok = parse_restart_child_reply(reply, RESTART_CHILD).expect("ok");
    assert_eq!(ok.child, None);
    assert_eq!(ok.info, Some(info));
}

#[test]
fn restart_child_error_running_is_typed() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("running")]);
    let err = parse_restart_child_reply(reply, RESTART_CHILD).expect_err("error");
    match err {
        SupervisorError::ChildMutationFailed { reason, .. } => {
            assert!(matches!(reason, ChildMutationReason::Running));
        }
        other => panic!("expected ChildMutationFailed, got {other:?}"),
    }
}

#[test]
fn restart_child_error_not_found_is_typed() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let err = parse_restart_child_reply(reply, RESTART_CHILD).expect_err("error");
    assert!(matches!(
        err,
        SupervisorError::ChildMutationFailed {
            reason: ChildMutationReason::NotFound,
            ..
        }
    ));
}

/// `restart_child` on a `simple_one_for_one` supervisor returns
/// `{error, simple_one_for_one}` for ANY id (`supervisor.erl:1113-1114`).
/// The atom is in the documented Error type at `supervisor.erl:683`;
/// it must route to the typed `SimpleOneForOne` variant, NOT
/// `Other(atom(simple_one_for_one))`.
#[test]
fn restart_child_error_simple_one_for_one_is_typed() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("simple_one_for_one")]);
    let err = parse_restart_child_reply(reply, RESTART_CHILD).expect_err("error");
    assert!(matches!(
        err,
        SupervisorError::ChildMutationFailed {
            reason: ChildMutationReason::SimpleOneForOne,
            ..
        }
    ));
}

#[test]
fn restart_child_error_term_reason_is_other() {
    // Start-link failure: {error, {already_started, Pid}}.
    let payload = Term::Tuple(vec![atom_term("already_started"), Term::Pid(fresh_pid())]);
    let reply = Term::Tuple(vec![atom_term("error"), payload]);
    let err = parse_restart_child_reply(reply, RESTART_CHILD).expect_err("error");
    match err {
        SupervisorError::ChildMutationFailed { reason, .. } => {
            assert!(matches!(reason, ChildMutationReason::Other(_)));
        }
        other => panic!("expected ChildMutationFailed::Other, got {other:?}"),
    }
}

#[test]
fn restart_child_moves_other_reason_from_owned_reply() {
    let payload = vec![5, 6, 7, 8];
    let payload_ptr = payload.as_ptr();
    let reason = Term::Tuple(vec![atom_term("start_failed"), Term::Binary(payload)]);
    let reply = Term::Tuple(vec![atom_term("error"), reason]);

    let err = parse_restart_child_reply(reply, RESTART_CHILD).expect_err("error");
    let SupervisorError::ChildMutationFailed {
        reason: ChildMutationReason::Other(reason),
        ..
    } = err
    else {
        panic!("expected ChildMutationFailed::Other");
    };
    let Term::Tuple(fields) = &*reason else {
        panic!("expected tuple reason");
    };
    let Term::Binary(payload) = &fields[1] else {
        panic!("expected binary reason payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

/// The `Child` slot is OTP-closed (`pid() | 'undefined'`). An arbitrary
/// atom there is a wire shape with no OTP contract; the decoder must
/// surface `UnexpectedReply` rather than fabricate a `child: None`.
/// Mirrors `start_child_unexpected_child_term_is_unexpected_reply`.
#[test]
fn restart_child_arbitrary_atom_in_ok_is_unexpected() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("not_a_pid")]);
    let err = parse_restart_child_reply(reply, RESTART_CHILD).expect_err("not a pid");
    assert!(
        matches!(err, SupervisorError::UnexpectedReply { .. }),
        "expected UnexpectedReply for an arbitrary atom in the Child slot, got {err:?}"
    );
}

#[test]
fn restart_child_moves_malformed_reply_into_diagnostic() {
    let payload = vec![9, 10, 11, 12];
    let payload_ptr = payload.as_ptr();
    let reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::SmallInteger(7),
        Term::Binary(payload),
    ]);

    let err = parse_restart_child_reply(reply, RESTART_CHILD).expect_err("not a pid");
    let SupervisorError::UnexpectedReply { term, .. } = err else {
        panic!("expected UnexpectedReply");
    };
    let Term::Tuple(fields) = &*term else {
        panic!("expected tuple reply");
    };
    let Term::Binary(payload) = &fields[2] else {
        panic!("expected binary reply payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

#[test]
fn terminate_child_ok_atom_returns_unit() {
    parse_terminate_child_reply(atom_term("ok"), TERMINATE_CHILD).expect("ok");
}

#[test]
fn terminate_child_error_not_found() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let err = parse_terminate_child_reply(reply, TERMINATE_CHILD).expect_err("error");
    assert!(matches!(
        err,
        SupervisorError::ChildMutationFailed {
            reason: ChildMutationReason::NotFound,
            ..
        }
    ));
}

#[test]
fn terminate_child_error_simple_one_for_one() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("simple_one_for_one")]);
    let err = parse_terminate_child_reply(reply, TERMINATE_CHILD).expect_err("error");
    assert!(matches!(
        err,
        SupervisorError::ChildMutationFailed {
            reason: ChildMutationReason::SimpleOneForOne,
            ..
        }
    ));
}

#[test]
fn delete_child_ok_atom_returns_unit() {
    parse_delete_child_reply(atom_term("ok"), DELETE_CHILD).expect("ok");
}

#[test]
fn delete_child_error_running() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("running")]);
    let err = parse_delete_child_reply(reply, DELETE_CHILD).expect_err("error");
    assert!(matches!(
        err,
        SupervisorError::ChildMutationFailed {
            reason: ChildMutationReason::Running,
            ..
        }
    ));
}

#[test]
fn delete_child_error_restarting() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("restarting")]);
    let err = parse_delete_child_reply(reply, DELETE_CHILD).expect_err("error");
    assert!(matches!(
        err,
        SupervisorError::ChildMutationFailed {
            reason: ChildMutationReason::Restarting,
            ..
        }
    ));
}

#[test]
fn delete_child_unknown_atom_routes_to_other() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("future_extension")]);
    let err = parse_delete_child_reply(reply, DELETE_CHILD).expect_err("error");
    match err {
        SupervisorError::ChildMutationFailed {
            reason: ChildMutationReason::Other(b),
            ..
        } => match b.as_ref() {
            Term::Atom(a) => assert_eq!(a.as_str(), "future_extension"),
            _ => panic!("expected atom in Other"),
        },
        other => panic!("expected Other, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// stop
// ---------------------------------------------------------------------------

#[test]
fn stop_ok_atom_returns_unit() {
    parse_stop_reply(atom_term("ok"), STOP).expect("ok");
}

#[test]
fn stop_rejects_non_ok_reply_without_fabricating_success() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("timeout")]);
    let err = parse_stop_reply(reply.clone(), STOP).expect_err("unexpected shape");
    assert!(matches!(
        err,
        SupervisorError::UnexpectedReply { call: STOP, term } if *term == reply
    ));
}

#[test]
fn stop_detects_badrpc_before_reply_shape() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("timeout")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let err = parse_stop_reply(reply, STOP).expect_err("badrpc");
    assert!(matches!(
        err,
        SupervisorError::BadRpc { call: STOP, reason: got } if *got == reason
    ));
}

// ---------------------------------------------------------------------------
// get_callback_module: bare atom reply (no {ok, _} wrapper per OTP spec)
// ---------------------------------------------------------------------------

#[test]
fn get_callback_module_bare_atom_is_the_module() {
    let reply = atom_term("my_callback_mod");
    let module = parse_get_callback_module_reply(reply, GET_CALLBACK_MODULE)
        .expect("bare atom is a valid reply");
    assert_eq!(module.as_str(), "my_callback_mod");
}

#[test]
fn get_callback_module_non_atom_is_unexpected_reply() {
    // A tuple (e.g. an accidental {ok, Mod} shape) is not the contract;
    // OTP returns a bare atom, so anything else is UnexpectedReply.
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("mod")]);
    let err = parse_get_callback_module_reply(reply, GET_CALLBACK_MODULE).unwrap_err();
    match err {
        SupervisorError::UnexpectedReply { call, .. } => {
            assert_eq!(call, GET_CALLBACK_MODULE);
        }
        other => panic!("expected UnexpectedReply, got {other:?}"),
    }
}

// ===========================================================================
// start_child
// ===========================================================================

const START_CHILD: &str = "supervisor:start_child";

#[test]
fn start_child_ok_two_tuple_pid_is_started_some() {
    let pid = fresh_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    match result {
        StartChildResult::Started { child: Some(p) } => assert_eq!(p, pid),
        other => panic!("expected Started {{ child: Some }}, got {other:?}"),
    }
}

#[test]
fn start_child_ok_two_tuple_undefined_is_started_none() {
    // {ok, undefined} -- child start function returned `ignore`.
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("undefined")]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    assert!(
        matches!(result, StartChildResult::Started { child: None }),
        "expected Started {{ child: None }}, got {result:?}"
    );
}

#[test]
fn start_child_ok_three_tuple_pid_is_started_with_info() {
    let pid = fresh_pid();
    let info = atom_term("extra_info");
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone()), info.clone()]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    match result {
        StartChildResult::StartedWithInfo {
            child: Some(p),
            info: got_info,
        } => {
            assert_eq!(p, pid);
            assert_eq!(got_info, info);
        }
        other => panic!("expected StartedWithInfo {{ child: Some, info }}, got {other:?}"),
    }
}

#[test]
fn start_child_moves_info_from_owned_reply() {
    let payload = vec![1, 3, 5, 7];
    let payload_ptr = payload.as_ptr();
    let info = Term::Tuple(vec![atom_term("info"), Term::Binary(payload)]);
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(fresh_pid()), info]);

    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    let StartChildResult::StartedWithInfo { info, .. } = result else {
        panic!("expected StartedWithInfo");
    };
    let Term::Tuple(fields) = &info else {
        panic!("expected tuple info");
    };
    let Term::Binary(payload) = &fields[1] else {
        panic!("expected binary info payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

#[test]
fn start_child_error_already_present() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("already_present")]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    assert!(
        matches!(result, StartChildResult::AlreadyPresent),
        "expected AlreadyPresent, got {result:?}"
    );
}

#[test]
fn start_child_error_already_started_with_pid() {
    let pid = fresh_pid();
    let inner = Term::Tuple(vec![atom_term("already_started"), Term::Pid(pid.clone())]);
    let reply = Term::Tuple(vec![atom_term("error"), inner]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    match result {
        StartChildResult::AlreadyStarted { child: Some(p) } => assert_eq!(p, pid),
        other => panic!("expected AlreadyStarted {{ child: Some }}, got {other:?}"),
    }
}

#[test]
fn start_child_error_already_started_with_opaque_child_is_start_error() {
    // The start function's error reason is forwarded verbatim, so an
    // `{already_started, X}` tuple whose `X` is not a `pid()`/`undefined` is
    // an opaque callback reason, not a wire violation: the full reason must
    // be preserved as `StartError` rather than dropped as `UnexpectedReply`.
    let inner = Term::Tuple(vec![atom_term("already_started"), atom_term("locked")]);
    let reply = Term::Tuple(vec![atom_term("error"), inner.clone()]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    match result {
        StartChildResult::StartError { reason } => assert_eq!(reason, inner),
        other => panic!("expected StartError, got {other:?}"),
    }
}

#[test]
fn start_child_error_arbitrary_reason_is_start_error() {
    // {error, {shutdown, whatever}} -- arbitrary start-link failure term.
    let inner = Term::Tuple(vec![atom_term("shutdown"), atom_term("whatever")]);
    let reply = Term::Tuple(vec![atom_term("error"), inner.clone()]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    match result {
        StartChildResult::StartError { reason } => assert_eq!(reason, inner),
        other => panic!("expected StartError, got {other:?}"),
    }
}

#[test]
fn start_child_moves_arbitrary_reason_from_owned_reply() {
    let payload = vec![2, 4, 6, 8];
    let payload_ptr = payload.as_ptr();
    let reason = Term::Tuple(vec![atom_term("shutdown"), Term::Binary(payload)]);
    let reply = Term::Tuple(vec![atom_term("error"), reason]);

    let result = parse_start_child_reply(reply, START_CHILD).expect("typed error");
    let StartChildResult::StartError { reason } = result else {
        panic!("expected StartError");
    };
    let Term::Tuple(fields) = &reason else {
        panic!("expected tuple reason");
    };
    let Term::Binary(payload) = &fields[1] else {
        panic!("expected binary reason payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

#[test]
fn start_child_unexpected_shape_is_error() {
    // A bare atom reply (not a tuple) is not a valid start_child reply shape.
    let reply = atom_term("badrpc");
    let err = parse_start_child_reply(reply, START_CHILD).unwrap_err();
    assert!(
        matches!(err, SupervisorError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn start_child_ok_three_tuple_undefined_is_started_with_info_none() {
    // {ok, undefined, Info} -- modelled (ignore-with-info); child is None.
    let info = atom_term("extra");
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("undefined"), info.clone()]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    match result {
        StartChildResult::StartedWithInfo {
            child: None,
            info: i,
        } => assert_eq!(i, info),
        other => panic!("expected StartedWithInfo {{ child: None }}, got {other:?}"),
    }
}

#[test]
fn start_child_error_already_started_undefined_is_child_none() {
    // {error, {already_started, undefined}} -- closed child slot, undefined.
    let inner = Term::Tuple(vec![atom_term("already_started"), atom_term("undefined")]);
    let reply = Term::Tuple(vec![atom_term("error"), inner]);
    let result = parse_start_child_reply(reply, START_CHILD).expect("ok");
    assert!(
        matches!(result, StartChildResult::AlreadyStarted { child: None }),
        "expected AlreadyStarted {{ child: None }}, got {result:?}"
    );
}

#[test]
fn start_child_unrecognised_child_slot_is_unexpected_reply() {
    // The Child slot is OTP-closed (pid | undefined). An integer there is a
    // wire shape with no contract -- UnexpectedReply, NOT a coerced child:None.
    let reply = Term::Tuple(vec![atom_term("ok"), Term::SmallInteger(7)]);
    let err = parse_start_child_reply(reply, START_CHILD).unwrap_err();
    assert!(
        matches!(err, SupervisorError::UnexpectedReply { .. }),
        "expected UnexpectedReply for a non-pid/non-undefined child, got {err:?}"
    );
}

#[test]
fn start_child_moves_malformed_reply_into_diagnostic() {
    let payload = vec![10, 20, 30, 40];
    let payload_ptr = payload.as_ptr();
    let reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::SmallInteger(7),
        Term::Binary(payload),
    ]);

    let err = parse_start_child_reply(reply, START_CHILD).expect_err("not a pid");
    let SupervisorError::UnexpectedReply { term, .. } = err else {
        panic!("expected UnexpectedReply");
    };
    let Term::Tuple(fields) = &*term else {
        panic!("expected tuple reply");
    };
    let Term::Binary(payload) = &fields[2] else {
        panic!("expected binary reply payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface SupervisorError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). Without first-check detection,
// a {badrpc, nodedown} tuple would either decode as `Ok(...)` via fabrication
// or be swallowed as `UnexpectedReply` -- both discard the typed source.
// ===========================================================================

/// Build a `{badrpc, Reason}` envelope.
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

/// Build a `{'EXIT', Reason}` tuple (common inner shape for badrpc envelopes).
fn exit_tuple(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("EXIT"), reason])
}

#[test]
fn which_children_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_which_children_reply(reply, WHICH_CHILDREN).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:which_children",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn which_children_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err = parse_which_children_reply(badrpc(reason.clone()), WHICH_CHILDREN).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn which_children_badrpc_moves_reason_from_owned_reply() {
    let payload = vec![1, 2, 3, 4];
    let payload_ptr = payload.as_ptr();
    let reason = exit_tuple(Term::Binary(payload));

    let err = parse_which_children_reply(badrpc(reason), WHICH_CHILDREN).unwrap_err();
    let SupervisorError::BadRpc { reason, .. } = err else {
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
fn count_children_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_count_children_reply(reply, COUNT_CHILDREN).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:count_children",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn count_children_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err = parse_count_children_reply(badrpc(reason.clone()), COUNT_CHILDREN).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn get_childspec_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_childspec_reply(reply, GET_CHILDSPEC).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:get_childspec",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_childspec_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("undef"));
    let err = parse_get_childspec_reply(badrpc(reason.clone()), GET_CHILDSPEC).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn start_child_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_start_child_reply(reply, START_CHILD).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:start_child",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn start_child_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err = parse_start_child_reply(badrpc(reason.clone()), START_CHILD).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn restart_child_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_restart_child_reply(reply, RESTART_CHILD).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:restart_child",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn restart_child_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("badarg"));
    let err = parse_restart_child_reply(badrpc(reason.clone()), RESTART_CHILD).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn terminate_child_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_terminate_child_reply(reply, TERMINATE_CHILD).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:terminate_child",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn terminate_child_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("badarg"));
    let err = parse_terminate_child_reply(badrpc(reason.clone()), TERMINATE_CHILD).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn delete_child_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_delete_child_reply(reply, DELETE_CHILD).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:delete_child",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn delete_child_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("badarg"));
    let err = parse_delete_child_reply(badrpc(reason.clone()), DELETE_CHILD).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn get_callback_module_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_callback_module_reply(reply, GET_CALLBACK_MODULE).unwrap_err();
    assert!(
        matches!(
            err,
            SupervisorError::BadRpc {
                call: "supervisor:get_callback_module",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_callback_module_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("undef"));
    let err =
        parse_get_callback_module_reply(badrpc(reason.clone()), GET_CALLBACK_MODULE).unwrap_err();
    let SupervisorError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}
