//! Mock-adapter lifecycle tests for `rizer-anchor`.
//!
//! Exercises the happy path (install -> ping -> update -> cleanup_now)
//! and adapter-level failure (failing adapter surfaces as AnchorError::Adapter).
//! Uses [`rizer_otp_harness::mock::MockAdapter`] which records sent envelopes
//! and returns canned replies.
//!
//! The install sequence sends four RPCs in order:
//!  1. `erlang:system_info(otp_release)` -> OTP major charlist
//!  2. `code:load_binary(rizer_companion, _, Bytes)` -> `{module, rizer_companion}`
//!  3. `rizer_companion:version/0` -> version integer
//!  4. `rizer_companion:install_anchor/2` -> `{ok, AnchorPid}`
//!
//! Callers supply replies in that order to `MockAdapter::new`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::DistMessage;
use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom_term, charlist, mock_rpc, ok_reply};
use rizer_symbols::{Atom, NodeName, Pid};

use rizer_anchor::{Anchor, AnchorError, CleanupAction};
use rizer_companion_beams::COMPANION_PROTOCOL_VSN;

const TIMEOUT: Duration = Duration::from_millis(100);
/// `cleanup_now` rejects timeouts shorter than the companion's
/// `reply_timeout_for(action_count)`; pass a generous one for happy-path
/// tests so the validation does not trip on the MockAdapter scripts.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn make_pid() -> Pid {
    Pid::new(known_atom("target@127.0.0.1"), 1, 0, 1)
}

fn install_replies(anchor_pid: Pid) -> Vec<Term> {
    vec![
        // erlang:system_info(otp_release) -> "27" charlist
        charlist("27"),
        // code:load_binary -> {module, rizer_companion}
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
        // rizer_companion:version/0 -> COMPANION_PROTOCOL_VSN
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // rizer_companion:install_anchor/2 -> {ok, Pid}
        ok_reply(Term::Pid(anchor_pid)),
    ]
}

fn build_with_replies(replies: Vec<Term>) -> (MockAdapter, Rc<RefCell<Vec<DistMessage>>>) {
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

/// Happy path: install succeeds, four envelopes are sent in the correct order.
#[test]
fn install_sends_four_rpcs_in_order() {
    let pid = make_pid();
    let replies = install_replies(pid.clone());
    let (adapter, sent) = build_with_replies(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let anchor = Anchor::install(
        &mut rpc,
        &mut adapter,
        local_node,
        vec![CleanupAction::StopTracer],
        TIMEOUT,
    )
    .expect("install");

    assert_eq!(anchor.anchor_pid(), &pid);

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_mf(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "system_info");

    let (m1, f1) = extract_call_mf(&messages[1]);
    assert_eq!(m1, "code");
    assert_eq!(f1, "load_binary");

    let (m2, f2) = extract_call_mf(&messages[2]);
    assert_eq!(m2, "rizer_companion");
    assert_eq!(f2, "version");

    let (m3, f3) = extract_call_mf(&messages[3]);
    assert_eq!(m3, "rizer_companion");
    assert_eq!(f3, "install_anchor");
}

/// Happy path: install -> ping -> update -> cleanup_now sends the correct RPCs.
#[test]
fn full_lifecycle_sends_correct_rpcs() {
    let pid = make_pid();
    let all_replies = vec![
        // install: 4 replies
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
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

    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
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
            vec![CleanupAction::DeleteEtsTable(known_atom("my_table"))],
            TIMEOUT,
        )
        .expect("update");
    anchor.cleanup_now(CLEANUP_TIMEOUT).expect("cleanup_now");

    let messages = sent.borrow();
    // 4 install + 1 ping + 1 update + 1 cleanup = 7
    assert_eq!(
        messages.len(),
        7,
        "expected 7 envelopes, got {}",
        messages.len()
    );

    let (m4, f4) = extract_call_mf(&messages[4]);
    assert_eq!(m4, "rizer_companion");
    assert_eq!(f4, "ping_anchor");

    let (m5, f5) = extract_call_mf(&messages[5]);
    assert_eq!(m5, "rizer_companion");
    assert_eq!(f5, "update_anchor");

    let (m6, f6) = extract_call_mf(&messages[6]);
    assert_eq!(m6, "rizer_companion");
    assert_eq!(f6, "cleanup_anchor");
}

/// Happy path: install -> dismiss sends the correct RPC and returns Ok.
///
/// dismiss sends a `rizer_companion:dismiss_anchor` RPC carrying the anchor
/// pid, and returns Ok on the `ok` reply. Mirrors the cleanup_now lifecycle
/// test above but verifies the distinct function name and that dismiss is
/// the only post-install message.
#[test]
fn dismiss_sends_correct_rpc_and_returns_ok() {
    let pid = make_pid();
    let all_replies = vec![
        // install: 4 replies
        charlist("27"),
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // dismiss -> ok
        atom_term("ok"),
    ];
    let (adapter, sent) = build_with_replies(all_replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let anchor = Anchor::install(
        &mut rpc,
        &mut adapter,
        local_node,
        vec![CleanupAction::StopTracer],
        TIMEOUT,
    )
    .expect("install");

    anchor.dismiss(TIMEOUT).expect("dismiss");

    let messages = sent.borrow();
    // 4 install + 1 dismiss = 5
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let (m4, f4) = extract_call_mf(&messages[4]);
    assert_eq!(m4, "rizer_companion");
    assert_eq!(f4, "dismiss_anchor");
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

    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    {
        let _anchor =
            Anchor::install(&mut rpc, &mut adapter, local_node, vec![], TIMEOUT).expect("install");
        // Drop fires here.
    }

    let messages = sent.borrow();
    // Only the 4 install RPCs -- drop does not send anything.
    assert_eq!(
        messages.len(),
        4,
        "Drop must not send extra envelopes; got {}",
        messages.len()
    );
}

/// A failing adapter surfaces as `AnchorError::Adapter`.
#[test]
fn failing_adapter_surfaces_as_adapter_error() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let result = Anchor::install(&mut rpc, &mut adapter, local_node, vec![], TIMEOUT);
    assert!(
        matches!(result, Err(AnchorError::Adapter(_))),
        "expected Adapter error"
    );
}
