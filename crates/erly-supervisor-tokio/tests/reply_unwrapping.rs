//! Reply-unwrapping tests for the async supervisor client.
//!
//! Mirrors `erly-supervisor-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Each test drives the encode -> AsyncClient -> decode path
//! end-to-end using `MockAsyncAdapter`. Per-decoder edge cases live in
//! `erly-supervisor`'s `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests per BIF.
//! - The `{error, not_found}` `get_childspec` case (`Ok(None)`).
//! - The live-only error variants: `Adapter`, `RpcTimeout`, `NodeDown`.

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::Pid;

use erly_supervisor_tokio::{
    AutoShutdown, ChildCounts, ChildSpec, ChildSpecType, ChildSpecValidation, ChildStart,
    ChildState, ChildType, ClosedReason, Modules, Restart, Shutdown, StartChildResult,
    SupervisorClient, SupervisorClientError, SupervisorTimeout,
};

fn atom(s: &str) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(s.as_bytes()).expect("test atom fits the OTP cap")
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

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

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn build_live(replies: Vec<Term>) -> SupervisorClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SupervisorClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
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
#[tokio::test]
async fn which_children_empty_reply_returns_empty_vec() {
    let live = build_live(vec![Term::Nil]);
    let children = live
        .which_children(atom_term("sup"))
        .await
        .expect("which_children");
    assert!(children.is_empty());
}

/// `which_children` with a single worker returns the child info.
#[tokio::test]
async fn which_children_single_worker_decodes_correctly() {
    let pid = make_pid();
    let reply = single_worker_reply(pid.clone());
    let live = build_live(vec![reply]);
    let children = live
        .which_children(atom_term("sup"))
        .await
        .expect("which_children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].child_type, ChildType::Worker);
    assert_eq!(children[0].child, ChildState::Pid(pid));
    assert_eq!(children[0].id, atom_term("my_worker"));
}

#[tokio::test]
async fn which_child_found_and_not_found_decode() {
    let pid = make_pid();
    let live = build_live(vec![
        single_worker_lookup_reply(pid.clone()),
        Term::Tuple(vec![atom_term("error"), atom_term("not_found")]),
    ]);
    let found = live
        .which_child(atom_term("sup"), atom_term("my_worker"))
        .await
        .expect("which_child found")
        .expect("child present");
    assert_eq!(found.id, atom_term("my_worker"));
    assert_eq!(found.child, ChildState::Pid(pid));
    assert!(
        live.which_child(atom_term("sup"), atom_term("missing"))
            .await
            .expect("which_child missing")
            .is_none()
    );
}

#[tokio::test]
async fn check_childspecs_both_arities_decode_results() {
    let reason = atom_term("invalid");
    let live = build_live(vec![
        atom_term("ok"),
        Term::Tuple(vec![atom_term("error"), reason.clone()]),
    ]);
    assert_eq!(
        live.check_childspecs(Term::Nil).await.expect("valid specs"),
        ChildSpecValidation::Valid
    );
    assert_eq!(
        live.check_childspecs_with_auto_shutdown(Term::Nil, AutoShutdown::AllSignificant)
            .await
            .expect("invalid specs result"),
        ChildSpecValidation::Invalid { reason }
    );
}

/// `count_children` returns the correct counts.
#[tokio::test]
async fn count_children_returns_counts() {
    let reply = counts_reply(3, 2, 1, 2);
    let live = build_live(vec![reply]);
    let counts = live
        .count_children(atom_term("sup"))
        .await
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
#[tokio::test]
async fn get_childspec_ok_returns_some() {
    let spec = atom_term("my_spec");
    let reply = Term::Tuple(vec![atom_term("ok"), spec.clone()]);
    let live = build_live(vec![reply]);
    let result = live
        .get_childspec(atom_term("sup"), atom_term("child1"))
        .await
        .expect("get_childspec");
    assert_eq!(result, Some(spec));
}

/// `get_childspec` with `{error, not_found}` returns `None`.
#[tokio::test]
async fn get_childspec_not_found_returns_none() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let live = build_live(vec![reply]);
    let result = live
        .get_childspec(atom_term("sup"), atom_term("no_such_child"))
        .await
        .expect("get_childspec");
    assert!(result.is_none(), "not_found should decode to None");
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `which_children` with a non-list reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn which_children_non_list_reply_is_unexpected_reply() {
    let reply = atom_term("not_a_list");
    let live = build_live(vec![reply]);
    let err = live.which_children(atom_term("sup")).await.unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `count_children` with a non-proplist reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn count_children_bad_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let live = build_live(vec![reply]);
    let err = live.count_children(atom_term("sup")).await.unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_childspec` with a non-tuple reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn get_childspec_bad_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let live = build_live(vec![reply]);
    let err = live
        .get_childspec(atom_term("sup"), atom_term("c"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error: when the driver task's adapter `send` fails, the
/// driver calls `drain_wakers_closed` which fires `Status::Unknown` on all
/// pending wakers before returning `StepResult::AdapterError`. The client
/// receives `Status::Unknown` on the reply oneshot, which maps to
/// `NodeDown`. Unlike the blocking path (where `run_rpc` calls `send`
/// directly and gets the typed adapter error back), the async client sees
/// the send failure as a node-down event because the driver drains wakers
/// with `Status::Unknown` before exiting.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.which_children(atom_term("sup")).await.unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers with Unknown), got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = SupervisorClientError::NodeDown {
        call: "supervisor:which_children",
        reason: ClosedReason::ConnectionClosed,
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
#[tokio::test]
async fn restart_child_ok_pid_returns_restart_child_ok() {
    use erly_supervisor_tokio::RestartChildOk;
    let pid = make_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let live = build_live(vec![reply]);
    let result = live
        .restart_child(atom_term("sup"), atom_term("my_child"))
        .await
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
#[tokio::test]
async fn restart_child_not_found_surfaces_child_mutation_failed() {
    use erly_supervisor_tokio::ChildMutationReason;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let live = build_live(vec![reply]);
    let err = live
        .restart_child(atom_term("sup"), atom_term("no_such_child"))
        .await
        .unwrap_err();
    match err {
        SupervisorClientError::ChildMutationFailed { reason, .. } => {
            assert_eq!(reason, ChildMutationReason::NotFound);
        }
        other => panic!("expected ChildMutationFailed, got {other:?}"),
    }
}

/// `restart_child` with `{badrpc, nodedown}` surfaces as `BadRpc`.
#[tokio::test]
async fn restart_child_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live
        .restart_child(atom_term("sup"), atom_term("child"))
        .await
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
#[tokio::test]
async fn terminate_child_ok_returns_unit() {
    let reply = atom_term("ok");
    let live = build_live(vec![reply]);
    live.terminate_child(atom_term("sup"), atom_term("my_child"))
        .await
        .expect("terminate_child ok");
}

/// `terminate_child` with `{error, not_found}` surfaces as `ChildMutationFailed`.
#[tokio::test]
async fn terminate_child_not_found_surfaces_child_mutation_failed() {
    use erly_supervisor_tokio::ChildMutationReason;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_found")]);
    let live = build_live(vec![reply]);
    let err = live
        .terminate_child(atom_term("sup"), atom_term("no_such_child"))
        .await
        .unwrap_err();
    match err {
        SupervisorClientError::ChildMutationFailed { reason, .. } => {
            assert_eq!(reason, ChildMutationReason::NotFound);
        }
        other => panic!("expected ChildMutationFailed, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// delete_child
// ---------------------------------------------------------------------------

/// `delete_child` with `ok` returns `Ok(())`.
#[tokio::test]
async fn delete_child_ok_returns_unit() {
    let reply = atom_term("ok");
    let live = build_live(vec![reply]);
    live.delete_child(atom_term("sup"), atom_term("my_child"))
        .await
        .expect("delete_child ok");
}

/// `delete_child` with `{error, running}` surfaces as `ChildMutationFailed`.
#[tokio::test]
async fn delete_child_running_surfaces_child_mutation_failed() {
    use erly_supervisor_tokio::ChildMutationReason;
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("running")]);
    let live = build_live(vec![reply]);
    let err = live
        .delete_child(atom_term("sup"), atom_term("active_child"))
        .await
        .unwrap_err();
    match err {
        SupervisorClientError::ChildMutationFailed { reason, .. } => {
            assert_eq!(reason, ChildMutationReason::Running);
        }
        other => panic!("expected ChildMutationFailed, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_both_arities_return_unit() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![atom_term("ok"), atom_term("ok")]);
    let live = SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.stop(atom_term("sup")).await.expect("stop/1");
    let reason = Term::Tuple(vec![atom_term("shutdown"), atom_term("rolling")]);
    live.stop_with_reason(
        atom_term("sup"),
        reason.clone(),
        SupervisorTimeout::Millis(5_000),
    )
    .await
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

#[tokio::test]
async fn stop_malformed_reply_is_unexpected_reply() {
    let live = build_live(vec![atom_term("not_ok")]);
    let err = live.stop(atom_term("sup")).await.unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn stop_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![atom_term("EXIT"), atom_term("timeout")]),
    ]);
    let live = build_live(vec![reply]);
    let err = live
        .stop_with_reason(
            atom_term("sup"),
            atom_term("shutdown"),
            SupervisorTimeout::Infinity,
        )
        .await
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
#[tokio::test]
async fn start_child_ok_pid_returns_started() {
    use erly_supervisor_tokio::StartChildResult;
    let pid = make_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let live = build_live(vec![reply]);
    let result = live
        .start_child(atom_term("sup"), atom_term("child_spec"))
        .await
        .expect("start_child ok");
    assert_eq!(result, StartChildResult::Started { child: Some(pid) });
}

/// `start_child` with `{error, already_present}` returns `AlreadyPresent`.
#[tokio::test]
async fn start_child_already_present_returns_already_present() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("already_present")]);
    let live = build_live(vec![reply]);
    let result = live
        .start_child(atom_term("sup"), atom_term("child_spec"))
        .await
        .expect("start_child already_present is a typed result, not an error");
    assert_eq!(result, StartChildResult::AlreadyPresent);
}

/// `start_child_typed` sends the complete child-spec map and decodes success.
#[tokio::test]
async fn start_child_typed_encodes_options_and_returns_started() {
    let pid = make_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let (adapter, sent) = MockAsyncAdapter::new(vec![reply]);
    let live = SupervisorClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let spec = ChildSpec::new(
        atom_term("worker"),
        ChildStart::new(
            atom("worker_mod"),
            atom("start_link"),
            vec![Term::Integer(7)],
        ),
    )
    .with_restart(Restart::Transient)
    .with_shutdown(Shutdown::Millis(250))
    .with_child_type(ChildSpecType::Worker)
    .with_modules(Modules::List(vec![atom("worker_mod")]));

    let result = live
        .start_child_typed(atom_term("sup"), &spec)
        .await
        .expect("typed start_child");
    assert_eq!(result, StartChildResult::Started { child: Some(pid) });

    let messages = sent.lock().unwrap();
    let DistMessage::RegSend { message, .. } = &messages[0] else {
        panic!("expected RegSend, got {:?}", messages[0]);
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected RPC envelope tuple");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("expected RPC request tuple");
    };
    assert_eq!(request[1], atom_term("supervisor"));
    assert_eq!(request[2], atom_term("start_child"));
    assert_eq!(
        request[3],
        proper_list(vec![atom_term("sup"), spec.encode()])
    );
}

/// `start_child_typed` retains the structured already-present result.
#[tokio::test]
async fn start_child_typed_already_present_returns_already_present() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("already_present")]);
    let live = build_live(vec![reply]);
    let spec = ChildSpec::new(
        atom_term("worker"),
        ChildStart::new(atom("worker_mod"), atom("start_link"), vec![]),
    );

    let result = live
        .start_child_typed(atom_term("sup"), &spec)
        .await
        .expect("typed already_present is a result");
    assert_eq!(result, StartChildResult::AlreadyPresent);
}

/// `start_child` with `{badrpc, nodedown}` surfaces as `BadRpc`.
#[tokio::test]
async fn start_child_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live
        .start_child(atom_term("sup"), atom_term("child_spec"))
        .await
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
#[tokio::test]
async fn get_callback_module_ok_atom_returns_atom() {
    use erly_symbols::Atom;
    let reply = atom_term("my_sup_callback");
    let live = build_live(vec![reply]);
    let result = live
        .get_callback_module(make_pid())
        .await
        .expect("get_callback_module");
    assert_eq!(result, Atom::from_utf8(b"my_sup_callback").unwrap());
}

/// `get_callback_module` with `{badrpc, nodedown}` surfaces as `BadRpc`.
#[tokio::test]
async fn get_callback_module_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.get_callback_module(make_pid()).await.unwrap_err();
    assert!(
        matches!(err, SupervisorClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

/// Compile-level proof that a `ChildInfo` this crate hands back can be
/// destructured by a consumer holding only this crate.
///
/// `ChildInfo::modules` is a public field of type `ChildModules`, so
/// matching on it means naming `ChildModules` -- which, while it was not
/// re-exported here, meant a second `erly-supervisor` dependency just to
/// read a field of a value this crate returned. Named the long way on
/// purpose: a `pub use` with nothing exercising it is how that regresses.
#[tokio::test]
async fn which_children_modules_field_is_matchable_through_this_crate_alone() {
    let pid = make_pid();
    let live = build_live(vec![single_worker_reply(pid)]);
    let children: Vec<erly_supervisor_tokio::ChildInfo> = live
        .which_children(atom_term("sup"))
        .await
        .expect("which_children");

    let modules = &children.first().expect("one child").modules;
    match modules {
        erly_supervisor_tokio::ChildModules::Static(mods) => {
            assert_eq!(mods.as_slice(), &[atom("my_mod")]);
        }
        erly_supervisor_tokio::ChildModules::Dynamic => {
            panic!("reply carried a static module list, got Dynamic")
        }
    }
}
