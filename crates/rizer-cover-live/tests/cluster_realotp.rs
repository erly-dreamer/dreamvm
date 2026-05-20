//! Real-OTP cluster integration tests for `rizer-cover-live`.
//!
//! All tests are `#[ignore]`-gated. Run directly:
//!   cargo test -p rizer-cover-live --test cluster_realotp -- --ignored
//!
//! Three-fixture cluster scenario modelled on
//! `crates/rizer-cluster-fanout/tests/realotp.rs`.
//! `TEST_SERIAL_LOCK` serialises tests within this binary so at most one
//! three-node test runs at a time. Per-RPC `TIMEOUT` is 60s (same ceiling
//! as the cluster-fanout tests under workspace-parallel load).
//!
//! Scenarios:
//! 1. Three-node survey: `ClusterCoverSession::begin` + `survey()` -> all
//!    three nodes land in `FleetResult::successes`.
//! 2. One-node-down: drop one fixture mid-session; next survey reflects
//!    the disconnect (dropped node in failures or skipped).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use rizer_cover_live::{
    AnchorPolicy, ClusterCoverSession, CoverConfig, CoverPath, CoverageMode, ModuleFilter,
};
use rizer_dist_pool::{ConnectError, Pool, PoolConfig, PoolEvent, ReconnectPolicy};
use rizer_erldist_blocking::{DFlags, DistConnection, HandshakeIdentity, HandshakeRole};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use rizer_rpc::LocalCaller;
use rizer_symbols::NodeName;

/// Serialise tests in this binary: at most one three-node test runs at a time.
static TEST_SERIAL_LOCK: Mutex<()> = Mutex::new(());

/// Per-RPC deadline: 60s rather than the 15s baseline; three-BEAM tests
/// CPU-starve under workspace-parallel preflight load (see cluster-fanout
/// realotp for rationale).
const TIMEOUT: Duration = Duration::from_secs(60);

const SHORT_TICK: Duration = Duration::from_millis(50);

// ---------------------------------------------------------------------------
// Connector factory
// ---------------------------------------------------------------------------

struct PeerConnectInfo {
    peer: NodeName,
    cookie: String,
    opts: rizer_erldist_blocking::ConnectOptions,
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
        rizer_erldist_blocking::connect(&identity, &self.peer, &self.cookie, &self.opts)
            .map_err(|e| ConnectError::Underlying(e.to_string()))
    }
}

fn make_connector_3(
    f1: &OtpFixture,
    f2: &OtpFixture,
    f3: &OtpFixture,
    local_short: &str,
) -> impl FnMut(&NodeName) -> Result<DistConnection, ConnectError> + 'static {
    let info1 = PeerConnectInfo::from_fixture(f1, local_short);
    let info2 = PeerConnectInfo::from_fixture(f2, local_short);
    let info3 = PeerConnectInfo::from_fixture(f3, local_short);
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
        let events = pool.tick(SHORT_TICK);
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

fn make_pool(
    f1: &OtpFixture,
    f2: &OtpFixture,
    f3: &OtpFixture,
    local_short: &str,
) -> (Pool<DistConnection>, NodeName, NodeName, NodeName) {
    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();
    let peer3 = f3.peer_node_name();

    let connector = make_connector_3(f1, f2, f3, local_short);
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(1),
            max_attempts: None,
        },
        tick_interval: SHORT_TICK,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_rng: None,
    };
    let mut pool = Pool::with_connector(config, connector);
    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());
    pool.add_peer(peer3.clone());
    (pool, peer1, peer2, peer3)
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

/// All three nodes return successes from a `ClusterCoverSession::survey`.
#[test]
#[ignore]
fn three_node_survey_all_succeed() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("covcluster1a")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("covcluster1b")) {
        Some(f) => f,
        None => return,
    };
    let f3 = match OtpFixture::start(&OtpNodeSpec::new("covcluster1c")) {
        Some(f) => f,
        None => return,
    };

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster1_client");

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    let lc = local_caller("covcluster1_client");
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![
            rizer_symbols::Atom::from_utf8(b"lists").unwrap(),
        ]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, TIMEOUT)
        .expect("ClusterCoverSession::begin");

    let result = session.survey(TIMEOUT);

    // All three peers should succeed.
    assert_eq!(
        result.successes.len(),
        3,
        "expected 3 successes, got: failures={:?} skipped={:?}",
        result.failures,
        result.skipped,
    );
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());

    // Final cleanup.
    let _end_result = session.end(TIMEOUT);
}

/// Drop one fixture mid-session; next survey reflects the disconnect.
#[test]
#[ignore]
fn one_node_down_mid_session_lands_in_non_successes() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("covcluster2a")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("covcluster2b")) {
        Some(f) => f,
        None => return,
    };
    let f3 = match OtpFixture::start(&OtpNodeSpec::new("covcluster2c")) {
        Some(f) => f,
        None => return,
    };

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster2_client");

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    let lc = local_caller("covcluster2_client");
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![
            rizer_symbols::Atom::from_utf8(b"lists").unwrap(),
        ]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, TIMEOUT)
        .expect("ClusterCoverSession::begin");

    // Initial survey should have all 3 peers.
    let r1 = session.survey(TIMEOUT);
    assert_eq!(
        r1.successes.len(),
        3,
        "pre-drop: expected 3 successes: failures={:?} skipped={:?}",
        r1.failures,
        r1.skipped,
    );

    // Drop f3 to kill the third peer. Give the OS a moment to send TCP FIN
    // before the next survey fires. The pool processes the disconnect when
    // fan_out iterates over the peer's adapter on the next survey call.
    drop(f3);
    std::thread::sleep(Duration::from_millis(500));

    let r2 = session.survey(TIMEOUT);

    // After f3 is dropped: peer3 in failures or skipped, remaining 2 in successes.
    let non_success = r2.failures.len() + r2.skipped.len();
    assert_eq!(
        r2.successes.len(),
        2,
        "expected 2 successes after f3 dropped: {:?}",
        r2
    );
    assert_eq!(
        non_success, 1,
        "expected exactly 1 failure or skipped for the dead peer: failures={:?} skipped={:?}",
        r2.failures, r2.skipped,
    );

    // Clean up remaining two peers.
    let _ = session.end(TIMEOUT);
}
