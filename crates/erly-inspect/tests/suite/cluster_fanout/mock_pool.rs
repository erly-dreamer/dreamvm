use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term, mock_local_caller};
use erly_dist::DistMessage;
use erly_dist::pool::blocking::{
    ConnectError, PeerState, Pool, PoolConfig, PoolEvent, ReconnectPolicy, SkipReason,
};
use erly_etf::{BigInt, Sign, Term};
use erly_inspect::cluster::fanout::{FleetError, FleetSession, NodeDownReason, WhereisTarget};
use erly_inspect::cluster::{ClusterError, ReplyParseError, SessionError, TermDescription};
use erly_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn node(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

/// Extract the RPC call target `(module, function)` from a `RegSend`
/// envelope (`{'$gen_call', From, {call, M, F, A, Gleader}}`).
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is tuple");
    };
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_owned(), f.as_str().to_owned())
}

fn healthy_adapter() -> MockAdapter {
    MockAdapter::new(vec![]).0
}

fn scripted_adapter(replies: Vec<Term>) -> MockAdapter {
    MockAdapter::new(replies).0
}

fn term_list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn big_uint_term(value: u64) -> Term {
    let mut digits = value.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

fn make_pool(adapters: Vec<Result<MockAdapter, ConnectError>>) -> Pool<MockAdapter> {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let q: Arc<Mutex<VecDeque<Result<MockAdapter, ConnectError>>>> =
        Arc::new(Mutex::new(adapters.into_iter().collect()));
    let local = mock_local_caller();
    Pool::with_connector(config, local, move |_node| {
        q.lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(ConnectError::message("queue empty".to_owned())))
    })
}

fn make_pool_by_node(adapters: Vec<(NodeName, MockAdapter)>) -> Pool<MockAdapter> {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let adapters = Arc::new(Mutex::new(
        adapters
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(),
    ));
    let local = mock_local_caller();
    Pool::with_connector(config, local, move |node| {
        adapters
            .lock()
            .unwrap()
            .remove(node)
            .ok_or_else(|| ConnectError::message(format!("no adapter for {node}")))
    })
}

/// Drive poll_events until all `peers` have fired a PeerUp event, or until deadline.
fn drain_until_all_up(pool: &mut Pool<MockAdapter>, peers: &[NodeName], budget: Duration) {
    let deadline = std::time::Instant::now() + budget;
    let mut up_set: std::collections::HashSet<NodeName> = std::collections::HashSet::new();
    while std::time::Instant::now() < deadline {
        let events = pool.poll_events(Duration::from_millis(10));
        for e in events {
            if let PoolEvent::PeerUp { node, .. } = e {
                up_set.insert(node);
            }
        }
        if peers.iter().all(|p| up_set.contains(p)) {
            return;
        }
    }
    panic!(
        "peers did not come Up within {:?}; still not Up: {:?}",
        budget,
        peers
            .iter()
            .filter(|p| !up_set.contains(*p))
            .collect::<Vec<_>>()
    );
}

/// Drive poll_events until `target` has landed in `Failed` state, or until
/// deadline. Makes the `SkipReason::Failed` assertion deterministic instead
/// of racing the `Connecting -> Failed` transition.
fn drain_until_failed(pool: &mut Pool<MockAdapter>, target: &NodeName, budget: Duration) {
    let deadline = std::time::Instant::now() + budget;
    while std::time::Instant::now() < deadline {
        let _ = pool.poll_events(Duration::from_millis(10));
        let failed = pool
            .peers()
            .iter()
            .any(|s| s.node == *target && matches!(s.state, PeerState::Failed { .. }));
        if failed {
            return;
        }
    }
    panic!("peer {target} did not reach Failed within {budget:?}");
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

    let mut fleet = FleetSession::new(&mut pool);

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

    let mut fleet = FleetSession::new(&mut pool);

    // Each peer's closure runs on its own worker thread, so callback start
    // order is not tied to the lexicographic dispatch order: the atomic
    // counter merely splits the two peers into one success and one timeout,
    // whichever worker starts first. The bucket-count assertions below are
    // order-independent by construction.
    let counter = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counter_c = counter.clone();
    let result = fleet.fan_out::<_, u32>(move |_s| {
        let n = counter_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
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
    use dreamvm_test_support::otp_harness::mock::MockError;

    let n1 = node("fanout_e@127.0.0.1");
    let n2 = node("fanout_f@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter()), Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let counter = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counter_c = counter.clone();
    let result = fleet.fan_out::<_, u32>(move |_s| {
        let n = counter_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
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
            // The adapter error must keep its concrete identity, not just
            // its rendered text: downcast to the exact MockError the
            // closure returned and compare its payload.
            let mock = e
                .downcast_ref::<MockError>()
                .expect("FleetError::Adapter must carry the concrete MockError");
            assert_eq!(mock.0, "broken pipe", "adapter payload: {mock:?}");
        }
        other => panic!("expected FleetError::Adapter, got: {other:?}"),
    }
}

/// One peer succeeds, one returns SessionError::NodeDown.
/// Verify: NodeDown maps to FleetError::NodeDown.
#[test]
fn fan_out_node_down_maps_to_node_down() {
    let n1 = node("fanout_g@127.0.0.1");
    let n2 = node("fanout_h@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter()), Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let counter = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counter_c = counter.clone();
    let result = fleet.fan_out::<_, u32>(move |_s| {
        let n = counter_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
            Ok(11)
        } else {
            Err(SessionError::NodeDown { reason: None })
        }
    });

    assert_eq!(result.success_count(), 1);
    assert_eq!(result.failure_count(), 1);

    let (_, err) = &result.failures[0];
    assert!(
        matches!(err, FleetError::NodeDown { reason: None },),
        "NodeDown without a close reason should map to FleetError::NodeDown \
         with reason: None, got: {err:?}"
    );
}

/// Peer that never came Up (connector always fails, so it lands in
/// `Failed`) is skipped, not failed.
#[test]
fn fan_out_failed_peer_is_skipped() {
    let n_up = node("fanout_i@127.0.0.1");
    let n_down = node("fanout_j@127.0.0.1");

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let n_up_clone = n_up.clone();
    let local = mock_local_caller();
    let mut pool = Pool::with_connector(config, local.clone(), move |node| {
        if *node == n_up_clone {
            Ok(healthy_adapter())
        } else {
            Err(ConnectError::message("refused".to_owned()))
        }
    });

    pool.add_peer(n_up.clone());
    pool.add_peer(n_down.clone());
    drain_until_all_up(
        &mut pool,
        std::slice::from_ref(&n_up),
        Duration::from_secs(2),
    );
    // Drive n_down deterministically into Failed state so the skip reason is
    // stable (not a transient Connecting).
    drain_until_failed(&mut pool, &n_down, Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.fan_out::<_, u32>(|_s| Ok(5));

    assert_eq!(result.success_count(), 1);
    assert_eq!(result.failure_count(), 0);
    assert_eq!(
        result.skipped.len(),
        1,
        "n_down should be skipped: {:?}",
        result.skipped
    );
    let (skipped_node, skip_reason) = &result.skipped[0];
    assert_eq!(skipped_node, &n_down);
    // The skip reason is preserved (not discarded): n_down's connector always
    // fails and its reconnect policy is `None`, so the pool reports
    // `SkipReason::Failed`. Carrying the reason lets a consumer tell a peer
    // still dialing in (`Connecting` / `Reconnecting`) from one that has
    // given up (`Failed` / `Removed`). Reverting to a bare `Vec<NodeName>`
    // skipped field would drop this distinction.
    assert!(
        matches!(skip_reason, SkipReason::Failed { .. }),
        "skip reason should be preserved as Failed: {skip_reason:?}"
    );
    assert!(!result.is_complete());
}

/// Empty pool (no peers added) returns all-empty FleetResult.
#[test]
fn fan_out_empty_pool_all_empty() {
    let local = mock_local_caller();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(PoolConfig::default(), local, |_| {
        Err(ConnectError::message("no peers".to_owned()))
    });

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.fan_out::<_, u32>(|_s| Ok(0));

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 0);
    assert!(result.skipped.is_empty());
    // is_complete is false: no successes, no failures, no skipped -- empty pool.
    assert!(!result.is_complete());
}

/// Verify that `BadRpc` SessionError maps to FleetError::BadRpc.
#[test]
fn fan_out_bad_rpc_maps_to_bad_rpc() {
    let n1 = node("fanout_k@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    drain_until_all_up(&mut pool, std::slice::from_ref(&n1), Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.fan_out::<_, u32>(|_s| {
        Err(SessionError::BadRpc(erly_etf::Term::Atom(
            erly_symbols::Atom::from_utf8(b"noconnection").expect("valid atom"),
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

/// Verify that `BadReply` SessionError maps to FleetError::BadReply.
#[test]
fn fan_out_bad_reply_maps_to_bad_reply() {
    let n1 = node("fanout_badreply@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    drain_until_all_up(&mut pool, std::slice::from_ref(&n1), Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.fan_out::<_, u32>(|_s| {
        Err(SessionError::BadReply {
            reason: ReplyParseError::UnexpectedShape {
                context: "mock bad reply",
                got: TermDescription::Nil,
            },
        })
    });

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 1);
    let (_, err) = &result.failures[0];
    assert!(
        matches!(err, FleetError::BadReply { .. }),
        "BadReply should map to FleetError::BadReply, got: {err:?}"
    );
}

/// Verify that `Cluster` SessionError maps to FleetError::Cluster.
#[test]
fn fan_out_cluster_error_maps_to_cluster() {
    let n1 = node("fanout_cluster@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    drain_until_all_up(&mut pool, std::slice::from_ref(&n1), Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.fan_out::<_, u32>(|_s| {
        Err(SessionError::Cluster(ClusterError::InvalidArgument {
            reason: "bad mock argument",
        }))
    });

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 1);
    let (_, err) = &result.failures[0];
    assert!(
        matches!(err, FleetError::Cluster(_)),
        "Cluster should map to FleetError::Cluster, got: {err:?}"
    );
}

/// Verify that `SessionError::NodeDown` preserves the concrete nodedown reason.
#[test]
fn fan_out_node_down_preserves_reason() {
    let n1 = node("fanout_reason@127.0.0.1");

    let mut pool = make_pool(vec![Ok(healthy_adapter())]);
    pool.add_peer(n1.clone());
    drain_until_all_up(&mut pool, std::slice::from_ref(&n1), Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.fan_out::<_, u32>(|_s| {
        Err(SessionError::NodeDown {
            reason: Some(NodeDownReason::NetTickTimeout),
        })
    });

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 1);
    let (_, err) = &result.failures[0];
    match err {
        FleetError::NodeDown {
            reason: Some(NodeDownReason::NetTickTimeout),
        } => {
            let display = err.to_string();
            assert!(
                display.contains("NetTickTimeout"),
                "display should include the reason-carrying variant: {display}"
            );
        }
        other => panic!("expected NodeDown(NetTickTimeout), got: {other:?}"),
    }
}

/// All peers fail (adapter error on every one): survey completes, no panics.
#[test]
fn fan_out_all_fail_survey_completes() {
    use dreamvm_test_support::otp_harness::mock::MockError;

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

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.fan_out::<_, u32>(|_s| Err(SessionError::Adapter(MockError("all busted"))));

    assert_eq!(result.success_count(), 0);
    assert_eq!(result.failure_count(), 3);
    assert!(result.skipped.is_empty());
    assert!(!result.is_complete());
    for (_, err) in &result.failures {
        assert!(
            matches!(err, FleetError::Adapter(_)),
            "expected Adapter: {err:?}"
        );
    }
}

/// Pool with three peers all in Failed state:
/// `whereis_anywhere` fires NoPeers, not Ok(None).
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
        jitter_seed: None,
    };
    let local = mock_local_caller();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, local.clone(), move |_| {
        Err(ConnectError::message("refused".to_owned()))
    });
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    pool.add_peer(n3.clone());
    // Drive poll_events until all peers have landed in Failed state.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let _ = pool.poll_events(Duration::from_millis(10));
        let peers = pool.peers();
        let all_failed = peers
            .iter()
            .all(|s| matches!(s.state, PeerState::Failed { .. }));
        if all_failed || std::time::Instant::now() >= deadline {
            break;
        }
    }
    // Precondition for the NoPeers assertion below: all three named peers
    // must actually be Failed (Connecting peers are equally exempt from
    // dispatch under `fan_out_wait_connecting = false`, so an unproven
    // state would let NoPeers pass without the intended setup).
    let peers = pool.peers();
    assert_eq!(peers.len(), 3);
    assert!(
        peers
            .iter()
            .all(|s| matches!(s.state, PeerState::Failed { .. })),
        "all three peers must be Failed before the fleet call, got: {peers:?}"
    );
    // All three peers are Failed -> skipped in fan_out; no closure ran.
    let _ = local;
    let mut fleet = FleetSession::new(&mut pool);
    let name = Atom::from_utf8(b"my_server").expect("valid atom");
    let result = fleet.whereis_anywhere(name, Duration::from_millis(100));
    assert!(
        matches!(result, Err(FleetError::NoPeers)),
        "expected NoPeers when all peers are skipped, got: {result:?}"
    );
}

/// `partition_view` surfaces the peers that did not answer (`unreachable`)
/// and the peers that were never dispatched to (`skipped`) instead of
/// silently dropping them and computing consensus over a partial subset.
///
/// Setup: one peer comes Up but its `nodes(connected)` cluster call fails
/// against the mock (MockAdapter does not speak the cluster wire, so the
/// verb surfaces `SessionError::NodeDown`); a second peer never connects and
/// lands in `Failed`. The Up-but-failed peer must appear in `unreachable`,
/// the never-connected peer in `skipped`. A consumer must be able to tell
/// "node did not answer" from "node sees a different cluster"; folding the
/// non-answering peer away would hide it behind an empty consensus.
#[test]
fn partition_view_surfaces_unreachable_and_skipped() {
    let n_up = node("pvsurface_a@127.0.0.1");
    let n_down = node("pvsurface_b@127.0.0.1");

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: Duration::from_millis(10),
        max_pending_events: 64,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let n_up_clone = n_up.clone();
    let local = mock_local_caller();
    let mut pool = Pool::with_connector(config, local.clone(), move |node| {
        if *node == n_up_clone {
            Ok(healthy_adapter())
        } else {
            Err(ConnectError::message("refused".to_owned()))
        }
    });

    pool.add_peer(n_up.clone());
    pool.add_peer(n_down.clone());
    drain_until_all_up(
        &mut pool,
        std::slice::from_ref(&n_up),
        Duration::from_secs(2),
    );
    // Drive n_down deterministically into Failed (skipped, not dispatched).
    drain_until_failed(&mut pool, &n_down, Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);
    let view = fleet
        .partition_view(Duration::from_millis(200))
        .expect("one peer was Up, so this is not NoPeers");

    // The Up peer was dispatched but its cluster call failed: it must be in
    // `unreachable`, NOT silently absent from the consensus computation.
    assert_eq!(
        view.unreachable.len(),
        1,
        "the Up-but-failed peer must be surfaced as unreachable: {:?}",
        view.unreachable
    );
    assert_eq!(view.unreachable[0].0, n_up);

    // The never-connected peer was skipped (never dispatched), with its
    // SkipReason preserved.
    assert_eq!(
        view.skipped.len(),
        1,
        "the never-connected peer must be surfaced as skipped: {:?}",
        view.skipped
    );
    assert_eq!(view.skipped[0].0, n_down);
    assert!(matches!(view.skipped[0].1, SkipReason::Failed { .. }));

    // No peer answered, so the consensus is empty -- but the consumer can see
    // *why* (one unreachable, one skipped) rather than reading a confident
    // empty consensus.
    assert!(view.views_by_node.is_empty());
    assert!(view.consensus_set.is_empty());
}

/// Pool with three peers all in Failed state:
/// `partition_view` fires NoPeers, not Ok(PartitionView { empty }).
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
        jitter_seed: None,
    };
    let local = mock_local_caller();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, local.clone(), move |_| {
        Err(ConnectError::message("refused".to_owned()))
    });
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    pool.add_peer(n3.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let _ = pool.poll_events(Duration::from_millis(10));
        let peers = pool.peers();
        let all_failed = peers
            .iter()
            .all(|s| matches!(s.state, PeerState::Failed { .. }));
        if all_failed || std::time::Instant::now() >= deadline {
            break;
        }
    }
    // Precondition for the NoPeers assertion below: all three named peers
    // must actually be Failed (Connecting peers are equally exempt from
    // dispatch under `fan_out_wait_connecting = false`, so an unproven
    // state would let NoPeers pass without the intended setup).
    let peers = pool.peers();
    assert_eq!(peers.len(), 3);
    assert!(
        peers
            .iter()
            .all(|s| matches!(s.state, PeerState::Failed { .. })),
        "all three peers must be Failed before the fleet call, got: {peers:?}"
    );
    let _ = local;
    let mut fleet = FleetSession::new(&mut pool);
    let result = fleet.partition_view(Duration::from_millis(100));
    assert!(
        matches!(result, Err(FleetError::NoPeers)),
        "expected NoPeers when all peers are skipped, got: {result:?}"
    );
}

/// `whereis_anywhere` returns `Ok(None)` when peers answer but none has
/// the registered name.
#[test]
fn whereis_anywhere_returns_none_when_all_peers_return_undefined() {
    let n1 = node("whereis_none_a@127.0.0.1");
    let n2 = node("whereis_none_b@127.0.0.1");

    let mut pool = make_pool(vec![
        Ok(scripted_adapter(vec![atom_term("undefined")])),
        Ok(scripted_adapter(vec![atom_term("undefined")])),
    ]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);
    let name = Atom::from_utf8(b"missing_server").expect("valid atom");

    let result = fleet.whereis_anywhere(name, Duration::from_millis(200));

    assert!(
        matches!(result, Ok(None)),
        "expected Ok(None) when every peer reports undefined, got: {result:?}"
    );
}

/// If every dispatched peer times out, `whereis_anywhere` surfaces the first
/// peer's failure instead of claiming the name is absent.
#[test]
fn whereis_anywhere_returns_timeout_when_all_peers_time_out() {
    let n1 = node("whereis_timeout_a@127.0.0.1");
    let n2 = node("whereis_timeout_b@127.0.0.1");

    let mut pool = make_pool_by_node(vec![
        (n1.clone(), healthy_adapter()),
        (n2.clone(), healthy_adapter()),
    ]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);
    let name = Atom::known("missing_server");

    let result = fleet.whereis_anywhere(name, Duration::from_millis(25));

    assert!(
        matches!(result, Err(FleetError::Timeout)),
        "expected a timeout when every dispatched peer times out, got: {result:?}"
    );
}

/// A match wins even when an earlier peer in lexicographic dispatch order
/// fails. A partial survey is sufficient for a positive lookup.
#[test]
fn whereis_anywhere_returns_match_when_another_peer_fails() {
    let failing = node("whereis_mixed_a@127.0.0.1");
    let matching = node("whereis_mixed_b@127.0.0.1");
    let target = Pid::new(Atom::known("target@127.0.0.1"), 42, 3, 7);

    let mut pool = make_pool_by_node(vec![
        (failing.clone(), healthy_adapter()),
        (
            matching.clone(),
            scripted_adapter(vec![Term::Pid(target.clone())]),
        ),
    ]);
    pool.add_peer(failing.clone());
    pool.add_peer(matching.clone());
    drain_until_all_up(
        &mut pool,
        &[failing.clone(), matching.clone()],
        Duration::from_secs(2),
    );

    let mut fleet = FleetSession::new(&mut pool);
    let name = Atom::known("present_server");

    let result = fleet.whereis_anywhere(name, Duration::from_millis(25));

    match result {
        Ok(Some((node, WhereisTarget::Pid(pid)))) => {
            assert_eq!(node, matching);
            assert_eq!(pid, target);
        }
        other => panic!("expected the matching peer's pid despite one timeout, got: {other:?}"),
    }
}

/// A negative answer does not hide another dispatched peer's failure.
#[test]
fn whereis_anywhere_returns_failure_after_partial_negative_answers() {
    let answered = node("whereis_partial_a@127.0.0.1");
    let failing = node("whereis_partial_b@127.0.0.1");

    let mut pool = make_pool_by_node(vec![
        (
            answered.clone(),
            scripted_adapter(vec![atom_term("undefined")]),
        ),
        (failing.clone(), healthy_adapter()),
    ]);
    pool.add_peer(answered.clone());
    pool.add_peer(failing.clone());
    drain_until_all_up(
        &mut pool,
        &[answered.clone(), failing.clone()],
        Duration::from_secs(2),
    );

    let mut fleet = FleetSession::new(&mut pool);
    let name = Atom::known("missing_server");

    let result = fleet.whereis_anywhere(name, Duration::from_millis(25));

    assert!(
        matches!(result, Err(FleetError::Timeout)),
        "expected the failed peer's timeout after a partial negative survey, got: {result:?}"
    );
}

/// Multiple failures are reduced by peer name rather than worker completion
/// timing, so callers receive a stable error across runs.
#[test]
fn whereis_anywhere_returns_lexicographically_first_failure() {
    let first = node("whereis_errors_a@127.0.0.1");
    let second = node("whereis_errors_b@127.0.0.1");

    let mut pool = make_pool_by_node(vec![
        (
            first.clone(),
            scripted_adapter(vec![Term::SmallInteger(123)]),
        ),
        (second.clone(), healthy_adapter()),
    ]);
    pool.add_peer(second.clone());
    pool.add_peer(first.clone());
    drain_until_all_up(
        &mut pool,
        &[first.clone(), second.clone()],
        Duration::from_secs(2),
    );

    let mut fleet = FleetSession::new(&mut pool);
    let name = Atom::known("missing_server");

    let result = fleet.whereis_anywhere(name, Duration::from_millis(25));

    let Err(FleetError::BadReply { reason }) = &result else {
        panic!("expected the lexicographically first peer's bad reply, got: {result:?}");
    };
    // Peer `..._a` scripted the malformed integer reply while peer `..._b`
    // has no scripted reply and times out; matching the reason detail confirms
    // the returned error carries `..._a`'s malformed integer reply.
    assert!(
        matches!(
            reason,
            ReplyParseError::UnexpectedShape {
                context: "whereis reply",
                got: TermDescription::Integer
            }
        ),
        "expected the malformed integer reply from the lexically first peer, got: {reason:?}"
    );
}

/// `cluster_topology` delegates to the `nodes(connected)` fleet view.
#[test]
fn cluster_topology_returns_nodes_connected_views() {
    let n1 = node("topology_a@127.0.0.1");
    let n2 = node("topology_b@127.0.0.1");
    let n3 = node("topology_c@127.0.0.1");

    // Keep each scripted adapter's send record: the view assertions below
    // are only meaningful when the recorded request actually selected the
    // connected-node route (`erlang:nodes(connected)`), which the mock's
    // reply synthesis alone cannot distinguish from `erlang:nodes/0`.
    let (adapter1, sent1) =
        MockAdapter::new(vec![term_list(vec![atom_term("topology_c@127.0.0.1")])]);
    let (adapter2, sent2) =
        MockAdapter::new(vec![term_list(vec![atom_term("topology_c@127.0.0.1")])]);
    let mut pool = make_pool(vec![Ok(adapter1), Ok(adapter2)]);
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    drain_until_all_up(&mut pool, &[n1.clone(), n2.clone()], Duration::from_secs(2));

    let mut fleet = FleetSession::new(&mut pool);

    let result = fleet.cluster_topology(Duration::from_millis(200));

    assert_eq!(result.success_count(), 2);
    assert_eq!(result.failure_count(), 0);
    assert!(result.skipped.is_empty());
    let by_node = result
        .successes
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(
        by_node.get(&n1),
        Some(&vec![n3.clone()]),
        "first scripted peer should report connected nodes"
    );
    assert_eq!(
        by_node.get(&n2),
        Some(&vec![n3]),
        "second scripted peer should report connected nodes"
    );

    // Each recorded fleet request selected `erlang:nodes(connected)`, not
    // the plain visible-nodes `erlang:nodes/0` call.
    for (name, sent) in [("topology_a", &sent1), ("topology_b", &sent2)] {
        let messages = sent.lock().unwrap();
        assert_eq!(
            messages.len(),
            1,
            "{name}: exactly one fleet request expected"
        );
        let (module, function) = extract_call_target(&messages[0]);
        assert_eq!(
            (module.as_str(), function.as_str()),
            ("erlang", "nodes"),
            "{name}: fleet topology must call erlang:nodes"
        );
        assert!(
            matches!(
                &messages[0],
                DistMessage::RegSend { message: Term::Tuple(envelope), .. }
                    if envelope.len() == 3
                        && matches!(
                            &envelope[2],
                            Term::Tuple(request) if request.len() >= 3
                                && matches!(
                                    &request[3],
                                    Term::List { elements, tail }
                                        if matches!(**tail, Term::Nil)
                                            && elements.len() == 1
                                            && matches!(&elements[0], Term::Atom(a) if a.as_str() == "connected")
                                )
                        )
            ),
            "{name}: expected the connected selector in the request args"
        );
    }
}

#[test]
fn health_fingerprints_reports_missing_memory_total() {
    let peer = node("health_missing_total@127.0.0.1");
    let mut pool = make_pool(vec![Ok(scripted_adapter(vec![
        Term::SmallInteger(12),
        Term::Nil,
    ]))]);
    pool.add_peer(peer.clone());
    drain_until_all_up(
        &mut pool,
        std::slice::from_ref(&peer),
        Duration::from_secs(2),
    );

    let result = FleetSession::new(&mut pool).health_fingerprints(Duration::from_millis(200));

    assert!(result.successes.is_empty());
    assert_eq!(result.failures.len(), 1);
    assert!(matches!(
        &result.failures[0].1,
        FleetError::BadReply {
            reason: ReplyParseError::MissingField {
                context: "memory.total in health_fingerprint",
                field: "total",
            },
        }
    ));
}

#[test]
fn health_fingerprints_reports_run_queue_integer_overflow() {
    let peer = node("health_run_queue_overflow@127.0.0.1");
    let memory = term_list(vec![Term::Tuple(vec![
        atom_term("total"),
        Term::SmallInteger(64),
    ])]);
    let mut pool = make_pool(vec![Ok(scripted_adapter(vec![
        Term::SmallInteger(12),
        memory,
        big_uint_term(u64::from(u32::MAX) + 1),
    ]))]);
    pool.add_peer(peer.clone());
    drain_until_all_up(
        &mut pool,
        std::slice::from_ref(&peer),
        Duration::from_secs(2),
    );

    let result = FleetSession::new(&mut pool).health_fingerprints(Duration::from_millis(200));

    assert!(result.successes.is_empty());
    assert_eq!(result.failures.len(), 1);
    assert!(matches!(
        &result.failures[0].1,
        FleetError::BadReply {
            reason: ReplyParseError::UnexpectedShape {
                context: "statistics(run_queue) value exceeds u32 range",
                got: TermDescription::Integer,
            },
        }
    ));
}

// ---------------------------------------------------------------------------
// ClusterCoverSession: reset inventory follows the snapshot
// ---------------------------------------------------------------------------

/// Native `survey_and_reset` resets exactly what the snapshot reported.
/// A module the snapshot skipped as NotCovered must not receive a
/// `reset_coverage` request: `code:reset_coverage/1` raises badarg for a
/// module the peer never covered, so replaying the begin inventory would
/// fail the peer and discard the snapshot.
#[cfg(feature = "cover")]
#[test]
fn cluster_survey_and_reset_skips_not_covered_modules_in_reset() {
    use erly_inspect::cover::blocking::{
        AnchorPolicy, ClusterCoverSession, CoverConfig, CoverPath, CoverageMode, ModuleFilter,
    };

    let peer = node("coverage_a@127.0.0.1");
    // begin: coverage_support -> true; loaded -> [mymod];
    // set_coverage_mode -> previous mode. The snapshot's get_coverage
    // reply is NotCovered, and no reset reply is scripted: a reset
    // request for the skipped module would have nothing to consume.
    let (adapter, sent) = MockAdapter::new(vec![
        atom_term("true"),
        term_list(vec![atom_term("mymod")]),
        atom_term("none"),
        Term::Tuple(vec![
            atom_term("badrpc"),
            Term::Tuple(vec![
                atom_term("EXIT"),
                Term::Tuple(vec![atom_term("badarg"), term_list(vec![])]),
            ]),
        ]),
    ]);
    let mut pool = make_pool(vec![Ok(adapter)]);
    pool.add_peer(peer.clone());
    drain_until_all_up(
        &mut pool,
        std::slice::from_ref(&peer),
        Duration::from_secs(2),
    );

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![Atom::known("mymod")]),
        companion_required_for_form_patch: true,
    };
    let mut session = ClusterCoverSession::begin(
        &mut pool,
        mock_local_caller(),
        config,
        Duration::from_millis(500),
    )
    .expect("begin");

    let result = session.survey_and_reset(Duration::from_millis(500));
    assert_eq!(result.success_count(), 1, "survey_and_reset: {result:?}");
    let snap = result.successes.into_iter().next().expect("one peer").1;
    assert!(
        snap.modules.is_empty(),
        "the NotCovered module is skipped, got {:?}",
        snap.modules
    );

    // The reset phase must not have issued any reset_coverage request:
    // the recorded sends are the three begin legs plus the snapshot's
    // get_coverage, nothing else.
    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        4,
        "3 begin legs + 1 get_coverage expected, got {}",
        msgs.len()
    );
    assert!(
        msgs.iter().all(|msg| {
            let (m, f) = extract_call_target(msg);
            (m.as_str(), f.as_str()) != ("code", "reset_coverage")
        }),
        "the NotCovered module must not be reset"
    );
}

/// A fleet anchored teardown dispatches `cleanup_anchor` even with a
/// caller timeout shorter than the companion's reply window: the fleet
/// session has no Drop fallback and `end` consumes the session, so
/// skipping dispatch would leave the peer instrumenting subsequent loads
/// until disconnect. A short timeout surfaces as the typed cleanup
/// outcome instead of a skipped teardown.
#[cfg(feature = "cover")]
#[test]
fn cluster_end_dispatches_anchored_cleanup_on_short_timeout() {
    use erly_inspect::cover::blocking::{
        AnchorPolicy, ClusterCoverSession, CoverConfig, CoverPath, CoverageMode, ModuleFilter,
    };

    let peer = node("coverage_b@127.0.0.1");
    let anchor_pid = Pid::new(
        Atom::from_utf8(b"coverage_b@127.0.0.1").expect("valid atom"),
        1,
        0,
        1,
    );
    let (adapter, sent) = MockAdapter::new(vec![
        // begin: coverage_support; loaded; system_info; version (loaded);
        // install_anchor; set_coverage_mode; update_anchor.
        atom_term("true"),
        term_list(vec![atom_term("mymod")]),
        term_list(vec![Term::SmallInteger(b'2'), Term::SmallInteger(b'7')]),
        Term::SmallInteger(7),
        Term::Tuple(vec![atom_term("ok"), Term::Pid(anchor_pid)]),
        atom_term("none"),
        atom_term("ok"),
        // end: final get_coverage, then the anchored cleanup.
        term_list(vec![]),
        atom_term("ok"),
    ]);
    let mut pool = make_pool(vec![Ok(adapter)]);
    pool.add_peer(peer.clone());
    drain_until_all_up(
        &mut pool,
        std::slice::from_ref(&peer),
        Duration::from_secs(2),
    );

    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![Atom::known("mymod")]),
        companion_required_for_form_patch: true,
    };
    let session = ClusterCoverSession::begin(
        &mut pool,
        mock_local_caller(),
        config,
        Duration::from_millis(500),
    )
    .expect("begin");

    // Far below the companion's action-scaled cleanup window: the fleet
    // teardown must still dispatch.
    let result = session.end(Duration::from_millis(200));
    assert_eq!(result.success_count(), 1, "end: {result:?}");

    let msgs = sent.lock().unwrap();
    let (m, f) = extract_call_target(msgs.last().expect("RPCs recorded"));
    assert_eq!(
        (m.as_str(), f.as_str()),
        ("erly_companion", "cleanup_anchor"),
        "the anchored fleet teardown must dispatch cleanup; got {msgs:?}"
    );
}
