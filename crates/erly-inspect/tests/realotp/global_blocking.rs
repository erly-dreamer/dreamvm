use std::time::Duration;

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, PollStep, SentinelStep, poll_until,
};
use erly_etf::Term;
use erly_inspect::global::blocking::{GlobalClient, GlobalClientError, LockId, LockRetries};
use erly_symbols::Atom;

/// The name atom used by the realotp test.
const TEST_NAME: &str = "my_global_name";

/// Eval expression that spawns a long-lived process and globally registers
/// it under `my_global_name`. The process blocks on `receive` so it stays
/// alive for the duration of the test.
///
/// The `global` module is always running (part of kernel); no start needed.
const BOOT_EVAL: &str =
    "Pid = spawn(fun() -> receive _ -> ok end end), global:register_name(my_global_name, Pid).";

/// `true` when `reason` matches `{'EXIT', {badarg, _}}`, the inner shape
/// OTP produces for the boot race this fixture retries: `global:registered_names/0`
/// reads the `global_names` ETS table (`global.erl:530-535`) and raises
/// `badarg` before the global name server creates it, and `rex` wraps the
/// exit as `{badrpc, {'EXIT', {badarg, _}}}` (`rpc.erl::rpcify_exception/1`).
fn is_missing_global_table_exit(reason: &Term) -> bool {
    let Term::Tuple(outer) = reason else {
        return false;
    };
    if outer.len() != 2 {
        return false;
    }
    let Term::Atom(tag) = &outer[0] else {
        return false;
    };
    if tag.as_str() != "EXIT" {
        return false;
    }
    let Term::Tuple(inner) = &outer[1] else {
        return false;
    };
    inner.len() == 2 && matches!(&inner[0], Term::Atom(a) if a.as_str() == "badarg")
}

fn connect_to_fixture(fixture: &OtpFixture) -> GlobalClient {
    fixture
        .connect_live_with_retry(
            "globalclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| GlobalClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.registered_names() {
                Ok(_) => SentinelStep::Ready,
                Err(GlobalClientError::NodeDown { .. })
                | Err(GlobalClientError::RpcTimeout { .. }) => SentinelStep::Transient,
                // Only the identified missing-table boot error retries;
                // any other badrpc reason (undef, system_limit, ...) is
                // terminal and must surface.
                Err(GlobalClientError::BadRpc { reason, .. })
                    if is_missing_global_table_exit(&reason) =>
                {
                    SentinelStep::Transient
                }
                Err(e) => SentinelStep::Fatal(format!("registered_names sentinel: {e:?}")),
            },
        )
        .expect("warmed GlobalClient within 10s")
}

/// Poll `registered_names` until `my_global_name` appears, or until the
/// deadline elapses.
///
/// There is a race between the dist port being open (what EPMD registration
/// signals) and the `-eval` expression completing `global:register_name`.
/// Two failure shapes can appear during the window:
///
/// - `Ok(vec![])` -- global module running but the spawned process hasn't
///   registered yet.
/// - `Err(BadRpc { {'EXIT', {badarg, _}}, .. })` -- `global:registered_names/0`
///   reads the `global_names` ETS table (`global.erl:530-535`); before the
///   global name server has created it the call raises and `rex` wraps the
///   exit as `{badrpc, _}`. This one identified shape is treated as "not
///   yet ready" and retried.
///
/// Any other error variant (Adapter, RpcTimeout, NodeDown, UnexpectedReply,
/// or a BadRpc with any other reason) propagates immediately:
/// infrastructure faults, or semantic replies no amount of retrying will
/// fix.
fn wait_for_test_name(live: &mut GlobalClient, budget: Duration) {
    let target = TEST_NAME;
    poll_until(
        || match live.registered_names() {
            Ok(names) => {
                if names
                    .iter()
                    .any(|n| matches!(n, Term::Atom(a) if a.as_str() == target))
                {
                    PollStep::Found(())
                } else {
                    PollStep::NotYet
                }
            }
            Err(GlobalClientError::BadRpc { reason, .. })
                if is_missing_global_table_exit(&reason) =>
            {
                PollStep::NotYet
            }
            Err(e) => PollStep::Fatal(format!("unexpected live error: {e:?}")),
        },
        budget,
    )
    .unwrap_or_else(|msg| panic!("wait_for_test_name `{target}`: {msg}"));
}

/// End-to-end test: `registered_names` / `whereis_name` against a real OTP
/// node with a known globally-registered name populated at boot.
#[test]
fn global_live_against_real_otp() {
    let spec = OtpNodeSpec::new("globaltest").eval(BOOT_EVAL);
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // Wait for the boot eval to finish registering the name globally.
    wait_for_test_name(&mut live, Duration::from_secs(5));

    let name_term = Term::Atom(Atom::known(TEST_NAME));
    let unknown_name = Term::Atom(Atom::known("erly_no_such_global_name_xyz"));

    // -- whereis_name(my_global_name) -> Some(pid) --
    let pid = live
        .whereis_name(name_term.clone())
        .expect("whereis_name(my_global_name)");
    eprintln!("whereis_name(my_global_name): {pid:?}");
    assert!(
        pid.is_some(),
        "whereis_name should return Some(pid) for `{TEST_NAME}`; got None"
    );

    // -- registered_names() -> contains my_global_name --
    let names = live.registered_names().expect("registered_names");
    eprintln!("registered_names: {names:?}");
    assert!(
        names
            .iter()
            .any(|n| matches!(n, Term::Atom(a) if a.as_str() == TEST_NAME)),
        "registered_names should contain `{TEST_NAME}`; got {names:?}"
    );

    // -- whereis_name(erly_no_such_global_name_xyz) -> None --
    let none_result = live
        .whereis_name(unknown_name)
        .expect("whereis_name(unknown)");
    eprintln!("whereis_name(unknown): {none_result:?}");
    assert!(
        none_result.is_none(),
        "whereis_name for unknown name should return None"
    );

    // Synchronizing against the peer's known nodes and an explicit empty
    // subset both complete successfully. The private state record returned
    // by info/0 remains opaque, but real OTP confirms it is transported.
    live.sync().expect("sync");
    live.sync_nodes(vec![]).expect("sync_nodes(empty)");
    let info = live.info().expect("info");
    assert!(
        matches!(info, Term::Tuple(_)),
        "global:info/0 should return OTP's state record; got {info:?}"
    );

    // -- mutation round-trip: register_name/unregister_name/
    //    re_register_name/set_lock/del_lock --
    //
    // Reuses the already-registered `pid` (the boot-eval process
    // globally registered under `my_global_name`). `register_name`
    // rejects a (Name, Pid) pair whenever `Pid` already holds a
    // different global name (`check_dupname`, `global.erl` lines
    // 468-480) unless the `global_multi_name_action` kernel env var is
    // `allow`; freeing the pid's only existing name first (via
    // `unregister_name`) lets the `yes` path exercise for real rather
    // than deterministically hitting `no`.
    let live_pid = pid.expect("whereis_name(my_global_name) returned Some above");
    let mutation_name = Term::Atom(Atom::known("erly_global_mutation_test_name"));

    // Free the pid's only existing global name.
    live.unregister_name(name_term.clone())
        .expect("unregister_name(my_global_name)");
    let freed = live
        .whereis_name(name_term.clone())
        .expect("whereis_name(my_global_name) after unregister");
    assert!(
        freed.is_none(),
        "whereis_name should return None right after unregister_name"
    );

    // register_name: fresh name, pid holds no other names -> yes (true).
    let registered = live
        .register_name(mutation_name.clone(), live_pid.clone())
        .expect("register_name(mutation_name)");
    assert!(
        registered,
        "register_name should return true (yes) for a fresh name/pid pair"
    );
    let looked_up = live
        .whereis_name(mutation_name.clone())
        .expect("whereis_name(mutation_name)");
    assert_eq!(
        looked_up,
        Some(live_pid.clone()),
        "whereis_name should return the just-registered pid"
    );

    // register_name: name already registered to this pid -> no (false).
    let re_registered = live
        .register_name(mutation_name.clone(), live_pid.clone())
        .expect("register_name(mutation_name) again");
    assert!(
        !re_registered,
        "register_name should return false (no) when the name is already taken"
    );

    // re_register_name: always yes, re-affirms the same mapping.
    live.re_register_name(mutation_name.clone(), live_pid.clone())
        .expect("re_register_name(mutation_name)");
    let still_there = live
        .whereis_name(mutation_name.clone())
        .expect("whereis_name(mutation_name) after re_register_name");
    assert_eq!(
        still_there,
        Some(live_pid.clone()),
        "re_register_name should keep the same pid registered"
    );

    // unregister_name: removes the mutation-test name.
    live.unregister_name(mutation_name.clone())
        .expect("unregister_name(mutation_name)");
    let gone = live
        .whereis_name(mutation_name)
        .expect("whereis_name(mutation_name) after unregister_name");
    assert!(
        gone.is_none(),
        "whereis_name should return None after unregister_name"
    );

    // set_lock / del_lock: an uncontested lock is acquired immediately
    // (true). The del_lock `true` reply acknowledges call completion on
    // the same peer owner that acquired the lock -- it does not
    // establish anything about a lock held by a different holder (OTP
    // replies true unconditionally and removes only the calling worker's
    // participation).
    let lock_id = LockId::new(
        Term::Atom(Atom::known("erly_global_realotp_lock")),
        Term::Pid(live_pid.clone()),
    );
    let acquired = live.set_lock(lock_id.clone()).expect("set_lock");
    assert!(
        acquired,
        "set_lock on an uncontested resource should return true immediately"
    );
    live.del_lock(lock_id).expect("del_lock");

    let peer_node = live.peer().name.clone();
    let bounded_lock_id = LockId::new(
        Term::Atom(Atom::known("erly_global_realotp_bounded_lock")),
        Term::Pid(live_pid),
    );
    let acquired = live
        .set_lock_retries(
            bounded_lock_id.clone(),
            vec![peer_node.clone()],
            LockRetries::Finite(0),
        )
        .expect("set_lock_retries(Finite(0))");
    assert!(
        acquired,
        "zero-retry acquisition should succeed for an uncontested resource"
    );
    live.del_lock_nodes(bounded_lock_id, vec![peer_node])
        .expect("del_lock_nodes(bounded_lock_id)");

    live.close();
}
