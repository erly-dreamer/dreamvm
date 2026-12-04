use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, MockError, MockWaker, atom_term, charlist, mock_rpc, ok_reply,
};
use erly_dist::{Adapter, DistEvent, DistMessage};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

use erly_beam::companion::COMPANION_PROTOCOL_VSN;
use erly_inspect::anchor::{
    Anchor, AnchorError, CleanupAction, CompanionError, OrphanState, min_cleanup_timeout,
};

const TIMEOUT: Duration = Duration::from_millis(100);
/// `cleanup_now` rejects timeouts shorter than `min_cleanup_timeout`; for
/// reply-decode tests that script the companion's reply via MockAdapter,
/// the wall-clock receive returns immediately, so a generous nominal
/// timeout is fine and keeps the validation from tripping.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(60);

fn make_pid() -> Pid {
    Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1)
}

fn local_node() -> NodeName {
    NodeName::parse("erly@127.0.0.1").unwrap()
}

fn count_sent(sent: &Arc<Mutex<Vec<DistMessage>>>) -> usize {
    sent.lock().unwrap().len()
}

/// `{badrpc, {'EXIT', {undef, _}}}` -- the wire shape OTP's
/// `rpc:call/4` produces for a call to an undefined module. Drives
/// the probe-first install path's "companion not loaded" branch.
fn badrpc_undef() -> Term {
    Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("undef"), Term::Nil]),
        ]),
    ])
}

// ---------------------------------------------------------------------------
// Pre-install failures
// ---------------------------------------------------------------------------

/// Version probe below MIN_COMPANION_VERSION surfaces as CompanionVsnMismatch.
///
/// Per F-0006 (probe-first ordering): the version probe runs BEFORE
/// `code:load_binary/3`, so a peer with an older companion already
/// loaded surfaces a typed mismatch without the load RPC firing.
/// Two envelopes total (system_info + version).
#[test]
fn version_too_low_surfaces_version_mismatch_no_install_rpc() {
    let replies = vec![
        // system_info -> OTP 27
        charlist("27"),
        // version/0 -> version 0 (below MIN_COMPANION_VERSION)
        Term::SmallInteger(0),
    ];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);

    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(
                CompanionError::CompanionVsnMismatch {
                    peer_vsn: 0,
                    our_vsn,
                }
            )) if our_vsn == COMPANION_PROTOCOL_VSN
        ),
        "expected CompanionVsnMismatch"
    );

    // Only 2 RPCs sent (system_info + version probe); load_binary and
    // install_anchor are NOT sent because the probe runs first and the
    // mismatch short-circuits.
    assert_eq!(
        count_sent(&sent),
        2,
        "load_binary / install_anchor must NOT be sent when first version probe fails"
    );
}

/// Post-load re-probe still returns `{badrpc, {'EXIT', {undef, _}}}`:
/// surfaces as `CompanionNotLoaded`.
///
/// Scenario: the initial version probe returns `{badrpc, {'EXIT',
/// {undef, _}}}` (companion not loaded), the bundled companion .beam is
/// sent via `code:load_binary/3` and the peer reports
/// `{module, erly_companion}`, but the follow-up version probe ALSO
/// returns the `undef` shape. The blocking install path treats the second
/// `NotLoaded` outcome as a typed `CompanionNotLoaded` error -- distinct
/// from `CompanionVsnMismatch`, which fires only when the peer reports a
/// concrete (wrong) version integer. `install_anchor` must NOT be sent.
#[test]
fn post_load_reprobe_undef_surfaces_companion_not_loaded() {
    let replies = vec![
        // system_info -> OTP 27
        charlist("27"),
        // initial version probe -> not loaded
        badrpc_undef(),
        // load_binary -> {module, erly_companion}
        Term::Tuple(vec![atom_term("module"), atom_term("erly_companion")]),
        // post-load version probe -> still not loaded
        badrpc_undef(),
    ];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);

    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(
                CompanionError::CompanionNotLoaded { our_vsn }
            )) if our_vsn == COMPANION_PROTOCOL_VSN
        ),
        "expected CompanionNotLoaded"
    );

    // 4 RPCs sent: system_info + version probe + load_binary + re-probe.
    // install_anchor must NOT have been sent because the re-probe
    // short-circuits the install.
    assert_eq!(
        count_sent(&sent),
        4,
        "install_anchor must NOT be sent when post-load re-probe still says undef"
    );
}

/// F-0006 (probe-first): when the FIRST `erly_companion:version/0`
/// probe returns a too-low integer, `Anchor::install` must NOT send the
/// `code:load_binary/3` RPC. This pins the "wrong-version peer's
/// existing companion stays untouched" contract.
#[test]
fn version_mismatch_on_first_probe_does_not_load_binary() {
    let replies = vec![
        charlist("27"),
        // version probe returns a wrong-but-valid integer (no badrpc,
        // so the not-loaded branch does NOT fire)
        Term::SmallInteger(0),
    ];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);

    // The named mismatch fired and its probe occurred: without these
    // premises an empty sent collection would satisfy the negative
    // predicate below vacuously.
    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(
                CompanionError::CompanionVsnMismatch {
                    peer_vsn: 0,
                    our_vsn,
                }
            )) if our_vsn == COMPANION_PROTOCOL_VSN
        ),
        "expected CompanionVsnMismatch from the first probe"
    );
    {
        let messages = sent.lock().unwrap();
        assert_eq!(
            messages.len(),
            2,
            "the mismatch probe requires system_info + version to have been sent"
        );
    }

    let messages = sent.lock().unwrap();
    assert!(
        messages.iter().all(|msg| {
            if let DistMessage::RegSend { message, .. } = msg
                && let Term::Tuple(envelope) = message
                && envelope.len() == 3
                && let Term::Tuple(request) = &envelope[2]
                && request.len() >= 3
                && let Term::Atom(m) = &request[1]
                && let Term::Atom(f) = &request[2]
            {
                !(m.as_str() == "code" && f.as_str() == "load_binary")
            } else {
                true
            }
        }),
        "code:load_binary must not be sent when first version probe surfaces mismatch"
    );
}

/// OTP major outside bundled range surfaces as PeerOtpUnsupported; only
/// one envelope (system_info) is sent.
#[test]
fn unsupported_otp_major_surfaces_peer_otp_unsupported() {
    let replies = vec![
        // system_info -> OTP 99 (not in the bundled matrix)
        charlist("99"),
    ];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);

    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(CompanionError::PeerOtpUnsupported {
                saw: 99,
                ..
            }))
        ),
        "expected PeerOtpUnsupported"
    );
    assert_eq!(count_sent(&sent), 1, "only system_info sent");
}

/// `code:load_binary` returns `{error, Reason}` -> CompanionLoadFailed.
///
/// Per F-0006: the load runs only when the initial version probe
/// returns `{badrpc, {'EXIT', {undef, _}}}` (companion not loaded).
#[test]
fn load_binary_error_surfaces_companion_load_failed() {
    let replies = vec![
        charlist("27"),
        // first probe -> companion not loaded, triggers the load branch
        badrpc_undef(),
        Term::Tuple(vec![atom_term("error"), atom_term("badfile")]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    match result {
        Err(AnchorError::Companion(CompanionError::CompanionLoadFailed { reason })) => {
            assert!(
                matches!(&reason, Term::Atom(a) if a.as_str() == "badfile"),
                "CompanionLoadFailed must retain the peer's reason, got {reason:?}"
            );
        }
        Err(other) => panic!("expected CompanionLoadFailed, got {other:?}"),
        Ok(_) => panic!("expected Err, got Ok"),
    }
}

/// install_anchor returns `{error, Reason}` -> CompanionError::PeerError.
#[test]
fn install_with_peer_error_reply_surfaces_peer_error() {
    let replies = vec![
        charlist("27"),
        // probe returns version directly (companion already loaded)
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // install_anchor -> {error, noproc}
        Term::Tuple(vec![atom_term("error"), atom_term("noproc")]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    match result {
        Err(AnchorError::Companion(CompanionError::PeerError { reason })) => {
            assert!(
                matches!(&reason, Term::Atom(a) if a.as_str() == "noproc"),
                "PeerError must retain the peer's reason, got {reason:?}"
            );
        }
        Err(other) => panic!("expected PeerError, got {other:?}"),
        Ok(_) => panic!("expected Err, got Ok"),
    }
}

/// Unexpected reply shape surfaces as AnchorError::UnexpectedReply.
#[test]
fn unexpected_reply_from_install_anchor_surfaces_unexpected_reply() {
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // unexpected: an atom instead of {ok, Pid} or {error, _}
        atom_term("wat"),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    match result {
        Err(AnchorError::UnexpectedReply { context, term }) => {
            assert_eq!(
                context, "erly_companion:install_anchor",
                "UnexpectedReply must carry the call context"
            );
            assert_eq!(
                term,
                erly_etf::TermDescription::Atom("wat".to_owned()),
                "UnexpectedReply must describe the received term"
            );
        }
        Err(other) => panic!("expected UnexpectedReply, got {other:?}"),
        Ok(_) => panic!("expected Err, got Ok"),
    }
}

// ---------------------------------------------------------------------------
// Mid-install failures (OrphanedInstall)
// ---------------------------------------------------------------------------

/// `MockAdapter::replies_then_drop`: replies normally for the first 2
/// install RPCs (system_info, version), then on the 3rd send
/// (install_anchor) drops the reply and the next poll emits `Closed`.
/// This fixture asserts the local classification only: the observed
/// disconnect maps to `OrphanedInstall::DisconnectFired` and the mock
/// recorded three envelopes (no transport write is observed). Whether
/// the peer accepted the request, spawned the anchor process, or ran
/// cleanup is not observed here.
///
/// Uses the "companion already loaded" install branch so install fires
/// only 3 RPCs.
#[test]
fn mid_install_disconnect_surfaces_orphaned_install_disconnect_fired() {
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // No 3rd reply -- the adapter drops the channel after the 3rd
        // send (install_anchor) and the next poll emits Closed.
    ];
    let (adapter, sent) = MockAdapter::replies_then_drop(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    assert!(
        matches!(
            result.as_ref().err(),
            Some(AnchorError::OrphanedInstall {
                last_known_state: OrphanState::DisconnectFired,
                ..
            })
        ),
        "expected OrphanedInstall::DisconnectFired",
    );
    assert_eq!(
        count_sent(&sent),
        3,
        "the mock must record all three install envelopes before the close"
    );
}

/// No reply and no close -> timeout -> OrphanedInstall with Unknown state.
/// We test this by giving only 2 replies (system_info, version) and
/// letting the 3rd RPC (install_anchor) time out.
#[test]
fn mid_install_timeout_surfaces_orphaned_install_unknown() {
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // No reply for install_anchor -> timeout fires
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    assert!(
        matches!(
            result,
            Err(AnchorError::OrphanedInstall {
                last_known_state: OrphanState::Unknown,
                ..
            })
        ),
        "expected OrphanedInstall::Unknown when install_anchor reply is withheld"
    );
}

// ---------------------------------------------------------------------------
// Companion-side error variants
// ---------------------------------------------------------------------------

/// install_anchor with `{error, {bad_action, Action}}` surfaces as
/// `CompanionError::InvalidAction` and preserves the offending action
/// term verbatim.
///
/// Pre-fix `InvalidAction` carried only a `&'static str`; the offending
/// action term from `{bad_action, Action}` was discarded. A consumer
/// with multiple registered actions had no way to identify which one
/// was rejected.
#[test]
fn install_bad_action_reply_surfaces_invalid_action_with_offending_term() {
    // Use a distinctive atom so we can assert it lands in offending_action.
    let offending_atom = atom_term("unknown_variant");
    let bad_action_reason = Term::Tuple(vec![atom_term("bad_action"), offending_atom.clone()]);
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        Term::Tuple(vec![atom_term("error"), bad_action_reason]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    match result {
        Err(AnchorError::Companion(CompanionError::InvalidAction {
            offending_action, ..
        })) => {
            assert_eq!(
                *offending_action, offending_atom,
                "offending_action must carry the exact term from {{bad_action, Action}}"
            );
        }
        Err(other) => panic!("expected InvalidAction, got {other:?}"),
        Ok(_) => panic!("expected Err, got Ok"),
    }
}

// ---------------------------------------------------------------------------
// Post-install method errors
// ---------------------------------------------------------------------------

/// ping returns `{error, noproc}` -> CompanionError::PeerError.
#[test]
fn ping_noproc_surfaces_peer_error() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // ping -> {error, noproc}
        Term::Tuple(vec![atom_term("error"), atom_term("noproc")]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let mut anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT).expect("install");

    let result = anchor.ping(TIMEOUT);
    match result {
        Err(AnchorError::Companion(CompanionError::PeerError { reason })) => {
            assert!(
                matches!(&reason, Term::Atom(a) if a.as_str() == "noproc"),
                "PeerError must retain the peer's noproc cause, got {reason:?}"
            );
        }
        other => panic!("expected PeerError from ping noproc, got {other:?}"),
    }
}

/// update returns `{error, timeout}` -> CompanionError::PeerError.
/// (`update_anchor` does not run the action list, so its timeout does
/// not scale with action count; `{error, timeout}` from the
/// companion surfaces as the generic `PeerError`, not
/// `CleanupTimeoutStillRunning`.)
#[test]
fn update_timeout_surfaces_peer_error() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid)),
        Term::Tuple(vec![atom_term("error"), atom_term("timeout")]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let mut anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT).expect("install");

    let result = anchor.update(vec![], TIMEOUT);
    match result {
        Err(AnchorError::Companion(CompanionError::PeerError { reason })) => {
            assert!(
                matches!(&reason, Term::Atom(a) if a.as_str() == "timeout"),
                "PeerError must retain the peer's timeout cause, got {reason:?}"
            );
        }
        other => panic!("expected PeerError from update timeout, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// cleanup_now typed error variants
// ---------------------------------------------------------------------------

/// `cleanup_now` when the companion replies `{error, timeout}` surfaces as
/// `CompanionError::CleanupTimeoutStillRunning`. The timeout is terminal
/// for the result: the cleanup is one-shot and the anchor exits when it
/// finishes, so a retry would surface `noproc`. The anchor pid saved
/// before the call plus `ping_anchor/1` over a usable connection is the
/// liveness observation (see the error's recovery guidance).
#[test]
fn cleanup_now_timeout_surfaces_still_running() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid)),
        // cleanup_anchor -> {error, timeout}
        Term::Tuple(vec![atom_term("error"), atom_term("timeout")]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT).expect("install");

    let result = anchor.cleanup_now(CLEANUP_TIMEOUT);
    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(
                CompanionError::CleanupTimeoutStillRunning { .. }
            ))
        ),
        "expected CleanupTimeoutStillRunning from cleanup_now timeout reply"
    );
}

/// `cleanup_now` when the companion replies
/// `{error, {action_failures, [...]}}` surfaces as
/// `CompanionError::CleanupFailed`. The peer has completed the run but
/// one or more actions raised exceptions; the caller should escalate.
#[test]
fn cleanup_now_action_failures_surfaces_cleanup_failed() {
    let pid = make_pid();
    // Simulate one action failure: stop_tracer raised 'notsup'.
    let failure = Term::Tuple(vec![atom_term("stop_tracer"), atom_term("notsup")]);
    let failures_list = Term::List {
        elements: vec![failure],
        tail: Box::new(Term::Nil),
    };
    let failures_reason = Term::Tuple(vec![atom_term("action_failures"), failures_list]);
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid)),
        // cleanup_anchor -> {error, {action_failures, [{stop_tracer, notsup}]}}
        Term::Tuple(vec![atom_term("error"), failures_reason]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    // Install with one action so action_count = 1.
    let anchor = Anchor::install(
        &mut rpc,
        &mut adapter,
        local_node(),
        vec![CleanupAction::StopTracer],
        TIMEOUT,
    )
    .expect("install");

    let result = anchor.cleanup_now(CLEANUP_TIMEOUT);
    match result.unwrap_err() {
        AnchorError::Companion(CompanionError::CleanupFailed { failures }) => {
            assert_eq!(failures.len(), 1, "expected one failure entry");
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
// RPC timeout surfaces as AnchorError::Timeout
// ---------------------------------------------------------------------------

/// When the caller-side deadline expires (no reply arrives) the error
/// must be `AnchorError::Timeout`, NOT `AnchorError::Rpc(Status::Pending)`.
///
/// Pre-fix: `drive_pending` mapped `DriveError::Timeout` to
/// `Rpc(Status::Pending)`, which told consumers the entry was still
/// in-flight. `Rpc::cancel` runs before the error returns, so the
/// pending entry is gone (Status::Unknown on a follow-up poll);
/// `Timeout { call }` is the correct shape, and it carries the call label
/// so consumers can tell which RPC expired.
#[test]
fn rpc_timeout_on_ping_surfaces_anchor_error_timeout() {
    let pid = make_pid();
    // Install succeeds (3 replies); no reply scripted for ping so drive
    // exhausts its budget and returns DriveError::Timeout.
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // No ping reply.
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let mut anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT).expect("install");

    let result = anchor.ping(TIMEOUT);
    match result.unwrap_err() {
        AnchorError::Timeout { call } => {
            assert_eq!(
                call, "erly_companion:ping_anchor",
                "Timeout must carry the call label"
            );
        }
        other => panic!("expected AnchorError::Timeout, got {other:?}"),
    }
    // Rpc::cancel runs before the Timeout error returns: the pending
    // entry and its alias-index entry are retired, not left awaiting.
    drop(anchor);
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "timeout must retire the pending correlation"
    );
}

/// Same discipline for `update`: a withheld reply must surface as
/// `AnchorError::Timeout { call: "erly_companion:update_anchor" }`.
#[test]
fn rpc_timeout_on_update_surfaces_anchor_error_timeout() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // No update reply.
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let mut anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT).expect("install");

    let result = anchor.update(vec![], TIMEOUT);
    match result.unwrap_err() {
        AnchorError::Timeout { call } => {
            assert_eq!(call, "erly_companion:update_anchor");
        }
        other => panic!("expected AnchorError::Timeout, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// cleanup_now timeout-validation
// ---------------------------------------------------------------------------

/// `cleanup_now` with a timeout shorter than `min_cleanup_timeout` for the
/// registered action count surfaces `CleanupTimeoutTooShort` WITHOUT
/// invoking the adapter. The MockAdapter is supplied with only the three
/// install replies; if the validation failed to short-circuit, the adapter
/// would attempt to dispatch the cleanup RPC and the test would observe a
/// fourth send.
#[test]
fn cleanup_now_with_too_short_timeout_rejects_without_adapter_call() {
    let pid = make_pid();
    // Only install replies (companion already loaded path) -- no reply
    // scripted for cleanup, since the RPC must not be sent.
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid)),
    ];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let action_count = 2;
    let actions = vec![CleanupAction::StopTracer, CleanupAction::StopTracer];
    let anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), actions, TIMEOUT).expect("install");

    // 1ms is well below min_cleanup_timeout(2) == 11s.
    let provided = Duration::from_millis(1);
    let result = anchor.cleanup_now(provided);
    match result.unwrap_err() {
        AnchorError::CleanupTimeoutTooShort {
            action_count: got_count,
            provided: got_provided,
            minimum,
        } => {
            assert_eq!(got_count, action_count);
            assert_eq!(got_provided, provided);
            // Independent of the helper the client validates against: the
            // companion's floor for 2 actions is 2 * 5s + 1s.
            assert_eq!(
                minimum,
                Duration::from_secs(11),
                "the reported minimum must be the companion-derived floor"
            );
        }
        other => panic!("expected CleanupTimeoutTooShort, got {other:?}"),
    }

    // Only the three install envelopes were sent (companion already
    // loaded path); cleanup_anchor must NOT have been dispatched.
    assert_eq!(
        count_sent(&sent),
        3,
        "cleanup_now must short-circuit on too-short timeout"
    );
}

/// A timeout exactly at the companion's floor sits on the acceptance
/// boundary: only `timeout < minimum` rejects, so `cleanup_now` at
/// exactly `min_cleanup_timeout(action_count)` must dispatch the RPC
/// and complete on the scripted `ok` reply. The expected floor is
/// stated inline (1 action -> 1 * 5s + 1s) rather than taken from the
/// helper, so this test independently pins the boundary.
#[test]
fn cleanup_now_at_the_exact_minimum_is_accepted() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid)),
        atom_term("ok"), // cleanup_anchor reply
    ];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let actions = vec![CleanupAction::StopTracer];
    let anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), actions, TIMEOUT).expect("install");

    let minimum = Duration::from_secs(6); // 1 * 5s + 1s
    anchor
        .cleanup_now(minimum)
        .expect("a timeout exactly at the minimum is accepted");
    assert_eq!(count_sent(&sent), 4, "the cleanup RPC must be dispatched");
}

// ---------------------------------------------------------------------------
// AnchorError::SpawnNotNegotiated routing
// ---------------------------------------------------------------------------

/// `From<SpawnNotNegotiated> for AnchorError<E>` routes onto the
/// `SpawnNotNegotiated` variant. No `Anchor` method currently uses an
/// erpc path (every call goes through `Rpc::call`, which is infallible
/// w.r.t. spawn-negotiation), so the variant is only reachable via the
/// `From` impl that the public-error surface exposes for future erpc
/// adoption. Exercising the conversion pins the variant routing.
#[test]
fn spawn_not_negotiated_converts_into_anchor_error() {
    let err: AnchorError<std::io::Error> = erly_dist::rpc::SpawnNotNegotiated.into();
    assert!(
        matches!(err, AnchorError::SpawnNotNegotiated(_)),
        "expected SpawnNotNegotiated variant"
    );
}

// ---------------------------------------------------------------------------
// Adapter-poll-error DisconnectFired routing
// ---------------------------------------------------------------------------

/// Test adapter wrapping a `MockAdapter`: the first N polls delegate to
/// the inner adapter; the (N+1)th poll returns `Err(MockError)`. Sends
/// always delegate to the inner adapter.
///
/// Models a transport that successfully delivers the pre-install RPCs
/// (system_info, version) and the install_anchor request, then fails
/// on the next read attempt (socket reset, TLS decode failure, ...).
/// `drive_install_pending` at `anchor.rs::drive_install_pending` should
/// observe the `adapter.poll()` Err arm and surface
/// `OrphanedInstall { last_known_state: Unknown }`: a local transport
/// break establishes neither delivery nor the peer's observation of a
/// disconnect, so `DisconnectFired` would fabricate peer state.
struct PollErrAfter {
    inner: MockAdapter,
    polls_until_err: u32,
}

impl Adapter for PollErrAfter {
    type Error = MockError;
    type Waker = MockWaker;

    fn waker(&self) -> MockWaker {
        self.inner.waker()
    }

    fn negotiated_flags(&self) -> erly_dist::DFlags {
        self.inner.negotiated_flags()
    }

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        self.inner.send(msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        if self.polls_until_err == 0 {
            return Err(MockError("simulated adapter poll failure"));
        }
        self.polls_until_err -= 1;
        self.inner.poll(timeout)
    }
}

/// Sibling to `mid_install_disconnect_surfaces_orphaned_install_disconnect_fired`:
/// drives the adapter to return `Err` from `poll()` during the
/// install_anchor reply wait. `drive_install_pending`'s
/// `match adapter.poll(...) { Err(_e) => ... }` arm must surface
/// `OrphanedInstall { last_known_state: Unknown }` -- a local adapter
/// failure does not establish that the peer accepted the install RPC or
/// observed a disconnect. The pending correlation must also be cancelled
/// before the error surfaces.
#[test]
fn mid_install_adapter_poll_error_surfaces_orphaned_install_unknown() {
    // Inner mock supplies replies for the first two RPCs (system_info,
    // version) so install reaches the install_anchor step. The third
    // reply is omitted; before drive_install_pending can read it, the
    // wrapping adapter returns Err from poll().
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
    ];
    let (inner, _sent) = MockAdapter::new(replies);
    // Two polls succeed (one per pre-install RPC reply); the third poll
    // -- the first one inside drive_install_pending -- returns Err.
    let mut adapter = PollErrAfter {
        inner,
        polls_until_err: 2,
    };
    let mut rpc = mock_rpc();

    // Bind the error only, ending install's mutable borrow of `rpc` before
    // the pending-count assertion below.
    let err = match Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT) {
        Err(e) => e,
        Ok(_) => panic!("expected install to fail on adapter poll error"),
    };
    assert!(
        matches!(
            err,
            AnchorError::OrphanedInstall {
                last_known_state: OrphanState::Unknown,
                ..
            }
        ),
        "expected OrphanedInstall::Unknown from adapter poll-error mid-install, got {err:?}"
    );
    // The terminal adapter-error return must not leave the install
    // correlation awaiting in the caller-owned Rpc.
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "adapter-error install exit must cancel the pending correlation"
    );
}

// ---------------------------------------------------------------------------
// Initial-send failure retires the correlation
// ---------------------------------------------------------------------------

/// Test adapter whose first N sends fail before delegating to the inner
/// adapter. Models a transport that rejects the write (broken pipe on a
/// dead socket) while the `Rpc` has already registered the call.
struct SendFailFirst {
    inner: MockAdapter,
    fail_sends: u32,
}

impl Adapter for SendFailFirst {
    type Error = MockError;
    type Waker = MockWaker;

    fn waker(&self) -> MockWaker {
        self.inner.waker()
    }

    fn negotiated_flags(&self) -> erly_dist::DFlags {
        self.inner.negotiated_flags()
    }

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        if self.fail_sends > 0 {
            self.fail_sends -= 1;
            return Err(MockError("simulated adapter send failure"));
        }
        self.inner.send(msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        self.inner.poll(timeout)
    }
}

/// A failed initial send must surface `AnchorError::Adapter` and cancel
/// the correlation `Rpc::call` just registered, leaving the caller-owned
/// `Rpc` with no awaiting entry (matching the generic blocking client's
/// initial-send disposition).
#[test]
fn install_initial_send_failure_surfaces_adapter_and_cancels_correlation() {
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(make_pid())),
    ];
    let (inner, _sent) = MockAdapter::new(replies);
    let mut adapter = SendFailFirst {
        inner,
        fail_sends: 1, // the first system_info send fails
    };
    let mut rpc = mock_rpc();

    // Bind the error only, ending install's mutable borrow of `rpc` before
    // the pending-count assertion below.
    let err = match Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT) {
        Err(e) => e,
        Ok(_) => panic!("expected install to fail on adapter send error"),
    };
    assert!(
        matches!(err, AnchorError::Adapter(_)),
        "expected AnchorError::Adapter from failed initial send, got {err:?}"
    );
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "failed initial send must cancel the pending correlation"
    );
}

// ---------------------------------------------------------------------------
// Unacknowledged update raises the tracked count
// ---------------------------------------------------------------------------

/// An `update` whose reply is lost leaves the peer holding either the old
/// or the new action list. The tracked count must rise to the larger of
/// the two so a later `cleanup_now` cannot accept a timeout below the
/// floor for the uncertain list.
#[test]
fn failed_update_raises_tracked_count_to_the_larger_list() {
    let replies = vec![
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(make_pid())),
        // update_anchor reply withheld -> drive times out.
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let mut anchor =
        Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT).expect("install");

    let actions = vec![CleanupAction::StopTracer, CleanupAction::StopTracer];
    assert!(
        matches!(
            anchor.update(actions, TIMEOUT),
            Err(AnchorError::Timeout { .. })
        ),
        "expected Timeout from withheld update reply"
    );

    // A 2 s budget sits between the old floor (min_cleanup_timeout(0) == 1 s)
    // and the new floor (min_cleanup_timeout(2) == 11 s). The uncertain
    // tracked count must reject it rather than under-cover the list the
    // peer may hold.
    let result = anchor.cleanup_now(Duration::from_secs(2));
    match result.unwrap_err() {
        AnchorError::CleanupTimeoutTooShort {
            action_count,
            minimum,
            ..
        } => {
            assert_eq!(
                action_count, 2,
                "tracked count must reflect the larger list"
            );
            assert_eq!(minimum, min_cleanup_timeout(2));
        }
        other => panic!("expected CleanupTimeoutTooShort, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Coincident-deadline reply race (finalize_install_on_deadline)
// ---------------------------------------------------------------------------

/// Build an alias-tagged reply event addressed to `alias` / `from`,
/// carrying `reply` as the payload. Matches the wire shape OTP's
/// `gen:reply/2` produces (`{[alias | AliasRef], Reply}` via
/// `AliasSend`) and the shape `MockAdapter::synthesise_alias_reply`
/// builds.
fn alias_reply_event(alias: Ref, from: Pid, reply: Term) -> DistEvent {
    let tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    let message = Term::Tuple(vec![tag, reply]);
    DistEvent::Message(Box::new(DistMessage::AliasSend {
        from,
        alias,
        message,
        trace_token: None,
    }))
}

/// A reply that landed in the adapter's inbound queue while the install
/// loop was draining an auto-reply (the `while let Some(out) =
/// rpc.take_outbound()` loop) must be delivered even when the install
/// deadline expired during that drain.
///
/// Pre-fix `drive_install_pending` went:
///
///   poll -> on_event (MonitorP) -> rpc.poll -> drain outbound (peer's
///     install_anchor reply arrives in the OS buffer here) ->
///     Instant::now() >= deadline -> rpc.cancel -> OrphanedInstall{Unknown}
///
/// throwing away the anchor pid. OTP's `gen:call` selects the reply arm
/// in the same `receive` that observes the timeout (`gen.erl` do_call),
/// so a reply that has already reached the caller's mailbox is not lost
/// to a coincident deadline. (A reply the remote is still computing is a
/// different case: the deadline genuinely fires.)
/// `finalize_install_on_deadline` does one non-blocking
/// `poll(ZERO)` before declaring the timeout, closing the race. Mirrors
/// `erly-rpc-blocking`'s `reply_wins_over_deadline_after_outbound_drain`.
///
/// Stub adapter that drives the race deterministically:
///   - sends 1-2 (system_info, version): capture alias, queue reply for
///     the next poll.
///   - send 3 (install_anchor): capture alias; do NOT queue the reply
///     yet (it arrives "during" the auto-reply drain).
///   - poll 3 (first inside drive_install_pending): emit a MonitorP
///     targeting self_pid so the Rpc queues an auto-MONITOR_P_EXIT.
///   - send 4 (the auto-reply): sleep past the deadline, then queue the
///     install_anchor reply for the next poll.
///   - poll 4 (the `poll(ZERO)` in finalize_install_on_deadline):
///     deliver the install_anchor reply -> Ready.
#[test]
fn install_reply_wins_over_coincident_deadline() {
    use erly_dist::MonitorTarget;

    #[derive(Debug, thiserror::Error)]
    #[error("stub: {0}")]
    struct StubError(&'static str);

    struct InstallDeadlineRaceStub {
        self_pid: Pid,
        // Reply queued for the next poll (system_info / version).
        pending_reply: Option<(Ref, Pid, Term)>,
        // install_anchor alias, captured on the 3rd send, held until the
        // finalize poll(ZERO) delivers the reply.
        install_alias: Option<(Ref, Pid)>,
        install_reply: Term,
        // Set on the auto-reply send (4th); the install reply lands in
        // the inbound buffer "during" that send and is surfaced by the
        // next poll.
        install_reply_pending: bool,
        // RPC sends observed so far (system_info, version,
        // install_anchor, then the auto-MONITOR_P_EXIT).
        sends_seen: u32,
        // First poll inside drive_install_pending emits the MonitorP.
        monitor_emitted: bool,
        // Deadline-burning sleep on the auto-reply send.
        burn_on_send: Duration,
    }

    impl Adapter for InstallDeadlineRaceStub {
        type Error = StubError;
        type Waker = MockWaker;
        fn waker(&self) -> MockWaker {
            MockWaker
        }
        fn negotiated_flags(&self) -> erly_dist::DFlags {
            erly_dist::DFlags::default()
        }
        fn send(&mut self, msg: DistMessage) -> Result<(), StubError> {
            self.sends_seen += 1;
            match self.sends_seen {
                1 | 2 => {
                    let (alias, from) =
                        dreamvm_test_support::otp_harness::mock::extract_alias(&msg)
                            .expect("RPC send carries a $gen_call alias");
                    let reply = if self.sends_seen == 1 {
                        charlist("27")
                    } else {
                        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8)
                    };
                    self.pending_reply = Some((alias, from, reply));
                }
                3 => {
                    self.install_alias =
                        dreamvm_test_support::otp_harness::mock::extract_alias(&msg);
                }
                _ => {
                    // The auto-MONITOR_P_EXIT send (4th): the peer's
                    // install_anchor reply arrives in the OS buffer
                    // "during" this send. Assert the trigger is really
                    // the auto-reply, then model the buffer by queueing
                    // the reply for the next poll and sleep past the
                    // deadline so the in-Pending-arm check fires.
                    assert!(
                        matches!(msg, DistMessage::MonitorPExit { .. }),
                        "the deadline-burning trigger must be the auto-MONITOR_P_EXIT send, got {msg:?}"
                    );
                    std::thread::sleep(self.burn_on_send);
                    self.install_reply_pending = true;
                }
            }
            Ok(())
        }
        fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, StubError> {
            // install reply queued by the auto-reply send wins on the
            // next poll (the finalize poll(ZERO)). Assert the bound so
            // the reply can only be won by the non-blocking finalize
            // poll, not by a later timed poll.
            if self.install_reply_pending {
                assert_eq!(
                    timeout,
                    Duration::ZERO,
                    "the winning poll must be the non-blocking finalize poll"
                );
                self.install_reply_pending = false;
                let (alias, from) = self
                    .install_alias
                    .clone()
                    .expect("install alias captured before reply is queued");
                return Ok(vec![alias_reply_event(
                    alias,
                    from,
                    self.install_reply.clone(),
                )]);
            }
            // Normal reply (system_info / version) queued by send.
            if let Some((alias, from, reply)) = self.pending_reply.take() {
                return Ok(vec![alias_reply_event(alias, from, reply)]);
            }
            // First poll inside drive_install_pending: emit a MonitorP so
            // the Rpc queues an auto-MONITOR_P_EXIT (the drain that burns
            // the deadline).
            if !self.monitor_emitted {
                self.monitor_emitted = true;
                let peer = Atom::known("peer@host");
                let ref_ = Ref::new(peer.clone(), 1, &[1, 0, 0]).expect("valid Ref");
                return Ok(vec![DistEvent::Message(Box::new(DistMessage::MonitorP {
                    from: Pid::new(peer, 42, 0, 1),
                    to: MonitorTarget::Pid(self.self_pid.clone()),
                    ref_,
                }))]);
            }
            Ok(vec![])
        }
    }

    let anchor_pid = make_pid();
    let mut rpc = mock_rpc();
    let mut adapter = InstallDeadlineRaceStub {
        self_pid: rpc.self_pid().clone(),
        pending_reply: None,
        install_alias: None,
        install_reply: ok_reply(Term::Pid(anchor_pid.clone())),
        install_reply_pending: false,
        sends_seen: 0,
        monitor_emitted: false,
        // Budget (TIMEOUT) < the send-side sleep: the deadline is
        // guaranteed to fire during the auto-reply drain, before the
        // loop polls again.
        burn_on_send: Duration::from_millis(120),
    };

    let anchor = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT)
        .expect("a reply already in the inbound buffer must win over a coincident deadline");
    assert_eq!(*anchor.anchor_pid(), anchor_pid);
}
