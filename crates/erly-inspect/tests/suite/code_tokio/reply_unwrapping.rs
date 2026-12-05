use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::{atom_term, charlist, proper_list};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_symbols::Atom;

use erly_inspect::code::tokio::{CodeTokioClient, CodeTokioClientError};
use erly_inspect::code::{CodeError, TermDescription};

fn build_live(replies: Vec<Term>) -> CodeTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Like [`build_live`], but also returns the adapter's sent-envelope log so
/// tests can assert the outgoing RPC request, not just the decoded reply.
fn build_recording_live(
    replies: Vec<Term>,
) -> (
    CodeTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
        sent,
    )
}

fn build_failing_live() -> CodeTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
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

/// Mirror of the production `str_to_charlist` encoding: byte-valued
/// scalars as `Term::SmallInteger` (so ETF writes them compactly).
fn wire_charlist(s: &str) -> Term {
    Term::List {
        elements: s
            .chars()
            .map(|c| Term::SmallInteger(u8::try_from(c as u32).expect("byte scalar")))
            .collect(),
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Happy paths: reply envelopes flow end-to-end
// ---------------------------------------------------------------------------

/// `all_loaded` with a file-loaded module entry flows through the drive loop.
#[tokio::test]
async fn all_loaded_entry_flows_through_drive_loop() {
    let entry = Term::Tuple(vec![
        atom_term("lists"),
        charlist("/usr/lib/erlang/lib/stdlib/ebin/lists.beam"),
    ]);
    let reply = proper_list(vec![entry]);
    let live = build_live(vec![reply]);
    let result = live.all_loaded().await.expect("all_loaded");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].module.as_str(), "lists");
}

/// `which` with `non_existing` returns `None`.
#[tokio::test]
async fn which_non_existing_returns_none() {
    let live = build_live(vec![atom_term("non_existing")]);
    let result = live.which(&Atom::known("no_such")).await.expect("which");
    assert!(result.is_none());
}

/// `which` with a path returns `Some(File(path))`.
#[tokio::test]
async fn which_file_path_returns_some() {
    let reply = charlist("/usr/lib/erlang/lib/kernel/ebin/net_kernel.beam");
    let live = build_live(vec![reply]);
    let result = live.which(&Atom::known("net_kernel")).await.expect("which");
    assert!(result.is_some());
}

/// `module_status` with `modified` returns `ModuleStatus::Modified`.
#[tokio::test]
async fn module_status_modified_returns_modified() {
    use erly_inspect::code::tokio::ModuleStatus;
    let live = build_live(vec![atom_term("modified")]);
    let result = live
        .module_status(&Atom::known("mymod"))
        .await
        .expect("module_status");
    assert_eq!(result, ModuleStatus::Modified);
}

/// `module_status_all` with empty list returns empty vec.
#[tokio::test]
async fn module_status_all_empty_returns_empty() {
    let live = build_live(vec![Term::Nil]);
    let result = live.module_status_all().await.expect("module_status_all");
    assert!(result.is_empty());
}

/// `get_mode` with `interactive` returns `CodeMode::Interactive`.
#[tokio::test]
async fn get_mode_interactive_returns_interactive() {
    use erly_inspect::code::tokio::CodeMode;
    let live = build_live(vec![atom_term("interactive")]);
    let result = live.get_mode().await.expect("get_mode");
    assert_eq!(result, CodeMode::Interactive);
}

/// `get_path` returns a list of path strings.
#[tokio::test]
async fn get_path_returns_path_list() {
    let path = charlist("/usr/lib/erlang/lib/kernel/ebin");
    let reply = proper_list(vec![path]);
    let live = build_live(vec![reply]);
    let result = live.get_path().await.expect("get_path");
    assert_eq!(result.len(), 1);
    assert!(result[0].contains("kernel"));
}

/// `purge` with `true` returns `PurgeResult { did_kill: true }`.
#[tokio::test]
async fn purge_true_returns_did_kill_true() {
    use erly_inspect::code::tokio::PurgeResult;
    let live = build_live(vec![Term::Atom(Atom::from_utf8(b"true").unwrap())]);
    let result = live.purge(&Atom::known("oldmod")).await.expect("purge");
    assert_eq!(result, PurgeResult { did_kill: true });
}

/// `soft_purge` with `true` returns `SoftPurgeResult::Purged`.
#[tokio::test]
async fn soft_purge_true_returns_purged() {
    use erly_inspect::code::tokio::SoftPurgeResult;
    let live = build_live(vec![Term::Atom(Atom::from_utf8(b"true").unwrap())]);
    let result = live
        .soft_purge(&Atom::known("oldmod"))
        .await
        .expect("soft_purge");
    assert_eq!(result, SoftPurgeResult::Purged);
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver drains wakers with `Status::Unknown`, which
/// the client receives as `NodeDown`. Unlike the blocking path (where the typed
/// adapter error is returned directly), the async path funnels adapter send
/// failures through the node-down waker drain.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.all_loaded().await.unwrap_err();
    assert!(
        matches!(err, CodeTokioClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers), got {err:?}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn all_loaded_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.all_loaded().await.unwrap_err();
    assert!(
        matches!(err, CodeTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Happy paths: code-path family
// ---------------------------------------------------------------------------

/// `add_path` with `true` reply returns `Added`.
#[tokio::test]
async fn add_path_true_returns_added() {
    use erly_inspect::code::tokio::AddPathOutcome;
    let live = build_live(vec![atom_term("true")]);
    let result = live.add_path("/tmp").await.expect("add_path");
    assert_eq!(result, AddPathOutcome::Added);
}

/// `add_pathz` with `{error, bad_directory}` returns `BadDirectory`, not an
/// error.
#[tokio::test]
async fn add_pathz_bad_directory_returns_bad_directory() {
    use erly_inspect::code::tokio::AddPathOutcome;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("bad_directory")]);
    let live = build_live(vec![reply]);
    let result = live.add_pathz("/does/not/exist").await.expect("add_pathz");
    assert_eq!(result, AddPathOutcome::BadDirectory);
}

/// `add_path_cache` (explicit cache flag) with `true` reply returns
/// `Added`, same shape as the 1-arity form, and the outgoing envelope
/// calls `code:add_path/2` with the directory charlist and the `cache`
/// option atom.
#[tokio::test]
async fn add_path_cache_true_returns_added() {
    use erly_inspect::code::tokio::{AddPathOutcome, PathCache};
    let (adapter, sent) = MockAsyncAdapter::new(vec![atom_term("true")]);
    let live = CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live
        .add_path_cache("/tmp", PathCache::Cache)
        .await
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
        &[wire_charlist("/tmp"), atom_term("cache")],
        "add_path/2 must carry the directory and the cache flag on the wire"
    );
}

/// `set_path_cache` (explicit cache flag) with `true` reply returns `Set`,
/// and the outgoing envelope calls `code:set_path/2` with the complete
/// path list and the `nocache` option atom.
#[tokio::test]
async fn set_path_cache_true_returns_set() {
    use erly_inspect::code::tokio::{PathCache, SetPathOutcome};
    let (adapter, sent) = MockAsyncAdapter::new(vec![atom_term("true")]);
    let live = CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live
        .set_path_cache(&["/tmp".to_owned()], PathCache::NoCache)
        .await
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
    assert_eq!(extract_list_elements(&args[0]), &[wire_charlist("/tmp")]);
    assert!(matches!(&args[1], Term::Atom(a) if a.as_str() == "nocache"));
}

/// `del_path` with `false` reply returns `NotFound` (not an error).
#[tokio::test]
async fn del_path_false_returns_not_found() {
    use erly_inspect::code::tokio::{DelPathOutcome, PathNameOrDir};
    let live = build_live(vec![atom_term("false")]);
    let result = live
        .del_path(PathNameOrDir::Dir("/does/not/exist".to_owned()))
        .await
        .expect("del_path");
    assert_eq!(result, DelPathOutcome::NotFound);
}

/// `set_path` with `true` reply returns `Set`.
#[tokio::test]
async fn set_path_true_returns_set() {
    use erly_inspect::code::tokio::SetPathOutcome;
    let live = build_live(vec![atom_term("true")]);
    let result = live.set_path(&["/tmp".to_owned()]).await.expect("set_path");
    assert_eq!(result, SetPathOutcome::Set);
}

/// `replace_path` with `true` reply returns `Replaced`.
#[tokio::test]
async fn replace_path_true_returns_replaced() {
    use erly_inspect::code::tokio::ReplacePathOutcome;
    let live = build_live(vec![atom_term("true")]);
    let result = live
        .replace_path(&Atom::known("mnesia"), "/new/mnesia/ebin")
        .await
        .expect("replace_path");
    assert_eq!(result, ReplacePathOutcome::Replaced);
}

// ---------------------------------------------------------------------------
// Happy paths: code-loading family
// ---------------------------------------------------------------------------

fn module_reply(m: &str) -> Term {
    Term::Tuple(vec![atom_term("module"), atom_term(m)])
}

/// `load_file` with `{module, Mod}` reply returns `Loaded(Mod)`.
#[tokio::test]
async fn load_file_module_returns_loaded() {
    use erly_inspect::code::tokio::LoadOutcome;
    let live = build_live(vec![module_reply("oracle_eph")]);
    let result = live
        .load_file(&Atom::known("oracle_eph"))
        .await
        .expect("load_file");
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("oracle_eph")));
}

/// `load_file` with `{error, nofile}` reply returns `Failed(NoFile)`, not
/// an error.
#[tokio::test]
async fn load_file_nofile_returns_failed() {
    use erly_inspect::code::tokio::{LoadErrorReason, LoadOutcome};
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("nofile")]);
    let live = build_live(vec![reply]);
    let result = live
        .load_file(&Atom::known("nonexistent_module_xyz"))
        .await
        .expect("load_file");
    assert_eq!(result, LoadOutcome::Failed(LoadErrorReason::NoFile));
}

/// `load_abs` with `{module, Mod}` reply returns `Loaded(Mod)`, and the
/// outgoing envelope calls the one-argument `code:load_abs/1` with the
/// filename charlist as its only argument.
#[tokio::test]
async fn load_abs_module_returns_loaded() {
    use erly_inspect::code::tokio::LoadOutcome;
    let (live, sent) = build_recording_live(vec![module_reply("oracle_eph")]);
    let result = live.load_abs("/tmp/oracle_eph").await.expect("load_abs");
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("oracle_eph")));
    let messages = sent.lock().unwrap();
    let (module, function, args) = extract_rpc_call(&messages[0]);
    assert!(matches!(&module, Term::Atom(a) if a.as_str() == "code"));
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "load_abs"),
        "load_abs must route to load_abs/1, got {function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[wire_charlist("/tmp/oracle_eph")],
        "load_abs/1 must carry the filename as its only argument"
    );
}

/// `load_abs2` with `{module, Mod}` reply returns `Loaded(Mod)`, and the
/// outgoing envelope calls the two-argument `code:load_abs/2` with the
/// filename charlist and the explicit module atom. The canned reply names
/// a module distinct from the filename's basename so a client that derives
/// the module from the filename (or the decoder that reports it from the
/// request instead of the reply) cannot pass.
#[tokio::test]
async fn load_abs2_module_returns_loaded() {
    use erly_inspect::code::tokio::LoadOutcome;
    let (live, sent) = build_recording_live(vec![module_reply("renamed_module")]);
    let result = live
        .load_abs2("/tmp/renamed_file", &Atom::known("renamed_module"))
        .await
        .expect("load_abs2");
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("renamed_module")));
    let messages = sent.lock().unwrap();
    let (module, function, args) = extract_rpc_call(&messages[0]);
    assert!(matches!(&module, Term::Atom(a) if a.as_str() == "code"));
    assert!(
        matches!(&function, Term::Atom(a) if a.as_str() == "load_abs"),
        "load_abs2 must route to load_abs/2, got {function:?}"
    );
    assert_eq!(
        extract_list_elements(&args),
        &[
            wire_charlist("/tmp/renamed_file"),
            atom_term("renamed_module")
        ],
        "load_abs/2 must carry the filename and the explicit module atom"
    );
}

/// `load_binary` with `{module, Mod}` reply returns `Loaded(Mod)`, and the
/// outgoing envelope calls `code:load_binary/3` carrying the module atom,
/// the record-keeping filename, and the complete byte payload.
#[tokio::test]
async fn load_binary_module_returns_loaded() {
    use erly_inspect::code::tokio::LoadOutcome;
    let (live, sent) = build_recording_live(vec![module_reply("oracle_lb")]);
    let result = live
        .load_binary(&Atom::known("oracle_lb"), "oracle_lb.beam", vec![1, 2, 3])
        .await
        .expect("load_binary");
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("oracle_lb")));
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
            wire_charlist("oracle_lb.beam"),
            Term::Binary(vec![1, 2, 3]),
        ],
        "load_binary/3 must carry the module, filename, and byte payload"
    );
}

/// `ensure_loaded` with `{module, Mod}` reply returns `Loaded(Mod)`.
#[tokio::test]
async fn ensure_loaded_module_returns_loaded() {
    use erly_inspect::code::tokio::LoadOutcome;
    let live = build_live(vec![module_reply("lists")]);
    let result = live
        .ensure_loaded(&Atom::known("lists"))
        .await
        .expect("ensure_loaded");
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("lists")));
}

/// `ensure_modules_loaded` with `ok` reply returns `AllLoaded`.
#[tokio::test]
async fn ensure_modules_loaded_ok_returns_all_loaded() {
    use erly_inspect::code::tokio::EnsureModulesLoadedOutcome;
    let live = build_live(vec![atom_term("ok")]);
    let result = live
        .ensure_modules_loaded([Atom::known("lists"), Atom::known("kernel")])
        .await
        .expect("ensure_modules_loaded");
    assert_eq!(result, EnsureModulesLoadedOutcome::AllLoaded);
}

/// `delete` with `true` reply returns `DeleteResult { deleted: true }`.
#[tokio::test]
async fn delete_true_returns_deleted_true() {
    use erly_inspect::code::tokio::DeleteResult;
    let live = build_live(vec![atom_term("true")]);
    let result = live
        .delete(&Atom::known("oracle_lb"))
        .await
        .expect("delete");
    assert_eq!(result, DeleteResult { deleted: true });
}

/// `delete` with `false` reply returns `DeleteResult { deleted: false }`,
/// not an error.
#[tokio::test]
async fn delete_false_returns_deleted_false() {
    use erly_inspect::code::tokio::DeleteResult;
    let live = build_live(vec![atom_term("false")]);
    let result = live
        .delete(&Atom::known("busy_module"))
        .await
        .expect("delete");
    assert_eq!(result, DeleteResult { deleted: false });
}

// ---------------------------------------------------------------------------
// Filename, loaded-module, bulk path, and cache operations
// ---------------------------------------------------------------------------

#[tokio::test]
async fn filename_and_loaded_module_queries_flow_through_drive_loop() {
    use erly_inspect::code::tokio::ModuleSource;

    let replies = vec![
        charlist("/otp/lib/kernel.app"),
        atom_term("non_existing"),
        Term::Tuple(vec![atom_term("file"), atom_term("preloaded")]),
        atom_term("false"),
    ];
    let (live, sent) = build_recording_live(replies);
    assert_eq!(
        live.where_is_file("kernel.app").await.unwrap(),
        Some("/otp/lib/kernel.app".to_owned())
    );
    assert_eq!(live.where_is_file("missing.file").await.unwrap(), None);
    assert_eq!(
        live.is_loaded(&Atom::known("erlang")).await.unwrap(),
        Some(ModuleSource::Preloaded)
    );
    assert_eq!(
        live.is_loaded(&Atom::known("missing_module"))
            .await
            .unwrap(),
        None
    );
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
        &[wire_charlist("kernel.app")],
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
        &[wire_charlist("missing.file")],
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

#[tokio::test]
async fn bulk_path_and_cache_variants_accept_otp_ok_replies() {
    use erly_inspect::code::tokio::{PathCache, PathNameOrDir};

    let (live, sent) = build_recording_live(vec![atom_term("ok"); 8]);
    let dirs = vec!["/first".to_owned(), "/second".to_owned()];
    live.add_paths(&dirs).await.unwrap();
    live.add_paths_cache(&dirs, PathCache::Cache).await.unwrap();
    live.add_pathsa(&dirs).await.unwrap();
    live.add_pathsa_cache(&dirs, PathCache::NoCache)
        .await
        .unwrap();
    live.add_pathsz(&dirs).await.unwrap();
    live.add_pathsz_cache(&dirs, PathCache::Cache)
        .await
        .unwrap();
    live.del_paths(&[
        PathNameOrDir::Name(Atom::known("kernel")),
        PathNameOrDir::Dir("/tmp/custom".to_owned()),
    ])
    .await
    .unwrap();
    live.clear_cache().await.unwrap();
    // Each accepted `ok` must belong to the right operation: every envelope
    // targets the `code` module; the bulk variants carry the directory list
    // (plus the cache atom for the /2 forms), del_paths the mixed name/dir
    // list, clear_cache no arguments.
    let dir_terms: Vec<Term> = vec![wire_charlist("/first"), wire_charlist("/second")];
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
                wire_charlist("/tmp/custom"),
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

#[tokio::test]
async fn filename_and_bulk_path_replies_surface_codec_errors() {
    let live = build_live(vec![atom_term("unexpected")]);
    let err = live
        .where_is_file("kernel.app")
        .await
        .expect_err("unknown atom is not a filename");
    assert!(matches!(err, CodeTokioClientError::Codec(_)), "{err:?}");

    let live = build_live(vec![atom_term("true")]);
    let err = live
        .add_paths(&[])
        .await
        .expect_err("bulk path mutation expects ok");
    assert!(matches!(err, CodeTokioClientError::Codec(_)), "{err:?}");
}

#[tokio::test]
async fn clear_cache_lifts_badrpc_call_and_reason() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![badrpc]);
    let err = live
        .clear_cache()
        .await
        .expect_err("badrpc must remain typed");
    assert!(
        matches!(
            &err,
            CodeTokioClientError::BadRpc {
                call: "code:clear_cache/0",
                reason,
            } if **reason == atom_term("nodedown")
        ),
        "expected BadRpc for code:clear_cache/0 preserving nodedown, got {err:?}"
    );
}

#[tokio::test]
async fn advanced_inspection_and_atomic_load_flow_through_async_client() {
    use erly_inspect::code::tokio::{
        AtomicLoadItem, AtomicLoadOutcome, DebugInfo, DocOutcome, DocSource,
    };

    let replies = vec![
        Term::Tuple(vec![
            atom_term("sample"),
            Term::Binary(vec![1, 2, 3]),
            charlist("sample.beam"),
        ]),
        atom_term("ok"),
        Term::Tuple(vec![atom_term("ok"), atom_term("docs_v1_payload")]),
        Term::Tuple(vec![atom_term("error"), atom_term("missing")]),
        atom_term("ok"),
        proper_list(vec![atom_term("sample")]),
        atom_term("none"),
        Term::Binary(vec![4; 16]),
        Term::Binary(vec![5, 6]),
    ];
    let live = build_live(replies);
    let object = live
        .get_object_code(&Atom::known("sample"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(object.module, Atom::known("sample"));
    assert_eq!(object.binary, vec![1, 2, 3]);
    assert_eq!(object.filename, "sample.beam");
    assert_eq!(
        live.atomic_load(&[AtomicLoadItem::Module(Atom::known("sample"))])
            .await
            .unwrap(),
        AtomicLoadOutcome::Loaded
    );
    assert_eq!(
        live.get_doc(&Atom::known("sample")).await.unwrap(),
        // The decoder unwraps OTP's {ok, Doc} envelope; Found carries the
        // docs_v1 payload itself.
        DocOutcome::Found(atom_term("docs_v1_payload"))
    );
    assert!(matches!(
        live.get_doc_with_sources(&Atom::known("sample"), &[DocSource::DebugInfo])
            .await
            .unwrap(),
        DocOutcome::Failed(reason) if reason.as_str() == "missing"
    ));
    live.clash().await.unwrap();
    assert_eq!(
        live.modified_modules().await.unwrap(),
        vec![Atom::known("sample")]
    );
    assert_eq!(
        live.get_debug_info(&Atom::known("sample")).await.unwrap(),
        DebugInfo::None
    );
    assert_eq!(live.module_md5(&[1]).await.unwrap(), Some(vec![4; 16]));
    assert_eq!(
        live.get_chunk(&[1], "Atom").await.unwrap(),
        Some(vec![5, 6])
    );
}

#[tokio::test]
async fn advanced_async_methods_preserve_misses_errors_and_badrpc() {
    use erly_inspect::code::tokio::{AtomicLoadErrorReason, AtomicLoadOutcome};

    let atomic_failure = Term::Tuple(vec![
        atom_term("error"),
        proper_list(vec![Term::Tuple(vec![
            atom_term("missing"),
            atom_term("nofile"),
        ])]),
    ]);
    let live = build_live(vec![
        atom_term("error"),
        atomic_failure,
        atom_term("undefined"),
        atom_term("wrong"),
        Term::Tuple(vec![atom_term("badrpc"), atom_term("badarg")]),
    ]);
    assert_eq!(
        live.get_object_code(&Atom::known("missing")).await.unwrap(),
        None
    );
    assert_eq!(
        live.atomic_load(&[]).await.unwrap(),
        AtomicLoadOutcome::Failed(vec![(
            Atom::known("missing"),
            AtomicLoadErrorReason::NoFile
        )])
    );
    assert_eq!(live.module_md5(&[]).await.unwrap(), None);
    // The codec miss carries its call label and the offending term shape.
    let modified_modules = live.modified_modules().await;
    assert!(
        matches!(
            &modified_modules,
            Err(CodeTokioClientError::Codec(CodeError::UnexpectedReply {
                call: "code:modified_modules",
                got: TermDescription::Atom(atom),
            })) if atom.as_str() == "wrong"
        ),
        "expected Codec(UnexpectedReply) for code:modified_modules, got {modified_modules:?}"
    );
    // The badrpc lift carries its call label and the preserved reason term.
    let chunk = live.get_chunk(&[], "Atom").await;
    assert!(
        matches!(
            &chunk,
            Err(CodeTokioClientError::BadRpc {
                call: "code:get_chunk",
                reason,
            }) if **reason == atom_term("badarg")
        ),
        "expected BadRpc for code:get_chunk preserving badarg, got {chunk:?}"
    );
}
