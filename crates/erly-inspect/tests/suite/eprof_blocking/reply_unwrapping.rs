use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::eprof::blocking::{
    EprofClient, EprofClientError, EprofMode, EprofPattern, EprofScope,
};
use erly_inspect::file::FileError;
use erly_symbols::Atom;

fn build_live(replies: Vec<Term>) -> (EprofClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = EprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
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

/// A plausible peer-side pid for start receipts (the value is never
/// inspected beyond `Term::Pid`).
fn pid_term() -> Term {
    let node = erly_symbols::Atom::from_utf8(b"peer@host").expect("atom");
    Term::Pid(erly_symbols::Pid::new(node, 33, 0, 1))
}

/// Minimal valid eprof total-mode analysis text.
fn valid_analysis_text() -> String {
    concat!(
        "FUNCTION          CALLS        %  TIME  [uS / CALLS]\n",
        "--------          -----  -------  ----  [----------]\n",
        "lists:seq/2           1   100.00     5       [5.00]\n",
        "---------         -----  -------  ----  [----------]\n",
        "Total:                1  100.00%     5       [5.00]\n",
    )
    .to_string()
}

/// `{ok, Binary}` reply for file:read_file with valid eprof text.
fn read_file_ok_reply() -> Term {
    let text = valid_analysis_text();
    Term::Tuple(vec![atom_term("ok"), Term::Binary(text.into_bytes())])
}

/// Minimal valid Procs-mode analysis text with two process blocks.
///
/// Matches the format written by eprof:analyze(procs, []):
///   ****** Process <Pid> -- pct% of profiled time ***
///   FUNCTION  CALLS  %  TIME  [uS / CALLS]
///   ...rows...
///   Total: ...
fn valid_procs_analysis_text() -> String {
    concat!(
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
    )
    .to_string()
}

/// `{ok, Binary}` reply for file:read_file with valid procs-mode eprof text.
fn read_file_procs_ok_reply() -> Term {
    let text = valid_procs_analysis_text();
    Term::Tuple(vec![atom_term("ok"), Term::Binary(text.into_bytes())])
}

/// `{ok, Binary}` reply with invalid (non-UTF8) bytes.
fn read_file_ok_bad_utf8_reply() -> Term {
    Term::Tuple(vec![atom_term("ok"), Term::Binary(vec![0xff, 0xfe])])
}

/// `{error, enoent}` reply for file:read_file.
fn read_file_error_reply() -> Term {
    Term::Tuple(vec![atom_term("error"), atom_term("enoent")])
}

// ---------------------------------------------------------------------------
// eprof:start/0 reply paths
// ---------------------------------------------------------------------------

#[test]
fn start_ok_pid_reply_returns_unit() {
    let reply = Term::Tuple(vec![atom_term("ok"), pid_term()]);
    let (mut live, _) = build_live(vec![reply]);
    let result = live.start();
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[test]
fn start_already_started_reply_returns_unit() {
    let already = Term::Tuple(vec![atom_term("already_started"), pid_term()]);
    let reply = Term::Tuple(vec![atom_term("error"), already]);
    let (mut live, _) = build_live(vec![reply]);
    let result = live.start();
    assert!(result.is_ok(), "already_started must be Ok");
}

#[test]
fn start_unexpected_reply_is_unexpected() {
    let (mut live, _) = build_live(vec![atom_term("nope")]);
    let err = live.start().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:log/1 reply paths
// ---------------------------------------------------------------------------

#[test]
fn log_ok_reply_returns_unit() {
    let (mut live, _) = build_live(vec![atom_term("ok")]);
    let result = live.log();
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[test]
fn log_posix_error_returns_file_read() {
    // OTP eprof.erl:504-505: {reply, Error, S} where Error is returned
    // directly from file:open/2.
    let posix_reply = Term::Tuple(vec![atom_term("error"), atom_term("eacces")]);
    let (mut live, _) = build_live(vec![posix_reply]);
    let err = live.log().unwrap_err();
    assert!(
        matches!(err, EprofClientError::FileRead(_)),
        "expected FileRead for eprof:log/1 posix error, got {err:?}"
    );
}

#[test]
fn log_badarg_error_returns_file_read_badarg() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("badarg")]);
    let (mut live, _) = build_live(vec![reply]);
    let err = live.log().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::FileRead(FileError::BadArg {
                call: "eprof:log/1"
            })
        ),
        "expected FileRead(BadArg) for eprof:log/1 badarg, got {err:?}"
    );
}

#[test]
fn log_system_limit_error_returns_file_read_system_limit() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("system_limit")]);
    let (mut live, _) = build_live(vec![reply]);
    let err = live.log().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::FileRead(FileError::SystemLimit {
                call: "eprof:log/1"
            })
        ),
        "expected FileRead(SystemLimit) for eprof:log/1 system_limit, got {err:?}"
    );
}

#[test]
fn log_error_reply_is_unexpected() {
    // A non-atom in the error position is UnexpectedReply.
    let bad_reply = Term::Tuple(vec![atom_term("error"), Term::Integer(42)]);
    let (mut live, _) = build_live(vec![bad_reply]);
    let err = live.log().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:log/1",
                ..
            }
        ),
        "expected UnexpectedReply for non-posix log error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 reply paths
//
// start_profiling calls eprof:start/0 first (mirroring OTP's start_internal),
// so two replies must be queued: one for eprof:start and one for
// eprof:start_profiling.
// ---------------------------------------------------------------------------

/// `{ok, fake_pid}` start reply -- used to prime the implicit start/0 call.
fn start_ok_reply() -> Term {
    Term::Tuple(vec![atom_term("ok"), pid_term()])
}

#[test]
fn start_profiling_profiling_reply_returns_unit() {
    // start_profiling calls eprof:start/0 first (self-heal).
    let (mut live, _) = build_live(vec![start_ok_reply(), atom_term("profiling")]);
    let result = live.start_profiling(&EprofScope::Empty, &EprofPattern::ANY);
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

/// `AllProcesses` resolves in the client before any envelope is built:
/// first an `erlang:processes/0` round-trip, then
/// `eprof:start_profiling` with the returned pid list as the rootset.
/// The scope never reaches the encoders unresolved.
#[test]
fn start_profiling_all_processes_expands_pid_list_and_starts() {
    let pid1 = Term::Pid(erly_symbols::Pid::new(
        Atom::from_utf8(b"nonode@nohost").unwrap(),
        10,
        0,
        1,
    ));
    let pid2 = Term::Pid(erly_symbols::Pid::new(
        Atom::from_utf8(b"nonode@nohost").unwrap(),
        11,
        0,
        1,
    ));
    let pid_list = Term::List {
        elements: vec![pid1, pid2],
        tail: Box::new(Term::Nil),
    };
    let (mut live, sent) = build_live(vec![
        start_ok_reply(),       // eprof:start
        pid_list,               // erlang:processes/0 (AllProcesses step 1)
        atom_term("profiling"), // eprof:start_profiling(pids, pattern), step 2
    ]);
    let result = live.start_profiling(&EprofScope::AllProcesses, &EprofPattern::ANY);
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 3, "start + processes + start_profiling");
    // The profiling request must carry the resolved pid list as the
    // rootset, not a marker or an unresolved scope.
    let DistMessage::RegSend { message, .. } = &messages[2] else {
        panic!("expected RegSend, got {:?}", messages[2]);
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("expected request tuple");
    };
    let Term::List { elements, .. } = &request[3] else {
        panic!("expected args list, got {:?}", request[3]);
    };
    assert_eq!(elements.len(), 2, "args are (rootset, pattern)");
    assert!(
        matches!(&elements[0], Term::List { elements: inner, .. } if inner.len() == 2
            && inner.iter().all(|t| matches!(t, Term::Pid(_)))),
        "rootset must be the resolved pid list, got {:?}",
        elements[0]
    );
}

#[test]
fn start_profiling_already_profiling_returns_typed_error() {
    // OTP eprof.erl:424-425: {error, already_profiling} when already running.
    // start() succeeds; start_profiling reply is the typed error tuple.
    let err_reply = Term::Tuple(vec![atom_term("error"), atom_term("already_profiling")]);
    let (mut live, _) = build_live(vec![start_ok_reply(), err_reply]);
    let err = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .unwrap_err();
    assert!(
        matches!(err, EprofClientError::AlreadyProfiling),
        "expected AlreadyProfiling, got {err:?}"
    );
}

#[test]
fn start_profiling_set_process_trace_failed_returns_typed_error() {
    // OTP eprof.erl:449-451, 470-474: {error, {set_process_trace_failed, Pid}}.
    let pid = erly_symbols::Pid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 1, 0, 0);
    let inner = Term::Tuple(vec![atom_term("set_process_trace_failed"), Term::Pid(pid)]);
    let err_reply = Term::Tuple(vec![atom_term("error"), inner]);
    let (mut live, _) = build_live(vec![start_ok_reply(), err_reply]);
    let err = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .unwrap_err();
    assert!(
        matches!(err, EprofClientError::SetProcessTraceFailed { .. }),
        "expected SetProcessTraceFailed, got {err:?}"
    );
}

#[test]
fn start_profiling_atom_error_is_unexpected() {
    // An unrecognised reply shape is UnexpectedReply.
    let (mut live, _) = build_live(vec![start_ok_reply(), atom_term("error")]);
    let err = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:start_profiling/2",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:stop_profiling/0 reply paths
// ---------------------------------------------------------------------------

#[test]
fn stop_profiling_stopped_reply_returns_unit() {
    let (mut live, _) = build_live(vec![atom_term("profiling_stopped")]);
    let result = live.stop_profiling();
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[test]
fn stop_profiling_already_stopped_reply_returns_unit() {
    let (mut live, _) = build_live(vec![atom_term("profiling_already_stopped")]);
    let result = live.stop_profiling();
    assert!(result.is_ok(), "profiling_already_stopped must be Ok");
}

#[test]
fn stop_profiling_unexpected_reply_is_unexpected() {
    let (mut live, _) = build_live(vec![atom_term("nope")]);
    let err = live.stop_profiling().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:stop_profiling/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// analyze() reply paths
// ---------------------------------------------------------------------------

#[test]
fn analyze_ok_with_valid_file_returns_analysis() {
    let replies = vec![
        atom_term("ok"),      // eprof:analyze -> ok
        read_file_ok_reply(), // file:read_file -> {ok, Binary}
        atom_term("ok"),      // file:delete -> ok
    ];
    let (mut live, _) = build_live(replies);
    let result = live.analyze();
    assert!(result.is_ok(), "expected Ok(EprofAnalysis), got {result:?}");
    let analysis = result.unwrap();
    // Total mode: single process entry.
    assert_eq!(analysis.processes().len(), 1);
    let (total_calls, _) = analysis.totals();
    assert_eq!(total_calls, 1);
}

#[test]
fn analyze_nothing_to_analyze_returns_error() {
    let (mut live, _) = build_live(vec![atom_term("nothing_to_analyze")]);
    let err = live.analyze().unwrap_err();
    assert!(
        matches!(err, EprofClientError::NothingToAnalyze),
        "expected NothingToAnalyze, got {err:?}"
    );
}

#[test]
fn analyze_unexpected_reply_is_unexpected() {
    let (mut live, _) = build_live(vec![atom_term("unexpected_atom")]);
    let err = live.analyze().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn analyze_file_read_error_returns_file_read_error() {
    let replies = vec![
        atom_term("ok"),         // eprof:analyze -> ok
        read_file_error_reply(), // file:read_file -> {error, enoent}
    ];
    let (mut live, _) = build_live(replies);
    let err = live.analyze().unwrap_err();
    assert!(
        matches!(err, EprofClientError::FileRead(_)),
        "expected FileRead, got {err:?}"
    );
}

#[test]
fn analyze_invalid_utf8_in_file_returns_file_read_utf8() {
    let replies = vec![
        atom_term("ok"),               // eprof:analyze -> ok
        read_file_ok_bad_utf8_reply(), // file:read_file -> {ok, BadUtf8}
    ];
    let (mut live, _) = build_live(replies);
    let err = live.analyze().unwrap_err();
    assert!(
        matches!(err, EprofClientError::FileReadUtf8),
        "expected FileReadUtf8 for bad UTF-8, got {err:?}"
    );
}

#[test]
fn analyze_malformed_text_returns_decode_error() {
    let bad_text = b"this is not eprof output at all";
    let bad_reply = Term::Tuple(vec![atom_term("ok"), Term::Binary(bad_text.to_vec())]);
    let replies = vec![atom_term("ok"), bad_reply];
    let (mut live, _) = build_live(replies);
    let err = live.analyze().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::Decode {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected Decode error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// analyze_procs() reply paths
// ---------------------------------------------------------------------------

#[test]
fn analyze_procs_ok_with_procs_file_returns_procs_mode_analysis() {
    let replies = vec![
        atom_term("ok"),            // eprof:analyze -> ok
        read_file_procs_ok_reply(), // file:read_file -> {ok, Binary}
        atom_term("ok"),            // file:delete -> ok
    ];
    let (mut live, sent) = build_live(replies);
    let result = live.analyze_procs();
    assert!(result.is_ok(), "expected Ok(EprofAnalysis), got {result:?}");
    let analysis = result.unwrap();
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

#[test]
fn analyze_procs_nothing_to_analyze_returns_error() {
    let (mut live, _) = build_live(vec![atom_term("nothing_to_analyze")]);
    let err = live.analyze_procs().unwrap_err();
    assert!(
        matches!(err, EprofClientError::NothingToAnalyze),
        "expected NothingToAnalyze, got {err:?}"
    );
}

/// An empty report file parses as Procs mode with no processes
/// (`erly-trace`'s documented empty-input rule), so the total-mode
/// collector must reject it as a mode mismatch while the procs collector
/// accepts it as an empty Procs analysis.
#[test]
fn empty_report_file_is_rejected_by_total_and_accepted_by_procs() {
    // Total collector: empty text decodes to Procs mode -> mode mismatch.
    let replies = vec![
        atom_term("ok"),    // eprof:analyze -> ok
        empty_file_reply(), // file:read_file -> {ok, <<>>}
        atom_term("ok"),    // file:delete -> ok
    ];
    let (mut live, _) = build_live(replies);
    let err = live.analyze().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected UnexpectedReply for an empty report in total mode, got {err:?}"
    );

    // Procs collector: empty text decodes to Procs mode -> accepted, empty.
    let replies = vec![
        atom_term("ok"),    // eprof:analyze(procs) -> ok
        empty_file_reply(), // file:read_file -> {ok, <<>>}
        atom_term("ok"),    // file:delete -> ok
    ];
    let (mut live, _) = build_live(replies);
    let analysis = live.analyze_procs().expect("empty report in procs mode");
    assert_eq!(analysis.mode(), EprofMode::Procs);
    assert!(analysis.processes().is_empty());
}

fn empty_file_reply() -> Term {
    Term::Tuple(vec![atom_term("ok"), Term::Binary(Vec::new())])
}

/// A report written in the other mode than the analysis request is
/// rejected: with a name-derived path this is a stale report from another
/// session, not the report this request produced.
#[test]
fn analyze_procs_with_total_mode_file_is_rejected() {
    let replies = vec![
        atom_term("ok"),      // eprof:analyze -> ok
        read_file_ok_reply(), // file:read_file -> Total-mode text
        atom_term("ok"),      // file:delete -> ok
    ];
    let (mut live, _) = build_live(replies);
    let err = live.analyze_procs().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected UnexpectedReply for a total-mode report, got {err:?}"
    );
}

/// The gen_server start receipt carries the pid in both shapes: a
/// non-pid field is an unexpected reply, not a fresh instance.
#[test]
fn start_receipt_with_non_pid_field_is_unexpected() {
    let ok_with_atom = Term::Tuple(vec![atom_term("ok"), atom_term("not_a_pid")]);
    let (mut live, _) = build_live(vec![ok_with_atom]);
    let err = live.start().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply for an ok receipt without a pid, got {err:?}"
    );

    let already_with_atom = Term::Tuple(vec![
        atom_term("error"),
        Term::Tuple(vec![atom_term("already_started"), atom_term("not_a_pid")]),
    ]);
    let (mut live, _) = build_live(vec![already_with_atom]);
    let err = live.start().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply for a non-pid already_started field, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// eprof:stop/0 reply paths
// ---------------------------------------------------------------------------

#[test]
fn stop_stopped_reply_returns_unit() {
    let (mut live, _) = build_live(vec![atom_term("stopped")]);
    let result = live.stop();
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[test]
fn stop_unexpected_reply_is_unexpected() {
    let (mut live, _) = build_live(vec![atom_term("nope")]);
    let err = live.stop().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "eprof:stop/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() happy path
// ---------------------------------------------------------------------------

#[test]
fn sample_valid_flow_returns_analysis() {
    // sample() calls start_profiling_inner directly (not the public
    // start_profiling), so no self-heal start RPC is issued. Nine envelopes.
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), pid_term()]), // step 1: eprof:start
        atom_term("profiling"),                         // step 2: start_profiling
        atom_term("ok"),                                // step 3: eprof:log
        atom_term("ok"),                                // step 4: timer:sleep
        atom_term("profiling_stopped"),                 // step 5: stop_profiling
        atom_term("ok"),                                // step 6: analyze
        read_file_ok_reply(),                           // step 7: file:read_file
        atom_term("ok"),                                // step 8: file:delete
        atom_term("stopped"),                           // step 9: eprof:stop
    ];
    let (mut live, _) = build_live(replies);
    let result = live.sample(
        &EprofScope::Empty,
        &EprofPattern::ANY,
        Duration::from_millis(1),
    );
    assert!(result.is_ok(), "expected Ok(EprofAnalysis), got {result:?}");
    let analysis = result.unwrap();
    let (total_calls, _) = analysis.totals();
    assert_eq!(total_calls, 1);
}

#[test]
fn sample_zero_duration_is_invalid_window() {
    let (mut live, sent) = build_live(vec![]);
    let err = live
        .sample(&EprofScope::Empty, &EprofPattern::ANY, Duration::ZERO)
        .unwrap_err();
    assert!(
        matches!(err, EprofClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "no RPC must be sent for zero-duration sample"
    );
}

// ---------------------------------------------------------------------------
// Error does not invalidate the connection
// ---------------------------------------------------------------------------

#[test]
fn unexpected_reply_does_not_prevent_subsequent_call() {
    // First start_profiling: start/0 ok, start_profiling -> nope -> UnexpectedReply.
    // Second start_profiling: start/0 ok, start_profiling -> profiling -> Ok.
    let replies = vec![
        start_ok_reply(),       // first call: eprof:start/0
        atom_term("nope"),      // first call: start_profiling -> UnexpectedReply
        start_ok_reply(),       // second call: eprof:start/0
        atom_term("profiling"), // second call: start_profiling -> Ok
    ];
    let (mut live, _) = build_live(replies);

    let first = live.start_profiling(&EprofScope::Empty, &EprofPattern::ANY);
    assert!(
        matches!(first, Err(EprofClientError::UnexpectedReply { .. })),
        "first call should fail with UnexpectedReply, got {first:?}"
    );

    let second = live.start_profiling(&EprofScope::Empty, &EprofPattern::ANY);
    assert!(
        second.is_ok(),
        "second call on same EprofClient should succeed; got {second:?}"
    );
}

// ---------------------------------------------------------------------------
// Named scope smoke test
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_named_scope_sends_correctly() {
    let names = vec![
        Atom::from_utf8(b"worker").unwrap(),
        Atom::from_utf8(b"scheduler").unwrap(),
    ];
    // start_profiling calls eprof:start/0 first (self-heal).
    let (mut live, _sent) = build_live(vec![start_ok_reply(), atom_term("profiling")]);
    let result = live.start_profiling(&EprofScope::Named(names), &EprofPattern::ANY);
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

// ---------------------------------------------------------------------------
// BadRpc detection -- OTP rpc:call/4 envelope (rpc.erl:306-323, 540-563)
// ---------------------------------------------------------------------------

/// Build a `{badrpc, Reason}` envelope -- the shape OTP's `rpc:call/4`
/// wraps remote crashes, nodedown, and timeout failures in.
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

#[test]
fn start_badrpc_surfaces_typed_error() {
    // {badrpc, nodedown} injected as the reply to eprof:start/0.
    // Before this fix it would fall through to the tuple-shape matcher and
    // surface as UnexpectedReply; now it must be BadRpc.
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _) = build_live(vec![reply]);
    let err = live.start().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::BadRpc {
                call: "eprof:start/0",
                ..
            }
        ),
        "expected BadRpc for eprof:start/0, got {err:?}"
    );
}

#[test]
fn start_profiling_badrpc_surfaces_typed_error() {
    // {badrpc, {'EXIT', {undef, _}}} injected as the reply to
    // eprof:start_profiling/2.  start() succeeds; the badrpc arrives for the
    // start_profiling gen_server call.
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("undef"), Term::Nil]),
    ]);
    let reply = badrpc(reason);
    let (mut live, _) = build_live(vec![start_ok_reply(), reply]);
    let err = live
        .start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::BadRpc {
                call: "eprof:start_profiling/2",
                ..
            }
        ),
        "expected BadRpc for eprof:start_profiling/2, got {err:?}"
    );
}

#[test]
fn stop_profiling_badrpc_surfaces_typed_error() {
    // {badrpc, nodedown} injected as the reply to eprof:stop_profiling/0.
    // Before this fix the atom-guard fell through and surfaced
    // UnexpectedReply; now it must be BadRpc.
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _) = build_live(vec![reply]);
    let err = live.stop_profiling().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::BadRpc {
                call: "eprof:stop_profiling/0",
                ..
            }
        ),
        "expected BadRpc for eprof:stop_profiling/0, got {err:?}"
    );
}

#[test]
fn analyze_badrpc_surfaces_typed_error() {
    // {badrpc, {'EXIT', {system_limit, _}}} injected as the reply to
    // eprof:analyze/2.  Before this fix the tuple would bypass the atom
    // check and surface as UnexpectedReply; now it must be BadRpc.
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("system_limit"), Term::Nil]),
    ]);
    let reply = badrpc(reason);
    let (mut live, _) = build_live(vec![reply]);
    let err = live.analyze().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::BadRpc {
                call: "eprof:analyze/2",
                ..
            }
        ),
        "expected BadRpc for eprof:analyze/2, got {err:?}"
    );
}

#[test]
fn stop_badrpc_surfaces_typed_error() {
    // {badrpc, nodedown} injected as the reply to eprof:stop/0.
    // Before this fix the atom-guard fell through and surfaced
    // UnexpectedReply; now it must be BadRpc.
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _) = build_live(vec![reply]);
    let err = live.stop().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::BadRpc {
                call: "eprof:stop/0",
                ..
            }
        ),
        "expected BadRpc for eprof:stop/0, got {err:?}"
    );
}

#[test]
fn probe_badrpc_surfaces_typed_error() {
    // {badrpc, nodedown} injected as the reply to erlang:node/0.
    // Before this fix the Atom guard fell through and surfaced
    // UnexpectedReply; now it must be BadRpc.
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _) = build_live(vec![reply]);
    let err = live.probe().unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::BadRpc {
                call: "erlang:node/0",
                ..
            }
        ),
        "expected BadRpc for erlang:node/0, got {err:?}"
    );
}

#[test]
fn sample_sleep_badrpc_surfaces_typed_error() {
    // sample() calls start_profiling_inner directly (no self-heal start).
    // The sleep failure is propagated after stop_profiling cleanup.
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), pid_term()]), // step 1: eprof:start
        atom_term("profiling"),                         // step 2: start_profiling
        atom_term("ok"),                                // step 3: eprof:log
        badrpc(atom_term("nodedown")),                  // step 4: timer:sleep badrpc
        atom_term("profiling_stopped"), // step 5: stop_profiling (cleanup attempted)
        atom_term("ok"),                // step 6: file:delete (orphaned report)
        atom_term("stopped"),           // step 7: eprof:stop (custody)
    ];
    let (mut live, _) = build_live(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::BadRpc {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected BadRpc for timer:sleep/1, got {err:?}"
    );
}

#[test]
fn sample_sleep_non_ok_reply_is_unexpected() {
    // timer:sleep/1 returns the atom `ok` on completion (OTP timer.erl).
    // Any other delivered reply is not a window acknowledgement: the
    // sample must reject it instead of running the analysis, with the
    // usual cleanup legs still attempted.
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), pid_term()]), // step 1: eprof:start
        atom_term("profiling"),                         // step 2: start_profiling
        atom_term("ok"),                                // step 3: eprof:log
        atom_term("done"),                              // step 4: timer:sleep, not `ok`
        atom_term("profiling_stopped"), // step 5: stop_profiling (cleanup attempted)
        atom_term("ok"),                // step 6: file:delete (orphaned report)
        atom_term("stopped"),           // step 7: eprof:stop (custody)
    ];
    let (mut live, _) = build_live(replies);
    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            EprofClientError::UnexpectedReply {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected UnexpectedReply for timer:sleep/1, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// _with_timeout variants
// ---------------------------------------------------------------------------

/// `stop_profiling_with_timeout` with a valid reply returns Ok(()).
///
/// Confirms the variant forwards the reply through the same decoder as
/// `stop_profiling`, independently of which constant the caller picks for
/// the deadline.
#[test]
fn stop_profiling_with_timeout_ok_returns_unit() {
    let (mut live, _) = build_live(vec![atom_term("profiling_stopped")]);
    let result = live.stop_profiling_with_timeout(Duration::from_secs(60));
    assert!(
        result.is_ok(),
        "expected Ok(()) from stop_profiling_with_timeout, got {result:?}"
    );
}

/// `stop_profiling_with_timeout` with a very short timeout and no reply
/// surfaces `RpcTimeout`.
///
/// Confirms the caller-supplied deadline is actually used: a zero-ms timeout
/// fires before the (non-existent) reply arrives.
#[test]
fn stop_profiling_with_timeout_short_deadline_times_out() {
    let (mut live, _) = build_live(vec![]); // No reply queued.
    let err = live
        .stop_profiling_with_timeout(Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(err, EprofClientError::RpcTimeout { .. }),
        "expected RpcTimeout from stop_profiling_with_timeout, got {err:?}"
    );
}

/// `analyze_with_timeout` with a valid reply returns an `EprofAnalysis`.
#[test]
fn analyze_with_timeout_ok_returns_analysis() {
    let replies = vec![
        atom_term("ok"),      // eprof:analyze -> ok
        read_file_ok_reply(), // file:read_file -> {ok, Binary}
        atom_term("ok"),      // file:delete -> ok
    ];
    let (mut live, _) = build_live(replies);
    let result = live.analyze_with_timeout(Duration::from_secs(60));
    assert!(
        result.is_ok(),
        "expected Ok(EprofAnalysis) from analyze_with_timeout, got {result:?}"
    );
}

/// `analyze_with_timeout` with a very short timeout and no reply surfaces
/// `RpcTimeout`.
#[test]
fn analyze_with_timeout_short_deadline_times_out() {
    let (mut live, _) = build_live(vec![]); // No reply queued.
    let err = live
        .analyze_with_timeout(Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(err, EprofClientError::RpcTimeout { .. }),
        "expected RpcTimeout from analyze_with_timeout, got {err:?}"
    );
}

/// `analyze_procs_with_timeout` with a valid reply returns an `EprofAnalysis`
/// in procs mode.
#[test]
fn analyze_procs_with_timeout_ok_returns_procs_mode_analysis() {
    let replies = vec![
        atom_term("ok"),            // eprof:analyze(procs,...) -> ok
        read_file_procs_ok_reply(), // file:read_file -> {ok, Binary}
        atom_term("ok"),            // file:delete -> ok
    ];
    let (mut live, _) = build_live(replies);
    let result = live.analyze_procs_with_timeout(Duration::from_secs(60));
    assert!(
        result.is_ok(),
        "expected Ok(EprofAnalysis) from analyze_procs_with_timeout, got {result:?}"
    );
    let analysis = result.unwrap();
    assert_eq!(
        analysis.mode(),
        EprofMode::Procs,
        "analyze_procs_with_timeout must return Procs mode"
    );
}

/// `analyze_procs_with_timeout` with a very short timeout and no reply
/// surfaces `RpcTimeout`.
#[test]
fn analyze_procs_with_timeout_short_deadline_times_out() {
    let (mut live, _) = build_live(vec![]); // No reply queued.
    let err = live
        .analyze_procs_with_timeout(Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(err, EprofClientError::RpcTimeout { .. }),
        "expected RpcTimeout from analyze_procs_with_timeout, got {err:?}"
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
#[test]
fn sample_refused_profile_does_not_stop_a_foreign_server() {
    let already_started = {
        let pid = Term::Pid(erly_symbols::Pid::new(
            Atom::known("nonode@nohost"),
            1,
            0,
            1,
        ));
        Term::Tuple(vec![
            atom_term("error"),
            Term::Tuple(vec![atom_term("already_started"), pid]),
        ])
    };
    let replies = vec![
        already_started,                                                       // step 1
        Term::Tuple(vec![atom_term("error"), atom_term("already_profiling")]), // step 2 refusal
    ];
    let (mut live, sent) = build_live(replies);

    let err = live
        .sample(
            &EprofScope::Empty,
            &EprofPattern::ANY,
            Duration::from_millis(1),
        )
        .expect_err("refused profile must fail the sample");
    assert!(
        matches!(err, EprofClientError::AlreadyProfiling),
        "expected AlreadyProfiling, got {err:?}"
    );

    let targets: Vec<(String, String)> = sent
        .lock()
        .unwrap()
        .iter()
        .map(|m| {
            let DistMessage::RegSend { message, .. } = m else {
                panic!("expected RegSend, got {m:?}");
            };
            let Term::Tuple(envelope) = message else {
                panic!("expected envelope tuple");
            };
            let Term::Tuple(request) = &envelope[2] else {
                panic!("expected request tuple");
            };
            let Term::Atom(mo) = &request[1] else {
                panic!("expected module atom");
            };
            let Term::Atom(fu) = &request[2] else {
                panic!("expected function atom");
            };
            (mo.as_str().to_owned(), fu.as_str().to_owned())
        })
        .collect();
    assert!(
        !targets.iter().any(|(mo, fu)| mo == "eprof" && fu == "stop"),
        "sample must not stop a foreign singleton on a refused profile; sent {targets:?}"
    );
    // The refusal must also leave the singleton's report sink untouched:
    // `eprof:log/1` truncates the named file, so redirecting before the
    // profile is acquired would replace another session's output.
    assert!(
        !targets.iter().any(|(mo, fu)| mo == "eprof" && fu == "log"),
        "sample must not redirect the sink before acquiring the profile; sent {targets:?}"
    );
}

/// A pattern OTP's `trace_pattern` rejects (specified component after a
/// wildcard) is refused client-side before any RPC: the peer would only
/// reject it inside the eprof server after changing tracing state. The
/// atom `_` is the same wildcard as the `Any` variant and is treated
/// alike.
#[test]
fn start_profiling_rejects_wildcard_prefix_pattern_without_sending() {
    use erly_inspect::eprof::blocking::{PatternArity, PatternPart};

    let (mut live, sent) = build_live(vec![]);
    let pattern = EprofPattern {
        module: PatternPart::Any,
        function: PatternPart::Atom(Atom::known("f")),
        arity: PatternArity::Exact(1),
    };
    let err = live
        .start_profiling(&EprofScope::Empty, &pattern)
        .expect_err("a wildcard-prefix pattern must be rejected");
    assert!(
        matches!(err, EprofClientError::InvalidPattern(_)),
        "expected InvalidPattern, got {err:?}"
    );
    assert_eq!(
        sent.lock().unwrap().len(),
        0,
        "a rejected pattern must not reach the wire"
    );
}

/// The same rejection for the literal `_` spelling built through
/// `EprofPattern::mfa`, for both `start_profiling` and `sample`.
#[test]
fn wildcard_atom_patterns_are_rejected_through_start_and_sample() {
    let (mut live, sent) = build_live(vec![]);
    let pattern = EprofPattern::mfa(Atom::known("_"), Atom::known("f"), 1);

    let err = live
        .start_profiling(&EprofScope::Empty, &pattern)
        .expect_err("{'_', f, 1} must be rejected");
    assert!(matches!(err, EprofClientError::InvalidPattern(_)));

    let err = live
        .sample(&EprofScope::Empty, &pattern, Duration::from_millis(10))
        .expect_err("sample must reject {'_', f, 1} before any RPC");
    assert!(matches!(err, EprofClientError::InvalidPattern(_)));

    assert_eq!(
        sent.lock().unwrap().len(),
        0,
        "rejected patterns must not reach the wire"
    );
}
