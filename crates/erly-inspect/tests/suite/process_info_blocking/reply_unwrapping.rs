use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom, mock_peer_info, mock_rpc};
use erly_etf::Term;
use erly_inspect::process_info::blocking::{ProcessInfoClient, ProcessInfoClientError};
use erly_symbols::Pid;

fn build_live(replies: Vec<Term>) -> ProcessInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    ProcessInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> ProcessInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    ProcessInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn synthetic_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 42, 0, 1)
}

// ---------------------------------------------------------------------------
// Lifecycle sanity: `undefined` envelope flows end-to-end
// ---------------------------------------------------------------------------

#[test]
fn undefined_reply_returns_ok_none() {
    let mut live = build_live(vec![Term::Atom(atom("undefined"))]);
    let pid = synthetic_pid();
    let result = live.info(pid);
    assert!(
        matches!(result, Ok(None)),
        "undefined BIF reply should produce Ok(None), got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let pid = synthetic_pid();
    let err = live.info(pid).unwrap_err();
    assert!(
        matches!(err, ProcessInfoClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives, honoring the configured
/// per-call timeout (50 ms) rather than returning immediately or waiting for
/// the 5 s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let budget = std::time::Duration::from_millis(50);
    let mut live = build_live(vec![]); // No replies queued; poll always returns empty.
    live.set_rpc_timeout(budget);
    assert_eq!(live.rpc_timeout(), budget);

    let pid = synthetic_pid();
    let start = std::time::Instant::now();
    let err = live.info(pid).unwrap_err();
    let elapsed = start.elapsed();

    assert!(
        matches!(
            err,
            ProcessInfoClientError::RpcTimeout {
                call: "erlang:process_info"
            }
        ),
        "expected RpcTimeout for erlang:process_info, got {err:?}"
    );
    assert!(
        elapsed >= std::time::Duration::from_millis(40)
            && elapsed < std::time::Duration::from_secs(4),
        "expected configured 50ms budget to bound wait (got {elapsed:?})"
    );
}

/// `NodeDown` fires in practice when the dist channel closes mid-call.
/// Construct the variant directly to assert its `Display` carries the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = ProcessInfoClientError::NodeDown {
        call: "erlang:process_info",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:process_info"),
        "NodeDown should display the call name: {msg}"
    );
}

/// A `{badrpc, Reason}` reply surfaces as `ProcessInfoClientError::BadRpc`.
#[test]
fn from_process_info_error_lifts_bad_rpc() {
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use erly_inspect::process_info::ProcessInfoError;
    let reason = Box::new(atom_term("nodedown"));
    let codec_err = ProcessInfoError::BadRpc {
        call: "erlang:process_info",
        reason: reason.clone(),
    };
    let live_err: ProcessInfoClientError = codec_err.into();
    assert!(
        matches!(
            live_err,
            ProcessInfoClientError::BadRpc {
                call: "erlang:process_info",
                ..
            }
        ),
        "expected BadRpc, got {live_err:?}"
    );
}

/// A non-badrpc codec error does not surface as `BadRpc`.
#[test]
fn from_process_info_error_non_badrpc_goes_to_unexpected_reply() {
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use erly_inspect::process_info::ProcessInfoError;
    let codec_err = ProcessInfoError::UnexpectedReply {
        call: "erlang:process_info",
        term: Box::new(atom_term("weird")),
    };
    let live_err: ProcessInfoClientError = codec_err.into();
    assert!(
        matches!(live_err, ProcessInfoClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {live_err:?}"
    );
}

// ---------------------------------------------------------------------------
// process_flag_save_calls
// ---------------------------------------------------------------------------

/// `process_flag_save_calls` decodes an integer reply to the previous value.
#[test]
fn process_flag_save_calls_integer_reply_returns_old_value() {
    let mut live = build_live(vec![Term::SmallInteger(0)]);
    let pid = synthetic_pid();
    let old = live
        .process_flag_save_calls(pid, 5)
        .expect("process_flag_save_calls");
    assert_eq!(old, 0);
}

/// A `{badrpc, {'EXIT', {badarg, _}}}` reply (non-local pid) surfaces as
/// `ProcessInfoClientError::BadRpc`.
#[test]
fn process_flag_save_calls_badrpc_surfaces_bad_rpc() {
    use dreamvm_test_support::otp_harness::mock::atom_term;
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("badarg")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason]);
    let mut live = build_live(vec![reply]);
    let pid = synthetic_pid();
    let err = live.process_flag_save_calls(pid, 5).unwrap_err();
    assert!(
        matches!(err, ProcessInfoClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}
