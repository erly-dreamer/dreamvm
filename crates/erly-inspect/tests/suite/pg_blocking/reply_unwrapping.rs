use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use erly_etf::Term;
use erly_symbols::Pid;

use erly_inspect::pg::blocking::{LeaveOutcome, PgClient, PgClientError};

fn build_live(replies: Vec<Term>) -> PgClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> PgClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `which_groups` with an empty reply returns an empty Vec.
#[test]
fn which_groups_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let groups = live.which_groups(atom("pg")).expect("which_groups");
    assert!(groups.is_empty());
}

/// `which_groups` with a non-empty group list returns all groups.
#[test]
fn which_groups_non_empty_reply_returns_groups() {
    let reply = proper_list(vec![atom_term("workers"), atom_term("managers")]);
    let mut live = build_live(vec![reply]);
    let groups = live.which_groups(atom("pg")).expect("which_groups");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], atom_term("workers"));
    assert_eq!(groups[1], atom_term("managers"));
}

/// `get_members` with an empty reply returns an empty Vec.
#[test]
fn get_members_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let pids = live
        .get_members(atom("pg"), atom_term("g"))
        .expect("get_members");
    assert!(pids.is_empty());
}

/// `get_members` with a pid-list reply returns the pids.
#[test]
fn get_members_pid_list_reply_returns_pids() {
    let pid = make_pid();
    let reply = proper_list(vec![Term::Pid(pid.clone())]);
    let mut live = build_live(vec![reply]);
    let pids = live
        .get_members(atom("pg"), atom_term("workers"))
        .expect("get_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

/// `get_local_members` with an empty reply returns an empty Vec.
#[test]
fn get_local_members_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let pids = live
        .get_local_members(atom("pg"), atom_term("g"))
        .expect("get_local_members");
    assert!(pids.is_empty());
}

/// `get_local_members` with a pid-list reply returns the pids.
#[test]
fn get_local_members_pid_list_reply_returns_pids() {
    let pid = make_pid();
    let reply = proper_list(vec![Term::Pid(pid.clone())]);
    let mut live = build_live(vec![reply]);
    let pids = live
        .get_local_members(atom("pg"), atom_term("workers"))
        .expect("get_local_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

/// `join` decodes the `ok` reply to `Ok(())`.
#[test]
fn join_ok_reply_returns_unit() {
    let mut live = build_live(vec![atom_term("ok")]);
    live.join(
        atom("pg"),
        atom_term("workers"),
        std::iter::once(make_pid()),
    )
    .expect("join");
}

/// `leave` of a member decodes `ok` to `LeaveOutcome::Left`.
#[test]
fn leave_ok_reply_returns_left() {
    let mut live = build_live(vec![atom_term("ok")]);
    let outcome = live
        .leave(atom("pg"), atom_term("workers"), [make_pid()])
        .expect("leave");
    assert_eq!(outcome, LeaveOutcome::Left);
}

/// `leave` of a non-member decodes `not_joined` to `LeaveOutcome::NotJoined`.
#[test]
fn leave_not_joined_reply_returns_not_joined() {
    let mut live = build_live(vec![atom_term("not_joined")]);
    let outcome = live
        .leave(
            atom("pg"),
            atom_term("workers"),
            std::iter::once(make_pid()),
        )
        .expect("leave");
    assert_eq!(outcome, LeaveOutcome::NotJoined);
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `which_groups` with a non-list, non-badrpc reply surfaces as `UnexpectedReply`.
#[test]
fn which_groups_non_list_reply_is_unexpected_reply() {
    // A bare integer is not a list and not a {badrpc, _} envelope.
    let reply = Term::SmallInteger(42);
    let mut live = build_live(vec![reply]);
    let err = live.which_groups(atom("pg")).unwrap_err();
    assert!(
        matches!(err, PgClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_members` with a non-pid element surfaces as `DecodeMember`.
#[test]
fn get_members_non_pid_element_is_decode_member() {
    let reply = proper_list(vec![atom_term("not_a_pid")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_members(atom("pg"), atom_term("g")).unwrap_err();
    assert!(
        matches!(err, PgClientError::DecodeMember { .. }),
        "expected DecodeMember, got {err:?}"
    );
}

/// `get_local_members` with a non-pid element surfaces as `DecodeMember`.
#[test]
fn get_local_members_non_pid_element_is_decode_member() {
    let reply = proper_list(vec![Term::SmallInteger(42)]);
    let mut live = build_live(vec![reply]);
    let err = live
        .get_local_members(atom("pg"), atom_term("g"))
        .unwrap_err();
    assert!(
        matches!(err, PgClientError::DecodeMember { .. }),
        "expected DecodeMember, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.which_groups(atom("pg")).unwrap_err();
    assert!(
        matches!(err, PgClientError::Adapter(_)),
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
    let started = std::time::Instant::now();
    let err = live.which_groups(atom("pg")).unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        matches!(
            err,
            PgClientError::RpcTimeout {
                call: "pg:which_groups"
            }
        ),
        "expected RpcTimeout for pg:which_groups, got {err:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "configured 50 ms timeout must apply, waited {elapsed:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = PgClientError::NodeDown {
        call: "pg:which_groups",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("pg:which_groups"),
        "NodeDown should display the call name: {msg}"
    );
}
