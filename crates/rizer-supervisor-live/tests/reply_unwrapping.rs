//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end
//! for the three reply shapes. Per-decoder edge cases live in
//! `rizer-supervisor`'s `tests/decoding.rs`; drive-loop reentrancy and
//! decode-error-recovery guarantees live in `tests/lifecycle.rs`. What
//! stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - The `{error, not_found}` `get_childspec` case (Ok(None)).
//! - The four live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, `NodeDown`, and `RpcEncode`.

use rizer_etf::Term;
use rizer_otp_harness::mock::{
    MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{NodeName, Pid};

use rizer_supervisor_live::{
    ChildCounts, ChildState, ChildType, SupervisorLive, SupervisorLiveError,
};

fn build_live(replies: Vec<Term>) -> SupervisorLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    SupervisorLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SupervisorLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    SupervisorLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

/// Build a valid `which_children` reply with one pid-running worker.
fn single_worker_reply(pid: Pid) -> Term {
    let entry = Term::Tuple(vec![
        atom_term("my_worker"),
        Term::Pid(pid),
        atom_term("worker"),
        proper_list(vec![atom_term("my_mod")]),
    ]);
    proper_list(vec![entry])
}

/// Build a valid `count_children` reply.
fn counts_reply(specs: u8, active: u8, supervisors: u8, workers: u8) -> Term {
    proper_list(vec![
        Term::Tuple(vec![atom_term("specs"), Term::SmallInteger(specs)]),
        Term::Tuple(vec![atom_term("active"), Term::SmallInteger(active)]),
        Term::Tuple(vec![
            atom_term("supervisors"),
            Term::SmallInteger(supervisors),
        ]),
        Term::Tuple(vec![atom_term("workers"), Term::SmallInteger(workers)]),
    ])
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `which_children` with an empty reply returns an empty Vec.
#[test]
fn which_children_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let children = live
        .which_children(atom_term("sup"))
        .expect("which_children");
    assert!(children.is_empty());
}

/// `which_children` with a single worker returns the child info.
#[test]
fn which_children_single_worker_decodes_correctly() {
    let pid = make_pid();
    let reply = single_worker_reply(pid.clone());
    let mut live = build_live(vec![reply]);
    let children = live
        .which_children(atom_term("sup"))
        .expect("which_children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].child_type, ChildType::Worker);
    assert_eq!(children[0].child, ChildState::Pid(pid));
    assert_eq!(children[0].id, Some(atom_term("my_worker")));
}

/// `count_children` returns the correct counts.
#[test]
fn count_children_returns_counts() {
    let reply = counts_reply(3, 2, 1, 2);
    let mut live = build_live(vec![reply]);
    let counts = live
        .count_children(atom_term("sup"))
        .expect("count_children");
    assert_eq!(
        counts,
        ChildCounts {
            specs: 3,
            active: 2,
            supervisors: 1,
            workers: 2
        }
    );
}

/// `get_childspec` with `{ok, Spec}` returns `Some(spec)`.
#[test]
fn get_childspec_ok_returns_some() {
    let spec = atom_term("my_spec");
    let reply = Term::Tuple(vec![atom_term("ok"), spec.clone()]);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_childspec(atom_term("sup"), atom_term("child1"))
        .expect("get_childspec");
    assert_eq!(result, Some(spec));
}

/// `get_childspec` with `{error, not_found}` returns `None`.
#[test]
fn get_childspec_not_found_returns_none() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_childspec(atom_term("sup"), atom_term("no_such_child"))
        .expect("get_childspec");
    assert!(result.is_none(), "not_found should decode to None");
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `which_children` with a non-list reply surfaces as `UnexpectedReply`.
#[test]
fn which_children_non_list_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live.which_children(atom_term("sup")).unwrap_err();
    assert!(
        matches!(err, SupervisorLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `count_children` with a non-proplist reply surfaces as `UnexpectedReply`.
#[test]
fn count_children_bad_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live.count_children(atom_term("sup")).unwrap_err();
    assert!(
        matches!(err, SupervisorLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_childspec` with a non-tuple reply surfaces as `UnexpectedReply`.
#[test]
fn get_childspec_bad_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live
        .get_childspec(atom_term("sup"), atom_term("c"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.which_children(atom_term("sup")).unwrap_err();
    assert!(
        matches!(err, SupervisorLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout`: slow test -- skip by default; only run when --ignored.
#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    let err = live.which_children(atom_term("sup")).unwrap_err();
    assert!(
        matches!(err, SupervisorLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = SupervisorLiveError::NodeDown {
        call: "supervisor:which_children",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("supervisor:which_children"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `RpcEncode`: `LocalCaller { creation: 0 }` makes `Rpc::new` fail.
#[test]
fn rpc_encode_fires_for_creation_zero() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 0,
    };
    let result = Rpc::new(local_caller, false);
    let rpc_err = result.unwrap_err();
    let wrapped: SupervisorLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, SupervisorLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}
