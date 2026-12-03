use std::collections::VecDeque;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom_term, charlist, mock_rpc, ok_reply, proper_list,
};
use erly_beam::companion::COMPANION_PROTOCOL_VSN;
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::cover::blocking::{
    AnchorPolicy, CoverClientError, CoverConfig, CoverPath, CoverSession, CoverageMode,
    ModuleFilter,
};
use erly_symbols::{Atom, Pid, Ref};

const TIMEOUT: Duration = Duration::from_millis(200);
/// Sized for the companion's action-scaled `cleanup_anchor` reply window:
/// `end` rejects shorter timeouts before dispatch, so anchored-end tests
/// pass a generous value (mirroring the anchor suite's convention).
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(60);

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn make_pid() -> Pid {
    Pid::new(a("target@127.0.0.1"), 42, 0, 1)
}

/// The owner reference the scripted companion hands out for `bool_ops`.
fn owner_ref() -> Ref {
    Ref::new(a("target@127.0.0.1"), 1, &[11, 12, 13]).unwrap()
}

/// Build the RequireAnchor begin replies. Per F-0006 (probe-first
/// ordering), `Anchor::install` probes `version/0` BEFORE loading; the
/// "companion already loaded" path is the shorter one and scripts here
/// for stability.
///
/// 1. coverage_support -> true
/// 2. system_info -> "27" charlist
/// 3. version -> COMPANION_PROTOCOL_VSN (companion already loaded)
/// 4. install_anchor -> `{ok, AnchorPid}`
/// 5. erlang:loaded -> `[my_worker]`
/// 6. set_coverage_mode -> previous mode atom
/// 7. update_anchor -> ok
fn require_anchor_begin_replies(anchor_pid: &Pid) -> Vec<Term> {
    vec![
        // 1. code:coverage_support/0 -> true
        atom_term("true"),
        // 2. erlang:system_info(otp_release) -> "27" charlist
        charlist("27"),
        // 3. erly_companion:version/0 -> COMPANION_PROTOCOL_VSN
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // 4. erly_companion:install_anchor/2 -> {ok, AnchorPid}
        ok_reply(Term::Pid(anchor_pid.clone())),
        // 5. erlang:loaded/0 -> [my_worker]
        proper_list(vec![atom_term("my_worker")]),
        // 6. code:set_coverage_mode/1 -> previous mode (some atom)
        atom_term("none"),
        // 7. erly_companion:update_anchor/2 -> ok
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

/// Extract the RPC argument list from a `DistMessage::RegSend` envelope.
///
/// Companion of [`extract_mf`]: the envelope's request tuple is
/// `{call, M, F, Args, ...}`, so this returns the elements of `Args`.
fn extract_args(msg: &DistMessage) -> Vec<Term> {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request element should be a tuple");
    };
    assert!(request.len() >= 4, "request should carry an args element");
    match &request[3] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil), "args must be proper");
            elements.clone()
        }
        Term::Nil => vec![],
        other => panic!("expected args list, got {other:?}"),
    }
}

/// Extract the encoded cleanup-action list from an
/// `erly_companion:update_anchor(Pid, Actions)` RPC.
fn extract_update_anchor_actions(msg: &DistMessage) -> Vec<Term> {
    let (m, f) = extract_mf(msg);
    assert_eq!(
        (m.as_str(), f.as_str()),
        ("erly_companion", "update_anchor")
    );
    let args = extract_args(msg);
    assert_eq!(args.len(), 2, "update_anchor/2 takes (Pid, Actions)");
    match &args[1] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            elements.clone()
        }
        Term::Nil => vec![],
        other => panic!("expected action list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Cleanup-action registration is per resolved path
// ---------------------------------------------------------------------------

/// The form-patch path's teardown is `erly_companion:cover_uncover/2`, which
/// reloads the original object code the companion kept for the session's
/// owner. So `begin` hands the companion exactly the bytes
/// `code:get_object_code/1` returned plus the anchor, and registers one
/// `{cover_uncover, Module, Owner}` per instrumented module with the owner
/// the companion returned.
///
/// OTP's `cover` cannot do this teardown: `cover:stop/1` takes a node, and
/// it exports no per-module uncover at all.
#[test]
fn fp_begin_registers_cover_uncover_per_module_with_its_owner() {
    let pid = make_pid();
    let replies = fp_require_anchor_begin_replies(&pid);
    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: true,
    };

    let _session =
        CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin should succeed");

    let msgs = sent.lock().unwrap();
    let instrument = msgs
        .iter()
        .find(|m| extract_mf(m).1 == "cover_instrument")
        .expect("cover_instrument sent");
    let args = extract_args(instrument);
    assert!(
        matches!(&args[3], Term::Binary(bytes) if bytes.as_slice() == BOOL_OPS_BEAM),
        "the start must carry the original .beam bytes verbatim"
    );
    assert!(
        matches!(&args[4], Term::Pid(anchor) if anchor == &pid),
        "the start must name the anchor so the teardown is registered at publication"
    );

    let actions = extract_update_anchor_actions(msgs.last().expect("at least one RPC"));
    assert_eq!(actions.len(), 1, "one action per instrumented module");

    match &actions[0] {
        Term::Tuple(elems) if elems.len() == 3 => {
            assert!(matches!(&elems[0], Term::Atom(t) if t.as_str() == "cover_uncover"));
            assert!(matches!(&elems[1], Term::Atom(m) if m.as_str() == "bool_ops"));
            assert!(
                matches!(&elems[2], Term::Reference(owner) if owner == &owner_ref()),
                "action must carry the companion's owner, got {:?}",
                elems[2]
            );
        }
        other => panic!("expected {{cover_uncover, M, Owner}}, got {other:?}"),
    }
}

/// The native path is `code:set_coverage_mode/1`, which is node-global and
/// only affects code loaded after the call: one call sets the default mode
/// and one call resets it. So `begin` registers exactly one bare
/// `set_coverage_mode_none` action regardless of how many modules the
/// filter resolved to -- not one action per module.
#[test]
fn native_begin_registers_one_set_coverage_mode_none() {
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

    let _session =
        CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin should succeed");

    let msgs = sent.lock().unwrap();
    let actions = extract_update_anchor_actions(msgs.last().expect("at least one RPC"));
    assert_eq!(
        actions.len(),
        1,
        "native teardown is node-global, not per-module"
    );
    assert!(
        matches!(&actions[0], Term::Atom(t) if t.as_str() == "set_coverage_mode_none"),
        "expected bare set_coverage_mode_none atom, got {:?}",
        actions[0]
    );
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

    let msgs = sent.lock().unwrap();
    // 1 coverage_support + 3 anchor (probe-first, companion already loaded)
    // + 1 loaded + 1 set_coverage_mode + 1 update_anchor = 7
    assert_eq!(msgs.len(), 7, "expected 7 RPCs, got {}", msgs.len());

    let (m0, f0) = extract_mf(&msgs[0]);
    assert_eq!(m0, "code");
    assert_eq!(f0, "coverage_support");

    let (m1, f1) = extract_mf(&msgs[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "system_info");

    let (m2, f2) = extract_mf(&msgs[2]);
    assert_eq!(m2, "erly_companion");
    assert_eq!(f2, "version");

    let (m3, f3) = extract_mf(&msgs[3]);
    assert_eq!(m3, "erly_companion");
    assert_eq!(f3, "install_anchor");

    let (m4, f4) = extract_mf(&msgs[4]);
    assert_eq!(m4, "erlang");
    assert_eq!(f4, "loaded");

    let (m5, f5) = extract_mf(&msgs[5]);
    assert_eq!(m5, "code");
    assert_eq!(f5, "set_coverage_mode");

    let (m6, f6) = extract_mf(&msgs[6]);
    assert_eq!(m6, "erly_companion");
    assert_eq!(f6, "update_anchor");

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

    let msgs = sent.lock().unwrap();
    // 7 begin + 1 snapshot
    assert_eq!(msgs.len(), 8, "expected 8 RPCs, got {}", msgs.len());
    let (ms, fs) = extract_mf(&msgs[7]);
    assert_eq!(ms, "code");
    assert_eq!(fs, "get_coverage");

    // Snapshot should carry the module data.
    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].module.as_str(), "my_worker");
    assert_eq!(snap.modules[0].functions.len(), 1);
    // Function mode populates `hit` at the function level (no per-clause
    // dimension in OTP's native function BIF).
    assert_eq!(snap.modules[0].functions[0].hit, Some(true));
    assert!(snap.modules[0].functions[0].clauses.is_empty());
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

    let msgs = sent.lock().unwrap();
    // 7 begin + 1 reset
    assert_eq!(msgs.len(), 8, "expected 8 RPCs, got {}", msgs.len());
    let (mr, fr) = extract_mf(&msgs[7]);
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

    let msgs = sent.lock().unwrap();
    // 7 begin + 1 get_coverage + 1 reset_coverage
    assert_eq!(msgs.len(), 9, "expected 9 RPCs, got {}", msgs.len());
    let (m7, f7) = extract_mf(&msgs[7]);
    assert_eq!(m7, "code");
    assert_eq!(f7, "get_coverage");
    let (m8, f8) = extract_mf(&msgs[8]);
    assert_eq!(m8, "code");
    assert_eq!(f8, "reset_coverage");

    assert!(!snap.modules.is_empty());
}

#[test]
fn end_sends_final_snapshot_and_cleanup_anchor() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // end: the anchor recipe is the single teardown path, so only the
    // final get_coverage snapshot and cleanup_anchor run.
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

    // Sized for the companion's action-scaled cleanup reply window: a
    // shorter timeout is rejected before dispatch (the peer could not
    // answer in time and Drop would re-dispatch the same cleanup).
    let _snap = session.end(CLEANUP_TIMEOUT).expect("end");

    let msgs = sent.lock().unwrap();
    // 7 begin + 1 get_coverage + 1 cleanup_anchor
    assert_eq!(msgs.len(), 9, "expected 9 RPCs, got {}", msgs.len());
    let (m7, f7) = extract_mf(&msgs[7]);
    assert_eq!(m7, "code");
    assert_eq!(f7, "get_coverage");
    let (m8, f8) = extract_mf(&msgs[8]);
    assert_eq!(m8, "erly_companion");
    assert_eq!(f8, "cleanup_anchor");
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

    let msgs = sent.lock().unwrap();
    // 7 begin + 1 cleanup_anchor from Drop
    assert!(
        msgs.len() >= 8,
        "expected at least 8 RPCs (7 begin + 1 drop cleanup), got {}",
        msgs.len()
    );
    // The last message should be the cleanup_anchor fire-and-forget.
    let (mlast, flast) = extract_mf(&msgs[7]);
    assert_eq!(mlast, "erly_companion");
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

    let msgs = sent.lock().unwrap();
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
    // end: the registered anchor recipe is the one authoritative teardown,
    // so only get_coverage (final snapshot) and cleanup_anchor run.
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
    // Sized for the companion's action-scaled cleanup reply window.
    session.end(CLEANUP_TIMEOUT).expect("end");

    let msgs = sent.lock().unwrap();
    // Verify cleanup_anchor was actually sent (anchor_pid flowed through)
    // and that no direct set_coverage_mode(none) accompanied it: the
    // recipe is the single teardown path.
    let mfs: Vec<(String, String)> = msgs.iter().map(extract_mf).collect();
    let after_snapshot = &mfs[mfs.len() - 2..];
    assert_eq!(
        after_snapshot,
        &[
            ("code".to_owned(), "get_coverage".to_owned()),
            ("erly_companion".to_owned(), "cleanup_anchor".to_owned()),
        ],
        "anchored end must issue only the snapshot and the recipe cleanup; got {mfs:?}"
    );
}

// ---------------------------------------------------------------------------
// Form-patch lifecycle tests (B3)
//
// Uses `bool_ops.beam` from erly-erl-rewrite/tests/fixtures/ as the module
// fixture: compiled with +debug_info, has 3 functions (1 clause each) = 3
// sites in Function mode.
//
// The mock scripts the entire RPC envelope; real `.beam` bytes are fed through
// the instrument pipeline (no mocking of the Rust-side AST work).
// ---------------------------------------------------------------------------

/// `bool_ops.beam` compiled with +debug_info from the erl-rewrite fixture set.
/// Module atom: `bool_ops`.  3 functions, 1 clause each = 3 sites in Function mode.
static BOOL_OPS_BEAM: &[u8] =
    include_bytes!("../../../../erly-syntax/tests/fixtures/bool_ops.beam");

/// Build the `code:get_object_code/1` reply: `{bool_ops, <<Beam>>, "/bool_ops.beam"}`.
fn get_object_code_reply(module: &str, beam: &[u8]) -> Term {
    Term::Tuple(vec![
        atom_term(module),
        Term::Binary(beam.to_vec()),
        Term::Binary(format!("/tmp/{module}.beam").into_bytes()),
    ])
}

/// Build `erly_companion:cover_instrument/5` reply: `{ok, Owner}`.
fn cover_instrument_ok() -> Term {
    ok_reply(Term::Reference(owner_ref()))
}

/// Build `erly_companion:cover_read/2` reply: `{ok, [0; n]}`.
///
/// The companion answers exactly one counter per site, and `bool_ops` has
/// three sites in Function mode.
fn cover_read_zeros() -> Term {
    let zeros: Vec<Term> = (0..3).map(|_| Term::SmallInteger(0)).collect();
    ok_reply(proper_list(zeros))
}

/// Build `erly_companion:cover_uncover/2` reply: `ok`.
fn cover_uncover_ok() -> Term {
    atom_term("ok")
}

/// Build the NoAnchor FormPatch begin replies for one module (bool_ops):
///  1. erlang:loaded -> [bool_ops]
///  2. code:get_object_code -> {bool_ops, Beam, Path}
///  3. erly_companion:cover_instrument -> {ok, Owner}
fn fp_no_anchor_begin_replies() -> Vec<Term> {
    vec![
        proper_list(vec![atom_term("bool_ops")]),
        get_object_code_reply("bool_ops", BOOL_OPS_BEAM),
        cover_instrument_ok(),
    ]
}

/// Build the RequireAnchor FormPatch begin replies for one module (bool_ops).
/// Per F-0006 (probe-first ordering), the install path scripts the
/// "companion already loaded" branch (3 anchor RPCs, no load_binary):
///
///  1. system_info(otp_release) -> "27"
///  2. erly_companion:version -> COMPANION_PROTOCOL_VSN
///  3. erly_companion:install_anchor -> {ok, AnchorPid}
///  4. erlang:loaded -> [bool_ops]
///  5. erlang:function_exported -> true (companion probe)
///  6. code:get_object_code -> {bool_ops, Beam, Path}
///  7. erly_companion:cover_instrument -> {ok, Owner}
///  8. erly_companion:update_anchor -> ok
fn fp_require_anchor_begin_replies(anchor_pid: &Pid) -> Vec<Term> {
    vec![
        // 1. erlang:system_info(otp_release) -> "27"
        charlist("27"),
        // 2. erly_companion:version -> COMPANION_PROTOCOL_VSN
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        // 3. erly_companion:install_anchor -> {ok, AnchorPid}
        ok_reply(Term::Pid(anchor_pid.clone())),
        // 4. erlang:loaded -> [bool_ops]
        proper_list(vec![atom_term("bool_ops")]),
        // 5. erlang:function_exported(erly_companion, cover_instrument, 5) -> true
        atom_term("true"),
        // 6. code:get_object_code -> {bool_ops, Beam, Path}
        get_object_code_reply("bool_ops", BOOL_OPS_BEAM),
        // 7. erly_companion:cover_instrument -> {ok, Owner}
        cover_instrument_ok(),
        // 8. erly_companion:update_anchor -> ok
        atom_term("ok"),
    ]
}

// ---------------------------------------------------------------------------
// B3-1: FormPatch NoAnchor begin sends correct RPC sequence
// ---------------------------------------------------------------------------

#[test]
fn fp_begin_no_anchor_sends_get_object_code_then_cover_instrument() {
    let replies = fp_no_anchor_begin_replies();

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: false,
    };

    let session =
        CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin should succeed");

    let msgs = sent.lock().unwrap();
    // 1 loaded + 1 get_object_code + 1 cover_instrument = 3
    assert_eq!(msgs.len(), 3, "expected 3 RPCs, got {}", msgs.len());

    let (m0, f0) = extract_mf(&msgs[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "loaded");

    let (m1, f1) = extract_mf(&msgs[1]);
    assert_eq!(m1, "code");
    assert_eq!(f1, "get_object_code");

    let (m2, f2) = extract_mf(&msgs[2]);
    assert_eq!(m2, "erly_companion");
    assert_eq!(f2, "cover_instrument");
    assert!(
        matches!(&extract_args(&msgs[2])[4], Term::Atom(none) if none.as_str() == "undefined"),
        "an unanchored start names no anchor"
    );

    assert!(matches!(session.path(), CoverPath::FormPatch));
}

// ---------------------------------------------------------------------------
// B3-2: FormPatch RequireAnchor begin includes companion probe
// ---------------------------------------------------------------------------

#[test]
fn fp_begin_require_anchor_sends_probe_then_get_object_code() {
    let pid = make_pid();
    let replies = fp_require_anchor_begin_replies(&pid);

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: true,
    };

    let session =
        CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin should succeed");

    let msgs = sent.lock().unwrap();
    // 3 anchor RPCs (probe-first, companion already loaded) + 1 loaded
    // + 1 function_exported + 1 get_object_code + 1 cover_instrument
    // + 1 update_anchor = 8
    assert_eq!(msgs.len(), 8, "expected 8 RPCs, got {}", msgs.len());

    // msg[4] = function_exported (companion probe)
    let (m4, f4) = extract_mf(&msgs[4]);
    assert_eq!(m4, "erlang");
    assert_eq!(f4, "function_exported");

    // msg[5] = get_object_code
    let (m5, f5) = extract_mf(&msgs[5]);
    assert_eq!(m5, "code");
    assert_eq!(f5, "get_object_code");

    // msg[6] = cover_instrument
    let (m6, f6) = extract_mf(&msgs[6]);
    assert_eq!(m6, "erly_companion");
    assert_eq!(f6, "cover_instrument");

    // msg[7] = update_anchor
    let (m7, f7) = extract_mf(&msgs[7]);
    assert_eq!(m7, "erly_companion");
    assert_eq!(f7, "update_anchor");

    assert!(matches!(session.path(), CoverPath::FormPatch));
}

// ---------------------------------------------------------------------------
// B3-3: FormPatch snapshot sends cover_read
// ---------------------------------------------------------------------------

#[test]
fn fp_snapshot_sends_cover_read_per_module() {
    let mut replies = fp_no_anchor_begin_replies();
    replies.push(cover_read_zeros());

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: false,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    let snap = session.snapshot(TIMEOUT).expect("snapshot");

    let msgs = sent.lock().unwrap();
    // 3 begin + 1 cover_read
    assert_eq!(msgs.len(), 4, "expected 4 RPCs, got {}", msgs.len());

    let (ms, fs) = extract_mf(&msgs[3]);
    assert_eq!(ms, "erly_companion");
    assert_eq!(fs, "cover_read");

    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].module.as_str(), "bool_ops");
    assert!(matches!(snap.path_used, CoverPath::FormPatch));
}

// ---------------------------------------------------------------------------
// B3-4: FormPatch reset sends cover_reset (reload = zero counters)
// ---------------------------------------------------------------------------

#[test]
fn fp_reset_sends_cover_reset_per_module_with_its_owner() {
    let mut replies = fp_no_anchor_begin_replies();
    replies.push(atom_term("ok")); // reset reloads

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: false,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    session.reset(TIMEOUT).expect("reset");

    let msgs = sent.lock().unwrap();
    // 3 begin + 1 cover_reset
    assert_eq!(msgs.len(), 4, "expected 4 RPCs, got {}", msgs.len());

    let (mr, fr) = extract_mf(&msgs[3]);
    assert_eq!(mr, "erly_companion");
    assert_eq!(fr, "cover_reset");
    assert!(
        matches!(&extract_args(&msgs[3])[3], Term::Reference(owner) if owner == &owner_ref()),
        "reset must name the session's owner"
    );
}

// ---------------------------------------------------------------------------
// B3-5: FormPatch end sends cover_read then cover_uncover
// ---------------------------------------------------------------------------

#[test]
fn fp_end_sends_cover_read_then_cover_uncover() {
    let mut replies = fp_no_anchor_begin_replies();
    replies.push(cover_read_zeros()); // end snapshot
    replies.push(cover_uncover_ok()); // end uncover

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: false,
    };

    let session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    let _snap = session.end(TIMEOUT).expect("end");

    let msgs = sent.lock().unwrap();
    // 3 begin + 1 cover_read + 1 cover_uncover
    assert_eq!(msgs.len(), 5, "expected 5 RPCs, got {}", msgs.len());

    let (m3, f3) = extract_mf(&msgs[3]);
    assert_eq!(m3, "erly_companion");
    assert_eq!(f3, "cover_read");

    let (m4, f4) = extract_mf(&msgs[4]);
    assert_eq!(m4, "erly_companion");
    assert_eq!(f4, "cover_uncover");
    assert!(
        matches!(&extract_args(&msgs[4])[1], Term::Reference(owner) if owner == &owner_ref()),
        "uncover must name the session's owner"
    );
}

// ---------------------------------------------------------------------------
// B3-6: FormPatch drop without end fires best-effort cover_uncover
// ---------------------------------------------------------------------------

#[test]
fn fp_drop_without_end_fires_cover_uncover() {
    let replies = fp_no_anchor_begin_replies();

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: false,
    };

    {
        let _session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
        // Drop fires here without calling end().
    }

    let msgs = sent.lock().unwrap();
    // 3 begin + 1 cover_uncover from Drop (fire-and-forget)
    assert!(
        msgs.len() >= 4,
        "expected at least 4 RPCs (3 begin + 1 drop cover_uncover), got {}",
        msgs.len()
    );
    let (mlast, flast) = extract_mf(&msgs[3]);
    assert_eq!(mlast, "erly_companion");
    assert_eq!(flast, "cover_uncover");
}

// ---------------------------------------------------------------------------
// M3: FormPatch begin respects the companion's ownership refusal
// ---------------------------------------------------------------------------

#[test]
fn fp_begin_already_covered_when_the_companion_refuses() {
    // The companion's start refuses a module another session owns.
    let replies = vec![
        proper_list(vec![atom_term("bool_ops")]),
        get_object_code_reply("bool_ops", BOOL_OPS_BEAM),
        Term::Tuple(vec![atom_term("error"), atom_term("already_covered")]),
    ];

    let (adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: false,
    };

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    match result {
        Err(CoverClientError::AlreadyCovered { module }) => {
            assert_eq!(module.as_str(), "bool_ops");
        }
        Ok(_) => panic!("begin must refuse an already-instrumented module"),
        Err(other) => panic!("expected AlreadyCovered, got {other:?}"),
    }

    // The refusal published nothing, so nothing is uncovered.
    let msgs = sent.lock().unwrap();
    assert!(
        msgs.iter().all(|m| extract_mf(m).1 != "cover_uncover"),
        "a refused start must not be uncovered"
    );
}

/// Without an anchor, a start whose reply is lost has an unknown outcome:
/// `begin` reports it and sends no `cover_uncover`, which would reload code
/// on the peer even if nothing had been instrumented.
#[test]
fn fp_begin_lost_unanchored_start_reports_uncertainty_without_uncover() {
    let replies = vec![
        proper_list(vec![atom_term("bool_ops")]),
        get_object_code_reply("bool_ops", BOOL_OPS_BEAM),
    ];
    let (adapter, sent) = MockAdapter::replies_then_drop(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: false,
    };

    match CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT) {
        Err(CoverClientError::InstrumentationUncertain { module, .. }) => {
            assert_eq!(module.as_str(), "bool_ops");
        }
        Ok(_) => panic!("begin must fail when the start reply is lost"),
        Err(other) => panic!("expected InstrumentationUncertain, got {other:?}"),
    }
    let msgs = sent.lock().unwrap();
    let functions: Vec<String> = msgs.iter().map(|m| extract_mf(m).1).collect();
    assert_eq!(
        functions,
        ["loaded", "get_object_code", "cover_instrument"],
        "nothing may follow the lost start"
    );
}

// ---------------------------------------------------------------------------
// Partial-failure cleanup: anchor leak prevention
// ---------------------------------------------------------------------------

/// If a post-anchor-install step fails (e.g. `erlang:loaded/0` returns an
/// unexpected shape), `begin` must attempt `cleanup_anchor_now` before
/// returning the original error. Without the fix, the anchor process leaks
/// on the remote node because `Self` is never constructed so `Drop` never
/// fires.
#[test]
fn begin_cleans_up_anchor_when_query_loaded_modules_fails() {
    let pid = make_pid();

    // Script:
    //  1. coverage_support -> true  (probe succeeds, path resolves to Native)
    //  2. system_info -> "27"       \ anchor install
    //  3. version -> VSN            |
    //  4. install_anchor -> {ok, P} / stashed anchor_pid is now Some((pid, 0))
    //  5. erlang:loaded/0 -> integer 42  <- wrong shape; triggers UnexpectedReply
    //  6. cleanup_anchor is sent here by begin's error path
    let replies = vec![
        // coverage_support
        atom_term("true"),
        // anchor install (probe-first, companion already loaded)
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // erlang:loaded/0 -> wrong shape (must be a list of atoms)
        Term::Integer(42),
        // cleanup_anchor reply (begin's error path sends this)
        atom_term("ok"),
    ];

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

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);

    // begin must return the original setup error, not succeed.
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("begin must fail when erlang:loaded/0 returns wrong shape"),
    };
    assert!(
        matches!(err, CoverClientError::UnexpectedReply { .. }),
        "error must be UnexpectedReply from erlang:loaded/0, got {err:?}"
    );

    let msgs = sent.lock().unwrap();
    // 1 coverage_support + 3 anchor + 1 loaded (fails) + 1 cleanup_anchor = 6
    // The cleanup is the last sent message.
    assert!(
        msgs.len() >= 6,
        "expected at least 6 messages (4 begin + 1 failed loaded + 1 cleanup), got {}",
        msgs.len()
    );

    // The last RPC must be cleanup_anchor (sent by the error path in begin).
    let (mlast, flast) = extract_mf(msgs.last().unwrap());
    assert_eq!(mlast, "erly_companion", "cleanup must go to erly_companion");
    assert_eq!(
        flast, "cleanup_anchor",
        "must send cleanup_anchor on partial failure"
    );
}

// ---------------------------------------------------------------------------
// Rollback after failed anchor registration (native path)
// ---------------------------------------------------------------------------

/// When `update_anchor` fails after the instrumentation already ran, the
/// just-applied coverage mode must be torn down directly, best-effort,
/// before `begin` returns: the anchor's registered recipe cannot be relied
/// on because the update may never have reached the peer. The direct
/// `set_coverage_mode(none)` fires between the failed update and begin's
/// anchor cleanup.
#[test]
fn begin_failed_anchor_update_teardowns_instrumentation_directly() {
    let pid = make_pid();

    let badrpc = |reason: &str| Term::Tuple(vec![atom_term("badrpc"), atom_term(reason)]);

    // Script:
    //  1. coverage_support -> true
    //  2-4. anchor install (probe-first, companion already loaded)
    //  5. erlang:loaded -> [my_worker]
    //  6. set_coverage_mode -> previous mode "function"  (instrumentation applied)
    //  7. update_anchor -> {badrpc, nodedown}            <- registration fails
    //  8. set_coverage_mode(none) -> "none"              <- direct rollback
    //  9. cleanup_anchor -> ok                           <- begin's anchor cleanup
    let replies = vec![
        atom_term("true"),
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        proper_list(vec![atom_term("my_worker")]),
        atom_term("function"),
        badrpc("nodedown"),
        atom_term("none"),
        atom_term("ok"),
    ];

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

    let result = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT);
    let Err(err) = result else {
        panic!("begin must fail when update_anchor returns a badrpc envelope");
    };
    assert!(
        matches!(err, CoverClientError::BadRpc { .. }),
        "expected begin to surface the update_anchor BadRpc, got {err:?}"
    );

    let msgs = sent.lock().unwrap();
    let mfs: Vec<(String, String)> = msgs.iter().map(extract_mf).collect();
    // ... loaded, set_coverage_mode (step 6), update_anchor (fails),
    // set_coverage_mode (direct rollback), cleanup_anchor (begin's branch).
    let find_from = |start: usize, module: &str, function: &str| -> usize {
        mfs[start..]
            .iter()
            .position(|(m, f)| m == module && f == function)
            .map(|i| i + start)
            .unwrap_or_else(|| {
                panic!("expected {module}:{function} after index {start}; got {mfs:?}")
            })
    };
    let update_idx = find_from(0, "erly_companion", "update_anchor");
    let rollback_idx = find_from(update_idx + 1, "code", "set_coverage_mode");
    let cleanup_idx = find_from(rollback_idx + 1, "erly_companion", "cleanup_anchor");
    // The direct rollback carries the none-mode args, not the instrumented
    // mode from step 6.
    let rollback_args = extract_args(&msgs[rollback_idx]);
    assert!(
        rollback_args
            .iter()
            .any(|t| matches!(t, Term::Atom(atom) if atom.as_str() == "none")),
        "direct rollback must request mode none; args were {rollback_args:?}"
    );
    assert_eq!(
        mfs.last().unwrap().1,
        "cleanup_anchor",
        "begin's anchor cleanup must come last; got {mfs:?}"
    );
    assert_eq!(cleanup_idx, mfs.len() - 1);
}

// ---------------------------------------------------------------------------
// end() failure keeps the Drop fallback armed
// ---------------------------------------------------------------------------

/// `end` sets its `ended` flag only after the full teardown succeeds. An
/// error in the teardown (here: the anchor recipe's `cleanup_anchor`
/// returns `{badrpc, _}`) must leave the `Drop` fallback armed so the
/// stashed anchor still receives a fire-and-forget `cleanup_anchor`.
#[test]
fn end_error_leaves_drop_fallback_armed_for_anchor_cleanup() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // end: get_coverage ok, then the recipe cleanup fails.
    replies.push(get_coverage_reply_for("run", 0, 0));
    replies.push(Term::Tuple(vec![
        atom_term("badrpc"),
        atom_term("nodedown"),
    ]));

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
    // The scripted {badrpc, _} on the recipe cleanup surfaces as a typed
    // reply error; the exact variant is the parser's business -- what this
    // test pins is that end() failed and the Drop fallback still fired.
    let Err(err) = session.end(TIMEOUT) else {
        panic!("end must fail when the recipe cleanup returns a badrpc envelope");
    };
    let _ = err;
    // Session dropped here. The Drop fallback must still have dispatched
    // the fire-and-forget anchor cleanup.
    let msgs = sent.lock().unwrap();
    let (mlast, flast) = extract_mf(msgs.last().unwrap());
    assert_eq!(mlast, "erly_companion");
    assert_eq!(
        flast,
        "cleanup_anchor",
        "Drop fallback must dispatch cleanup_anchor when end() failed; got {:?}",
        msgs.iter().map(extract_mf).collect::<Vec<_>>()
    );
}

// ---------------------------------------------------------------------------
// Companion preflight classification
// ---------------------------------------------------------------------------

/// `function_exported` answering `false` means the required export is
/// unavailable: the module may not be loaded, or it may be loaded without
/// the export. The probe cannot tell the two causes apart, so the typed
/// reason must describe the capability as unavailable rather than claim
/// either one.
#[test]
fn companion_probe_false_reports_unavailable_capability() {
    let replies = vec![
        // erlang:loaded -> [my_worker]
        proper_list(vec![atom_term("my_worker")]),
        // erlang:function_exported -> false
        atom_term("false"),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let Err(err) = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT) else {
        panic!("probe false must fail begin");
    };
    match err {
        CoverClientError::CompanionRequired { reason } => {
            assert!(
                reason.contains("cover_instrument/5"),
                "reason must name the missing export, got: {reason}"
            );
        }
        other => panic!("expected CompanionRequired, got {other:?}"),
    }
}

/// A malformed (non-boolean) success payload is a malformed reply, not
/// companion absence.
#[test]
fn companion_probe_malformed_payload_is_unexpected_reply() {
    let replies = vec![
        // erlang:loaded -> [my_worker]
        proper_list(vec![atom_term("my_worker")]),
        // erlang:function_exported -> integer 42 (malformed)
        Term::Integer(42),
    ];
    let (adapter, _sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();
    let mut adapter = adapter;

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker")]),
        companion_required_for_form_patch: true,
    };

    let Err(err) = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT) else {
        panic!("malformed probe reply must fail begin");
    };
    assert!(
        matches!(err, CoverClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for the malformed probe payload, got {err:?}"
    );
}

#[test]
fn fp_begin_rollback_passes_nonzero_action_count_to_cleanup_anchor() {
    let pid = make_pid();
    let replies = vec![
        // 1-3: Anchor::install
        charlist("27"),
        Term::SmallInteger(COMPANION_PROTOCOL_VSN as u8),
        ok_reply(Term::Pid(pid.clone())),
        // 4. erlang:loaded -> [bool_ops]
        proper_list(vec![atom_term("bool_ops")]),
        // 5. companion probe -> true
        atom_term("true"),
        // 6. get_object_code -> {bool_ops, Beam, Path}
        get_object_code_reply("bool_ops", BOOL_OPS_BEAM),
        // 7. cover_instrument -> {ok, Owner}
        cover_instrument_ok(),
        // 8. update_anchor -> {badrpc, nodedown} (Step 7 fails)
        Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]),
        // 9. fp_uncover_all -> ok
        cover_uncover_ok(),
        // 10. cleanup_anchor -> ok
        atom_term("ok"),
    ];

    let (mut adapter, sent) = MockAdapter::new(replies);
    let mut rpc = mock_rpc();

    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
        companion_required_for_form_patch: true,
    };

    assert!(CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).is_err());

    let msgs = sent.lock().unwrap();
    let cleanup = msgs
        .iter()
        .find(|m| extract_mf(m) == ("erly_companion".to_owned(), "cleanup_anchor".to_owned()))
        .expect("cleanup_anchor must be sent on rollback");
    let args = extract_args(cleanup);
    assert_eq!(
        args[1],
        Term::Integer(1),
        "rollback cleanup_anchor must carry the non-zero registered action count"
    );
}

/// Adapter that pairs scripted replies with captured aliases in request
/// order (FIFO). The shared mock replies to the most recent alias, which
/// cannot script the module pipeline: it sends every batch request before
/// polling, so a multi-module snapshot needs request-ordered pairing.
struct FifoAdapter {
    sent: std::sync::Arc<std::sync::Mutex<Vec<DistMessage>>>,
    pending: std::collections::VecDeque<(Ref, Pid)>,
    replies: std::collections::VecDeque<Term>,
}

#[derive(Debug)]
struct FifoError(&'static str);
impl std::fmt::Display for FifoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "fifo adapter: {}", self.0)
    }
}
impl std::error::Error for FifoError {}

impl erly_dist::Adapter for FifoAdapter {
    type Error = FifoError;
    type Waker = dreamvm_test_support::otp_harness::mock::MockWaker;

    fn waker(&self) -> Self::Waker {
        dreamvm_test_support::otp_harness::mock::MockWaker
    }

    fn negotiated_flags(&self) -> erly_dist::DFlags {
        erly_dist::DFlags::default()
    }

    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        if let Some(alias) = dreamvm_test_support::otp_harness::mock::extract_alias(&msg) {
            self.pending.push_back(alias);
        }
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<erly_dist::DistEvent>, Self::Error> {
        if self.pending.is_empty() || self.replies.is_empty() {
            if !timeout.is_zero() {
                std::thread::sleep(timeout);
            }
            return Ok(vec![]);
        }
        let mut events = Vec::new();
        while let Some((alias, from)) = self.pending.pop_front() {
            let Some(reply) = self.replies.pop_front() else {
                break;
            };
            let tag = Term::List {
                elements: vec![atom_term("alias")],
                tail: Box::new(Term::Reference(alias.clone())),
            };
            events.push(erly_dist::DistEvent::Message(Box::new(
                DistMessage::AliasSend {
                    from,
                    alias,
                    message: Term::Tuple(vec![tag, reply]),
                    trace_token: None,
                },
            )));
        }
        Ok(events)
    }
}

/// Native `snapshot_and_reset` resets exactly the modules the snapshot
/// reported: a module the snapshot skipped as NotCovered must not appear in
/// the reset inventory, because `code:reset_coverage/1` raises badarg for a
/// module the peer never covered.
#[test]
fn snapshot_and_reset_native_skips_not_covered_modules_in_reset() {
    let replies = VecDeque::from(vec![
        // begin: coverage_support -> true; loaded -> both modules;
        // set_coverage_mode -> previous mode.
        atom_term("true"),
        proper_list(vec![atom_term("my_worker"), atom_term("idle_mod")]),
        atom_term("none"),
        // snapshot: get_coverage(my_worker) -> NotCovered (badrpc badarg);
        // get_coverage(idle_mod) -> covered with one hit.
        {
            let exit_badarg = Term::Tuple(vec![
                atom_term("EXIT"),
                Term::Tuple(vec![atom_term("badarg"), proper_list(vec![])]),
            ]);
            Term::Tuple(vec![atom_term("badrpc"), exit_badarg])
        },
        get_coverage_reply_for("run", 0, 3),
        reset_ok(),
    ]);
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut adapter = FifoAdapter {
        sent: sent.clone(),
        pending: VecDeque::new(),
        replies,
    };

    let mut rpc = mock_rpc();
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("my_worker"), a("idle_mod")]),
        companion_required_for_form_patch: true,
    };

    let mut session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");

    let snap = session
        .snapshot_and_reset(TIMEOUT)
        .expect("snapshot_and_reset");

    // Only the covered module survives the snapshot.
    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].module.as_str(), "idle_mod");

    let msgs = sent.lock().unwrap();
    // 3 begin + 2 get_coverage + 1 reset_coverage
    assert_eq!(msgs.len(), 6, "expected 6 RPCs, got {}", msgs.len());
    let (m5, f5) = extract_mf(&msgs[5]);
    assert_eq!((m5.as_str(), f5.as_str()), ("code", "reset_coverage"));
    assert_eq!(
        extract_args(&msgs[5]),
        vec![Term::Atom(a("idle_mod"))],
        "the reset inventory must exclude the NotCovered module"
    );
}

/// Dropping an unanchored native session mid-flight dispatches the
/// fire-and-forget coverage-mode reset: without it, the peer's default
/// coverage mode stays set and every module loaded there afterwards is
/// instrumented.
#[test]
fn drop_unanchored_native_session_dispatches_mode_reset() {
    let replies = vec![
        atom_term("true"),                         // coverage_support
        proper_list(vec![atom_term("my_worker")]), // loaded
        atom_term("none"),                         // set_coverage_mode
    ];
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

    let session = CoverSession::begin(&mut rpc, &mut adapter, config, TIMEOUT).expect("begin");
    drop(session);

    let msgs = sent.lock().unwrap();
    // 3 begin + 1 fire-and-forget mode reset
    assert_eq!(msgs.len(), 4, "expected 4 RPCs, got {}", msgs.len());
    let (m, f) = extract_mf(&msgs[3]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "set_coverage_mode"));
    assert_eq!(
        extract_args(&msgs[3]),
        vec![Term::Atom(a("none"))],
        "the drop must reset the peer's default coverage mode to none"
    );
    // The fire-and-forget correlation is retired; nobody polls it.
    drop(msgs);
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "the Drop dispatch must cancel its registration"
    );
}

/// `end` with a timeout shorter than the companion's action-scaled cleanup
/// window is rejected before dispatch: the peer could not answer in time,
/// so a synchronous send would expire locally and `Drop` would re-dispatch
/// the same cleanup. The error leaves the `Drop` fallback armed, which
/// still fires the fire-and-forget cleanup.
#[test]
fn end_short_cleanup_timeout_rejects_before_dispatch_and_drop_fires() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    // end's final snapshot runs before the cleanup leg; no cleanup reply
    // is scripted because the guard must prevent that dispatch entirely.
    replies.push(get_coverage_reply_for("run", 0, 1));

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

    let err = session
        .end(TIMEOUT)
        .expect_err("a short cleanup timeout must be rejected");
    assert!(
        matches!(
            err,
            CoverClientError::AnchorRequired {
                reason: "cleanup_now timeout shorter than companion reply window for action count",
            }
        ),
        "expected the typed too-short error, got {err:?}"
    );

    // `end` consumed the session, so the armed Drop fallback has already
    // fired its single fire-and-forget cleanup: the recorded sends are the
    // 7 begin legs, the final snapshot, and that one dispatch, with no
    // expired synchronous cleanup attempt ahead of it.
    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        9,
        "7 begin RPCs + 1 snapshot + 1 Drop cleanup expected, got {}",
        msgs.len()
    );
    let (m, f) = extract_mf(&msgs[8]);
    assert_eq!(
        (m.as_str(), f.as_str()),
        ("erly_companion", "cleanup_anchor")
    );
}

/// A companion `{error, timeout}` cleanup reply keeps its typed
/// "still running" disposition instead of collapsing into a shape error.
#[test]
fn cleanup_reply_timeout_survives_as_typed_still_running() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    replies.push(get_coverage_reply_for("run", 0, 1));
    replies.push(Term::Tuple(vec![atom_term("error"), atom_term("timeout")]));

    let (adapter, _sent) = MockAdapter::new(replies);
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
    let err = session
        .end(CLEANUP_TIMEOUT)
        .expect_err("an error cleanup reply must fail the end");
    assert!(
        matches!(err, CoverClientError::CleanupTimeoutStillRunning { .. }),
        "expected CleanupTimeoutStillRunning, got {err:?}"
    );
}

/// A companion `{error, {action_failures, Fs}}` cleanup reply keeps the
/// typed per-action failures instead of collapsing into a shape error.
#[test]
fn cleanup_reply_action_failures_survive_as_typed_failure() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    replies.push(get_coverage_reply_for("run", 0, 1));
    let failure = Term::Tuple(vec![atom_term("stop_tracer"), atom_term("notsup")]);
    replies.push(Term::Tuple(vec![
        atom_term("error"),
        Term::Tuple(vec![
            atom_term("action_failures"),
            proper_list(vec![failure]),
        ]),
    ]));

    let (adapter, _sent) = MockAdapter::new(replies);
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
    let err = session
        .end(CLEANUP_TIMEOUT)
        .expect_err("a failed cleanup reply must fail the end");
    let CoverClientError::CleanupFailed { failures } = err else {
        panic!("expected CleanupFailed, got {err:?}");
    };
    assert_eq!(failures.len(), 1);
    assert!(
        matches!(&failures[0].action, t if matches!(t, erly_etf::Term::Atom(a) if a.as_str() == "stop_tracer")),
        "the failure pair must be preserved: {:?}",
        failures[0]
    );
}

/// A companion `{error, noproc}` cleanup reply names the cleanup
/// operation and preserves the peer's reason, instead of surfacing
/// through the install-failure mapping that blames companion absence.
#[test]
fn cleanup_peer_error_names_the_cleanup_operation_and_reason() {
    let pid = make_pid();
    let mut replies = require_anchor_begin_replies(&pid);
    replies.push(get_coverage_reply_for("run", 0, 1));
    replies.push(Term::Tuple(vec![atom_term("error"), atom_term("noproc")]));

    let (adapter, _sent) = MockAdapter::new(replies);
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
    let err = session
        .end(CLEANUP_TIMEOUT)
        .expect_err("a rejected cleanup reply must fail the end");
    let CoverClientError::AnchorOperationFailed { call, reason } = err else {
        panic!("expected AnchorOperationFailed, got {err:?}");
    };
    assert_eq!(call, "erly_companion:cleanup_anchor/2");
    assert!(
        matches!(reason.as_ref(), t if matches!(t, Term::Atom(a) if a.as_str() == "noproc")),
        "the original reason term must be preserved, got {reason:?}"
    );
}
