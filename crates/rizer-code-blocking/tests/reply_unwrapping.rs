//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end for
//! all five BIF reply shapes. Per-decoder edge cases live in `rizer-code`'s
//! `tests/decoding.rs`; the drive-loop reentrancy and decode-error-recovery
//! guarantees live in `tests/lifecycle.rs`. What stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - The critical `soft_purge false -> BlockedByProcess` path: verifies
//!   that a `false` wire reply is `Ok(SoftPurgeResult::BlockedByProcess)`,
//!   NOT an error and NOT `Ok(SoftPurgeResult::Purged)`.
//! - Live-only error variants the codec cannot exercise.

use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc};
use rizer_symbols::Atom;

use rizer_code_blocking::{
    CodeClient, CodeClientError, CodeMode, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult,
};

fn make_atom(s: &str) -> Atom {
    atom(s)
}

fn build_live(replies: Vec<Term>) -> CodeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> CodeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s.chars().map(|c| Term::SmallInteger(c as u8)).collect();
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// Happy paths: all_loaded/0
// ---------------------------------------------------------------------------

/// `all_loaded` with an empty list reply returns an empty Vec.
#[test]
fn all_loaded_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let modules = live.all_loaded().expect("all_loaded");
    assert!(modules.is_empty());
}

/// `all_loaded` with entries returns them decoded.
#[test]
fn all_loaded_non_empty_reply_returns_entries() {
    let path = "/erlang/kernel.beam";
    let entry = Term::Tuple(vec![atom_term("kernel"), charlist(path)]);
    let reply = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let modules = live.all_loaded().expect("all_loaded");
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].module.as_str(), "kernel");
    assert_eq!(modules[0].source, ModuleSource::File(path.to_owned()));
}

// ---------------------------------------------------------------------------
// Happy paths: which/1
// ---------------------------------------------------------------------------

/// `which` with `preloaded` returns `Some(Preloaded)`.
#[test]
fn which_preloaded_reply_returns_some_preloaded() {
    let m = make_atom("erlang");
    let mut live = build_live(vec![atom_term("preloaded")]);
    let result = live.which(&m).expect("which");
    assert_eq!(result, Some(ModuleSource::Preloaded));
}

/// `which` with `non_existing` returns `None`.
#[test]
fn which_non_existing_reply_returns_none() {
    let m = make_atom("nonexistent_xyzzy");
    let mut live = build_live(vec![atom_term("non_existing")]);
    let result = live.which(&m).expect("which");
    assert!(result.is_none());
}

/// `which` with a file charlist returns `Some(File(path))`.
#[test]
fn which_charlist_reply_returns_some_file() {
    let m = make_atom("kernel");
    let path = "/usr/lib/erlang/kernel.beam";
    let mut live = build_live(vec![charlist(path)]);
    let result = live.which(&m).expect("which");
    assert_eq!(result, Some(ModuleSource::File(path.to_owned())));
}

// ---------------------------------------------------------------------------
// Happy paths: module_status/1
// ---------------------------------------------------------------------------

/// `module_status` with `loaded` returns `Loaded`.
#[test]
fn module_status_loaded_reply_returns_loaded() {
    let m = make_atom("kernel");
    let mut live = build_live(vec![atom_term("loaded")]);
    let result = live.module_status(&m).expect("module_status");
    assert_eq!(result, ModuleStatus::Loaded);
}

/// `module_status` with `not_loaded` returns `NotLoaded`.
#[test]
fn module_status_not_loaded_reply_returns_not_loaded() {
    let m = make_atom("nonexistent");
    let mut live = build_live(vec![atom_term("not_loaded")]);
    let result = live.module_status(&m).expect("module_status");
    assert_eq!(result, ModuleStatus::NotLoaded);
}

// ---------------------------------------------------------------------------
// Happy paths: purge/1
// ---------------------------------------------------------------------------

/// `purge` with `true` reply returns `PurgeResult { did_kill: true }`.
#[test]
fn purge_true_reply_returns_did_kill_true() {
    let m = make_atom("mymod");
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.purge(&m).expect("purge");
    assert_eq!(result, PurgeResult { did_kill: true });
}

/// `purge` with `false` reply returns `PurgeResult { did_kill: false }`.
/// This is success -- no processes needed to be killed.
#[test]
fn purge_false_reply_returns_did_kill_false() {
    let m = make_atom("mymod");
    let mut live = build_live(vec![atom_term("false")]);
    let result = live.purge(&m).expect("purge");
    assert_eq!(result, PurgeResult { did_kill: false });
}

// ---------------------------------------------------------------------------
// Happy paths: soft_purge/1
// ---------------------------------------------------------------------------

/// `soft_purge` with `true` reply returns `SoftPurgeResult::Purged`.
#[test]
fn soft_purge_true_reply_returns_purged() {
    let m = make_atom("mymod");
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.soft_purge(&m).expect("soft_purge");
    assert_eq!(result, SoftPurgeResult::Purged);
}

/// CRITICAL: `soft_purge` with a `false` wire reply must return
/// `Ok(SoftPurgeResult::BlockedByProcess)`, NOT an error.
///
/// OTP returns `false` from `soft_purge/1` to signal that the purge was
/// declined because at least one process is still executing the old version.
/// This is a valid, meaningful outcome: callers must be able to detect and
/// handle it. Coercing it to an error would force callers to treat a
/// recoverable situation as a hard failure.
#[test]
fn soft_purge_false_wire_reply_returns_blocked_by_process_not_error() {
    let m = make_atom("busy_module");
    let mut live = build_live(vec![atom_term("false")]);
    // The call must succeed (Ok), and the result must be BlockedByProcess.
    let result = live
        .soft_purge(&m)
        .expect("soft_purge must be Ok even when false");
    assert_eq!(
        result,
        SoftPurgeResult::BlockedByProcess,
        "false from soft_purge must be Ok(BlockedByProcess), not an error"
    );
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `all_loaded` with a non-list / non-nil reply surfaces as `Codec`.
#[test]
fn all_loaded_non_list_reply_is_codec_error() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live.all_loaded().unwrap_err();
    assert!(
        matches!(err, CodeClientError::Codec(_)),
        "expected Codec error, got {err:?}"
    );
}

/// `which` with an unknown atom reply surfaces as `Codec`.
#[test]
fn which_unknown_atom_reply_is_codec_error() {
    let m = make_atom("kernel");
    let reply = atom_term("alien_atom_not_recognized_here");
    let mut live = build_live(vec![reply]);
    let err = live.which(&m).unwrap_err();
    assert!(
        matches!(err, CodeClientError::Codec(_)),
        "expected Codec error, got {err:?}"
    );
}

/// `module_status` with an unknown atom reply surfaces as `Codec`.
#[test]
fn module_status_unknown_atom_reply_is_codec_error() {
    let m = make_atom("kernel");
    let reply = atom_term("totally_unknown_status");
    let mut live = build_live(vec![reply]);
    let err = live.module_status(&m).unwrap_err();
    assert!(
        matches!(err, CodeClientError::Codec(_)),
        "expected Codec error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter `send` failure surfaces as `Adapter`.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.all_loaded().unwrap_err();
    assert!(
        matches!(err, CodeClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let err = live.all_loaded().unwrap_err();
    assert!(
        matches!(err, CodeClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = CodeClientError::NodeDown {
        call: "code:all_loaded",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("code:all_loaded"),
        "NodeDown should display the call name: {msg}"
    );
}

// ---------------------------------------------------------------------------
// Happy paths: module_status/0 (bulk), get_path/0, get_mode/0
// ---------------------------------------------------------------------------

/// `module_status_all` with an empty list returns an empty Vec.
#[test]
fn module_status_all_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let entries = live.module_status_all().expect("module_status_all");
    assert!(entries.is_empty());
}

/// `module_status_all` with entries returns them decoded.
#[test]
fn module_status_all_non_empty_reply_returns_entries() {
    let m1 = atom_term("kernel");
    let m2 = atom_term("stdlib");
    let entry1 = Term::Tuple(vec![m1, atom_term("loaded")]);
    let entry2 = Term::Tuple(vec![m2, atom_term("modified")]);
    let list = Term::List {
        elements: vec![entry1, entry2],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![list]);
    let entries = live.module_status_all().expect("module_status_all");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, make_atom("kernel"));
    assert_eq!(entries[0].1, ModuleStatus::Loaded);
    assert_eq!(entries[1].0, make_atom("stdlib"));
    assert_eq!(entries[1].1, ModuleStatus::Modified);
}

/// `get_path` with charlists decodes to Vec<String>.
#[test]
fn get_path_charlists_returns_strings() {
    let p1 = charlist("/path/to/kernel");
    let p2 = charlist("/path/to/stdlib");
    let list = Term::List {
        elements: vec![p1, p2],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![list]);
    let paths = live.get_path().expect("get_path");
    assert_eq!(paths, vec!["/path/to/kernel", "/path/to/stdlib"]);
}

/// `get_path` empty list -> empty Vec.
#[test]
fn get_path_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let paths = live.get_path().expect("get_path");
    assert!(paths.is_empty());
}

/// `get_mode` returns Interactive on the `interactive` atom.
#[test]
fn get_mode_interactive_atom_returns_interactive() {
    let mut live = build_live(vec![atom_term("interactive")]);
    let mode = live.get_mode().expect("get_mode");
    assert_eq!(mode, CodeMode::Interactive);
}

/// `get_mode` returns Embedded on the `embedded` atom.
#[test]
fn get_mode_embedded_atom_returns_embedded() {
    let mut live = build_live(vec![atom_term("embedded")]);
    let mode = live.get_mode().expect("get_mode");
    assert_eq!(mode, CodeMode::Embedded);
}

/// `get_mode` with an unknown atom surfaces as a typed codec error
/// (UnknownCodeMode), NOT a silent default.
#[test]
fn get_mode_unknown_atom_surfaces_typed_error() {
    let mut live = build_live(vec![atom_term("frobnicated")]);
    let err = live.get_mode().expect_err("unknown mode should error");
    assert!(
        matches!(err, CodeClientError::Codec(_)),
        "expected codec-error wrap, got {err:?}"
    );
}

/// `get_path` with a non-list reply (bare atom) surfaces as `Codec`.
///
/// OTP's `code:get_path/0` always returns a list of charlists. A bare atom
/// or any other non-list reply is an unexpected shape and must surface as a
/// typed codec error, not a panic or a silent fabrication.
#[test]
fn get_path_non_list_reply_is_codec_error() {
    let reply = atom_term("not_a_list");
    let mut live = build_live(vec![reply]);
    let err = live.get_path().unwrap_err();
    assert!(
        matches!(err, CodeClientError::Codec(_)),
        "expected Codec error for non-list get_path reply, got {err:?}"
    );
}
