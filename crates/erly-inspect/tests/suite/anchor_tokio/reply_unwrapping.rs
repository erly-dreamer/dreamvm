use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{atom_term, charlist, mock_rpc, ok_reply};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_beam::companion::COMPANION_PROTOCOL_VSN;
use erly_etf::{Term, TermDescription};
use erly_inspect::anchor::tokio::{
    AnchorTokioClientError, AsyncAnchorClient, ClosedReason, CompanionError, Status,
};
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

/// The three install-sequence replies for the companion-already-loaded
/// path; callers append their own subsequent replies.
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
    match err {
        AnchorTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erly_companion:ping_anchor");
            assert!(
                matches!(&*reason, Term::Atom(a) if a.as_str() == "nodedown"),
                "BadRpc must retain the supplied reason, got {reason:?}"
            );
        }
        other => panic!("expected BadRpc for ping, got {other:?}"),
    }
}

#[tokio::test]
async fn update_badrpc_variant() {
    let mut client = installed_client(vec![badrpc(atom_term("nodedown"))]).await;
    let err = client
        .update(vec![], TIMEOUT)
        .await
        .expect_err("expected BadRpc");
    match err {
        AnchorTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erly_companion:update_anchor");
            assert!(
                matches!(&*reason, Term::Atom(a) if a.as_str() == "nodedown"),
                "BadRpc must retain the supplied reason, got {reason:?}"
            );
        }
        other => panic!("expected BadRpc for update, got {other:?}"),
    }
}

#[tokio::test]
async fn cleanup_now_badrpc_variant() {
    let client = installed_client(vec![badrpc(atom_term("nodedown"))]).await;
    let err = client
        .cleanup_now(CLEANUP_TIMEOUT)
        .await
        .expect_err("expected BadRpc");
    match err {
        AnchorTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erly_companion:cleanup_anchor");
            assert!(
                matches!(&*reason, Term::Atom(a) if a.as_str() == "nodedown"),
                "BadRpc must retain the supplied reason, got {reason:?}"
            );
        }
        other => panic!("expected BadRpc for cleanup_now, got {other:?}"),
    }
}

#[tokio::test]
async fn dismiss_badrpc_variant() {
    let client = installed_client(vec![badrpc(atom_term("nodedown"))]).await;
    let err = client.dismiss(TIMEOUT).await.expect_err("expected BadRpc");
    match err {
        AnchorTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erly_companion:dismiss_anchor");
            assert!(
                matches!(&*reason, Term::Atom(a) if a.as_str() == "nodedown"),
                "BadRpc must retain the supplied reason, got {reason:?}"
            );
        }
        other => panic!("expected BadRpc for dismiss, got {other:?}"),
    }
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

    match err {
        AnchorTokioClientError::Companion(CompanionError::CompanionLoadFailed { reason }) => {
            assert!(
                matches!(&reason, Term::Atom(a) if a.as_str() == "bad_module"),
                "CompanionLoadFailed must retain the peer's reason, got {reason:?}"
            );
        }
        other => panic!("expected CompanionLoadFailed, got {other:?}"),
    }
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

    match err {
        AnchorTokioClientError::Companion(CompanionError::PeerOtpUnsupported { saw, range }) => {
            assert_eq!(saw, 999);
            let beams = erly_beam::companion::all();
            let expected = (
                beams.iter().map(|b| b.otp_major).min().unwrap_or(0),
                beams.iter().map(|b| b.otp_major).max().unwrap_or(0),
            );
            assert_eq!(
                range, expected,
                "PeerOtpUnsupported must carry the bundled companion matrix"
            );
        }
        other => panic!("expected PeerOtpUnsupported, got {other:?}"),
    }
}

#[tokio::test]
async fn ping_noproc_surfaces_companion_peer_error() {
    let mut client = installed_client(vec![error_tuple(atom_term("noproc"))]).await;
    let err = client.ping(TIMEOUT).await.expect_err("expected PeerError");
    let AnchorTokioClientError::Companion(CompanionError::PeerError { reason }) = err else {
        panic!("expected PeerError for ping");
    };
    assert!(
        matches!(reason, Term::Atom(ref a) if a.as_str() == "noproc"),
        "the PeerError must retain the noproc reason, got {reason:?}"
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
    let AnchorTokioClientError::Companion(CompanionError::PeerError { reason }) = err else {
        panic!("expected PeerError for dismiss");
    };
    assert!(
        matches!(reason, Term::Atom(ref a) if a.as_str() == "noproc"),
        "the PeerError must retain the noproc reason, got {reason:?}"
    );
}

/// `update` returns `{error, timeout}` -> `CompanionError::PeerError`.
///
/// `update_anchor` does not run the action list, so its timeout does
/// not scale with action count; `{error, timeout}` from the companion
/// surfaces as the generic `PeerError`, not `CleanupTimeoutStillRunning`.
/// Mirrors the blocking sibling at
/// `crates/erly-inspect/tests/suite/anchor/reply_unwrapping.rs::update_timeout_surfaces_peer_error`.
#[tokio::test]
async fn update_timeout_surfaces_peer_error() {
    let mut client = installed_client(vec![error_tuple(atom_term("timeout"))]).await;
    let err = client
        .update(vec![], TIMEOUT)
        .await
        .expect_err("expected PeerError");
    let AnchorTokioClientError::Companion(CompanionError::PeerError { reason }) = err else {
        panic!("expected PeerError for update");
    };
    assert!(
        matches!(reason, Term::Atom(ref a) if a.as_str() == "timeout"),
        "the PeerError must retain the companion's timeout reason, got {reason:?}"
    );
}

#[tokio::test]
async fn cleanup_now_timeout_still_running() {
    let client = installed_client(vec![error_tuple(atom_term("timeout"))]).await;
    let err = client
        .cleanup_now(CLEANUP_TIMEOUT)
        .await
        .expect_err("expected CleanupTimeoutStillRunning");
    let AnchorTokioClientError::Companion(CompanionError::CleanupTimeoutStillRunning { elapsed }) =
        err
    else {
        panic!("expected CleanupTimeoutStillRunning");
    };
    // The reply arrives from the mock immediately, so the measured
    // elapsed time is local round-trip overhead: strictly positive (the
    // round trip awaits the driver at least once), nowhere near the
    // 60 s budget, and not a constant zero.
    assert!(
        !elapsed.is_zero() && elapsed < Duration::from_secs(1),
        "the retained elapsed time must be the measured round trip, not a constant or the budget; got {elapsed:?}"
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
            assert!(
                matches!(&failures[0].action, Term::Atom(a) if a.as_str() == "stop_tracer"),
                "expected stop_tracer as the failing action"
            );
            assert!(
                matches!(&failures[0].reason, Term::Atom(a) if a.as_str() == "notsup"),
                "the failure entry must retain the peer's reason, got {:?}",
                failures[0].reason
            );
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
    let AnchorTokioClientError::UnexpectedReply { context, term } = err else {
        panic!("expected UnexpectedReply for ping");
    };
    assert_eq!(context, "erly_companion:ping_anchor");
    assert_eq!(
        term,
        TermDescription::Atom("wat".to_owned()),
        "the error must retain the received term"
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
    match err {
        AnchorTokioClientError::NodeDown {
            call,
            status,
            reason,
        } => {
            assert_eq!(call, "erlang:system_info(otp_release)");
            assert_eq!(
                *status,
                Status::Unknown,
                "the pending call must be recorded Unknown at closure"
            );
            assert!(
                matches!(reason, ClosedReason::ConnectionClosed),
                "a failing adapter resolves to ConnectionClosed, got {reason:?}"
            );
        }
        other => panic!(
            "expected NodeDown (drive loop converts adapter send errors to Closed), got {other:?}"
        ),
    }
}
