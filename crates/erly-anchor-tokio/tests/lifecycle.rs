//! Mock-adapter lifecycle tests for `erly-anchor-tokio`.
//!
//! Exercises the happy path (install -> ping -> update -> cleanup_now)
//! and the install -> dismiss path using
//! [`erly_otp_harness::mock_async::MockAsyncAdapter`].
//!
//! Install sequence (probe-first ordering, same as blocking sibling):
//!  1. `erlang:system_info(otp_release)` -> OTP major charlist
//!  2. `erly_companion:version/0` -> version integer OR
//!     `{badrpc, {'EXIT', {undef, _}}}` when companion not loaded
//!  3. If step 2 was `undef`:
//!     a. `code:load_binary(erly_companion, _, Bytes)` -> `{module, erly_companion}`
//!     b. `erly_companion:version/0` -> version integer (re-probe)
//!  4. `erly_companion:install_anchor/2` -> `{ok, AnchorPid}`

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use erly_anchor_tokio::{AnchorTokioClientError, AsyncAnchorClient, CleanupAction, OrphanState};
use erly_companion_beams::COMPANION_PROTOCOL_VSN;
use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{atom_term, charlist, mock_rpc, ok_reply};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_symbols::{Atom, NodeName, Pid};

const TIMEOUT: Duration = Duration::from_millis(500);
/// `cleanup_now` rejects timeouts shorter than the companion's
/// `reply_timeout_for(action_count)`; pass a generous value for happy-path
/// tests so the validation does not trip on the mock scripts.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_pid() -> Pid {
    Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1)
}

/// `{badrpc, {'EXIT', {undef, [...]}}}` -- companion not loaded.
fn badrpc_undef() -> Term {
    Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("undef"), Term::Nil]),
        ]),
    ])
}

/// Replies for the "companion not loaded" install path (5 exchanges).
fn install_replies(anchor_pid: Pid) -> Vec<Term> {
    vec![
        charlist("27"),
        badrpc_undef(),
        Term::Tuple(vec![atom_term("module"), atom_term("erly_companion")]),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(anchor_pid)),
    ]
}

/// Replies for the "companion already loaded" install path (3 exchanges).
fn install_already_loaded_replies(anchor_pid: Pid) -> Vec<Term> {
    vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(anchor_pid)),
    ]
}

fn build_with_replies(
    replies: Vec<Term>,
) -> (
    AsyncAnchorClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let client = AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (client, sent)
}

fn extract_call_mf(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is tuple");
    };
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

// ---------------------------------------------------------------------------
// Install
// ---------------------------------------------------------------------------

/// Happy path on the "companion not loaded" branch: install sends five
/// envelopes in the correct order.
#[tokio::test]
async fn install_sends_five_rpcs_when_companion_not_loaded() {
    let pid = make_pid();
    let (mut client, sent) = build_with_replies(install_replies(pid.clone()));
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client
        .install(local_node, vec![CleanupAction::StopTracer], TIMEOUT)
        .await
        .expect("install");

    assert_eq!(client.anchor_pid().expect("anchor_pid set"), &pid);

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 5, "expected 5 RPCs, got {}", messages.len());

    let mfs: Vec<_> = messages.iter().map(extract_call_mf).collect();
    assert_eq!(mfs[0], ("erlang".into(), "system_info".into()));
    assert_eq!(mfs[1], ("erly_companion".into(), "version".into()));
    assert_eq!(mfs[2], ("code".into(), "load_binary".into()));
    assert_eq!(mfs[3], ("erly_companion".into(), "version".into()));
    assert_eq!(mfs[4], ("erly_companion".into(), "install_anchor".into()));
}

/// Post-load re-probe still returns `{badrpc, undef}`: surfaces as
/// `CompanionNotLoaded`.
///
/// Scenario: the initial version probe says "not loaded", the bundled
/// companion .beam is sent via `code:load_binary` (which succeeds), but the
/// follow-up version probe ALSO comes back as `{badrpc, {'EXIT', {undef, _}}}`.
/// The async client treats the second `NotLoaded` outcome as a typed
/// `CompanionNotLoaded` error -- distinct from `CompanionVsnMismatch`, which
/// fires only when the peer reports a concrete (wrong) version integer.
/// Mirrors the blocking sibling's behaviour.
#[tokio::test]
async fn install_post_load_reprobe_undef_surfaces_companion_not_loaded() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),                                                      // otp_release
        badrpc_undef(), // initial version probe
        Term::Tuple(vec![atom_term("module"), atom_term("erly_companion")]), // load_binary
        badrpc_undef(), // post-load re-probe
        // install_anchor reply is intentionally absent: the re-probe should
        // short-circuit before install_anchor is sent.
        ok_reply(Term::Pid(pid)),
    ];
    let (mut client, sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected CompanionNotLoaded");

    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(
                erly_anchor_tokio::CompanionError::CompanionNotLoaded { .. }
            )
        ),
        "expected CompanionNotLoaded, got {err:?}"
    );

    // Only 4 RPCs: system_info + version probe + load_binary + re-probe.
    // install_anchor must NOT have been sent.
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "install_anchor should not be sent when re-probe still says undef"
    );
    let mfs: Vec<_> = messages.iter().map(extract_call_mf).collect();
    assert_eq!(mfs[0], ("erlang".into(), "system_info".into()));
    assert_eq!(mfs[1], ("erly_companion".into(), "version".into()));
    assert_eq!(mfs[2], ("code".into(), "load_binary".into()));
    assert_eq!(mfs[3], ("erly_companion".into(), "version".into()));
}

/// "companion already loaded" branch: install skips load_binary (3 RPCs).
#[tokio::test]
async fn install_skips_load_when_companion_already_loaded() {
    let pid = make_pid();
    let (mut client, sent) = build_with_replies(install_already_loaded_replies(pid.clone()));
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect("install");

    assert_eq!(client.anchor_pid().expect("anchor_pid set"), &pid);
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 RPCs (no load), got {}",
        messages.len()
    );

    let mfs: Vec<_> = messages.iter().map(extract_call_mf).collect();
    assert_eq!(mfs[0], ("erlang".into(), "system_info".into()));
    assert_eq!(mfs[1], ("erly_companion".into(), "version".into()));
    assert_eq!(mfs[2], ("erly_companion".into(), "install_anchor".into()));
}

/// Version mismatch on the initial probe: install returns
/// `Companion(CompanionVsnMismatch)` WITHOUT sending a `load_binary`.
#[tokio::test]
async fn install_version_mismatch_surfaces_companion_error() {
    // Companion already loaded but at an older (wrong) version.
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(0u8), // version 0 < MIN_COMPANION_VERSION
    ];
    let (mut client, sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected mismatch error");

    assert!(
        matches!(
            err,
            AnchorTokioClientError::Companion(
                erly_anchor_tokio::CompanionError::CompanionVsnMismatch { .. }
            )
        ),
        "expected CompanionVsnMismatch, got {err:?}"
    );
    // Only 2 RPCs: system_info + version probe. No load_binary.
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 2, "no load_binary on mismatch");
}

// ---------------------------------------------------------------------------
// Ping
// ---------------------------------------------------------------------------

/// Happy path: install -> ping round-trip.
#[tokio::test]
async fn ping_after_install() {
    let pid = make_pid();
    let mut replies = install_already_loaded_replies(pid);
    replies.push(atom_term("pong")); // ping reply
    let (mut client, _sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client.install(local_node, vec![], TIMEOUT).await.unwrap();
    client.ping(TIMEOUT).await.expect("ping");
}

// ---------------------------------------------------------------------------
// Update
// ---------------------------------------------------------------------------

/// Happy path: install -> update with new action list.
#[tokio::test]
async fn update_after_install() {
    let pid = make_pid();
    let mut replies = install_already_loaded_replies(pid);
    replies.push(atom_term("ok")); // update reply
    let (mut client, _sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client.install(local_node, vec![], TIMEOUT).await.unwrap();
    client
        .update(vec![CleanupAction::StopTracer], TIMEOUT)
        .await
        .expect("update");
}

// ---------------------------------------------------------------------------
// Cleanup now
// ---------------------------------------------------------------------------

/// Happy path: install -> cleanup_now.
#[tokio::test]
async fn cleanup_now_after_install() {
    let pid = make_pid();
    let mut replies = install_already_loaded_replies(pid);
    replies.push(atom_term("ok")); // cleanup_now reply
    let (mut client, _sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client.install(local_node, vec![], TIMEOUT).await.unwrap();
    client
        .cleanup_now(CLEANUP_TIMEOUT)
        .await
        .expect("cleanup_now");
}

/// `cleanup_now` with timeout shorter than minimum is rejected before
/// any RPC is sent.
#[tokio::test]
async fn cleanup_now_short_timeout_is_rejected() {
    let pid = make_pid();
    // 3 actions -> minimum is 3*5s + 1s = 16s
    let mut replies = install_already_loaded_replies(pid);
    replies.push(atom_term("ok"));
    let (mut client, sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let actions = vec![
        CleanupAction::StopTracer,
        CleanupAction::StopTracer,
        CleanupAction::StopTracer,
    ];
    client.install(local_node, actions, TIMEOUT).await.unwrap();

    let sent_before = sent.lock().unwrap().len();
    let err = client
        .cleanup_now(Duration::from_secs(1))
        .await
        .expect_err("expected CleanupTimeoutTooShort");
    assert!(
        matches!(err, AnchorTokioClientError::CleanupTimeoutTooShort { .. }),
        "expected CleanupTimeoutTooShort, got {err:?}"
    );
    // No additional RPCs were sent.
    assert_eq!(sent.lock().unwrap().len(), sent_before);
}

// ---------------------------------------------------------------------------
// Dismiss
// ---------------------------------------------------------------------------

/// Happy path: install -> dismiss (anchor exits without running actions).
#[tokio::test]
async fn dismiss_after_install() {
    let pid = make_pid();
    let mut replies = install_already_loaded_replies(pid);
    replies.push(atom_term("ok")); // dismiss reply
    let (mut client, _sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client.install(local_node, vec![], TIMEOUT).await.unwrap();
    client.dismiss(TIMEOUT).await.expect("dismiss");
}

// ---------------------------------------------------------------------------
// Lifecycle-before-install panic
// ---------------------------------------------------------------------------

/// Calling `ping` before `install` panics with the documented precondition
/// message. All lifecycle methods (`ping`, `update`, `cleanup_now`, `dismiss`)
/// go through the same `require_anchor_pid` helper, so this test covers the
/// shared path.
#[tokio::test]
#[should_panic(expected = "AsyncAnchorClient::ping called before install")]
async fn ping_before_install_panics() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut client: AsyncAnchorClient<MockAsyncAdapter> =
        AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    // Should panic: no install called yet.
    client.ping(TIMEOUT).await.ok();
}

// ---------------------------------------------------------------------------
// Orphan semantics
// ---------------------------------------------------------------------------

/// Adapter errors in the async path surface as `NodeDown`, NOT as `Adapter`.
///
/// The `AsyncClient` drive loop converts adapter send/poll errors to
/// `Closed` events internally; pending callers wake with
/// `CallOutcome::Closed(reason)`, which maps to `NodeDown`. There is no
/// separate `Adapter` path from `run_rpc_with_timeout` -- adapter failures
/// and "the dist channel went down" are unified in the async driver.
///
/// As a result, an adapter error on the very first install RPC
/// (`system_info(otp_release)`, step 1) surfaces as `NodeDown`, NOT as
/// `Adapter`. This is correct semantics: the channel is gone; there is
/// nothing to orphan (step 1 is pre-install-anchor).
#[tokio::test]
async fn install_adapter_error_surfaces_as_node_down_not_adapter() {
    // failing() mode: every send returns an adapter error immediately.
    // The drive loop converts this to Closed -> NodeDown.
    let (adapter, _sent) = MockAsyncAdapter::failing();
    let mut client = AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected error");

    // In the async tier, adapter errors ARE NodeDown -- the drive loop
    // unifies them. This is documented in error.rs AnchorTokioClientError::Adapter
    // and in the install() mid-install-zone comment in client.rs.
    assert!(
        matches!(err, AnchorTokioClientError::NodeDown { .. }),
        "adapter failure (via drive loop Closed path) should surface as NodeDown, got {err:?}"
    );
}

/// Mid-install driver panic surfaces as `OrphanedInstall { DisconnectFired }`.
///
/// Scenario: system_info + version replies arrive normally; before the
/// `install_anchor` reply can be polled, the underlying adapter's `poll()`
/// panics. The panic aborts the AsyncClient driver task, causing the install
/// RPC's reply oneshot to surface as `DriveError::DriverGone` -- which the
/// anchor-tokio install mid-zone projects to
/// `OrphanedInstall { DisconnectFired }` alongside the `NodeDown` path. This
/// covers the `DriverGone` arm of that projection (see `install` in
/// client.rs), parallel to `install_node_down_mid_install_is_orphaned_disconnect_fired`
/// for the `NodeDown` arm.
#[tokio::test]
async fn install_driver_gone_mid_install_is_orphaned_disconnect_fired() {
    // The "already loaded" install path issues 3 RPCs:
    //   1. erlang:system_info(otp_release)
    //   2. erly_companion:version
    //   3. erly_companion:install_anchor
    // panic_after_n_replies(2, _) delivers the first two replies, then the
    // next poll() (which would deliver the install_anchor reply) panics.
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
    ];
    let (adapter, _sent) = MockAsyncAdapter::panic_after_n_replies(2, replies);
    let mut client = AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected OrphanedInstall");

    assert!(
        matches!(
            err,
            AnchorTokioClientError::OrphanedInstall {
                last_known_state: OrphanState::DisconnectFired
            }
        ),
        "expected OrphanedInstall(DisconnectFired) from DriverGone-mid-install, got {err:?}"
    );
}

/// Mid-install NodeDown surfaces as `OrphanedInstall { DisconnectFired }`.
///
/// Scenario: system_info + version replies arrive, load is skipped, but the
/// connection drops before the `install_anchor` reply arrives.
#[tokio::test]
async fn install_node_down_mid_install_is_orphaned_disconnect_fired() {
    // Replies: system_info ok, version ok (already loaded), then close.
    // `replies_then_drop` serves N replies then emits Closed.
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
    ];
    let (adapter, _sent) = MockAsyncAdapter::replies_then_drop(replies);
    let mut client = AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected OrphanedInstall");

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

// ---------------------------------------------------------------------------
// Anchor pid
// ---------------------------------------------------------------------------

/// `anchor_pid()` is `None` before install, `Some` after.
#[tokio::test]
async fn anchor_pid_is_none_before_install() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let client: AsyncAnchorClient<MockAsyncAdapter> =
        AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert!(client.anchor_pid().is_none());
}

/// `anchor_pid()` returns the pid stored after a successful install.
#[tokio::test]
async fn anchor_pid_matches_install_reply() {
    let pid = make_pid();
    let (mut client, _sent) = build_with_replies(install_already_loaded_replies(pid.clone()));
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client.install(local_node, vec![], TIMEOUT).await.unwrap();
    assert_eq!(client.anchor_pid().expect("some after install"), &pid);
}

// ---------------------------------------------------------------------------
// Full happy path: install -> ping -> update -> cleanup_now
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_happy_path_install_ping_update_cleanup_now() {
    let pid = make_pid();
    let replies = vec![
        // install (already loaded)
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid)),
        // ping
        atom_term("pong"),
        // update
        atom_term("ok"),
        // cleanup_now
        atom_term("ok"),
    ];
    let (mut client, _sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client
        .install(local_node, vec![CleanupAction::StopTracer], TIMEOUT)
        .await
        .unwrap();
    client.ping(TIMEOUT).await.unwrap();
    client.update(vec![], TIMEOUT).await.unwrap();
    client.cleanup_now(CLEANUP_TIMEOUT).await.unwrap();
}

// ---------------------------------------------------------------------------
// Full happy path: install -> dismiss
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_happy_path_install_dismiss() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid)),
        atom_term("ok"), // dismiss
    ];
    let (mut client, _sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client
        .install(local_node, vec![CleanupAction::StopTracer], TIMEOUT)
        .await
        .unwrap();
    client.dismiss(TIMEOUT).await.unwrap();
}
