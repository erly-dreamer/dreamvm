use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_etf::Term;
use erly_inspect::trace::blocking::{
    Limits, ProcessFlags, ProcessSelector, Recipe, TraceClient, TraceClientError,
};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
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

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn build_with_replies(replies: Vec<Term>) -> TraceClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// When `dbg:trace_port/2` (step 1) replies with `{badrpc, Reason}`, the
/// error must surface as `BadRpc { call: "dbg:trace_port" }` rather than
/// being forwarded as the fun argument to step 2 (`dbg:tracer`).
///
/// Without the guard, the badrpc tuple reaches `encode_tracer_call` and
/// the failure surfaces with the wrong call label.
#[test]
fn trace_port_badrpc_surfaces_as_dbg_trace_port_not_dbg_tracer() {
    let mut live = build_with_replies(vec![
        // step 1 dbg:trace_port/2 -> {badrpc, nodedown}
        badrpc(atom_term("nodedown")),
    ]);
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };
    let err = live.trace(&recipe).err().expect("trace() must fail");
    match &err {
        TraceClientError::BadRpc { call, .. } => {
            assert_eq!(
                *call, "dbg:trace_port",
                "call label must identify the true failure site"
            );
        }
        other => panic!("expected BadRpc {{ call: \"dbg:trace_port\" }}, got {other:?}"),
    }
}

/// A `{badrpc, Reason}` from step 2 (`dbg:tracer/2`) must continue to
/// surface as `BadRpc { call: "dbg:tracer" }` -- verify the existing step-2
/// guard is not disturbed by the new step-1 guard.
#[test]
fn tracer_badrpc_surfaces_as_dbg_tracer() {
    // A plausible (non-badrpc) step-1 reply: a fun-shaped placeholder.
    // MockAdapter delivers replies in order; the second is for step 2.
    let mut live = build_with_replies(vec![
        // step 1 dbg:trace_port/2 -> a non-badrpc fun term
        port_fun_placeholder(),
        // step 2 dbg:tracer/2 -> {badrpc, nodedown}
        badrpc(atom_term("nodedown")),
    ]);
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };
    let err = live.trace(&recipe).err().expect("trace() must fail");
    match &err {
        TraceClientError::BadRpc { call, .. } => {
            assert_eq!(
                *call, "dbg:tracer",
                "step-2 badrpc must still surface as dbg:tracer"
            );
        }
        other => panic!("expected BadRpc {{ call: \"dbg:tracer\" }}, got {other:?}"),
    }
}
