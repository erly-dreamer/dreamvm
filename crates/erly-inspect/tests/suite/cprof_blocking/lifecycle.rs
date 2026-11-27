use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, MockWaker, atom_term, mock_peer_info, mock_rpc,
};
use erly_dist::{Adapter, DistEvent, DistMessage};
use erly_etf::Term;
use erly_inspect::cprof::blocking::{CprofClient, CprofClientError, CprofScope};

#[derive(Debug)]
struct PollBoom;

impl std::fmt::Display for PollBoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("poll failure")
    }
}

impl std::error::Error for PollBoom {}

struct PollFailsAfterSend {
    sent: Arc<Mutex<Vec<DistMessage>>>,
}

impl PollFailsAfterSend {
    fn new() -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        (Self { sent: sent.clone() }, sent)
    }
}

impl Adapter for PollFailsAfterSend {
    type Error = PollBoom;
    type Waker = MockWaker;

    fn waker(&self) -> Self::Waker {
        MockWaker
    }

    fn negotiated_flags(&self) -> erly_dist::DFlags {
        erly_dist::DFlags::default()
    }

    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
        Err(PollBoom)
    }
}

fn build_live(replies: Vec<Term>) -> (CprofClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Build a minimal valid cprof analyse reply: `{2, [{lists, 2, [{{lists,sort,1}, 2}]}]}`
fn valid_analyse_reply() -> Term {
    let mfa = Term::Tuple(vec![
        atom_term("lists"),
        atom_term("sort"),
        Term::SmallInteger(1),
    ]);
    let func_entry = Term::Tuple(vec![mfa, Term::SmallInteger(2)]);
    let func_list = Term::List {
        elements: vec![func_entry],
        tail: Box::new(Term::Nil),
    };
    let mod_entry = Term::Tuple(vec![atom_term("lists"), Term::SmallInteger(2), func_list]);
    let mod_list = Term::List {
        elements: vec![mod_entry],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![Term::SmallInteger(2), mod_list])
}

/// Build a minimal valid `{Mod, ModCallCount, FuncList}` analyse reply for
/// the `lists` module, the shape `cprof:analyse(Mod, Limit)` returns.
fn valid_analyse_reply_mod() -> Term {
    let mfa = Term::Tuple(vec![
        atom_term("lists"),
        atom_term("seq"),
        Term::SmallInteger(2),
    ]);
    let func_entry = Term::Tuple(vec![mfa, Term::SmallInteger(1)]);
    let func_list = Term::List {
        elements: vec![func_entry],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![atom_term("lists"), Term::SmallInteger(1), func_list])
}

/// The one-argument list `cprof:stop/1` carries for a module scope.
fn one_module_arg(module: &str) -> Term {
    Term::List {
        elements: vec![atom_term(module)],
        tail: Box::new(Term::Nil),
    }
}

/// Extract the `(module, function)` pair from a RegSend RPC envelope.
///
/// Asserts the shared builder's request extent (`{call, M, F, Args,
/// Gleader}`, 5 fields) so a truncated request cannot pass, but does
/// not check the arguments themselves; exact-argument wire fidelity is
/// covered by the `wire_encoding` tests.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let (m, f, _) = extract_call_target_and_args(msg);
    (m, f)
}

/// Extract the `(module, function, args)` triple from a RegSend RPC
/// envelope, asserting the shared builder's request extent like
/// [`extract_call_target`].
fn extract_call_target_and_args(msg: &DistMessage) -> (String, String, Term) {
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
    assert_eq!(
        request.len(),
        5,
        "rpc request is {{call, M, F, Args, Gleader}}"
    );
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `start -> analyse -> stop` records three envelopes in order.
#[test]
fn start_analyse_stop_sends_three_envelopes_in_order() {
    // start returns count (0), analyse returns a valid reply, stop returns count (0).
    let replies = vec![
        Term::SmallInteger(0), // start
        valid_analyse_reply(), // analyse
        Term::SmallInteger(0), // stop
    ];
    let (mut live, sent) = build_live(replies);

    live.start(&CprofScope::All).expect("start");
    live.analyse().expect("analyse");
    live.stop().expect("stop");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "cprof");
    assert_eq!(f0, "start");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "cprof");
    assert_eq!(f1, "analyse");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "cprof");
    assert_eq!(f2, "stop");
}

/// `sample` records four envelopes: start, sleep, analyse, stop.
#[test]
fn sample_sends_four_envelopes_in_order() {
    let replies = vec![
        Term::SmallInteger(1), // start
        atom_term("ok"),       // timer:sleep
        valid_analyse_reply(), // analyse
        Term::SmallInteger(1), // stop
    ];
    let (mut live, sent) = build_live(replies);

    live.sample(&CprofScope::All, Duration::from_millis(1))
        .expect("sample");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "cprof");
    assert_eq!(f0, "start");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "timer");
    assert_eq!(f1, "sleep");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "cprof");
    assert_eq!(f2, "analyse");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "cprof");
    assert_eq!(f3, "stop");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_sends_no_envelope() {
    let (live, sent) = build_live(vec![]);
    drop(live);
    assert_eq!(
        sent.lock().unwrap().len(),
        0,
        "Drop must not send any envelope"
    );
}

/// After a Decode error in analyse, the connection remains usable.
#[test]
fn decode_error_connection_remains_usable() {
    // First analyse gets a non-tuple atom -> UnexpectedReply.
    // Subsequent start call succeeds.
    let replies = vec![
        atom_term("nope"),     // analyse -> UnexpectedReply
        Term::SmallInteger(0), // start -> ok
    ];
    let (mut live, sent) = build_live(replies);

    let first = live.analyse();
    assert!(
        matches!(
            first,
            Err(CprofClientError::UnexpectedReply {
                call: "cprof:analyse/0",
                ..
            })
        ),
        "expected UnexpectedReply for cprof:analyse/0, got {first:?}"
    );

    let second = live.start(&CprofScope::All);
    assert_eq!(
        second.expect("start after error should succeed"),
        0,
        "recovered start must return the scripted count"
    );

    assert_eq!(
        sent.lock().unwrap().len(),
        2,
        "two envelopes sent (one per call)"
    );
}

/// `sample(Duration::ZERO)` short-circuits without sending any RPC.
#[test]
fn invalid_window_zero_duration_sends_no_envelope() {
    let (mut live, sent) = build_live(vec![]);
    let err = live.sample(&CprofScope::All, Duration::ZERO).unwrap_err();
    assert!(
        matches!(err, CprofClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "sample(Duration::ZERO) must not send any RPC"
    );
}

/// `sample(&CprofScope::OnLoad)` is rejected client-side without sending
/// any RPC: the scoped teardown `cprof:stop({on_load})` is only
/// `tr(on_load, false)`, which removes no breakpoints, so every module
/// loaded during the window would stay instrumented after the sample.
///
/// The zero RPC timeout keeps a regression (the rejection being dropped)
/// failing near-instantly instead of waiting out the default deadline.
#[test]
fn sample_on_load_scope_is_rejected_without_sending_rpc() {
    let (mut live, sent) = build_live(vec![]);
    live.set_rpc_timeout(Duration::ZERO);
    let err = live
        .sample(&CprofScope::OnLoad, Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(err, CprofClientError::InvalidWindow(_)),
        "expected InvalidWindow for the OnLoad sample scope, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "the OnLoad rejection must not send any RPC"
    );
}

/// Channel closed after send surfaces as NodeDown.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.start(&CprofScope::All);
    assert!(
        matches!(result, Err(CprofClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// Failing adapter returns Adapter error.
#[test]
fn failing_adapter_returns_adapter_error() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.analyse();
    assert!(
        matches!(result, Err(CprofClientError::Adapter(_))),
        "expected Adapter error, got {result:?}"
    );
}

/// `peer()` returns the mock peer info intact: the injected identity
/// fields come back unchanged from the facade.
#[test]
fn peer_roundtrip() {
    let (live, _) = build_live(vec![]);
    let peer = live.peer();
    // mock_peer_info() fixes the identity; both fields must survive the
    // accessor round-trip rather than being silently defaulted.
    assert_eq!(peer.name.to_string(), "target@127.0.0.1");
    assert_eq!(peer.creation, 7);
}

/// `start -> analyse_limit -> stop` records three envelopes in order.
#[test]
fn start_analyse_limit_stop_sends_three_envelopes_in_order() {
    let replies = vec![
        Term::SmallInteger(0), // start
        valid_analyse_reply(), // analyse_limit
        Term::SmallInteger(0), // stop
    ];
    let (mut live, sent) = build_live(replies);

    live.start(&CprofScope::All).expect("start");
    live.analyse_limit(5).expect("analyse_limit");
    live.stop().expect("stop");

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 3);

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("cprof", "start"));

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!((m1.as_str(), f1.as_str()), ("cprof", "analyse"));

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!((m2.as_str(), f2.as_str()), ("cprof", "stop"));
}

/// `start -> analyse_module -> stop` records three envelopes in order.
#[test]
fn start_analyse_module_stop_sends_three_envelopes_in_order() {
    use erly_symbols::Atom;

    let replies = vec![
        Term::SmallInteger(0),     // start
        valid_analyse_reply_mod(), // analyse_module (single-module report)
        Term::SmallInteger(0),     // stop
    ];
    let (mut live, sent) = build_live(replies);

    let module = Atom::from_utf8(b"lists").unwrap();
    live.start(&CprofScope::All).expect("start");
    live.analyse_module(&module, 5).expect("analyse_module");
    live.stop().expect("stop");

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 3);

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("cprof", "start"));

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!((m1.as_str(), f1.as_str()), ("cprof", "analyse"));

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!((m2.as_str(), f2.as_str()), ("cprof", "stop"));
}

/// `duration_to_ms` ceiling-rounds non-evenly-divisible inputs.
///
/// `Duration::from_micros(1500)` is 1.5ms; the round-up rule must
/// surface 2ms so the remote sleep covers the full window.
#[test]
fn duration_to_ms_rounds_up_sub_millisecond_remainder() {
    use erly_inspect::cprof::blocking::_internals::duration_to_ms;
    assert_eq!(duration_to_ms(Duration::from_micros(1500)), 2);
    // Boundary cases.
    assert_eq!(duration_to_ms(Duration::from_millis(1)), 1);
    assert_eq!(duration_to_ms(Duration::from_micros(1)), 1);
    assert_eq!(duration_to_ms(Duration::ZERO), 0);
    assert_eq!(duration_to_ms(Duration::from_millis(5)), 5);
}

/// When `cprof:start` returns a malformed reply (step 1 reply decode fails),
/// `cprof:stop` is still attempted before the error is returned.
///
/// This guards the leak path where breakpoints may be installed on the remote
/// node even when the reply shape is unexpected. The cleanup attempt is
/// best-effort; the original step-1 error is what the caller sees.
#[test]
fn sample_step1_decode_failure_still_attempts_cprof_stop() {
    // cprof:start returns an atom instead of an integer -> extract_count rejects it.
    // cprof:stop is the cleanup attempt and returns a count (0).
    let replies = vec![
        atom_term("bad_start"), // start reply -> UnexpectedReply
        Term::SmallInteger(0),  // cprof:stop cleanup attempt -> ok
    ];
    let (mut live, sent) = build_live(replies);
    let result = live.sample(&CprofScope::All, Duration::from_millis(1));
    // The step-1 UnexpectedReply is what surfaces.
    assert!(
        matches!(result, Err(CprofClientError::UnexpectedReply { .. })),
        "expected UnexpectedReply for cprof:start, got {result:?}"
    );
    // Two envelopes: start + cleanup stop. No sleep, no analyse.
    assert_eq!(
        sent.lock().unwrap().len(),
        2,
        "expected 2 envelopes: cprof:start + cleanup cprof:stop"
    );
    let (m1, f1) = extract_call_target(&sent.lock().unwrap()[1]);
    assert_eq!(m1, "cprof");
    assert_eq!(f1, "stop", "second envelope must be cprof:stop cleanup");
}

/// When `cprof:start`'s message is sent but the reply times out,
/// `sample` must attempt a best-effort `cprof:stop` before returning
/// the error -- the remote may have installed breakpoints before the
/// timeout expired.
///
/// Without the fix, the `?` at the `run_rpc(start_env)` site propagates
/// immediately with no cleanup. With the fix, a second RPC send (the
/// stop attempt) is recorded before the error is returned.
///
/// Uses a zero-duration RPC timeout so the drive loop returns
/// `RpcTimeout` immediately after send (without actually waiting),
/// keeping the test near-instant. The zero timeout is applied to the
/// whole client so the cleanup stop also completes immediately.
#[test]
fn sample_rpc_timeout_on_start_still_attempts_cprof_stop() {
    // Empty reply queue: no reply ever arrives.
    let (adapter, sent) = MockAdapter::new(vec![]);
    let mut live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    // Zero timeout: `drive` sees `remaining.is_zero()` on the first
    // iteration and returns Timeout immediately, so each `run_rpc` call
    // does exactly one send and then fails.
    live.set_rpc_timeout(Duration::ZERO);

    let result = live.sample(&CprofScope::All, Duration::from_millis(1));

    // The timeout from the start step must propagate to the caller.
    assert!(
        matches!(
            result,
            Err(CprofClientError::RpcTimeout {
                call: "cprof:start/0"
            })
        ),
        "expected RpcTimeout for cprof:start/0, got {result:?}"
    );

    // Two send attempts: cprof:start (which the remote received) +
    // cleanup cprof:stop (best-effort, also times out immediately).
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 sends (start + cleanup stop), got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("cprof", "start"));

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(
        (m1.as_str(), f1.as_str()),
        ("cprof", "stop"),
        "second send must be the cleanup cprof:stop attempt"
    );
}

/// When the remote closes during the timer:sleep leg, sample returns
/// NodeDown and does not run analyse. Cleanup is still requested by sample,
/// but the shared RPC client suppresses new sends once it has observed
/// NodeDown on the connection.
#[test]
fn sample_nodedown_on_sleep_does_not_analyse() {
    let (adapter, sent) = MockAdapter::replies_then_drop(vec![Term::SmallInteger(1)]);
    let mut live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let result = live.sample(&CprofScope::All, Duration::from_millis(1));

    assert!(
        matches!(result, Err(CprofClientError::NodeDown { .. })),
        "expected NodeDown from timer:sleep, got {result:?}"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected start + timer:sleep sends before close, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("cprof", "start"));

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!((m1.as_str(), f1.as_str()), ("timer", "sleep"));
}

/// If the start request is sent and the adapter fails while waiting for the
/// reply, sample still attempts cprof:stop before returning the adapter error.
#[test]
fn sample_adapter_error_after_start_send_attempts_cprof_stop() {
    let (adapter, sent) = PollFailsAfterSend::new();
    let mut live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let result = live.sample(&CprofScope::All, Duration::from_millis(1));

    assert!(
        matches!(result, Err(CprofClientError::Adapter(_))),
        "expected Adapter from start poll failure, got {result:?}"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected start + cleanup stop sends, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("cprof", "start"));

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!((m1.as_str(), f1.as_str()), ("cprof", "stop"));
}

/// restart records a cprof:restart envelope.
#[test]
fn restart_sends_restart_envelope() {
    let (mut live, sent) = build_live(vec![Term::SmallInteger(5)]);
    live.restart().expect("restart");
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1);
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "cprof");
    assert_eq!(f, "restart");
}

/// A module-scoped sample tears down with the scoped `cprof:stop/1`,
/// not the node-wide `cprof:stop/0`: the cleanup stop must carry the
/// module argument, so an unrelated scope's breakpoints and the peer's
/// on_load selector survive the sample.
#[test]
fn sample_module_scope_cleanup_stop_is_scoped() {
    use erly_symbols::Atom;

    // cprof:start/1 returns an atom -> extract_count rejects it; the
    // cleanup attempt is the observable under test.
    let replies = vec![
        atom_term("bad_start"), // start reply -> UnexpectedReply
        Term::SmallInteger(0),  // cleanup stop/1
    ];
    let (mut live, sent) = build_live(replies);
    let result = live.sample(
        &CprofScope::Module(Atom::known("lists")),
        Duration::from_millis(1),
    );
    assert!(
        matches!(result, Err(CprofClientError::UnexpectedReply { .. })),
        "expected UnexpectedReply for cprof:start/1, got {result:?}"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 envelopes: cprof:start/1 + cleanup stop"
    );
    let (m1, f1, a1) = extract_call_target_and_args(&messages[1]);
    assert_eq!((m1.as_str(), f1.as_str()), ("cprof", "stop"));
    assert_eq!(
        a1,
        one_module_arg("lists"),
        "cleanup stop must be the scoped stop/1 carrying the sample's module"
    );
}

/// A module-scoped happy path samples, analyses, and stops exactly the
/// requested scope: the final stop carries the module argument.
#[test]
fn sample_module_scope_happy_path_stops_the_requested_scope() {
    use erly_symbols::Atom;

    let replies = vec![
        Term::SmallInteger(1), // cprof:start/1
        atom_term("ok"),       // timer:sleep
        valid_analyse_reply(), // cprof:analyse/0 aggregate report
        Term::SmallInteger(1), // cprof:stop/1
    ];
    let (mut live, sent) = build_live(replies);
    let analysis = live
        .sample(
            &CprofScope::Module(Atom::known("lists")),
            Duration::from_millis(1),
        )
        .expect("sample");
    assert_eq!(analysis.modules()[0].module.as_str(), "lists");

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 4, "start + sleep + analyse + stop");
    let (m3, f3, a3) = extract_call_target_and_args(&messages[3]);
    assert_eq!((m3.as_str(), f3.as_str()), ("cprof", "stop"));
    assert_eq!(
        a3,
        one_module_arg("lists"),
        "final stop must be the scoped stop/1 carrying the sample's module"
    );
}
