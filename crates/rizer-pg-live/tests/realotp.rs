//! Real-OTP integration tests for `rizer-pg-live`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-pg-live --test realotp -- --ignored --nocapture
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

use std::thread;
use std::time::{Duration, Instant};

use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};
use rizer_pg_live::{PgLive, default_scope};
use rizer_symbols::Atom;

/// The group atom used by the realotp test.
const TEST_GROUP: &str = "my_group";

/// Eval expression that starts the default `pg` scope and joins a
/// long-lived spawned process into `my_group`. The process blocks on
/// `receive` so it stays alive for the duration of the test.
const BOOT_EVAL: &str =
    "pg:start_link(), spawn(fun() -> pg:join(pg, my_group, self()), receive _ -> ok end end).";

fn connect_to_fixture(fixture: &OtpFixture) -> PgLive {
    let local = fixture.local_identity("pgclient");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    PgLive::connect(&local, &peer, fixture.cookie(), &opts).expect("PgLive::connect")
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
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
/// - `Err(UnexpectedReply { ... {badrpc, {EXIT, {badarg, ...}}} ... })` -- the
///   `pg` ETS table does not exist yet because `pg:start_link()` hasn't
///   returned. Treated as "not yet ready"; we retry.
///
/// Any other error variant (Adapter, RpcTimeout, NodeDown) propagates
/// immediately since it indicates an infrastructure fault, not a transient
/// race.
fn wait_for_test_group(live: &mut PgLive, budget: Duration) {
    use rizer_pg_live::PgLiveError;

    let scope = default_scope();
    let target = TEST_GROUP;
    let deadline = Instant::now() + budget;
    loop {
        match live.which_groups(scope.clone()) {
            Ok(groups) => {
                let found = groups
                    .iter()
                    .any(|g| matches!(g, Term::Atom(a) if a.as_str() == target));
                if found {
                    return;
                }
            }
            Err(PgLiveError::UnexpectedReply { .. }) => {
                // pg ETS table not created yet; retry after a short sleep.
            }
            Err(e) => panic!("wait_for_test_group: unexpected live error: {e:?}"),
        }
        if Instant::now() >= deadline {
            panic!(
                "which_groups did not contain `{target}` within {budget:?}; \
                 deadline elapsed"
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// End-to-end test: which_groups / get_members / get_local_members against
/// a real OTP node with a known group populated at boot.
#[test]
#[ignore]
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
    let group = Term::Atom(atom(TEST_GROUP));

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
    let unknown_group = Term::Atom(atom("rizer_no_such_pg_group_xyz"));
    let empty_members = live
        .get_members(scope.clone(), unknown_group.clone())
        .expect("get_members(unknown)");
    assert!(
        empty_members.is_empty(),
        "get_members for unknown group should return empty list"
    );

    let empty_local = live
        .get_local_members(scope, unknown_group)
        .expect("get_local_members(unknown)");
    assert!(
        empty_local.is_empty(),
        "get_local_members for unknown group should return empty list"
    );

    live.close();
}
