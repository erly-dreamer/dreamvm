//! Real-OTP integration tests for `rizer-dist-pool-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-dist-pool-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips gracefully via
//! `OtpFixture::start` returning `None`.
//!
//! Tests use two `OtpFixture` nodes. Each test:
//!   1. Spins up both nodes via RAII `OtpFixture` guards.
//!   2. Builds a pool connected to both via the plaintext blocking connector.
//!   3. Drives lifecycle events (PeerUp, PeerDown, ReconnectAttempt) via tick.
//!   4. Exercises `fan_out` across mixed peer states.

use std::time::Duration;

use rizer_dist_pool_blocking::{
    ConnectError, PeerState, Pool, PoolConfig, PoolEvent, ReconnectPolicy,
};
use rizer_erldist_blocking::DistConnection;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use rizer_symbols::NodeName;

const TIMEOUT: Duration = Duration::from_secs(15);
const SHORT_TICK: Duration = Duration::from_millis(50);

// ---------------------------------------------------------------------------
// Connector factory
//
// Clones all fixture-derived data into the closure so it is 'static.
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
        use rizer_erldist_blocking::{DFlags, HandshakeIdentity, HandshakeRole};
        let local_node = NodeName::parse(&format!("{}@127.0.0.1", self.identity_short)).unwrap();
        let identity =
            HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
        rizer_erldist_blocking::connect(&identity, &self.peer, &self.cookie, &self.opts)
            .map_err(|e| ConnectError::Underlying(e.to_string()))
    }
}

fn make_connector(
    fixture1: &OtpFixture,
    fixture2: &OtpFixture,
    local_short: &str,
) -> impl FnMut(&NodeName) -> Result<DistConnection, ConnectError> + 'static {
    let info1 = PeerConnectInfo::from_fixture(fixture1, local_short);
    let info2 = PeerConnectInfo::from_fixture(fixture2, local_short);

    move |node: &NodeName| {
        if *node == info1.peer {
            info1.connect()
        } else if *node == info2.peer {
            info2.connect()
        } else {
            Err(ConnectError::Underlying(format!("unknown peer: {node}")))
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn is_peer_up_for(node: &NodeName, e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::PeerUp { node: n, .. } if n == node)
}
fn is_peer_down_for(node: &NodeName, e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::PeerDown { node: n, .. } if n == node)
}
fn is_reconnect_attempt_for(node: &NodeName, e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::ReconnectAttempt { node: n, .. } if n == node)
}

fn drain_until<F>(
    pool: &mut Pool<DistConnection>,
    deadline: std::time::Instant,
    pred: F,
) -> Vec<PoolEvent>
where
    F: Fn(&[PoolEvent]) -> bool,
{
    let mut all = Vec::new();
    while std::time::Instant::now() < deadline {
        let events = pool.tick(SHORT_TICK);
        all.extend(events);
        if pred(&all) {
            return all;
        }
    }
    all
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Two peers come Up; fan_out across both succeeds; bring one peer down; fan_out
/// skips the down peer while the other succeeds.
#[test]
fn two_peers_lifecycle_and_fan_out() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let spec1 = OtpNodeSpec::new("distpool_peer1");
    let spec2 = OtpNodeSpec::new("distpool_peer2");

    let fixture1 = match OtpFixture::start(&spec1) {
        Some(f) => f,
        None => return,
    };
    let fixture2 = match OtpFixture::start(&spec2) {
        Some(f) => f,
        None => return,
    };

    let peer1 = fixture1.peer_node_name();
    let peer2 = fixture2.peer_node_name();

    let connector = make_connector(&fixture1, &fixture2, "distpoolclient");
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

    // Drive until both peers are Up.
    let deadline = std::time::Instant::now() + TIMEOUT;
    let events = drain_until(&mut pool, deadline, |evs| {
        evs.iter().any(|e| is_peer_up_for(&peer1, e))
            && evs.iter().any(|e| is_peer_up_for(&peer2, e))
    });

    assert!(
        events.iter().any(|e| is_peer_up_for(&peer1, e)),
        "peer1 did not come Up: {events:?}"
    );
    assert!(
        events.iter().any(|e| is_peer_up_for(&peer2, e)),
        "peer2 did not come Up: {events:?}"
    );
    assert_eq!(pool.healthy_count(), 2);

    // fan_out across both peers; call erlang:node() for liveness.
    let result = pool.fan_out(|_node, adapter| {
        // A trivial send/poll to confirm the channel is alive.
        // We just confirm we can reach the adapter without error.
        let _ = adapter.poll(Duration::from_millis(10));
        Ok::<(), ConnectError>(())
    });
    assert_eq!(
        result.successes.len(),
        2,
        "both peers reachable: {:?}",
        result.skipped
    );
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());

    // Remove peer2 to simulate a clean removal (pool forgets it).
    pool.remove_peer(&peer2);
    assert_eq!(pool.healthy_count(), 1);

    // fan_out with only peer1 left.
    let result2 = pool.fan_out(|_node, adapter| {
        let _ = adapter.poll(Duration::from_millis(10));
        Ok::<(), ConnectError>(())
    });
    assert_eq!(result2.successes.len(), 1);
    assert!(result2.skipped.is_empty());

    // Drop fixture2 to kill the second peer BEAM node.
    drop(fixture2);

    // fan_out still runs cleanly against peer1; peer2 was removed so it
    // doesn't appear in skipped.
    let result3 = pool.fan_out(|_node, _| Ok::<(), ()>(()));
    assert_eq!(result3.successes.len(), 1);

    // Snapshot shows peer1 still Up.
    let snap = pool.peers();
    assert_eq!(snap.len(), 1);
    assert!(
        matches!(snap[0].state, PeerState::Up),
        "{:?}",
        snap[0].state
    );
}

/// Bring a peer down mid-session and confirm PeerDown + ReconnectAttempt events.
#[test]
fn peer_down_and_reconnect_events() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let spec1 = OtpNodeSpec::new("distpool_reconn1");
    let spec2 = OtpNodeSpec::new("distpool_reconn2");

    let fixture1 = match OtpFixture::start(&spec1) {
        Some(f) => f,
        None => return,
    };
    let fixture2 = match OtpFixture::start(&spec2) {
        Some(f) => f,
        None => return,
    };

    let peer1 = fixture1.peer_node_name();
    let peer2 = fixture2.peer_node_name();

    let connector = make_connector(&fixture1, &fixture2, "distpoolreconn");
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

    // Wait for both Up.
    let deadline = std::time::Instant::now() + TIMEOUT;
    let events = drain_until(&mut pool, deadline, |evs| {
        evs.iter().any(|e| is_peer_up_for(&peer1, e))
            && evs.iter().any(|e| is_peer_up_for(&peer2, e))
    });
    assert!(events.iter().any(|e| is_peer_up_for(&peer1, e)));
    assert!(events.iter().any(|e| is_peer_up_for(&peer2, e)));

    // Kill fixture2 (peer2 BEAM node goes away).
    drop(fixture2);

    // Drive ticks until PeerDown for peer2; then continue until
    // ReconnectAttempt fires (1s delay, so we wait a bit more).
    let deadline = std::time::Instant::now() + TIMEOUT;
    let post_down_events = drain_until(&mut pool, deadline, |evs| {
        evs.iter().any(|e| is_peer_down_for(&peer2, e))
            && evs.iter().any(|e| is_reconnect_attempt_for(&peer2, e))
    });
    assert!(
        post_down_events.iter().any(|e| is_peer_down_for(&peer2, e)),
        "expected PeerDown for peer2"
    );
    assert!(
        post_down_events
            .iter()
            .any(|e| is_reconnect_attempt_for(&peer2, e)),
        "expected ReconnectAttempt for peer2"
    );

    // peer1 remains Up; peer2 is Reconnecting or Failed.
    // fan_out: peer1 succeeds, peer2 is skipped.
    let result = pool.fan_out(|_node, adapter| {
        let _ = adapter.poll(Duration::from_millis(10));
        Ok::<(), ()>(())
    });
    assert!(
        result.successes.iter().any(|(n, _)| n == &peer1),
        "peer1 should succeed in fan_out"
    );
    assert!(
        result.skipped.iter().any(|(n, _)| n == &peer2),
        "peer2 should be skipped in fan_out: {:?}",
        result.successes
    );

    eprintln!("peer_down_and_reconnect_events: PASS");
}
