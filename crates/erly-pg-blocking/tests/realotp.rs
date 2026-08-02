//! Real-OTP integration tests for `erly-pg-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-pg-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `which_groups(default_scope())` -> contains `my_group`.
//! - `get_members(default_scope(), my_group)` -> returns 1+ pids.
//! - `get_local_members(default_scope(), my_group)` -> returns the same
//!   shape (the spawned process is on the peer node, which is the node
//!   we are querying, so "local" from its perspective = all of them).
//!
//! The ephemeral node is started with an `-eval` expression that:
//! 1. Calls `pg:start_link()` to start the default `pg` scope.
//! 2. Spawns a long-lived process that joins itself into `my_group` and
//!    blocks forever on `receive`. This keeps the pid alive for the
//!    duration of the test; the pg scope removes it automatically on
//!    process exit.

use std::time::Duration;

use erly_etf::Term;
use erly_otp_harness::{OtpFixture, OtpNodeSpec, PollStep, SentinelStep, poll_until};
use erly_pg::default_scope;
use erly_pg_blocking::{LeaveOutcome, PgClient, PgClientError};
use erly_symbols::Atom;

/// The group atom used by the realotp test.
const TEST_GROUP: &str = "my_group";

/// Eval expression that starts the default `pg` scope and joins a
/// long-lived spawned process into `my_group`. The process blocks on
/// `receive` so it stays alive for the duration of the test.
const BOOT_EVAL: &str =
    "pg:start_link(), spawn(fun() -> pg:join(pg, my_group, self()), receive _ -> ok end end).";

/// Returns `true` when a `BadRpc` reason has the shape
/// `{'EXIT', {badarg, _}}`, which is what OTP's `pg:which_groups/1`
/// produces when the ETS table for the scope doesn't exist yet
/// (`pg.erl` lines 411-413 call `ets:match` with no `try`/`catch`).
fn is_ets_badarg(reason: &Term) -> bool {
    // {'EXIT', {badarg, _stacktrace}}
    if let Term::Tuple(outer) = reason
        && outer.len() == 2
        && let Term::Atom(tag) = &outer[0]
        && tag.as_str() == "EXIT"
        && let Term::Tuple(inner) = &outer[1]
        && let Some(Term::Atom(a)) = inner.first()
    {
        return a.as_str() == "badarg";
    }
    false
}

fn connect_to_fixture(fixture: &OtpFixture) -> PgClient {
    fixture
        .connect_live_with_retry(
            "pgclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| PgClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.which_groups(default_scope()) {
                Ok(_) => SentinelStep::Ready,
                Err(PgClientError::NodeDown { .. }) | Err(PgClientError::RpcTimeout { .. }) => {
                    SentinelStep::Transient
                }
                Err(PgClientError::BadRpc { reason, .. }) if is_ets_badarg(&reason) => {
                    SentinelStep::Transient
                }
                Err(e) => SentinelStep::Fatal(format!("which_groups sentinel: {e:?}")),
            },
        )
        .expect("warmed PgClient within 10s")
}

/// Poll `which_groups` until `my_group` appears, or until the deadline
/// elapses.
///
/// There is a race between the dist port being open (what EPMD registration
/// signals) and the `-eval` expression completing `pg:start_link()` + the
/// `spawn/1` that joins `my_group`. Two failure shapes can appear during the
/// window:
///
/// - `Ok(vec![])` -- pg is running but the spawned process hasn't joined yet.
/// - `Err(BadRpc { reason: {'EXIT', {badarg, ...}} })` -- the `pg` ETS table
///   does not exist yet because `pg:start_link()` hasn't returned. Treated as
///   "not yet ready"; we retry.
///
/// Any other error variant (Adapter, RpcTimeout, NodeDown) propagates
/// immediately since it indicates an infrastructure fault, not a
/// transient race.
fn wait_for_test_group(live: &mut PgClient, budget: Duration) {
    use erly_pg_blocking::PgClientError;

    let scope = default_scope();
    let target = TEST_GROUP;
    poll_until(
        || match live.which_groups(scope.clone()) {
            Ok(groups) => {
                if groups
                    .iter()
                    .any(|g| matches!(g, Term::Atom(a) if a.as_str() == target))
                {
                    PollStep::Found(())
                } else {
                    PollStep::NotYet
                }
            }
            Err(PgClientError::BadRpc { reason, .. }) if is_ets_badarg(&reason) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("unexpected live error: {e:?}")),
        },
        budget,
    )
    .unwrap_or_else(|msg| panic!("wait_for_test_group `{target}`: {msg}"));
}

/// End-to-end test: which_groups / get_members / get_local_members against
/// a real OTP node with a known group populated at boot.
#[test]
fn pg_live_against_real_otp() {
    let spec = OtpNodeSpec::new("pgtest").eval(BOOT_EVAL);
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // Wait for the boot eval to finish joining the group.
    wait_for_test_group(&mut live, Duration::from_secs(5));

    let scope = default_scope();
    let group = Term::Atom(Atom::known(TEST_GROUP));

    // -- which_groups(default_scope()) -> contains my_group --
    let groups = live.which_groups(scope.clone()).expect("which_groups");
    eprintln!("which_groups: {groups:?}");
    assert!(
        groups
            .iter()
            .any(|g| matches!(g, Term::Atom(a) if a.as_str() == TEST_GROUP)),
        "which_groups should contain `{TEST_GROUP}`; got {groups:?}"
    );

    // -- get_members(default_scope(), my_group) -> 1+ pids --
    let members = live
        .get_members(scope.clone(), group.clone())
        .expect("get_members");
    eprintln!("get_members: {} pid(s)", members.len());
    assert!(
        !members.is_empty(),
        "get_members should return at least one pid for `{TEST_GROUP}`"
    );

    // -- get_local_members(default_scope(), my_group) -> same shape --
    // The spawned process is local to the peer node; from the peer's
    // perspective, "local" members == all members of this single-node
    // group.
    let local_members = live
        .get_local_members(scope.clone(), group.clone())
        .expect("get_local_members");
    eprintln!("get_local_members: {} pid(s)", local_members.len());
    assert!(
        !local_members.is_empty(),
        "get_local_members should return at least one pid for `{TEST_GROUP}`"
    );

    // -- unknown group -> Ok(vec![]) --
    let unknown_group = Term::Atom(Atom::known("erly_no_such_pg_group_xyz"));
    let empty_members = live
        .get_members(scope.clone(), unknown_group.clone())
        .expect("get_members(unknown)");
    assert!(
        empty_members.is_empty(),
        "get_members for unknown group should return empty list"
    );

    let empty_local = live
        .get_local_members(scope.clone(), unknown_group)
        .expect("get_local_members(unknown)");
    assert!(
        empty_local.is_empty(),
        "get_local_members for unknown group should return empty list"
    );

    // -- mutation round-trip: join a peer-local pid into a fresh group,
    //    observe it via get_members, then leave (Left, then NotJoined) --
    //
    // `join`/`leave` require pids local to the pg node. We reuse an existing
    // member pid of `my_group`, which was spawned on the peer node and is
    // therefore local to it.
    let peer_pid = members[0].clone();
    let mutation_group = Term::Atom(Atom::known("erly_pg_mutation_group"));

    live.join(
        scope.clone(),
        mutation_group.clone(),
        vec![peer_pid.clone()],
    )
    .expect("join");
    let joined = live
        .get_members(scope.clone(), mutation_group.clone())
        .expect("get_members(after join)");
    assert!(
        joined.contains(&peer_pid),
        "joined pid should appear in get_members; got {joined:?}"
    );

    let left = live
        .leave(
            scope.clone(),
            mutation_group.clone(),
            vec![peer_pid.clone()],
        )
        .expect("leave (present)");
    assert_eq!(left, LeaveOutcome::Left, "leaving a member returns Left");

    let left_again = live
        .leave(scope, mutation_group, vec![peer_pid])
        .expect("leave (absent)");
    assert_eq!(
        left_again,
        LeaveOutcome::NotJoined,
        "leaving an already-absent pid returns NotJoined"
    );

    live.close();
}
