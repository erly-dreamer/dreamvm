use dreamvm_test_support::otp_harness::mock::{atom, atom_term, proper_list};
use erly_etf::{BigInt, Sign, Term};
use erly_inspect::sys::{
    DateTime, LogReply, StatisticsReply, SysError, SysState, decode_datetime,
    parse_change_code_reply, parse_get_log_reply, parse_get_state_reply, parse_get_status_reply,
    parse_log_reply, parse_no_debug_reply, parse_remove_reply, parse_resume_reply,
    parse_statistics_reply, parse_suspend_reply, parse_terminate_reply, parse_trace_reply,
};
use erly_symbols::{Atom, Pid};

const GET_STATUS: &str = "sys:get_status";
const GET_STATE: &str = "sys:get_state";
const LOG: &str = "sys:log";
const TRACE: &str = "sys:trace";
const GET_LOG: &str = "sys:get_log";
const STATISTICS: &str = "sys:statistics";
const SUSPEND: &str = "sys:suspend";
const RESUME: &str = "sys:resume";
const TERMINATE: &str = "sys:terminate";
const NO_DEBUG: &str = "sys:no_debug";
const CHANGE_CODE: &str = "sys:change_code";
const REMOVE: &str = "sys:remove";

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn pid_term() -> Term {
    Term::Pid(make_pid())
}

fn module_pair(module: &str) -> Term {
    Term::Tuple(vec![atom_term("module"), atom_term(module)])
}

/// Build a valid `get_status` 4-tuple with the given SysState atom.
fn status_reply(sys_state: &str) -> Term {
    let pid = pid_term();
    let parent = pid_term();
    let pdict = Term::Nil;
    let debug = Term::Nil;
    let misc = atom_term("misc_data");
    let items = proper_list(vec![pdict, atom_term(sys_state), parent, debug, misc]);
    Term::Tuple(vec![
        atom_term("status"),
        pid,
        module_pair("my_server"),
        items,
    ])
}

fn stat_pair(key: &str, val: u8) -> Term {
    Term::Tuple(vec![atom_term(key), Term::SmallInteger(val)])
}

fn time_term_at(hour: u8, minute: u8, second: u8) -> Term {
    // {{2024, 1, 15}, {H, M, S}}
    let date = Term::Tuple(vec![
        Term::Integer(2024_i32),
        Term::SmallInteger(1_u8),
        Term::SmallInteger(15_u8),
    ]);
    let time = Term::Tuple(vec![
        Term::SmallInteger(hour),
        Term::SmallInteger(minute),
        Term::SmallInteger(second),
    ]);
    Term::Tuple(vec![date, time])
}

fn time_term() -> Term {
    time_term_at(10, 30, 0)
}

/// Distinct start and current times: swapped outputs or reuse of one
/// input for both slots must fail the fixture.
fn start_time_term() -> Term {
    time_term_at(8, 0, 1)
}

fn current_time_term() -> Term {
    time_term_at(10, 30, 0)
}

/// Build a complete statistics proplist reply with distinct start and
/// current times.
fn full_stats_reply() -> Term {
    proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), start_time_term()]),
        Term::Tuple(vec![atom_term("current_time"), current_time_term()]),
        stat_pair("reductions", 100),
        stat_pair("messages_in", 10),
        stat_pair("messages_out", 5),
    ])
}

// ===========================================================================
// get_status
// ===========================================================================

#[test]
fn get_status_happy_path_running() {
    let reply = status_reply("running");
    let status = parse_get_status_reply(reply, GET_STATUS).expect("get_status");
    assert!(matches!(status.sys_state, SysState::Running));
    assert_eq!(status.module.as_str(), "my_server");
}

#[test]
fn get_status_suspended_state() {
    let reply = status_reply("suspended");
    let status = parse_get_status_reply(reply, GET_STATUS).expect("get_status");
    assert!(matches!(status.sys_state, SysState::Suspended));
}

#[test]
fn get_status_pid_fields_decoded() {
    let pid = Pid::new(Atom::from_utf8(b"target@127.0.0.1").unwrap(), 42, 0, 1);
    let parent = Pid::new(Atom::from_utf8(b"target@127.0.0.1").unwrap(), 1, 0, 1);
    let pdict = Term::Nil;
    let debug = Term::Nil;
    let misc = atom_term("misc");
    let items = proper_list(vec![
        pdict,
        atom_term("running"),
        Term::Pid(parent.clone()),
        debug,
        misc,
    ]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        Term::Pid(pid.clone()),
        module_pair("mymod"),
        items,
    ]);
    let status = parse_get_status_reply(reply, GET_STATUS).expect("get_status");
    assert_eq!(status.pid, pid);
    assert_eq!(status.parent, parent);
}

#[test]
fn get_status_non_tuple_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn get_status_wrong_tag_is_unexpected_reply() {
    let items = proper_list(vec![
        Term::Nil,
        atom_term("running"),
        pid_term(),
        Term::Nil,
        atom_term("misc"),
    ]);
    let reply = Term::Tuple(vec![
        atom_term("not_status"),
        pid_term(),
        module_pair("m"),
        items,
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn get_status_wrong_outer_arity_is_unexpected_reply() {
    // 3-tuple instead of 4-tuple.
    let reply = Term::Tuple(vec![atom_term("status"), pid_term(), module_pair("m")]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn get_status_non_pid_pid_field_is_decode_status() {
    let items = proper_list(vec![
        Term::Nil,
        atom_term("running"),
        pid_term(),
        Term::Nil,
        atom_term("misc"),
    ]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        atom_term("not_a_pid"),
        module_pair("m"),
        items,
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_malformed_module_pair_is_decode_status() {
    // {module, Atom} but with a non-atom in position 1.
    let bad_module = Term::Tuple(vec![atom_term("module"), Term::SmallInteger(42)]);
    let items = proper_list(vec![
        Term::Nil,
        atom_term("running"),
        pid_term(),
        Term::Nil,
        atom_term("misc"),
    ]);
    let reply = Term::Tuple(vec![atom_term("status"), pid_term(), bad_module, items]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_items_list_wrong_length_is_decode_status() {
    // 4 items instead of 5.
    let items = proper_list(vec![Term::Nil, atom_term("running"), pid_term(), Term::Nil]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        items,
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_empty_items_list_is_decode_status() {
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        Term::Nil,
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_outer3_non_list_is_decode_status() {
    // outer[3] is neither List nor Nil -- e.g. an integer. The catch-all
    // arm must surface DecodeStatus rather than panicking or coercing.
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        Term::SmallInteger(42),
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("non-list outer[3] should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_unknown_sys_state_atom_is_decode_status() {
    let items = proper_list(vec![
        Term::Nil,
        atom_term("napping"),
        pid_term(),
        Term::Nil,
        atom_term("misc"),
    ]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        items,
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_non_pid_parent_field_is_decode_status() {
    let items = proper_list(vec![
        Term::Nil,
        atom_term("running"),
        atom_term("not_a_pid"),
        Term::Nil,
        atom_term("misc"),
    ]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        items,
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_improper_items_list_is_decode_status() {
    // outer[3] is a list whose tail is a non-Nil term -- the encoded shape
    // of `[PDict, SysState, Parent, Debug, Misc | oops]`. The decoder must
    // reject this rather than silently treating it as the proper 5-list
    // and dropping the tail.
    let items = Term::List {
        elements: vec![
            Term::Nil,
            atom_term("running"),
            pid_term(),
            Term::Nil,
            atom_term("misc"),
        ],
        tail: Box::new(atom_term("oops")),
    };
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        items,
    ]);
    let err = parse_get_status_reply(reply, GET_STATUS).expect_err("improper list should fail");
    assert!(matches!(err, SysError::DecodeStatus { .. }));
}

#[test]
fn get_status_pdict_debug_misc_passed_through_opaque() {
    let pdict = proper_list(vec![Term::Tuple(vec![atom_term("key"), atom_term("val")])]);
    let debug = proper_list(vec![atom_term("some_debug_opt")]);
    let misc = Term::Tuple(vec![atom_term("state"), Term::SmallInteger(42)]);
    let items = proper_list(vec![
        pdict.clone(),
        atom_term("running"),
        pid_term(),
        debug.clone(),
        misc.clone(),
    ]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        items,
    ]);
    let status = parse_get_status_reply(reply, GET_STATUS).expect("get_status");
    assert_eq!(status.pdict, pdict);
    assert_eq!(status.debug, debug);
    assert_eq!(status.misc, misc);
}

#[test]
fn get_status_moves_opaque_term_storage_from_owned_reply() {
    let pdict_bytes = vec![1, 2, 3];
    let debug_bytes = vec![4, 5, 6];
    let misc_bytes = vec![7, 8, 9];
    let pdict_ptr = pdict_bytes.as_ptr();
    let debug_ptr = debug_bytes.as_ptr();
    let misc_ptr = misc_bytes.as_ptr();
    let pdict = proper_list(vec![Term::Tuple(vec![
        atom_term("key"),
        Term::Binary(pdict_bytes),
    ])]);
    let debug = proper_list(vec![Term::Binary(debug_bytes)]);
    let items = proper_list(vec![
        pdict,
        atom_term("running"),
        pid_term(),
        debug,
        Term::Binary(misc_bytes),
    ]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        pid_term(),
        module_pair("m"),
        items,
    ]);

    let status = parse_get_status_reply(reply, GET_STATUS).expect("get_status");

    let Term::List {
        elements: pdict, ..
    } = &status.pdict
    else {
        panic!("expected process dictionary list");
    };
    let Term::Tuple(entry) = &pdict[0] else {
        panic!("expected process dictionary entry");
    };
    let Term::Binary(bytes) = &entry[1] else {
        panic!("expected process dictionary binary value");
    };
    assert_eq!(bytes.as_ptr(), pdict_ptr);

    let Term::List {
        elements: debug, ..
    } = &status.debug
    else {
        panic!("expected debug list");
    };
    let Term::Binary(bytes) = &debug[0] else {
        panic!("expected debug binary value");
    };
    assert_eq!(bytes.as_ptr(), debug_ptr);

    let Term::Binary(bytes) = &status.misc else {
        panic!("expected binary misc value");
    };
    assert_eq!(bytes.as_ptr(), misc_ptr);
}

// ===========================================================================
// get_state
// ===========================================================================

#[test]
fn get_state_raw_term_passthrough() {
    // rex returns the bare state; decoder passes it through unchanged.
    let state = Term::Tuple(vec![atom_term("idle"), Term::SmallInteger(0)]);
    let result = parse_get_state_reply(state.clone(), GET_STATE).expect("get_state");
    assert_eq!(result, state);
}

#[test]
fn get_state_nil_passthrough() {
    let result = parse_get_state_reply(Term::Nil, GET_STATE).expect("get_state");
    assert_eq!(result, Term::Nil);
}

#[test]
fn get_state_ok_tuple_not_unwrapped() {
    // If rex returned {ok, State} for some reason, the decoder should NOT unwrap it
    // (sys:get_state/1 does the unwrap internally; rex delivers bare State).
    // The decoder is a passthrough; it returns whatever it receives.
    let payload = Term::Tuple(vec![atom_term("ok"), atom_term("some_state")]);
    let result = parse_get_state_reply(payload.clone(), GET_STATE).expect("get_state");
    assert_eq!(result, payload, "decoder must not unwrap {{ok, _}} shapes");
}

#[test]
fn get_state_atom_passthrough() {
    let state = atom_term("idle");
    let result = parse_get_state_reply(state.clone(), GET_STATE).expect("get_state");
    assert_eq!(result, state);
}

// ===========================================================================
// log
// ===========================================================================

#[test]
fn log_bare_ok_returns_ok_variant() {
    let reply = atom_term("ok");
    let result = parse_log_reply(reply, LOG).expect("log");
    assert!(matches!(result, LogReply::Ok));
}

#[test]
fn log_get_with_empty_events_returns_empty_vec() {
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let result = parse_log_reply(reply, LOG).expect("log");
    match result {
        LogReply::Events(evs) => assert!(evs.is_empty()),
        other => panic!("expected Events([]), got {other:?}"),
    }
}

#[test]
fn log_get_with_multiple_events_returns_vec() {
    let events = proper_list(vec![
        Term::Tuple(vec![atom_term("in"), atom_term("some_msg")]),
        Term::Tuple(vec![
            atom_term("out"),
            atom_term("reply"),
            atom_term("from"),
        ]),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), events]);
    let result = parse_log_reply(reply, LOG).expect("log");
    // Compare the full vector: reversal or substitution preserving the
    // count must fail.
    let expected = vec![
        Term::Tuple(vec![atom_term("in"), atom_term("some_msg")]),
        Term::Tuple(vec![
            atom_term("out"),
            atom_term("reply"),
            atom_term("from"),
        ]),
    ];
    match result {
        LogReply::Events(evs) => assert_eq!(evs, expected),
        other => panic!("expected Events([_, _]), got {other:?}"),
    }
}

#[test]
fn log_get_moves_event_storage_from_owned_reply() {
    let payload = vec![1, 2, 3];
    let payload_ptr = payload.as_ptr();
    let events = proper_list(vec![Term::Tuple(vec![
        atom_term("in"),
        Term::Binary(payload),
    ])]);
    let reply = Term::Tuple(vec![atom_term("ok"), events]);

    let LogReply::Events(events) = parse_log_reply(reply, LOG).expect("log") else {
        panic!("expected Events");
    };
    let Term::Tuple(event) = &events[0] else {
        panic!("expected tuple event");
    };
    let Term::Binary(payload) = &event[1] else {
        panic!("expected binary event payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

#[test]
fn log_get_with_non_list_payload_is_unexpected_reply() {
    // {ok, not_a_list} is malformed.
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("not_a_list")]);
    let err = parse_log_reply(reply, LOG).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn log_get_with_improper_event_list_is_unexpected_reply() {
    // {ok, [Event | non_nil]} -- the event list has a non-Nil tail.
    // The decoder must reject this rather than silently dropping the tail.
    let improper_events = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("in"), atom_term("msg")])],
        tail: Box::new(atom_term("oops")),
    };
    let reply = Term::Tuple(vec![atom_term("ok"), improper_events]);
    let err = parse_log_reply(reply, LOG).expect_err("improper list should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn log_non_ok_atom_is_unexpected_reply() {
    let reply = atom_term("error");
    let err = parse_log_reply(reply, LOG).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn log_tuple_with_wrong_tag_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("reason")]);
    let err = parse_log_reply(reply, LOG).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn log_non_tuple_non_ok_atom_is_unexpected_reply() {
    let reply = Term::SmallInteger(99);
    let err = parse_log_reply(reply, LOG).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn trace_accepts_only_ok_and_detects_badrpc() {
    parse_trace_reply(atom_term("ok"), TRACE).expect("ok");
    assert!(matches!(
        parse_trace_reply(atom_term("false"), TRACE),
        Err(SysError::UnexpectedReply { .. })
    ));
    assert!(matches!(
        parse_trace_reply(badrpc(atom_term("noproc")), TRACE),
        Err(SysError::BadRpc { .. })
    ));
}

#[test]
fn get_log_decodes_empty_and_nonempty_proper_lists() {
    assert_eq!(
        parse_get_log_reply(Term::Nil, GET_LOG).expect("empty"),
        Vec::<Term>::new()
    );
    let events = vec![
        Term::Tuple(vec![atom_term("in"), Term::Integer(1)]),
        atom_term("custom"),
    ];
    assert_eq!(
        parse_get_log_reply(proper_list(events.clone()), GET_LOG).expect("events"),
        events
    );
}

#[test]
fn get_log_rejects_malformed_lists_and_detects_badrpc() {
    let improper = Term::List {
        elements: vec![atom_term("event")],
        tail: Box::new(atom_term("tail")),
    };
    assert!(matches!(
        parse_get_log_reply(improper, GET_LOG),
        Err(SysError::UnexpectedReply { .. })
    ));
    assert!(matches!(
        parse_get_log_reply(badrpc(atom_term("nodedown")), GET_LOG),
        Err(SysError::BadRpc { .. })
    ));
}

// ===========================================================================
// statistics
// ===========================================================================

#[test]
fn statistics_bare_ok_returns_ok_variant() {
    let reply = atom_term("ok");
    let result = parse_statistics_reply(reply, STATISTICS).expect("statistics");
    assert!(matches!(result, StatisticsReply::Ok));
}

#[test]
fn statistics_get_no_statistics() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("no_statistics")]);
    let result = parse_statistics_reply(reply, STATISTICS).expect("statistics");
    assert!(matches!(result, StatisticsReply::NoStatistics));
}

#[test]
fn statistics_get_full_proplist_returns_stats() {
    let reply = Term::Tuple(vec![atom_term("ok"), full_stats_reply()]);
    let result = parse_statistics_reply(reply, STATISTICS).expect("statistics");
    match result {
        StatisticsReply::Stats(s) => {
            assert_eq!(s.reductions, 100);
            assert_eq!(s.messages_in, 10);
            assert_eq!(s.messages_out, 5);
            // Each time slot must decode to its own value: OTP's sys uses
            // the saved sample for start_time and a fresh local-time query
            // for current_time, so a swapped or shared slot is a defect.
            assert_eq!(
                s.start_time,
                DateTime {
                    year: 2024,
                    month: 1,
                    day: 15,
                    hour: 8,
                    minute: 0,
                    second: 1
                },
                "start_time"
            );
            assert_eq!(
                s.current_time,
                DateTime {
                    year: 2024,
                    month: 1,
                    day: 15,
                    hour: 10,
                    minute: 30,
                    second: 0
                },
                "current_time"
            );
        }
        other => panic!("expected Stats, got {other:?}"),
    }
}

#[test]
fn statistics_missing_start_time_is_missing_key() {
    let reply_payload = proper_list(vec![
        Term::Tuple(vec![atom_term("current_time"), time_term()]),
        stat_pair("reductions", 0),
        stat_pair("messages_in", 0),
        stat_pair("messages_out", 0),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(
        matches!(
            err,
            SysError::MissingStatisticsKey {
                key: "start_time",
                ..
            }
        ),
        "expected MissingStatisticsKey(start_time), got {err:?}"
    );
}

#[test]
fn statistics_missing_current_time_is_missing_key() {
    let reply_payload = proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), time_term()]),
        stat_pair("reductions", 0),
        stat_pair("messages_in", 0),
        stat_pair("messages_out", 0),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(
        matches!(
            err,
            SysError::MissingStatisticsKey {
                key: "current_time",
                ..
            }
        ),
        "expected MissingStatisticsKey(current_time), got {err:?}"
    );
}

#[test]
fn statistics_missing_reductions_is_missing_key() {
    let reply_payload = proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), time_term()]),
        Term::Tuple(vec![atom_term("current_time"), time_term()]),
        stat_pair("messages_in", 0),
        stat_pair("messages_out", 0),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(
        matches!(
            err,
            SysError::MissingStatisticsKey {
                key: "reductions",
                ..
            }
        ),
        "expected MissingStatisticsKey(reductions), got {err:?}"
    );
}

#[test]
fn statistics_missing_messages_in_is_missing_key() {
    let reply_payload = proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), time_term()]),
        Term::Tuple(vec![atom_term("current_time"), time_term()]),
        stat_pair("reductions", 0),
        stat_pair("messages_out", 0),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(
        matches!(
            err,
            SysError::MissingStatisticsKey {
                key: "messages_in",
                ..
            }
        ),
        "expected MissingStatisticsKey(messages_in), got {err:?}"
    );
}

#[test]
fn statistics_missing_messages_out_is_missing_key() {
    let reply_payload = proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), time_term()]),
        Term::Tuple(vec![atom_term("current_time"), time_term()]),
        stat_pair("reductions", 0),
        stat_pair("messages_in", 0),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(
        matches!(
            err,
            SysError::MissingStatisticsKey {
                key: "messages_out",
                ..
            }
        ),
        "expected MissingStatisticsKey(messages_out), got {err:?}"
    );
}

#[test]
fn statistics_unknown_extra_key_tolerated() {
    // Distinct non-zero values so a field-mapping regression in the
    // extended reply cannot satisfy a variant-only predicate.
    let baseline_payload = || {
        proper_list(vec![
            Term::Tuple(vec![atom_term("start_time"), start_time_term()]),
            Term::Tuple(vec![atom_term("current_time"), current_time_term()]),
            stat_pair("reductions", 7),
            stat_pair("messages_in", 3),
            stat_pair("messages_out", 9),
        ])
    };
    let without = parse_statistics_reply(
        Term::Tuple(vec![atom_term("ok"), baseline_payload()]),
        STATISTICS,
    )
    .expect("statistics without extension");

    let mut extended_payload = baseline_payload();
    let proper = match &mut extended_payload {
        Term::List { elements, .. } => std::mem::take(elements),
        other => panic!("expected list payload, got {other:?}"),
    };
    let mut extended_elems = proper;
    extended_elems.push(stat_pair("future_counter", 42));
    let extended = parse_statistics_reply(
        Term::Tuple(vec![atom_term("ok"), proper_list(extended_elems)]),
        STATISTICS,
    )
    .expect("statistics with extension");

    // The unknown property is skipped and every known field decodes to the
    // same value as without it (StatisticsReply is not PartialEq, so
    // compare the inner stats structs).
    let StatisticsReply::Stats(baseline) = without else {
        panic!("expected Stats, got {without:?}");
    };
    let StatisticsReply::Stats(extended_stats) = extended else {
        panic!("expected Stats, got {extended:?}");
    };
    assert_eq!(baseline, extended_stats);
    assert_eq!(baseline.reductions, 7);
    assert_eq!(baseline.messages_in, 3);
    assert_eq!(baseline.messages_out, 9);
    assert_eq!(
        baseline.start_time,
        DateTime {
            year: 2024,
            month: 1,
            day: 15,
            hour: 8,
            minute: 0,
            second: 1
        }
    );
    assert_eq!(
        baseline.current_time,
        DateTime {
            year: 2024,
            month: 1,
            day: 15,
            hour: 10,
            minute: 30,
            second: 0
        }
    );
}

#[test]
fn statistics_non_list_payload_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("bad_payload")]);
    // "bad_payload" is not "no_statistics" so it falls through to UnexpectedReply.
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn statistics_non_ok_atom_is_unexpected_reply() {
    let reply = atom_term("error");
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn statistics_get_with_improper_proplist_is_unexpected_reply() {
    // {ok, [StatTuple | non_nil]} -- the statistics proplist has a non-Nil
    // tail. The decoder must reject this rather than silently dropping the
    // tail (and then failing on missing keys).
    let improper_payload = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("start_time"), time_term()])],
        tail: Box::new(atom_term("oops")),
    };
    let reply = Term::Tuple(vec![atom_term("ok"), improper_payload]);
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("improper list should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn statistics_non_integer_reduction_value_is_decode_statistics() {
    let reply_payload = proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), time_term()]),
        Term::Tuple(vec![atom_term("current_time"), time_term()]),
        // reductions value is an atom, not an integer
        Term::Tuple(vec![atom_term("reductions"), atom_term("bad")]),
        stat_pair("messages_in", 0),
        stat_pair("messages_out", 0),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
    let err = parse_statistics_reply(reply, STATISTICS).expect_err("should fail");
    assert!(matches!(err, SysError::DecodeStatistics { .. }));
}

#[test]
fn statistics_malformed_rows_are_rejected_even_when_required_keys_present() {
    let malformed_rows = [
        ("non-tuple", atom_term("stray")),
        ("1-tuple", Term::Tuple(vec![atom_term("only_key")])),
        (
            "3-tuple",
            Term::Tuple(vec![
                atom_term("extra"),
                Term::SmallInteger(1),
                Term::SmallInteger(2),
            ]),
        ),
        (
            "non-atom key",
            Term::Tuple(vec![Term::SmallInteger(42), Term::SmallInteger(1)]),
        ),
    ];

    for (label, bad_row) in malformed_rows {
        let reply_payload = proper_list(vec![
            Term::Tuple(vec![atom_term("start_time"), start_time_term()]),
            Term::Tuple(vec![atom_term("current_time"), current_time_term()]),
            stat_pair("reductions", 7),
            stat_pair("messages_in", 3),
            stat_pair("messages_out", 9),
            bad_row,
        ]);
        let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
        let err = parse_statistics_reply(reply, STATISTICS)
            .expect_err(&format!("{label} row must fail decoding"));
        assert!(
            matches!(
                err,
                SysError::DecodeStatistics {
                    call: STATISTICS,
                    ..
                }
            ),
            "{label}: expected DecodeStatistics, got {err:?}"
        );
    }
}

#[test]
fn statistics_duplicate_required_keys_are_rejected() {
    let duplicates = [
        (
            "start_time",
            Term::Tuple(vec![atom_term("start_time"), current_time_term()]),
        ),
        (
            "current_time",
            Term::Tuple(vec![atom_term("current_time"), start_time_term()]),
        ),
        ("reductions", stat_pair("reductions", 99)),
        ("messages_in", stat_pair("messages_in", 99)),
        ("messages_out", stat_pair("messages_out", 99)),
    ];

    for (label, dup_row) in duplicates {
        let reply_payload = proper_list(vec![
            Term::Tuple(vec![atom_term("start_time"), start_time_term()]),
            Term::Tuple(vec![atom_term("current_time"), current_time_term()]),
            stat_pair("reductions", 7),
            stat_pair("messages_in", 3),
            stat_pair("messages_out", 9),
            dup_row,
        ]);
        let reply = Term::Tuple(vec![atom_term("ok"), reply_payload]);
        let err = parse_statistics_reply(reply, STATISTICS)
            .expect_err(&format!("duplicate {label} must fail decoding"));
        assert!(
            matches!(
                err,
                SysError::DecodeStatistics {
                    call: STATISTICS,
                    ..
                }
            ),
            "duplicate {label}: expected DecodeStatistics, got {err:?}"
        );
    }
}

// ===========================================================================
// decode_datetime
// ===========================================================================

fn datetime_term(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Term {
    let date = Term::Tuple(vec![
        Term::Integer(year),
        Term::SmallInteger(month),
        Term::SmallInteger(day),
    ]);
    let time = Term::Tuple(vec![
        Term::SmallInteger(hour),
        Term::SmallInteger(minute),
        Term::SmallInteger(second),
    ]);
    Term::Tuple(vec![date, time])
}

#[test]
fn decode_datetime_valid_input() {
    let term = datetime_term(2024, 3, 15, 14, 30, 59);
    let dt = decode_datetime(&term).expect("valid datetime");
    assert_eq!(
        dt,
        DateTime {
            year: 2024,
            month: 3,
            day: 15,
            hour: 14,
            minute: 30,
            second: 59,
        }
    );
}

#[test]
fn decode_datetime_epoch_midnight() {
    // Boundary: all-zero time fields, first day of year.
    let term = datetime_term(1970, 1, 1, 0, 0, 0);
    let dt = decode_datetime(&term).expect("epoch midnight");
    assert_eq!(dt.year, 1970);
    assert_eq!(dt.month, 1);
    assert_eq!(dt.day, 1);
    assert_eq!(dt.hour, 0);
    assert_eq!(dt.minute, 0);
    assert_eq!(dt.second, 0);
}

#[test]
fn decode_datetime_end_of_day_boundary() {
    // Boundary: 23:59:59 is valid.
    let term = datetime_term(2024, 12, 31, 23, 59, 59);
    let dt = decode_datetime(&term).expect("end of day");
    assert_eq!(dt.hour, 23);
    assert_eq!(dt.minute, 59);
    assert_eq!(dt.second, 59);
}

#[test]
fn decode_datetime_wrong_outer_arity_is_err() {
    // Outer tuple must be arity 2; a 3-tuple fails.
    let term = Term::Tuple(vec![
        Term::Tuple(vec![
            Term::Integer(2024_i32),
            Term::SmallInteger(1_u8),
            Term::SmallInteger(1_u8),
        ]),
        Term::Tuple(vec![
            Term::SmallInteger(0_u8),
            Term::SmallInteger(0_u8),
            Term::SmallInteger(0_u8),
        ]),
        atom_term("extra"),
    ]);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_inner_date_wrong_arity_is_err() {
    // Date tuple must be arity 3; a 2-tuple fails.
    let bad_date = Term::Tuple(vec![Term::Integer(2024_i32), Term::SmallInteger(1_u8)]);
    let time = Term::Tuple(vec![
        Term::SmallInteger(0_u8),
        Term::SmallInteger(0_u8),
        Term::SmallInteger(0_u8),
    ]);
    let term = Term::Tuple(vec![bad_date, time]);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_inner_time_wrong_arity_is_err() {
    // Time tuple must be arity 3; a 2-tuple fails.
    let date = Term::Tuple(vec![
        Term::Integer(2024_i32),
        Term::SmallInteger(1_u8),
        Term::SmallInteger(1_u8),
    ]);
    let bad_time = Term::Tuple(vec![Term::SmallInteger(0_u8), Term::SmallInteger(0_u8)]);
    let term = Term::Tuple(vec![date, bad_time]);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_non_tuple_input_is_err() {
    assert!(decode_datetime(&atom_term("not_a_datetime")).is_err());
    assert!(decode_datetime(&Term::SmallInteger(0)).is_err());
}

#[test]
fn decode_datetime_month_zero_is_err() {
    // month 0 is out of range (OTP calendar: 1-12).
    let term = datetime_term(2024, 0, 1, 0, 0, 0);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_month_13_is_err() {
    let term = datetime_term(2024, 13, 1, 0, 0, 0);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_day_zero_is_err() {
    // day 0 is out of range (OTP calendar: 1-31).
    let term = datetime_term(2024, 1, 0, 0, 0, 0);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_day_32_is_err() {
    let term = datetime_term(2024, 1, 32, 0, 0, 0);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_hour_24_is_err() {
    let term = datetime_term(2024, 1, 1, 24, 0, 0);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_minute_60_is_err() {
    let term = datetime_term(2024, 1, 1, 0, 60, 0);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_second_60_is_err() {
    let term = datetime_term(2024, 1, 1, 0, 0, 60);
    assert!(decode_datetime(&term).is_err());
}

#[test]
fn decode_datetime_bigint_year_in_range_round_trips() {
    // Year 2024 encoded as Term::BigInt (little-endian base-256).
    // 2024 = 0x07E8; LE bytes = [0xE8, 0x07].
    let bigint_year = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0xE8, 0x07],
    });
    let date = Term::Tuple(vec![
        bigint_year,
        Term::SmallInteger(3_u8),
        Term::SmallInteger(15_u8),
    ]);
    let time = Term::Tuple(vec![
        Term::SmallInteger(14_u8),
        Term::SmallInteger(30_u8),
        Term::SmallInteger(59_u8),
    ]);
    let term = Term::Tuple(vec![date, time]);
    let dt = decode_datetime(&term).expect("bigint year in range");
    assert_eq!(
        dt,
        DateTime {
            year: 2024,
            month: 3,
            day: 15,
            hour: 14,
            minute: 30,
            second: 59,
        }
    );
}

#[test]
fn decode_datetime_bigint_year_overflow_u16_is_err() {
    // Year 65536 (u16::MAX + 1) encoded as Term::BigInt.
    // 65536 = 0x010000; LE bytes = [0x00, 0x00, 0x01].
    let bigint_year = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x01],
    });
    let date = Term::Tuple(vec![
        bigint_year,
        Term::SmallInteger(1_u8),
        Term::SmallInteger(1_u8),
    ]);
    let time = Term::Tuple(vec![
        Term::SmallInteger(0_u8),
        Term::SmallInteger(0_u8),
        Term::SmallInteger(0_u8),
    ]);
    let term = Term::Tuple(vec![date, time]);
    // Should surface a TermDescription pointing at date[0] per the
    // diagnostics fix that targets range failures at the failing field.
    assert!(
        decode_datetime(&term).is_err(),
        "year 65536 should be rejected as out of u16 range"
    );
}

// ---------------------------------------------------------------------------
// suspend / resume (destructive verbs)
// ---------------------------------------------------------------------------

#[test]
fn suspend_ok_atom_returns_unit() {
    let reply = atom_term("ok");
    parse_suspend_reply(reply, SUSPEND).expect("ok reply");
}

#[test]
fn suspend_non_ok_atom_is_unexpected() {
    let reply = atom_term("not_ok");
    let err = parse_suspend_reply(reply, SUSPEND).expect_err("non-ok should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn suspend_non_atom_reply_is_unexpected() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("extra")]);
    let err = parse_suspend_reply(reply, SUSPEND).expect_err("tuple should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn resume_ok_atom_returns_unit() {
    let reply = atom_term("ok");
    parse_resume_reply(reply, RESUME).expect("ok reply");
}

#[test]
fn resume_non_ok_atom_is_unexpected() {
    let reply = atom_term("not_ok");
    let err = parse_resume_reply(reply, RESUME).expect_err("non-ok should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

// ---------------------------------------------------------------------------
// terminate / no_debug / remove (destructive, bare-ok verbs)
// ---------------------------------------------------------------------------

#[test]
fn terminate_ok_atom_returns_unit() {
    let reply = atom_term("ok");
    parse_terminate_reply(reply, TERMINATE).expect("ok reply");
}

#[test]
fn terminate_non_ok_atom_is_unexpected() {
    let reply = atom_term("not_ok");
    let err = parse_terminate_reply(reply, TERMINATE).expect_err("non-ok should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn no_debug_ok_atom_returns_unit() {
    let reply = atom_term("ok");
    parse_no_debug_reply(reply, NO_DEBUG).expect("ok reply");
}

#[test]
fn no_debug_non_ok_atom_is_unexpected() {
    let reply = atom_term("not_ok");
    let err = parse_no_debug_reply(reply, NO_DEBUG).expect_err("non-ok should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn remove_ok_atom_returns_unit() {
    let reply = atom_term("ok");
    parse_remove_reply(reply, REMOVE).expect("ok reply");
}

#[test]
fn remove_non_ok_atom_is_unexpected() {
    let reply = atom_term("not_ok");
    let err = parse_remove_reply(reply, REMOVE).expect_err("non-ok should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

// ---------------------------------------------------------------------------
// change_code
// ---------------------------------------------------------------------------

#[test]
fn change_code_ok_atom_returns_unit() {
    let reply = atom_term("ok");
    parse_change_code_reply(reply, CHANGE_CODE).expect("ok reply");
}

#[test]
fn change_code_error_tuple_is_change_code_failed() {
    let reason = atom_term("bad_upgrade");
    let reply = Term::Tuple(vec![atom_term("error"), reason.clone()]);
    let err = parse_change_code_reply(reply, CHANGE_CODE).expect_err("error tuple should fail");
    match err {
        SysError::ChangeCodeFailed {
            call: CHANGE_CODE,
            reason: got,
        } => assert_eq!(*got, reason),
        other => panic!("expected ChangeCodeFailed, got {other:?}"),
    }
}

#[test]
fn change_code_moves_error_reason_from_owned_reply() {
    let payload = vec![1, 2, 3, 4];
    let payload_ptr = payload.as_ptr();
    let reason = Term::Tuple(vec![atom_term("callback_failed"), Term::Binary(payload)]);
    let reply = Term::Tuple(vec![atom_term("error"), reason]);

    let err = parse_change_code_reply(reply, CHANGE_CODE).expect_err("error tuple should fail");
    let SysError::ChangeCodeFailed { reason, .. } = err else {
        panic!("expected ChangeCodeFailed");
    };
    let Term::Tuple(fields) = &*reason else {
        panic!("expected tuple reason");
    };
    let Term::Binary(payload) = &fields[1] else {
        panic!("expected binary payload");
    };
    assert_eq!(payload.as_ptr(), payload_ptr);
}

#[test]
fn change_code_wrong_tag_tuple_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("not_error"), atom_term("reason")]);
    let err = parse_change_code_reply(reply, CHANGE_CODE).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

#[test]
fn change_code_non_ok_non_tuple_is_unexpected_reply() {
    let reply = atom_term("weird");
    let err = parse_change_code_reply(reply, CHANGE_CODE).expect_err("should fail");
    assert!(matches!(err, SysError::UnexpectedReply { .. }));
}

// ===========================================================================
// badrpc detection across all parsers
// ===========================================================================

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn exit_tuple(reason: &str) -> Term {
    Term::Tuple(vec![atom_term("EXIT"), atom_term(reason)])
}

#[test]
fn get_status_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_get_status_reply(badrpc(atom_term("nodedown")), GET_STATUS)
        .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:get_status",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn get_status_badrpc_exit_preserves_reason() {
    let reason = exit_tuple("system_limit");
    let err = parse_get_status_reply(badrpc(reason.clone()), GET_STATUS).expect_err("badrpc");
    let SysError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn get_status_badrpc_moves_reason_from_owned_reply() {
    let payload = vec![1, 2, 3, 4];
    let payload_ptr = payload.as_ptr();
    let reason = Term::Tuple(vec![atom_term("EXIT"), Term::Binary(payload)]);

    let err = parse_get_status_reply(badrpc(reason), GET_STATUS).expect_err("badrpc");
    let SysError::BadRpc { reason, .. } = err else {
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
fn get_state_preserves_badrpc_shaped_state() {
    let state = badrpc(atom_term("legitimate_state"));
    let parsed = parse_get_state_reply(state.clone(), GET_STATE)
        .expect("all state terms pass through losslessly");
    assert_eq!(parsed, state);
}

#[test]
fn get_state_preserves_badrpc_exit_shaped_state() {
    let reason = exit_tuple("undef");
    let state = badrpc(reason);
    let parsed = parse_get_state_reply(state.clone(), GET_STATE)
        .expect("badrpc-shaped state is not an error envelope");
    assert_eq!(parsed, state);
}

#[test]
fn suspend_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_suspend_reply(badrpc(atom_term("nodedown")), SUSPEND)
        .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:suspend",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn resume_badrpc_nodedown_returns_bad_rpc() {
    let err =
        parse_resume_reply(badrpc(atom_term("nodedown")), RESUME).expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:resume",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn suspend_badrpc_exit_preserves_reason() {
    let reason = exit_tuple("system_limit");
    let err = parse_suspend_reply(badrpc(reason.clone()), SUSPEND).expect_err("badrpc");
    let SysError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn resume_badrpc_exit_preserves_reason() {
    let reason = exit_tuple("undef");
    let err = parse_resume_reply(badrpc(reason.clone()), RESUME).expect_err("badrpc");
    let SysError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn log_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_log_reply(badrpc(atom_term("nodedown")), LOG).expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:log",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn log_badrpc_exit_preserves_reason() {
    let reason = exit_tuple("badarg");
    let err = parse_log_reply(badrpc(reason.clone()), LOG).expect_err("badrpc");
    let SysError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn statistics_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_statistics_reply(badrpc(atom_term("nodedown")), STATISTICS)
        .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:statistics",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn statistics_badrpc_exit_preserves_reason() {
    let reason = exit_tuple("system_limit");
    let err = parse_statistics_reply(badrpc(reason.clone()), STATISTICS).expect_err("badrpc");
    let SysError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn terminate_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_terminate_reply(badrpc(atom_term("nodedown")), TERMINATE)
        .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:terminate",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn no_debug_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_no_debug_reply(badrpc(atom_term("nodedown")), NO_DEBUG)
        .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:no_debug",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn remove_badrpc_nodedown_returns_bad_rpc() {
    let err =
        parse_remove_reply(badrpc(atom_term("nodedown")), REMOVE).expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:remove",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn change_code_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_change_code_reply(badrpc(atom_term("nodedown")), CHANGE_CODE)
        .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SysError::BadRpc {
                call: "sys:change_code",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn change_code_badrpc_exit_preserves_reason() {
    let reason = exit_tuple("system_limit");
    let err = parse_change_code_reply(badrpc(reason.clone()), CHANGE_CODE).expect_err("badrpc");
    let SysError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}
