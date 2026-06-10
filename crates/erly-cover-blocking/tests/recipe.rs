//! Mock-adapter tests for the recipe surface (`between`, `watch`).
//!
//! These exercise the closure-scoped and interval-driven recipes against a
//! scripted `MockAdapter`, including the load-bearing `catch_unwind` path in
//! `between`: cleanup must run even when the measured closure panics, and the
//! panic must be re-raised afterwards.
//!
//! The native-path begin RPC order mirrors `tests/lifecycle.rs`:
//!  RequireAnchor: coverage_support, system_info, load_binary, version,
//!  install_anchor, loaded, set_coverage_mode, update_anchor (8 RPCs).
//!  NoAnchor: coverage_support, loaded, set_coverage_mode (3 RPCs).

use std::panic::{self, AssertUnwindSafe};
use std::time::Duration;

use erly_companion_beams::COMPANION_PROTOCOL_VSN;
use erly_cover_blocking::{
    AnchorPolicy, CoverConfig, CoverPath, CoverSession, CoverageMode, ModuleFilter,
};
use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, charlist, mock_rpc, ok_reply, proper_list};
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_millis(200);

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn make_pid() -> Pid {
    Pid::new(a("target@127.0.0.1"), 42, 0, 1)
}

/// Per F-0006: install probes `version/0` before loading. We script the
/// "companion already loaded" branch (3 anchor RPCs: system_info ->
/// version -> install_anchor; no load_binary).
fn require_anchor_begin_replies(anchor_pid: &Pid) -> Vec<Term> {
    vec![
        atom_term("true"),
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(anchor_pid.clone())),
        proper_list(vec![atom_term("my_worker")]),
        atom_term("none"),
        atom_term("ok"),
    ]
}

fn no_anchor_begin_replies() -> Vec<Term> {
    vec![
        atom_term("true"),
        proper_list(vec![atom_term("my_worker")]),
        atom_term("none"),
    ]
}

fn get_coverage_reply_for(fname: &str, arity: u32, count: u64) -> Term {
    let key = Term::Tuple(vec![atom_term(fname), Term::Integer(arity as i32)]);
    let value = if count > 0 {
        atom_term("true")
    } else {
        atom_term("false")
    };
    proper_list(vec![Term::Tuple(vec![key, value])])
}

fn extract_mf(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request element should be a tuple");
    };
    let Term::Atom(m) = &request[1] else {
        panic!("M should be an atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F should be an atom");
    };
    (m.as_str().to_owned(), f.as_str().to_owned())
}

fn no_anchor_config() -> CoverConfig {
    CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    }
}

fn require_anchor_config() -> CoverConfig {
    CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    }
}

// ---------------------------------------------------------------------------
// between: begin + closure + end, returns (R, snapshot)
// ---------------------------------------------------------------------------

#[test]
fn between_returns_closure_result_and_snapshot() {
    // NoAnchor: 3 begin RPCs, then end fires one get_coverage + one
    // set_coverage_mode(none) cleanup. No cleanup_anchor (no stashed pid).
    let mut replies = no_anchor_begin_replies();
    replies.push(get_coverage_reply_for("run", 0, 7));
    replies.push(atom_term("function")); // set_coverage_mode(none) previous-mode reply

    let (mut adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();

    let (value, snap) =
        CoverSession::between(&mut rpc, &mut adapter, no_anchor_config(), TIMEOUT, || {
            1234u32
        })
        .expect("between should succeed");

    assert_eq!(value, 1234, "closure result must flow through");
    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].module.as_str(), "my_worker");

    let msgs = sent.lock().unwrap();
    // 3 begin + 1 end snapshot + 1 set_coverage_mode(none) cleanup.
    assert_eq!(msgs.len(), 5, "expected 5 RPCs, got {}", msgs.len());
    let (m, f) = extract_mf(&msgs[3]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "get_coverage"));
    let (m, f) = extract_mf(&msgs[4]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "set_coverage_mode"));
}

// ---------------------------------------------------------------------------
// between: cleanup runs even when the closure panics; panic is re-raised
// ---------------------------------------------------------------------------

#[test]
fn between_runs_cleanup_and_reraises_when_closure_panics() {
    // RequireAnchor so the observable cleanup is a cleanup_anchor RPC.
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // end (run from the panic path): get_coverage + cleanup_anchor.
    replies.push(get_coverage_reply_for("run", 0, 1));
    replies.push(atom_term("ok"));

    let (mut adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();

    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        CoverSession::between(
            &mut rpc,
            &mut adapter,
            require_anchor_config(),
            TIMEOUT,
            || -> u32 { panic!("closure boom") },
        )
    }));

    assert!(
        outcome.is_err(),
        "between must re-raise the closure panic, not swallow it"
    );

    // Despite the panic, end() ran: the final RPC is the anchor cleanup.
    let msgs = sent.lock().unwrap();
    let last = extract_mf(msgs.last().expect("at least the begin RPCs"));
    assert_eq!(
        (last.0.as_str(), last.1.as_str()),
        ("erly_companion", "cleanup_anchor"),
        "cleanup_anchor must fire even when the measured closure panics"
    );
}

// ---------------------------------------------------------------------------
// watch: next_snapshot yields a snapshot at the interval tick
// ---------------------------------------------------------------------------

#[test]
fn watch_next_snapshot_yields_a_snapshot() {
    let mut replies = no_anchor_begin_replies();
    replies.push(get_coverage_reply_for("run", 0, 4));

    let (mut adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();

    let session =
        CoverSession::begin(&mut rpc, &mut adapter, no_anchor_config(), TIMEOUT).expect("begin");

    // Tiny interval so the test does not sleep meaningfully.
    let mut watcher = session.watch(Duration::from_millis(1));
    let snap = watcher.next_snapshot(TIMEOUT).expect("next_snapshot");

    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].module.as_str(), "my_worker");
    assert_eq!(snap.modules[0].functions[0].hit, Some(true));

    let msgs = sent.lock().unwrap();
    // 3 begin + 1 watcher snapshot.
    assert_eq!(msgs.len(), 4, "expected 4 RPCs, got {}", msgs.len());
    let (m, f) = extract_mf(&msgs[3]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "get_coverage"));
}

// ---------------------------------------------------------------------------
// watch: end() runs cleanup on the underlying session
// ---------------------------------------------------------------------------

#[test]
fn watch_end_runs_session_cleanup() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // end: final get_coverage + set_coverage_mode(none) cleanup + cleanup_anchor.
    replies.push(get_coverage_reply_for("run", 0, 0));
    replies.push(atom_term("function")); // set_coverage_mode(none) previous-mode reply
    replies.push(atom_term("ok"));

    let (mut adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();

    let session = CoverSession::begin(&mut rpc, &mut adapter, require_anchor_config(), TIMEOUT)
        .expect("begin");

    let watcher = session.watch(Duration::from_millis(1));
    watcher.end(TIMEOUT).expect("watcher end");

    let msgs = sent.lock().unwrap();
    let last = extract_mf(msgs.last().expect("RPCs present"));
    assert_eq!(
        (last.0.as_str(), last.1.as_str()),
        ("erly_companion", "cleanup_anchor"),
        "watcher.end must run the session's anchor cleanup"
    );
}
