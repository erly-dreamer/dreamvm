//! Recv-flag match-spec installation test.
//!
//! When a recipe enables `ProcessFlags::recv`, the trace setup sequence
//! must issue an `erlang:trace_pattern('receive', MatchSpec, [])` RPC
//! (step 4a in session.rs) before installing the per-process flags.
//! This file asserts the envelope is sent via a recording mock.

use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_symbols::{Atom, Pid};
use erly_trace_blocking::{Limits, ProcessFlags, ProcessSelector, Recipe, TraceClient};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn mock_pid() -> Term {
    Term::Pid(Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1))
}

fn build_with_replies(
    replies: Vec<Term>,
) -> (
    TraceClient<MockAdapter>,
    std::sync::Arc<std::sync::Mutex<Vec<erly_erldist::DistMessage>>>,
) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn extract_mf(msg: &erly_erldist::DistMessage) -> (String, String) {
    // RegSend { to_name: "rex", message: {'$gen_call', From, {call, M, F, A, GL}} }
    let erly_erldist::DistMessage::RegSend { message, .. } = msg else {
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

/// When `ProcessFlags { recv: true, .. }` is set, `trace()` must send an
/// `erlang:trace_pattern` envelope as step 4a before the per-process flag
/// RPCs.
///
/// The test provides replies for steps 1-3, then a `{badrpc, nodedown}` for
/// the step-4a recv match-spec install. The call fails at step 4a; we verify
/// that four envelopes were sent and that the fourth targets
/// `erlang:trace_pattern`.
#[test]
fn recv_flag_installs_receive_match_spec() {
    let (mut live, sent) = build_with_replies(vec![
        // step 1: dbg:trace_port/2 -> a plausible port-fun placeholder
        atom_term("port_fun"),
        // step 2: dbg:tracer/2 -> {ok, Pid}
        Term::Tuple(vec![atom_term("ok"), mock_pid()]),
        // step 3: dbg:trace_port_control/2 -> {ok, Port}
        Term::Tuple(vec![atom_term("ok"), Term::Integer(9999)]),
        // step 4a: erlang:trace_pattern('receive', ...) -> {badrpc, nodedown}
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
            erly_trace_blocking::TraceClientError::BadRpc {
                call: "erlang:trace_pattern",
                ..
            }
        ),
        "expected BadRpc for erlang:trace_pattern, got {err:?}"
    );

    let messages = sent.lock().unwrap();
    // 5 envelopes: trace_port, tracer, trace_port_control, trace_pattern,
    // plus a best-effort dbg:stop cleanup issued on error.
    assert_eq!(
        messages.len(),
        5,
        "expected 5 sent envelopes (trace_port, tracer, trace_port_control, \
         trace_pattern, stop cleanup), got {}",
        messages.len()
    );

    let (m, f) = extract_mf(&messages[3]);
    assert_eq!(m, "erlang", "4th RPC module must be erlang");
    assert_eq!(f, "trace_pattern", "4th RPC function must be trace_pattern");
}

/// When `ProcessFlags { recv: false, .. }` (the default), `trace()` must NOT
/// issue the `erlang:trace_pattern` envelope. Fail at step 3 to confirm only
/// three envelopes were sent.
#[test]
fn no_recv_flag_skips_receive_match_spec() {
    let (mut live, sent) = build_with_replies(vec![
        // step 1: dbg:trace_port/2 -> a plausible port-fun placeholder
        atom_term("port_fun"),
        // step 2: dbg:tracer/2 -> {ok, Pid}
        Term::Tuple(vec![atom_term("ok"), mock_pid()]),
        // step 3: dbg:trace_port_control/2 -> {badrpc, nodedown} (fail here)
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
            erly_trace_blocking::TraceClientError::BadRpc {
                call: "dbg:trace_port_control",
                ..
            }
        ),
        "expected BadRpc for dbg:trace_port_control, got {err:?}"
    );

    let messages = sent.lock().unwrap();
    // 4 envelopes: trace_port, tracer, trace_port_control (fails here),
    // plus a best-effort dbg:stop cleanup issued on error.
    assert_eq!(
        messages.len(),
        4,
        "recv=false: 4 envelopes (trace_port, tracer, trace_port_control, stop cleanup), \
         got {}",
        messages.len()
    );

    // Confirm none of the four RPCs is erlang:trace_pattern.
    for (i, msg) in messages.iter().enumerate() {
        let (m, f) = extract_mf(msg);
        assert_ne!(
            (m.as_str(), f.as_str()),
            ("erlang", "trace_pattern"),
            "envelope {i} must not be erlang:trace_pattern when recv=false"
        );
    }
}
