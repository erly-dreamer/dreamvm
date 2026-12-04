use erly_inspect::cover::tokio::{
    CoverConfig, CoverPath, CoverTokioClient, CoverTokioClientError, CoverageMode,
};
use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::extract_alias;
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError};
use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

/// Extract the RPC call target `(module, function)` from a `RegSend`
/// envelope (`{'$gen_call', From, {call, M, F, Args, Gleader}}`).
fn extract_mf(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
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

/// Extract the RPC argument list from a `RegSend` envelope.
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

fn error_tuple(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("error"), reason])
}

/// Build a proper list term from a Vec of terms.
fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Build a list of atom terms (e.g. loaded modules).
fn atom_list(names: &[&str]) -> Term {
    proper_list(names.iter().map(|s| atom_term(s)).collect())
}

/// Build a function-level coverage entry: `{{FName, Arity}, true}`.
fn fn_coverage_entry(fname: &str, arity: i32, hit: bool) -> Term {
    let key = Term::Tuple(vec![atom_term(fname), Term::Integer(arity)]);
    Term::Tuple(vec![key, atom_term(if hit { "true" } else { "false" })])
}

/// Build a line-level coverage entry: `{Line, true|false}`.
fn line_coverage_entry(line: i32, hit: bool) -> Term {
    Term::Tuple(vec![
        Term::Integer(line),
        atom_term(if hit { "true" } else { "false" }),
    ])
}

/// Build a native client backed by the given reply queue.
///
/// The reply queue must contain enough terms to serve every RPC the test
/// exercises. Replies are consumed FIFO by the MockAsyncAdapter.
fn build_client(replies: Vec<Term>) -> CoverTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_client() -> CoverTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Test adapter that answers lifecycle RPCs immediately, then withholds
/// coverage replies until two module requests are outstanding.
///
/// A sequential snapshot times out against this adapter. A pipelined snapshot
/// receives both replies in one event batch.
struct PipelineAdapter {
    replies: VecDeque<Term>,
    pending: VecDeque<(Ref, Pid)>,
    sends: usize,
}

#[derive(Debug)]
struct PipelineError;

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("pipeline adapter error")
    }
}

impl std::error::Error for PipelineError {}

impl PipelineAdapter {
    fn new(replies: Vec<Term>) -> Self {
        Self {
            replies: replies.into(),
            pending: VecDeque::new(),
            sends: 0,
        }
    }

    fn reply_event(alias: Ref, from: Pid, reply: Term) -> DistEvent {
        let tag = Term::List {
            elements: vec![atom_term("alias")],
            tail: Box::new(Term::Reference(alias.clone())),
        };
        DistEvent::Message(Box::new(DistMessage::AliasSend {
            from,
            alias,
            message: Term::Tuple(vec![tag, reply]),
            trace_token: None,
        }))
    }
}

impl PipelineAdapter {
    /// The record-the-message step shared by [`AsyncAdapter::send`] and
    /// [`AsyncAdapter::enqueue`]. This adapter has no socket, so the two
    /// differ only in that `send` is `async`.
    fn record_send(&mut self, msg: DistMessage) -> Result<(), PipelineError> {
        self.sends += 1;
        if let Some(alias) = extract_alias(&msg) {
            self.pending.push_back(alias);
        }
        Ok(())
    }
}

impl AsyncAdapter for PipelineAdapter {
    type Error = PipelineError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        self.record_send(msg)
    }

    /// Records the message exactly as [`AsyncAdapter::send`] does; this
    /// adapter buffers nothing, so nothing is ever left to flush.
    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        self.record_send(msg).map_err(EnqueueError::Fatal)
    }

    /// Always `Ok(0)`: [`AsyncAdapter::enqueue`] left nothing queued.
    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        Ok(0)
    }

    /// Always `0`: this adapter records messages rather than buffering bytes.
    fn pending_write_bytes(&self) -> usize {
        0
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        tokio::task::yield_now().await;

        let ready = self.sends <= 3 || self.pending.len() >= 2;
        if !ready {
            return Ok(Vec::new());
        }

        let mut events = Vec::with_capacity(self.pending.len());
        while let Some((alias, from)) = self.pending.pop_front() {
            let Some(reply) = self.replies.pop_front() else {
                break;
            };
            events.push(Self::reply_event(alias, from, reply));
        }
        Ok(events)
    }

    fn negotiated_flags(&self) -> DFlags {
        DFlags::default()
    }
}

/// Default config for the native path, single module.
fn native_config_include(module: &str) -> CoverConfig {
    CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::Include(vec![Atom::known(module)]),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// coverage_support/0 reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn coverage_support_true_reply() {
    let client = build_client(vec![atom_term("true")]);
    let result = client.coverage_support().await;
    assert!(result.unwrap());
}

#[tokio::test]
async fn coverage_support_false_reply() {
    let client = build_client(vec![atom_term("false")]);
    let result = client.coverage_support().await;
    assert!(!result.unwrap());
}

#[tokio::test]
async fn coverage_support_undef_badrpc_returns_coverage_support_undef() {
    // OTP < 27: coverage_support/0 is undefined.
    // Per ecosystem-citizenship discipline, this surfaces as a typed error
    // (CoverageSupportUndef) rather than silently returning false.
    let undef_reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("undef"), Term::Nil]),
    ]);
    let reply = badrpc(undef_reason);
    let client = build_client(vec![reply]);
    let err = client.coverage_support().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::CoverageSupportUndef),
        "expected CoverageSupportUndef for undef badrpc, got {err:?}"
    );
}

#[tokio::test]
async fn coverage_support_unexpected_atom_is_error() {
    let client = build_client(vec![atom_term("maybe")]);
    let err = client.coverage_support().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// begin / form-patch rejection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn begin_explicit_form_patch_returns_deferred() {
    let mut client = build_client(vec![]);
    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        ..Default::default()
    };
    let err = client.begin(config).await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::FormPatchDeferred { .. }),
        "expected FormPatchDeferred, got {err:?}"
    );
}

#[tokio::test]
async fn begin_auto_branch_mode_returns_deferred() {
    // Auto + Branch -> resolve_path returns FormPatch -> FormPatchDeferred.
    // coverage_support probe returns true; resolve_path still routes Branch to
    // FormPatch (no native branch hook).
    let mut client = build_client(vec![atom_term("true")]);
    let config = CoverConfig {
        path: CoverPath::Auto,
        mode: CoverageMode::Branch,
        ..Default::default()
    };
    let err = client.begin(config).await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::FormPatchDeferred { .. }),
        "expected FormPatchDeferred for Branch mode, got {err:?}"
    );
}

#[tokio::test]
async fn begin_explicit_native_no_support_returns_cover_not_available() {
    // Explicit Native + coverage_support = false -> CoverNotAvailable.
    let mut client = build_client(vec![atom_term("false")]);
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        ..Default::default()
    };
    let err = client.begin(config).await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::CoverNotAvailable { .. }),
        "expected CoverNotAvailable, got {err:?}"
    );
}

#[tokio::test]
async fn begin_native_success_function_mode() {
    // begin sequence: coverage_support -> erlang:loaded -> set_coverage_mode
    let replies = vec![
        atom_term("true"),      // coverage_support
        atom_list(&["my_mod"]), // erlang:loaded (roster query precedes the mode write)
        atom_term("function"),  // set_coverage_mode returns previous mode atom
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    let result = client.begin(config).await;
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn begin_loaded_badrpc_lifts_to_bad_rpc() {
    // begin sequence with ModuleFilter::All queries erlang:loaded/0 after
    // coverage_support and BEFORE set_coverage_mode, so a failed roster
    // query cannot strand the peer's future-load default. A badrpc on
    // loaded/0 (e.g. the node going down mid-call) must surface as the
    // top-level BadRpc variant with the reason term preserved, not
    // flattened into UnexpectedReply.
    let replies = vec![
        atom_term("true"),             // coverage_support
        badrpc(atom_term("nodedown")), // erlang:loaded/0 (before the mode write)
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let mut client = CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::All,
        ..Default::default()
    };
    let err = client.begin(config).await.unwrap_err();
    match err {
        CoverTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erlang:loaded/0");
            assert!(
                matches!(reason.as_ref(), Term::Atom(a) if a.as_str() == "nodedown"),
                "reason term not preserved: {reason:?}"
            );
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
    // The roster query failed before the mode write: the only sends are
    // the coverage_support probe and the loaded/0 request itself; no
    // set_coverage_mode RPC may have been sent.
    let sent_count = sent.lock().unwrap().len();
    assert_eq!(
        sent_count, 2,
        "a failed roster query must not reach set_coverage_mode, sent {sent_count}"
    );
}

#[tokio::test]
async fn begin_coverage_support_badrpc_lifts_to_bad_rpc() {
    let mut client = build_client(vec![badrpc(atom_term("nodedown"))]);
    let config = CoverConfig {
        path: CoverPath::Auto,
        mode: CoverageMode::Function,
        ..Default::default()
    };
    // A non-undef badrpc from coverage_support (remote crash / nodedown) is
    // not a capability signal: it surfaces as the top-level BadRpc variant
    // with the reason term preserved, not flattened into UnexpectedReply.
    let err = client.begin(config).await.unwrap_err();
    match err {
        CoverTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "code:coverage_support/0");
            assert!(
                matches!(reason.as_ref(), Term::Atom(a) if a.as_str() == "nodedown"),
                "reason term not preserved: {reason:?}"
            );
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// snapshot
// ---------------------------------------------------------------------------

#[tokio::test]
async fn snapshot_not_begun_returns_session_not_begun() {
    let client = build_client(vec![]);
    let err = client.snapshot().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::SessionNotBegun { .. }),
        "expected SessionNotBegun when session not begun, got {err:?}"
    );
}

#[tokio::test]
async fn snapshot_function_mode_returns_snapshot() {
    // begin: coverage_support + set_coverage_mode + erlang:loaded
    // snapshot: get_coverage for "my_mod"
    let fn_entry = fn_coverage_entry("go", 0, true);
    let replies = vec![
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
        proper_list(vec![fn_entry]),
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    client.begin(config).await.unwrap();
    let snap = client.snapshot().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].functions.len(), 1);
    let f = &snap.modules[0].functions[0];
    assert_eq!(f.function.as_str(), "go");
    assert_eq!(f.hit, Some(true));
}

#[tokio::test]
async fn snapshot_pipelines_module_rpcs() {
    let replies = vec![
        atom_term("true"),
        atom_list(&["mod_a", "mod_b"]),
        atom_term("function"),
        proper_list(vec![fn_coverage_entry("run_a", 0, true)]),
        proper_list(vec![fn_coverage_entry("run_b", 0, false)]),
    ];
    let adapter = PipelineAdapter::new(replies);
    let mut client = CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.set_rpc_timeout(Duration::from_millis(100));
    client
        .begin(CoverConfig {
            path: CoverPath::Native,
            mode: CoverageMode::Function,
            module_filter: erly_inspect::cover::tokio::ModuleFilter::Include(vec![
                Atom::known("mod_a"),
                Atom::known("mod_b"),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();

    let snapshot = client.snapshot().await.unwrap();
    assert_eq!(snapshot.modules.len(), 2);
    assert_eq!(snapshot.modules[0].module.as_str(), "mod_a");
    assert_eq!(snapshot.modules[1].module.as_str(), "mod_b");
}

#[tokio::test]
async fn snapshot_not_covered_module_skipped() {
    // get_coverage/2 raises badarg for a module loaded before set_coverage_mode.
    // OTP wraps it as {badrpc, {'EXIT', {badarg, _}}} on the rex path.
    let exit_badarg = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("badarg"), Term::Nil]),
    ]);
    let not_covered_reply = badrpc(exit_badarg);
    let replies = vec![
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
        not_covered_reply,
    ];
    // Keep the send record: the expected empty snapshot is only meaningful
    // if the selected module's coverage request was issued and its
    // not-covered reply consumed.
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let mut client = CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let config = native_config_include("my_mod");
    client.begin(config).await.unwrap();
    // NotCovered is silently skipped; snapshot is empty (module not included).
    let snap = client.snapshot().await.unwrap();
    assert_eq!(
        snap.modules.len(),
        0,
        "not-covered module should be skipped"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "3 begin RPCs + 1 get_coverage expected, got {}",
        messages.len()
    );
    let (m, f) = extract_mf(&messages[3]);
    assert_eq!((m.as_str(), f.as_str()), ("code", "get_coverage"));
    assert_eq!(
        extract_args(&messages[3]),
        vec![
            Term::Atom(Atom::known("function")),
            Term::Atom(Atom::known("my_mod"))
        ],
        "the coverage request must target my_mod at function level"
    );
}

/// Native `snapshot_and_reset` resets exactly what the snapshot reported.
/// A module the snapshot skipped as NotCovered must not receive a
/// `reset_coverage` request: `code:reset_coverage/1` raises badarg for a
/// module the peer never covered.
#[tokio::test]
async fn snapshot_and_reset_skips_reset_for_not_covered_module() {
    let exit_badarg = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("badarg"), Term::Nil]),
    ]);
    let replies = vec![
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
        badrpc(exit_badarg),
        // Deliberately no reset reply: a reset request for the skipped
        // module would have nothing to consume.
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let mut client = CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.begin(native_config_include("my_mod")).await.unwrap();

    let snap = client
        .snapshot_and_reset()
        .await
        .expect("snapshot_and_reset");
    assert!(
        snap.modules.is_empty(),
        "the NotCovered module is skipped, got {:?}",
        snap.modules
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "3 begin RPCs + 1 get_coverage expected, got {}",
        messages.len()
    );
    assert!(
        messages.iter().all(|msg| {
            let (m, f) = extract_mf(msg);
            (m.as_str(), f.as_str()) != ("code", "reset_coverage")
        }),
        "the NotCovered module must not be reset"
    );
}

// ---------------------------------------------------------------------------
// reset
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reset_not_begun_returns_session_not_begun() {
    let client = build_client(vec![]);
    let err = client.reset().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::SessionNotBegun { .. }),
        "expected SessionNotBegun when session not begun, got {err:?}"
    );
}

#[tokio::test]
async fn reset_ok_reply_succeeds() {
    let replies = vec![
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
        atom_term("ok"), // reset_coverage returns ok
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    client.begin(config).await.unwrap();
    let result = client.reset().await;
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn reset_pipelines_module_rpcs() {
    let replies = vec![
        atom_term("true"),
        atom_list(&["mod_a", "mod_b"]),
        atom_term("function"),
        atom_term("ok"),
        atom_term("ok"),
    ];
    let adapter = PipelineAdapter::new(replies);
    let mut client = CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    client.set_rpc_timeout(Duration::from_millis(100));
    client
        .begin(CoverConfig {
            path: CoverPath::Native,
            mode: CoverageMode::Function,
            module_filter: erly_inspect::cover::tokio::ModuleFilter::Include(vec![
                Atom::known("mod_a"),
                Atom::known("mod_b"),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();

    client.reset().await.unwrap();
}

#[tokio::test]
async fn reset_unexpected_reply_surfaces_unexpected_reply() {
    // `code:reset_coverage/1` never produces `{error, Reason}`. It returns
    // `ok` or raises `badarg` (surfaced as `{badrpc, {'EXIT', {badarg, _}}}`).
    // An `{error, _}` shape is therefore `UnexpectedReply`, not a dedicated
    // `ResetFailed` variant (which no longer exists).
    let error_reply = error_tuple(atom_term("not_supported"));
    let replies = vec![
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
        error_reply,
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    client.begin(config).await.unwrap();
    let err = client.reset().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// snapshot_and_reset
// ---------------------------------------------------------------------------

#[tokio::test]
async fn snapshot_and_reset_not_begun_returns_session_not_begun() {
    let client = build_client(vec![]);
    let err = client.snapshot_and_reset().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::SessionNotBegun { .. }),
        "expected SessionNotBegun when session not begun, got {err:?}"
    );
}

#[tokio::test]
async fn snapshot_and_reset_returns_snapshot_and_zeroes() {
    let fn_entry = fn_coverage_entry("go", 0, true);
    let replies = vec![
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
        proper_list(vec![fn_entry]), // snapshot get_coverage
        atom_term("ok"),             // reset reset_coverage
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    client.begin(config).await.unwrap();
    let snap = client.snapshot_and_reset().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
    let f = &snap.modules[0].functions[0];
    assert_eq!(f.hit, Some(true));
}

// ---------------------------------------------------------------------------
// end
// ---------------------------------------------------------------------------

#[tokio::test]
async fn end_not_begun_returns_session_not_begun() {
    let mut client = build_client(vec![]);
    let err = client.end().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::SessionNotBegun { .. }),
        "expected SessionNotBegun when session not begun, got {err:?}"
    );
}

#[tokio::test]
async fn end_returns_final_snapshot() {
    let fn_entry = fn_coverage_entry("run", 1, false);
    let replies = vec![
        atom_term("true"),           // coverage_support
        atom_list(&["my_mod"]),      // erlang:loaded
        atom_term("function"),       // set_coverage_mode (begin)
        proper_list(vec![fn_entry]), // get_coverage (snapshot in end)
        atom_term("none"),           // set_coverage_mode(none) in end
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    client.begin(config).await.unwrap();
    let snap = client.end().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
    let f = &snap.modules[0].functions[0];
    assert_eq!(f.function.as_str(), "run");
    assert_eq!(f.hit, Some(false));
}

#[tokio::test]
async fn end_then_begin_again_is_allowed() {
    // after end(), state is reset; a second begin should work.
    let fn_entry = fn_coverage_entry("run", 0, true);
    let replies = vec![
        // first begin
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
        // first end: snapshot + set_coverage_mode(none)
        proper_list(vec![fn_entry.clone()]),
        atom_term("none"), // set_coverage_mode(none) reply
        // second begin
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("function"),
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    client.begin(config.clone()).await.unwrap();
    client.end().await.unwrap();
    client.begin(config).await.unwrap();
}

/// A second `begin` while a session is active is rejected client-side
/// before any RPC: replacing the recorded mode and roster would skip the
/// active session's final snapshot. The first session must remain
/// endable with its own roster intact.
#[tokio::test]
async fn begin_while_active_is_rejected_and_first_session_still_ends() {
    let fn_entry = fn_coverage_entry("run", 0, true);
    let replies = vec![
        // first begin
        atom_term("true"),      // coverage_support
        atom_list(&["my_mod"]), // erlang:loaded
        atom_term("function"),  // set_coverage_mode
        // end: final snapshot + set_coverage_mode(none)
        proper_list(vec![fn_entry]),
        atom_term("none"), // set_coverage_mode(none) reply
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let mut client = CoverTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let config = native_config_include("my_mod");
    client.begin(config.clone()).await.unwrap();
    let sent_after_begin = sent.lock().unwrap().len();

    let err = client.begin(config).await.unwrap_err();
    assert!(
        matches!(
            err,
            CoverTokioClientError::SessionAlreadyBegun { call: "begin" }
        ),
        "expected SessionAlreadyBegun, got {err:?}"
    );
    assert_eq!(
        sent.lock().unwrap().len(),
        sent_after_begin,
        "a rejected begin must not issue any RPC"
    );

    // The first session still owns its mode and roster, so `end` collects
    // its final snapshot and clears the peer mode.
    let snap = client.end().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
    let f = &snap.modules[0].functions[0];
    assert_eq!(f.function.as_str(), "run");
}

// ---------------------------------------------------------------------------
// between
// ---------------------------------------------------------------------------

#[tokio::test]
async fn between_runs_operation_and_returns_final_snapshot() {
    let fn_entry = fn_coverage_entry("run", 0, true);
    let replies = vec![
        atom_term("true"),           // coverage_support
        atom_list(&["my_mod"]),      // erlang:loaded
        atom_term("function"),       // set_coverage_mode (begin)
        proper_list(vec![fn_entry]), // get_coverage (snapshot in end)
        atom_term("none"),           // set_coverage_mode(none) in end
    ];
    let mut client = build_client(replies);
    let config = native_config_include("my_mod");
    let (value, snap) = client
        .between(config, || async { "operation-result" })
        .await
        .expect("between");
    assert_eq!(value, "operation-result");
    assert_eq!(snap.modules.len(), 1);
    let f = &snap.modules[0].functions[0];
    assert_eq!(f.function.as_str(), "run");
    assert_eq!(f.hit, Some(true));
}

// ---------------------------------------------------------------------------
// line coverage mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn snapshot_line_mode_returns_line_entries() {
    let line1 = line_coverage_entry(3, true);
    let line2 = line_coverage_entry(7, false);
    let replies = vec![
        atom_term("true"),
        atom_list(&["my_mod"]),
        atom_term("line"),
        proper_list(vec![line1, line2]),
    ];
    let mut client = build_client(replies);
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Line,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::Include(vec![Atom::known(
            "my_mod",
        )]),
        ..Default::default()
    };
    client.begin(config).await.unwrap();
    let snap = client.snapshot().await.unwrap();
    // Lines are collected under a placeholder function entry.
    assert_eq!(snap.modules.len(), 1);
    let placeholder = &snap.modules[0].functions[0];
    let lines = &placeholder.line_coverage;
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].line, 3);
    assert!(lines[0].hit);
    assert_eq!(lines[1].line, 7);
    assert!(!lines[1].hit);
}

// ---------------------------------------------------------------------------
// NodeDown from failing adapter
// ---------------------------------------------------------------------------

#[tokio::test]
async fn coverage_support_node_down_surfaces_node_down() {
    let client = build_failing_client();
    let err = client.coverage_support().await.unwrap_err();
    assert!(
        matches!(err, CoverTokioClientError::NodeDown { .. }),
        "expected NodeDown from failing adapter, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// peer()
// ---------------------------------------------------------------------------

#[tokio::test]
async fn peer_returns_mock_peer_info() {
    let client = build_client(vec![]);
    let peer = client.peer();
    // mock_peer_info() returns "target@127.0.0.1".
    assert_eq!(
        peer.name.as_str(),
        "target@127.0.0.1",
        "peer name mismatch: {peer:?}"
    );
}

// ---------------------------------------------------------------------------
// rpc_timeout / set_rpc_timeout
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rpc_timeout_is_configurable() {
    use std::time::Duration;
    let mut client = build_client(vec![]);
    let default_timeout = client.rpc_timeout();
    client.set_rpc_timeout(Duration::from_secs(30));
    assert_eq!(client.rpc_timeout(), Duration::from_secs(30));
    assert_ne!(client.rpc_timeout(), default_timeout);
}

// ---------------------------------------------------------------------------
// FunctionCounters mode (audit item 10a)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn begin_native_success_function_counters_mode() {
    // FunctionCounters mode: get_coverage replies with integer counts.
    let key = Term::Tuple(vec![atom_term("my_fun"), Term::Integer(0)]);
    let item = Term::Tuple(vec![key, Term::Integer(5)]); // count=5
    let replies = vec![
        atom_term("true"),              // coverage_support
        atom_list(&["my_mod"]),         // erlang:loaded
        atom_term("function_counters"), // set_coverage_mode returns previous mode
        proper_list(vec![item]),        // get_coverage (in end)
        atom_term("none"),              // set_coverage_mode(none) in end
    ];
    let mut client = build_client(replies);
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::FunctionCounters,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::Include(vec![Atom::known(
            "my_mod",
        )]),
        ..Default::default()
    };
    client.begin(config).await.unwrap();
    let snap = client.end().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
    let f = &snap.modules[0].functions[0];
    assert_eq!(f.function.as_str(), "my_fun");
    assert_eq!(f.arity, 0);
    assert_eq!(f.hit, Some(true), "count=5 => hit");
    assert_eq!(f.call_count, Some(5));
}

// ---------------------------------------------------------------------------
// LineCounters mode (audit item 10b)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn begin_native_success_line_counters_mode() {
    // LineCounters mode: get_coverage replies with {Line, Count} entries.
    let item1 = Term::Tuple(vec![Term::Integer(10), Term::Integer(3)]);
    let item2 = Term::Tuple(vec![Term::Integer(15), Term::Integer(0)]);
    let replies = vec![
        atom_term("true"),               // coverage_support
        atom_list(&["my_mod"]),          // erlang:loaded
        atom_term("line_counters"),      // set_coverage_mode returns previous mode
        proper_list(vec![item1, item2]), // get_coverage (in end)
        atom_term("none"),               // set_coverage_mode(none) in end
    ];
    let mut client = build_client(replies);
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::LineCounters,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::Include(vec![Atom::known(
            "my_mod",
        )]),
        ..Default::default()
    };
    client.begin(config).await.unwrap();
    let snap = client.end().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
    let placeholder = &snap.modules[0].functions[0];
    let lines = &placeholder.line_coverage;
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].line, 10);
    assert!(lines[0].hit, "count=3 => hit");
    assert_eq!(lines[0].call_count, Some(3));
    assert_eq!(lines[1].line, 15);
    assert!(!lines[1].hit, "count=0 => not hit");
    assert_eq!(lines[1].call_count, Some(0));
}

// ---------------------------------------------------------------------------
// ModuleFilter::All strips stdlib (audit item 10c)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn begin_with_module_filter_all() {
    // ModuleFilter::All: loaded includes my_mod and kernel (stdlib).
    // resolve_module_filter must drop kernel but keep my_mod.
    // The instrument set passed to set_coverage_mode/get_coverage is [my_mod].
    let fn_entry = fn_coverage_entry("go", 0, true);
    let replies = vec![
        atom_term("true"),                // coverage_support
        atom_list(&["my_mod", "kernel"]), // erlang:loaded (includes stdlib)
        atom_term("function"),            // set_coverage_mode
        proper_list(vec![fn_entry]),      // get_coverage for my_mod
        atom_term("none"),                // set_coverage_mode(none) in end
    ];
    let mut client = build_client(replies);
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::All,
        ..Default::default()
    };
    client.begin(config).await.unwrap();
    // end() issues get_coverage only for my_mod (kernel was filtered out)
    let snap = client.end().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
    assert_eq!(snap.modules[0].module.as_str(), "my_mod");
}

// ---------------------------------------------------------------------------
// ModuleFilter::Exclude strips user choice and cover_* (audit item 10d)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn begin_with_module_filter_exclude() {
    // ModuleFilter::Exclude([my_other_mod, cover_server]): loaded includes
    // my_mod, my_other_mod, cover_server.
    // resolve_module_filter must:
    //   - drop my_other_mod (user exclusion)
    //   - drop cover_server (is_instrumentation_invariant_skip, cover_* prefix)
    //   - keep my_mod
    let fn_entry = fn_coverage_entry("go", 0, true);
    let replies = vec![
        atom_term("true"),                                      // coverage_support
        atom_list(&["my_mod", "my_other_mod", "cover_server"]), // erlang:loaded
        atom_term("function"),                                  // set_coverage_mode
        proper_list(vec![fn_entry]),                            // get_coverage my_mod
        atom_term("none"),                                      // set_coverage_mode(none)
    ];
    let mut client = build_client(replies);
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::Exclude(vec![Atom::known(
            "my_other_mod",
        )]),
        ..Default::default()
    };
    client.begin(config).await.unwrap();
    // end() issues get_coverage only for my_mod; my_other_mod + cover_server filtered.
    let snap = client.end().await.unwrap();
    assert_eq!(snap.modules.len(), 1, "only my_mod should be instrumented");
    assert_eq!(snap.modules[0].module.as_str(), "my_mod");
}

// ---------------------------------------------------------------------------
// CoverPath::Auto resolves to Native (audit item 10e)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn begin_auto_path_resolves_to_native() {
    // CoverPath::Auto with coverage_support=true + Function mode -> Native.
    let fn_entry = fn_coverage_entry("go", 0, true);
    let replies = vec![
        atom_term("true"),           // coverage_support -> true
        atom_list(&["my_mod"]),      // erlang:loaded
        atom_term("function"),       // set_coverage_mode
        proper_list(vec![fn_entry]), // get_coverage in end
        atom_term("none"),           // set_coverage_mode(none) in end
    ];
    let mut client = build_client(replies);
    let config = CoverConfig {
        path: CoverPath::Auto,
        mode: CoverageMode::Function,
        module_filter: erly_inspect::cover::tokio::ModuleFilter::Include(vec![Atom::known(
            "my_mod",
        )]),
        ..Default::default()
    };
    client.begin(config).await.unwrap();
    // Auto resolved to Native; path() accessor should reflect this.
    assert_eq!(
        client.path(),
        CoverPath::Native,
        "Auto with coverage_support=true should resolve to Native"
    );
    let snap = client.end().await.unwrap();
    assert_eq!(snap.modules.len(), 1);
}
