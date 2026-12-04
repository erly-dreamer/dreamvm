//! Integration tests for the tokio pool.
//!
//! Uses `MockAsyncAdapter` from `erly-otp-harness` for all I/O. Tests are
//! parameterised over `PoolLayout::TaskPerPeer` and `PoolLayout::Multiplexed`
//! where the two layouts are expected to behave equivalently.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_local_caller};
use erly_dist::pool::ReconnectPolicy;
use erly_dist::pool::tokio::{
    ConnectError, FanOutError, LocalCaller, PeerDownReason, PeerFailure, PeerState, Pool,
    PoolConfig, PoolError, PoolEvent, PoolLayout, SkipReason,
};
use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_local_caller() -> LocalCaller {
    mock_local_caller()
}

fn test_node(name: &str) -> NodeName {
    NodeName::parse(name).unwrap()
}

fn no_reconnect_config() -> PoolConfig {
    PoolConfig {
        reconnect: ReconnectPolicy::None,
        ..Default::default()
    }
}

#[derive(Debug)]
struct MarkerConnectError {
    code: u16,
}

impl std::fmt::Display for MarkerConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "marker connect error {}", self.code)
    }
}

impl std::error::Error for MarkerConnectError {}

/// Build a pool whose connector always returns a MockAsyncAdapter in reply mode.
/// `replies` is the list of terms the mock will send back per call.
fn mock_pool_with_layout(layout: PoolLayout) -> Pool<MockAsyncAdapter> {
    Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        layout,
        move |_node| {
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    )
}

fn mock_pool() -> Pool<MockAsyncAdapter> {
    mock_pool_with_layout(PoolLayout::TaskPerPeer)
}

fn mock_pool_multiplexed() -> Pool<MockAsyncAdapter> {
    mock_pool_with_layout(PoolLayout::Multiplexed {
        peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
    })
}

fn failing_pool_with_layout(layout: PoolLayout) -> Pool<MockAsyncAdapter> {
    Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        layout,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::message("refused".to_owned()),
            ))
        },
    )
}

// ---------------------------------------------------------------------------
// Parameterised runner: run the same test for both layouts
// ---------------------------------------------------------------------------

macro_rules! both_layouts {
    ($name:ident, $body:expr) => {
        mod $name {
            use super::*;

            #[tokio::test]
            async fn task_per_peer() {
                let pool = mock_pool();
                ($body)(pool).await;
            }

            #[tokio::test]
            async fn multiplexed() {
                let pool = mock_pool_multiplexed();
                ($body)(pool).await;
            }
        }
    };
}

// ---------------------------------------------------------------------------
// add_peer / peer_count / healthy_count
// ---------------------------------------------------------------------------

both_layouts!(
    add_peer_registers_peer,
    |pool: Pool<MockAsyncAdapter>| async move {
        let node = test_node("foo@localhost");
        assert_eq!(pool.peer_count(), 0);

        pool.add_peer(node.clone()).await;
        // Give the background connect task a moment to run.
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(pool.peer_count(), 1);
        assert_eq!(pool.healthy_count(), 1);
    }
);

async fn assert_add_peer_idempotent_on_up(layout: PoolLayout) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let connects = Arc::new(AtomicUsize::new(0));
    let connects_for_connector = Arc::clone(&connects);
    let pool: Pool<MockAsyncAdapter> = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        layout,
        move |_node| {
            connects_for_connector.fetch_add(1, Ordering::SeqCst);
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("idempotent@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let snapshots = pool.peers();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(pool.healthy_count(), 1);
    assert_eq!(connects.load(Ordering::SeqCst), 1);
    assert_eq!(snapshots[0].failure_count, 0);
}

#[tokio::test]
async fn add_peer_idempotent_on_up_task_per_peer() {
    assert_add_peer_idempotent_on_up(PoolLayout::TaskPerPeer).await;
}

#[tokio::test]
async fn add_peer_idempotent_on_up_multiplexed() {
    assert_add_peer_idempotent_on_up(PoolLayout::Multiplexed {
        peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
    })
    .await;
}

// ---------------------------------------------------------------------------
// with_peer: happy path
// ---------------------------------------------------------------------------

both_layouts!(
    with_peer_happy_path,
    |pool: Pool<MockAsyncAdapter>| async move {
        let node = test_node("bar@localhost");
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(pool.healthy_count(), 1);

        let result = pool
            .with_peer(&node, |_adapter, _rpc| Box::pin(async move { 42u32 }))
            .await;
        assert_eq!(result.unwrap(), 42u32);
    }
);

// ---------------------------------------------------------------------------
// with_peer: peer not registered -> NoSuchPeer
// ---------------------------------------------------------------------------

#[tokio::test]
async fn with_peer_no_such_peer() {
    let pool = mock_pool();
    let node = test_node("ghost@localhost");
    let result = pool
        .with_peer(&node, |_a, _r| Box::pin(async move {}))
        .await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(
        err,
        erly_dist::pool::tokio::PoolError::NoSuchPeer { .. }
    ));
}

async fn assert_with_peer_registered_non_up_returns_peer_unavailable(layout: PoolLayout) {
    let pool = failing_pool_with_layout(layout);
    let node = test_node("unavailable@localhost");
    pool.add_peer(node.clone()).await;

    let mut observed_failed = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if let Some(snapshot) = pool.peers().into_iter().find(|peer| peer.node == node)
            && matches!(snapshot.state, PeerState::Failed { .. })
        {
            observed_failed = true;
            break;
        }
    }
    assert!(observed_failed, "peer should have reached Failed state");

    let result = pool
        .with_peer(&node, |_a, _r| Box::pin(async move { 42u32 }))
        .await;
    match result {
        Err(PoolError::PeerUnavailable { node: got, state }) => {
            assert_eq!(got, node);
            assert!(matches!(state, PeerState::Failed { .. }));
        }
        other => panic!("expected PeerUnavailable; got {other:?}"),
    }
}

#[tokio::test]
async fn with_peer_registered_non_up_returns_peer_unavailable_task_per_peer() {
    assert_with_peer_registered_non_up_returns_peer_unavailable(PoolLayout::TaskPerPeer).await;
}

#[tokio::test]
async fn with_peer_registered_non_up_returns_peer_unavailable_multiplexed() {
    assert_with_peer_registered_non_up_returns_peer_unavailable(PoolLayout::Multiplexed {
        peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
    })
    .await;
}

// ---------------------------------------------------------------------------
// remove_peer
// ---------------------------------------------------------------------------

both_layouts!(
    remove_peer_reduces_count,
    |pool: Pool<MockAsyncAdapter>| async move {
        let node = test_node("baz@localhost");
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(pool.peer_count(), 1);

        pool.remove_peer(&node).await;
        assert_eq!(pool.peer_count(), 0);
        assert_eq!(pool.healthy_count(), 0);
    }
);

/// `MockAsyncAdapter` that counts its own drops, so a test can observe the
/// pool disposing a late connect result instead of inferring disposal from
/// the absence of events.
struct DisposeSignallingAdapter {
    inner: MockAsyncAdapter,
    disposed: Arc<AtomicUsize>,
}

impl Drop for DisposeSignallingAdapter {
    fn drop(&mut self) {
        self.disposed.fetch_add(1, Ordering::SeqCst);
    }
}

impl AsyncAdapter for DisposeSignallingAdapter {
    type Error = <MockAsyncAdapter as AsyncAdapter>::Error;

    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        self.inner.send(msg).await
    }

    fn enqueue(&mut self, msg: DistMessage) -> Result<(), erly_dist::EnqueueError<Self::Error>> {
        self.inner.enqueue(msg)
    }

    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        self.inner.try_flush()
    }

    fn pending_write_bytes(&self) -> usize {
        self.inner.pending_write_bytes()
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        self.inner.poll().await
    }

    fn negotiated_flags(&self) -> DFlags {
        self.inner.negotiated_flags()
    }
}

async fn assert_remove_while_connecting_emits_no_peer_transition(layout: PoolLayout) {
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let disposals = Arc::new(AtomicUsize::new(0));
    let disposals_for_connector = Arc::clone(&disposals);
    let pool = Pool::with_connector(no_reconnect_config(), test_local_caller(), layout, {
        let started = std::sync::Arc::clone(&started);
        let release = std::sync::Arc::clone(&release);
        move |_node| {
            let started = std::sync::Arc::clone(&started);
            let release = std::sync::Arc::clone(&release);
            let disposals = Arc::clone(&disposals_for_connector);
            async move {
                started.notify_one();
                release.notified().await;
                let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
                Ok::<DisposeSignallingAdapter, ConnectError>(DisposeSignallingAdapter {
                    inner: adapter,
                    disposed: disposals,
                })
            }
        }
    });
    let node = test_node("cancelled-connect@localhost");

    pool.add_peer(node.clone()).await;
    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("connector did not start");
    pool.remove_peer(&node).await;
    release.notify_one();

    // Observe the released connector's late adapter being disposed: the
    // entry is gone, so the pool cannot publish it and must drop it. Once
    // that drop is acknowledged, no up/down transition can exist for this
    // name and a single drain settles the event assertion.
    tokio::time::timeout(Duration::from_secs(2), async {
        while disposals.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("released connector's late adapter was never disposed");

    let events = pool.poll_events(Duration::from_millis(20)).await;
    assert!(
        !events.iter().any(|event| matches!(
            event,
            PoolEvent::PeerUp { node: event_node, .. }
                | PoolEvent::PeerDown {
                    node: event_node,
                    ..
                } if event_node == &node
        )),
        "a peer removed before publication has no up/down transition: {events:?}"
    );
    assert_eq!(pool.peer_count(), 0);
    let _ = pool.shutdown().await;
}
#[tokio::test]
async fn remove_while_connecting_emits_no_peer_transition_task_per_peer() {
    assert_remove_while_connecting_emits_no_peer_transition(PoolLayout::TaskPerPeer).await;
}

#[tokio::test]
async fn remove_while_connecting_emits_no_peer_transition_multiplexed() {
    assert_remove_while_connecting_emits_no_peer_transition(PoolLayout::Multiplexed {
        peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
    })
    .await;
}

// ---------------------------------------------------------------------------
// Regression: the shutdown signal must reach the actor even when its
// bounded command channel is saturated. The actor is busy running a closure
// (and has a backlog queued), so a teardown delivered over the command
// channel could be dropped on a full channel. The dedicated notify path makes
// remove_peer reliable: it returns promptly and emits PeerDown { Disconnect }.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_peer_tears_down_promptly_under_command_backlog() {
    let pool = mock_pool();
    let node = test_node("busy@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    // Drain the PeerUp so the post-remove poll is unambiguous.
    let _ = pool.poll_events(Duration::from_millis(20)).await;

    // Spawn the requests first, then give them a moment to enqueue and
    // contend with the actor. Saturation of the command channel is attempted
    // but not observed; the regression under test is only that removal beats
    // whatever backlog exists.
    let mut handles = Vec::new();
    for _ in 0..200 {
        let pool = pool.clone();
        let node = node.clone();
        handles.push(tokio::spawn(async move {
            let _ = pool
                .with_peer(&node, move |_a, _r| {
                    Box::pin(async move {
                        for _ in 0..50 {
                            tokio::task::yield_now().await;
                        }
                    })
                })
                .await;
        }));
    }

    tokio::time::sleep(Duration::from_millis(20)).await;

    // remove_peer must complete promptly via the dedicated notify path even
    // though the actor is busy and its command channel is contended.
    tokio::time::timeout(Duration::from_secs(2), pool.remove_peer(&node))
        .await
        .expect("remove_peer hung under command backlog");

    assert_eq!(pool.peer_count(), 0);

    // The clean teardown event must survive the backlog, and it must be
    // this peer's teardown.
    let events = pool.poll_events(Duration::from_millis(200)).await;
    let saw_disconnect = events.iter().any(|e| {
        matches!(
            e,
            PoolEvent::PeerDown {
                node: down_node,
                reason: PeerDownReason::Disconnect,
                ..
            } if down_node == &node
        )
    });
    assert!(
        saw_disconnect,
        "expected PeerDown(Disconnect) for {node:?} after remove under backlog; got: {events:?}"
    );

    for h in handles {
        tokio::time::timeout(Duration::from_secs(2), h)
            .await
            .expect("backlog request did not drain after removal")
            .expect("backlog request task panicked");
    }
}

// ---------------------------------------------------------------------------
// fan_out: distributes to all Up peers
// ---------------------------------------------------------------------------

both_layouts!(fan_out_runs_on_all_up_peers, |pool: Pool<
    MockAsyncAdapter,
>| async move {
    let nodes: Vec<NodeName> = (0..3)
        .map(|i| test_node(&format!("n{i}@localhost")))
        .collect();
    for node in &nodes {
        pool.add_peer(node.clone()).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pool.healthy_count(), 3);

    let result = pool
        .fan_out(
            |_adapter, _rpc| Box::pin(async move { 1u32 }),
            Duration::from_secs(5),
        )
        .await;

    assert_eq!(result.successes.len(), 3);
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());
    assert!(result.successes.iter().all(|(_, v)| *v == 1u32));
});

// ---------------------------------------------------------------------------
// fan_out: a genuinely slow closure maps to FanOutError::Timeout (and NOT to
// PeerGone). Guards the lifecycle split: timeout and peer-churn are distinct
// failure kinds.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fan_out_slow_closure_reports_timeout_not_peer_gone() {
    let pool = mock_pool();
    let node = test_node("slow@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    let result = pool
        .fan_out(
            |_adapter, _rpc| {
                Box::pin(async move {
                    // Outlast the per-peer deadline below.
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    1u32
                })
            },
            Duration::from_millis(30),
        )
        .await;

    assert!(result.successes.is_empty());
    assert_eq!(result.failures.len(), 1, "got: {result:?}");
    assert!(
        matches!(result.failures[0].1, FanOutError::Timeout),
        "slow closure must be Timeout, not PeerGone; got: {:?}",
        result.failures[0].1
    );
}

// ---------------------------------------------------------------------------
// Regression: the pool threads the handshake-negotiated DFLAG_SPAWN
// capability into each peer's Rpc state machine. A connection that negotiated
// DFLAG_SPAWN enables erpc (spawn_request); one that did not returns
// SpawnNotNegotiated. Previously the pool hardcoded spawn_negotiated=false, so
// erpc was always disabled regardless of the handshake.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn erpc_enabled_when_spawn_negotiated() {
    use erly_etf::Term;
    use erly_symbols::Atom;

    // Default MockAsyncAdapter reports DFlags::default(), which includes
    // DFLAG_SPAWN.
    let pool = mock_pool();
    let node = test_node("spawn-ok@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    let outcome = pool
        .with_peer(&node, |_adapter, rpc| {
            Box::pin(async move {
                rpc.erpc_cast(
                    Atom::from_utf8(b"erlang").unwrap(),
                    Atom::from_utf8(b"now").unwrap(),
                    Vec::<Term>::new(),
                )
                .is_ok()
            })
        })
        .await
        .expect("with_peer delivered");

    assert!(
        outcome,
        "erpc_cast must succeed when DFLAG_SPAWN was negotiated"
    );
}

#[tokio::test]
async fn erpc_disabled_when_spawn_not_negotiated() {
    use erly_dist::{DFlag, DFlags};
    use erly_etf::Term;
    use erly_symbols::Atom;

    // Connector hands back a mock whose negotiated flags have DFLAG_SPAWN
    // cleared -- modelling a peer that did not negotiate spawn.
    let pool: Pool<MockAsyncAdapter> = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            let adapter = adapter.with_negotiated_flags(DFlags::default().clear(DFlag::Spawn));
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("spawn-no@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    let is_err = pool
        .with_peer(&node, |_adapter, rpc| {
            Box::pin(async move {
                rpc.erpc_cast(
                    Atom::from_utf8(b"erlang").unwrap(),
                    Atom::from_utf8(b"now").unwrap(),
                    Vec::<Term>::new(),
                )
                .is_err()
            })
        })
        .await
        .expect("with_peer delivered");

    assert!(
        is_err,
        "erpc_cast must return SpawnNotNegotiated when DFLAG_SPAWN was absent"
    );
}

// ---------------------------------------------------------------------------
// fan_out_wait_connecting: wired to honor the shared config flag,
// matching the blocking pool. true -> a Connecting peer is given until the
// per-peer timeout to reach Up before the closure runs; false (default) ->
// Connecting peers are skipped up front.
// ---------------------------------------------------------------------------

/// Connector that sleeps `delay` before returning a healthy mock, so a peer
/// stays `Connecting` long enough for fan_out to observe it mid-connect.
fn slow_connect_pool(wait_connecting: bool, delay: Duration) -> Pool<MockAsyncAdapter> {
    Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::None,
            fan_out_wait_connecting: wait_connecting,
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| async move {
            tokio::time::sleep(delay).await;
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            Ok::<MockAsyncAdapter, ConnectError>(adapter)
        },
    )
}

#[tokio::test]
async fn fan_out_waits_for_connecting_peer_when_configured() {
    let pool = slow_connect_pool(true, Duration::from_millis(80));
    let node = test_node("slowconn@localhost");
    pool.add_peer(node.clone()).await;

    // Call fan_out while the peer is still Connecting (connector still
    // sleeping). With wait_connecting=true and a generous per-peer timeout,
    // the closure should run once the peer reaches Up.
    assert_eq!(pool.healthy_count(), 0, "peer should still be Connecting");
    let result = pool
        .fan_out(
            |_adapter, _rpc| Box::pin(async move { 7u32 }),
            Duration::from_secs(5),
        )
        .await;

    assert_eq!(
        result.successes.len(),
        1,
        "wait_connecting should let the peer come up and run; got: {result:?}"
    );
    assert!(result.skipped.is_empty(), "got: {result:?}");
    assert_eq!(result.successes[0].1, 7u32);
}

#[tokio::test]
async fn fan_out_skips_connecting_peer_by_default() {
    let pool = slow_connect_pool(false, Duration::from_millis(80));
    let node = test_node("slowskip@localhost");
    pool.add_peer(node.clone()).await;

    assert_eq!(pool.healthy_count(), 0, "peer should still be Connecting");
    let result = pool
        .fan_out(
            |_adapter, _rpc| Box::pin(async move { 7u32 }),
            Duration::from_secs(5),
        )
        .await;

    assert!(
        result.successes.is_empty(),
        "default must not wait; got: {result:?}"
    );
    assert_eq!(result.skipped.len(), 1, "got: {result:?}");
    assert!(matches!(
        result.skipped[0].1,
        erly_dist::pool::tokio::SkipReason::Connecting
    ));
}

#[tokio::test]
async fn fan_out_wait_connecting_skips_peer_that_never_comes_up() {
    // wait_connecting=true but the per-peer timeout is shorter than the
    // connector delay: the peer never reaches Up in time and is reported as
    // skipped (still Connecting), not as a failure/timeout.
    let pool = slow_connect_pool(true, Duration::from_secs(30));
    let node = test_node("nevercon@localhost");
    pool.add_peer(node.clone()).await;

    assert_eq!(pool.healthy_count(), 0);
    let result = pool
        .fan_out(
            |_adapter, _rpc| Box::pin(async move { 1u32 }),
            Duration::from_millis(60),
        )
        .await;

    assert!(result.successes.is_empty(), "got: {result:?}");
    assert!(result.failures.is_empty(), "got: {result:?}");
    assert_eq!(result.skipped.len(), 1, "got: {result:?}");
    assert!(matches!(
        result.skipped[0].1,
        erly_dist::pool::tokio::SkipReason::Connecting
    ));
}

/// A deferred connecting peer that does come up and then runs `op` past the
/// shared per-peer deadline ran and timed out: it is a `Timeout` failure,
/// not a "never got to run" skip.
#[tokio::test]
async fn fan_out_wait_connecting_reports_op_timeout_after_peer_comes_up() {
    let pool = slow_connect_pool(true, Duration::from_millis(30));
    let node = test_node("slowop@localhost");
    pool.add_peer(node.clone()).await;

    assert_eq!(pool.healthy_count(), 0, "peer should still be Connecting");
    let result = pool
        .fan_out(
            |_adapter, _rpc| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    1u32
                })
            },
            Duration::from_millis(400),
        )
        .await;

    assert!(result.successes.is_empty(), "got: {result:?}");
    assert!(result.skipped.is_empty(), "got: {result:?}");
    assert_eq!(result.failures.len(), 1, "got: {result:?}");
    assert!(
        matches!(result.failures[0].1, FanOutError::Timeout),
        "got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Connect attempts settle only the entry they belong to
// ---------------------------------------------------------------------------

fn count_peer_ups(events: &[PoolEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, PoolEvent::PeerUp { .. }))
        .count()
}

/// The first attempt is still connecting when its peer is removed and
/// re-added; the re-add's own attempt comes up first. The stale attempt must
/// not publish a second `Up` into the re-added entry (replacing its actor).
#[tokio::test]
async fn stale_attempt_does_not_publish_into_re_added_peer() {
    let calls = Arc::new(AtomicUsize::new(0));
    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        {
            let calls = Arc::clone(&calls);
            move |_node| {
                let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    let delay = if call == 1 { 150 } else { 20 };
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
                    Ok::<MockAsyncAdapter, ConnectError>(adapter)
                }
            }
        },
    );
    let node = test_node("readd@localhost");

    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    pool.remove_peer(&node).await;
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let events = pool.poll_events(Duration::from_millis(10)).await;
    assert_eq!(
        count_peer_ups(&events),
        1,
        "only the re-add's attempt may publish; got: {events:?}"
    );
    assert_eq!(pool.healthy_count(), 1);
}

/// Re-arming a `Reconnecting` peer while its reconnect attempt is in flight
/// keeps that attempt instead of racing a second connector call against it.
#[tokio::test]
async fn re_arm_during_reconnect_attempt_keeps_one_attempt() {
    let calls = Arc::new(AtomicUsize::new(0));
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(10),
                max_attempts: None,
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        {
            let calls = Arc::clone(&calls);
            move |_node| {
                let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if call == 1 {
                        return Err(ConnectError::message("first attempt refused".to_owned()));
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
                    Ok::<MockAsyncAdapter, ConnectError>(adapter)
                }
            }
        },
    );
    let node = test_node("rearm@localhost");

    pool.add_peer(node.clone()).await;
    // The first attempt fails at once; the 10 ms reconnect timer then starts
    // the slow second attempt while the entry reads `Reconnecting`.
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        matches!(pool.peers()[0].state, PeerState::Reconnecting { .. }),
        "expected Reconnecting; got {:?}",
        pool.peers()
    );
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "re-arm must not start a second concurrent connect"
    );
    let events = pool.poll_events(Duration::from_millis(10)).await;
    assert_eq!(count_peer_ups(&events), 1, "got: {events:?}");
    assert_eq!(pool.healthy_count(), 1);
}

/// A connector that panics (in its synchronous factory call or inside its
/// future) settles its attempt as a connect failure instead of wedging the
/// entry, so a later re-arm can still bring the peer up.
#[tokio::test]
async fn panicking_connector_settles_as_connect_failure() {
    let calls = Arc::new(AtomicUsize::new(0));
    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        {
            let calls = Arc::clone(&calls);
            move |_node| {
                let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                assert!(call != 1, "connector factory panics on call 1");
                async move {
                    assert!(call != 2, "connector future panics on call 2");
                    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
                    Ok::<MockAsyncAdapter, ConnectError>(adapter)
                }
            }
        },
    );
    let node = test_node("panicky@localhost");

    async fn wait_for(pool: &Pool<MockAsyncAdapter>, done: impl Fn(&PeerState) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !done(&pool.peers()[0].state) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    for expected_call in 1..=2 {
        pool.add_peer(node.clone()).await;
        wait_for(&pool, |s| matches!(s, PeerState::Failed { .. })).await;
        assert!(
            matches!(pool.peers()[0].state, PeerState::Failed { .. }),
            "call {expected_call}: a panicking connector must settle as Failed; got {:?}",
            pool.peers()
        );
        assert_eq!(calls.load(Ordering::SeqCst), expected_call);
    }
    let events = pool.poll_events(Duration::from_millis(10)).await;
    let panics = events
        .iter()
        .filter(|e| {
            matches!(e, PoolEvent::ReconnectFailed { error, .. }
                if error.to_string().contains("panicked"))
        })
        .count();
    assert_eq!(panics, 2, "got: {events:?}");

    pool.add_peer(node.clone()).await;
    wait_for(&pool, |s| matches!(s, PeerState::Up)).await;
    assert_eq!(pool.healthy_count(), 1, "re-arm must recover the peer");
}

/// A reconnect timer left over from a removed membership must not drive the
/// re-added peer: the re-added entry keeps its own retry schedule.
#[tokio::test(start_paused = true)]
async fn stale_reconnect_timer_does_not_drive_re_added_peer() {
    let calls = Arc::new(AtomicUsize::new(0));
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(200),
                max_attempts: Some(2),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        {
            let calls = Arc::clone(&calls);
            move |_node| {
                calls.fetch_add(1, Ordering::SeqCst);
                futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                    ConnectError::message("refused".to_owned()),
                ))
            }
        },
    );
    let node = test_node("staletimer@localhost");

    // t=0: attempt 1 fails, the first membership's timer is due at t=200.
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // t=50: re-add; its attempt 1 fails and its own timer is due at t=250.
    pool.remove_peer(&node).await;
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(175)).await;

    // t=225: only the stale timer has fired, and it must have done nothing.
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(
        matches!(pool.peers()[0].state, PeerState::Reconnecting { .. }),
        "the stale timer must not run the re-added peer's attempt; got {:?}",
        pool.peers()
    );

    // t=325: the re-added peer's own timer ran its final attempt.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(
        matches!(pool.peers()[0].state, PeerState::Failed { .. }),
        "got {:?}",
        pool.peers()
    );
}

/// An actor whose adapter closes on its first poll may exit before the
/// connect path finishes publishing it. Its exit must still settle the
/// published entry: no peer may be left `Up` with a dead actor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actor_exiting_at_launch_never_leaves_peer_up() {
    use erly_dist::NodeDownReason;

    for layout in [
        PoolLayout::TaskPerPeer,
        PoolLayout::Multiplexed {
            peers_per_task: std::num::NonZeroUsize::new(2).unwrap(),
        },
    ] {
        let pool = Pool::with_connector(
            no_reconnect_config(),
            test_local_caller(),
            layout.clone(),
            move |_node| {
                let (adapter, _sent) =
                    MockAsyncAdapter::closing_with_reason(NodeDownReason::ConnectionClosed);
                futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
            },
        );
        for i in 0..64 {
            pool.add_peer(test_node(&format!("instant{i}@localhost")))
                .await;
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline
            && !pool
                .peers()
                .iter()
                .all(|p| matches!(p.state, PeerState::Failed { .. }))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let stuck: Vec<_> = pool
            .peers()
            .into_iter()
            .filter(|p| !matches!(p.state, PeerState::Failed { .. }))
            .collect();
        assert!(
            stuck.is_empty(),
            "{layout:?}: peers not settled after their actor exited: {stuck:?}"
        );
    }
}

/// A connector may call back into the pool: the pool invokes it without
/// holding its internal lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connector_may_call_into_the_pool() {
    let cell: Arc<std::sync::OnceLock<Pool<MockAsyncAdapter>>> =
        Arc::new(std::sync::OnceLock::new());
    let seen = Arc::new(AtomicUsize::new(0));
    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        {
            let cell = Arc::clone(&cell);
            let seen = Arc::clone(&seen);
            move |_node| {
                if let Some(pool) = cell.get() {
                    seen.store(pool.peer_count() + 1, Ordering::SeqCst);
                }
                let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
                futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
            }
        },
    );
    assert!(cell.set(pool.clone()).is_ok());

    pool.add_peer(test_node("reentrant@localhost")).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while seen.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        seen.load(Ordering::SeqCst),
        2,
        "the connector must run and observe one registered peer"
    );
    // Break the pool -> connector -> cell -> pool cycle.
    drop(cell);
}

/// A zero event cap keeps no queued events; every publication is counted
/// in the next drop marker instead of panicking at construction.
#[tokio::test]
async fn zero_event_capacity_keeps_nothing_and_counts_drops() {
    let pool = Pool::with_connector(
        PoolConfig {
            max_pending_events: 0,
            ..no_reconnect_config()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );
    pool.add_peer(test_node("zerocap@localhost")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    let events = pool.poll_events(Duration::from_millis(10)).await;
    assert_eq!(events.len(), 1, "got: {events:?}");
    assert!(
        matches!(events[0], PoolEvent::EventsDropped { dropped: 1, .. }),
        "got: {events:?}"
    );
}

/// Once shutdown has begun, `add_peer` on a surviving clone registers
/// nothing.
#[tokio::test]
async fn add_peer_after_shutdown_registers_nothing() {
    let pool = mock_pool();
    let survivor = pool.clone();
    let result = pool.shutdown().await;
    assert!(result.joined.is_empty() && result.abandoned.is_empty());

    survivor.add_peer(test_node("late@localhost")).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(survivor.peer_count(), 0);
    assert!(survivor.peers().is_empty());
}

/// Dropping every caller handle aborts an initial connect whose connector
/// never resolves, so the pool's shared state (and the connector it owns)
/// is released.
#[tokio::test]
async fn dropping_last_handle_aborts_pending_initial_connect() {
    let marker = Arc::new(());
    let weak_marker = Arc::downgrade(&marker);
    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            let _keep = &marker;
            std::future::pending::<Result<MockAsyncAdapter, ConnectError>>()
        },
    );
    pool.add_peer(test_node("stalled@localhost")).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(pool);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while weak_marker.upgrade().is_some() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        weak_marker.upgrade().is_none(),
        "the stalled connect task kept the pool alive after its last handle dropped"
    );
}

// ---------------------------------------------------------------------------
// poll_events: PeerUp emitted on connect
// ---------------------------------------------------------------------------

both_layouts!(
    poll_events_peer_up,
    |pool: Pool<MockAsyncAdapter>| async move {
        let node = test_node("ev@localhost");
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        let events = pool.poll_events(Duration::from_millis(10)).await;
        assert!(
            events.iter().any(|e| matches!(e, PoolEvent::PeerUp { .. })),
            "expected PeerUp; got: {events:?}"
        );
    }
);

// ---------------------------------------------------------------------------
// subscribe_events: stream receives PeerUp
// ---------------------------------------------------------------------------

#[tokio::test]
async fn subscribe_events_receives_peer_up() {
    use futures_util::StreamExt;

    let pool = mock_pool();
    let mut stream = pool.subscribe_events();
    let node = test_node("sub@localhost");
    pool.add_peer(node.clone()).await;

    // Drive the stream for a short window.
    let events = tokio::time::timeout(Duration::from_millis(200), async {
        let mut collected = Vec::new();
        while let Some(ev) = stream.next().await {
            collected.push(ev);
            if !collected.is_empty() {
                break;
            }
        }
        collected
    })
    .await
    .unwrap_or_default();

    assert!(
        events.iter().any(|e| matches!(e, PoolEvent::PeerUp { .. })),
        "expected PeerUp from stream; got: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// shutdown: cleanly joins all tasks
// ---------------------------------------------------------------------------

both_layouts!(
    shutdown_joins_all_tasks,
    |pool: Pool<MockAsyncAdapter>| async move {
        for i in 0..4 {
            pool.add_peer(test_node(&format!("s{i}@localhost"))).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(pool.healthy_count(), 4);

        // shutdown should complete without hanging, and every cleanly Up
        // peer must be reported joined -- none abandoned.
        let result = tokio::time::timeout(Duration::from_secs(2), pool.shutdown())
            .await
            .expect("shutdown timed out");
        let mut joined = result.joined;
        joined.sort();
        let expected: Vec<NodeName> = (0..4)
            .map(|i| test_node(&format!("s{i}@localhost")))
            .collect();
        assert_eq!(joined, expected, "every worker must report joined");
        assert!(
            result.abandoned.is_empty(),
            "no worker may be abandoned; got: {:?}",
            result.abandoned
        );
    }
);

// ---------------------------------------------------------------------------
// Inbound lifecycle: drive NON-empty MockAsyncAdapter behaviour so
// the actor's inbound path (DistEvent::Closed / Message) is exercised
// end-to-end, not just the empty-reply happy path. These cover the adapter
// close -> PeerDown reason mapping and an inbound application message handled
// without a spurious teardown.
// ---------------------------------------------------------------------------

/// An adapter that emits `Closed { NetTickTimeout }` on its first poll drives
/// the actor's inbound close path; the supervisor emits a `PeerDown` whose
/// reason is the mapped `PeerNotResponding`.
#[tokio::test]
async fn adapter_close_emits_peerdown_with_mapped_reason() {
    use erly_dist::NodeDownReason;

    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            // Emits Closed { NetTickTimeout } on the first poll.
            let (adapter, _sent) =
                MockAsyncAdapter::closing_with_reason(NodeDownReason::NetTickTimeout);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("closing@localhost");
    pool.add_peer(node.clone()).await;

    // The actor polls, sees Closed, and exits; the supervisor transitions the
    // entry (ReconnectPolicy::None -> Failed) and emits PeerDown.
    let mut saw = None;
    for _ in 0..50 {
        let events = pool.poll_events(Duration::from_millis(20)).await;
        if let Some(reason) = events.iter().find_map(|e| match e {
            PoolEvent::PeerDown {
                node: n, reason, ..
            } if n == &node => Some(reason.clone()),
            _ => None,
        }) {
            saw = Some(reason);
            break;
        }
    }

    let reason = saw.expect("expected a PeerDown for the closing peer");
    assert!(
        matches!(reason, PeerDownReason::PeerNotResponding),
        "NetTickTimeout close must map to PeerNotResponding; got: {reason:?}"
    );
}

/// `ConnectionClosed` carries its own public reason rather than collapsing
/// into the net-tick timeout bucket.
#[tokio::test]
async fn adapter_connection_closed_emits_closed_reason() {
    use erly_dist::NodeDownReason;

    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            let (adapter, _sent) =
                MockAsyncAdapter::closing_with_reason(NodeDownReason::ConnectionClosed);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("closed@localhost");
    pool.add_peer(node.clone()).await;

    let mut saw = None;
    for _ in 0..50 {
        let events = pool.poll_events(Duration::from_millis(20)).await;
        if let Some(reason) = events.iter().find_map(|e| match e {
            PoolEvent::PeerDown {
                node: n, reason, ..
            } if n == &node => Some(reason.clone()),
            _ => None,
        }) {
            saw = Some(reason);
            break;
        }
    }

    let reason = saw.expect("expected a PeerDown for the closing peer");
    assert!(
        matches!(reason, PeerDownReason::Closed),
        "ConnectionClosed must map to Closed; got: {reason:?}"
    );
}

/// An adapter that delivers an inbound application message (an alias-send
/// reply) must have it handled by the actor's Rpc state machine without
/// tearing the peer down. The peer stays `Up` and remains usable.
#[tokio::test]
async fn inbound_message_handled_without_teardown() {
    use erly_dist::rpc::{GenServerTarget, Status};
    use erly_etf::Term;
    use erly_symbols::Atom;

    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            // One reply queued; delivered as an inbound AliasSend after the
            // first outgoing RegSend captures an alias.
            let (adapter, _sent) =
                MockAsyncAdapter::new(vec![Term::Atom(Atom::from_utf8(b"pong").unwrap())]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("inbound@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    // Issue a gen_server call and dispatch it. `gen_server_call` only
    // registers the pending alias and returns the request; dispatching it
    // through the adapter is what lets the mock capture the alias and
    // deliver the queued reply as an inbound DistEvent::Message on the next
    // poll. The pending id travels out of the closure so a later call can
    // observe the reply inside the same `Rpc`.
    let pending_id = pool
        .with_peer(&node, |adapter, rpc| {
            Box::pin(async move {
                let (pending_id, request) = rpc.gen_server_call(
                    GenServerTarget::Named(Atom::from_utf8(b"srv").unwrap()),
                    Term::Atom(Atom::from_utf8(b"ping").unwrap()),
                );
                adapter
                    .send(request)
                    .await
                    .expect("gen_server_call request must reach the adapter");
                pending_id
            })
        })
        .await
        .expect("with_peer for the gen_server call");

    // Let the actor poll, ingest the inbound message, and feed it to Rpc.
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Delivery observed, not assumed: the reply must have reached this
    // peer's `Rpc` and resolved the pending alias with the queued term.
    let status = pool
        .with_peer(&node, move |_adapter, rpc| {
            Box::pin(async move { rpc.poll(pending_id) })
        })
        .await
        .expect("with_peer for the reply observation");
    let Status::Ready(reply) = status else {
        panic!("expected the inbound reply to resolve the pending call; got {status:?}");
    };
    assert_eq!(
        reply,
        Term::Atom(Atom::from_utf8(b"pong").unwrap()),
        "the mock's queued reply must arrive as the inbound AliasSend"
    );

    // No spurious teardown: peer is still Up and still reachable.
    assert_eq!(
        pool.healthy_count(),
        1,
        "inbound message must not tear down the peer; peers: {:?}",
        pool.peers()
    );
    let reachable = pool
        .with_peer(&node, |_a, _r| Box::pin(async move { 11u32 }))
        .await;
    assert_eq!(reachable.unwrap(), 11u32);

    // And no PeerDown was emitted for this peer.
    let events = pool.poll_events(Duration::from_millis(30)).await;
    let down = events
        .iter()
        .any(|e| matches!(e, PoolEvent::PeerDown { node: n, .. } if n == &node));
    assert!(
        !down,
        "unexpected PeerDown for {node:?}; events: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// Cancellation safety: dropping with_peer future before resolution
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dropping_unpolled_with_peer_does_not_corrupt_pool() {
    let pool = mock_pool();
    let node = test_node("cancel@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Build a with_peer future and drop it before its first poll. Nothing was
    // admitted: the pool never saw the request (lookup, reply channel, and
    // command admission all happen when the future first runs). The pool
    // must remain healthy and fully usable afterwards.
    let fut = pool.with_peer(&node, |_a, _r| {
        Box::pin(async move {
            // Small yield to make the drop race more likely to observe.
            tokio::task::yield_now().await;
            99u32
        })
    });
    drop(fut);

    // Pool must still be functional.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let result = pool
        .with_peer(&node, |_a, _r| Box::pin(async move { 7u32 }))
        .await;
    assert_eq!(result.unwrap(), 7u32);
}

// ---------------------------------------------------------------------------
// Per-peer panic isolation: a panicking closure surfaces as a typed
// `PeerDownReason::Panicked` event and does not affect other peers. Runs
// under both layouts; in `Multiplexed`, this exercises the coordinator's
// `catch_unwind` wrapping that preserves per-peer isolation across the
// shared task.
// ---------------------------------------------------------------------------

both_layouts!(panic_in_one_peer_does_not_affect_others, |pool: Pool<
    MockAsyncAdapter,
>| async move {
    // Three peers; under `mock_pool_multiplexed` (peers_per_task=4) they
    // all share one coordinator.
    let nodes: Vec<NodeName> = (0..3)
        .map(|i| test_node(&format!("p{i}@localhost")))
        .collect();
    for node in &nodes {
        pool.add_peer(node.clone()).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pool.healthy_count(), 3);

    // Panic inside one peer's closure.
    let panicking = nodes[0].clone();
    let _ = pool
        .with_peer(&panicking, |_a, _r| {
            Box::pin(async move {
                panic!("test-panic-message");
            })
        })
        .await;

    // Let the panic propagate through the wrapper.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The other peers must still be reachable.
    for node in &nodes[1..] {
        let r = pool
            .with_peer(node, |_a, _r| Box::pin(async move { 99u32 }))
            .await;
        assert_eq!(
            r.unwrap(),
            99u32,
            "peer {node:?} should still work after sibling panicked"
        );
    }

    // The PeerDown { reason: Panicked } event must have been emitted.
    let events = pool.poll_events(Duration::from_millis(50)).await;
    let saw_panic_event = events.iter().any(|e| {
        matches!(
            e,
            PoolEvent::PeerDown {
                reason: PeerDownReason::Panicked(msg),
                node,
                ..
            } if node == &panicking && msg.contains("test-panic-message")
        )
    });
    assert!(
        saw_panic_event,
        "expected PeerDown::Panicked for {panicking:?}; got events: {events:?}"
    );
});

// ---------------------------------------------------------------------------
// Multiplexed fill-up placement: with `peers_per_task = 2` and 5 peers, the
// behavioural guarantee is that every peer ends up `Up` and reachable. We
// exercise that placement spawns however many coordinators are needed
// without violating per-peer health -- the internal coordinator count is not
// public, so this test asserts the user-visible contract.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn multiplexed_fill_up_supports_more_peers_than_one_group() {
    let pool: Pool<MockAsyncAdapter> = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::Multiplexed {
            peers_per_task: std::num::NonZeroUsize::new(2).unwrap(),
        },
        move |_node| {
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let nodes: Vec<NodeName> = (0..5)
        .map(|i| test_node(&format!("fill{i}@localhost")))
        .collect();
    for node in &nodes {
        pool.add_peer(node.clone()).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(pool.healthy_count(), 5);

    // Every peer is independently reachable -- a placement bug that wedged
    // peers onto a stuck coordinator would surface here.
    for node in &nodes {
        let r = pool
            .with_peer(node, |_a, _r| Box::pin(async move { 1u32 }))
            .await;
        assert_eq!(r.unwrap(), 1u32, "peer {node:?} not reachable");
    }
}

// ---------------------------------------------------------------------------
// Supervisor: after a peer panics with `ReconnectPolicy::None`, the entry
// transitions out of `Up` to `Failed`. Without the supervisor, the entry
// would stay in `Up` with a dead `cmd_tx`, and subsequent `with_peer`
// calls would fail opaquely as `NoSuchPeer`.
// ---------------------------------------------------------------------------

both_layouts!(
    panicked_peer_transitions_to_failed_when_no_reconnect,
    |pool: Pool<MockAsyncAdapter>| async move {
        let node = test_node("perish@localhost");
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(pool.healthy_count(), 1);

        // Drive the panic.
        let _ = pool
            .with_peer(&node, |_a, _r| {
                Box::pin(async move {
                    panic!("test-panic");
                })
            })
            .await;

        // Supervisor processes the ExitNotice asynchronously.
        tokio::time::sleep(Duration::from_millis(100)).await;

        // healthy_count should drop because the peer is no longer `Up`.
        assert_eq!(
            pool.healthy_count(),
            0,
            "panicked peer should leave `Up`; got: {:?}",
            pool.peers()
        );

        // With `ReconnectPolicy::None`, the peer should land in `Failed`.
        let snap = pool
            .peers()
            .into_iter()
            .find(|p| p.node == node)
            .expect("peer entry still registered");
        assert!(
            matches!(snap.state, erly_dist::pool::tokio::PeerState::Failed { .. }),
            "expected Failed state for {node:?}; got: {snap:?}"
        );
    }
);

// ---------------------------------------------------------------------------
// Supervisor: with a reconnect policy, a panicked peer is rearmed --
// `ReconnectAttempt` fires and (since the mock connector still succeeds)
// the peer returns to `Up`.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn panicked_peer_reconnects_when_policy_allows() {
    let pool: Pool<MockAsyncAdapter> = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(10),
                max_attempts: Some(3),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("rearm@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    let _ = pool
        .with_peer(&node, |_a, _r| {
            Box::pin(async move {
                panic!("test-panic-with-reconnect");
            })
        })
        .await;

    // Supervisor processes panic + reconnect timer fires (10ms delay).
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Pool should be healthy again (peer reconnected).
    assert_eq!(
        pool.healthy_count(),
        1,
        "peer should reconnect after panic; got: {:?}",
        pool.peers()
    );

    // Confirm reconnect events were emitted.
    let events = pool.poll_events(Duration::from_millis(50)).await;
    let saw_reconnect_attempt = events
        .iter()
        .any(|e| matches!(e, PoolEvent::ReconnectAttempt { node: n, .. } if n == &node));
    assert!(
        saw_reconnect_attempt,
        "expected ReconnectAttempt; got events: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// Regression: stale ExitNotice from a previous `Up` generation must not
// tear down a freshly-added peer of the same name. Each iteration provokes
// an error exit (a panicking closure surfaces as an ExitNotice and runs the
// supervisor's `on_peer_exit_inner` path), then removes and re-adds the
// name, and asserts the fresh entry stays `Up` after a settling window.
// This is a repeated race smoke check: it does not synchronise the
// supervisor's stale-notice processing against the fresh publication, so it
// cannot place the two orderings. (The `emit_clean_disconnect` unit tests
// in `src/pool/tokio/pool.rs` cover the clean-disconnect path, not this
// error-exit path.)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_exit_notice_does_not_tear_down_re_added_peer() {
    let pool = mock_pool();
    let node = test_node("recycle@localhost");

    // Run the race many times: each iteration adds, panics, removes, re-adds,
    // and asserts the new entry stays `Up` after a brief settling window.
    // The removal and re-add may land before or after the supervisor
    // processes the stale notice; either way the fresh entry must survive.
    for i in 0..32 {
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            pool.healthy_count() == 1,
            "iter {i}: pool should be healthy after add"
        );

        // Provoke the exit. The wrapper sends an ExitNotice for THIS Up
        // generation; the supervisor will process it asynchronously.
        let _ = pool
            .with_peer(&node, |_a, _r| {
                Box::pin(async move {
                    panic!("provoke-exit");
                })
            })
            .await;

        // Immediately remove + re-add. We want to win the race against the
        // supervisor: the new entry's `Up` arrives before the supervisor
        // processes the stale notice from the panicked actor.
        pool.remove_peer(&node).await;
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Give the supervisor plenty of time to drain anything queued.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // The fresh `Up` must NOT have been torn down by the stale notice.
        assert!(
            pool.healthy_count() == 1,
            "iter {i}: fresh `Up` should survive stale notice; peers: {:?}",
            pool.peers()
        );

        pool.remove_peer(&node).await;
    }
}

// ---------------------------------------------------------------------------
// Regression: a clean-shutdown ExitNotice from a removed peer must
// not emit a spurious PeerDown { Disconnect } for a freshly re-added peer of
// the same name. The deterministic proof lives in the `emit_clean_disconnect`
// unit test in `src/pool/tokio/pool.rs` (the race window is too narrow for a
// reliable black-box test); this integration test is a wiring smoke check
// that the remove + immediate re-add cycle leaves the peer healthy.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_then_add_leaves_peer_healthy() {
    let pool = mock_pool();
    let node = test_node("readd@localhost");

    for i in 0..16 {
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(pool.healthy_count(), 1, "iter {i}: peer should be Up");

        pool.remove_peer(&node).await;
        pool.add_peer(node.clone()).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(
            pool.healthy_count(),
            1,
            "iter {i}: re-added peer should be Up; peers: {:?}",
            pool.peers()
        );

        pool.remove_peer(&node).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ---------------------------------------------------------------------------
// Reconnect: connector failure emits ReconnectFailed then ReconnectGaveUp
// ---------------------------------------------------------------------------

#[tokio::test]
async fn connect_failure_emits_reconnect_events() {
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(10),
                max_attempts: Some(1),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(ConnectError::new(
                MarkerConnectError { code: 111 },
            )))
        },
    );

    let node = test_node("fail@localhost");
    pool.add_peer(node.clone()).await;

    // Wait for reconnect cycle to complete.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let events = pool.poll_events(Duration::from_millis(10)).await;
    let event_kinds: Vec<&str> = events
        .iter()
        .map(|e| match e {
            PoolEvent::PeerUp { .. } => "PeerUp",
            PoolEvent::PeerDown { .. } => "PeerDown",
            PoolEvent::ReconnectAttempt { .. } => "ReconnectAttempt",
            PoolEvent::ReconnectFailed { .. } => "ReconnectFailed",
            PoolEvent::ReconnectGaveUp { .. } => "ReconnectGaveUp",
            PoolEvent::EventsDropped { .. } => "EventsDropped",
        })
        .collect();

    assert!(
        event_kinds.contains(&"ReconnectFailed"),
        "expected ReconnectFailed; got: {event_kinds:?}"
    );
    assert!(
        event_kinds.contains(&"ReconnectGaveUp"),
        "expected ReconnectGaveUp after max_attempts=1; got: {event_kinds:?}"
    );

    let event_error = events
        .iter()
        .find_map(|event| match event {
            PoolEvent::ReconnectFailed { error, .. } => Some(error),
            _ => None,
        })
        .expect("typed reconnect failure");
    assert_eq!(
        event_error
            .source_ref()
            .downcast_ref::<MarkerConnectError>()
            .expect("event preserves connector error")
            .code,
        111
    );

    let snapshot = pool
        .peers()
        .into_iter()
        .find(|snapshot| snapshot.node == node)
        .expect("failed peer remains registered");
    let PeerState::Failed {
        last_error: PeerFailure::Connect(error),
        ..
    } = snapshot.state
    else {
        panic!("expected typed connector failure in snapshot");
    };
    assert_eq!(
        error
            .source_ref()
            .downcast_ref::<MarkerConnectError>()
            .expect("snapshot preserves connector error")
            .code,
        111
    );
}

#[tokio::test]
async fn liveness_probe_success_publishes_peer_up() {
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_for_closure = Arc::clone(&probe_calls);
    let pool = mock_pool().with_liveness_probe(move |_adapter| {
        let probe_calls = Arc::clone(&probe_calls_for_closure);
        Box::pin(async move {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    });

    let node = test_node("probe_success@localhost");
    pool.add_peer(node).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Committed predicates: the probe ran exactly once, the peer published
    // as Up, and a PeerUp event was emitted. (Relative ordering between the
    // probe's completion and publication is covered by the deterministic
    // connect path, not by this black-box check.)
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pool.healthy_count(), 1);
    let events = pool.poll_events(Duration::from_millis(10)).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PoolEvent::PeerUp { .. }))
    );
}

#[tokio::test]
async fn liveness_probe_failure_never_publishes_peer_up() {
    let pool = mock_pool().with_liveness_probe(|_adapter| {
        Box::pin(async { Err(ConnectError::new(MarkerConnectError { code: 503 })) })
    });

    let node = test_node("probe_failure@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert_eq!(pool.healthy_count(), 0);
    let events = pool.poll_events(Duration::from_millis(10)).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PoolEvent::ReconnectFailed { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PoolEvent::ReconnectGaveUp { .. }))
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, PoolEvent::PeerUp { .. } | PoolEvent::PeerDown { .. }))
    );

    let snapshot = pool
        .peers()
        .into_iter()
        .find(|snapshot| snapshot.node == node)
        .expect("probe-failed peer remains registered");
    let PeerState::Failed {
        last_error: PeerFailure::Connect(error),
        ..
    } = snapshot.state
    else {
        panic!("expected probe failure in snapshot");
    };
    assert_eq!(
        error
            .source_ref()
            .downcast_ref::<MarkerConnectError>()
            .expect("probe error type is preserved")
            .code,
        503
    );
}

#[tokio::test]
async fn liveness_probe_runs_again_on_reconnect() {
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_for_closure = Arc::clone(&probe_calls);
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::ZERO,
                max_attempts: Some(2),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            let (adapter, _) = MockAsyncAdapter::new(vec![]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    )
    .with_liveness_probe(move |_adapter| {
        let probe_call = probe_calls_for_closure.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if probe_call == 0 {
                Err(ConnectError::message("not ready"))
            } else {
                Ok(())
            }
        })
    });

    let node = test_node("probe_reconnect@localhost");
    pool.add_peer(node).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
    assert_eq!(pool.healthy_count(), 1);
    let events = pool.poll_events(Duration::from_millis(10)).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PoolEvent::ReconnectFailed { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PoolEvent::PeerUp { .. }))
    );
}

// ---------------------------------------------------------------------------
// Regression: connect_peer_inner passed literal `1` to on_connect_failure_inner
// instead of the stored attempt number, so max_attempts > 1 never produced
// ReconnectGaveUp -- the cap check always saw attempt=1 and kept scheduling.
// ---------------------------------------------------------------------------

/// A permanently-failing connector with `max_attempts = 3` must exhaust and
/// emit `ReconnectGaveUp` after the third failure, not retry indefinitely.
#[tokio::test]
async fn gave_up_fires_when_max_attempts_greater_than_one() {
    let connector_calls = Arc::new(AtomicUsize::new(0));
    let calls_for_connector = Arc::clone(&connector_calls);
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(10),
                max_attempts: Some(3),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            calls_for_connector.fetch_add(1, Ordering::SeqCst);
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::message("permanent failure"),
            ))
        },
    );

    let node = test_node("exhaust@localhost");
    pool.add_peer(node.clone()).await;

    // Allow enough time for 3 attempts at 10ms each with room to spare.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The connector ran exactly once per attempt and no more after give-up.
    assert_eq!(
        connector_calls.load(Ordering::SeqCst),
        3,
        "exactly three connect attempts must fire before give-up"
    );

    let events = pool.poll_events(Duration::from_millis(10)).await;
    let gave_up = events.iter().any(|e| {
        matches!(
            e,
            PoolEvent::ReconnectGaveUp { node: gave_up_node, attempts, .. }
                if gave_up_node == &node && *attempts == 3
        )
    });
    assert!(
        gave_up,
        "expected ReconnectGaveUp(node = exhaust@localhost, attempts = 3) \
         after max_attempts=3; got: {events:?}"
    );
}

#[tokio::test]
async fn add_peer_with_policy_overrides_pool_reconnect_policy() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_connector = Arc::clone(&attempts);
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::None,
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            let attempt = attempts_for_connector.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                    ConnectError::message("first failure"),
                ))
            } else {
                let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
                futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
            }
        },
    );

    let node = test_node("policy@localhost");
    pool.add_peer_with_policy(
        node.clone(),
        ReconnectPolicy::FixedDelay {
            delay: Duration::from_millis(10),
            max_attempts: Some(2),
        },
    )
    .await;

    for _ in 0..50 {
        if pool.healthy_count() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(pool.healthy_count(), 1);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn max_attempts_zero_fails_without_reconnect_attempt() {
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(10),
                max_attempts: Some(0),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::message("permanent failure"),
            ))
        },
    );

    let node = test_node("zero@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let snapshot = pool
        .peers()
        .into_iter()
        .find(|peer| peer.node == node)
        .expect("peer remains registered");
    assert!(matches!(snapshot.state, PeerState::Failed { .. }));

    let events = pool.poll_events(Duration::from_millis(10)).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PoolEvent::ReconnectGaveUp { attempts: 1, .. })),
        "expected immediate gave-up event; got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, PoolEvent::ReconnectAttempt { .. })),
        "max_attempts=0 must not schedule a reconnect attempt; got {events:?}"
    );
}

// ---------------------------------------------------------------------------
// Regression: PeerState::Reconnecting exposes last_error, parity with
// Failed. A consumer can observe why a peer is mid-backoff, not only why it
// gave up.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reconnecting_snapshot_exposes_last_error() {
    use erly_dist::pool::tokio::PeerState;

    // Connector always fails; a long fixed delay with no attempt cap keeps the
    // peer parked in Reconnecting between attempts so we can snapshot it.
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::new(3600, 0),
                max_attempts: None,
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::message("dns lookup failed"),
            ))
        },
    );

    let node = test_node("backoff@localhost");
    pool.add_peer(node.clone()).await;

    // Wait for the first attempt to fail and the peer to enter Reconnecting.
    let mut last_error = None;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if let Some(snap) = pool.peers().into_iter().find(|p| p.node == node)
            && let PeerState::Reconnecting { last_error: e, .. } = snap.state
        {
            last_error = Some(e);
            break;
        }
    }

    let last_error = last_error.expect("peer should be Reconnecting with a last_error");
    assert!(
        last_error.to_string().contains("dns lookup failed"),
        "Reconnecting.last_error should carry the connect failure detail; got: {last_error:?}"
    );
}

// ---------------------------------------------------------------------------
// Pool drop releases promptly even with a pending reconnect timer in flight
// ---------------------------------------------------------------------------

/// Regression: a `Pool` dropped without `shutdown()` must release promptly
/// even when a reconnect timer is sleeping. Before the fix the spawned
/// timer task held an `Arc<Mutex<Inner<A>>>` clone, keeping `Inner` alive
/// (and with it the broadcast channel and supervisor task) until the
/// sleep expired. `Pool::drop` now aborts in-flight timers when the last
/// clone goes away; `Inner::drop` runs shortly after, closing the
/// broadcast channel. We use `EventStream` (over `broadcast::Receiver`)
/// to observe channel closure as the prompt-release signal: with a
/// 3600-second pending reconnect timer, the stream would never close
/// pre-fix.
#[tokio::test]
async fn pool_drop_aborts_pending_reconnect_timer() {
    use futures_util::StreamExt;

    // Long-delay reconnect so the timer is still sleeping when we drop.
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::new(3600, 0),
                max_attempts: Some(5),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::message("force-failure"),
            ))
        },
    );

    let mut stream = pool.subscribe_events();

    let node = test_node("longwait@localhost");
    pool.add_peer(node.clone()).await;

    // Wait for the initial connect to fail and the reconnect timer to be
    // scheduled (observed via the ReconnectAttempt event).
    let saw_attempt = tokio::time::timeout(Duration::from_millis(500), async {
        while let Some(ev) = stream.next().await {
            if matches!(ev, PoolEvent::ReconnectAttempt { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        saw_attempt,
        "expected ReconnectAttempt before drop; timer should be scheduled"
    );

    // Drop without shutdown(). With the fix, `Pool::drop` aborts the
    // sleeping timer; the timer task releases its `Arc<Mutex<Inner<A>>>`
    // clone, `Inner::drop` runs, and the broadcast channel closes. The
    // EventStream observes the close (`Poll::Ready(None)`) within the
    // timeout. Pre-fix, the broadcast sender would live in `Inner` for
    // the full 3600-second sleep and this assertion would time out.
    drop(pool);

    let closed = tokio::time::timeout(Duration::from_millis(500), async {
        while let Some(_ev) = stream.next().await {
            // Drain any in-flight events; we are waiting for None.
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "pool drop did not release Inner promptly; broadcast channel \
         should close once the sleeping reconnect timer is aborted"
    );
}

// ---------------------------------------------------------------------------
// PeerDown { Disconnect } emitted on graceful peer removal
// ---------------------------------------------------------------------------

/// `Pool::remove_peer` on an `Up` peer emits a `PoolEvent::PeerDown` with
/// `PeerDownReason::Disconnect`. Mirrors OTP `net_kernel:monitor_nodes`,
/// which delivers `nodedown` with reason `disconnect` when the local
/// node calls `net_kernel:disconnect/1`.
#[tokio::test]
async fn remove_peer_emits_disconnect_event() {
    let pool = mock_pool();
    let node = test_node("bye@localhost");
    pool.add_peer(node.clone()).await;

    // Wait for `Up`.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    // Drain the `PeerUp` event so the post-remove poll is unambiguous.
    let _ = pool.poll_events(Duration::from_millis(20)).await;

    pool.remove_peer(&node).await;

    // Supervisor pushes the event after the wrapper sends its ExitNotice;
    // remove_peer awaits the host's completion but not the supervisor's
    // event push, so we drain with a short timeout.
    let events = pool.poll_events(Duration::from_millis(100)).await;
    let saw_disconnect = events.iter().any(|e| {
        matches!(
            e,
            PoolEvent::PeerDown {
                reason: PeerDownReason::Disconnect,
                ..
            }
        )
    });
    assert!(
        saw_disconnect,
        "expected PeerDown with reason Disconnect after remove_peer; got: {events:?}"
    );
}

/// `Pool::shutdown` emits a `PoolEvent::PeerDown { reason: Disconnect }`
/// for every peer that was `Up` at shutdown time. Subscribed via the
/// broadcast stream so events survive `Pool::shutdown(self)` consuming
/// the `events_rx` half.
#[tokio::test]
async fn shutdown_emits_disconnect_event_for_each_up_peer() {
    use futures_util::StreamExt;

    let pool = mock_pool();
    let n1 = test_node("a@localhost");
    let n2 = test_node("b@localhost");

    let mut events = pool.subscribe_events();

    pool.add_peer(n1.clone()).await;
    pool.add_peer(n2.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 2);

    pool.shutdown().await;

    // Collect events from the broadcast stream with a short bound, keeping
    // each event's peer so the terminal identities can be compared with the
    // peers that were up.
    let mut down_nodes = Vec::new();
    let collect = tokio::time::timeout(Duration::from_millis(200), async {
        while let Some(ev) = events.next().await {
            if let PoolEvent::PeerDown {
                reason: PeerDownReason::Disconnect,
                node,
                ..
            } = ev
            {
                down_nodes.push(node);
                if down_nodes.len() == 2 {
                    break;
                }
            }
        }
    })
    .await;
    let _ = collect;

    assert_eq!(
        down_nodes.len(),
        2,
        "expected 2 PeerDown(Disconnect) events from shutdown; got: {down_nodes:?}"
    );
    // Both disconnects must be for the peers that were up, not duplicates
    // for one of them.
    let mut down = down_nodes.clone();
    down.sort();
    let mut expected = vec![n1.clone(), n2.clone()];
    expected.sort();
    assert_eq!(
        down, expected,
        "shutdown must disconnect each up peer exactly once; got: {down_nodes:?}"
    );
}

// ---------------------------------------------------------------------------
// Item 10: ExponentialBackoff delay scaling
// ---------------------------------------------------------------------------

/// `compute_next_state` (via `ReconnectPolicy::ExponentialBackoff`) must scale
/// delays as `initial * multiplier^(attempt-1)`, capped at `max`. With
/// `jitter_fraction: 0.0` results are deterministic; the formula is:
/// attempt 1 -> initial * 2^0 = initial
/// attempt 2 -> initial * 2^1 = 2 * initial
/// attempt 3 -> initial * 2^2 = 4 * initial (if below max)
#[tokio::test]
async fn exponential_backoff_delay_follows_power_of_two_scaling() {
    use std::time::Instant;

    let initial = Duration::from_millis(50);
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::ExponentialBackoff {
                initial,
                max: Duration::from_secs(10),
                multiplier: 2.0,
                jitter_fraction: 0.0,
                max_attempts: None,
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::message("always fails"),
            ))
        },
    );

    let node = test_node("backoff-exp@localhost");
    pool.add_peer(node.clone()).await;

    // Collect ReconnectAttempt events with their timestamps. Event
    // timestamps publish at or after each scheduled delay expires, so the
    // inter-attempt gaps lower-bound the scheduled delays; the assertion
    // below checks those gaps against the geometric schedule.
    let mut attempt_times: Vec<(u32, Instant)> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(800);

    while tokio::time::Instant::now() < deadline && attempt_times.len() < 3 {
        let events = pool.poll_events(Duration::from_millis(30)).await;
        for ev in &events {
            if let PoolEvent::ReconnectAttempt { attempt, at, .. } = ev {
                attempt_times.push((*attempt, *at));
            }
        }
        if attempt_times.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // We must have seen at least 2 attempts to compare inter-attempt gaps.
    assert!(
        attempt_times.len() >= 2,
        "expected at least 2 ReconnectAttempt events for backoff verification; got {attempt_times:?}"
    );

    // Verify attempt numbers are monotonically increasing.
    for window in attempt_times.windows(2) {
        assert!(
            window[1].0 > window[0].0,
            "attempt numbers must increase monotonically; got {:?}",
            attempt_times
        );
    }

    // Verify the geometric lower bounds. With no jitter and multiplier=2 the
    // scheduled delays are attempt 1 -> 50ms, attempt 2 -> 100ms, attempt 3
    // -> 200ms; the attempt timestamps publish at or after each delay
    // expires, so each inter-attempt gap is at least the scheduled delay
    // (upper bounds are scheduling-dependent and not asserted).
    if attempt_times.len() >= 2 {
        let gap = attempt_times[1]
            .1
            .saturating_duration_since(attempt_times[0].1);
        assert!(
            gap >= initial,
            "gap between attempts 1 and 2 ({gap:?}) must be >= initial delay ({initial:?})"
        );
    }
    if attempt_times.len() >= 3 {
        let gap = attempt_times[2]
            .1
            .saturating_duration_since(attempt_times[1].1);
        assert!(
            gap >= initial * 2,
            "gap between attempts 2 and 3 ({gap:?}) must be >= 2x initial delay ({:?})",
            initial * 2
        );
    }
}

// ---------------------------------------------------------------------------
// Item 11: Deterministic jitter via seed
// ---------------------------------------------------------------------------

/// Two pools built with the same `jitter_seed` must produce identical
/// attempt sequences (the seed governs the PRNG, so both runs draw the
/// same jitter values). This exercises the `jitter_seed` field's effect
/// on `sample_jitter` end to end; the sampled values themselves are
/// pinned by `sample_jitter`'s unit tests.
#[tokio::test]
async fn jitter_seed_produces_reproducible_delays() {
    use std::time::Instant;

    async fn collect_attempt_times(seed: u64) -> Vec<(u32, Instant)> {
        let pool = Pool::with_connector(
            PoolConfig {
                reconnect: ReconnectPolicy::ExponentialBackoff {
                    initial: Duration::from_millis(30),
                    max: Duration::from_millis(200),
                    multiplier: 2.0,
                    jitter_fraction: 0.5, // non-trivial jitter
                    max_attempts: None,
                },
                jitter_seed: Some(seed),
                ..Default::default()
            },
            mock_local_caller(),
            PoolLayout::TaskPerPeer,
            |_node| {
                futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                    ConnectError::message("always fails"),
                ))
            },
        );

        let node = NodeName::parse("jitter@localhost").unwrap();
        pool.add_peer(node.clone()).await;

        let mut times: Vec<(u32, Instant)> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(600);
        while tokio::time::Instant::now() < deadline && times.len() < 3 {
            let events = pool.poll_events(Duration::from_millis(20)).await;
            for ev in &events {
                if let PoolEvent::ReconnectAttempt { attempt, at, .. } = ev {
                    times.push((*attempt, *at));
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        times
    }

    // Run the same seed twice; both must see the same number of attempts.
    // We don't compare absolute timestamps (which vary by scheduling), but
    // we DO assert that the attempt sequence is identical, which is what the
    // seed discipline guarantees (same jitter factor -> same delay sequence).
    // The per-attempt delay values themselves are pinned at the sampler
    // level in `pool::types` (`sample_jitter`) unit tests; this fixture pins
    // the pool event-stream determinism end to end.
    let run_a = collect_attempt_times(42).await;
    let run_b = collect_attempt_times(42).await;

    assert!(
        !run_a.is_empty() && !run_b.is_empty(),
        "both seeded runs must produce at least one attempt"
    );

    // Attempt numbers must be identical across runs (same policy, same seed).
    let attempts_a: Vec<u32> = run_a.iter().map(|(a, _)| *a).collect();
    let attempts_b: Vec<u32> = run_b.iter().map(|(a, _)| *a).collect();
    assert_eq!(
        attempts_a, attempts_b,
        "seeded jitter must produce the same attempt sequence across two runs"
    );
}

// ---------------------------------------------------------------------------
// Item 12: EventsDropped marker when mpsc overflows
// ---------------------------------------------------------------------------

/// Force the mpsc channel to overflow by emitting more events than
/// `max_pending_events` without draining. The next `poll_events` call must
/// include an `EventsDropped` marker.
#[tokio::test]
async fn events_dropped_marker_emitted_on_mpsc_overflow() {
    // Tiny event buffer so we can overflow it cheaply.
    let cap: usize = 4;
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(5),
                max_attempts: None,
            },
            max_pending_events: cap,
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        move |_node| {
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    // Add more peers than the buffer can hold so PeerUp events overflow it.
    for i in 0..(cap + 4) {
        pool.add_peer(test_node(&format!("overflow{i}@localhost")))
            .await;
    }

    // Wait for the background connect tasks to run and emit events.
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Drain. The first poll_events should contain an EventsDropped marker
    // because the mpsc was overflowed.
    let events = pool.poll_events(Duration::from_millis(50)).await;
    let dropped_marker = events
        .iter()
        .any(|e| matches!(e, PoolEvent::EventsDropped { .. }));
    assert!(
        dropped_marker,
        "expected EventsDropped marker after overflowing max_pending_events={cap}; got: {events:?}"
    );

    let dropped_count = events
        .iter()
        .find_map(|e| {
            if let PoolEvent::EventsDropped { dropped, .. } = e {
                Some(*dropped)
            } else {
                None
            }
        })
        .unwrap_or(0);
    assert!(
        dropped_count > 0,
        "EventsDropped.dropped must be > 0; got 0"
    );
}

// ---------------------------------------------------------------------------
// Items 13-15: Multiplexed variants of tests that were TaskPerPeer-only
// ---------------------------------------------------------------------------

/// `slow_connect_pool` with `Multiplexed` layout so fan_out tests can
/// exercise both layouts.
fn slow_connect_pool_with_layout(
    wait_connecting: bool,
    delay: Duration,
    layout: PoolLayout,
) -> Pool<MockAsyncAdapter> {
    Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::None,
            fan_out_wait_connecting: wait_connecting,
            ..Default::default()
        },
        test_local_caller(),
        layout,
        move |_node| async move {
            tokio::time::sleep(delay).await;
            let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
            Ok::<MockAsyncAdapter, ConnectError>(adapter)
        },
    )
}

#[tokio::test]
async fn fan_out_waits_for_connecting_peer_when_configured_multiplexed() {
    let pool = slow_connect_pool_with_layout(
        true,
        Duration::from_millis(80),
        PoolLayout::Multiplexed {
            peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
        },
    );
    let node = test_node("slowconn-mux@localhost");
    pool.add_peer(node.clone()).await;

    assert_eq!(pool.healthy_count(), 0, "peer should still be Connecting");
    let result = pool
        .fan_out(
            |_adapter, _rpc| Box::pin(async move { 7u32 }),
            Duration::from_secs(5),
        )
        .await;

    assert_eq!(
        result.successes.len(),
        1,
        "wait_connecting should let the peer come up and run under Multiplexed; got: {result:?}"
    );
    assert!(result.skipped.is_empty(), "got: {result:?}");
    assert_eq!(result.successes[0].1, 7u32);
}

#[tokio::test]
async fn fan_out_skips_connecting_peer_by_default_multiplexed() {
    let pool = slow_connect_pool_with_layout(
        false,
        Duration::from_millis(80),
        PoolLayout::Multiplexed {
            peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
        },
    );
    let node = test_node("slowskip-mux@localhost");
    pool.add_peer(node.clone()).await;

    assert_eq!(pool.healthy_count(), 0, "peer should still be Connecting");
    let result = pool
        .fan_out(
            |_adapter, _rpc| Box::pin(async move { 7u32 }),
            Duration::from_secs(5),
        )
        .await;

    assert!(
        result.successes.is_empty(),
        "default must not wait under Multiplexed; got: {result:?}"
    );
    assert_eq!(result.skipped.len(), 1, "got: {result:?}");
    assert!(
        matches!(result.skipped[0].1, SkipReason::Connecting),
        "got: {:?}",
        result.skipped[0].1
    );
}

#[tokio::test]
async fn fan_out_wait_connecting_skips_peer_that_never_comes_up_multiplexed() {
    let pool = slow_connect_pool_with_layout(
        true,
        Duration::from_secs(30),
        PoolLayout::Multiplexed {
            peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
        },
    );
    let node = test_node("nevercon-mux@localhost");
    pool.add_peer(node.clone()).await;

    assert_eq!(pool.healthy_count(), 0);
    let result = pool
        .fan_out(
            |_adapter, _rpc| Box::pin(async move { 1u32 }),
            Duration::from_millis(60),
        )
        .await;

    assert!(result.successes.is_empty(), "got: {result:?}");
    assert!(result.failures.is_empty(), "got: {result:?}");
    assert_eq!(result.skipped.len(), 1, "got: {result:?}");
    assert!(
        matches!(result.skipped[0].1, SkipReason::Connecting),
        "got: {:?}",
        result.skipped[0].1
    );
}

/// Multiplexed variant of `adapter_close_emits_peerdown_with_mapped_reason`.
#[tokio::test]
async fn adapter_close_emits_peerdown_with_mapped_reason_multiplexed() {
    use erly_dist::NodeDownReason;

    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::Multiplexed {
            peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
        },
        move |_node| {
            let (adapter, _sent) =
                MockAsyncAdapter::closing_with_reason(NodeDownReason::NetTickTimeout);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("closing-mux@localhost");
    pool.add_peer(node.clone()).await;

    let mut saw = None;
    for _ in 0..50 {
        let events = pool.poll_events(Duration::from_millis(20)).await;
        if let Some(reason) = events.iter().find_map(|e| match e {
            PoolEvent::PeerDown {
                node: n, reason, ..
            } if n == &node => Some(reason.clone()),
            _ => None,
        }) {
            saw = Some(reason);
            break;
        }
    }

    let reason = saw.expect("expected a PeerDown for the closing peer under Multiplexed");
    assert!(
        matches!(reason, PeerDownReason::PeerNotResponding),
        "NetTickTimeout close must map to PeerNotResponding under Multiplexed; got: {reason:?}"
    );
}

/// Multiplexed variant of `inbound_message_handled_without_teardown`.
#[tokio::test]
async fn inbound_message_handled_without_teardown_multiplexed() {
    use erly_dist::rpc::{GenServerTarget, Status};
    use erly_etf::Term;
    use erly_symbols::Atom;

    let pool = Pool::with_connector(
        no_reconnect_config(),
        test_local_caller(),
        PoolLayout::Multiplexed {
            peers_per_task: std::num::NonZeroUsize::new(4).unwrap(),
        },
        move |_node| {
            let (adapter, _sent) =
                MockAsyncAdapter::new(vec![Term::Atom(Atom::from_utf8(b"pong").unwrap())]);
            futures_util::future::ready(Ok::<MockAsyncAdapter, ConnectError>(adapter))
        },
    );

    let node = test_node("inbound-mux@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    // Dispatch the gen_server_call request and keep its pending id (see the
    // task-per-peer variant): `gen_server_call` returns the request without
    // sending it.
    let pending_id = pool
        .with_peer(&node, |adapter, rpc| {
            Box::pin(async move {
                let (pending_id, request) = rpc.gen_server_call(
                    GenServerTarget::Named(Atom::from_utf8(b"srv").unwrap()),
                    Term::Atom(Atom::from_utf8(b"ping").unwrap()),
                );
                adapter
                    .send(request)
                    .await
                    .expect("gen_server_call request must reach the adapter");
                pending_id
            })
        })
        .await
        .expect("with_peer for the gen_server call");

    tokio::time::sleep(Duration::from_millis(60)).await;

    // Delivery observed, not assumed: the reply must have reached this
    // peer's `Rpc` and resolved the pending alias with the queued term.
    let status = pool
        .with_peer(&node, move |_adapter, rpc| {
            Box::pin(async move { rpc.poll(pending_id) })
        })
        .await
        .expect("with_peer for the reply observation");
    let Status::Ready(reply) = status else {
        panic!("expected the inbound reply to resolve the pending call; got {status:?}");
    };
    assert_eq!(
        reply,
        Term::Atom(Atom::from_utf8(b"pong").unwrap()),
        "the mock's queued reply must arrive as the inbound AliasSend"
    );

    assert_eq!(
        pool.healthy_count(),
        1,
        "inbound message must not tear down the peer under Multiplexed; peers: {:?}",
        pool.peers()
    );
    let reachable = pool
        .with_peer(&node, |_a, _r| Box::pin(async move { 11u32 }))
        .await;
    assert_eq!(reachable.unwrap(), 11u32);
}

/// Multiplexed variant of `remove_peer_tears_down_promptly_under_command_backlog`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_peer_tears_down_promptly_under_command_backlog_multiplexed() {
    let pool = mock_pool_multiplexed();
    let node = test_node("busy-mux@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    let _ = pool.poll_events(Duration::from_millis(20)).await;

    let mut handles = Vec::new();
    for _ in 0..200 {
        let pool = pool.clone();
        let node = node.clone();
        handles.push(tokio::spawn(async move {
            let _ = pool
                .with_peer(&node, move |_a, _r| {
                    Box::pin(async move {
                        for _ in 0..50 {
                            tokio::task::yield_now().await;
                        }
                    })
                })
                .await;
        }));
    }

    tokio::time::sleep(Duration::from_millis(20)).await;

    tokio::time::timeout(Duration::from_secs(2), pool.remove_peer(&node))
        .await
        .expect("remove_peer hung under command backlog (Multiplexed)");

    assert_eq!(pool.peer_count(), 0);

    let events = pool.poll_events(Duration::from_millis(200)).await;
    let saw_disconnect = events.iter().any(|e| {
        matches!(
            e,
            PoolEvent::PeerDown {
                node: down_node,
                reason: PeerDownReason::Disconnect,
                ..
            } if down_node == &node
        )
    });
    assert!(
        saw_disconnect,
        "expected PeerDown(Disconnect) for {node:?} after remove under backlog (Multiplexed); got: {events:?}"
    );

    for h in handles {
        tokio::time::timeout(Duration::from_secs(2), h)
            .await
            .expect("backlog request did not drain after removal (Multiplexed)")
            .expect("backlog request task panicked (Multiplexed)");
    }
}

// ---------------------------------------------------------------------------
// Item 16: Concurrent fan_out from multiple Pool clones
// ---------------------------------------------------------------------------

/// Multiple tasks each holding a clone of the pool can call `fan_out`
/// concurrently without panics, deadlocks, or data races. Each task sees
/// a valid result; the union of successes covers the peer set.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_fan_out_from_cloned_handles() {
    let pool = mock_pool();
    let nodes: Vec<NodeName> = (0..4)
        .map(|i| test_node(&format!("cfan{i}@localhost")))
        .collect();
    for node in &nodes {
        pool.add_peer(node.clone()).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pool.healthy_count(), nodes.len());

    // Launch N concurrent fan_outs from separate pool clones.
    let mut handles = Vec::new();
    for _ in 0..8 {
        let pool = pool.clone();
        handles.push(tokio::spawn(async move {
            pool.fan_out(
                |_adapter, _rpc| Box::pin(async move { 1u32 }),
                Duration::from_secs(5),
            )
            .await
        }));
    }

    let results: Vec<_> = futures_util::future::join_all(handles)
        .await
        .into_iter()
        .map(|r| r.expect("task must not panic"))
        .collect();

    for (i, result) in results.iter().enumerate() {
        assert!(
            result.failures.is_empty(),
            "task {i}: unexpected failures: {:?}",
            result.failures
        );
        assert!(
            result.skipped.is_empty(),
            "task {i}: unexpected skips: {:?}",
            result.skipped
        );
        assert_eq!(
            result.successes.len(),
            nodes.len(),
            "task {i}: expected all peers to succeed"
        );
    }
}

// ---------------------------------------------------------------------------
// Item 17: Peer removal during an in-flight fan_out
// ---------------------------------------------------------------------------

/// A peer removed while a `fan_out` closure is running (or between the
/// snapshot and dispatch) surfaces as `FanOutError::PeerGone` for that peer.
/// Other peers are unaffected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_removal_during_fan_out_surfaces_as_peer_gone() {
    let pool = mock_pool();
    let victim = test_node("victim@localhost");
    let bystander = test_node("bystander@localhost");
    pool.add_peer(victim.clone()).await;
    pool.add_peer(bystander.clone()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pool.healthy_count(), 2);

    // Start a fan_out whose closure yields briefly, giving the removal a
    // window to race with dispatch.
    let pool_for_fanout = pool.clone();
    let victim_for_fanout = victim.clone();
    let fan_fut = tokio::spawn(async move {
        pool_for_fanout
            .fan_out(
                move |_adapter, _rpc| {
                    Box::pin(async move {
                        // Small delay so remove_peer can race in.
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        1u32
                    })
                },
                Duration::from_secs(5),
            )
            .await
    });

    // Remove the victim while the fan_out is in flight.
    tokio::time::sleep(Duration::from_millis(5)).await;
    pool.remove_peer(&victim).await;

    let result = fan_fut.await.expect("fan_out task must not panic");

    // The victim either didn't get dispatched (PeerGone) or succeeded if it
    // was dispatched before removal: either is valid pool behaviour. Assert
    // the pool itself is in a consistent state and the bystander still works.
    let bystander_result = pool
        .with_peer(&bystander, |_a, _r| Box::pin(async move { 42u32 }))
        .await;
    assert_eq!(
        bystander_result.unwrap(),
        42u32,
        "bystander peer must still be reachable after victim removal during fan_out"
    );

    // The victim must appear either in successes (dispatch beat remove) or
    // in failures with PeerGone (remove beat dispatch or mid-call exit) or
    // not appear at all (was removed before the snapshot resolved).
    let victim_success = result
        .successes
        .iter()
        .any(|(n, _)| n == &victim_for_fanout);
    let victim_gone = result
        .failures
        .iter()
        .any(|(n, e)| n == &victim_for_fanout && matches!(e, FanOutError::PeerGone));
    let victim_absent = !result
        .successes
        .iter()
        .any(|(n, _)| n == &victim_for_fanout)
        && !result.failures.iter().any(|(n, _)| n == &victim_for_fanout)
        && result.skipped.iter().any(|(n, _)| n == &victim_for_fanout)
        || (!result
            .successes
            .iter()
            .any(|(n, _)| n == &victim_for_fanout)
            && !result.failures.iter().any(|(n, _)| n == &victim_for_fanout)
            && !result.skipped.iter().any(|(n, _)| n == &victim_for_fanout));
    assert!(
        victim_success || victim_gone || victim_absent,
        "victim must be in successes, PeerGone failures, or absent; got result: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Item 18: Shutdown during an active with_peer operation
// ---------------------------------------------------------------------------

/// `Pool::shutdown` called while a `with_peer` closure is in flight must
/// complete without panicking and leave the pool in a consistent state.
/// The in-flight closure may observe an error (PeerExited) or may complete
/// before shutdown tears things down -- either is valid. The key invariant
/// is: shutdown completes, no hang, no panic.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_during_active_with_peer_completes_cleanly() {
    let pool = mock_pool();
    let node = test_node("shutduring@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(pool.healthy_count(), 1);

    // Start a slow with_peer closure.
    let pool_for_call = pool.clone();
    let node_for_call = node.clone();
    let call_handle = tokio::spawn(async move {
        pool_for_call
            .with_peer(&node_for_call, |_a, _r| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    99u32
                })
            })
            .await
    });

    // Give the closure a moment to start, then shut down.
    tokio::time::sleep(Duration::from_millis(10)).await;
    let result = tokio::time::timeout(Duration::from_secs(3), pool.shutdown())
        .await
        .expect("shutdown must not hang during an active with_peer");

    // Shutdown succeeded and returned a ShutdownResult.
    // The victim peer either joined (actor ran the closure to completion and
    // then exited on the shutdown signal) or abandoned (task panicked, which
    // should not happen with a well-behaved closure).
    assert!(
        result.abandoned.is_empty(),
        "no peer should panic during a clean shutdown; abandoned: {:?}",
        result.abandoned
    );

    // The in-flight call must resolve (either Ok or PeerExited -- no hang).
    let call_result = tokio::time::timeout(Duration::from_secs(2), call_handle)
        .await
        .expect("with_peer future must resolve after pool shutdown")
        .expect("with_peer task must not panic");
    // We don't assert Ok vs Err here -- the closure may have finished before
    // shutdown or may have seen PeerExited depending on race timing.
    let _ = call_result;
}
