//! Integration tests for `rizer-dist-pool-tokio`.
//!
//! Uses `MockAsyncAdapter` from `rizer-otp-harness` for all I/O. Tests are
//! parameterised over `PoolLayout::TaskPerPeer` and `PoolLayout::Multiplexed`
//! where the two layouts are expected to behave equivalently.

use std::time::Duration;

use rizer_dist_pool_tokio::{ConnectError, LocalCaller, Pool, PoolConfig, PoolEvent, PoolLayout};
use rizer_dist_pool_types::ReconnectPolicy;
use rizer_otp_harness::mock_async::{MockAsyncAdapter, mock_local_caller};
use rizer_symbols::NodeName;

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
        rizer_dist_pool_tokio::PoolError::NoSuchPeer { .. }
    ));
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

        // shutdown should complete without hanging.
        tokio::time::timeout(Duration::from_secs(2), pool.shutdown())
            .await
            .expect("shutdown timed out");
    }
);

// ---------------------------------------------------------------------------
// Cancellation safety: dropping with_peer future before resolution
// ---------------------------------------------------------------------------

#[tokio::test]
async fn with_peer_cancellation_does_not_corrupt_pool() {
    let pool = mock_pool();
    let node = test_node("cancel@localhost");
    pool.add_peer(node.clone()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Issue a with_peer call and drop the future immediately. The pool should
    // remain healthy: subsequent with_peer calls should succeed.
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
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::Underlying("injected failure".into()),
            ))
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
}
