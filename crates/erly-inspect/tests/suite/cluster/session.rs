use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term};
use erly_dist::rpc::{LocalCaller, Rpc};
use erly_etf::Term;
use erly_inspect::cluster::{Session, SessionError};
use erly_symbols::{Atom, NodeName};
use std::time::Duration;

fn test_rpc() -> Rpc {
    let caller =
        LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
            .expect("nonzero literal");
    Rpc::new(caller, false)
}

// ---------------------------------------------------------------------------
// Smoke: happy-path process_list records one envelope and returns the pids
// ---------------------------------------------------------------------------

#[test]
fn process_list_happy_path_records_one_envelope() {
    let mut rpc = test_rpc();
    // erlang:processes/0 reply: an empty list of pids is the simplest
    // valid shape; the parser does not care about pid contents here.
    let reply = Term::Nil;
    let (mut adapter, sent) = MockAdapter::new(vec![reply]);
    let mut session = Session::new(&mut rpc, &mut adapter);

    let pids = session
        .process_list(Duration::from_secs(1))
        .expect("process_list");
    assert!(pids.is_empty(), "empty pid list expected");
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "exactly one RPC envelope should have been sent"
    );
}

// ---------------------------------------------------------------------------
// code_which: happy paths through the erly-code `which` delegation
// ---------------------------------------------------------------------------

/// `code:which/1` replying `non_existing` maps to `None` (module not on the
/// peer's code path). Confirms the delegation to `erly-code`'s
/// `parse_which_reply` and that exactly one envelope is sent.
#[test]
fn code_which_non_existing_returns_none() {
    let mut rpc = test_rpc();
    let reply = atom_term("non_existing");
    let (mut adapter, sent) = MockAdapter::new(vec![reply]);
    let mut session = Session::new(&mut rpc, &mut adapter);

    let loc = session
        .code_which(Atom::known("no_such_module"), Duration::from_secs(1))
        .expect("code_which");
    assert!(loc.is_none(), "non_existing maps to None");
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "exactly one RPC envelope should have been sent"
    );
}

/// `code:which/1` replying `preloaded` maps to
/// `Some(ModuleSource::Preloaded)`.
#[test]
fn code_which_preloaded_returns_some() {
    let mut rpc = test_rpc();
    let reply = atom_term("preloaded");
    let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
    let mut session = Session::new(&mut rpc, &mut adapter);

    let loc = session
        .code_which(Atom::known("erlang"), Duration::from_secs(1))
        .expect("code_which");
    assert_eq!(
        loc,
        Some(erly_inspect::cluster::code::ModuleSource::Preloaded)
    );
}

// ---------------------------------------------------------------------------
// SessionError variant coverage
// ---------------------------------------------------------------------------

/// `MockAdapter::failing()` returns `Adapter` errors on send; `drive`
/// must surface them as `SessionError::Adapter`.
#[test]
fn adapter_error_on_send_surfaces_as_adapter() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::failing();
    let mut session = Session::new(&mut rpc, &mut adapter);

    let result = session.process_list(Duration::from_secs(1));
    assert!(
        matches!(result, Err(SessionError::Adapter(_))),
        "expected SessionError::Adapter, got {result:?}"
    );
}

/// A failed initial send must also retire the correlation `Rpc::call`
/// registered: the session borrows a caller-owned `Rpc`, so a leaked
/// awaiting entry would outlive the call and let a late event or shared
/// cleanup touch stale state.
#[test]
fn adapter_error_on_send_retires_the_correlation() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::failing();
    let mut session = Session::new(&mut rpc, &mut adapter);

    let result = session.process_list(Duration::from_secs(1));
    assert!(
        matches!(result, Err(SessionError::Adapter(_))),
        "expected SessionError::Adapter, got {result:?}"
    );
    assert_eq!(
        rpc._test_pending_count(),
        0,
        "failed send must cancel the pending correlation"
    );
}

/// An empty reply queue means poll never delivers a reply; the deadline
/// fires and `drive` returns `SessionError::Timeout`.
#[test]
fn empty_reply_queue_surfaces_as_timeout() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![]);
    let mut session = Session::new(&mut rpc, &mut adapter);

    // A short timeout keeps the test fast.
    let result = session.process_list(Duration::from_millis(50));
    assert!(
        matches!(result, Err(SessionError::Timeout)),
        "expected SessionError::Timeout, got {result:?}"
    );
}

/// `{badrpc, Reason}` replies are caught before the parser runs;
/// `drive` returns `SessionError::BadRpc(Reason)`.
#[test]
fn badrpc_reply_surfaces_as_bad_rpc() {
    let mut rpc = test_rpc();
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let (mut adapter, _sent) = MockAdapter::new(vec![badrpc]);
    let mut session = Session::new(&mut rpc, &mut adapter);

    let result = session.process_list(Duration::from_secs(1));
    match result {
        Err(SessionError::BadRpc(reason)) => {
            assert!(
                matches!(reason, Term::Atom(ref a) if a.as_str() == "nodedown"),
                "expected nodedown reason atom, got {reason:?}"
            );
        }
        other => panic!("expected SessionError::BadRpc, got {other:?}"),
    }
}

/// A reply that the parser cannot decode surfaces as `BadReply` with the
/// parser's `ReplyParseError` carried verbatim.
#[test]
fn malformed_reply_surfaces_as_bad_reply() {
    let mut rpc = test_rpc();
    // process_list expects a list of pids; a bare atom fails the parser.
    let reply = atom_term("definitely_not_a_pid_list");
    let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
    let mut session = Session::new(&mut rpc, &mut adapter);

    let result = session.process_list(Duration::from_secs(1));
    assert!(
        matches!(result, Err(SessionError::BadReply { .. })),
        "expected SessionError::BadReply, got {result:?}"
    );
}

/// Channel close after send drives `rpc.poll(pending_id)` to
/// `Status::Unknown`, which `drive` surfaces as `SessionError::NodeDown`.
/// `drive_loop_routing::channel_close_after_send_surfaces_as_node_down`
/// in `tests/unit.rs` covers the same path; this duplicate keeps the
/// six-variant table in one place for the session-doc claim.
#[test]
fn channel_close_surfaces_as_node_down() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::dropping_after_send();
    let mut session = Session::new(&mut rpc, &mut adapter);

    let result = session.process_list(Duration::from_secs(1));
    assert!(
        matches!(result, Err(SessionError::NodeDown { .. })),
        "expected SessionError::NodeDown, got {result:?}"
    );
}

/// After the channel has closed and the first post-close call surfaced
/// `NodeDown`, *every* subsequent call must also surface `NodeDown` --
/// not `Adapter(_)`. Consumers matching `NodeDown` to trigger reconnect
/// logic would otherwise miss the second error: they would either
/// crash on an unhandled `Adapter` variant or treat it as a transient
/// transport blip. The fix lives in `Rpc::close_reason`, which
/// `drive_with_deadline` checks before forwarding to `adapter.send`.
#[test]
fn second_call_after_node_down_also_surfaces_as_node_down() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::dropping_after_send();
    let mut session = Session::new(&mut rpc, &mut adapter);

    let first = session.process_list(Duration::from_secs(1));
    assert!(
        matches!(first, Err(SessionError::NodeDown { .. })),
        "expected first call to surface NodeDown, got {first:?}"
    );

    let second = session.process_list(Duration::from_secs(1));
    assert!(
        matches!(second, Err(SessionError::NodeDown { .. })),
        "expected second call to also surface NodeDown, got {second:?}"
    );
}

// ---------------------------------------------------------------------------
// loaded_applications wrapper
// ---------------------------------------------------------------------------

/// `loaded_applications` shares the same parser as `which_applications`
/// but the verb itself was untested. Pin it here so a regression renaming
/// or rewiring the Session helper surfaces.
#[test]
fn loaded_applications_happy_path() {
    let mut rpc = test_rpc();
    let app = Term::Tuple(vec![
        atom_term("kernel"),
        Term::List {
            elements: "Kernel".bytes().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        },
        Term::List {
            elements: "10.0".bytes().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        },
    ]);
    let reply = Term::List {
        elements: vec![app],
        tail: Box::new(Term::Nil),
    };
    let (mut adapter, sent) = MockAdapter::new(vec![reply]);
    let mut session = Session::new(&mut rpc, &mut adapter);

    let apps = session
        .loaded_applications(Duration::from_secs(1))
        .expect("loaded_applications");
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].name.as_str(), "kernel");
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "one RPC envelope should have been sent"
    );
}
