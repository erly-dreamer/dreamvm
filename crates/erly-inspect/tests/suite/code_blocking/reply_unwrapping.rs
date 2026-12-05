use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, MockError, MockWaker, atom, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use erly_dist::blocking::Adapter;
use erly_dist::{DFlags, DistEvent, DistMessage};
use erly_etf::Term;
use erly_symbols::Atom;

use erly_inspect::code::blocking::{
    AddPathOutcome, CodeClient, CodeClientError, CodeMode, DelPathOutcome, DeleteResult,
    EnsureModulesLoadedOutcome, LoadErrorReason, LoadOutcome, ModuleSource, ModuleStatus,
    PathCache, PathNameOrDir, PurgeResult, ReplacePathOutcome, SetPathOutcome, SoftPurgeResult,
};
use erly_inspect::code::{CodeError, TermDescription};

fn build_live(replies: Vec<Term>) -> CodeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Like [`build_live`], but also returns the adapter's sent-envelope log so
/// tests can assert the outgoing RPC request, not just the decoded reply.
fn build_recording_live(
    replies: Vec<Term>,
) -> (CodeClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn build_failing_live() -> CodeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Recording wrapper over [`MockAdapter`] that logs every `poll` budget the
/// drive loop requests, so tests can assert the non-blocking final deadline
/// drain (`Duration::ZERO`) directly instead of measuring wall-clock time.
struct PollRecordingAdapter {
    inner: MockAdapter,
    poll_budgets: Arc<Mutex<Vec<Duration>>>,
}

impl Adapter for PollRecordingAdapter {
    type Error = MockError;
    type Waker = MockWaker;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        self.inner.send(msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        self.poll_budgets.lock().unwrap().push(timeout);
        self.inner.poll(timeout)
    }

    fn waker(&self) -> MockWaker {
        self.inner.waker()
    }

    fn negotiated_flags(&self) -> DFlags {
        self.inner.negotiated_flags()
    }
}

fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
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
    let m = atom("erlang");
    let mut live = build_live(vec![atom_term("preloaded")]);
    let result = live.which(&m).expect("which");
    assert_eq!(result, Some(ModuleSource::Preloaded));
}

/// `which` with `non_existing` returns `None`.
#[test]
fn which_non_existing_reply_returns_none() {
    let m = atom("nonexistent_xyzzy");
    let mut live = build_live(vec![atom_term("non_existing")]);
    let result = live.which(&m).expect("which");
    assert!(result.is_none());
}

/// `which` with a file charlist returns `Some(File(path))`.
#[test]
fn which_charlist_reply_returns_some_file() {
    let m = atom("kernel");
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
    let m = atom("kernel");
    let mut live = build_live(vec![atom_term("loaded")]);
    let result = live.module_status(&m).expect("module_status");
    assert_eq!(result, ModuleStatus::Loaded);
}

/// `module_status` with `not_loaded` returns `NotLoaded`.
#[test]
fn module_status_not_loaded_reply_returns_not_loaded() {
    let m = atom("nonexistent");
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
    let m = atom("mymod");
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.purge(&m).expect("purge");
    assert_eq!(result, PurgeResult { did_kill: true });
}

/// `purge` with `false` reply returns `PurgeResult { did_kill: false }`.
/// This is success -- no processes needed to be killed.
#[test]
fn purge_false_reply_returns_did_kill_false() {
    let m = atom("mymod");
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
    let m = atom("mymod");
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.soft_purge(&m).expect("soft_purge");
    assert_eq!(result, SoftPurgeResult::Purged);
}

/// CRITICAL: `soft_purge` with a `false` wire reply must return
/// `Ok(SoftPurgeResult::BlockedByProcess)`, NOT an error.
///
/// OTP returns `false` from `soft_purge/1` to signal that the purge was
/// declined because at least one process still lingers in the old version
/// (holds a direct reference to it, which is broader than still executing
/// it; see `lib/kernel/src/code.erl:724-736`). This is a valid, meaningful
/// outcome: callers must be able to detect and handle it. Coercing it to
/// an error would force callers to treat a recoverable situation as a
/// hard failure.
#[test]
fn soft_purge_false_wire_reply_returns_blocked_by_process_not_error() {
    let m = atom("busy_module");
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

/// `which` with a custom origin atom reply preserves the label: pinned OTP
/// 29.1.2 accepts `code:load_binary(Module, custom_origin, Beam)` and
/// answers `which/1` with `custom_origin`.
#[test]
fn which_custom_origin_atom_reply_preserves_label() {
    let m = atom("kernel");
    let reply = atom_term("custom_origin");
    let mut live = build_live(vec![reply]);
    let result = live.which(&m).expect("which custom origin");
    assert_eq!(
        result,
        Some(ModuleSource::Label(Atom::known("custom_origin"))),
        "a custom origin label must surface as ModuleSource::Label"
    );
}

/// `module_status` with an unknown atom reply surfaces as
/// `Codec(UnknownAtomValue)` carrying the rejected atom and call label.
#[test]
fn module_status_unknown_atom_reply_is_codec_error() {
    let m = atom("kernel");
    let reply = atom_term("totally_unknown_status");
    let mut live = build_live(vec![reply]);
    let err = live.module_status(&m).unwrap_err();
    assert!(
        matches!(
            &err,
            CodeClientError::Codec(CodeError::UnknownAtomValue {
                what: "module_status",
                value,
                call: "code:module_status",
            }) if value.as_str() == "totally_unknown_status"
        ),
        "expected Codec(UnknownAtomValue), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Mocked-client failure paths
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

/// A zero reply-wait budget must be honored literally: the drive loop
/// performs its single non-blocking final drain (`poll(Duration::ZERO)`) and
/// surfaces `RpcTimeout` with the exact call label. A poll-budget fallback
/// that substitutes a default wait (or any positive budget) for the zero
/// budget records non-zero poll budgets and fails the recorded-budget check.
#[test]
fn rpc_zero_budget_times_out_without_default_fallback() {
    let (inner, _sent) = MockAdapter::new(vec![]); // No replies queued.
    let poll_budgets = Arc::new(Mutex::new(Vec::new()));
    let adapter = PollRecordingAdapter {
        inner,
        poll_budgets: Arc::clone(&poll_budgets),
    };
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(Duration::ZERO);
    assert_eq!(live.rpc_timeout(), Duration::ZERO);
    let err = live.all_loaded().unwrap_err();
    assert!(
        matches!(
            err,
            CodeClientError::RpcTimeout {
                call: "code:all_loaded"
            }
        ),
        "expected RpcTimeout for code:all_loaded, got {err:?}"
    );
    assert_eq!(
        poll_budgets.lock().unwrap().as_slice(),
        &[Duration::ZERO],
        "a zero budget must poll exactly once, non-blocking"
    );
}

/// The drive loop must actually wait for a reply: with a generous 500ms
/// budget and an immediately-available reply, the first poll budget recorded
/// at the adapter boundary stays large (at least 100ms) and within the
/// configured timeout. The drive loop slices waits at an internal 200ms
/// maximum, so the expected budget is the slice cap; the 100ms floor
/// deterministically rejects both a forced `Duration::ZERO` and a smaller
/// substituted budget (e.g. 25ms) while leaving ample scheduling headroom.
#[test]
fn rpc_first_poll_budget_is_positive_within_configured_timeout() {
    let configured = Duration::from_millis(500);
    let (inner, _sent) = MockAdapter::new(vec![Term::Nil]); // Immediate reply.
    let poll_budgets = Arc::new(Mutex::new(Vec::new()));
    let adapter = PollRecordingAdapter {
        inner,
        poll_budgets: Arc::clone(&poll_budgets),
    };
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(configured);
    assert_eq!(live.rpc_timeout(), configured);
    let modules = live
        .all_loaded()
        .expect("all_loaded with an immediate reply must succeed");
    assert!(modules.is_empty());
    let budgets = poll_budgets.lock().unwrap();
    assert!(
        !budgets.is_empty(),
        "the drive loop must poll at least once: {budgets:?}"
    );
    assert!(
        budgets[0] >= Duration::from_millis(100) && budgets[0] <= configured,
        "first poll budget must keep a substantial slice of the configured \
         500ms budget, got {budgets:?}"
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
    assert_eq!(entries[0].0, atom("kernel"));
    assert_eq!(entries[0].1, ModuleStatus::Loaded);
    assert_eq!(entries[1].0, atom("stdlib"));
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
        matches!(
            &err,
            CodeClientError::Codec(CodeError::UnknownCodeMode {
                value,
                call: "code:get_mode",
            }) if value.as_str() == "frobnicated"
        ),
        "expected Codec(UnknownCodeMode), got {err:?}"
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
        matches!(
            &err,
            CodeClientError::Codec(CodeError::UnexpectedReply {
                call: "code:get_path",
                got: TermDescription::Atom(atom),
            }) if atom.as_str() == "not_a_list"
        ),
        "expected Codec(UnexpectedReply) for code:get_path, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Happy paths: add_path / add_patha / add_pathz
// ---------------------------------------------------------------------------

/// `add_path` with `true` reply returns `Added`.
#[test]
fn add_path_true_reply_returns_added() {
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.add_path("/tmp").expect("add_path");
    assert_eq!(result, AddPathOutcome::Added);
}

/// `add_patha` with `{error, bad_directory}` returns `BadDirectory`, not an
/// error -- OTP's `add_path_ret()` is a domain result, not an exception.
#[test]
fn add_patha_bad_directory_reply_returns_bad_directory() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("bad_directory")]);
    let mut live = build_live(vec![reply]);
    let result = live.add_patha("/does/not/exist").expect("add_patha");
    assert_eq!(result, AddPathOutcome::BadDirectory);
}

/// `add_pathz` with `true` reply returns `Added`.
#[test]
fn add_pathz_true_reply_returns_added() {
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.add_pathz("/tmp").expect("add_pathz");
    assert_eq!(result, AddPathOutcome::Added);
}

/// Unwrap a sent envelope down to the `{call, M, F, Args, Gleader}`
/// request's module, function, and argument term.
fn extract_rpc_call(msg: &DistMessage) -> (Term, Term, Term) {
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
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert_eq!(request.len(), 5, "expected {{call, M, F, Args, Gleader}}");
    (request[1].clone(), request[2].clone(), request[3].clone())
}

/// A proper argument list's elements.
fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, tail } => {
            assert_eq!(
                tail.as_ref(),
                &Term::Nil,
                "expected proper list with Nil tail, got tail {tail:?}"
            );
            elements.as_slice()
        }
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

/// `add_path_cache` (explicit cache flag) with `true` reply returns
/// `Added`, same shape as the 1-arity form, and the outgoing envelope
/// calls `code:add_path/2` with the directory charlist and the `cache`
/// option atom.
#[test]
fn add_path_cache_true_reply_returns_added() {
    let (adapter, sent) = MockAdapter::new(vec![atom_term("true")]);
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live
        .add_path_cache("/tmp", PathCache::Cache)
        .expect("add_path_cache");
    assert_eq!(result, AddPathOutcome::Added);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1, "one envelope must have been sent");
    let (module, function, args) = extract_rpc_call(&messages[0]);
    assert!(matches!(&module, Term::Atom(a) if a.as_str() == "code"));
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "add_path"),
        "add_path_cache must route to add_path/2, got {function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[charlist("/tmp"), atom_term("cache")],
        "add_path/2 must carry the directory and the cache flag on the wire"
    );
}

/// `set_path_cache` (explicit cache flag) with `true` reply returns `Set`,
/// and the outgoing envelope calls `code:set_path/2` with the complete
/// path list and the `nocache` option atom.
#[test]
fn set_path_cache_true_reply_returns_set() {
    let (adapter, sent) = MockAdapter::new(vec![atom_term("true")]);
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live
        .set_path_cache(&["/tmp".to_owned()], PathCache::NoCache)
        .expect("set_path_cache");
    assert_eq!(result, SetPathOutcome::Set);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1, "one envelope must have been sent");
    let (module, function, args) = extract_rpc_call(&messages[0]);
    assert!(matches!(&module, Term::Atom(a) if a.as_str() == "code"));
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "set_path"),
        "set_path_cache must route to set_path/2, got {function:?}"
    );
    let args = extract_list_elements(&args);
    assert_eq!(
        args.len(),
        2,
        "set_path/2 takes the path list and the cache flag"
    );
    assert_eq!(extract_list_elements(&args[0]), &[charlist("/tmp")]);
    assert!(matches!(&args[1], Term::Atom(a) if a.as_str() == "nocache"));
}

// ---------------------------------------------------------------------------
// Happy paths: del_path / set_path / replace_path
// ---------------------------------------------------------------------------

/// `del_path` with `false` reply returns `NotFound` (not an error).
#[test]
fn del_path_false_reply_returns_not_found() {
    let mut live = build_live(vec![atom_term("false")]);
    let result = live
        .del_path(PathNameOrDir::Dir("/does/not/exist".to_owned()))
        .expect("del_path");
    assert_eq!(result, DelPathOutcome::NotFound);
}

/// `set_path` with `true` reply returns `Set`.
#[test]
fn set_path_true_reply_returns_set() {
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.set_path(&["/tmp".to_owned()]).expect("set_path");
    assert_eq!(result, SetPathOutcome::Set);
}

/// `replace_path` with `true` reply returns `Replaced`.
#[test]
fn replace_path_true_reply_returns_replaced() {
    let mut live = build_live(vec![atom_term("true")]);
    let result = live
        .replace_path(&atom("mnesia"), "/new/mnesia/ebin")
        .expect("replace_path");
    assert_eq!(result, ReplacePathOutcome::Replaced);
}

/// `replace_path_cache` with `true` reply returns `Replaced`.
#[test]
fn replace_path_cache_true_reply_returns_replaced() {
    let mut live = build_live(vec![atom_term("true")]);
    let result = live
        .replace_path_cache(
            &atom("mnesia"),
            "/new/mnesia/ebin",
            erly_inspect::code::blocking::PathCache::Cache,
        )
        .expect("replace_path_cache");
    assert_eq!(result, ReplacePathOutcome::Replaced);
}

// ---------------------------------------------------------------------------
// Happy paths: load_file / load_abs / load_binary / ensure_loaded
// ---------------------------------------------------------------------------

fn module_reply(m: &str) -> Term {
    Term::Tuple(vec![atom_term("module"), atom_term(m)])
}

/// `load_file` with `{module, Mod}` reply returns `Loaded(Mod)`.
#[test]
fn load_file_module_reply_returns_loaded() {
    let mut live = build_live(vec![module_reply("oracle_eph")]);
    let result = live.load_file(&atom("oracle_eph")).expect("load_file");
    assert_eq!(result, LoadOutcome::Loaded(atom("oracle_eph")));
}

/// `load_file` with `{error, nofile}` reply returns `Failed(NoFile)`, not
/// an error -- the caller must be able to distinguish load failure reasons.
#[test]
fn load_file_nofile_reply_returns_failed() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("nofile")]);
    let mut live = build_live(vec![reply]);
    let result = live
        .load_file(&atom("nonexistent_module_xyz"))
        .expect("load_file");
    assert_eq!(result, LoadOutcome::Failed(LoadErrorReason::NoFile));
}

/// `load_abs` with `{module, Mod}` reply returns `Loaded(Mod)`, and the
/// outgoing envelope calls the one-argument `code:load_abs/1` with the
/// filename charlist as its only argument.
#[test]
fn load_abs_module_reply_returns_loaded() {
    let (mut live, sent) = build_recording_live(vec![module_reply("oracle_eph")]);
    let result = live.load_abs("/tmp/oracle_eph").expect("load_abs");
    assert_eq!(result, LoadOutcome::Loaded(atom("oracle_eph")));
    let messages = sent.lock().unwrap();
    let (module, function, args) = extract_rpc_call(&messages[0]);
    assert!(matches!(&module, Term::Atom(a) if a.as_str() == "code"));
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "load_abs"),
        "load_abs must route to load_abs/1, got {function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[charlist("/tmp/oracle_eph")],
        "load_abs/1 must carry the filename as its only argument"
    );
}

/// `load_abs2` with `{module, Mod}` reply returns `Loaded(Mod)`, and the
/// outgoing envelope calls the two-argument `code:load_abs/2` with the
/// filename charlist and the explicit module atom. The canned reply names
/// a module distinct from the filename's basename so a client that derives
/// the module from the filename (or the decoder that reports it from the
/// request instead of the reply) cannot pass.
#[test]
fn load_abs2_module_reply_returns_loaded() {
    let (mut live, sent) = build_recording_live(vec![module_reply("renamed_module")]);
    let result = live
        .load_abs2("/tmp/renamed_file", &atom("renamed_module"))
        .expect("load_abs2");
    assert_eq!(result, LoadOutcome::Loaded(atom("renamed_module")));
    let messages = sent.lock().unwrap();
    let (module, function, args) = extract_rpc_call(&messages[0]);
    assert!(matches!(&module, Term::Atom(a) if a.as_str() == "code"));
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "load_abs"),
        "load_abs2 must route to load_abs/2, got {function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[charlist("/tmp/renamed_file"), atom_term("renamed_module")],
        "load_abs/2 must carry the filename and the explicit module atom"
    );
}

/// `load_binary` with `{module, Mod}` reply returns `Loaded(Mod)`, and the
/// outgoing envelope calls `code:load_binary/3` carrying the module atom,
/// the record-keeping filename, and the complete byte payload.
#[test]
fn load_binary_module_reply_returns_loaded() {
    let (mut live, sent) = build_recording_live(vec![module_reply("oracle_lb")]);
    let result = live
        .load_binary(&atom("oracle_lb"), "oracle_lb.beam", vec![1, 2, 3])
        .expect("load_binary");
    assert_eq!(result, LoadOutcome::Loaded(atom("oracle_lb")));
    let messages = sent.lock().unwrap();
    let (module, function, args) = extract_rpc_call(&messages[0]);
    assert!(matches!(&module, Term::Atom(a) if a.as_str() == "code"));
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "load_binary"),
        "load_binary must route to load_binary/3, got {function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[
            atom_term("oracle_lb"),
            charlist("oracle_lb.beam"),
            Term::Binary(vec![1, 2, 3]),
        ],
        "load_binary/3 must carry the module, filename, and byte payload"
    );
}

/// `ensure_loaded` with `{module, Mod}` reply returns `Loaded(Mod)`.
#[test]
fn ensure_loaded_module_reply_returns_loaded() {
    let mut live = build_live(vec![module_reply("lists")]);
    let result = live.ensure_loaded(&atom("lists")).expect("ensure_loaded");
    assert_eq!(result, LoadOutcome::Loaded(atom("lists")));
}

// ---------------------------------------------------------------------------
// Happy paths: ensure_modules_loaded / delete
// ---------------------------------------------------------------------------

/// `ensure_modules_loaded` with `ok` reply returns `AllLoaded`.
#[test]
fn ensure_modules_loaded_ok_reply_returns_all_loaded() {
    let mut live = build_live(vec![atom_term("ok")]);
    let result = live
        .ensure_modules_loaded([atom("lists"), atom("kernel")])
        .expect("ensure_modules_loaded");
    assert_eq!(result, EnsureModulesLoadedOutcome::AllLoaded);
}

/// `ensure_modules_loaded` with `{error, [{Module, What}]}` decodes the
/// per-module failure list.
#[test]
fn ensure_modules_loaded_error_reply_decodes_failures() {
    let failures = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("modx"), atom_term("nofile")])],
        tail: Box::new(Term::Nil),
    };
    let reply = Term::Tuple(vec![atom_term("error"), failures]);
    let mut live = build_live(vec![reply]);
    let result = live
        .ensure_modules_loaded(std::iter::once(atom("modx")))
        .expect("ensure_modules_loaded");
    assert_eq!(
        result,
        EnsureModulesLoadedOutcome::Failed(vec![(atom("modx"), LoadErrorReason::NoFile)])
    );
}

/// `delete` with `true` reply returns `DeleteResult { deleted: true }`.
#[test]
fn delete_true_reply_returns_deleted_true() {
    let mut live = build_live(vec![atom_term("true")]);
    let result = live.delete(&atom("oracle_lb")).expect("delete");
    assert_eq!(result, DeleteResult { deleted: true });
}

/// `delete` with `false` reply returns `DeleteResult { deleted: false }`,
/// not an error.
#[test]
fn delete_false_reply_returns_deleted_false() {
    let mut live = build_live(vec![atom_term("false")]);
    let result = live.delete(&atom("busy_module")).expect("delete");
    assert_eq!(result, DeleteResult { deleted: false });
}

// ---------------------------------------------------------------------------
// Filename, loaded-module, bulk path, and cache operations
// ---------------------------------------------------------------------------

#[test]
fn filename_and_loaded_module_queries_flow_through_client() {
    let replies = vec![
        charlist("/otp/lib/kernel.app"),
        atom_term("non_existing"),
        Term::Tuple(vec![atom_term("file"), atom_term("preloaded")]),
        atom_term("false"),
    ];
    let (mut live, sent) = build_recording_live(replies);
    assert_eq!(
        live.where_is_file("kernel.app").unwrap(),
        Some("/otp/lib/kernel.app".to_owned())
    );
    assert_eq!(live.where_is_file("missing.file").unwrap(), None);
    assert_eq!(
        live.is_loaded(&atom("erlang")).unwrap(),
        Some(ModuleSource::Preloaded)
    );
    assert_eq!(live.is_loaded(&atom("missing_module")).unwrap(), None);
    // Each canned reply must have been requested by the matching selector:
    // where_is_file carries the filename charlist, is_loaded the module atom.
    let messages = sent.lock().unwrap();
    let mut calls = messages.iter().map(extract_rpc_call);
    let (module, function, args) = calls.next().expect("first envelope");
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "where_is_file")
            && matches!(&module, Term::Atom(a) if a.as_str() == "code"),
        "first call must be code:where_is_file, got {module:?}:{function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[charlist("kernel.app")],
        "where_is_file must request kernel.app"
    );
    let (module, function, args) = calls.next().expect("second envelope");
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "where_is_file")
            && matches!(&module, Term::Atom(a) if a.as_str() == "code"),
        "second call must be code:where_is_file, got {module:?}:{function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[charlist("missing.file")],
        "where_is_file must request missing.file"
    );
    let (module, function, args) = calls.next().expect("third envelope");
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "is_loaded")
            && matches!(&module, Term::Atom(a) if a.as_str() == "code"),
        "third call must be code:is_loaded, got {module:?}:{function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[atom_term("erlang")],
        "is_loaded must request the erlang atom"
    );
    let (module, function, args) = calls.next().expect("fourth envelope");
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "is_loaded")
            && matches!(&module, Term::Atom(a) if a.as_str() == "code"),
        "fourth call must be code:is_loaded, got {module:?}:{function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[atom_term("missing_module")],
        "is_loaded must request the missing_module atom"
    );
    assert!(calls.next().is_none(), "exactly four envelopes expected");
}

#[test]
fn bulk_path_and_cache_variants_accept_otp_ok_replies() {
    let (mut live, sent) = build_recording_live(vec![atom_term("ok"); 8]);
    let dirs = vec!["/first".to_owned(), "/second".to_owned()];
    live.add_paths(&dirs).unwrap();
    live.add_paths_cache(&dirs, PathCache::Cache).unwrap();
    live.add_pathsa(&dirs).unwrap();
    live.add_pathsa_cache(&dirs, PathCache::NoCache).unwrap();
    live.add_pathsz(&dirs).unwrap();
    live.add_pathsz_cache(&dirs, PathCache::Cache).unwrap();
    live.del_paths(&[
        PathNameOrDir::Name(atom("kernel")),
        PathNameOrDir::Dir("/tmp/custom".to_owned()),
    ])
    .unwrap();
    live.clear_cache().unwrap();
    // Each accepted `ok` must belong to the right operation: every envelope
    // targets the `code` module; the bulk variants carry the directory list
    // (plus the cache atom for the /2 forms), del_paths the mixed name/dir
    // list, clear_cache no arguments.
    let dir_terms: Vec<Term> = vec![charlist("/first"), charlist("/second")];
    let expected: Vec<(&str, Vec<Term>)> = vec![
        ("add_paths", vec![proper_list(dir_terms.clone())]),
        (
            "add_paths",
            vec![proper_list(dir_terms.clone()), atom_term("cache")],
        ),
        ("add_pathsa", vec![proper_list(dir_terms.clone())]),
        (
            "add_pathsa",
            vec![proper_list(dir_terms.clone()), atom_term("nocache")],
        ),
        ("add_pathsz", vec![proper_list(dir_terms.clone())]),
        (
            "add_pathsz",
            vec![proper_list(dir_terms.clone()), atom_term("cache")],
        ),
        (
            "del_paths",
            vec![proper_list(vec![
                atom_term("kernel"),
                charlist("/tmp/custom"),
            ])],
        ),
        ("clear_cache", vec![]),
    ];
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        expected.len(),
        "one envelope per accepted operation"
    );
    for (i, ((module, function, args), (expected_fn, expected_args))) in messages
        .iter()
        .map(extract_rpc_call)
        .zip(expected.iter())
        .enumerate()
    {
        assert!(
            matches!(&module, Term::Atom(a) if a.as_str() == "code"),
            "envelope {i} must target the code module, got {module:?}"
        );
        assert!(
            matches!(&function, Term::Atom(a) if a.as_str() == *expected_fn),
            "envelope {i} must call {expected_fn}, got {function:?}"
        );
        assert_eq!(
            extract_list_elements(&args),
            expected_args.as_slice(),
            "envelope {i} ({expected_fn}) argument mismatch"
        );
    }
}

#[test]
fn filename_and_bulk_path_replies_surface_codec_errors() {
    let mut live = build_live(vec![atom_term("unexpected")]);
    let err = live
        .where_is_file("kernel.app")
        .expect_err("unknown atom is not a filename");
    assert!(matches!(err, CodeClientError::Codec(_)), "{err:?}");

    let mut live = build_live(vec![atom_term("true")]);
    let err = live
        .add_paths(&[])
        .expect_err("bulk path mutation expects ok");
    assert!(matches!(err, CodeClientError::Codec(_)), "{err:?}");
}

#[test]
fn clear_cache_lifts_badrpc_call_and_reason() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![badrpc]);
    let err = live.clear_cache().expect_err("badrpc must remain typed");
    assert!(
        matches!(
            &err,
            CodeClientError::BadRpc {
                call: "code:clear_cache/0",
                reason,
            } if **reason == atom_term("nodedown")
        ),
        "expected BadRpc for code:clear_cache/0 preserving nodedown, got {err:?}"
    );
}

#[test]
fn advanced_inspection_and_atomic_load_flow_through_client() {
    use erly_inspect::code::blocking::{
        AtomicLoadItem, AtomicLoadOutcome, DebugInfo, DocOutcome, DocSource,
    };

    let object = Term::Tuple(vec![
        atom_term("sample"),
        Term::Binary(vec![1, 2, 3]),
        charlist("sample.beam"),
    ]);
    let doc = Term::Tuple(vec![atom_term("ok"), atom_term("docs_v1_payload")]);
    let replies = vec![
        object,
        atom_term("ok"),
        doc,
        Term::Tuple(vec![atom_term("error"), atom_term("missing")]),
        atom_term("ok"),
        proper_list(vec![atom_term("sample")]),
        atom_term("none"),
        Term::Binary(vec![4; 16]),
        Term::Binary(vec![5, 6]),
    ];
    let mut live = build_live(replies);
    let object = live
        .get_object_code(&Atom::known("sample"))
        .unwrap()
        .unwrap();
    assert_eq!(object.module, atom("sample"));
    assert_eq!(object.binary, vec![1, 2, 3]);
    assert_eq!(object.filename, "sample.beam");
    assert_eq!(
        live.atomic_load(&[AtomicLoadItem::Module(Atom::known("sample"))])
            .unwrap(),
        AtomicLoadOutcome::Loaded
    );
    assert_eq!(
        live.get_doc(&Atom::known("sample")).unwrap(),
        // The decoder unwraps OTP's {ok, Doc} envelope; Found carries the
        // docs_v1 payload itself.
        DocOutcome::Found(atom_term("docs_v1_payload"))
    );
    assert!(matches!(
        live.get_doc_with_sources(&Atom::known("sample"), &[DocSource::Eep48])
            .unwrap(),
        DocOutcome::Failed(reason) if reason.as_str() == "missing"
    ));
    live.clash().unwrap();
    assert_eq!(
        live.modified_modules().unwrap(),
        vec![Atom::known("sample")]
    );
    assert_eq!(
        live.get_debug_info(&Atom::known("sample")).unwrap(),
        DebugInfo::None
    );
    assert_eq!(live.module_md5(&[1]).unwrap(), Some(vec![4; 16]));
    assert_eq!(live.get_chunk(&[1], "Atom").unwrap(), Some(vec![5, 6]));
}

#[test]
fn advanced_methods_preserve_domain_misses_codec_errors_and_badrpc() {
    use erly_inspect::code::blocking::{AtomicLoadErrorReason, AtomicLoadOutcome};

    let atomic_failure = Term::Tuple(vec![
        atom_term("error"),
        proper_list(vec![Term::Tuple(vec![
            atom_term("missing"),
            atom_term("nofile"),
        ])]),
    ]);
    let mut live = build_live(vec![
        atom_term("error"),
        atomic_failure,
        atom_term("undefined"),
        atom_term("wrong"),
        Term::Tuple(vec![atom_term("badrpc"), atom_term("badarg")]),
    ]);
    assert_eq!(live.get_object_code(&Atom::known("missing")).unwrap(), None);
    assert_eq!(
        live.atomic_load(&[]).unwrap(),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("missing"),
            AtomicLoadErrorReason::NoFile
        )])
    );
    assert_eq!(live.module_md5(&[]).unwrap(), None);
    // The codec miss carries its call label and the offending term shape.
    let modified_modules = live.modified_modules();
    assert!(
        matches!(
            &modified_modules,
            Err(CodeClientError::Codec(CodeError::UnexpectedReply {
                call: "code:modified_modules",
                got: TermDescription::Atom(atom),
            })) if atom.as_str() == "wrong"
        ),
        "expected Codec(UnexpectedReply) for code:modified_modules, got {modified_modules:?}"
    );
    // The badrpc lift carries its call label and the preserved reason term.
    let chunk = live.get_chunk(&[], "Atom");
    assert!(
        matches!(
            &chunk,
            Err(CodeClientError::BadRpc {
                call: "code:get_chunk",
                reason,
            }) if **reason == atom_term("badarg")
        ),
        "expected BadRpc for code:get_chunk preserving badarg, got {chunk:?}"
    );
}
