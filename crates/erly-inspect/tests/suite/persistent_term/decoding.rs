use dreamvm_test_support::otp_harness::mock::{atom_term, proper_list};
use erly_etf::Term;
use erly_inspect::persistent_term::{
    PersistentTermError, PersistentTermInfo, parse_erase_reply, parse_get_all_reply,
    parse_get_default_reply, parse_get_reply, parse_info_reply, parse_put_new_reply,
    parse_put_reply,
};

const GET_ALL: &str = "persistent_term:get/0";
const INFO: &str = "persistent_term:info";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a `{Key, Value}` 2-tuple as returned by `get/0`.
fn kv_tuple(key: Term, value: Term) -> Term {
    Term::Tuple(vec![key, value])
}

/// Build a map term from a list of `(key_atom_str, value)` pairs.
fn info_map(count: u64, memory: u64) -> Term {
    Term::Map(vec![
        (atom_term("count"), integer_term(count)),
        (atom_term("memory"), integer_term(memory)),
    ])
}

fn integer_term(n: u64) -> Term {
    if n <= u8::MAX as u64 {
        Term::SmallInteger(n as u8)
    } else if n <= i32::MAX as u64 {
        Term::Integer(n as i32)
    } else {
        // Exact representation for wide values: a positive BigInt
        // (SMALL_BIG_EXT form), so the fixture never clamps a requested
        // value. Matches the net_kernel suite's `u64_to_term` helper.
        let mut digits = n.to_le_bytes().to_vec();
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits,
        })
    }
}

// ===========================================================================
// get/0
// ===========================================================================

#[test]
fn get_all_empty_list() {
    let reply = Term::Nil;
    let result = parse_get_all_reply(reply, GET_ALL).expect("get_all");
    assert!(result.is_empty());
}

#[test]
fn get_all_single_entry() {
    let key = atom_term("my_key");
    let value = Term::SmallInteger(42);
    let entry = kv_tuple(key.clone(), value.clone());
    let reply = proper_list(vec![entry]);
    let result = parse_get_all_reply(reply, GET_ALL).expect("get_all");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].0, key);
    assert_eq!(result[0].1, value);
}

#[test]
fn get_all_multiple_entries_preserved_in_order() {
    let k1 = atom_term("first");
    let v1 = Term::SmallInteger(1);
    let k2 = atom_term("second");
    let v2 = Term::SmallInteger(2);
    let reply = proper_list(vec![
        kv_tuple(k1.clone(), v1.clone()),
        kv_tuple(k2.clone(), v2.clone()),
    ]);
    let result = parse_get_all_reply(reply, GET_ALL).expect("get_all");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].0, k1);
    assert_eq!(result[0].1, v1);
    assert_eq!(result[1].0, k2);
    assert_eq!(result[1].1, v2);
}

#[test]
fn get_all_tuple_key_is_preserved() {
    let key = Term::Tuple(vec![atom_term("my_app"), atom_term("cfg")]);
    let value = atom_term("value");
    let reply = proper_list(vec![kv_tuple(key.clone(), value.clone())]);
    let result = parse_get_all_reply(reply, GET_ALL).expect("get_all");
    assert_eq!(result[0].0, key);
    assert_eq!(result[0].1, value);
}

#[test]
fn get_all_non_list_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_get_all_reply(reply, GET_ALL).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn get_all_tuple_reply_is_unexpected_reply() {
    // A non-badrpc tuple is not a valid reply shape.
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let err = parse_get_all_reply(reply, GET_ALL).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn get_all_non_tuple_entry_is_unexpected_reply() {
    // A bare atom in the list is not a valid {Key, Value} pair.
    let reply = proper_list(vec![atom_term("not_a_tuple")]);
    let err = parse_get_all_reply(reply, GET_ALL).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn get_all_wrong_arity_tuple_entry_is_unexpected_reply() {
    // A 3-tuple is not a valid {Key, Value} pair.
    let reply = proper_list(vec![Term::Tuple(vec![
        atom_term("k"),
        atom_term("v"),
        atom_term("extra"),
    ])]);
    let err = parse_get_all_reply(reply, GET_ALL).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn get_all_improper_tail_is_unexpected_reply() {
    // OTP builds a proper list (pairs prepended onto an initial []);
    // a reply whose terminal tail is improper is outside the endpoint
    // contract, and accepting it would publish a partial inventory as
    // complete. The whole reply is rejected, not truncated to its head.
    let reply = Term::List {
        elements: vec![kv_tuple(atom_term("k"), atom_term("v"))],
        tail: Box::new(atom_term("dangling")),
    };
    let err = parse_get_all_reply(reply, GET_ALL).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

/// A proper list constructed as chained `Term::List` segments
/// (`[kv1 | [kv2]]`, which Rust callers can build directly; ETF wire
/// decoding flattens `LIST_EXT` chains) is one proper list: the walk
/// must collect every segment before the terminal tail.
#[test]
fn get_all_segmented_proper_list_parses_all_entries() {
    let reply = Term::List {
        elements: vec![kv_tuple(atom_term("a"), atom_term("v1"))],
        tail: Box::new(Term::List {
            elements: vec![kv_tuple(atom_term("b"), atom_term("v2"))],
            tail: Box::new(Term::Nil),
        }),
    };
    let result = parse_get_all_reply(reply, GET_ALL).expect("segmented proper list");
    assert_eq!(
        result,
        vec![
            (atom_term("a"), atom_term("v1")),
            (atom_term("b"), atom_term("v2")),
        ]
    );
}

/// An improper terminal tail is still rejected when it sits on a
/// chained segment instead of the outermost list's own tail.
#[test]
fn get_all_segmented_improper_tail_is_unexpected_reply() {
    let reply = Term::List {
        elements: vec![kv_tuple(atom_term("a"), atom_term("v1"))],
        tail: Box::new(Term::List {
            elements: vec![kv_tuple(atom_term("b"), atom_term("v2"))],
            tail: Box::new(atom_term("dangling")),
        }),
    };
    let err = parse_get_all_reply(reply, GET_ALL).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

// ===========================================================================
// get/1, framed by lists:map(fun persistent_term:get/1, [Key])
// ===========================================================================

const GET: &str = "persistent_term:get/1";

/// Wrap a value in the 1-element list frame the peer-side
/// `lists:map` probe builds around a successful read.
fn framed(value: Term) -> Term {
    proper_list(vec![value])
}

/// Build the `{badrpc, {'EXIT', {badarg, Stack}}}` shape that
/// `rpc:call/4` delivers outside the frame when `persistent_term:get/1`
/// raises `error:badarg` for an absent key.
fn badarg_exit_with_stack(stack: Term) -> Term {
    Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("badarg"), stack]),
        ]),
    ])
}

/// A present key: the framed value is extracted and returned.
#[test]
fn get_present_atom_returns_some() {
    let value = atom_term("hello");
    let result = parse_get_reply(framed(value.clone()), GET).expect("get/1");
    assert_eq!(result, Some(value));
}

#[test]
fn get_present_integer_returns_some() {
    let value = Term::SmallInteger(99);
    let result = parse_get_reply(framed(value.clone()), GET).expect("get/1");
    assert_eq!(result, Some(value));
}

#[test]
fn get_present_tuple_value_returns_some() {
    let value = Term::Tuple(vec![atom_term("a"), Term::SmallInteger(1)]);
    let result = parse_get_reply(framed(value.clone()), GET).expect("get/1");
    assert_eq!(result, Some(value));
}

/// A proper 1-element list constructed as chained `Term::List`
/// segments (`[42 | []]`, which Rust callers can build directly; ETF
/// wire decoding flattens `LIST_EXT` chains) is one frame: the segment
/// walk collects the element before the terminal tail.
#[test]
fn get_segmented_frame_decodes_the_element() {
    let reply = Term::List {
        elements: vec![Term::SmallInteger(42)],
        tail: Box::new(Term::List {
            elements: vec![],
            tail: Box::new(Term::Nil),
        }),
    };
    let result = parse_get_reply(reply, GET).expect("segmented 1-element frame");
    assert_eq!(result, Some(Term::SmallInteger(42)));
}

/// A stored value shaped like `rpc:call`'s own error envelope arrives
/// inside the frame and is data, not an RPC failure and not absence.
#[test]
fn get_stored_badrpc_shaped_value_returns_some() {
    let stored = Term::Tuple(vec![atom_term("badrpc"), atom_term("example")]);
    let result = parse_get_reply(framed(stored.clone()), GET).expect("get/1");
    assert_eq!(result, Some(stored));
}

/// A stored value shaped like the full badarg EXIT envelope is still
/// data: the frame is the discriminator.
#[test]
fn get_stored_badarg_exit_shaped_value_returns_some() {
    let stored = badarg_exit_with_stack(Term::Nil);
    let result = parse_get_reply(framed(stored.clone()), GET).expect("get/1");
    assert_eq!(result, Some(stored));
}

/// Absent key: `{badrpc, {'EXIT', {badarg, Stack}}}` with a proper-list
/// stack arrives outside the frame -> `Ok(None)`.
#[test]
fn get_absent_key_badarg_exit_returns_none() {
    let reply = badarg_exit_with_stack(Term::Nil);
    let result = parse_get_reply(reply, GET).expect("get/1 absent key");
    assert_eq!(result, None, "badarg EXIT shape should decode to None");
}

/// Verify the full nested structure with a real-looking stack frame list.
#[test]
fn get_absent_key_badarg_exit_with_stacktrace_returns_none() {
    let stacktrace = proper_list(vec![Term::Tuple(vec![
        atom_term("persistent_term"),
        atom_term("get"),
        Term::SmallInteger(1),
        Term::Nil,
    ])]);
    let result =
        parse_get_reply(badarg_exit_with_stack(stacktrace), GET).expect("get/1 absent key");
    assert_eq!(result, None);
}

/// The stacktrace field must be a proper list (`erpc:trim_stack/4`
/// builds one). A non-list stack is outside the producer shape and must
/// not be classified as absence.
#[test]
fn get_badarg_exit_with_non_list_stacktrace_is_not_absence() {
    let reply = badarg_exit_with_stack(atom_term("not_a_stacktrace"));
    let err = parse_get_reply(reply, GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected BadRpc for a non-list stacktrace, got {err:?}"
    );
}

/// Build a stacktrace list of `depth` chained `Term::List` segments,
/// with either a `Nil` terminal tail or a non-`Nil` improper one.
/// Segmented values like this arise from direct Rust construction (ETF
/// wire decoding flattens `LIST_EXT` chains). The builder itself is
/// iterative, and the walk under test must be too: a recursive walk
/// overflows the call stack on a chain like this in debug builds.
fn deep_stacktrace(depth: usize, improper_tail: bool) -> Term {
    let mut list = if improper_tail {
        Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(atom_term("dangling")),
        }
    } else {
        Term::Nil
    };
    for _ in 0..depth {
        list = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(list),
        };
    }
    list
}

/// A 10,000-segment proper-list stacktrace is still the producer shape:
/// absence must decode without overflowing the call stack.
#[test]
fn get_badarg_exit_with_10k_segment_proper_stacktrace_is_absence() {
    let reply = badarg_exit_with_stack(deep_stacktrace(10_000, false));
    let result = parse_get_reply(reply, GET).expect("deep proper stacktrace");
    assert_eq!(result, None);
}

/// A 10,000-segment stacktrace list whose terminal tail is improper is
/// outside the producer shape and must not be classified as absence,
/// again without overflowing the walk.
#[test]
fn get_badarg_exit_with_10k_segment_improper_stacktrace_is_not_absence() {
    let reply = badarg_exit_with_stack(deep_stacktrace(10_000, true));
    let err = parse_get_reply(reply, GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected BadRpc for a deep improper stacktrace, got {err:?}"
    );
}

/// An improper stacktrace list is likewise outside the producer shape.
#[test]
fn get_badarg_exit_with_improper_stacktrace_is_not_absence() {
    let improper = Term::List {
        elements: vec![Term::Tuple(vec![
            atom_term("persistent_term"),
            atom_term("get"),
        ])],
        tail: Box::new(atom_term("not_nil_tail")),
    };
    let err = parse_get_reply(badarg_exit_with_stack(improper), GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected BadRpc for an improper stacktrace, got {err:?}"
    );
}

/// A `{badrpc, nodedown}` is NOT a badarg EXIT -- it surfaces as
/// `Err(PersistentTermError::BadRpc)` rather than `Ok(None)` or `Ok(Some(_))`.
#[test]
fn get_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let err = parse_get_reply(reply, GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

/// `{badrpc, {'EXIT', {undef, _}}}` is NOT a badarg EXIT; it surfaces as BadRpc.
#[test]
fn get_badrpc_exit_undef_surfaces_bad_rpc() {
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("undef"), Term::Nil]),
    ]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let err = parse_get_reply(reply, GET).unwrap_err();
    let PersistentTermError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

/// The exit reason must be exactly `{badarg, Stacktrace}` (OTP's
/// `rpc.erl execute_call/3` pairs the error class with the trimmed
/// stacktrace). A reason tuple carrying extra fields is outside that
/// producer shape and must not be classified as absence.
#[test]
fn get_badrpc_exit_reason_extra_fields_is_not_absence() {
    let reply = Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("badarg"), Term::Nil, atom_term("extra")]),
        ]),
    ]);
    let err = parse_get_reply(reply, GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected BadRpc for a non-producer reason extent, got {err:?}"
    );
}

/// A reason tuple missing the stacktrace field (`{badarg}` alone) is
/// likewise outside the producer shape and must not decode as absence.
#[test]
fn get_badrpc_exit_reason_missing_stacktrace_is_not_absence() {
    let reply = Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("badarg")]),
        ]),
    ]);
    let err = parse_get_reply(reply, GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected BadRpc for a stack-less reason, got {err:?}"
    );
}

/// `lists:map` over a 1-element list always yields exactly one element,
/// so an unframed value is outside the endpoint contract.
#[test]
fn get_unframed_value_is_unexpected_reply() {
    let err = parse_get_reply(atom_term("hello"), GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::UnexpectedReply {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected UnexpectedReply for an unframed value, got {err:?}"
    );
}

#[test]
fn get_empty_frame_is_unexpected_reply() {
    let err = parse_get_reply(Term::Nil, GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::UnexpectedReply {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected UnexpectedReply for an empty frame, got {err:?}"
    );
}

#[test]
fn get_multi_element_frame_is_unexpected_reply() {
    let reply = proper_list(vec![atom_term("a"), atom_term("b")]);
    let err = parse_get_reply(reply, GET).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::UnexpectedReply {
                call: "persistent_term:get/1",
                ..
            }
        ),
        "expected UnexpectedReply for a 2-element frame, got {err:?}"
    );
}

// ===========================================================================
// get/2, framed by lists:zipwith(fun persistent_term:get/2, [Key], [Default])
// ===========================================================================

const GET_DEFAULT: &str = "persistent_term:get/2";

/// A present key: the framed stored value is extracted and returned.
#[test]
fn get_default_returns_stored_value_from_frame() {
    let value = atom_term("stored_value");
    let result = parse_get_default_reply(framed(value.clone()), GET_DEFAULT).unwrap();
    assert_eq!(result, value);
}

/// An absent key: the framed default is returned as data.
#[test]
fn get_default_returns_default_term_from_frame() {
    // When the key is absent, OTP returns the default. The codec cannot
    // distinguish this from "key present with value == default"; it returns
    // whatever term the BIF returned.
    let default = atom_term("my_default");
    let result = parse_get_default_reply(framed(default.clone()), GET_DEFAULT).unwrap();
    assert_eq!(result, default);
}

#[test]
fn get_default_returns_map_term_from_frame() {
    let value = Term::Map(vec![(atom_term("k"), atom_term("v"))]);
    let result = parse_get_default_reply(framed(value.clone()), GET_DEFAULT).unwrap();
    assert_eq!(result, value);
}

/// A stored or default value shaped like `rpc:call`'s own error envelope
/// arrives inside the frame and is data, not an RPC failure.
#[test]
fn get_default_stored_badrpc_shaped_value_is_data() {
    let stored = Term::Tuple(vec![atom_term("badrpc"), atom_term("example")]);
    let result = parse_get_default_reply(framed(stored.clone()), GET_DEFAULT).unwrap();
    assert_eq!(result, stored);
}

/// A bare `{badrpc, Reason}` envelope can only be an RPC-layer failure
/// (a stored `{badrpc, _}` value would be inside the frame) and surfaces
/// as BadRpc rather than as the stored value or default.
#[test]
fn get_default_badrpc_surfaces_typed_error() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    match parse_get_default_reply(badrpc, GET_DEFAULT) {
        Err(PersistentTermError::BadRpc { call, reason }) => {
            assert_eq!(call, GET_DEFAULT);
            assert!(matches!(&*reason, Term::Atom(a) if a.as_str() == "nodedown"));
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

/// `lists:zipwith` over 1-element lists always yields exactly one
/// element, so an unframed value is outside the endpoint contract.
#[test]
fn get_default_unframed_value_is_unexpected_reply() {
    let err = parse_get_default_reply(atom_term("stored_value"), GET_DEFAULT).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::UnexpectedReply {
                call: "persistent_term:get/2",
                ..
            }
        ),
        "expected UnexpectedReply for an unframed value, got {err:?}"
    );
}

#[test]
fn get_default_improper_frame_is_unexpected_reply() {
    let reply = Term::List {
        elements: vec![atom_term("v")],
        tail: Box::new(atom_term("not_nil_tail")),
    };
    let err = parse_get_default_reply(reply, GET_DEFAULT).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::UnexpectedReply {
                call: "persistent_term:get/2",
                ..
            }
        ),
        "expected UnexpectedReply for an improper frame, got {err:?}"
    );
}

// ===========================================================================
// info/0
// ===========================================================================

#[test]
fn info_happy_path_both_keys() {
    let reply = info_map(3, 1024);
    let info = parse_info_reply(reply, INFO).expect("info");
    assert_eq!(
        info,
        PersistentTermInfo {
            count: 3,
            memory: 1024
        }
    );
}

#[test]
fn info_zero_count_and_memory() {
    let reply = info_map(0, 0);
    let info = parse_info_reply(reply, INFO).expect("info");
    assert_eq!(
        info,
        PersistentTermInfo {
            count: 0,
            memory: 0
        }
    );
}

#[test]
fn info_large_memory_value() {
    // Use a value that fits in i32 but exercises the Integer (non-SmallInteger)
    // branch. Term::Integer holds i32; 1_000_000 is well within range.
    let large: u64 = 1_000_000;
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(10)),
        (atom_term("memory"), integer_term(large)),
    ]);
    let info = parse_info_reply(reply, INFO).expect("info");
    assert_eq!(info.memory, large);
}

#[test]
fn info_wide_integer_value_represented_exactly() {
    // integer_term must represent values above i32::MAX exactly (as a
    // positive BigInt), not clamp them to i32::MAX: the decoded memory
    // count would otherwise disagree with the fixture value.
    let wide: u64 = (i32::MAX as u64) + 1234;
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(10)),
        (atom_term("memory"), integer_term(wide)),
    ]);
    let info = parse_info_reply(reply, INFO).expect("info");
    assert_eq!(info.memory, wide);
}

#[test]
fn info_unknown_extra_key_tolerated() {
    // A hypothetical future OTP version might add a third info field.
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(5)),
        (atom_term("memory"), integer_term(512)),
        (atom_term("future_field"), integer_term(0)),
    ]);
    let info = parse_info_reply(reply, INFO).expect("info");
    assert_eq!(info.count, 5);
    assert_eq!(info.memory, 512);
}

#[test]
fn info_duplicate_count_key_is_unexpected_reply() {
    // OTP constructs exactly one `count` and one `memory` field
    // (erl_bif_persistent.c info/0). The owned Term::Map representation
    // is a plain pair vector and can carry duplicates a wire decoder
    // would have rejected; silently keeping the last occurrence would
    // fabricate an inventory.
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(1)),
        (atom_term("count"), integer_term(2)),
        (atom_term("memory"), integer_term(512)),
    ]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(
        matches!(err, PersistentTermError::UnexpectedReply { .. }),
        "expected UnexpectedReply for a repeated required field, got {err:?}"
    );
}

#[test]
fn info_duplicate_memory_key_is_unexpected_reply() {
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(1)),
        (atom_term("memory"), integer_term(512)),
        (atom_term("memory"), integer_term(1024)),
    ]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(
        matches!(err, PersistentTermError::UnexpectedReply { .. }),
        "expected UnexpectedReply for a repeated required field, got {err:?}"
    );
}

#[test]
fn info_missing_count_key_is_missing_info_key() {
    let reply = Term::Map(vec![(atom_term("memory"), integer_term(256))]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(
        matches!(err, PersistentTermError::MissingInfoKey { key, .. } if key == "count"),
        "expected MissingInfoKey(count), got {err:?}"
    );
}

#[test]
fn info_missing_memory_key_is_missing_info_key() {
    let reply = Term::Map(vec![(atom_term("count"), integer_term(3))]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(
        matches!(err, PersistentTermError::MissingInfoKey { key, .. } if key == "memory"),
        "expected MissingInfoKey(memory), got {err:?}"
    );
}

#[test]
fn info_non_map_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn info_list_reply_is_unexpected_reply() {
    // info/0 returns a map, not a proplist.
    let reply = proper_list(vec![
        Term::Tuple(vec![atom_term("count"), integer_term(1)]),
        Term::Tuple(vec![atom_term("memory"), integer_term(64)]),
    ]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn info_nil_reply_is_unexpected_reply() {
    let reply = Term::Nil;
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn info_empty_map_surfaces_missing_count_key() {
    let reply = Term::Map(vec![]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::MissingInfoKey { .. }));
}

/// OTP's `non_neg_integer()` spec covers all non-negative integers including
/// values beyond i32::MAX. `Term::BigInt` is the erly-etf representation for
/// `SMALL_BIG_EXT`/`LARGE_BIG_EXT`. A positive BigInt that fits in u64
/// (at most 8 little-endian base-256 digits, sign == Positive) must be
/// decoded successfully -- e.g. a system with >2 GiB of persistent-term
/// memory returns a BigInt for the `memory` field.
#[test]
fn info_bigint_memory_fitting_u64_decodes_successfully() {
    use erly_etf::{BigInt, Sign};
    // 3_000_000_000 bytes (> i32::MAX ~2.1 GiB) encoded as little-endian
    // base-256: 3_000_000_000 = 0xB2D05E00
    // digits: [0x00, 0x5E, 0xD0, 0xB2] (little-endian)
    let three_gb: u64 = 3_000_000_000;
    let digits: Vec<u8> = {
        let mut d = Vec::new();
        let mut v = three_gb;
        while v > 0 {
            d.push((v & 0xFF) as u8);
            v >>= 8;
        }
        d
    };
    let bigint_value = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    });
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(10)),
        (atom_term("memory"), bigint_value),
    ]);
    let info = parse_info_reply(reply, INFO).expect("3 GiB BigInt should decode");
    assert_eq!(info.memory, three_gb);
    assert_eq!(info.count, 10);
}

#[test]
fn info_bigint_count_exceeding_u64_surfaces_unexpected_reply() {
    // A BigInt that exceeds u64::MAX cannot be narrowed; must surface
    // UnexpectedReply rather than collapse to MissingInfoKey -- the key is
    // present, the value just does not fit in u64.
    use erly_etf::{BigInt, Sign};
    let bigint_value = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1], // 2^64, exceeds u64::MAX
    });
    let reply = Term::Map(vec![
        (atom_term("count"), bigint_value),
        (atom_term("memory"), integer_term(64)),
    ]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(
        matches!(err, PersistentTermError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn info_bigint_negative_surfaces_unexpected_reply() {
    // A negative BigInt (sign == Negative) cannot fit in u64.
    use erly_etf::{BigInt, Sign};
    let bigint_value = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![1],
    });
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(5)),
        (atom_term("memory"), bigint_value),
    ]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(
        matches!(err, PersistentTermError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn info_negative_memory_surfaces_unexpected_reply_not_missing_key() {
    // A negative Integer value cannot fit in u64. Should surface
    // UnexpectedReply, not collapse to MissingInfoKey.
    let reply = Term::Map(vec![
        (atom_term("count"), integer_term(1)),
        (atom_term("memory"), Term::Integer(-1)),
    ]);
    let err = parse_info_reply(reply, INFO).expect_err("should fail");
    assert!(
        matches!(err, PersistentTermError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ===========================================================================
// put/2
// ===========================================================================

const PUT: &str = "persistent_term:put/2";

#[test]
fn put_ok_reply_returns_unit() {
    let reply = atom_term("ok");
    parse_put_reply(reply, PUT).expect("put/2 ok");
}

#[test]
fn put_non_ok_atom_is_unexpected_reply() {
    // Any atom other than `ok` is not a valid put/2 reply.
    let reply = atom_term("error");
    let err = parse_put_reply(reply, PUT).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn put_non_atom_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let err = parse_put_reply(reply, PUT).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn put_badrpc_system_limit_surfaces_bad_rpc() {
    // A too-many-persistent-terms crash surfaces as {badrpc, {'EXIT', ...}}.
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let err = parse_put_reply(reply, PUT).unwrap_err();
    let PersistentTermError::BadRpc { call, reason: got } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(call, PUT);
    assert_eq!(*got, reason);
}

// ===========================================================================
// put_new/2
// ===========================================================================

const PUT_NEW: &str = "persistent_term:put_new/2";

#[test]
fn put_new_ok_reply_returns_unit() {
    parse_put_new_reply(atom_term("ok"), PUT_NEW).expect("put_new/2 ok");
}

#[test]
fn put_new_existing_different_value_badarg_surfaces_bad_rpc() {
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("badarg"), Term::Nil]),
    ]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let err = parse_put_new_reply(reply, PUT_NEW).unwrap_err();
    assert!(matches!(
        err,
        PersistentTermError::BadRpc {
            call: PUT_NEW,
            reason: got,
        } if *got == reason
    ));
}

#[test]
fn put_new_undef_on_older_peer_surfaces_bad_rpc() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("undef")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let err = parse_put_new_reply(reply, PUT_NEW).unwrap_err();
    assert!(matches!(
        err,
        PersistentTermError::BadRpc {
            call: PUT_NEW,
            reason: got,
        } if *got == reason
    ));
}

#[test]
fn put_new_malformed_reply_is_unexpected_reply() {
    let err = parse_put_new_reply(atom_term("error"), PUT_NEW).unwrap_err();
    assert!(matches!(
        err,
        PersistentTermError::UnexpectedReply { call: PUT_NEW, .. }
    ));
}

// ===========================================================================
// erase/1
// ===========================================================================

const ERASE: &str = "persistent_term:erase/1";

#[test]
fn erase_true_reply_returns_true() {
    let reply = atom_term("true");
    let removed = parse_erase_reply(reply, ERASE).expect("erase/1 true");
    assert!(removed, "erase of a present key returns true");
}

#[test]
fn erase_false_reply_returns_false() {
    let reply = atom_term("false");
    let removed = parse_erase_reply(reply, ERASE).expect("erase/1 false");
    assert!(!removed, "erase of an absent key returns false");
}

#[test]
fn erase_non_bool_atom_is_unexpected_reply() {
    let reply = atom_term("ok");
    let err = parse_erase_reply(reply, ERASE).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn erase_non_atom_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(0);
    let err = parse_erase_reply(reply, ERASE).expect_err("should fail");
    assert!(matches!(err, PersistentTermError::UnexpectedReply { .. }));
}

#[test]
fn erase_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let err = parse_erase_reply(reply, ERASE).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:erase/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

// ===========================================================================
// BadRpc detection -- parse_get_all_reply and parse_info_reply must surface
// PersistentTermError::BadRpc before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). Without first-check detection,
// a {badrpc, nodedown} envelope would surface as UnexpectedReply -- typed
// source discarded.
//
// parse_get_reply is also tested here; nodedown and undef EXIT shapes that
// are NOT the badarg EXIT shape must surface as BadRpc, not Ok(Some(_)).
// ===========================================================================

/// Build a `{badrpc, Reason}` envelope.
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

#[test]
fn get_all_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_all_reply(reply, GET_ALL).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:get/0",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_all_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_get_all_reply(badrpc(reason.clone()), GET_ALL).unwrap_err();
    let PersistentTermError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn info_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_info_reply(reply, INFO).unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermError::BadRpc {
                call: "persistent_term:info",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn info_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_info_reply(badrpc(reason.clone()), INFO).unwrap_err();
    let PersistentTermError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}
