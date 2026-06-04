//! Real-OTP integration tests for `erly-cluster-fanout`.
//!
//! Tests self-skip when `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-cluster-fanout --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). All tests self-skip gracefully via `OtpFixture::start`
//! returning `None` when either binary is absent.
//!
//! # Serialisation note
//!
//! Each test spins up three OTP nodes. Running five tests concurrently (the
//! default) means 15 live OTP nodes simultaneously, which saturates the
//! machine and causes intermittent Timeout failures under workspace-parallel
//! test load. `TEST_SERIAL_LOCK` serialises tests within this binary so at
//! most one three-node test runs at a time. Port isolation (each OtpFixture
//! uses its own epmd port) prevents cross-test conflicts independently of
//! this ordering constraint.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Serialise tests in this binary: at most one three-node test runs at a time.
static TEST_SERIAL_LOCK: Mutex<()> = Mutex::new(());

use erly_cluster_fanout::FleetSession;
use erly_dist_pool_blocking::{ConnectError, Pool, PoolConfig, PoolEvent, ReconnectPolicy};
use erly_erldist_blocking::{DFlags, DistConnection, HandshakeIdentity, HandshakeRole};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use erly_rpc::LocalCaller;
use erly_symbols::NodeName;

// Per-RPC deadline and the multiplier feeding warmup / survey budgets.
//
// 60s rather than the 15s baseline used by lighter realotp suites because
// cluster-fanout's tests spin up THREE `OtpFixture` BEAMs per test and run
// fan-out surveys under workspace-parallel preflight load (4800+ tests
// share the host). Under that pressure a single BEAM peer can be
// CPU-starved long enough that a per-RPC deadline trips even though the
// peer is alive. Empirically: 15s flapped ~50% of preflight runs; 30s
// reduced to ~20%; 60s has held clean across runs. The value is a
// per-RPC ceiling -- happy-path tests still finish in ~6-10s; the budget
// only opens up under measurable stress.
const TIMEOUT: Duration = Duration::from_secs(60);
const SHORT_TICK: Duration = Duration::from_millis(50);

// ---------------------------------------------------------------------------
// Connector factory
// ---------------------------------------------------------------------------

struct PeerConnectInfo {
    peer: NodeName,
    cookie: String,
    opts: erly_erldist_blocking::ConnectOptions,
    identity_short: String,
}

impl PeerConnectInfo {
    fn from_fixture(fixture: &OtpFixture, local_short: &str) -> Self {
        Self {
            peer: fixture.peer_node_name(),
            cookie: fixture.cookie().to_owned(),
            opts: fixture.connect_options(),
            identity_short: local_short.to_owned(),
        }
    }

    fn connect(&self) -> Result<DistConnection, ConnectError> {
        let local_node = NodeName::parse(&format!("{}@127.0.0.1", self.identity_short)).unwrap();
        let identity =
            HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
        erly_erldist_blocking::connect(&identity, &self.peer, &self.cookie, &self.opts)
            .map_err(|e| ConnectError::Underlying(e.to_string()))
    }
}

fn make_connector_3(
    fixture1: &OtpFixture,
    fixture2: &OtpFixture,
    fixture3: &OtpFixture,
    local_short: &str,
) -> impl Fn(&NodeName) -> Result<DistConnection, ConnectError> + Send + Sync + 'static {
    let info1 = PeerConnectInfo::from_fixture(fixture1, local_short);
    let info2 = PeerConnectInfo::from_fixture(fixture2, local_short);
    let info3 = PeerConnectInfo::from_fixture(fixture3, local_short);

    move |node: &NodeName| {
        if *node == info1.peer {
            info1.connect()
        } else if *node == info2.peer {
            info2.connect()
        } else if *node == info3.peer {
            info3.connect()
        } else {
            Err(ConnectError::Underlying(format!("unknown peer: {node}")))
        }
    }
}

fn drain_until_peers_up(
    pool: &mut Pool<DistConnection>,
    peers: &[NodeName],
    deadline: Instant,
) -> Vec<PoolEvent> {
    let mut all: Vec<PoolEvent> = Vec::new();
    while Instant::now() < deadline {
        let events = pool.poll_events(SHORT_TICK);
        all.extend(events);
        let up_count = all
            .iter()
            .filter(|e| {
                if let PoolEvent::PeerUp { node, .. } = e {
                    peers.contains(node)
                } else {
                    false
                }
            })
            .count();
        if up_count >= peers.len() {
            return all;
        }
    }
    all
}

fn local_caller(local_short: &str) -> LocalCaller {
    let node = NodeName::parse(&format!("{local_short}@127.0.0.1")).unwrap();
    LocalCaller::try_from_raw(node, 1).expect("nonzero literal")
}

/// Warm up the fleet by retrying process_count until `expected_successes`
/// peers respond without NodeDown. Mitigates the fresh-connection NodeDown
/// race: the first RPC on a brand-new dist connection can return
/// `Status::Unknown` before the channel is fully alive. Retry up to
/// `max_attempts` times with a short sleep between attempts.
fn warmup_fleet(
    pool: &mut Pool<DistConnection>,
    peers: &[NodeName],
    lc: LocalCaller,
    expected_successes: usize,
    max_attempts: u32,
) {
    let total_budget = TIMEOUT * max_attempts;
    let deadline = Instant::now() + total_budget;

    for _attempt in 0..max_attempts {
        if Instant::now() >= deadline {
            return;
        }

        // Drain the pool so it can process any pending PeerDown events and
        // re-arm connections that fell out of Up due to net_ticktime.
        let events = pool.poll_events(SHORT_TICK);
        for e in events {
            // If a peer dropped, re-arm it so the pool will reconnect.
            if let PoolEvent::PeerDown { node, .. } = e
                && peers.contains(&node)
            {
                pool.add_peer(node);
            }
        }

        // Wait for the re-armed peers to come back Up before trying the RPC.
        let reconnect_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < reconnect_deadline {
            let evs = pool.poll_events(SHORT_TICK);
            let _ = evs; // drain events // let the pool process events.
            if pool.healthy_count() >= expected_successes {
                break;
            }
        }

        if pool.healthy_count() >= expected_successes {
            let mut fleet = FleetSession::new(pool, lc.clone());
            let r = fleet.process_count(TIMEOUT);
            if r.success_count() >= expected_successes {
                return;
            }
        }

        // Brief pause before next attempt.
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Run a fleet survey operation repeatedly until `expected` peers respond, or
/// the deadline elapses. Re-arms any peer that drops between attempts. Returns
/// the last `FleetResult`; the caller asserts on its shape.
///
/// Workspace-parallel stress can starve a fixture node long enough for the
/// adapter to declare it `peer not responding` between warmup and survey;
/// retrying with re-arm keeps the test deterministic.
fn survey_until_n_successes<T, F>(
    pool: &mut Pool<DistConnection>,
    peers: &[NodeName],
    lc: LocalCaller,
    expected: usize,
    deadline: Instant,
    mut op: F,
) -> erly_cluster_fanout::FleetResult<T>
where
    F: FnMut(&mut FleetSession<'_, DistConnection>) -> erly_cluster_fanout::FleetResult<T>,
{
    erly_otp_harness::retry_until_threshold(
        deadline,
        Duration::from_millis(300),
        || {
            // Re-arm any dropped peers and drain a tick so the pool can pick them up.
            for n in peers {
                pool.add_peer(n.clone());
            }
            let _ = pool.poll_events(SHORT_TICK);

            // Wait for healthy_count >= expected before running the survey, but cap
            // the inner wait so we don't burn the whole budget on a permanently-dead peer.
            let inner_deadline = (Instant::now() + Duration::from_secs(5)).min(deadline);
            while Instant::now() < inner_deadline && pool.healthy_count() < expected {
                let _ = pool.poll_events(SHORT_TICK);
            }

            let mut fleet = FleetSession::new(pool, lc.clone());
            op(&mut fleet)
        },
        |r| r.success_count() >= expected,
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// process_count returns three successes; values are non-zero and within
/// an order of magnitude of each other.
#[test]
fn process_count_three_nodes() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("fanout_pc1")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("fanout_pc2")) {
        Some(f) => f,
        None => return,
    };
    let f3 = match OtpFixture::start(&OtpNodeSpec::new("fanout_pc3")) {
        Some(f) => f,
        None => return,
    };

    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();
    let peer3 = f3.peer_node_name();

    let connector = make_connector_3(&f1, &f2, &f3, "fanout_pc_client");
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(1),
            max_attempts: None,
        },
        tick_interval: SHORT_TICK,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let lc = local_caller("fanout_pc_client");
    let mut pool = Pool::with_connector(config, lc.clone(), connector);
    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());
    pool.add_peer(peer3.clone());

    let deadline = Instant::now() + TIMEOUT;
    let events = drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );
    let up_count = events
        .iter()
        .filter(|e| matches!(e, PoolEvent::PeerUp { .. }))
        .count();
    assert!(up_count >= 3, "expected 3 PeerUp events, got: {up_count}");

    // Warm up to clear fresh-connection NodeDown race and net_ticktime flaps.
    warmup_fleet(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc.clone(),
        3,
        5,
    );
    // Retry the survey under a deadline: workspace-parallel stress can silence a
    // peer between warmup and the first survey attempt.
    let survey_deadline = Instant::now() + TIMEOUT * 3;
    let result = survey_until_n_successes(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc,
        3,
        survey_deadline,
        |fleet| fleet.process_count(TIMEOUT),
    );

    assert_eq!(
        result.success_count(),
        3,
        "expected 3 successes after retry budget: failures={:?} skipped={:?}",
        result.failures,
        result.skipped,
    );
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());

    // Each value should be non-zero.
    for (node, count) in &result.successes {
        assert!(
            *count > 0,
            "process_count for {node} should be > 0, got {count}"
        );
    }

    // Values within an order of magnitude of each other (sanity check).
    let counts: Vec<u64> = result.successes.iter().map(|(_, c)| *c).collect();
    let max = counts.iter().copied().max().unwrap();
    let min = counts.iter().copied().min().unwrap();
    assert!(
        max <= min * 10,
        "process counts differ by more than an order of magnitude: min={min} max={max}"
    );
}

/// Killing one node mid-survey: re-run process_count expecting 1 failure (or
/// skipped) + 2 successes. Document which bucket via assertion.
#[test]
fn one_node_down_mid_survey() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("fanout_down1")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("fanout_down2")) {
        Some(f) => f,
        None => return,
    };
    let f3 = match OtpFixture::start(&OtpNodeSpec::new("fanout_down3")) {
        Some(f) => f,
        None => return,
    };

    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();
    let peer3 = f3.peer_node_name();

    let connector = make_connector_3(&f1, &f2, &f3, "fanout_down_client");
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(1),
            max_attempts: None,
        },
        tick_interval: SHORT_TICK,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let lc = local_caller("fanout_down_client");
    let mut pool = Pool::with_connector(config, lc.clone(), connector);
    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());
    pool.add_peer(peer3.clone());

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    // Warm up to clear fresh-connection NodeDown race and net_ticktime flaps.
    warmup_fleet(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc.clone(),
        3,
        5,
    );

    // Confirm initial 3-peer survey works, retrying under a deadline so
    // workspace-parallel stress (which can silence a peer between warmup and
    // survey) doesn't cause a spurious failure.
    let pre_deadline = Instant::now() + TIMEOUT * 3;
    let r = survey_until_n_successes(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc.clone(),
        3,
        pre_deadline,
        |fleet| fleet.process_count(TIMEOUT),
    );
    assert_eq!(
        r.success_count(),
        3,
        "pre-drop 3 successes expected after retry budget: failures={:?} skipped={:?}",
        r.failures,
        r.skipped,
    );

    // Drop f3 to kill the third peer BEAM node.
    drop(f3);

    // Give the pool time to observe the disconnect.
    let observe_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < observe_deadline {
        let _ = pool.poll_events(SHORT_TICK);
        let snap = pool.peers();
        if snap
            .iter()
            .any(|s| s.node == peer3 && !matches!(s.state, erly_dist_pool_blocking::PeerState::Up))
        {
            break;
        }
    }

    let mut fleet2 = FleetSession::new(&mut pool, lc);
    let r2 = fleet2.process_count(TIMEOUT);

    // After f3 is dropped, peer3 may be in Reconnecting, Failed, or the call
    // times out if the adapter is still Up at snapshot time but dies during
    // the call. Either way: failures + skipped for peer3 = 1, successes = 2.
    let non_success = r2.failure_count() + r2.skipped.len();
    assert_eq!(
        r2.success_count(),
        2,
        "expected 2 successes after f3 dropped: {:?}",
        r2
    );
    assert_eq!(
        non_success, 1,
        "expected exactly 1 failure or skipped for the dead peer: failures={:?} skipped={:?}",
        r2.failures, r2.skipped
    );
}

/// `whereis_anywhere` finds `kernel_sup` (guaranteed on every healthy OTP node).
#[test]
fn whereis_anywhere_finds_well_known_name() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("fanout_wi1")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("fanout_wi2")) {
        Some(f) => f,
        None => return,
    };
    let f3 = match OtpFixture::start(&OtpNodeSpec::new("fanout_wi3")) {
        Some(f) => f,
        None => return,
    };

    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();
    let peer3 = f3.peer_node_name();

    let connector = make_connector_3(&f1, &f2, &f3, "fanout_wi_client");
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(1),
            max_attempts: None,
        },
        tick_interval: SHORT_TICK,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let lc = local_caller("fanout_wi_client");
    let mut pool = Pool::with_connector(config, lc.clone(), connector);
    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());
    pool.add_peer(peer3.clone());

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    // Warm up to clear fresh-connection NodeDown race and net_ticktime flaps.
    warmup_fleet(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc.clone(),
        3,
        5,
    );
    let mut fleet = FleetSession::new(&mut pool, lc);

    let kernel_sup =
        erly_symbols::Atom::from_utf8(b"kernel_sup").expect("kernel_sup fits the atom cap");

    let result = fleet
        .whereis_anywhere(kernel_sup, TIMEOUT)
        .expect("no FleetError");

    assert!(
        result.is_some(),
        "kernel_sup should be registered on at least one node"
    );
    let (found_node, _pid) = result.unwrap();
    assert!(
        found_node == peer1 || found_node == peer2 || found_node == peer3,
        "found_node should be one of the three peers, got: {found_node}"
    );
}

/// partition_view against three isolated OTP peers behind one client.
///
/// The fixtures spin up three independent `OtpFixture` BEAMs and connect
/// from a single client; the peers are NOT connected to each other (no
/// `net_kernel:connect_node/1` between them). The client connects with
/// the default erly `DFlags` (hidden, no `DFLAG_PUBLISHED`), so each
/// peer's `erlang:nodes/0` would return `[]` -- visible-only excludes
/// hidden initiator peers. `partition_view` calls
/// `erlang:nodes(connected)` instead, which includes hidden peers, so
/// each peer's view lists the client. After `PartitionView::compute`
/// self-normalises each observer into its own view, this resolves to:
///
///   - peer1's normalised view = {client, peer1}
///   - peer2's normalised view = {client, peer2}
///   - peer3's normalised view = {client, peer3}
///   - consensus_set = intersection = {client}
///   - all_views_union = {client, peer1, peer2, peer3}
///   - disagreement = six (missing_peer, observer) pairs documenting that
///     each peer fails to see the other two peers (the client is excluded
///     from these because it does not appear as an observer -- only peers
///     are surveyed by the fan-out).
///
/// The realotp surface here is structural: it confirms `PartitionView` on
/// real wire output preserves the OTP-faithful self-normalisation
/// established by the recent fix (no `(observer, observer)` self-pairs) and
/// exposes the partition shape symmetrically. Covering an actually-healthy
/// multi-peer cluster requires bootstrapping the peers as a mesh via boot
/// `-eval net_kernel:connect_node/1`; see the scope doc's Open Questions
/// for that follow-up.
#[test]
fn partition_view_detects_isolated_peers() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("fanout_pv1")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("fanout_pv2")) {
        Some(f) => f,
        None => return,
    };
    let f3 = match OtpFixture::start(&OtpNodeSpec::new("fanout_pv3")) {
        Some(f) => f,
        None => return,
    };

    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();
    let peer3 = f3.peer_node_name();

    let connector = make_connector_3(&f1, &f2, &f3, "fanout_pv_client");
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(1),
            max_attempts: None,
        },
        tick_interval: SHORT_TICK,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let lc = local_caller("fanout_pv_client");
    let mut pool = Pool::with_connector(config, lc.clone(), connector);
    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());
    pool.add_peer(peer3.clone());

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    // Warm up to clear fresh-connection NodeDown race and net_ticktime flaps.
    warmup_fleet(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc.clone(),
        3,
        5,
    );
    let client_node = NodeName::parse("fanout_pv_client@127.0.0.1").unwrap();
    let mut fleet = FleetSession::new(&mut pool, lc);

    let pv = fleet.partition_view(TIMEOUT).expect("no FleetError");

    // Sanity: the survey ran against the three peers.
    assert!(
        !pv.views_by_node.is_empty(),
        "views_by_node should be non-empty: {pv:?}"
    );

    // Consensus = {client} exactly. Each peer's self-normalised view is
    // {client, self}, so the intersection collapses to the single shared
    // node (the client) and only the client.
    let expected_consensus: std::collections::BTreeSet<NodeName> =
        std::iter::once(client_node.clone()).collect();
    assert_eq!(
        pv.consensus_set, expected_consensus,
        "consensus should be exactly the client node: {pv:?}"
    );

    // Disagreement is non-empty -- each peer fails to see the other two.
    assert!(
        !pv.disagreement.is_empty(),
        "isolated peers should produce non-empty disagreement: {pv:?}"
    );

    // No self-pairs: self-normalisation guarantees an observer never appears
    // as its own missing_node. This is the fix's realotp-side check.
    for (missing, observer) in &pv.disagreement {
        assert_ne!(
            missing, observer,
            "self-normalised view must not produce (observer, observer) pairs: {pv:?}"
        );
    }

    // Symmetric partition: each peer appears as `missing_node` in exactly
    // the disagreement entries from the OTHER two peers.
    for peer in [&peer1, &peer2, &peer3] {
        let observers_missing_peer: std::collections::BTreeSet<&NodeName> = pv
            .disagreement
            .iter()
            .filter(|(missing, _)| missing == peer)
            .map(|(_, observer)| observer)
            .collect();
        let expected: std::collections::BTreeSet<&NodeName> = [&peer1, &peer2, &peer3]
            .into_iter()
            .filter(|p| *p != peer)
            .collect();
        assert_eq!(
            observers_missing_peer, expected,
            "peer {peer} should be missing from exactly the views of the other two peers: {pv:?}"
        );
    }
}

/// health_fingerprints returns a shape per node with non-zero fields.
#[test]
fn health_fingerprints_three_nodes() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("fanout_hf1")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("fanout_hf2")) {
        Some(f) => f,
        None => return,
    };
    let f3 = match OtpFixture::start(&OtpNodeSpec::new("fanout_hf3")) {
        Some(f) => f,
        None => return,
    };

    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();
    let peer3 = f3.peer_node_name();

    let connector = make_connector_3(&f1, &f2, &f3, "fanout_hf_client");
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(1),
            max_attempts: None,
        },
        tick_interval: SHORT_TICK,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let lc = local_caller("fanout_hf_client");
    let mut pool = Pool::with_connector(config, lc.clone(), connector);
    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());
    pool.add_peer(peer3.clone());

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    // Warm up to clear fresh-connection NodeDown race and net_ticktime flaps.
    warmup_fleet(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc.clone(),
        3,
        5,
    );
    // Retry the survey under a deadline: workspace-parallel stress can silence a
    // peer between warmup and the first survey attempt.
    let survey_deadline = Instant::now() + TIMEOUT * 3;
    let result = survey_until_n_successes(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        lc,
        3,
        survey_deadline,
        |fleet| fleet.health_fingerprints(TIMEOUT),
    );

    assert_eq!(
        result.success_count(),
        3,
        "expected 3 health fingerprint successes after retry budget: failures={:?} skipped={:?}",
        result.failures,
        result.skipped,
    );
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());

    for (node, fp) in &result.successes {
        assert!(
            fp.process_count > 0,
            "process_count should be > 0 for {node}: {fp:?}"
        );
        assert!(
            fp.memory_total > 0,
            "memory_total should be > 0 for {node}: {fp:?}"
        );
        // run_queue can be 0 on an idle node; just verify it doesn't panic.
        let _ = fp.run_queue;
    }
}
