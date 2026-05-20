//! Per-variant decode-coverage tests for `rizer-anchor`.
//!
//! Each test exercises one `AnchorError` or `CompanionError` variant using a
//! scripted `MockAdapter`. The install sequence sends four RPCs; tests that
//! want to fail at an earlier stage supply fewer replies.
//!
//! Install RPC order:
//!  1. `erlang:system_info(otp_release)` -> OTP major charlist
//!  2. `code:load_binary(rizer_companion, _, Bytes)` -> `{module, rizer_companion}`
//!  3. `rizer_companion:version/0` -> version integer
//!  4. `rizer_companion:install_anchor/2` -> `{ok, AnchorPid}`

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::DistMessage;
use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom_term, charlist, mock_rpc, ok_reply};
use rizer_symbols::{Atom, NodeName, Pid};

use rizer_anchor::{Anchor, AnchorError, CompanionError, OrphanState};
use rizer_companion_beams::COMPANION_PROTOCOL_VSN;

const TIMEOUT: Duration = Duration::from_millis(100);

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn make_pid() -> Pid {
    Pid::new(known_atom("target@127.0.0.1"), 1, 0, 1)
}

fn local_node() -> NodeName {
    NodeName::parse("rizer@127.0.0.1").unwrap()
}

fn count_sent(sent: &Rc<RefCell<Vec<DistMessage>>>) -> usize {
    sent.borrow().len()
}

// ---------------------------------------------------------------------------
// Pre-install failures
// ---------------------------------------------------------------------------

/// Version probe below MIN_COMPANION_VERSION surfaces as CompanionVsnMismatch;
/// no install_anchor RPC is sent (only 3 envelopes total).
#[test]
fn version_too_low_surfaces_version_mismatch_no_install_rpc() {
    let replies = vec![
        // system_info -> OTP 27
        charlist("27"),
        // load_binary -> ok
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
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

    // Only 3 RPCs sent (system_info + load_binary + version); install_anchor NOT sent.
    assert_eq!(
        count_sent(&sent),
        3,
        "install_anchor must NOT be sent when version check fails"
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
#[test]
fn load_binary_error_surfaces_companion_load_failed() {
    let replies = vec![
        charlist("27"),
        Term::Tuple(vec![atom_term("error"), atom_term("badfile")]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(
                CompanionError::CompanionLoadFailed { .. }
            ))
        ),
        "expected CompanionLoadFailed"
    );
}

/// install_anchor returns `{error, Reason}` -> CompanionError::PeerError.
#[test]
fn install_with_peer_error_reply_surfaces_peer_error() {
    let replies = vec![
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // install_anchor -> {error, noproc}
        Term::Tuple(vec![atom_term("error"), atom_term("noproc")]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(CompanionError::PeerError { .. }))
        ),
        "expected PeerError"
    );
}

/// Unexpected reply shape surfaces as AnchorError::UnexpectedReply.
#[test]
fn unexpected_reply_from_install_anchor_surfaces_unexpected_reply() {
    let replies = vec![
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // unexpected: an atom instead of {ok, Pid} or {error, _}
        atom_term("wat"),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    assert!(
        matches!(result, Err(AnchorError::UnexpectedReply { .. })),
        "expected UnexpectedReply"
    );
}

// ---------------------------------------------------------------------------
// Mid-install failures (OrphanedInstall)
// ---------------------------------------------------------------------------

/// `MockAdapter::replies_then_drop`: replies normally for the first 3
/// install RPCs (system_info, load_binary, version), then on the 4th
/// send (install_anchor) drops the reply and the next poll emits
/// `Closed`. The peer is presumed to have spawned the anchor process
/// before the channel died -- exactly the `OrphanedInstall::DisconnectFired`
/// scenario the scope doc names.
#[test]
fn mid_install_disconnect_surfaces_orphaned_install_disconnect_fired() {
    let replies = vec![
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // No 4th reply -- the adapter drops the channel after the 4th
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
        4,
        "all four install RPCs should have been sent before the close"
    );
}

/// No reply and no close -> timeout -> OrphanedInstall with Unknown state.
/// We test this by giving only 3 replies (system_info, load_binary, version)
/// and letting the 4th RPC (install_anchor) time out.
#[test]
fn mid_install_timeout_surfaces_orphaned_install_unknown() {
    let replies = vec![
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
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

/// install_anchor with `{error, {bad_action, _}}` -> CompanionError::InvalidAction.
#[test]
fn install_bad_action_reply_surfaces_invalid_action() {
    let bad_action_reason =
        Term::Tuple(vec![atom_term("bad_action"), atom_term("unknown_variant")]);
    let replies = vec![
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        Term::Tuple(vec![atom_term("error"), bad_action_reason]),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let result = Anchor::install(&mut rpc, &mut adapter, local_node(), vec![], TIMEOUT);
    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(CompanionError::InvalidAction { .. }))
        ),
        "expected InvalidAction"
    );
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
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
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
    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(CompanionError::PeerError { .. }))
        ),
        "expected PeerError from ping noproc"
    );
}

/// update returns `{error, timeout}` -> CompanionError::PeerError.
#[test]
fn update_timeout_surfaces_peer_error() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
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
    assert!(
        matches!(
            result,
            Err(AnchorError::Companion(CompanionError::PeerError { .. }))
        ),
        "expected PeerError from update timeout"
    );
}
