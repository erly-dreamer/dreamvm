//! Real-OTP integration tests for the blocking pool.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent.
//!
//! Workers self-drive; tests use `poll_events` instead of `tick`.

use std::time::Duration;

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use erly_dist::blocking::DistConnection;
use erly_dist::pool::blocking::{
    ConnectError, FanOutError, FanOutResult, LocalCaller, PeerState, Pool, PoolConfig, PoolEvent,
    ReconnectPolicy,
};
use erly_symbols::NodeName;

const TIMEOUT: Duration = Duration::from_secs(15);
const SHORT_TICK: Duration = Duration::from_millis(50);

struct PeerConnectInfo {
    peer: NodeName,
    cookie: String,
    opts: erly_dist::blocking::ConnectOptions,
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
        use erly_dist::blocking::{DFlags, HandshakeIdentity, HandshakeRole};
        let local_node = NodeName::parse(&format!("{}@127.0.0.1", self.identity_short)).unwrap();
        let identity =
            HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
        erly_dist::blocking::connect(&identity, &self.peer, &self.cookie, &self.opts)
            .map_err(ConnectError::new)
    }
}

fn make_connector(
    fixture1: &OtpFixture,
    fixture2: &OtpFixture,
    local_short: &str,
) -> impl Fn(&NodeName) -> Result<DistConnection, ConnectError> + Send + Sync + 'static {
    let info1 = PeerConnectInfo::from_fixture(fixture1, local_short);
    let info2 = PeerConnectInfo::from_fixture(fixture2, local_short);

    move |node: &NodeName| {
        if *node == info1.peer {
            info1.connect()
        } else if *node == info2.peer {
            info2.connect()
        } else {
            Err(ConnectError::message(format!("unknown peer: {node}")))
        }
    }
}

fn local_caller(short: &str) -> LocalCaller {
    let n = NodeName::parse(&format!("{short}@127.0.0.1")).unwrap();
    LocalCaller::try_from_raw(n, 1).expect("nonzero creation")
}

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
        let events = pool.poll_events(SHORT_TICK);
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

/// Two peers come Up; fan_out across both; remove one peer; verify.
#[test]
fn two_peers_lifecycle_and_fan_out() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("distpool_peer1")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("distpool_peer2")) {
        Some(f) => f,
        None => return,
    };

    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();

    let connector = make_connector(&f1, &f2, "distpoolclient");
    let lc = local_caller("distpoolclient");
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
    let mut pool = Pool::with_connector(config, lc, connector);

    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());

    // Wait until both peers are Up.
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

    // fan_out across both peers.
    let result: FanOutResult<(), FanOutError> = pool.fan_out(|_node, _adapter, _rpc| (), TIMEOUT);
    assert_eq!(
        result.successes.len(),
        2,
        "both peers reachable: failures={:?} skipped={:?}",
        result.failures,
        result.skipped
    );
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());

    // Remove peer2.
    pool.remove_peer(&peer2);
    assert_eq!(pool.healthy_count(), 1);

    // fan_out with only peer1.
    let result2: FanOutResult<(), FanOutError> = pool.fan_out(|_node, _adapter, _rpc| (), TIMEOUT);
    assert_eq!(result2.successes.len(), 1);
    assert!(result2.skipped.is_empty());

    // Snapshot shows peer1 still Up.
    let snap = pool.peers();
    assert_eq!(snap.len(), 1);
    assert!(
        matches!(snap[0].state, PeerState::Up),
        "{:?}",
        snap[0].state
    );
}

/// Kill a peer mid-session; verify PeerDown + ReconnectAttempt events.
#[test]
fn peer_down_and_reconnect_events() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let f1 = match OtpFixture::start(&OtpNodeSpec::new("distpool_reconn1")) {
        Some(f) => f,
        None => return,
    };
    let f2 = match OtpFixture::start(&OtpNodeSpec::new("distpool_reconn2")) {
        Some(f) => f,
        None => return,
    };

    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();

    let connector = make_connector(&f1, &f2, "distpoolreconn");
    let lc = local_caller("distpoolreconn");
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
    let mut pool = Pool::with_connector(config, lc, connector);

    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());

    let deadline = std::time::Instant::now() + TIMEOUT;
    let events = drain_until(&mut pool, deadline, |evs| {
        evs.iter().any(|e| is_peer_up_for(&peer1, e))
            && evs.iter().any(|e| is_peer_up_for(&peer2, e))
    });
    assert!(events.iter().any(|e| is_peer_up_for(&peer1, e)));
    assert!(events.iter().any(|e| is_peer_up_for(&peer2, e)));

    // Kill fixture2.
    drop(f2);

    // Wait for PeerDown and ReconnectAttempt.
    let deadline = std::time::Instant::now() + TIMEOUT;
    let post_events = drain_until(&mut pool, deadline, |evs| {
        evs.iter().any(|e| is_peer_down_for(&peer2, e))
            && evs.iter().any(|e| is_reconnect_attempt_for(&peer2, e))
    });
    // One worker emits peer2's events in order: the loss is reported
    // before the first reconnect attempt.
    let down = post_events
        .iter()
        .position(|e| is_peer_down_for(&peer2, e))
        .expect("expected PeerDown for peer2");
    let attempt = post_events
        .iter()
        .position(|e| is_reconnect_attempt_for(&peer2, e))
        .expect("expected ReconnectAttempt for peer2");
    assert!(
        down < attempt,
        "PeerDown must precede ReconnectAttempt for peer2: {post_events:?}"
    );

    // peer1 remains Up; peer2 is Reconnecting, so it is the only skip.
    let result: FanOutResult<(), FanOutError> = pool.fan_out(|_node, _adapter, _rpc| (), TIMEOUT);
    let succeeded: Vec<&NodeName> = result.successes.iter().map(|(n, _)| n).collect();
    let skipped: Vec<&NodeName> = result.skipped.iter().map(|(n, _)| n).collect();
    assert_eq!(succeeded, [&peer1], "fan_out successes");
    assert_eq!(skipped, [&peer2], "fan_out skipped: {:?}", result.skipped);
    assert!(
        result.failures.is_empty(),
        "fan_out failures: {:?}",
        result.failures
    );
}
