//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end
//! for all reply shapes. Per-decoder edge cases live in
//! `rizer-sys`'s `tests/decoding.rs`; drive-loop reentrancy and
//! decode-error-recovery guarantees live in `tests/lifecycle.rs`. What
//! stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - Both `LogReply` variants: `Ok` and `Events(_)`.
//! - All three `StatisticsReply` variants: `Ok`, `NoStatistics`, and `Stats`.
//! - Malformed reply paths for each BIF.
//! - The four live-only error variants: `Adapter`, `RpcTimeout`, `NodeDown`,
//!   `RpcEncode`.

use rizer_etf::Term;
use rizer_otp_harness::mock::{
    MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{NodeName, Pid};

use rizer_sys::{LogFlag, LogReply, StatisticsFlag, StatisticsReply, SysState};
use rizer_sys_live::{SysLive, SysLiveError};

fn build_live(replies: Vec<Term>) -> SysLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    SysLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SysLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    SysLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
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

fn full_stats_proplist() -> Term {
    proper_list(vec![
        Term::Tuple(vec![atom_term("start_time"), time_term()]),
        Term::Tuple(vec![atom_term("current_time"), time_term()]),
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
    match result {
        StatisticsReply::Stats(s) => {
            assert_eq!(s.reductions, 50);
            assert_eq!(s.messages_in, 5);
            assert_eq!(s.messages_out, 3);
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
        matches!(err, SysLiveError::UnexpectedReply { .. }),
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
        matches!(err, SysLiveError::DecodeStatus { .. }),
        "expected DecodeStatus, got {err:?}"
    );
}

/// `get_state` always succeeds (passthrough decoder).
#[test]
fn get_state_any_term_returns_ok() {
    let reply = Term::SmallInteger(42);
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
        matches!(err, SysLiveError::UnexpectedReply { .. }),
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
        matches!(err, SysLiveError::UnexpectedReply { .. }),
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
            SysLiveError::MissingStatisticsKey {
                key: "reductions",
                ..
            }
        ),
        "expected MissingStatisticsKey(reductions), got {err:?}"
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
        matches!(err, SysLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout`: slow test -- skip by default; only run when --ignored.
#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    let err = live.get_status(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SysLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = SysLiveError::NodeDown {
        call: "sys:get_status",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("sys:get_status"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `RpcEncode`: `LocalCaller { creation: 0 }` makes `Rpc::new` fail.
#[test]
fn rpc_encode_fires_for_creation_zero() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 0,
    };
    let result = Rpc::new(local_caller, false);
    let rpc_err = result.unwrap_err();
    let wrapped: SysLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, SysLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}
