//! Real-OTP integration tests for the tokio pool.
//!
//! Each actor layout connects to live C BEAM nodes through
//! the plaintext tokio adapter and exercises connection, fan-out, peer loss, and
//! the scheduling of reconnect attempts (the lost peer stays down, so no
//! reconnect succeeds). Tests self-skip when the pinned OTP toolchain is
//! unavailable.

use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::time::Duration;

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use erly_dist::pool::tokio::{
    ConnectError, LocalCaller, PeerState, Pool, PoolConfig, PoolEvent, PoolLayout, ReconnectPolicy,
};
use erly_dist::tokio::{ConnectOptions, TcpDistConnection};
use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_symbols::NodeName;

const TIMEOUT: Duration = Duration::from_secs(15);
const EVENT_POLL: Duration = Duration::from_millis(50);

type ConnectFuture =
    Pin<Box<dyn Future<Output = Result<TcpDistConnection, ConnectError>> + Send + 'static>>;

#[derive(Clone)]
struct PeerConnectInfo {
    peer: NodeName,
    cookie: String,
    options: ConnectOptions,
    identity_short: String,
}

impl PeerConnectInfo {
    fn from_fixture(fixture: &OtpFixture, identity_short: &str) -> Self {
        let fixture_options = fixture.connect_options();
        Self {
            peer: fixture.peer_node_name(),
            cookie: fixture.cookie().to_owned(),
            options: ConnectOptions {
                epmd_address: std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    fixture_options.epmd.port,
                )),
                tick_intensity: 1000,
                ..ConnectOptions::default()
            },
            identity_short: identity_short.to_owned(),
        }
    }

    async fn connect(self) -> Result<TcpDistConnection, ConnectError> {
        let local_node = NodeName::parse(&format!("{}@127.0.0.1", self.identity_short)).unwrap();
        let identity =
            HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
        erly_dist::tokio::connect(&identity, &self.peer, &self.cookie, &self.options)
            .await
            .map_err(ConnectError::new)
    }
}

fn make_connector(
    fixture1: &OtpFixture,
    fixture2: &OtpFixture,
    identity_short: &str,
) -> impl Fn(&NodeName) -> ConnectFuture + Send + Sync + 'static {
    let info1 = PeerConnectInfo::from_fixture(fixture1, identity_short);
    let info2 = PeerConnectInfo::from_fixture(fixture2, identity_short);

    move |node: &NodeName| {
        let info = if *node == info1.peer {
            Some(info1.clone())
        } else if *node == info2.peer {
            Some(info2.clone())
        } else {
            None
        };
        let node = node.clone();
        Box::pin(async move {
            match info {
                Some(info) => info.connect().await,
                None => Err(ConnectError::message(format!("unknown peer: {node}"))),
            }
        })
    }
}

fn local_caller(short: &str) -> LocalCaller {
    let node = NodeName::parse(&format!("{short}@127.0.0.1")).unwrap();
    LocalCaller::try_from_raw(node, 1).expect("nonzero creation")
}

fn is_peer_up_for(node: &NodeName, event: &PoolEvent) -> bool {
    matches!(event, PoolEvent::PeerUp { node: event_node, .. } if event_node == node)
}

fn is_peer_down_for(node: &NodeName, event: &PoolEvent) -> bool {
    matches!(event, PoolEvent::PeerDown { node: event_node, .. } if event_node == node)
}

fn is_reconnect_attempt_for(node: &NodeName, event: &PoolEvent) -> bool {
    matches!(
        event,
        PoolEvent::ReconnectAttempt {
            node: event_node,
            ..
        } if event_node == node
    )
}

async fn drain_until<A, F>(
    pool: &Pool<A>,
    deadline: tokio::time::Instant,
    predicate: F,
) -> Vec<PoolEvent>
where
    A: erly_dist::AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
    F: Fn(&[PoolEvent]) -> bool,
{
    let mut all = Vec::new();
    while tokio::time::Instant::now() < deadline {
        all.extend(pool.poll_events(EVENT_POLL).await);
        if predicate(&all) {
            break;
        }
    }
    all
}

async fn assert_live_lifecycle(layout: PoolLayout, suffix: &str) {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture1 = match OtpFixture::start(&OtpNodeSpec::new(format!("tokio_pool_{suffix}_1"))) {
        Some(fixture) => fixture,
        None => return,
    };
    let fixture2 = match OtpFixture::start(&OtpNodeSpec::new(format!("tokio_pool_{suffix}_2"))) {
        Some(fixture) => fixture,
        None => return,
    };
    let peer1 = fixture1.peer_node_name();
    let peer2 = fixture2.peer_node_name();
    let identity_short = format!("tokio_pool_client_{suffix}");
    let connector = make_connector(&fixture1, &fixture2, &identity_short);
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_millis(100),
            max_attempts: None,
        },
        tick_interval: EVENT_POLL,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let pool = Pool::with_connector(config, local_caller(&identity_short), layout, connector);

    pool.add_peer(peer1.clone()).await;
    pool.add_peer(peer2.clone()).await;

    let events = drain_until(&pool, tokio::time::Instant::now() + TIMEOUT, |events| {
        events.iter().any(|event| is_peer_up_for(&peer1, event))
            && events.iter().any(|event| is_peer_up_for(&peer2, event))
    })
    .await;
    assert!(
        events.iter().any(|event| is_peer_up_for(&peer1, event)),
        "first peer did not come up: {events:?}"
    );
    assert!(
        events.iter().any(|event| is_peer_up_for(&peer2, event)),
        "second peer did not come up: {events:?}"
    );
    assert_eq!(pool.healthy_count(), 2);

    let fan_out = pool
        .fan_out(|_adapter, _rpc| Box::pin(async move {}), TIMEOUT)
        .await;
    assert_eq!(fan_out.successes.len(), 2, "{fan_out:?}");
    assert!(fan_out.failures.is_empty(), "{fan_out:?}");
    assert!(fan_out.skipped.is_empty(), "{fan_out:?}");

    drop(fixture2);

    let reconnect_events = drain_until(&pool, tokio::time::Instant::now() + TIMEOUT, |events| {
        events.iter().any(|event| is_peer_down_for(&peer2, event))
            && events
                .iter()
                .any(|event| is_reconnect_attempt_for(&peer2, event))
    })
    .await;
    let down = reconnect_events
        .iter()
        .position(|event| is_peer_down_for(&peer2, event));
    let attempt = reconnect_events
        .iter()
        .position(|event| is_reconnect_attempt_for(&peer2, event));
    assert!(
        down.is_some(),
        "peer loss did not emit PeerDown: {reconnect_events:?}"
    );
    assert!(
        attempt.is_some(),
        "peer loss did not schedule reconnect: {reconnect_events:?}"
    );
    assert!(
        down < attempt,
        "PeerDown must precede ReconnectAttempt: {reconnect_events:?}"
    );

    let survivor_fan_out = pool
        .fan_out(|_adapter, _rpc| Box::pin(async move {}), TIMEOUT)
        .await;
    let succeeded: Vec<&NodeName> = survivor_fan_out.successes.iter().map(|(n, ())| n).collect();
    let skipped: Vec<&NodeName> = survivor_fan_out.skipped.iter().map(|(n, _)| n).collect();
    assert_eq!(
        succeeded,
        [&peer1],
        "only the surviving peer runs: {survivor_fan_out:?}"
    );
    assert_eq!(
        skipped,
        [&peer2],
        "only the reconnecting peer is skipped: {survivor_fan_out:?}"
    );
    assert!(survivor_fan_out.failures.is_empty(), "{survivor_fan_out:?}");
    assert!(matches!(
        pool.peers()
            .into_iter()
            .find(|snapshot| snapshot.node == peer1)
            .expect("surviving peer snapshot")
            .state,
        PeerState::Up
    ));

    let shutdown = pool.shutdown().await;
    assert!(shutdown.abandoned.is_empty(), "{shutdown:?}");
    drop(fixture1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_per_peer_matches_live_otp_lifecycle() {
    assert_live_lifecycle(PoolLayout::TaskPerPeer, "task").await;
}

// With room for four peers per task, both peers share one task group;
// this covers the multiplexed actor, not cross-group behavior.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multiplexed_matches_live_otp_lifecycle() {
    assert_live_lifecycle(
        PoolLayout::Multiplexed {
            peers_per_task: NonZeroUsize::new(4).unwrap(),
        },
        "mux",
    )
    .await;
}
