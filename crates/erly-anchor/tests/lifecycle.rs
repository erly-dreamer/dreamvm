//! Mock-adapter lifecycle tests for `erly-anchor`.
//!
//! Exercises the happy path (install -> ping -> update -> cleanup_now)
//! and adapter-level failure (failing adapter surfaces as AnchorError::Adapter).
//! Uses [`erly_otp_harness::mock::MockAdapter`] which records sent envelopes
//! and returns canned replies.
//!
//! Install sequence (probe-first ordering per F-0006):
//!  1. `erlang:system_info(otp_release)` -> OTP major charlist
//!  2. `erly_companion:version/0` -> version integer OR
//!     `{badrpc, {'EXIT', {undef, _}}}` when companion not loaded
//!  3. If step 2 was `undef`:
//!     a. `code:load_binary(erly_companion, _, Bytes)` -> `{module, erly_companion}`
//!     b. `erly_companion:version/0` -> version integer (re-probe)
//!  4. `erly_companion:install_anchor/2` -> `{ok, AnchorPid}`
//!
//! Callers supply replies in that order to `MockAdapter::new`.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, charlist, mock_rpc, ok_reply};
use erly_symbols::{Atom, NodeName, Pid};

use erly_anchor::{Anchor, AnchorError, CleanupAction};
use erly_companion_beams::COMPANION_PROTOCOL_VSN;

const TIMEOUT: Duration = Duration::from_millis(100);
/// `cleanup_now` rejects timeouts shorter than the companion's
/// `reply_timeout_for(action_count)`; pass a generous one for happy-path
/// tests so the validation does not trip on the MockAdapter scripts.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_pid() -> Pid {
    Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1)
}

/// Replies for the "companion not loaded" install path. Probes hit
/// `{badrpc, {'EXIT', {undef, _}}}` first, then load, then re-probe.
fn install_replies(anchor_pid: Pid) -> Vec<Term> {
    vec![
        // erlang:system_info(otp_release) -> "27" charlist
        charlist("27"),
        // first version probe -> badrpc undef
        badrpc_undef(),
        // code:load_binary -> {module, erly_companion}
        Term::Tuple(vec![atom_term("module"), atom_term("erly_companion")]),
        // re-probe version -> COMPANION_PROTOCOL_VSN
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // erly_companion:install_anchor/2 -> {ok, Pid}
        ok_reply(Term::Pid(anchor_pid)),
    ]
}

/// `{badrpc, {'EXIT', {undef, [...]}}}` -- the wire shape OTP's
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

fn build_with_replies(replies: Vec<Term>) -> (MockAdapter, Arc<Mutex<Vec<DistMessage>>>) {
    MockAdapter::new(replies)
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
// Tests
// ---------------------------------------------------------------------------

/// Happy path on the "companion not loaded" branch (F-0006 probe-first
/// ordering): install sends five envelopes in the correct order.
/// `system_info -> version[badrpc undef] -> load_binary -> version -> install_anchor`.
#[test]
fn install_sends_five_rpcs_in_order_when_companion_not_loaded() {
    let pid = make_pid();
    let replies = install_replies(pid.clone());
    let (adapter, sent) = build_with_replies(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    let anchor = Anchor::install(
        &mut rpc,
        &mut adapter,
        local_node,
        vec![CleanupAction::StopTracer],
        TIMEOUT,
    )
    .expect("install");

    assert_eq!(anchor.anchor_pid(), &pid);

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_mf(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "system_info");

    let (m1, f1) = extract_call_mf(&messages[1]);
    assert_eq!(m1, "erly_companion");
    assert_eq!(f1, "version");

    let (m2, f2) = extract_call_mf(&messages[2]);
    assert_eq!(m2, "code");
    assert_eq!(f2, "load_binary");

    let (m3, f3) = extract_call_mf(&messages[3]);
    assert_eq!(m3, "erly_companion");
    assert_eq!(f3, "version");

    let (m4, f4) = extract_call_mf(&messages[4]);
    assert_eq!(m4, "erly_companion");
    assert_eq!(f4, "install_anchor");
}

/// Happy path on the "companion already loaded" branch (F-0006): when
/// the initial version probe returns the expected protocol version,
/// `Anchor::install` skips `code:load_binary/3` entirely and only sends
/// three envelopes (`system_info -> version -> install_anchor`).
#[test]
fn install_skips_load_when_companion_already_loaded() {
    let pid = make_pid();
    let replies = vec![
        charlist("27"),
        // first probe -> companion already at the right version, no load needed
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
    ];
    let (adapter, sent) = build_with_replies(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    let anchor = Anchor::install(
        &mut rpc,
        &mut adapter,
        local_node,
        vec![CleanupAction::StopTracer],
        TIMEOUT,
    )
    .expect("install");

    assert_eq!(anchor.anchor_pid(), &pid);

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes (no load), got {}",
        messages.len()
    );

    let (m0, _) = extract_call_mf(&messages[0]);
    assert_eq!(m0, "erlang");
    let (m1, f1) = extract_call_mf(&messages[1]);
    assert_eq!(m1, "erly_companion");
    assert_eq!(f1, "version");
    let (m2, f2) = extract_call_mf(&messages[2]);
    assert_eq!(m2, "erly_companion");
    assert_eq!(f2, "install_anchor");

    // No code:load_binary among the sent envelopes.
    assert!(
        messages
            .iter()
            .all(|msg| extract_call_mf(msg) != ("code".to_string(), "load_binary".to_string())),
        "no load_binary expected when companion already loaded"
    );
}

/// Happy path: install -> ping -> update -> cleanup_now sends the correct
/// RPCs. Uses the "companion already loaded" install branch (3 install
/// envelopes) so the post-install envelope indices are stable.
#[test]
fn full_lifecycle_sends_correct_rpcs() {
    let pid = make_pid();
    let all_replies = vec![
        // install: 3 replies (companion already loaded path)
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // ping -> pong
        atom_term("pong"),
        // update -> ok
        atom_term("ok"),
        // cleanup_now -> ok
        atom_term("ok"),
    ];
    let (adapter, sent) = build_with_replies(all_replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    let mut anchor = Anchor::install(
        &mut rpc,
        &mut adapter,
        local_node,
        vec![CleanupAction::StopTracer],
        TIMEOUT,
    )
    .expect("install");

    anchor.ping(TIMEOUT).expect("ping");
    anchor
        .update(
            vec![CleanupAction::DeleteEtsTable(Atom::known("my_table"))],
            TIMEOUT,
        )
        .expect("update");
    anchor.cleanup_now(CLEANUP_TIMEOUT).expect("cleanup_now");

    let messages = sent.lock().unwrap();
    // 3 install + 1 ping + 1 update + 1 cleanup = 6
    assert_eq!(
        messages.len(),
        6,
        "expected 6 envelopes, got {}",
        messages.len()
    );

    let (m3, f3) = extract_call_mf(&messages[3]);
    assert_eq!(m3, "erly_companion");
    assert_eq!(f3, "ping_anchor");

    let (m4, f4) = extract_call_mf(&messages[4]);
    assert_eq!(m4, "erly_companion");
    assert_eq!(f4, "update_anchor");

    let (m5, f5) = extract_call_mf(&messages[5]);
    assert_eq!(m5, "erly_companion");
    assert_eq!(f5, "cleanup_anchor");
}

/// Happy path: install -> dismiss sends the correct RPC and returns Ok.
///
/// dismiss sends a `erly_companion:dismiss_anchor` RPC carrying the anchor
/// pid, and returns Ok on the `ok` reply. Mirrors the cleanup_now lifecycle
/// test above but verifies the distinct function name and that dismiss is
/// the only post-install message.
#[test]
fn dismiss_sends_correct_rpc_and_returns_ok() {
    let pid = make_pid();
    let all_replies = vec![
        // install: 3 replies (companion already loaded path)
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // dismiss -> ok
        atom_term("ok"),
    ];
    let (adapter, sent) = build_with_replies(all_replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    let anchor = Anchor::install(
        &mut rpc,
        &mut adapter,
        local_node,
        vec![CleanupAction::StopTracer],
        TIMEOUT,
    )
    .expect("install");

    anchor.dismiss(TIMEOUT).expect("dismiss");

    let messages = sent.lock().unwrap();
    // 3 install + 1 dismiss = 4
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m3, f3) = extract_call_mf(&messages[3]);
    assert_eq!(m3, "erly_companion");
    assert_eq!(f3, "dismiss_anchor");
}

/// Drop without cleanup_now does NOT send any additional RPC envelope.
/// The peer-side process is authoritative; Drop is fire-and-forget.
#[test]
fn drop_without_cleanup_now_sends_no_extra_rpc() {
    let pid = make_pid();
    let replies = install_replies(pid);
    let (adapter, sent) = build_with_replies(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    {
        let _anchor =
            Anchor::install(&mut rpc, &mut adapter, local_node, vec![], TIMEOUT).expect("install");
        // Drop fires here.
    }

    let messages = sent.lock().unwrap();
    // Only the 5 install RPCs (companion-not-loaded path: system_info ->
    // version[undef] -> load_binary -> version -> install_anchor); drop
    // does not send anything.
    assert_eq!(
        messages.len(),
        5,
        "Drop must not send extra envelopes; got {}",
        messages.len()
    );
}

/// `Anchor::install` with `actions = vec![]` (zero registered actions)
/// succeeds and the on-wire `Actions` argument to
/// `erly_companion:install_anchor/2` is `Term::Nil` -- the proper-list
/// encoding for an empty list. The peer-side anchor is then a pure
/// disconnect monitor with no actions to run; this is the "I only want
/// the dist-channel monitoring" shape and must work end-to-end.
#[test]
fn install_with_zero_actions_sends_nil_actions_arg() {
    let pid = make_pid();
    let replies = vec![
        // companion already loaded path: system_info -> version -> install
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
    ];
    let (adapter, sent) = build_with_replies(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    let anchor = Anchor::install(&mut rpc, &mut adapter, local_node, vec![], TIMEOUT)
        .expect("install with zero actions");

    assert_eq!(anchor.anchor_pid(), &pid);

    // Inspect the install_anchor envelope (index 2 in companion-already-loaded
    // path): args term should be a 2-list [NodeAtom, Actions], with Actions
    // being Term::Nil for the empty action list.
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 3, "expected 3 install envelopes");
    let DistMessage::RegSend { message, .. } = &messages[2] else {
        panic!("expected RegSend for install_anchor");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("expected request tuple");
    };
    // request: {call, Module, Function, Args, GroupLeader} (or similar)
    // Find Args -- it's the proper list of [NodeAtom, ActionsList].
    let args = request
        .iter()
        .find_map(|t| match t {
            Term::List { elements, tail }
                if elements.len() == 2
                    && matches!(**tail, Term::Nil)
                    && matches!(&elements[0], Term::Atom(_))
                    && matches!(&elements[1], Term::Nil) =>
            {
                Some(elements.clone())
            }
            _ => None,
        })
        .expect("install_anchor args list [NodeAtom, Nil-actions]");
    assert!(
        matches!(args[1], Term::Nil),
        "Actions arg must be Term::Nil"
    );
}

/// A failing adapter surfaces as `AnchorError::Adapter`.
#[test]
fn failing_adapter_surfaces_as_adapter_error() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    let result = Anchor::install(&mut rpc, &mut adapter, local_node, vec![], TIMEOUT);
    assert!(
        matches!(result, Err(AnchorError::Adapter(_))),
        "expected Adapter error"
    );
}
