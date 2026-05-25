//! Mock-adapter-driven tests for `rizer-cluster-fanout`.
//!
//! Build a `Pool<MockAdapter>` and drive `FleetSession::fan_out` to verify
//! per-target outcome routing. The closure ignores the `Session` entirely and
//! returns scripted `Result` values based on a call counter, which tests
//! `FleetSession`'s routing logic without depending on cluster verb plumbing
//! (cluster verb correctness is covered by `rizer-cluster`'s own tests).
//!
//! This design choice is documented here so reviewers understand why the
//! closures don't call session methods: the goal is `FleetSession` routing,
//! not cluster verb round-trips. `MockAdapter` does not speak the cluster
//! verb wire protocol; attempts to drive real cluster verbs against it would
//! always surface `SessionError::NodeDown` or a parse failure, not the
//! routing path we want to test.

use std::collections::VecDeque;
use std::time::Duration;

use rizer_cluster::SessionError;
use rizer_cluster_fanout::{FleetError, FleetSession};
use rizer_dist_pool_blocking::{
    ConnectError, PeerState, Pool, PoolConfig, PoolEvent, ReconnectPolicy,
};
use rizer_otp_harness::mock::{MockAdapter, mock_local_caller};
use rizer_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn node(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

fn healthy_adapter() -> MockAdapter {
    MockAdapter::new(vec![]).0
}

fn make_pool(adapters: Vec<Result<MockAdapter, ConnectError>>) -> Pool<MockAdapter> {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_rng: None,
    };
    let mut q: VecDeque<Result<MockAdapter, ConnectError>> = adapters.into_iter().collect();
    Pool::with_connector(config, move |_node| {
        q.pop_front()
            .unwrap_or(Err(ConnectError::Underlying("queue empty".to_owned())))
    })
}

/// Drive ticks until all `peers` have fired a PeerUp event, or until deadline.
fn drain_until_all_up(pool: &mut Pool<MockAdapter>, peers: &[NodeName], budget: Duration) {
    let deadline = std::time::Instant::now() + budget;
    let mut up_set: std::collections::HashSet<NodeName> = std::collections::HashSet::new();
    while std::time::Instant::now() < deadline {
        let events = pool.tick(Duration::from_millis(10));
        for e in events {
            if let PoolEvent::PeerUp { node, .. } = e {
                up_set.insert(node);
            }
        }
        if peers.iter().all(|p| up_set.contains(p)) {
            return;
        }
    }
    panic!("peers did not come Up within {:?}", budget);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// All peers succeed: verify successes bucket.
#[test]
fn fan_out_all_success() {
    let n1 = node("fanout_a@127.0.0.1");
    let n2 = node("fanout_b@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter()), Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    let result = fleet.fan_out::<_, u32>(|_s| Ok(42));

    assert_eq!(result.success_count(), 2, "expected 2 successes");
    assert_eq!(result.failure_count(), 0, "expected 0 failures");
    assert!(result.skipped.is_empty(), "expected 0 skipped");
    assert!(result.is_complete());
    assert!(result.successes.iter().all(|(_, v)| *v == 42));
}

/// One peer succeeds, one peer's closure returns a SessionError::Timeout.
/// Verify: success in one bucket, Timeout FleetError in the other.
#[test]
fn fan_out_one_timeout() {
    let n1 = node("fanout_c@127.0.0.1");
    let n2 = node("fanout_d@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter()), Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    // Peers are visited in NodeName lexicographic order (fanout_c < fanout_d).
    // First peer succeeds, second returns Timeout.
    let mut call_count = 0u32;
    let result = fleet.fan_out::<_, u32>(|_s| {
        call_count += 1;
        if call_count == 1 {
            Ok(99)
        } else {
            Err(SessionError::Timeout)
        }
    });

    assert_eq!(result.success_count(), 1);
    assert_eq!(result.failure_count(), 1);
    assert!(result.skipped.is_empty());
    assert!(!result.is_complete());

    let (_, err) = &result.failures[0];
    assert!(
        matches!(err, FleetError::Timeout),
        "expected FleetError::Timeout, got: {err:?}"
    );
}

/// One peer succeeds, one peer's closure returns SessionError::Adapter(_).
/// Verify: FleetError::Adapter in the failures bucket.
#[test]
fn fan_out_one_adapter_error() {
    use rizer_otp_harness::mock::MockError;

    let n1 = node("fanout_e@127.0.0.1");
    let n2 = node("fanout_f@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter()), Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    let mut call_count = 0u32;
    let result = fleet.fan_out::<_, u32>(|_s| {
        call_count += 1;
        if call_count == 1 {
            Ok(7)
        } else {
            Err(SessionError::Adapter(MockError("broken pipe")))
        }
    });

    assert_eq!(result.success_count(), 1);
    assert_eq!(result.failure_count(), 1);

    let (_, err) = &result.failures[0];
    match err {
        FleetError::Adapter(e) => {
            let msg = e.to_string();
            assert!(
                msg.contains("broken pipe"),
                "expected 'broken pipe' in adapter error: {msg}"
            );
        }
        other => panic!("expected FleetError::Adapter, got: {other:?}"),
    }
}

/// One peer succeeds, one returns SessionError::NodeDown.
/// Verify: NodeDown maps to FleetError::NodeDown (its own typed variant,
/// distinct from FleetError::Cluster which covers encode-side errors).
#[test]
fn fan_out_node_down_maps_to_node_down() {
    let n1 = node("fanout_g@127.0.0.1");
    let n2 = node("fanout_h@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter()), Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    let mut call_count = 0u32;
    let result = fleet.fan_out::<_, u32>(|_s| {
        call_count += 1;
        if call_count == 1 {
            Ok(11)
        } else {
            Err(SessionError::NodeDown { reason: None })
        }
    });

    assert_eq!(result.success_count(), 1);
    assert_eq!(result.failure_count(), 1);

    let (_, err) = &result.failures[0];
    assert!(
        matches!(err, FleetError::NodeDown { .. }),
        "NodeDown should map to FleetError::NodeDown, got: {err:?}"
    );
}

/// Peer that was never Up (connector always fails) is skipped, not failed.
#[test]
fn fan_out_connecting_peer_is_skipped() {
    let n_up = node("fanout_i@127.0.0.1");
    let n_down = node("fanout_j@127.0.0.1");

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_rng: None,
    };
    let n_up_clone = n_up.clone();
    let mut pool = Pool::with_connector(config, move |node| {
        if *node == n_up_clone {
            Ok(healthy_adapter())
        } else {
            Err(ConnectError::Underlying("refused".to_owned()))
        }
    });

    pool.add_peer(n_up.clone());
    pool.add_peer(n_down.clone());
    drain_until_all_up(
        &mut pool,
        std::slice::from_ref(&n_up),
        Duration::from_secs(2),
    );
    // Give n_down one tick to fail and land in Failed state.
    let _ = pool.tick(Duration::from_millis(50));

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    let result = fleet.fan_out::<_, u32>(|_s| Ok(5));

    assert_eq!(result.success_count(), 1);
    assert_eq!(result.failure_count(), 0);
    assert_eq!(
        result.skipped.len(),
        1,
        "n_down should be skipped: {:?}",
        result.skipped
    );
    assert_eq!(result.skipped[0], n_down);
    assert!(!result.is_complete());
}

/// Empty pool (no peers added) returns all-empty FleetResult.
#[test]
fn fan_out_empty_pool_all_empty() {
    let mut pool: Pool<MockAdapter> = Pool::with_connector(PoolConfig::default(), |_| {
        Err(ConnectError::Underlying("no peers".to_owned()))
    });

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    let result = fleet.fan_out::<_, u32>(|_s| Ok(0));

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 0);
    assert!(result.skipped.is_empty());
    // is_complete is true: no failures, no skipped.
    assert!(result.is_complete());
}

/// Verify that `BadRpc` SessionError maps to FleetError::BadRpc (its own
/// typed variant, preserving the Reason term).
#[test]
fn fan_out_bad_rpc_maps_to_bad_rpc() {
    let n1 = node("fanout_k@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    drain_until_all_up(&mut pool, std::slice::from_ref(&n1), Duration::from_secs(2));

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    let result = fleet.fan_out::<_, u32>(|_s| {
        Err(SessionError::BadRpc(rizer_etf::Term::Atom(
            rizer_symbols::Atom::from_utf8(b"noconnection").expect("valid atom"),
        )))
    });

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 1);
    let (_, err) = &result.failures[0];
    assert!(
        matches!(err, FleetError::BadRpc(_)),
        "BadRpc should map to FleetError::BadRpc, got: {err:?}"
    );
}

/// All peers fail (adapter error on every one): survey completes, no panics.
#[test]
fn fan_out_all_fail_survey_completes() {
    use rizer_otp_harness::mock::MockError;

    let n1 = node("fanout_l@127.0.0.1");
    let n2 = node("fanout_m@127.0.0.1");
    let n3 = node("fanout_n@127.0.0.1");

    let mut pool = make_pool(vec![
        Ok(healthy_adapter()),
        Ok(healthy_adapter()),
        Ok(healthy_adapter()),
    ]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    pool.add_peer(n3.clone());
    drain_until_all_up(
        &mut pool,
        &[n1.clone(), n2.clone(), n3.clone()],
        Duration::from_secs(2),
    );

    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);

    let result = fleet.fan_out::<_, u32>(|_s| Err(SessionError::Adapter(MockError("all busted"))));

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 3);
    assert!(result.skipped.is_empty());
    // Not complete because 3 failures.
    assert!(!result.is_complete());
    // Every failure is FleetError::Adapter.
    for (_, err) in &result.failures {
        assert!(
            matches!(err, FleetError::Adapter(_)),
            "expected Adapter: {err:?}"
        );
    }
}

/// Pool with three peers all in Failed state (connector returns error for each):
/// `whereis_anywhere` fires NoPeers, not Ok(None).
///
/// Regression test for B2: NoPeers must fire when all peers are skipped
/// (non-Up), not only when the pool has zero registered peers.
#[test]
fn whereis_anywhere_no_peers_all_skipped() {
    let n1 = node("nopeer_a@127.0.0.1");
    let n2 = node("nopeer_b@127.0.0.1");
    let n3 = node("nopeer_c@127.0.0.1");

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_rng: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |_| {
        Err(ConnectError::Underlying("refused".to_owned()))
    });
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    pool.add_peer(n3.clone());
    // Drive ticks until all peers have landed in Failed state.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let _ = pool.tick(Duration::from_millis(10));
        let peers = pool.peers();
        let all_failed = peers
            .iter()
            .all(|s| matches!(s.state, PeerState::Failed { .. }));
        if all_failed || std::time::Instant::now() >= deadline {
            break;
        }
    }
    // All three peers are Failed -> skipped in fan_out; no closure ran.
    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);
    let name = Atom::from_utf8(b"my_server").expect("valid atom");
    let result = fleet.whereis_anywhere(name, Duration::from_millis(100));
    assert!(
        matches!(result, Err(FleetError::NoPeers)),
        "expected NoPeers when all peers are skipped, got: {result:?}"
    );
}

/// Pool with three peers all in Failed state:
/// `partition_view` fires NoPeers, not Ok(PartitionView { empty }).
///
/// Regression test for B2: same condition as whereis_anywhere.
#[test]
fn partition_view_no_peers_all_skipped() {
    let n1 = node("nopeer_d@127.0.0.1");
    let n2 = node("nopeer_e@127.0.0.1");
    let n3 = node("nopeer_f@127.0.0.1");

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_rng: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |_| {
        Err(ConnectError::Underlying("refused".to_owned()))
    });
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    pool.add_peer(n3.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let _ = pool.tick(Duration::from_millis(10));
        let peers = pool.peers();
        let all_failed = peers
            .iter()
            .all(|s| matches!(s.state, PeerState::Failed { .. }));
        if all_failed || std::time::Instant::now() >= deadline {
            break;
        }
    }
    let local = mock_local_caller();
    let mut fleet = FleetSession::new(&mut pool, local);
    let result = fleet.partition_view(Duration::from_millis(100));
    assert!(
        matches!(result, Err(FleetError::NoPeers)),
        "expected NoPeers when all peers are skipped, got: {result:?}"
    );
}
