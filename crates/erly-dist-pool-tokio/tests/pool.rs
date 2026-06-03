//! Integration tests for `erly-dist-pool-tokio`.
//!
//! Uses `MockAsyncAdapter` from `erly-otp-harness` for all I/O. Tests are
//! parameterised over `PoolLayout::TaskPerPeer` and `PoolLayout::Multiplexed`
//! where the two layouts are expected to behave equivalently.

use std::time::Duration;

use erly_dist_pool_tokio::{
    ConnectError, FanOutError, LocalCaller, PeerDownReason, Pool, PoolConfig, PoolEvent, PoolLayout,
};
use erly_dist_pool_types::ReconnectPolicy;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_local_caller};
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
        erly_dist_pool_tokio::PoolError::NoSuchPeer { .. }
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
// Regression (F-0009): the shutdown signal must reach the actor even when its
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

    // Pile a backlog of with_peer requests onto the actor's bounded command
    // channel. Each closure yields a few times (keeping the actor busy and
    // the channel under pressure) but returns, so the only way to drain the
    // whole backlog is to process all of them. The dedicated notify path
    // lets remove_peer jump the queue: the actor's biased select observes
    // the notify before the next queued WithPeer, so teardown does not wait
    // for the backlog to clear (and the signal cannot be lost on a full
    // channel the way a queued `Shutdown` command could).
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

    // Give the spawns a moment to enqueue and back the channel up.
    tokio::time::sleep(Duration::from_millis(20)).await;

    // remove_peer must complete promptly via the dedicated notify path even
    // though the actor is busy and its command channel is backed up.
    tokio::time::timeout(Duration::from_secs(2), pool.remove_peer(&node))
        .await
        .expect("remove_peer hung under command backlog");

    assert_eq!(pool.peer_count(), 0);

    // The clean teardown event must survive the backlog.
    let events = pool.poll_events(Duration::from_millis(200)).await;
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
        "expected PeerDown(Disconnect) after remove under backlog; got: {events:?}"
    );

    for h in handles {
        let _ = h.await;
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
// PeerGone). Guards the F-0002 split: timeout and peer-churn are distinct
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
// Regression (F-0011): the pool threads the handshake-negotiated DFLAG_SPAWN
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
    use erly_erldist::{DFlag, DFlags};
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
// fan_out_wait_connecting (F-0008): wired to honor the shared config flag,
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
        erly_dist_pool_tokio::SkipReason::Connecting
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
        erly_dist_pool_tokio::SkipReason::Connecting
    ));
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

        // shutdown should complete without hanging.
        tokio::time::timeout(Duration::from_secs(2), pool.shutdown())
            .await
            .expect("shutdown timed out");
    }
);

// ---------------------------------------------------------------------------
// Inbound lifecycle (F-0012): drive NON-empty MockAsyncAdapter behaviour so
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
    use erly_erldist::NodeDownReason;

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

/// An adapter that delivers an inbound application message (an alias-send
/// reply) must have it handled by the actor's Rpc state machine without
/// tearing the peer down. The peer stays `Up` and remains usable.
#[tokio::test]
async fn inbound_message_handled_without_teardown() {
    use erly_etf::Term;
    use erly_rpc::GenServerTarget;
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

    // Issue a gen_server call so the mock captures an alias and the next poll
    // delivers the queued reply as an inbound DistEvent::Message. We do not
    // depend on the reply's value here -- the assertion is that processing the
    // inbound message does not tear the peer down.
    let _ = pool
        .with_peer(&node, |_adapter, rpc| {
            Box::pin(async move {
                let _ = rpc.gen_server_call(
                    GenServerTarget::Named(Atom::from_utf8(b"srv").unwrap()),
                    Term::Atom(Atom::from_utf8(b"ping").unwrap()),
                );
            })
        })
        .await;

    // Let the actor poll, ingest the inbound message, and feed it to Rpc.
    tokio::time::sleep(Duration::from_millis(60)).await;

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
            matches!(snap.state, erly_dist_pool_tokio::PeerState::Failed { .. }),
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
// tear down a freshly-added peer of the same name. Without per-`Up` epoch
// stamping, a `remove + add` cycle that races a queued exit notice would
// see the supervisor walk into the new `Up`, emit a spurious `PeerDown`,
// and transition the fresh entry to `Reconnecting` / `Failed`.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_exit_notice_does_not_tear_down_re_added_peer() {
    let pool = mock_pool();
    let node = test_node("recycle@localhost");

    // Run the race many times: each iteration adds, panics, removes, re-adds,
    // and asserts the new entry stays `Up` after a brief settling window.
    // Without the epoch fix, this test is flaky under multi-thread tokio
    // because the supervisor's processing of the stale notice can race past
    // the re-add and tear the new entry down.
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
// Regression (F-0004): a clean-shutdown ExitNotice from a removed peer must
// not emit a spurious PeerDown { Disconnect } for a freshly re-added peer of
// the same name. The deterministic proof lives in the `emit_clean_disconnect`
// unit test in `src/pool.rs` (the race window is too narrow for a reliable
// black-box test); this integration test is a wiring smoke check that the
// remove + immediate re-add cycle leaves the peer healthy.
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

// ---------------------------------------------------------------------------
// Regression: connect_peer_inner passed literal `1` to on_connect_failure_inner
// instead of the stored attempt number, so max_attempts > 1 never produced
// ReconnectGaveUp -- the cap check always saw attempt=1 and kept scheduling.
// ---------------------------------------------------------------------------

/// A permanently-failing connector with `max_attempts = 3` must exhaust and
/// emit `ReconnectGaveUp` after the third failure, not retry indefinitely.
#[tokio::test]
async fn gave_up_fires_when_max_attempts_greater_than_one() {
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
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::Underlying("permanent failure".into()),
            ))
        },
    );

    let node = test_node("exhaust@localhost");
    pool.add_peer(node.clone()).await;

    // Allow enough time for 3 attempts at 10ms each with room to spare.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let events = pool.poll_events(Duration::from_millis(10)).await;
    let gave_up = events
        .iter()
        .any(|e| matches!(e, PoolEvent::ReconnectGaveUp { .. }));
    assert!(
        gave_up,
        "expected ReconnectGaveUp after max_attempts=3; got: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// Regression (F-0015): PeerState::Reconnecting exposes last_error, parity with
// Failed. A consumer can observe why a peer is mid-backoff, not only why it
// gave up.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reconnecting_snapshot_exposes_last_error() {
    use erly_dist_pool_tokio::PeerState;

    // Connector always fails; a long fixed delay with no attempt cap keeps the
    // peer parked in Reconnecting between attempts so we can snapshot it.
    let pool = Pool::with_connector(
        PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_secs(3600),
                max_attempts: None,
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::Underlying("dns lookup failed".into()),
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
        last_error.contains("dns lookup failed"),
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
                delay: Duration::from_secs(3600),
                max_attempts: Some(5),
            },
            ..Default::default()
        },
        test_local_caller(),
        PoolLayout::TaskPerPeer,
        |_node| {
            futures_util::future::ready(Err::<MockAsyncAdapter, ConnectError>(
                ConnectError::Underlying("force-failure".into()),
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

    // Collect events from the broadcast stream with a short bound.
    let mut disconnect_events = Vec::new();
    let collect = tokio::time::timeout(Duration::from_millis(200), async {
        while let Some(ev) = events.next().await {
            if matches!(
                ev,
                PoolEvent::PeerDown {
                    reason: PeerDownReason::Disconnect,
                    ..
                }
            ) {
                disconnect_events.push(ev);
                if disconnect_events.len() == 2 {
                    break;
                }
            }
        }
    })
    .await;
    let _ = collect;

    assert_eq!(
        disconnect_events.len(),
        2,
        "expected 2 PeerDown(Disconnect) events from shutdown; got: {disconnect_events:?}"
    );
}
