use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::eprof::tokio::{
    EprofMode, EprofPattern, EprofScope, EprofTokioClient, EprofTokioClientError,
};
use erly_inspect::file::FileError;
use erly_symbols::{Atom, Pid};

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

fn build_live(replies: Vec<Term>) -> EprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    EprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> EprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    EprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Like `build_live` but returns the shared `sent` log so cleanup-invariant
/// tests can inspect which RPCs were issued.
fn build_live_with_sent(
    replies: Vec<Term>,
) -> (
    EprofTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let client = EprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (client, sent)
}

/// Extract the `(module, function)` pair from a `RegSend` RPC envelope.
///
/// Mirrors the `extract_call_target` helper in
/// `erly-eprof-blocking/tests/lifecycle.rs`. Panics if the message is not the
/// expected `{Sender, GroupLeader, {call, M, F, Args, User}}` shape sent to
/// the `rex` registered name.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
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

/// `true` iff any recorded RPC matches `(module, function)`.
fn sent_log_contains(sent: &Arc<Mutex<Vec<DistMessage>>>, module: &str, function: &str) -> bool {
    sent.lock()
        .unwrap()
        .iter()
        .any(|m| extract_call_target(m) == (module.to_string(), function.to_string()))
}

/// Build an `{ok, Pid}` start reply (fresh gen_server start).
fn ok_pid_reply() -> Term {
    let pid = Term::Pid(Pid::new(Atom::known("nonode@nohost"), 1, 0, 1));
    Term::Tuple(vec![atom_term("ok"), pid])
}

/// Build an `{error, {already_started, Pid}}` start reply.
fn already_started_reply() -> Term {
    let pid = Term::Pid(Pid::new(Atom::known("nonode@nohost"), 1, 0, 1));
    let inner = Term::Tuple(vec![atom_term("already_started"), pid]);
    Term::Tuple(vec![atom_term("error"), inner])
}

/// Build a simple file content response: `{ok, <<"text">>}`.
/// Note: we use a valid eprof total-mode text so parse succeeds.
fn valid_file_read_reply() -> Term {
    // A minimal valid total-mode eprof output.
    let text =
        b"FUNCTION                                       CALLS        %  TIME  [uS / CALLS]\n\
--------                                       -----  -------  ----  [----------]\n\
lists:seq/2                                        1   100.00   100  [    100.00]\n\
--------                                       -----  -------  ----  [----------]\n\
Total:                                             1   100.00%  100  [    100.00]\n";
    Term::Tuple(vec![atom_term("ok"), Term::Binary(text.to_vec())])
}

/// `{ok, Binary}` reply with a minimal valid procs-mode eprof output
/// containing two process blocks. Mirrors the blocking sibling's
/// `read_file_procs_ok_reply`.
fn valid_procs_file_read_reply() -> Term {
    let text = concat!(
        "\n",
        "****** Process <0.84.0>    -- 60.00 % of profiled time *** \n",
        "FUNCTION          CALLS        %  TIME  [uS / CALLS]\n",
        "--------          -----  -------  ----  [----------]\n",
        "lists:seq/2           1   100.00     3       [3.00]\n",
        "---------         -----  -------  ----  [----------]\n",
        "Total:                1  100.00%     3       [3.00]\n",
        "\n",
        "****** Process <0.85.0>    -- 40.00 % of profiled time *** \n",
        "FUNCTION          CALLS        %  TIME  [uS / CALLS]\n",
        "--------          -----  -------  ----  [----------]\n",
        "lists:seq/2           1   100.00     2       [2.00]\n",
        "---------         -----  -------  ----  [----------]\n",
        "Total:                1  100.00%     2       [2.00]\n",
    );
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Binary(text.as_bytes().to_vec()),
    ])
}

/// `{error, enoent}` reply for `file:read_file/1`.
fn read_file_error_reply() -> Term {
    Term::Tuple(vec![atom_term("error"), atom_term("enoent")])
}

/// `{ok, Binary}` reply with non-UTF-8 bytes (`0xff 0xfe`).
fn read_file_ok_bad_utf8_reply() -> Term {
    Term::Tuple(vec![atom_term("ok"), Term::Binary(vec![0xff, 0xfe])])
}

// ---------------------------------------------------------------------------
// eprof:start/0 reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_fresh_start_returns_ok() {
    let live = build_live(vec![ok_pid_reply()]);
    let result = live.start().await;
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn start_already_started_returns_ok() {
    let live = build_live(vec![already_started_reply()]);
    let result = live.start().await;
    assert!(result.is_ok(), "already_started should be treated as Ok");
}

#[tokio::test]
async fn start_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live.start().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:start/0",
                ..
            }
        ),
        "expected BadRpc for start, got {err:?}"
    );
}

#[tokio::test]
async fn start_unexpected_atom_is_unexpected_reply() {
    let live = build_live(vec![atom_term("nope")]);
    let err = live.start().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::UnexpectedReply {
                call: "eprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply for start, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:stop/0 reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_stopped_returns_ok() {
    let live = build_live(vec![atom_term("stopped")]);
    let result = live.stop().await;
    assert!(result.is_ok(), "expected Ok for stopped, got {result:?}");
}

#[tokio::test]
async fn stop_unexpected_atom_is_unexpected_reply() {
    let live = build_live(vec![atom_term("nope")]);
    let err = live.stop().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::UnexpectedReply {
                call: "eprof:stop/0",
                ..
            }
        ),
        "expected UnexpectedReply for stop, got {err:?}"
    );
}

#[tokio::test]
async fn stop_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("timeout"))]);
    let err = live.stop().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:stop/0",
                ..
            }
        ),
        "expected BadRpc for stop, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:log/1 reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn log_ok_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let result = live.log().await;
    assert!(result.is_ok(), "expected Ok for log, got {result:?}");
}

#[tokio::test]
async fn log_posix_error_returns_file_read() {
    let posix_reply = Term::Tuple(vec![atom_term("error"), atom_term("enoent")]);
    let live = build_live(vec![posix_reply]);
    let err = live.log().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::FileRead(FileError::Posix { .. })
        ),
        "expected FileRead(Posix) for posix error, got {err:?}"
    );
}

#[tokio::test]
async fn log_badarg_error_returns_file_read_badarg() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("badarg")]);
    let live = build_live(vec![reply]);
    let err = live.log().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::FileRead(FileError::BadArg {
                call: "eprof:log/1"
            })
        ),
        "expected FileRead(BadArg), got {err:?}"
    );
}

#[tokio::test]
async fn log_system_limit_error_returns_file_read_system_limit() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("system_limit")]);
    let live = build_live(vec![reply]);
    let err = live.log().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::FileRead(FileError::SystemLimit {
                call: "eprof:log/1"
            })
        ),
        "expected FileRead(SystemLimit), got {err:?}"
    );
}

#[tokio::test]
async fn log_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live.log().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:log/1",
                ..
            }
        ),
        "expected BadRpc for log, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_profiling_happy_path_returns_ok() {
    // start_profiling implicitly calls eprof:start first, then start_profiling.
    let replies = vec![
        ok_pid_reply(),         // eprof:start
        atom_term("profiling"), // eprof:start_profiling
    ];
    let live = build_live(replies);
    let result = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .await;
    assert!(
        result.is_ok(),
        "expected Ok for start_profiling, got {result:?}"
    );
}

#[tokio::test]
async fn start_profiling_already_profiling_returns_typed_error() {
    let already_profiling = Term::Tuple(vec![atom_term("error"), atom_term("already_profiling")]);
    let replies = vec![
        ok_pid_reply(),    // eprof:start
        already_profiling, // eprof:start_profiling
    ];
    let live = build_live(replies);
    let err = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .await
        .unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::AlreadyProfiling),
        "expected AlreadyProfiling, got {err:?}"
    );
}

#[tokio::test]
async fn start_profiling_set_process_trace_failed_returns_typed_error() {
    let failed_pid = Pid::new(Atom::known("nonode@nohost"), 42, 0, 1);
    let inner = Term::Tuple(vec![
        atom_term("set_process_trace_failed"),
        Term::Pid(failed_pid.clone()),
    ]);
    let error_reply = Term::Tuple(vec![atom_term("error"), inner]);
    let replies = vec![
        ok_pid_reply(), // eprof:start
        error_reply,    // eprof:start_profiling
    ];
    let live = build_live(replies);
    let err = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .await
        .unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::SetProcessTraceFailed { .. }),
        "expected SetProcessTraceFailed, got {err:?}"
    );
}

#[tokio::test]
async fn start_profiling_badrpc_surfaces_typed_error() {
    // {badrpc, {'EXIT', {undef, _}}} injected as the reply to
    // eprof:start_profiling/2. start() succeeds; the badrpc arrives
    // for the start_profiling gen_server call.
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("undef"), Term::Nil]),
    ]);
    let replies = vec![ok_pid_reply(), badrpc(reason)];
    let live = build_live(replies);
    let err = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:start_profiling/2",
                ..
            }
        ),
        "expected BadRpc for start_profiling, got {err:?}"
    );
}

#[tokio::test]
async fn unexpected_reply_does_not_prevent_subsequent_call() {
    // First start_profiling: start/0 ok, start_profiling -> nope ->
    // UnexpectedReply. Second start_profiling on the SAME client:
    // start/0 ok, start_profiling -> profiling -> Ok. Confirms an
    // UnexpectedReply does not poison the connection.
    let replies = vec![
        ok_pid_reply(),         // first call: eprof:start/0
        atom_term("nope"),      // first call: start_profiling -> UnexpectedReply
        ok_pid_reply(),         // second call: eprof:start/0
        atom_term("profiling"), // second call: start_profiling -> Ok
    ];
    let live = build_live(replies);

    let first = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .await;
    assert!(
        matches!(first, Err(EprofTokioClientError::UnexpectedReply { .. })),
        "first call should fail with UnexpectedReply, got {first:?}"
    );

    let second = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .await;
    assert!(
        second.is_ok(),
        "second call on same EprofTokioClient should succeed; got {second:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:stop_profiling/0 reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_profiling_profiling_stopped_returns_ok() {
    let live = build_live(vec![atom_term("profiling_stopped")]);
    let result = live.stop_profiling().await;
    assert!(
        result.is_ok(),
        "expected Ok for profiling_stopped, got {result:?}"
    );
}

#[tokio::test]
async fn stop_profiling_already_stopped_returns_ok() {
    let live = build_live(vec![atom_term("profiling_already_stopped")]);
    let result = live.stop_profiling().await;
    assert!(
        result.is_ok(),
        "expected Ok for profiling_already_stopped, got {result:?}"
    );
}

#[tokio::test]
async fn stop_profiling_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("timeout"))]);
    let err = live.stop_profiling().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:stop_profiling/0",
                ..
            }
        ),
        "expected BadRpc for stop_profiling, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:analyze/2 reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn analyze_ok_then_reads_parses_file() {
    // analyze: ok -> file:read_file -> {ok, bytes} -> file:delete -> ok
    let replies = vec![
        atom_term("ok"),         // eprof:analyze(total,...)
        valid_file_read_reply(), // file:read_file
        atom_term("ok"),         // file:delete
    ];
    let live = build_live(replies);
    let analysis = live.analyze().await.expect("expected Ok(EprofAnalysis)");
    assert_eq!(
        analysis.mode(),
        EprofMode::Total,
        "analyze() must return Total mode"
    );
    let (total_calls, _) = analysis.totals();
    assert_eq!(total_calls, 1, "expected one call in the parsed totals");
}

#[tokio::test]
async fn analyze_nothing_to_analyze_returns_typed_error() {
    let live = build_live(vec![atom_term("nothing_to_analyze")]);
    let err = live.analyze().await.unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::NothingToAnalyze),
        "expected NothingToAnalyze, got {err:?}"
    );
}

#[tokio::test]
async fn analyze_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("timeout"))]);
    let err = live.analyze().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected BadRpc for analyze, got {err:?}"
    );
}

#[tokio::test]
async fn analyze_file_read_error_returns_file_read_error() {
    // analyze: ok -> file:read_file -> {error, enoent}
    use erly_inspect::file::FileError;
    let replies = vec![
        atom_term("ok"),         // eprof:analyze
        read_file_error_reply(), // file:read_file -> {error, enoent}
    ];
    let live = build_live(replies);
    let err = live.analyze().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::FileRead(FileError::Posix { .. })
        ),
        "expected FileRead(Posix), got {err:?}"
    );
}

#[tokio::test]
async fn analyze_invalid_utf8_in_file_returns_file_read_utf8() {
    // analyze: ok -> file:read_file -> {ok, BadUtf8}
    let replies = vec![
        atom_term("ok"),               // eprof:analyze
        read_file_ok_bad_utf8_reply(), // file:read_file -> {ok, [0xff, 0xfe]}
    ];
    let live = build_live(replies);
    let err = live.analyze().await.unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::FileReadUtf8),
        "expected FileReadUtf8 for non-UTF-8 binary, got {err:?}"
    );
}

#[tokio::test]
async fn analyze_malformed_text_returns_decode_error() {
    // analyze: ok -> file:read_file -> {ok, junk}
    let bad_text = b"this is not eprof output at all";
    let bad_reply = Term::Tuple(vec![atom_term("ok"), Term::Binary(bad_text.to_vec())]);
    let replies = vec![atom_term("ok"), bad_reply];
    let live = build_live(replies);
    let err = live.analyze().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::Decode {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected Decode error, got {err:?}"
    );
}

#[tokio::test]
async fn analyze_procs_ok_returns_analysis() {
    let replies = vec![
        atom_term("ok"),               // eprof:analyze(procs,...)
        valid_procs_file_read_reply(), // file:read_file
        atom_term("ok"),               // file:delete
    ];
    let (live, sent) = build_live_with_sent(replies);
    let analysis = live
        .analyze_procs()
        .await
        .expect("expected Ok(EprofAnalysis)");
    assert_eq!(
        analysis.mode(),
        EprofMode::Procs,
        "analyze_procs must return Procs mode"
    );
    // The Procs mode answer is only meaningful for a request that actually
    // selected `eprof:analyze(procs, [])`.
    let messages = sent.lock().unwrap();
    let analyze = messages
        .iter()
        .find(|msg| {
            let (m, f) = extract_mf(msg);
            (m.as_str(), f.as_str()) == ("eprof", "analyze")
        })
        .expect("an analyze request must have been sent");
    assert_eq!(
        extract_args(analyze),
        vec![Term::Atom(Atom::known("procs")), Term::Nil],
        "analyze_procs must select the procs mode on the wire"
    );
    assert_eq!(
        analysis.processes().len(),
        2,
        "expected two process blocks, got {}",
        analysis.processes().len()
    );
}

#[tokio::test]
async fn analyze_procs_nothing_to_analyze_returns_typed_error() {
    let live = build_live(vec![atom_term("nothing_to_analyze")]);
    let err = live.analyze_procs().await.unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::NothingToAnalyze),
        "expected NothingToAnalyze for analyze_procs, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// probe reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn probe_returns_atom_on_success() {
    let live = build_live(vec![atom_term("mynode@localhost")]);
    let result = live.probe().await;
    assert!(result.is_ok(), "expected Ok(Atom), got {result:?}");
}

#[tokio::test]
async fn probe_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live.probe().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "erlang:node/0",
                ..
            }
        ),
        "expected BadRpc for probe, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample sugar
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sample_zero_duration_returns_invalid_window() {
    let live = build_live(vec![]);
    let err = live
        .sample(&EprofScope::Empty, &EprofPattern::ANY, Duration::ZERO)
        .await
        .unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
}

#[tokio::test]
async fn sample_happy_flow_returns_analysis() {
    // sample() calls eprof:start directly (step 1), then calls
    // sample_after_eprof_start which calls start_profiling_inner (NOT
    // start_profiling, so NO implicit second eprof:start).
    // Sequence: start(ok) + start_profiling(profiling) + log(ok) +
    //           sleep(ok) + stop_profiling(ok) + analyze(ok) +
    //           file:read_file + file:delete + stop(ok)
    let replies = vec![
        ok_pid_reply(),                 // eprof:start (step 1)
        atom_term("profiling"),         // eprof:start_profiling (step 2)
        atom_term("ok"),                // eprof:log (step 3)
        atom_term("ok"),                // timer:sleep (step 4)
        atom_term("profiling_stopped"), // eprof:stop_profiling (step 5)
        atom_term("ok"),                // eprof:analyze (step 6)
        valid_file_read_reply(),        // file:read_file (step 7)
        atom_term("ok"),                // file:delete
        atom_term("stopped"),           // eprof:stop (step 9)
    ];
    let live = build_live(replies);
    let result = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await;
    assert!(result.is_ok(), "expected Ok(EprofAnalysis), got {result:?}");
}

#[tokio::test]
async fn sample_sleep_badrpc_surfaces_as_badrpc() {
    // sample() calls eprof:start directly (step 1), then calls
    // sample_after_eprof_start which calls start_profiling_inner (no second start).
    // Sequence: start(ok) + start_profiling(profiling) + log(ok) +
    //           sleep({badrpc,_}) + stop_profiling(ok) +
    //           file:delete(orphaned report) + stop(ok)
    let replies = vec![
        ok_pid_reply(),                 // eprof:start (step 1)
        atom_term("profiling"),         // eprof:start_profiling (step 2)
        atom_term("ok"),                // eprof:log (step 3)
        badrpc(atom_term("timeout")),   // timer:sleep -> badrpc
        atom_term("profiling_stopped"), // eprof:stop_profiling (cleanup)
        atom_term("ok"),                // file:delete (orphaned report)
        atom_term("stopped"),           // eprof:stop (step 9)
    ];
    let live = build_live(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected BadRpc for sleep, got {err:?}"
    );
}

#[tokio::test]
async fn sample_sleep_non_ok_reply_is_unexpected() {
    // timer:sleep/1 returns the atom `ok` on completion (OTP timer.erl).
    // Any other delivered reply is not a window acknowledgement: the
    // sample must reject it instead of running the analysis, with the
    // usual cleanup legs still attempted.
    let replies = vec![
        ok_pid_reply(),                 // eprof:start (step 1)
        atom_term("profiling"),         // eprof:start_profiling (step 2)
        atom_term("ok"),                // eprof:log (step 3)
        atom_term("done"),              // timer:sleep, not `ok`
        atom_term("profiling_stopped"), // eprof:stop_profiling (cleanup)
        atom_term("ok"),                // file:delete (orphaned report)
        atom_term("stopped"),           // eprof:stop (step 9)
    ];
    let live = build_live(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::UnexpectedReply {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected UnexpectedReply for sleep, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// EprofScope::AllProcesses two-step expansion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_profiling_all_processes_expands_pid_list_and_starts() {
    // AllProcesses path: first runs erlang:processes/0, gets a pid list,
    // then runs eprof:start_profiling(pids, pattern).
    //
    // Sequence for start_profiling (which calls start first):
    //   eprof:start         -> {ok, Pid}
    //   erlang:processes/0  -> [Pid1, Pid2]   (two-step expansion, step 1)
    //   eprof:start_profiling(pids, pattern) -> profiling  (step 2)
    let pid1 = Term::Pid(Pid::new(Atom::known("nonode@nohost"), 10, 0, 1));
    let pid2 = Term::Pid(Pid::new(Atom::known("nonode@nohost"), 11, 0, 1));
    let pid_list = Term::List {
        elements: vec![pid1.clone(), pid2.clone()],
        tail: Box::new(Term::Nil),
    };
    let replies = vec![
        ok_pid_reply(),         // eprof:start
        pid_list.clone(),       // erlang:processes/0 -- pid list for AllProcesses
        atom_term("profiling"), // eprof:start_profiling(pids, pattern) -- step 2
    ];
    let (live, sent) = build_live_with_sent(replies);
    let result = live
        .start_profiling(&EprofScope::AllProcesses, &EprofPattern::ANY)
        .await;
    assert!(
        result.is_ok(),
        "expected Ok for AllProcesses two-step expansion, got {result:?}"
    );

    // The discovered pid list and the request's pattern must be forwarded
    // to eprof:start_profiling verbatim: the expansion resolves the scope
    // from the discovery reply, not from any local assumption.
    let msgs = sent.lock().unwrap();
    let targets: Vec<(String, String)> = msgs.iter().map(extract_call_target).collect();
    assert_eq!(
        targets,
        vec![
            ("eprof".to_owned(), "start".to_owned()),
            ("erlang".to_owned(), "processes".to_owned()),
            ("eprof".to_owned(), "start_profiling".to_owned()),
        ],
        "expected the discovery call followed by start_profiling; got {targets:?}"
    );
    let any_pattern = Term::Tuple(vec![atom_term("_"), atom_term("_"), atom_term("_")]);
    assert_eq!(
        extract_args(&msgs[2]),
        vec![pid_list, any_pattern],
        "start_profiling must receive the discovered pid list and the ANY pattern"
    );
}

// ---------------------------------------------------------------------------
// NodeDown path (async adapter send error drains wakers)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failing_adapter_surfaces_as_node_down() {
    // In the async tier, adapter errors drain all pending wakers with
    // Status::Unknown, so they surface as NodeDown (not Adapter).
    let live = build_failing_live();
    let err = live.start().await.unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::NodeDown { .. }),
        "expected NodeDown from failing adapter, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// peer() accessor
// ---------------------------------------------------------------------------

#[tokio::test]
async fn peer_roundtrip() {
    let live = build_live(vec![]);
    // The constructed peer metadata must round-trip unchanged.
    assert_eq!(live.peer(), &mock_peer_info());
}

// ---------------------------------------------------------------------------
// _with_timeout variants
// ---------------------------------------------------------------------------

/// `stop_profiling_with_timeout` with a valid reply returns Ok(()).
///
/// Confirms the variant forwards the reply through the same decoder as
/// `stop_profiling`, independently of which deadline the caller picks.
#[tokio::test]
async fn stop_profiling_with_timeout_ok_returns_unit() {
    let live = build_live(vec![atom_term("profiling_stopped")]);
    let result = live
        .stop_profiling_with_timeout(Duration::from_secs(60))
        .await;
    assert!(
        result.is_ok(),
        "expected Ok(()) from stop_profiling_with_timeout, got {result:?}"
    );
}

/// `stop_profiling_with_timeout` with a very short timeout and no reply
/// surfaces `RpcTimeout`.
///
/// Confirms the caller-supplied deadline is actually used: a short timeout
/// fires before the (non-existent) reply arrives.
#[tokio::test]
async fn stop_profiling_with_timeout_short_deadline_times_out() {
    let live = build_live(vec![]); // No reply queued.
    let err = live
        .stop_profiling_with_timeout(Duration::from_millis(1))
        .await
        .unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::RpcTimeout { .. }),
        "expected RpcTimeout from stop_profiling_with_timeout, got {err:?}"
    );
}

/// `analyze_with_timeout` with a valid reply returns an `EprofAnalysis`.
#[tokio::test]
async fn analyze_with_timeout_ok_returns_analysis() {
    let replies = vec![
        atom_term("ok"),         // eprof:analyze -> ok
        valid_file_read_reply(), // file:read_file -> {ok, Binary}
        atom_term("ok"),         // file:delete -> ok
    ];
    let live = build_live(replies);
    let result = live.analyze_with_timeout(Duration::from_secs(60)).await;
    assert!(
        result.is_ok(),
        "expected Ok(EprofAnalysis) from analyze_with_timeout, got {result:?}"
    );
}

/// `analyze_with_timeout` with a very short timeout and no reply surfaces
/// `RpcTimeout`.
#[tokio::test]
async fn analyze_with_timeout_short_deadline_times_out() {
    let live = build_live(vec![]); // No reply queued.
    let err = live
        .analyze_with_timeout(Duration::from_millis(1))
        .await
        .unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::RpcTimeout { .. }),
        "expected RpcTimeout from analyze_with_timeout, got {err:?}"
    );
}

/// `analyze_procs_with_timeout` with a valid reply returns an `EprofAnalysis`.
///
/// The fixture is a per-process report with two process blocks; the
/// analysis must come back in Procs mode carrying both processes.
#[tokio::test]
async fn analyze_procs_with_timeout_ok_returns_analysis() {
    let replies = vec![
        atom_term("ok"),               // eprof:analyze(procs,...) -> ok
        valid_procs_file_read_reply(), // file:read_file -> {ok, Binary}
        atom_term("ok"),               // file:delete -> ok
    ];
    let live = build_live(replies);
    let result = live
        .analyze_procs_with_timeout(Duration::from_secs(60))
        .await
        .expect("expected Ok(EprofAnalysis) from analyze_procs_with_timeout");
    assert_eq!(
        result.mode(),
        EprofMode::Procs,
        "the procs collector must admit a Procs-mode report"
    );
    assert_eq!(
        result.processes().len(),
        2,
        "the fixture report carries two process blocks; got {:?}",
        result.processes()
    );
}

/// `analyze_procs_with_timeout` with a very short timeout and no reply
/// surfaces `RpcTimeout`.
#[tokio::test]
async fn analyze_procs_with_timeout_short_deadline_times_out() {
    let live = build_live(vec![]); // No reply queued.
    let err = live
        .analyze_procs_with_timeout(Duration::from_millis(1))
        .await
        .unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::RpcTimeout { .. }),
        "expected RpcTimeout from analyze_procs_with_timeout, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// analyze_procs reply paths
// ---------------------------------------------------------------------------

/// An empty report file parses as Procs mode with no processes
/// (`erly-trace`'s documented empty-input rule), so the total-mode
/// collector must reject it as a mode mismatch while the procs collector
/// accepts it as an empty Procs analysis.
#[tokio::test]
async fn empty_report_file_is_rejected_by_total_and_accepted_by_procs() {
    let empty_file_reply = || Term::Tuple(vec![atom_term("ok"), Term::Binary(Vec::new())]);

    // Total collector: empty text decodes to Procs mode -> mode mismatch.
    let live = build_live(vec![
        atom_term("ok"),    // eprof:analyze -> ok
        empty_file_reply(), // file:read_file -> {ok, <<>>}
        atom_term("ok"),    // file:delete -> ok
    ]);
    let err = live.analyze().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::UnexpectedReply {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected UnexpectedReply for an empty report in total mode, got {err:?}"
    );

    // Procs collector: empty text decodes to Procs mode -> accepted, empty.
    let live = build_live(vec![
        atom_term("ok"),    // eprof:analyze(procs) -> ok
        empty_file_reply(), // file:read_file -> {ok, <<>>}
        atom_term("ok"),    // file:delete -> ok
    ]);
    let analysis = live
        .analyze_procs()
        .await
        .expect("empty report in procs mode");
    assert_eq!(analysis.mode(), EprofMode::Procs);
    assert!(analysis.processes().is_empty());
}

/// `analyze_procs` returns `{badrpc, _}` -> `BadRpc { call: "eprof:analyze/2", .. }`.
///
/// Sibling of `analyze_badrpc_surfaces_as_badrpc`. `analyze_procs` shares the
/// same `extract_analyze_reply` decoder as `analyze`, so the badrpc surface
/// must be identical; the call label is the same `"eprof:analyze/2"`.
#[tokio::test]
async fn analyze_procs_badrpc_surfaces_typed_error() {
    let live = build_live(vec![badrpc(atom_term("timeout"))]);
    let err = live.analyze_procs().await.unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected BadRpc for analyze_procs, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample cleanup invariants
// ---------------------------------------------------------------------------
//
// Per the doc on `EprofTokioClient::sample` (client.rs around lines 523-553):
// after `eprof:start/0` succeeds, any subsequent failure inside
// `sample_after_eprof_start` is followed by an unconditional `eprof:stop/0`
// so the gen_server does not leak. These tests pin that invariant.

/// `sample` log failure still issues `eprof:stop/0`.
///
/// `eprof:log/1` returns `{error, enoent}` -> `FileRead(Posix)`. The doc says
/// "`eprof:stop/0` is attempted after any post-step-1 failure so the
/// gen_server does not leak. The first failure is returned; cleanup errors
/// are dropped." The surfaced error is the log failure, not a cleanup error.
#[tokio::test]
async fn sample_log_failure_still_calls_stop() {
    let replies = vec![
        ok_pid_reply(),                                             // step 1: eprof:start
        atom_term("profiling"),                                     // step 2: start_profiling
        Term::Tuple(vec![atom_term("error"), atom_term("enoent")]), // step 3: eprof:log -> {error, enoent}
        atom_term("profiling_stopped"), // cleanup: stop_profiling (trace flags)
        atom_term("stopped"),           // step 9: eprof:stop (cleanup)
    ];
    let (live, sent) = build_live_with_sent(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .unwrap_err();
    use erly_inspect::file::FileError;
    assert!(
        matches!(
            err,
            EprofTokioClientError::FileRead(FileError::Posix { .. })
        ),
        "expected FileRead(Posix) (log failure), got {err:?}"
    );
    // The whole cleanup choreography is exact and ordered: the acquired
    // profile's trace flags are released (stop_profiling) before the
    // gen_server teardown (stop), the log failure is the last thing that
    // runs, and the report file was never opened (log failed) so no
    // file:delete fires anywhere in the sequence.
    let targets: Vec<(String, String)> = sent
        .lock()
        .unwrap()
        .iter()
        .map(extract_call_target)
        .collect();
    assert_eq!(
        targets,
        vec![
            ("eprof".to_owned(), "start".to_owned()),
            ("eprof".to_owned(), "start_profiling".to_owned()),
            ("eprof".to_owned(), "log".to_owned()),
            ("eprof".to_owned(), "stop_profiling".to_owned()),
            ("eprof".to_owned(), "stop".to_owned()),
        ],
        "expected the exact ordered sample sequence after a log failure; got {targets:?}"
    );
}

/// `sample` requires this sample's own collection receipt: a
/// `profiling_already_stopped` receipt means another operator ended the
/// profile, so the stored data is not this sample's and no analysis runs.
/// The opened report file is cleaned up and the session (whose start this
/// sample created) is still torn down.
#[tokio::test]
async fn sample_rejects_foreign_collection_receipt() {
    let replies = vec![
        ok_pid_reply(),                         // step 1: eprof:start
        atom_term("profiling"),                 // step 2: start_profiling
        atom_term("ok"),                        // step 3: eprof:log
        atom_term("ok"),                        // step 4: timer:sleep
        atom_term("profiling_already_stopped"), // step 5: foreign receipt
        atom_term("ok"),                        // file:delete (orphaned report)
        atom_term("stopped"),                   // step 9: eprof:stop
    ];
    let (live, sent) = build_live_with_sent(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .expect_err("a foreign collection receipt must fail the sample");
    assert!(
        matches!(
            err,
            EprofTokioClientError::UnexpectedReply {
                call: "eprof:stop_profiling/0",
                ..
            }
        ),
        "got {err:?}"
    );
    let recorded: Vec<(String, String)> = sent
        .lock()
        .unwrap()
        .iter()
        .map(extract_call_target)
        .collect();
    assert!(
        !recorded.contains(&("eprof".to_owned(), "analyze".to_owned())),
        "no analysis may run without this sample's collection receipt; sent {recorded:?}"
    );
    assert!(
        recorded.contains(&("file".to_owned(), "delete".to_owned())),
        "the opened report file must be cleaned up; sent {recorded:?}"
    );
    assert!(
        recorded.contains(&("eprof".to_owned(), "stop".to_owned())),
        "the sample's own session must still be torn down; sent {recorded:?}"
    );
}

/// Once `stop_profiling` and report collection have succeeded, the
/// terminal `eprof:stop/0` acknowledgement is still checked: a
/// successful analysis surfaces an unacknowledged stop, because the
/// gen_server may still be running with tracing state on the peer.
#[tokio::test]
async fn sample_surfaces_unacknowledged_terminal_stop() {
    let replies = vec![
        ok_pid_reply(),                 // step 1: eprof:start
        atom_term("profiling"),         // step 2: start_profiling
        atom_term("ok"),                // step 3: eprof:log
        atom_term("ok"),                // step 4: timer:sleep
        atom_term("profiling_stopped"), // step 5: own receipt
        atom_term("ok"),                // step 6: analyze -> ok
        valid_file_read_reply(),        // file:read_file
        atom_term("ok"),                // file:delete
        atom_term("bad_stop_reply"),    // step 9: eprof:stop -> unacknowledged
    ];
    let live = build_live(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .expect_err("an unacknowledged terminal stop must surface");
    assert!(
        matches!(
            err,
            EprofTokioClientError::UnexpectedReply {
                call: "eprof:stop/0",
                ..
            }
        ),
        "expected UnexpectedReply from the terminal stop, got {err:?}"
    );
}

/// A failed analysis result still outranks a failed terminal stop: the
/// analysis error is the more informative failure.
#[tokio::test]
async fn sample_analysis_failure_outranks_terminal_stop_error() {
    let replies = vec![
        ok_pid_reply(),                 // step 1: eprof:start
        atom_term("profiling"),         // step 2: start_profiling
        atom_term("ok"),                // step 3: eprof:log
        atom_term("ok"),                // step 4: timer:sleep
        atom_term("profiling_stopped"), // step 5: own receipt
        badrpc(atom_term("timeout")),   // step 6: analyze -> BadRpc
        atom_term("ok"),                // file:delete (orphaned report)
        atom_term("bad_stop_reply"),    // step 9: eprof:stop -> also fails
    ];
    let live = build_live(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .expect_err("analyze failure must fail the sample");
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "the analysis error must surface, got {err:?}"
    );
}

/// `sample` start_profiling failure still issues `eprof:stop/0`.
///
/// `eprof:start_profiling/2` returns `{badrpc, _}` -> `BadRpc`. Unlike a sleep
/// failure (which has stop_profiling cleanup wrapped around it),
/// `start_profiling_inner` returns early via `?` -- so `stop_profiling` is NOT
/// attempted (no tracing was successfully enabled). What IS attempted is the
/// step 9 `eprof:stop/0` cleanup, owned by `sample` itself.
#[tokio::test]
async fn sample_start_profiling_failure_still_calls_stop() {
    let replies = vec![
        ok_pid_reply(),                // step 1: eprof:start
        badrpc(atom_term("nodedown")), // step 2: eprof:start_profiling -> badrpc
        atom_term("stopped"),          // step 9: eprof:stop (cleanup)
    ];
    let (live, sent) = build_live_with_sent(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:start_profiling/2",
                ..
            }
        ),
        "expected BadRpc for start_profiling, got {err:?}"
    );
    let recorded: Vec<(String, String)> = sent
        .lock()
        .unwrap()
        .iter()
        .map(extract_call_target)
        .collect();
    assert!(
        recorded.iter().any(|(m, f)| m == "eprof" && f == "stop"),
        "expected sample to issue eprof:stop after start_profiling failure; \
         sent calls were {recorded:?}"
    );
    // stop_profiling is NOT attempted on this path: start_profiling_inner
    // failed before tracing was enabled, so there is nothing to undo. The
    // step 5 cleanup-`stop_profiling` only fires after step 3 (start
    // profiling) succeeds.
    assert!(
        !recorded
            .iter()
            .any(|(m, f)| m == "eprof" && f == "stop_profiling"),
        "expected NO stop_profiling call on start_profiling failure; \
         sent calls were {recorded:?}"
    );
}

// ---------------------------------------------------------------------------
// close()
// ---------------------------------------------------------------------------

/// `close()` awaits the driver task and returns `ShutdownResult { clean: true }`.
///
/// Confirms the shutdown signal reaches the driver task and the task exits
/// cleanly. If the shutdown signal were suppressed, the awaited task handle
/// would block forever and the per-test wall-clock timeout would fire.
#[tokio::test]
async fn close_shuts_down_driver() {
    let live = build_live(vec![]);
    let result = live.close().await;
    assert!(
        result.clean,
        "expected clean shutdown, got {result:?} (driver panicked or shutdown signal suppressed)"
    );
}

// ---------------------------------------------------------------------------
// _with_timeout badrpc surfaces
// ---------------------------------------------------------------------------
//
// The `_with_timeout` variants share the same `extract_*` decoders as their
// fixed-deadline siblings; the `is_badrpc` ordering invariant must hold on
// the timeout path too. Property-test surface here -- each is one line of
// decoder code (`extract_*_reply(reply)?`) that future refactors could skip.

/// `stop_profiling_with_timeout` returns `{badrpc, _}` -> typed `BadRpc`.
#[tokio::test]
async fn stop_profiling_with_timeout_badrpc_surfaces_typed_error() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live
        .stop_profiling_with_timeout(Duration::from_secs(60))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:stop_profiling/0",
                ..
            }
        ),
        "expected BadRpc for stop_profiling_with_timeout, got {err:?}"
    );
}

/// `analyze_with_timeout` returns `{badrpc, _}` -> typed `BadRpc`.
#[tokio::test]
async fn analyze_with_timeout_badrpc_surfaces_typed_error() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live
        .analyze_with_timeout(Duration::from_secs(60))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected BadRpc for analyze_with_timeout, got {err:?}"
    );
}

/// `analyze_procs_with_timeout` returns `{badrpc, _}` -> typed `BadRpc`.
#[tokio::test]
async fn analyze_procs_with_timeout_badrpc_surfaces_typed_error() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live
        .analyze_procs_with_timeout(Duration::from_secs(60))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofTokioClientError::BadRpc {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected BadRpc for analyze_procs_with_timeout, got {err:?}"
    );
}

/// `analyze_with_timeout` returns `nothing_to_analyze` -> typed
/// `NothingToAnalyze`.
///
/// Mirrors `analyze_nothing_to_analyze_returns_typed_error` for the
/// `_with_timeout` variant. Skipped for `analyze_procs_with_timeout`: same
/// `extract_analyze_reply` decoder, would be per-variant test bingo.
#[tokio::test]
async fn analyze_with_timeout_nothing_to_analyze_returns_error() {
    let live = build_live(vec![atom_term("nothing_to_analyze")]);
    let err = live
        .analyze_with_timeout(Duration::from_secs(60))
        .await
        .unwrap_err();
    assert!(
        matches!(err, EprofTokioClientError::NothingToAnalyze),
        "expected NothingToAnalyze for analyze_with_timeout, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample teardown custody
// ---------------------------------------------------------------------------

/// A `sample` whose `eprof:start/0` found an already-running singleton and
/// whose `start_profiling` was refused (`{error, already_profiling}`) must
/// NOT dispatch `eprof:stop/0`: the running singleton is another session's,
/// and `eprof:stop/0` tears that server down and closes its output handle
/// (eprof.erl `handle_call(stop)` -> `{stop, normal, stopped, S}`).
#[tokio::test]
async fn sample_refused_profile_does_not_stop_a_foreign_server() {
    let replies = vec![
        already_started_reply(), // step 1
        Term::Tuple(vec![atom_term("error"), atom_term("already_profiling")]), // step 2 refusal
    ];
    let (live, sent) = build_live_with_sent(replies);

    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .await
        .expect_err("refused profile must fail the sample");
    assert!(
        matches!(err, EprofTokioClientError::AlreadyProfiling),
        "expected AlreadyProfiling, got {err:?}"
    );

    assert!(
        !sent_log_contains(&sent, "eprof", "stop"),
        "sample must not stop a foreign singleton on a refused profile; sent calls were {:?}",
        sent.lock()
            .unwrap()
            .iter()
            .map(extract_call_target)
            .collect::<Vec<_>>()
    );
    // The refusal must also leave the singleton's report sink untouched:
    // `eprof:log/1` truncates the named file, so redirecting before the
    // profile is acquired would replace another session's output.
    assert!(
        !sent_log_contains(&sent, "eprof", "log"),
        "sample must not redirect the sink before acquiring the profile; sent calls were {:?}",
        sent.lock()
            .unwrap()
            .iter()
            .map(extract_call_target)
            .collect::<Vec<_>>()
    );
}

/// A pattern OTP's `trace_pattern` rejects (specified component after a
/// wildcard) is refused client-side before any RPC: the peer would only
/// reject it inside the eprof server after changing tracing state.
#[tokio::test]
async fn start_profiling_rejects_wildcard_prefix_pattern_without_sending() {
    use erly_inspect::eprof::tokio::{PatternArity, PatternPart};

    let (live, sent) = build_live_with_sent(vec![]);
    let pattern = EprofPattern {
        module: PatternPart::Any,
        function: PatternPart::Atom(Atom::known("f")),
        arity: PatternArity::Exact(1),
    };
    let err = live
        .start_profiling(&EprofScope::Empty, &pattern)
        .await
        .expect_err("a wildcard-prefix pattern must be rejected");
    assert!(
        matches!(err, EprofTokioClientError::InvalidPattern(_)),
        "expected InvalidPattern, got {err:?}"
    );
    assert_eq!(
        sent.lock().unwrap().len(),
        0,
        "a rejected pattern must not reach the wire"
    );
}

/// The literal `_` spelling built through `EprofPattern::mfa` is the same
/// wildcard as `Any` and is rejected through `start_profiling` and
/// `sample` before any RPC.
#[tokio::test]
async fn wildcard_atom_patterns_are_rejected_through_start_and_sample() {
    let (live, sent) = build_live_with_sent(vec![]);
    let pattern = EprofPattern::mfa(Atom::known("_"), Atom::known("f"), 1);

    let err = live
        .start_profiling(&EprofScope::Empty, &pattern)
        .await
        .expect_err("{'_', f, 1} must be rejected");
    assert!(matches!(err, EprofTokioClientError::InvalidPattern(_)));

    let err = live
        .sample(&EprofScope::Empty, &pattern, Duration::from_millis(10))
        .await
        .expect_err("sample must reject {'_', f, 1} before any RPC");
    assert!(matches!(err, EprofTokioClientError::InvalidPattern(_)));

    assert_eq!(
        sent.lock().unwrap().len(),
        0,
        "rejected patterns must not reach the wire"
    );
}
