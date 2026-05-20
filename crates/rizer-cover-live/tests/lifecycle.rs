//! Mock-adapter lifecycle tests for `rizer-cover-live`.
//!
//! Exercises the native path happy cases via `MockAdapter`:
//! - `begin` (RequireAnchor: coverage_support probe + anchor install + loaded + set_coverage_mode +
//!   update_anchor; NoAnchor: coverage_support + loaded + set_coverage_mode).
//! - `snapshot` (one `get_coverage` per instrumented module).
//! - `reset` (one `reset_coverage` per instrumented module).
//! - `snapshot_and_reset` (snapshot then reset).
//! - `end` (final snapshot + cleanup_anchor).
//! - `Drop` without `end()` -- emits a best-effort `cleanup_anchor` RPC.
//! - `NoAnchor` path -- no anchor install RPCs issued.
//!
//! Wire assertions verify that each RPC envelope is addressed to the correct
//! module and function atoms (`rizer_companion`, `code`, etc.).
//!
//! Actual RPC order in `CoverSession::begin`:
//!  1. `code:coverage_support/0` (probe -- always first)
//!  2. `erlang:system_info(otp_release)` [RequireAnchor only]
//!  3. `code:load_binary(rizer_companion, _, Bytes)` [RequireAnchor only]
//!  4. `rizer_companion:version/0` [RequireAnchor only]
//!  5. `rizer_companion:install_anchor/2` [RequireAnchor only]
//!  6. `erlang:loaded/0`
//!  7. `code:set_coverage_mode/1`
//!  8. `rizer_companion:update_anchor/2` [RequireAnchor only]

use std::time::Duration;

use rizer_companion_beams::COMPANION_PROTOCOL_VSN;
use rizer_cover_live::{
    AnchorPolicy, CoverConfig, CoverPath, CoverSession, CoverageMode, ModuleFilter,
};
use rizer_erldist::DistMessage;
use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom_term, charlist, mock_rpc, ok_reply, proper_list};
use rizer_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_millis(200);

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn make_pid() -> Pid {
    Pid::new(a("target@127.0.0.1"), 42, 0, 1)
}

/// Build the RequireAnchor begin replies in the correct order:
/// 1. coverage_support -> true
/// 2. system_info -> "27" charlist
/// 3. load_binary -> `{module, rizer_companion}`
/// 4. version -> COMPANION_PROTOCOL_VSN
/// 5. install_anchor -> `{ok, AnchorPid}`
/// 6. erlang:loaded -> `[my_worker]`
/// 7. set_coverage_mode -> previous mode atom
/// 8. update_anchor -> ok
fn require_anchor_begin_replies(anchor_pid: &Pid) -> Vec<Term> {
    vec![
        // 1. code:coverage_support/0 -> true
        atom_term("true"),
        // 2. erlang:system_info(otp_release) -> "27" charlist
        charlist("27"),
        // 3. code:load_binary -> {module, rizer_companion}
        Term::Tuple(vec![atom_term("module"), atom_term("rizer_companion")]),
        // 4. rizer_companion:version/0 -> COMPANION_PROTOCOL_VSN
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // 5. rizer_companion:install_anchor/2 -> {ok, AnchorPid}
        ok_reply(Term::Pid(anchor_pid.clone())),
        // 6. erlang:loaded/0 -> [my_worker]
        proper_list(vec![atom_term("my_worker")]),
        // 7. code:set_coverage_mode/1 -> previous mode (some atom)
        atom_term("none"),
        // 8. rizer_companion:update_anchor/2 -> ok
        atom_term("ok"),
    ]
}

/// Build the NoAnchor begin replies:
/// 1. coverage_support -> true
/// 2. erlang:loaded -> [my_worker]
/// 3. code:set_coverage_mode -> previous mode
fn no_anchor_begin_replies() -> Vec<Term> {
    vec![
        // 1. code:coverage_support/0 -> true
        atom_term("true"),
        // 2. erlang:loaded/0 -> [my_worker]
        proper_list(vec![atom_term("my_worker")]),
        // 3. code:set_coverage_mode/1 -> previous mode atom
        atom_term("none"),
    ]
}

fn get_coverage_reply_for(fname: &str, arity: u32, count: u64) -> Term {
    // OTP returns a bare proper list: [{{FName, Arity}, true | integer()}]
    // Function mode uses booleans; we always script `true` for hit (count > 0)
    // or `false` for zero in mock tests.
    let key = Term::Tuple(vec![atom_term(fname), Term::Integer(arity as i32)]);
    let value = if count > 0 {
        atom_term("true")
    } else {
        atom_term("false")
    };
    let item = Term::Tuple(vec![key, value]);
    proper_list(vec![item])
}

fn reset_ok() -> Term {
    atom_term("ok")
}

fn cleanup_ok() -> Term {
    atom_term("ok")
}

/// Extract `(module, function)` atom strings from a `DistMessage::RegSend` RPC envelope.
fn extract_mf(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "envelope must be sent to rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    assert!(
        envelope.len() >= 3,
        "envelope should have at least 3 elements"
    );
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request element should be a tuple");
    };
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M should be an atom, got: {:?}", request[1]);
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F should be an atom, got: {:?}", request[2]);
    };
    (m.as_str().to_owned(), f.as_str().to_owned())
}

// ---------------------------------------------------------------------------
// Happy path: RequireAnchor, Function mode, one module
// ---------------------------------------------------------------------------

#[test]
fn begin_sends_coverage_support_then_anchor_install_then_native_setup() {
    let pid = make_pid();
    let replies = require_anchor_begin_replies(&pid);
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let session =
        CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin should succeed");

    let msgs = sent.borrow();
    // 1 coverage_support + 4 anchor + 1 loaded + 1 set_coverage_mode + 1 update_anchor = 8
    assert_eq!(msgs.len(), 8, "expected 8 RPCs, got {}", msgs.len());

    let (m0, f0) = extract_mf(&msgs[0]);
    assert_eq!(m0, "code");
    assert_eq!(f0, "coverage_support");

    let (m1, f1) = extract_mf(&msgs[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "system_info");

    let (m2, f2) = extract_mf(&msgs[2]);
    assert_eq!(m2, "code");
    assert_eq!(f2, "load_binary");

    let (m3, f3) = extract_mf(&msgs[3]);
    assert_eq!(m3, "rizer_companion");
    assert_eq!(f3, "version");

    let (m4, f4) = extract_mf(&msgs[4]);
    assert_eq!(m4, "rizer_companion");
    assert_eq!(f4, "install_anchor");

    let (m5, f5) = extract_mf(&msgs[5]);
    assert_eq!(m5, "erlang");
    assert_eq!(f5, "loaded");

    let (m6, f6) = extract_mf(&msgs[6]);
    assert_eq!(m6, "code");
    assert_eq!(f6, "set_coverage_mode");

    let (m7, f7) = extract_mf(&msgs[7]);
    assert_eq!(m7, "rizer_companion");
    assert_eq!(f7, "update_anchor");

    // Confirm resolved path.
    assert!(matches!(session.path(), CoverPath::Native));
}

#[test]
fn snapshot_sends_get_coverage_per_module() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // snapshot: one get_coverage reply for my_worker
    replies.push(get_coverage_reply_for("run", 0, 5));

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");

    let snap = session.snapshot(TIMEOUT).expect("snapshot");

    let msgs = sent.borrow();
    // 8 begin + 1 snapshot
    assert_eq!(msgs.len(), 9, "expected 9 RPCs, got {}", msgs.len());
    let (ms, fs) = extract_mf(&msgs[8]);
    assert_eq!(ms, "code");
    assert_eq!(fs, "get_coverage");

    // Snapshot should carry the module data.
    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].module.as_str(), "my_worker");
    assert_eq!(snap.modules[0].functions.len(), 1);
    assert!(snap.modules[0].functions[0].clauses[0].hit);
}

#[test]
fn reset_sends_reset_coverage_per_module() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // reset: one reset reply
    replies.push(reset_ok());

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");

    session.reset(TIMEOUT).expect("reset");

    let msgs = sent.borrow();
    // 8 begin + 1 reset
    assert_eq!(msgs.len(), 9, "expected 9 RPCs, got {}", msgs.len());
    let (mr, fr) = extract_mf(&msgs[8]);
    assert_eq!(mr, "code");
    assert_eq!(fr, "reset_coverage");
}

#[test]
fn snapshot_and_reset_sends_get_then_reset() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // snapshot_and_reset: get_coverage then reset_coverage
    replies.push(get_coverage_reply_for("run", 0, 3));
    replies.push(reset_ok());

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");

    let snap = session
        .snapshot_and_reset(TIMEOUT)
        .expect("snapshot_and_reset");

    let msgs = sent.borrow();
    // 8 begin + 1 get_coverage + 1 reset_coverage
    assert_eq!(msgs.len(), 10, "expected 10 RPCs, got {}", msgs.len());
    let (m8, f8) = extract_mf(&msgs[8]);
    assert_eq!(m8, "code");
    assert_eq!(f8, "get_coverage");
    let (m9, f9) = extract_mf(&msgs[9]);
    assert_eq!(m9, "code");
    assert_eq!(f9, "reset_coverage");

    assert!(!snap.modules.is_empty());
}

#[test]
fn end_sends_final_snapshot_and_cleanup_anchor() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // end: get_coverage + cleanup_anchor
    replies.push(get_coverage_reply_for("run", 0, 1));
    replies.push(cleanup_ok());

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");

    let _snap = session.end(TIMEOUT).expect("end");

    let msgs = sent.borrow();
    // 8 begin + 1 get_coverage + 1 cleanup_anchor
    assert_eq!(msgs.len(), 10, "expected 10 RPCs, got {}", msgs.len());
    let (m8, f8) = extract_mf(&msgs[8]);
    assert_eq!(m8, "code");
    assert_eq!(f8, "get_coverage");
    let (m9, f9) = extract_mf(&msgs[9]);
    assert_eq!(m9, "rizer_companion");
    assert_eq!(f9, "cleanup_anchor");
}

// ---------------------------------------------------------------------------
// Drop without end() -- best-effort cleanup_anchor
// ---------------------------------------------------------------------------

#[test]
fn drop_without_end_emits_cleanup_anchor_when_anchor_pid_is_some() {
    let pid = make_pid();
    let replies = require_anchor_begin_replies(&pid);

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    {
        let _session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
        // Drop fires here without calling end().
    }

    let msgs = sent.borrow();
    // 8 begin + 1 cleanup_anchor from Drop
    assert!(
        msgs.len() >= 9,
        "expected at least 9 RPCs (8 begin + 1 drop cleanup), got {}",
        msgs.len()
    );
    // The last message should be the cleanup_anchor fire-and-forget.
    let (mlast, flast) = extract_mf(&msgs[8]);
    assert_eq!(mlast, "rizer_companion");
    assert_eq!(flast, "cleanup_anchor");
}

// ---------------------------------------------------------------------------
// NoAnchor path: no anchor RPCs, 3 RPCs total for begin
// ---------------------------------------------------------------------------

#[test]
fn no_anchor_begin_issues_no_install_rpcs() {
    let mut replies = no_anchor_begin_replies();
    // snapshot
    replies.push(get_coverage_reply_for("run", 0, 0));

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let mut session =
        CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin NoAnchor");

    let _ = session.snapshot(TIMEOUT).expect("snapshot");

    let msgs = sent.borrow();
    // 3 begin (coverage_support + loaded + set_coverage_mode) + 1 snapshot
    assert_eq!(
        msgs.len(),
        4,
        "NoAnchor: expected 4 RPCs, got {}",
        msgs.len()
    );

    let (m0, f0) = extract_mf(&msgs[0]);
    assert_eq!(m0, "code");
    assert_eq!(f0, "coverage_support");

    let (m1, f1) = extract_mf(&msgs[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "loaded");

    let (m2, f2) = extract_mf(&msgs[2]);
    assert_eq!(m2, "code");
    assert_eq!(f2, "set_coverage_mode");

    let (m3, f3) = extract_mf(&msgs[3]);
    assert_eq!(m3, "code");
    assert_eq!(f3, "get_coverage");
}

// ---------------------------------------------------------------------------
// Anchor pid stashed and flows through to cleanup on end
// ---------------------------------------------------------------------------

#[test]
fn anchor_pid_stashed_flows_to_cleanup_on_end() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // end: get_coverage + cleanup_anchor
    replies.push(get_coverage_reply_for("run", 0, 0));
    replies.push(cleanup_ok());

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    session.end(TIMEOUT).expect("end");

    let msgs = sent.borrow();
    // Verify cleanup_anchor was actually sent (anchor_pid flowed through).
    let last_mf = extract_mf(msgs.last().unwrap());
    assert_eq!(last_mf.0, "rizer_companion");
    assert_eq!(last_mf.1, "cleanup_anchor");
}
