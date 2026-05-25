//! Reply-unwrapping tests for the async code client.
//!
//! Mirrors `rizer-code-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Each test drives the encode -> AsyncClient -> decode path
//! end-to-end using `MockAsyncAdapter`. Per-decoder edge cases live in
//! `rizer-code`'s `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests per BIF.
//! - The live-only error variants: `NodeDown` (adapter send error in the
//!   async tier; see note), `NodeDown` from channel close.

use rizer_etf::Term;
use rizer_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use rizer_symbols::Atom;

use rizer_code_tokio::{CodeTokioClient, CodeTokioClientError};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits OTP cap")
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s.bytes().map(Term::SmallInteger).collect();
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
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

fn build_live(replies: Vec<Term>) -> CodeTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> CodeTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Happy paths: reply envelopes flow end-to-end
// ---------------------------------------------------------------------------

/// `all_loaded` with a file-loaded module entry flows through the drive loop.
#[tokio::test]
async fn all_loaded_entry_flows_through_drive_loop() {
    let entry = Term::Tuple(vec![
        atom_term("lists"),
        charlist("/usr/lib/erlang/lib/stdlib/ebin/lists.beam"),
    ]);
    let reply = proper_list(vec![entry]);
    let live = build_live(vec![reply]);
    let result = live.all_loaded().await.expect("all_loaded");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].module.as_str(), "lists");
}

/// `which` with `non_existing` returns `None`.
#[tokio::test]
async fn which_non_existing_returns_none() {
    let live = build_live(vec![atom_term("non_existing")]);
    let result = live.which(&atom("no_such")).await.expect("which");
    assert!(result.is_none());
}

/// `which` with a path returns `Some(File(path))`.
#[tokio::test]
async fn which_file_path_returns_some() {
    let reply = charlist("/usr/lib/erlang/lib/kernel/ebin/net_kernel.beam");
    let live = build_live(vec![reply]);
    let result = live.which(&atom("net_kernel")).await.expect("which");
    assert!(result.is_some());
}

/// `module_status` with `modified` returns `ModuleStatus::Modified`.
#[tokio::test]
async fn module_status_modified_returns_modified() {
    use rizer_code_tokio::ModuleStatus;
    let live = build_live(vec![atom_term("modified")]);
    let result = live
        .module_status(&atom("mymod"))
        .await
        .expect("module_status");
    assert_eq!(result, ModuleStatus::Modified);
}

/// `module_status_all` with empty list returns empty vec.
#[tokio::test]
async fn module_status_all_empty_returns_empty() {
    let live = build_live(vec![Term::Nil]);
    let result = live.module_status_all().await.expect("module_status_all");
    assert!(result.is_empty());
}

/// `get_mode` with `interactive` returns `CodeMode::Interactive`.
#[tokio::test]
async fn get_mode_interactive_returns_interactive() {
    use rizer_code_tokio::CodeMode;
    let live = build_live(vec![atom_term("interactive")]);
    let result = live.get_mode().await.expect("get_mode");
    assert_eq!(result, CodeMode::Interactive);
}

/// `get_path` returns a list of path strings.
#[tokio::test]
async fn get_path_returns_path_list() {
    let path = charlist("/usr/lib/erlang/lib/kernel/ebin");
    let reply = proper_list(vec![path]);
    let live = build_live(vec![reply]);
    let result = live.get_path().await.expect("get_path");
    assert_eq!(result.len(), 1);
    assert!(result[0].contains("kernel"));
}

/// `purge` with `true` returns `PurgeResult { did_kill: true }`.
#[tokio::test]
async fn purge_true_returns_did_kill_true() {
    use rizer_code_tokio::PurgeResult;
    let live = build_live(vec![Term::Atom(Atom::from_utf8(b"true").unwrap())]);
    let result = live.purge(&atom("oldmod")).await.expect("purge");
    assert_eq!(result, PurgeResult { did_kill: true });
}

/// `soft_purge` with `true` returns `SoftPurgeResult::Purged`.
#[tokio::test]
async fn soft_purge_true_returns_purged() {
    use rizer_code_tokio::SoftPurgeResult;
    let live = build_live(vec![Term::Atom(Atom::from_utf8(b"true").unwrap())]);
    let result = live.soft_purge(&atom("oldmod")).await.expect("soft_purge");
    assert_eq!(result, SoftPurgeResult::Purged);
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver drains wakers with `Status::Unknown`, which
/// the client receives as `NodeDown`. Unlike the blocking path (where the typed
/// adapter error is returned directly), the async path funnels adapter send
/// failures through the node-down waker drain.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.all_loaded().await.unwrap_err();
    assert!(
        matches!(err, CodeTokioClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers), got {err:?}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn all_loaded_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.all_loaded().await.unwrap_err();
    assert!(
        matches!(err, CodeTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}
