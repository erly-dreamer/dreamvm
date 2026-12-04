use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    atom_term, charlist, extract_alias, mock_rpc, ok_reply, proper_list,
};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_beam::companion::COMPANION_PROTOCOL_VSN;
use erly_dist::{AsyncAdapter, DistEvent, DistMessage, EnqueueError};
use erly_etf::Term;
use erly_inspect::anchor::tokio::{
    AnchorTokioClientError, AsyncAnchorClient, CleanupAction, ClosedReason, Status,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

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
        // A fifth reply is queued but intentionally left unconsumed: the
        // re-probe short-circuits before install_anchor is sent, so the
        // mock's reply queue never advances past the four entries above.
        ok_reply(Term::Pid(pid)),
    ];
    let (mut client, sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected CompanionNotLoaded");

    let AnchorTokioClientError::Companion(
        erly_inspect::anchor::tokio::CompanionError::CompanionNotLoaded { our_vsn },
    ) = err
    else {
        panic!("expected CompanionNotLoaded");
    };
    assert_eq!(
        our_vsn, COMPANION_PROTOCOL_VSN,
        "the error must carry this build's expected companion version"
    );
    // A failed install leaves the client without a tracked anchor.
    assert!(
        client.anchor_pid().is_none(),
        "a failed install must not record an anchor pid"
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

    let AnchorTokioClientError::Companion(
        erly_inspect::anchor::tokio::CompanionError::CompanionVsnMismatch { peer_vsn, our_vsn },
    ) = err
    else {
        panic!("expected CompanionVsnMismatch");
    };
    assert_eq!(peer_vsn, 0, "the error must report the peer's version");
    assert_eq!(
        our_vsn, COMPANION_PROTOCOL_VSN,
        "the error must report this build's expected version"
    );
    // Exactly 2 RPCs (system_info + version probe), and no load_binary.
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 2, "no load_binary on mismatch");
    let mfs: Vec<_> = messages.iter().map(extract_call_mf).collect();
    assert_eq!(mfs[0], ("erlang".into(), "system_info".into()));
    assert_eq!(mfs[1], ("erly_companion".into(), "version".into()));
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
    let AnchorTokioClientError::CleanupTimeoutTooShort {
        action_count,
        provided,
        minimum,
    } = err
    else {
        panic!("expected CleanupTimeoutTooShort");
    };
    // The rejection must report the tracked count, the supplied budget,
    // and the companion-derived floor: 3 actions -> 3 * 5s + 1s = 16s.
    assert_eq!(action_count, 3);
    assert_eq!(provided, Duration::from_secs(1));
    assert_eq!(minimum, Duration::from_secs(16));
    // No additional RPCs were sent.
    assert_eq!(sent.lock().unwrap().len(), sent_before);
}

// ---------------------------------------------------------------------------
// Dismiss
// ---------------------------------------------------------------------------

/// Happy path mock: install -> dismiss. The scripted `ok` reply surfaces
/// as a local dismissal success; the peer-side process exit is not
/// observed by this fixture.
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

/// Calling a lifecycle method before `install` panics with the
/// documented precondition message. Each entry names itself in the
/// panic, so each lifecycle entry gets its own assertion.
#[tokio::test]
#[should_panic(expected = "AsyncAnchorClient::ping called before install")]
async fn ping_before_install_panics() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut client: AsyncAnchorClient<MockAsyncAdapter> =
        AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    // Should panic: no install called yet.
    client.ping(TIMEOUT).await.ok();
}

#[tokio::test]
#[should_panic(expected = "AsyncAnchorClient::update called before install")]
async fn update_before_install_panics() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut client: AsyncAnchorClient<MockAsyncAdapter> =
        AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.update(vec![], TIMEOUT).await.ok();
}

#[tokio::test]
#[should_panic(expected = "AsyncAnchorClient::cleanup_now called before install")]
async fn cleanup_now_before_install_panics() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let client: AsyncAnchorClient<MockAsyncAdapter> =
        AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.cleanup_now(CLEANUP_TIMEOUT).await.ok();
}

#[tokio::test]
#[should_panic(expected = "AsyncAnchorClient::dismiss called before install")]
async fn dismiss_before_install_panics() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let client: AsyncAnchorClient<MockAsyncAdapter> =
        AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.dismiss(TIMEOUT).await.ok();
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
    match err {
        AnchorTokioClientError::NodeDown {
            call,
            status,
            reason,
        } => {
            assert_eq!(call, "erlang:system_info(otp_release)");
            assert_eq!(*status, Status::Unknown);
            assert!(
                matches!(reason, ClosedReason::ConnectionClosed),
                "a failing adapter resolves to ConnectionClosed, got {reason:?}"
            );
        }
        other => panic!(
            "adapter failure (via drive loop Closed path) should surface as NodeDown, got {other:?}"
        ),
    }
}

/// Adapter that delivers the scripted replies, then panics from `poll`
/// only once the `install_anchor` request has actually been sent. The
/// shared `panic_after_n_replies` mock panics on reply count, which can
/// fire before the client submits the third request, so that fixture's
/// orphan projection then covers a request that never reached the wire.
struct PanicAfterInstallSentAdapter {
    sent: Arc<Mutex<Vec<DistMessage>>>,
    pending_alias: Option<(Ref, Pid)>,
    replies: VecDeque<Term>,
    replies_delivered: usize,
    install_anchor_sent: bool,
}

#[derive(Debug)]
struct PanicAdapterError(&'static str);
impl std::fmt::Display for PanicAdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "panic-adapter: {}", self.0)
    }
}
impl std::error::Error for PanicAdapterError {}

/// Extract the `rex` request's `(module, function, args)` from a
/// recorded envelope.
fn extract_call_args(msg: &DistMessage) -> (String, String, Term) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 4);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (
        m.as_str().to_string(),
        f.as_str().to_string(),
        request[3].clone(),
    )
}

fn is_install_anchor_send(msg: &DistMessage) -> bool {
    let DistMessage::RegSend { message, .. } = msg else {
        return false;
    };
    let Term::Tuple(envelope) = message else {
        return false;
    };
    let Term::Tuple(request) = &envelope[2] else {
        return false;
    };
    request.len() >= 3
        && matches!(&request[1], Term::Atom(m) if m.as_str() == "erly_companion")
        && matches!(&request[2], Term::Atom(f) if f.as_str() == "install_anchor")
}

impl AsyncAdapter for PanicAfterInstallSentAdapter {
    type Error = PanicAdapterError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        if let Some(alias) = extract_alias(&msg) {
            self.pending_alias = Some(alias);
        }
        if is_install_anchor_send(&msg) {
            self.install_anchor_sent = true;
        }
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }

    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        if let Some(alias) = extract_alias(&msg) {
            self.pending_alias = Some(alias);
        }
        if is_install_anchor_send(&msg) {
            self.install_anchor_sent = true;
        }
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }

    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        Ok(0)
    }

    fn pending_write_bytes(&self) -> usize {
        0
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        if self.replies_delivered < self.replies.len() {
            // Do not consume a reply without a matching alias: a poll that
            // races the client's next send must keep the reply queued.
            let Some((alias, from)) = self.pending_alias.take() else {
                tokio::task::yield_now().await;
                return Ok(vec![]);
            };
            let reply = self.replies[self.replies_delivered].clone();
            self.replies_delivered += 1;
            let tag = Term::List {
                elements: vec![Term::Atom(Atom::known("alias"))],
                tail: Box::new(Term::Reference(alias.clone())),
            };
            return Ok(vec![DistEvent::Message(Box::new(DistMessage::AliasSend {
                from,
                alias,
                message: Term::Tuple(vec![tag, reply]),
                trace_token: None,
            }))]);
        }
        if !self.install_anchor_sent {
            // The client has not submitted the install_anchor request yet:
            // yield so the driver task can make progress, then re-check.
            tokio::task::yield_now().await;
            return Ok(vec![]);
        }
        panic!("mock poll panic after install_anchor submission");
    }

    fn negotiated_flags(&self) -> erly_dist::DFlags {
        erly_dist::DFlags::default()
    }
}

/// Mid-install driver panic surfaces as `DriverGone`, not an orphan claim.
///
/// Scenario: system_info + version replies arrive normally; before the
/// `install_anchor` reply can be polled, the underlying adapter's `poll()`
/// panics. The panic aborts the AsyncClient driver task, causing the install
/// RPC's reply oneshot to surface as `DriveError::DriverGone`.
///
/// `DriverGone` is deliberately NOT projected to `OrphanedInstall`: the
/// client cannot tell a driver that died before issuing the request from
/// one that died after, so claiming a spawned orphan would fabricate peer
/// state. The error propagates unchanged and the caller retries on a
/// fresh client.
#[tokio::test]
async fn install_driver_panic_mid_install_surfaces_driver_gone() {
    // The "already loaded" install path issues 3 RPCs:
    //   1. erlang:system_info(otp_release)
    //   2. erly_companion:version
    //   3. erly_companion:install_anchor
    // The adapter delivers the first two replies, then panics on the next
    // poll, but only after install_anchor has reached the wire, so the
    // orphan projection covers a request that was actually submitted.
    let sent = Arc::new(Mutex::new(Vec::new()));
    let adapter = PanicAfterInstallSentAdapter {
        sent: sent.clone(),
        pending_alias: None,
        replies: VecDeque::from(vec![
            charlist("27"),
            Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ]),
        replies_delivered: 0,
        install_anchor_sent: false,
    };
    let mut client = AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    let err = client
        .install(local_node, vec![], TIMEOUT)
        .await
        .expect_err("expected DriverGone");

    assert!(
        matches!(err, AnchorTokioClientError::DriverGone { .. }),
        "expected DriverGone from driver panic mid-install, got {err:?}"
    );

    // The install_anchor request was submitted before the panic: the
    // orphaned-disconnect projection covers a request that actually
    // reached the wire, not a fixture that never sent it.
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "system_info + version + install_anchor must all be submitted before the panic"
    );
    let mfs: Vec<_> = messages.iter().map(extract_call_mf).collect();
    assert_eq!(mfs[2], ("erly_companion".into(), "install_anchor".into()));
}

// ---------------------------------------------------------------------------
// Anchor pid
// ---------------------------------------------------------------------------

/// `anchor_pid()` is `None` before install, `Some` after. The `Some`
/// equality check lives in `install_skips_load_when_companion_already_loaded`,
/// which drives the same already-loaded fixture, action list, and timeout.
#[tokio::test]
async fn anchor_pid_is_none_before_install() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let client: AsyncAnchorClient<MockAsyncAdapter> =
        AsyncAnchorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert!(client.anchor_pid().is_none());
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
        ok_reply(Term::Pid(pid.clone())),
        // ping
        atom_term("pong"),
        // update
        atom_term("ok"),
        // cleanup_now
        atom_term("ok"),
    ];
    let (mut client, sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client
        .install(local_node, vec![CleanupAction::StopTracer], TIMEOUT)
        .await
        .unwrap();
    client.ping(TIMEOUT).await.unwrap();
    client.update(vec![], TIMEOUT).await.unwrap();
    client.cleanup_now(CLEANUP_TIMEOUT).await.unwrap();

    // The full lifecycle moved action ownership across the six verbs in
    // order: system_info, version, install_anchor, ping_anchor,
    // update_anchor, cleanup_anchor.
    let messages = sent.lock().unwrap();
    let expected = [
        ("erlang", "system_info"),
        ("erly_companion", "version"),
        ("erly_companion", "install_anchor"),
        ("erly_companion", "ping_anchor"),
        ("erly_companion", "update_anchor"),
        ("erly_companion", "cleanup_anchor"),
    ];
    assert_eq!(messages.len(), expected.len());
    for (msg, (m, f)) in messages.iter().zip(expected) {
        assert_eq!(extract_call_mf(msg), (m.to_string(), f.to_string()));
    }

    // The action lists and pid arguments travelled with the calls: the
    // install registered StopTracer under the local node atom, ping and
    // update addressed the anchor pid, update replaced the list with an
    // empty one (acknowledged, so the cleanup count drops to zero), and
    // cleanup addressed the same pid with that count.
    let install_args = [
        Term::Atom(Atom::known("erly@127.0.0.1")),
        proper_list(vec![Term::Atom(Atom::known("stop_tracer"))]),
    ];
    let update_args = [Term::Pid(pid.clone()), Term::Nil];
    let cleanup_args = [Term::Pid(pid.clone()), Term::Integer(0)];
    for (index, args) in [(2, &install_args), (4, &update_args), (5, &cleanup_args)] {
        let (m, f, got) = extract_call_args(&messages[index]);
        let want: Vec<Term> = args.to_vec();
        assert_eq!(
            got,
            proper_list(want),
            "{m}:{f} must carry the audited argument list"
        );
    }
    let (_, f, ping_args) = extract_call_args(&messages[3]);
    assert_eq!(f, "ping_anchor");
    assert_eq!(ping_args, proper_list(vec![Term::Pid(pid)]));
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
        ok_reply(Term::Pid(pid.clone())),
        atom_term("ok"), // dismiss
    ];
    let (mut client, sent) = build_with_replies(replies);
    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();

    client
        .install(local_node, vec![CleanupAction::StopTracer], TIMEOUT)
        .await
        .unwrap();
    client.dismiss(TIMEOUT).await.unwrap();

    // The dismissal addressed the anchor pid, and the install carried
    // the registered action list under the local node atom.
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 4);
    let (_, f, install_args) = extract_call_args(&messages[2]);
    assert_eq!(f, "install_anchor");
    assert_eq!(
        install_args,
        proper_list(vec![
            Term::Atom(Atom::known("erly@127.0.0.1")),
            proper_list(vec![Term::Atom(Atom::known("stop_tracer"))]),
        ])
    );
    let (_, f, dismiss_args) = extract_call_args(&messages[3]);
    assert_eq!(f, "dismiss_anchor");
    assert_eq!(dismiss_args, proper_list(vec![Term::Pid(pid)]));
}
