//! Session driver tests for `erly-cluster-mutate`.
//!
//! Exercises `MutateSession` against `MockAdapter` from
//! `erly_otp_harness::mock`, verifying the (build, send, poll, parse)
//! collapse for each submodule's happy path and pinning each `SessionError`
//! variant.

use std::time::Duration;

use erly_cluster_mutate::{MutateSession, SessionError};
use erly_dist::rpc::{LocalCaller, Rpc};
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term};
use erly_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn test_rpc() -> Rpc {
    let caller = LocalCaller::try_from_raw(NodeName::parse("test@host").expect("valid"), 7)
        .expect("nonzero");
    Rpc::new(caller, false)
}

fn make_pid() -> Pid {
    Pid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 0, 0, 1)
}

fn ok_term() -> Term {
    atom_term("ok")
}

fn true_term() -> Term {
    atom_term("true")
}

fn false_term() -> Term {
    atom_term("false")
}

// ---------------------------------------------------------------------------
// app submodule: start_app smoke path
// ---------------------------------------------------------------------------

#[test]
fn start_app_happy_path() {
    let mut rpc = test_rpc();
    let (mut adapter, sent) = MockAdapter::new(vec![ok_term()]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    let result = session
        .start_app(Atom::from_utf8(b"kernel").unwrap(), Duration::from_secs(1))
        .expect("start_app should succeed");

    use erly_cluster_mutate::app::AppStartResult;
    assert_eq!(result, AppStartResult::Started);
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "exactly one RPC envelope should have been sent"
    );
}

#[test]
fn stop_app_happy_path() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![ok_term()]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    let result = session
        .stop_app(Atom::from_utf8(b"myapp").unwrap(), Duration::from_secs(1))
        .expect("stop_app");

    use erly_cluster_mutate::app::AppStopResult;
    assert_eq!(result, AppStopResult::Stopped);
}

// ---------------------------------------------------------------------------
// process submodule: exit smoke path
// ---------------------------------------------------------------------------

#[test]
fn exit_happy_path() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![true_term()]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    session
        .exit(make_pid(), atom_term("kill"), Duration::from_secs(1))
        .expect("exit should succeed");
}

// ---------------------------------------------------------------------------
// name submodule: register smoke path
// ---------------------------------------------------------------------------

#[test]
fn register_happy_path() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![true_term()]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    session
        .register(
            Atom::from_utf8(b"my_server").unwrap(),
            make_pid(),
            Duration::from_secs(1),
        )
        .expect("register should succeed");
}

// ---------------------------------------------------------------------------
// flag submodule: set_flag smoke path
// ---------------------------------------------------------------------------

#[test]
fn set_flag_happy_path() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![false_term()]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    use erly_cluster_mutate::flag::ProcessFlag;
    let prev = session
        .set_flag(ProcessFlag::TrapExit(true), Duration::from_secs(1))
        .expect("set_flag should succeed");

    assert_eq!(prev, ProcessFlag::TrapExit(false));
}

// ---------------------------------------------------------------------------
// code submodule: soft_purge smoke path
// ---------------------------------------------------------------------------

#[test]
fn soft_purge_happy_path() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![true_term()]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    use erly_cluster_mutate::code::SoftPurgeResult;
    let result = session
        .soft_purge(Atom::from_utf8(b"mymod").unwrap(), Duration::from_secs(1))
        .expect("soft_purge");

    assert_eq!(result, SoftPurgeResult::Purged);
}

// ---------------------------------------------------------------------------
// SessionError variant coverage
// ---------------------------------------------------------------------------

/// Adapter error on send surfaces as `SessionError::Adapter`.
#[test]
fn adapter_error_on_send_surfaces_as_adapter() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::failing();
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    let result = session.exit(make_pid(), atom_term("kill"), Duration::from_secs(1));
    assert!(
        matches!(result, Err(SessionError::Adapter(_))),
        "expected SessionError::Adapter, got {result:?}"
    );
}

/// Empty reply queue means poll never delivers a reply; timeout fires.
#[test]
fn empty_reply_queue_surfaces_as_timeout() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    let result = session.exit(make_pid(), atom_term("kill"), Duration::from_millis(10));
    assert!(
        matches!(result, Err(SessionError::Timeout)),
        "expected SessionError::Timeout, got {result:?}"
    );
}

/// A badrpc reply surfaces as `SessionError::BadRpc`.
#[test]
fn badrpc_reply_surfaces_as_badrpc() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![badrpc]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    let result = session.exit(make_pid(), atom_term("kill"), Duration::from_secs(1));
    assert!(
        matches!(result, Err(SessionError::BadRpc(_))),
        "expected SessionError::BadRpc, got {result:?}"
    );
}

/// A malformed reply surfaces as `SessionError::BadReply`.
#[test]
fn malformed_reply_surfaces_as_bad_reply() {
    // For `exit/2`, the only valid reply is `true`. An integer is unexpected.
    let bad = Term::Integer(42);
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::new(vec![bad]);
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    let result = session.exit(make_pid(), atom_term("kill"), Duration::from_secs(1));
    assert!(
        matches!(result, Err(SessionError::BadReply { .. })),
        "expected SessionError::BadReply, got {result:?}"
    );
}

/// NodeDown is surfaced when the adapter drops after sending.
#[test]
fn nodedown_surfaces_correctly() {
    let mut rpc = test_rpc();
    let (mut adapter, _sent) = MockAdapter::dropping_after_send();
    let mut session = MutateSession::new(&mut rpc, &mut adapter);

    let result = session.exit(make_pid(), atom_term("kill"), Duration::from_millis(500));
    assert!(
        matches!(result, Err(SessionError::NodeDown { .. })),
        "expected SessionError::NodeDown, got {result:?}"
    );
}
