//! Per-variant reply-unwrapping tests for `erly-anchor-tokio`.
//!
//! One test per `AnchorTokioClientError` variant that can surface from a
//! companion RPC reply. Tests feed canned terms into a mock async adapter and
//! assert the specific typed error fires.
//!
//! Note: `Connect`, `ZeroCreation`, `ActionCountOverflow`, and
//! `CleanupTimeoutTooShort` are tested in error.rs unit tests or lifecycle.rs;
//! this file focuses on companion-reply-shape variants.

use std::time::Duration;

use erly_anchor_tokio::{AnchorTokioClientError, AsyncAnchorClient, CompanionError, OrphanState};
use erly_companion_beams::COMPANION_PROTOCOL_VSN;
use erly_etf::Term;
use erly_otp_harness::mock::{atom_term, charlist, mock_rpc, ok_reply};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_symbols::{Atom, NodeName, Pid};

const TIMEOUT: Duration = Duration::from_millis(500);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(60);

fn make_pid() -> Pid {
    Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1)
}

fn error_tuple(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("error"), reason])
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

/// "companion not loaded" undef badrpc shape.
fn badrpc_undef() -> Term {
    Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("undef"), Term::Nil]),
        ]),
    ])
}

/// Install sequence replies with companion already loaded + custom final reply.
fn prelude_installed(anchor_pid: Pid) -> Vec<Term> {
    vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(anchor_pid)),
    ]
}

fn build_with_replies(replies: Vec<Term>) -> AsyncAnchorClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

async fn installed_client(extra_replies: Vec<Term>) -> AsyncAnchorClient<MockAsyncAdapter> {
    let pid = make_pid();
    let mut replies = prelude_installed(pid);
    replies.extend(extra_replies);
    let mut client = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect("install");
    client
}

// ---------------------------------------------------------------------------
// BadRpc -- surfaces from any companion RPC
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ping_badrpc_variant() {
    let mut client = installed_client(vec![badrpc(atom_term("nodedown"))]).await;
    let err = client.ping(TIMEOUT).await.expect_err("expected BadRpc");
    assert!(
        matches!(err, AnchorTokioClientError::BadRpc { call, .. } if call == "erly_companion:ping_anchor"),
        "expected BadRpc for ping, got {err:?}"
    );
}

#[tokio::test]
async fn update_badrpc_variant() {
    let mut client = installed_client(vec![badrpc(atom_term("nodedown"))]).await;
    let err = client
        .update(vec![], TIMEOUT)
        .await
        .expect_err("expected BadRpc");
    assert!(
        matches!(err, AnchorTokioClientError::BadRpc { call, .. } if call == "erly_companion:update_anchor"),
        "expected BadRpc for update, got {err:?}"
    );
}

#[tokio::test]
async fn cleanup_now_badrpc_variant() {
    let client = installed_client(vec![badrpc(atom_term("nodedown"))]).await;
    let err = client
        .cleanup_now(CLEANUP_TIMEOUT)
        .await
        .expect_err("expected BadRpc");
    assert!(
        matches!(err, AnchorTokioClientError::BadRpc { call, .. } if call == "erly_companion:cleanup_anchor"),
        "expected BadRpc for cleanup_now, got {err:?}"
    );
}

#[tokio::test]
async fn dismiss_badrpc_variant() {
    let client = installed_client(vec![badrpc(atom_term("nodedown"))]).await;
    let err = client.dismiss(TIMEOUT).await.expect_err("expected BadRpc");
    assert!(
        matches!(err, AnchorTokioClientError::BadRpc { call, .. } if call == "erly_companion:dismiss_anchor"),
        "expected BadRpc for dismiss, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Companion errors
// ---------------------------------------------------------------------------

#[tokio::test]
async fn install_companion_load_failed() {
    // Force "not loaded" path then return an error from load_binary.
    let replies = vec![
        charlist("27"),
        badrpc_undef(),                       // initial probe -> not loaded
        error_tuple(atom_term("bad_module")), // code:load_binary -> {error, bad_module}
    ];
    let mut client = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected CompanionLoadFailed");

    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(CompanionError::CompanionLoadFailed { .. })
        ),
        "expected CompanionLoadFailed, got {err:?}"
    );
}

#[tokio::test]
async fn install_peer_otp_unsupported() {
    // otp_release returns a charlist that parses but is outside the matrix.
    // Use "999" -- guaranteed to be outside the bundled matrix.
    let replies = vec![charlist("999")];
    let mut client = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected PeerOtpUnsupported");

    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(CompanionError::PeerOtpUnsupported { .. })
        ),
        "expected PeerOtpUnsupported, got {err:?}"
    );
}

#[tokio::test]
async fn ping_noproc_surfaces_companion_peer_error() {
    let mut client = installed_client(vec![error_tuple(atom_term("noproc"))]).await;
    let err = client.ping(TIMEOUT).await.expect_err("expected PeerError");
    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(CompanionError::PeerError { .. })
        ),
        "expected PeerError for ping, got {err:?}"
    );
}

/// `dismiss` returns `{error, noproc}` -> `CompanionError::PeerError`.
///
/// Mirrors `ping_noproc_surfaces_companion_peer_error` for the dismiss
/// path. `dismiss_anchor` shares the `{error, Reason}` -> `PeerError`
/// projection with ping; covering both keeps the per-call mapping
/// matrix complete.
#[tokio::test]
async fn dismiss_noproc_surfaces_companion_peer_error() {
    let client = installed_client(vec![error_tuple(atom_term("noproc"))]).await;
    let err = client
        .dismiss(TIMEOUT)
        .await
        .expect_err("expected PeerError");
    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(CompanionError::PeerError { .. })
        ),
        "expected PeerError for dismiss, got {err:?}"
    );
}

/// `update` returns `{error, timeout}` -> `CompanionError::PeerError`.
///
/// `update_anchor` does not run the action list, so its timeout does
/// not scale with action count; `{error, timeout}` from the companion
/// surfaces as the generic `PeerError`, not `CleanupTimeoutStillRunning`.
/// Mirrors the blocking sibling at
/// `crates/erly-anchor/tests/reply_unwrapping.rs::update_timeout_surfaces_peer_error`.
#[tokio::test]
async fn update_timeout_surfaces_peer_error() {
    let mut client = installed_client(vec![error_tuple(atom_term("timeout"))]).await;
    let err = client
        .update(vec![], TIMEOUT)
        .await
        .expect_err("expected PeerError");
    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(CompanionError::PeerError { .. })
        ),
        "expected PeerError for update, got {err:?}"
    );
}

#[tokio::test]
async fn cleanup_now_timeout_still_running() {
    let client = installed_client(vec![error_tuple(atom_term("timeout"))]).await;
    let err = client
        .cleanup_now(CLEANUP_TIMEOUT)
        .await
        .expect_err("expected CleanupTimeoutStillRunning");
    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(CompanionError::CleanupTimeoutStillRunning { .. })
        ),
        "expected CleanupTimeoutStillRunning, got {err:?}"
    );
}

#[tokio::test]
async fn cleanup_now_action_failures_surface_cleanup_failed() {
    let failure = Term::Tuple(vec![atom_term("stop_tracer"), atom_term("notsup")]);
    let failures_list = Term::List {
        elements: vec![failure],
        tail: Box::new(Term::Nil),
    };
    let reason = Term::Tuple(vec![atom_term("action_failures"), failures_list]);
    let client = installed_client(vec![error_tuple(reason)]).await;
    let err = client
        .cleanup_now(CLEANUP_TIMEOUT)
        .await
        .expect_err("expected CleanupFailed");
    match err {
        AnchorTokioClientError::Companion(CompanionError::CleanupFailed { failures }) => {
            assert_eq!(failures.len(), 1);
        }
        other => panic!("expected CleanupFailed, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// UnexpectedReply
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ping_unexpected_reply() {
    let mut client = installed_client(vec![atom_term("wat")]).await;
    let err = client
        .ping(TIMEOUT)
        .await
        .expect_err("expected UnexpectedReply");
    assert!(
        matches!(err, AnchorTokioClientError::UnexpectedReply { context, .. } if context == "erly_companion:ping_anchor"),
        "expected UnexpectedReply for ping, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// NodeDown
// ---------------------------------------------------------------------------

#[tokio::test]
async fn install_node_down_pre_install_surfaces_error() {
    // Failing adapter -- all sends fail immediately. The install's first
    // RPC (system_info) triggers an adapter error which AsyncClient converts
    // to NodeDown.
    let (adapter, _sent) = MockAsyncAdapter::failing();
    let mut client = AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected error");

    // `failing()` adapter -> every `send` returns `MockAsyncError`. The async
    // drive loop converts adapter send errors to `Closed` and drains pending
    // wakers with `Status::Unknown`, surfacing as `NodeDown` (not `Adapter`).
    // The lifecycle test `install_adapter_error_surfaces_as_node_down_not_adapter`
    // documents this unification in the async tier.
    assert!(
        matches!(err, AnchorTokioClientError::NodeDown { .. }),
        "expected NodeDown (drive loop converts adapter send errors to Closed), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// OrphanedInstall -- Unknown (RpcTimeout-derived via replies_then_drop)
// ---------------------------------------------------------------------------

/// Mid-install: system_info + version succeed, then the connection drops
/// before install_anchor reply arrives. Surfaces
/// `OrphanedInstall { DisconnectFired }`.
///
/// Both `NodeDown` and `DriverGone` are mapped to `OrphanedInstall
/// { DisconnectFired }` in `install`: the channel is gone regardless of
/// whether the driver task saw the Close event before or after the
/// install_anchor IssueCall command arrived.
#[tokio::test]
async fn install_disconnect_after_install_rpc_is_orphaned() {
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // After these 2 replies, the adapter will close on the next poll.
    ];
    let (adapter, _sent) = MockAsyncAdapter::replies_then_drop(replies);
    let mut client = AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected OrphanedInstall(DisconnectFired)");

    assert!(
        matches!(
            err,
            AnchorTokioClientError::OrphanedInstall {
                last_known_state: OrphanState::DisconnectFired
            }
        ),
        "expected OrphanedInstall(DisconnectFired), got {err:?}"
    );
}
