use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom_term, charlist, mock_rpc, ok_reply,
};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use erly_beam::companion::COMPANION_PROTOCOL_VSN;
use erly_inspect::anchor::{Anchor, AnchorError, CleanupAction};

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

    // The action lists and pid arguments travelled with the calls: the
    // install registered StopTracer under the local node atom, the
    // update replaced the list with [delete_ets, my_table] (so the
    // cleanup count is one), and ping/update/cleanup addressed the
    // anchor pid the install returned.
    let (_, f, install_args) = extract_call_args(&messages[2]);
    assert_eq!(f, "install_anchor");
    assert_eq!(
        install_args,
        Term::List {
            elements: vec![
                Term::Atom(Atom::known("erly@127.0.0.1")),
                Term::List {
                    elements: vec![Term::Atom(Atom::known("stop_tracer"))],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        }
    );
    let (_, f, ping_args) = extract_call_args(&messages[3]);
    assert_eq!(f, "ping_anchor");
    assert_eq!(
        ping_args,
        Term::List {
            elements: vec![Term::Pid(pid.clone())],
            tail: Box::new(Term::Nil),
        }
    );
    let (_, f, update_args) = extract_call_args(&messages[4]);
    assert_eq!(f, "update_anchor");
    assert_eq!(
        update_args,
        Term::List {
            elements: vec![
                Term::Pid(pid.clone()),
                Term::List {
                    elements: vec![Term::Tuple(vec![
                        Term::Atom(Atom::known("delete_ets")),
                        Term::Atom(Atom::known("my_table")),
                    ])],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        }
    );
    let (_, f, cleanup_args) = extract_call_args(&messages[5]);
    assert_eq!(f, "cleanup_anchor");
    assert_eq!(
        cleanup_args,
        Term::List {
            elements: vec![Term::Pid(pid), Term::Integer(1)],
            tail: Box::new(Term::Nil),
        }
    );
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
    let (_, _, dismiss_args) = extract_call_args(&messages[3]);
    assert_eq!(
        dismiss_args,
        Term::List {
            elements: vec![Term::Pid(pid)],
            tail: Box::new(Term::Nil),
        }
    );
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
    // Rex request shape: {call, Module, Function, Args, GroupLeader}.
    // Check every field by position: the zero-action install must target
    // erly_companion:install_anchor with the 2-list [NodeAtom, Nil].
    assert!(
        matches!(&request[0], Term::Atom(tag) if tag.as_str() == "call"),
        "expected a rex call request, got {request:?}"
    );
    assert!(
        matches!(&request[1], Term::Atom(m) if m.as_str() == "erly_companion"),
        "expected module erly_companion, got {request:?}"
    );
    assert!(
        matches!(&request[2], Term::Atom(f) if f.as_str() == "install_anchor"),
        "expected function install_anchor, got {request:?}"
    );
    let Term::List {
        elements: args,
        tail,
    } = &request[3]
    else {
        panic!("expected a proper args list, got {request:?}");
    };
    assert!(matches!(tail.as_ref(), Term::Nil));
    assert_eq!(args.len(), 2, "install_anchor takes 2 args, got {args:?}");
    assert_eq!(
        args[0],
        Term::Atom(Atom::known("erly@127.0.0.1")),
        "the first arg must be the install's local node atom, got {:?}",
        args[0]
    );
    assert!(
        matches!(&args[1], Term::Nil),
        "Actions arg must be Term::Nil for a zero-action install, got {:?}",
        args[1]
    );
}

/// A failing adapter surfaces as `AnchorError::Adapter`, carrying the
/// adapter's error, with the pending correlation retired before the
/// error surfaces.
#[test]
fn failing_adapter_surfaces_as_adapter_error() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
    // Bind the error only, ending install's mutable borrow of `rpc` before
    // the pending-count assertion below.
    let err = match Anchor::install(&mut rpc, &mut adapter, local_node, vec![], TIMEOUT) {
        Err(e) => e,
        Ok(_) => panic!("expected install to fail on a failing adapter"),
    };
    match err {
        AnchorError::Adapter(e) => {
            assert_eq!(
                e.to_string(),
                "mock: send failure",
                "the Adapter variant must retain the adapter's error"
            );
        }
        other => panic!("expected Adapter error, got {other:?}"),
    }
    // The failed initial send must not leave the install correlation
    // awaiting in the caller-owned Rpc.
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "failed send must cancel the pending correlation"
    );
}
