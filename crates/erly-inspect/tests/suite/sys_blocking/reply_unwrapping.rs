use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_symbols::Pid;

use erly_inspect::sys::blocking::{SysClient, SysClientError};
use erly_inspect::sys::{
    DateTime, LogFlag, LogReply, StatisticsFlag, StatisticsReply, SysState, SysTimeout, TraceFlag,
};

fn build_live(replies: Vec<Term>) -> SysClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    SysClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SysClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    SysClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

/// Build a valid `get_status` reply.
fn status_reply(module_name: &str) -> Term {
    let pid = Term::Pid(make_pid());
    let parent = Term::Pid(make_pid());
    let items = proper_list(vec![
        Term::Nil,
        atom_term("running"),
        parent,
        Term::Nil,
        atom_term("misc_data"),
    ]);
    Term::Tuple(vec![
        atom_term("status"),
        pid,
        Term::Tuple(vec![atom_term("module"), atom_term(module_name)]),
        items,
    ])
}

fn time_term() -> Term {
    let date = Term::Tuple(vec![
        Term::Integer(2024_i32),
        Term::SmallInteger(1_u8),
        Term::SmallInteger(15_u8),
    ]);
    let time = Term::Tuple(vec![
        Term::SmallInteger(10_u8),
        Term::SmallInteger(30_u8),
        Term::SmallInteger(0_u8),
    ]);
    Term::Tuple(vec![date, time])
}

/// Distinct current time (start_time is one hour and one second earlier):
/// swapped outputs or reuse of one input for both slots must fail the
/// fixture.
fn current_time_term() -> Term {
    time_term()
}

fn start_time_term() -> Term {
    let date = Term::Tuple(vec![
        Term::Integer(2024_i32),
        Term::SmallInteger(1_u8),
        Term::SmallInteger(15_u8),
    ]);
    let time = Term::Tuple(vec![
        Term::SmallInteger(8_u8),
        Term::SmallInteger(0_u8),
        Term::SmallInteger(1_u8),
    ]);
    Term::Tuple(vec![date, time])
}

fn full_stats_proplist() -> Term {
    proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), start_time_term()]),
        Term::Tuple(vec![atom_term("current_time"), current_time_term()]),
        Term::Tuple(vec![atom_term("reductions"), Term::SmallInteger(50_u8)]),
        Term::Tuple(vec![atom_term("messages_in"), Term::SmallInteger(5_u8)]),
        Term::Tuple(vec![atom_term("messages_out"), Term::SmallInteger(3_u8)]),
    ])
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `get_status` returns the correct module and sys_state.
#[test]
fn get_status_decodes_correctly() {
    let reply = status_reply("code_server");
    let mut live = build_live(vec![reply]);
    let status = live
        .get_status(atom_term("code_server"))
        .expect("get_status");
    assert_eq!(status.module.as_str(), "code_server");
    assert!(matches!(status.sys_state, SysState::Running));
}

/// `get_state` returns the raw state term.
#[test]
fn get_state_returns_raw_term() {
    let state = Term::Tuple(vec![atom_term("idle"), Term::SmallInteger(0)]);
    let mut live = build_live(vec![state.clone()]);
    let result = live.get_state(atom_term("code_server")).expect("get_state");
    assert_eq!(result, state);
}

/// `log` with `Get` flag and empty events returns `LogReply::Events([])`.
#[test]
fn log_get_with_empty_events_returns_events_variant() {
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let mut live = build_live(vec![reply]);
    let result = live
        .log(atom_term("code_server"), LogFlag::Get)
        .expect("log");
    match result {
        LogReply::Events(evs) => assert!(evs.is_empty()),
        other => panic!("expected Events([]), got {other:?}"),
    }
}

/// `log` with non-Get flag returns `LogReply::Ok`.
#[test]
fn log_non_get_flag_returns_ok_variant() {
    let reply = atom_term("ok");
    let mut live = build_live(vec![reply]);
    let result = live
        .log(atom_term("code_server"), LogFlag::On)
        .expect("log");
    assert!(matches!(result, LogReply::Ok));
}

/// `log` with `Get` flag and some events returns `LogReply::Events(vec)`.
#[test]
fn log_get_with_events_returns_events_variant() {
    let events = proper_list(vec![
        Term::Tuple(vec![atom_term("in"), atom_term("msg1")]),
        Term::Tuple(vec![
            atom_term("out"),
            atom_term("reply"),
            atom_term("from"),
        ]),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), events]);
    let mut live = build_live(vec![reply]);
    let result = live
        .log(atom_term("code_server"), LogFlag::Get)
        .expect("log");
    match result {
        LogReply::Events(evs) => assert_eq!(evs.len(), 2),
        other => panic!("expected Events([_, _]), got {other:?}"),
    }
}

#[test]
fn trace_both_arities_and_get_log_round_trip() {
    let events = vec![Term::Tuple(vec![atom_term("in"), Term::Integer(1)])];
    let mut live = build_live(vec![
        atom_term("ok"),
        atom_term("ok"),
        proper_list(events.clone()),
    ]);
    live.trace(atom_term("server"), TraceFlag::On)
        .expect("trace/2");
    live.trace_with_timeout(atom_term("server"), TraceFlag::Off, SysTimeout::Millis(250))
        .expect("trace/3");
    assert_eq!(
        live.get_log(proper_list(vec![atom_term("opaque_debug")]))
            .expect("get_log"),
        events
    );
}

#[test]
fn trace_and_get_log_surface_reply_errors() {
    let mut live = build_live(vec![
        Term::Tuple(vec![atom_term("badrpc"), atom_term("noproc")]),
        atom_term("not_a_list"),
    ]);
    assert!(matches!(
        live.trace(atom_term("missing"), TraceFlag::On),
        Err(SysClientError::BadRpc { .. })
    ));
    assert!(matches!(
        live.get_log(Term::Nil),
        Err(SysClientError::UnexpectedReply { .. })
    ));
}

#[test]
fn timeout_methods_drive_all_supported_operations() {
    let mut live = build_live(vec![
        status_reply("callback"),
        atom_term("state"),
        atom_term("ok"),
        atom_term("ok"),
        atom_term("ok"),
        atom_term("ok"),
        atom_term("ok"),
        atom_term("ok"),
        atom_term("ok"),
        atom_term("ok"),
    ]);
    let timeout = SysTimeout::Millis(500);
    live.get_status_with_timeout(atom_term("s"), timeout)
        .expect("get_status");
    live.get_state_with_timeout(atom_term("s"), timeout)
        .expect("get_state");
    live.log_with_timeout(atom_term("s"), LogFlag::Off, timeout)
        .expect("log");
    live.statistics_with_timeout(atom_term("s"), StatisticsFlag::Off, timeout)
        .expect("statistics");
    live.suspend_with_timeout(atom_term("s"), timeout)
        .expect("suspend");
    live.resume_with_timeout(atom_term("s"), timeout)
        .expect("resume");
    live.terminate_with_timeout(atom_term("s"), atom_term("shutdown"), timeout)
        .expect("terminate");
    live.no_debug_with_timeout(atom_term("s"), timeout)
        .expect("no_debug");
    live.change_code_with_timeout(
        atom_term("s"),
        erly_symbols::Atom::known("callback"),
        atom_term("old"),
        atom_term("extra"),
        timeout,
    )
    .expect("change_code");
    live.remove_with_timeout(atom_term("s"), atom_term("debug_id"), timeout)
        .expect("remove");
}

/// Extract `(function, args)` from a recorded `RegSend` call envelope,
/// requiring a proper argument list.
fn recorded_call(msg: &DistMessage) -> (String, Vec<Term>) {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    let args = if matches!(&request[3], Term::Nil) {
        Vec::new()
    } else {
        let Term::List { elements, tail } = &request[3] else {
            panic!("args are a list, got {:?}", request[3]);
        };
        assert!(
            matches!(tail.as_ref(), Term::Nil),
            "args list must be proper, got tail {tail:?}"
        );
        elements.clone()
    };
    (f.as_str().to_owned(), args)
}

/// Every timed wrapper transmits the finite timer it was given: the sweep
/// asserts the operation, the full argument arity, and the final 500 ms
/// timer per call (the mock's reply selection alone cannot distinguish
/// them).
#[test]
fn timeout_sweep_transmits_operation_arity_and_timer() {
    let mut replies = vec![status_reply("callback"), atom_term("state")];
    replies.extend(std::iter::repeat_with(|| atom_term("ok")).take(8));
    let (mut live, sent) = {
        let (adapter, sent) = MockAdapter::new(replies);
        let live = SysClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        (live, sent)
    };
    let timeout = SysTimeout::Millis(500);
    live.get_status_with_timeout(atom_term("s"), timeout)
        .expect("get_status");
    live.get_state_with_timeout(atom_term("s"), timeout)
        .expect("get_state");
    live.log_with_timeout(atom_term("s"), LogFlag::Off, timeout)
        .expect("log");
    live.statistics_with_timeout(atom_term("s"), StatisticsFlag::Off, timeout)
        .expect("statistics");
    live.suspend_with_timeout(atom_term("s"), timeout)
        .expect("suspend");
    live.resume_with_timeout(atom_term("s"), timeout)
        .expect("resume");
    live.terminate_with_timeout(atom_term("s"), atom_term("shutdown"), timeout)
        .expect("terminate");
    live.no_debug_with_timeout(atom_term("s"), timeout)
        .expect("no_debug");
    live.change_code_with_timeout(
        atom_term("s"),
        erly_symbols::Atom::known("callback"),
        atom_term("old"),
        atom_term("extra"),
        timeout,
    )
    .expect("change_code");
    live.remove_with_timeout(atom_term("s"), atom_term("debug_id"), timeout)
        .expect("remove");

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 10, "ten timed wrappers");
    let expected: &[(&str, usize)] = &[
        ("get_status", 2),
        ("get_state", 2),
        ("log", 3),
        ("statistics", 3),
        ("suspend", 2),
        ("resume", 2),
        ("terminate", 3),
        ("no_debug", 2),
        ("change_code", 5),
        ("remove", 3),
    ];
    for (msg, (fname, arity)) in messages.iter().zip(expected) {
        let (f, args) = recorded_call(msg);
        assert_eq!(&f, fname, "operation order");
        assert_eq!(args.len(), *arity, "{fname} arity");
        assert_eq!(
            args.last().expect("non-empty args"),
            &Term::Integer(500),
            "{fname} must transmit the configured finite timer"
        );
    }
}

#[test]
fn timeout_method_preserves_badrpc_error() {
    let mut live = build_live(vec![Term::Tuple(vec![
        atom_term("badrpc"),
        atom_term("timeout"),
    ])]);
    assert!(matches!(
        live.get_status_with_timeout(atom_term("s"), SysTimeout::Millis(0)),
        Err(SysClientError::BadRpc { .. })
    ));
}

/// `statistics` with `Get` and `no_statistics` returns `NoStatistics`.
#[test]
fn statistics_no_statistics_variant() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("no_statistics")]);
    let mut live = build_live(vec![reply]);
    let result = live
        .statistics(atom_term("code_server"), StatisticsFlag::Get)
        .expect("statistics");
    assert!(matches!(result, StatisticsReply::NoStatistics));
}

/// `statistics` with non-Get flag returns `StatisticsReply::Ok`.
#[test]
fn statistics_non_get_flag_returns_ok_variant() {
    let reply = atom_term("ok");
    let mut live = build_live(vec![reply]);
    let result = live
        .statistics(atom_term("code_server"), StatisticsFlag::On)
        .expect("statistics");
    assert!(matches!(result, StatisticsReply::Ok));
}

/// `statistics` with `Get` and full proplist returns `StatisticsReply::Stats`.
#[test]
fn statistics_stats_variant_decodes_correctly() {
    let reply = Term::Tuple(vec![atom_term("ok"), full_stats_proplist()]);
    let mut live = build_live(vec![reply]);
    let result = live
        .statistics(atom_term("code_server"), StatisticsFlag::Get)
        .expect("statistics");
    // Each time slot must decode to its own value: OTP's sys uses the
    // saved sample for start_time and a fresh local-time query for
    // current_time, so a swapped or shared slot is a defect.
    let start_dt = DateTime {
        year: 2024,
        month: 1,
        day: 15,
        hour: 8,
        minute: 0,
        second: 1,
    };
    let current_dt = DateTime {
        year: 2024,
        month: 1,
        day: 15,
        hour: 10,
        minute: 30,
        second: 0,
    };
    match result {
        StatisticsReply::Stats(s) => {
            assert_eq!(s.reductions, 50);
            assert_eq!(s.messages_in, 5);
            assert_eq!(s.messages_out, 3);
            assert_eq!(s.start_time, start_dt, "start_time mismatch");
            assert_eq!(s.current_time, current_dt, "current_time mismatch");
        }
        other => panic!("expected Stats, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `get_status` with a non-tuple reply surfaces as `UnexpectedReply`.
#[test]
fn get_status_bad_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live.get_status(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SysClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_status` with malformed items list surfaces as `DecodeStatus`.
#[test]
fn get_status_malformed_items_list_is_decode_status() {
    // items list has 3 elements instead of 5.
    let items = proper_list(vec![Term::Nil, atom_term("running"), Term::Pid(make_pid())]);
    let reply = Term::Tuple(vec![
        atom_term("status"),
        Term::Pid(make_pid()),
        Term::Tuple(vec![atom_term("module"), atom_term("m")]),
        items,
    ]);
    let mut live = build_live(vec![reply]);
    let err = live.get_status(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SysClientError::DecodeStatus { .. }),
        "expected DecodeStatus, got {err:?}"
    );
}

/// `get_state` always succeeds (passthrough decoder).
#[test]
fn get_state_any_term_returns_ok() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("legitimate_state")]);
    let mut live = build_live(vec![reply.clone()]);
    let result = live.get_state(atom_term("s")).expect("get_state");
    assert_eq!(result, reply);
}

/// `log` with a non-ok atom surfaces as `UnexpectedReply`.
#[test]
fn log_bad_reply_is_unexpected_reply() {
    let reply = atom_term("error");
    let mut live = build_live(vec![reply]);
    let err = live.log(atom_term("s"), LogFlag::Get).unwrap_err();
    assert!(
        matches!(err, SysClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `statistics` with a non-ok reply surfaces as `UnexpectedReply`.
#[test]
fn statistics_bad_reply_is_unexpected_reply() {
    let reply = atom_term("error");
    let mut live = build_live(vec![reply]);
    let err = live
        .statistics(atom_term("s"), StatisticsFlag::Get)
        .unwrap_err();
    assert!(
        matches!(err, SysClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `statistics` missing a required key surfaces as `MissingStatisticsKey`.
#[test]
fn statistics_missing_key_surfaces_as_missing_statistics_key() {
    // Omit `reductions`.
    let payload = proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), time_term()]),
        Term::Tuple(vec![atom_term("current_time"), time_term()]),
        Term::Tuple(vec![atom_term("messages_in"), Term::SmallInteger(0_u8)]),
        Term::Tuple(vec![atom_term("messages_out"), Term::SmallInteger(0_u8)]),
    ]);
    let reply = Term::Tuple(vec![atom_term("ok"), payload]);
    let mut live = build_live(vec![reply]);
    let err = live
        .statistics(atom_term("s"), StatisticsFlag::Get)
        .unwrap_err();
    assert!(
        matches!(
            err,
            SysClientError::MissingStatisticsKey {
                key: "reductions",
                ..
            }
        ),
        "expected MissingStatisticsKey(reductions), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// terminate / no_debug / change_code / remove (destructive, phase-2 verbs)
// ---------------------------------------------------------------------------

/// `terminate` with the documented `ok` reply returns `Ok(())`.
#[test]
fn terminate_ok_reply_returns_unit() {
    let mut live = build_live(vec![atom_term("ok")]);
    live.terminate(atom_term("worker"), atom_term("shutdown"))
        .expect("terminate");
}

/// `terminate` with a non-ok reply surfaces as `UnexpectedReply`.
#[test]
fn terminate_bad_reply_is_unexpected_reply() {
    let mut live = build_live(vec![atom_term("not_ok")]);
    let err = live
        .terminate(atom_term("worker"), atom_term("shutdown"))
        .unwrap_err();
    assert!(
        matches!(err, SysClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `no_debug` with the documented `ok` reply returns `Ok(())`.
#[test]
fn no_debug_ok_reply_returns_unit() {
    let mut live = build_live(vec![atom_term("ok")]);
    live.no_debug(atom_term("worker")).expect("no_debug");
}

/// `no_debug` with a non-ok reply surfaces as `UnexpectedReply`.
#[test]
fn no_debug_bad_reply_is_unexpected_reply() {
    let mut live = build_live(vec![atom_term("not_ok")]);
    let err = live.no_debug(atom_term("worker")).unwrap_err();
    assert!(
        matches!(err, SysClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `remove` with the documented `ok` reply returns `Ok(())`.
#[test]
fn remove_ok_reply_returns_unit() {
    let mut live = build_live(vec![atom_term("ok")]);
    live.remove(atom_term("worker"), atom_term("my_func_id"))
        .expect("remove");
}

/// `remove` with a non-ok reply surfaces as `UnexpectedReply`.
#[test]
fn remove_bad_reply_is_unexpected_reply() {
    let mut live = build_live(vec![atom_term("not_ok")]);
    let err = live
        .remove(atom_term("worker"), atom_term("my_func_id"))
        .unwrap_err();
    assert!(
        matches!(err, SysClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `change_code` with the documented `ok` reply returns `Ok(())`.
#[test]
fn change_code_ok_reply_returns_unit() {
    let mut live = build_live(vec![atom_term("ok")]);
    live.change_code(
        atom_term("worker"),
        erly_symbols::Atom::known("my_worker"),
        atom_term("undefined"),
        atom_term("extra"),
    )
    .expect("change_code");
}

/// `change_code` with the documented `{error, Reason}` reply surfaces as
/// `ChangeCodeFailed`, preserving the reason term.
#[test]
fn change_code_error_reply_is_change_code_failed() {
    let reason = atom_term("bad_upgrade");
    let reply = Term::Tuple(vec![atom_term("error"), reason.clone()]);
    let mut live = build_live(vec![reply]);
    let err = live
        .change_code(
            atom_term("worker"),
            erly_symbols::Atom::known("my_worker"),
            atom_term("undefined"),
            atom_term("extra"),
        )
        .unwrap_err();
    match err {
        SysClientError::ChangeCodeFailed { reason: got, .. } => assert_eq!(*got, reason),
        other => panic!("expected ChangeCodeFailed, got {other:?}"),
    }
}

/// `change_code` with an unrecognised reply shape surfaces as
/// `UnexpectedReply`.
#[test]
fn change_code_bad_reply_is_unexpected_reply() {
    let mut live = build_live(vec![atom_term("weird")]);
    let err = live
        .change_code(
            atom_term("worker"),
            erly_symbols::Atom::known("my_worker"),
            atom_term("undefined"),
            atom_term("extra"),
        )
        .unwrap_err();
    assert!(
        matches!(err, SysClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.get_status(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SysClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let err = live.get_status(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SysClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = SysClientError::NodeDown {
        call: "sys:get_status",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("sys:get_status"),
        "NodeDown should display the call name: {msg}"
    );
}

// ---------------------------------------------------------------------------
// get_status_many
// ---------------------------------------------------------------------------

/// Mixed-success / mixed-error batch: three names, first and third succeed,
/// second returns a `{badrpc, noproc}` envelope (dead process).
///
/// Asserts `[Ok(_), Err(BadRpc { .. }), Ok(_)]` -- the failure on entry #2
/// does not abort the remaining entries.
#[test]
fn get_status_many_isolates_per_entry_errors() {
    let good = status_reply("my_server");
    let bad = Term::Tuple(vec![atom_term("badrpc"), atom_term("noproc")]);
    let good2 = status_reply("other_server");

    let mut live = build_live(vec![good, bad, good2]);
    let names = [
        atom_term("my_server"),
        atom_term("dead_proc"),
        atom_term("other_server"),
    ];
    let results = live.get_status_many(names);

    assert_eq!(results.len(), 3, "must return one slot per input name");
    assert!(
        results[0].is_ok(),
        "first entry should succeed, got {:?}",
        results[0]
    );
    assert!(
        matches!(results[1], Err(SysClientError::BadRpc { .. })),
        "second entry should be BadRpc, got {:?}",
        results[1]
    );
    assert!(
        results[2].is_ok(),
        "third entry should succeed, got {:?}",
        results[2]
    );
}

/// Empty owned iterators return immediately without attempting an RPC.
#[test]
fn get_status_many_accepts_empty_owned_iterator() {
    let mut live = build_live(Vec::new());

    let results = live.get_status_many(std::iter::empty());

    assert!(results.is_empty());
}

/// Iterator adapters can produce names lazily while preserving input order.
#[test]
fn get_status_many_accepts_owned_iterator_adapter() {
    let mut live = build_live(vec![status_reply("first"), status_reply("second")]);
    let names = ["first", "second"].into_iter().map(atom_term);

    let results = live.get_status_many(names);

    let modules: Vec<_> = results
        .into_iter()
        .map(|result| result.expect("status").module.as_str().to_owned())
        .collect();
    assert_eq!(modules, ["first", "second"]);
}
