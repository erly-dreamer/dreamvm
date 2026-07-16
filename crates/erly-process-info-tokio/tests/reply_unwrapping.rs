//! Reply-unwrapping tests for the async process-info client.
//!
//! Mirrors `erly-process-info-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Each test drives the encode -> AsyncClient -> decode path
//! end-to-end using `MockAsyncAdapter`. Per-decoder edge cases live in
//! `erly-process-info`'s `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests.
//! - The `processes/0` list path.
//! - The live-only error variants: `NodeDown` (adapter send error in the
//!   async tier), `BadRpc`.

use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::{Atom, Pid};

use erly_process_info_tokio::{
    Item, ProcessInfoTokioClient, ProcessInfoTokioClientError, ProcessStatus,
};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn make_pid() -> Pid {
    Pid::new(Atom::known("peer@host"), 0, 0, 1)
}

fn build_live(replies: Vec<Term>) -> ProcessInfoTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    ProcessInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> ProcessInfoTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    ProcessInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Happy paths: reply envelopes flow end-to-end
// ---------------------------------------------------------------------------

/// `info` with `undefined` returns `None` (process has exited).
#[tokio::test]
async fn info_undefined_returns_none() {
    let live = build_live(vec![atom_term("undefined")]);
    let pid = make_pid();
    let result = live.info(&pid).await.expect("info");
    assert!(result.is_none());
}

/// `list_processes` with a single pid returns a one-element vec.
#[tokio::test]
async fn list_processes_returns_pid_list() {
    let pid = make_pid();
    let reply = proper_list(vec![Term::Pid(pid.clone())]);
    let live = build_live(vec![reply]);
    let result = live.list_processes().await.expect("list_processes");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], pid);
}

/// `list_processes` with empty list returns empty vec.
#[tokio::test]
async fn list_processes_empty_returns_empty() {
    let live = build_live(vec![Term::Nil]);
    let result = live.list_processes().await.expect("list_processes");
    assert!(result.is_empty());
}

/// `info_items` flows the `erlang:process_info(Pid, [Items])` reply through
/// the async drive loop and decodes the requested subset.
///
/// Mirrors the blocking sibling's `Item::Status` lifecycle path: OTP replies
/// with a `[{status, waiting}]` proplist for the single requested item, which
/// the codec decodes into `ProcessInfo::status`.
#[tokio::test]
async fn info_items_decodes_requested_subset() {
    let reply = proper_list(vec![Term::Tuple(vec![
        atom_term("status"),
        atom_term("waiting"),
    ])]);
    let live = build_live(vec![reply]);
    let pid = make_pid();

    let info = live
        .info_items(&pid, &[Item::Status])
        .await
        .expect("info_items")
        .expect("process still alive");

    assert_eq!(info.status, Some(ProcessStatus::Waiting));
}

/// `info_items` on an exited process returns `Ok(None)` (OTP replies
/// `undefined`), confirming the dead-pid path also threads the async loop.
#[tokio::test]
async fn info_items_undefined_returns_none() {
    let live = build_live(vec![atom_term("undefined")]);
    let pid = make_pid();
    let result = live
        .info_items(&pid, &[Item::Status])
        .await
        .expect("info_items");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// Drives the client against `MockAsyncAdapter::failing()`, whose `send`
/// errors out: the async path funnels that adapter failure into `NodeDown`
/// (unlike the blocking path, which returns the typed adapter error
/// directly). This asserts the failing-adapter -> `NodeDown` mapping at the
/// client boundary; the underlying `Status::Unknown` drain-waker mechanism
/// that produces it is exercised at the `erly-rpc-tokio` tier.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let pid = make_pid();
    let err = live.info(&pid).await.unwrap_err();
    assert!(
        matches!(err, ProcessInfoTokioClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers), got {err:?}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn list_processes_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.list_processes().await.unwrap_err();
    assert!(
        matches!(err, ProcessInfoTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    use erly_process_info_tokio::ClosedReason;
    let err = ProcessInfoTokioClientError::NodeDown {
        call: "erlang:processes",
        reason: ClosedReason::ConnectionClosed,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:processes"),
        "NodeDown should display the call name: {msg}"
    );
}

// ---------------------------------------------------------------------------
// process_flag_save_calls
// ---------------------------------------------------------------------------

/// `process_flag_save_calls` decodes an integer reply to the previous value.
#[tokio::test]
async fn process_flag_save_calls_integer_reply_returns_old_value() {
    let live = build_live(vec![Term::SmallInteger(0)]);
    let pid = make_pid();
    let old = live
        .process_flag_save_calls(&pid, 5)
        .await
        .expect("process_flag_save_calls");
    assert_eq!(old, 0);
}

/// A `{badrpc, {'EXIT', {badarg, _}}}` reply (non-local pid) surfaces as
/// `ProcessInfoTokioClientError::BadRpc`.
#[tokio::test]
async fn process_flag_save_calls_badrpc_surfaces_bad_rpc() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("badarg")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason]);
    let live = build_live(vec![reply]);
    let pid = make_pid();
    let err = live.process_flag_save_calls(&pid, 5).await.unwrap_err();
    assert!(
        matches!(err, ProcessInfoTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}
