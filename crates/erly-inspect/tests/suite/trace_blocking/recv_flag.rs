use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_etf::Term;
use erly_inspect::trace::blocking::{Limits, ProcessFlags, ProcessSelector, Recipe, TraceClient};
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn mock_pid() -> Term {
    Term::Pid(Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1))
}

/// Fun-shaped placeholder for the `dbg:trace_port/2` spec-fun reply. The
/// session's setup gate rejects a non-fun reply before step 2, so fixtures
/// that drive `trace()` past step 1 need this shape.
fn port_fun_placeholder() -> Term {
    Term::Export(erly_etf::Export {
        module: Atom::known("dbg"),
        function: Atom::known("trace_port_ip"),
        arity: 0,
    })
}

fn build_with_replies(
    replies: Vec<Term>,
) -> (
    TraceClient<MockAdapter>,
    std::sync::Arc<std::sync::Mutex<Vec<erly_dist::DistMessage>>>,
) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn extract_mf(msg: &erly_dist::DistMessage) -> (String, String) {
    // RegSend { to_name: "rex", message: {'$gen_call', From, {call, M, F, A, GL}} }
    let erly_dist::DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope, got {message:?}");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

/// When `ProcessFlags { recv: true, .. }` is set, `trace()` must send a
/// `dbg:tpe` envelope as step 4a before the per-process flag RPCs.
///
/// The test provides replies for steps 1-3, then a `{badrpc, nodedown}` for
/// the step-4a recv match-spec install. The call fails at step 4a; we verify
/// that four envelopes were sent and that the fourth targets `dbg:tpe` --
/// the session-aware route through the dbg server that owns the tracer.
#[test]
fn recv_flag_installs_receive_match_spec() {
    let (mut live, sent) = build_with_replies(vec![
        // step 1: dbg:trace_port/2 -> a fun-shaped port-fun placeholder
        port_fun_placeholder(),
        // step 2: dbg:tracer/2 -> {ok, Pid}
        Term::Tuple(vec![atom_term("ok"), mock_pid()]),
        // step 3: dbg:trace_port_control/2 -> {ok, Port}
        Term::Tuple(vec![atom_term("ok"), Term::Integer(9999)]),
        // step 4a: dbg:tpe('receive', ...) -> {badrpc, nodedown}
        badrpc(atom_term("nodedown")),
    ]);

    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags {
            recv: true,
            ..ProcessFlags::default()
        },
        limits: Limits::default(),
    };

    // trace() must fail at step 4a.
    let err = live.trace(&recipe).err().expect("trace() must fail");
    assert!(
        matches!(
            err,
            erly_inspect::trace::blocking::TraceClientError::BadRpc {
                call: "dbg:tpe",
                ..
            }
        ),
        "expected BadRpc for dbg:tpe, got {err:?}"
    );

    let messages = sent.lock().unwrap();
    // 5 envelopes: trace_port, tracer, trace_port_control, tpe,
    // plus a best-effort dbg:session_destroy cleanup issued on error.
    assert_eq!(
        messages.len(),
        5,
        "expected 5 sent envelopes (trace_port, tracer, trace_port_control, \
         tpe, session_destroy cleanup), got {}",
        messages.len()
    );

    let (m, f) = extract_mf(&messages[3]);
    assert_eq!(m, "dbg", "4th RPC module must be dbg");
    assert_eq!(f, "tpe", "4th RPC function must be tpe");
}

/// When `ProcessFlags { recv: false, .. }` (the default), `trace()` must NOT
/// issue the `dbg:tpe` envelope. Fail at step 3 to confirm only three
/// envelopes were sent.
#[test]
fn no_recv_flag_skips_receive_match_spec() {
    let (mut live, sent) = build_with_replies(vec![
        // step 1: dbg:trace_port/2 -> a fun-shaped port-fun placeholder
        port_fun_placeholder(),
        // step 2: dbg:tracer/2 -> {ok, Pid}
        Term::Tuple(vec![atom_term("ok"), mock_pid()]),
        // step 3: dbg:trace_port_control/2 -> {ok, Port}
        Term::Tuple(vec![atom_term("ok"), Term::Integer(9999)]),
        // step 4b: dbg:p -> {badrpc, nodedown} (fail here, after the
        // recv=false decision skipped the 4a match-spec install)
        badrpc(atom_term("nodedown")),
    ]);

    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(), // recv = false
        limits: Limits::default(),
    };

    let err = live.trace(&recipe).err().expect("trace() must fail");
    assert!(
        matches!(
            err,
            erly_inspect::trace::blocking::TraceClientError::BadRpc { call: "dbg:p", .. }
        ),
        "expected BadRpc for dbg:p, got {err:?}"
    );

    let messages = sent.lock().unwrap();
    // 5 envelopes: trace_port, tracer, trace_port_control, p (fails here),
    // plus a best-effort dbg:session_destroy cleanup issued on error.
    assert_eq!(
        messages.len(),
        5,
        "recv=false: 5 envelopes (trace_port, tracer, trace_port_control, p, \
         session_destroy cleanup), got {}",
        messages.len()
    );

    // The failure fired at the first post-decision envelope: the only RPC
    // between the listen-port query and the cleanup is the process-flag
    // install, proving the recv=false decision skipped 4a entirely.
    let (m, f) = extract_mf(&messages[3]);
    assert_eq!(
        (m.as_str(), f.as_str()),
        ("dbg", "p"),
        "the 4th RPC must be the dbg:p process-flag install, got ({m}, {f})"
    );
    // Confirm none of the five RPCs is the receive match-spec install.
    for (i, msg) in messages.iter().enumerate() {
        let (m, f) = extract_mf(msg);
        assert_ne!(
            (m.as_str(), f.as_str()),
            ("dbg", "tpe"),
            "envelope {i} must not be dbg:tpe when recv=false"
        );
    }
}
