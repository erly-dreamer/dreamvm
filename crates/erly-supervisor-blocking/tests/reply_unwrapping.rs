//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end
//! for the three reply shapes. Per-decoder edge cases live in
//! `erly-supervisor`'s `tests/decoding.rs`; drive-loop reentrancy and
//! decode-error-recovery guarantees live in `tests/lifecycle.rs`. What
//! stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - The `{error, not_found}` `get_childspec` case (Ok(None)).
//! - The three live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, and `NodeDown`.

use erly_dist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list};
use erly_symbols::Pid;

use erly_supervisor_blocking::{
    AutoShutdown, ChildCounts, ChildSpecValidation, ChildState, ChildType, SupervisorClient,
    SupervisorClientError, SupervisorTimeout,
};

fn build_live(replies: Vec<Term>) -> SupervisorClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SupervisorClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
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

fn single_worker_lookup_reply(pid: Pid) -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            atom_term("my_worker"),
            Term::Pid(pid),
            atom_term("worker"),
            proper_list(vec![atom_term("my_mod")]),
        ]),
    ])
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
    assert_eq!(children[0].id, atom_term("my_worker"));
}

#[test]
fn which_child_found_and_not_found_decode() {
    let pid = make_pid();
    let mut live = build_live(vec![
        single_worker_lookup_reply(pid.clone()),
        Term::Tuple(vec![atom_term("error"), atom_term("not_found")]),
    ]);
    let found = live
        .which_child(atom_term("sup"), atom_term("my_worker"))
        .expect("which_child found")
        .expect("child present");
    assert_eq!(found.id, atom_term("my_worker"));
    assert_eq!(found.child, ChildState::Pid(pid));
    assert!(
        live.which_child(atom_term("sup"), atom_term("missing"))
            .expect("which_child missing")
            .is_none()
    );
}

#[test]
fn check_childspecs_both_arities_decode_results() {
    let reason = atom_term("invalid");
    let mut live = build_live(vec![
        atom_term("ok"),
        Term::Tuple(vec![atom_term("error"), reason.clone()]),
    ]);
    assert_eq!(
        live.check_childspecs(Term::Nil).expect("valid specs"),
        ChildSpecValidation::Valid
    );
    assert_eq!(
        live.check_childspecs_with_auto_shutdown(Term::Nil, AutoShutdown::AnySignificant)
            .expect("invalid specs result"),
        ChildSpecValidation::Invalid { reason }
    );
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
    // Use a bare atom (not a `{badrpc, _}` tuple) so `erly_dist::rpc::is_badrpc`
    // upstream of the codec does not intercept it as a remote crash. The
    // contract under test is "supervisor returned a wrong shape," not
    // "the RPC envelope reports a peer-side failure."
    let reply = atom_term("not_a_list");
    let mut live = build_live(vec![reply]);
    let err = live.which_children(atom_term("sup")).unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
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
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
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
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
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
        matches!(err, SupervisorClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let err = live.which_children(atom_term("sup")).unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = SupervisorClientError::NodeDown {
        call: "supervisor:which_children",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("supervisor:which_children"),
        "NodeDown should display the call name: {msg}"
    );
}

// ---------------------------------------------------------------------------
// restart_child
// ---------------------------------------------------------------------------

/// `restart_child` with `{ok, Pid}` returns `RestartChildOk` with child=Some.
#[test]
fn restart_child_ok_pid_returns_restart_child_ok() {
    use erly_supervisor::RestartChildOk;
    let pid = make_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let mut live = build_live(vec![reply]);
    let result = live
        .restart_child(atom_term("sup"), atom_term("my_child"))
        .expect("restart_child ok");
    assert_eq!(
        result,
        RestartChildOk {
            child: Some(pid),
            info: None
        }
    );
}

/// `restart_child` with `{error, not_found}` surfaces as `ChildMutationFailed`.
#[test]
fn restart_child_not_found_surfaces_child_mutation_failed() {
    use erly_supervisor::ChildMutationReason;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let mut live = build_live(vec![reply]);
    let err = live
        .restart_child(atom_term("sup"), atom_term("no_such_child"))
        .unwrap_err();
    match err {
        SupervisorClientError::ChildMutationFailed { reason, .. } => {
            assert_eq!(reason, ChildMutationReason::NotFound);
        }
        other => panic!("expected ChildMutationFailed, got {other:?}"),
    }
}

/// `restart_child` with a bare atom (not ok/error) surfaces as `UnexpectedReply`.
#[test]
fn restart_child_malformed_reply_is_unexpected_reply() {
    let reply = atom_term("not_a_tuple");
    let mut live = build_live(vec![reply]);
    let err = live
        .restart_child(atom_term("sup"), atom_term("child"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `restart_child` with `{badrpc, nodedown}` surfaces as `BadRpc`.
#[test]
fn restart_child_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live
        .restart_child(atom_term("sup"), atom_term("child"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// terminate_child
// ---------------------------------------------------------------------------

/// `terminate_child` with `ok` returns `Ok(())`.
#[test]
fn terminate_child_ok_returns_unit() {
    let reply = atom_term("ok");
    let mut live = build_live(vec![reply]);
    live.terminate_child(atom_term("sup"), atom_term("my_child"))
        .expect("terminate_child ok");
}

/// `terminate_child` with `{error, not_found}` surfaces as `ChildMutationFailed`.
#[test]
fn terminate_child_not_found_surfaces_child_mutation_failed() {
    use erly_supervisor::ChildMutationReason;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let mut live = build_live(vec![reply]);
    let err = live
        .terminate_child(atom_term("sup"), atom_term("no_such_child"))
        .unwrap_err();
    match err {
        SupervisorClientError::ChildMutationFailed { reason, .. } => {
            assert_eq!(reason, ChildMutationReason::NotFound);
        }
        other => panic!("expected ChildMutationFailed, got {other:?}"),
    }
}

/// `terminate_child` with a non-atom/non-tuple reply surfaces as `UnexpectedReply`.
#[test]
fn terminate_child_malformed_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let mut live = build_live(vec![reply]);
    let err = live
        .terminate_child(atom_term("sup"), atom_term("child"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// delete_child
// ---------------------------------------------------------------------------

/// `delete_child` with `ok` returns `Ok(())`.
#[test]
fn delete_child_ok_returns_unit() {
    let reply = atom_term("ok");
    let mut live = build_live(vec![reply]);
    live.delete_child(atom_term("sup"), atom_term("my_child"))
        .expect("delete_child ok");
}

/// `delete_child` with `{error, running}` surfaces as `ChildMutationFailed`.
#[test]
fn delete_child_running_surfaces_child_mutation_failed() {
    use erly_supervisor::ChildMutationReason;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("running")]);
    let mut live = build_live(vec![reply]);
    let err = live
        .delete_child(atom_term("sup"), atom_term("active_child"))
        .unwrap_err();
    match err {
        SupervisorClientError::ChildMutationFailed { reason, .. } => {
            assert_eq!(reason, ChildMutationReason::Running);
        }
        other => panic!("expected ChildMutationFailed, got {other:?}"),
    }
}

/// `delete_child` with a malformed reply surfaces as `UnexpectedReply`.
#[test]
fn delete_child_malformed_reply_is_unexpected_reply() {
    let reply = atom_term("not_ok_or_error");
    let mut live = build_live(vec![reply]);
    let err = live
        .delete_child(atom_term("sup"), atom_term("child"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// stop
// ---------------------------------------------------------------------------

#[test]
fn stop_both_arities_return_unit() {
    let (adapter, sent) = MockAdapter::new(vec![atom_term("ok"), atom_term("ok")]);
    let mut live = SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.stop(atom_term("sup")).expect("stop/1");
    let reason = Term::Tuple(vec![atom_term("shutdown"), atom_term("rolling")]);
    live.stop_with_reason(
        atom_term("sup"),
        reason.clone(),
        SupervisorTimeout::Millis(5_000),
    )
    .expect("stop/3");

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 2);
    for (index, expected_args) in [
        proper_list(vec![atom_term("sup")]),
        proper_list(vec![atom_term("sup"), reason, Term::Integer(5_000)]),
    ]
    .into_iter()
    .enumerate()
    {
        let DistMessage::RegSend { message, .. } = &messages[index] else {
            panic!("expected RegSend, got {:?}", messages[index]);
        };
        let Term::Tuple(envelope) = message else {
            panic!("expected RPC envelope tuple");
        };
        let Term::Tuple(request) = &envelope[2] else {
            panic!("expected RPC request tuple");
        };
        assert_eq!(request[1], atom_term("supervisor"));
        assert_eq!(request[2], atom_term("stop"));
        assert_eq!(request[3], expected_args);
    }
}

#[test]
fn stop_malformed_reply_is_unexpected_reply() {
    let mut live = build_live(vec![atom_term("not_ok")]);
    let err = live.stop(atom_term("sup")).unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn stop_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![atom_term("EXIT"), atom_term("timeout")]),
    ]);
    let mut live = build_live(vec![reply]);
    let err = live
        .stop_with_reason(
            atom_term("sup"),
            atom_term("shutdown"),
            SupervisorTimeout::Infinity,
        )
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// start_child
// ---------------------------------------------------------------------------

/// `start_child` with `{ok, Pid}` returns `StartChildResult::Started`.
#[test]
fn start_child_ok_pid_returns_started() {
    use erly_supervisor::StartChildResult;
    let pid = make_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let mut live = build_live(vec![reply]);
    let result = live
        .start_child(atom_term("sup"), atom_term("child_spec"))
        .expect("start_child ok");
    assert_eq!(result, StartChildResult::Started { child: Some(pid) });
}

/// `start_child` with `{error, already_present}` returns `AlreadyPresent`.
#[test]
fn start_child_already_present_returns_already_present() {
    use erly_supervisor::StartChildResult;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("already_present")]);
    let mut live = build_live(vec![reply]);
    let result = live
        .start_child(atom_term("sup"), atom_term("child_spec"))
        .expect("start_child already_present is a typed result, not an error");
    assert_eq!(result, StartChildResult::AlreadyPresent);
}

/// `start_child` with `{badrpc, nodedown}` surfaces as `BadRpc`.
#[test]
fn start_child_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live
        .start_child(atom_term("sup"), atom_term("child_spec"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// get_callback_module
// ---------------------------------------------------------------------------

/// `get_callback_module` with a bare atom returns that atom.
#[test]
fn get_callback_module_ok_atom_returns_atom() {
    use erly_symbols::Atom;
    let reply = atom_term("my_sup_callback");
    let mut live = build_live(vec![reply]);
    let result = live
        .get_callback_module(make_pid())
        .expect("get_callback_module");
    assert_eq!(result, Atom::from_utf8(b"my_sup_callback").unwrap());
}

/// `get_callback_module` with a non-atom reply surfaces as `UnexpectedReply`.
#[test]
fn get_callback_module_non_atom_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("my_sup")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_callback_module(make_pid()).unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_callback_module` with `{badrpc, nodedown}` surfaces as `BadRpc`.
#[test]
fn get_callback_module_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_callback_module(make_pid()).unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}
