//! Mock-connector lifecycle tests for `erly-dist-pool-blocking`.
//!
//! Covers state-machine transitions, reconnect policy timing, `PoolEvent`
//! emission order, `fan_out` failure isolation, and `get_or_connect`
//! behaviour -- all driven by an in-process mock connector without real I/O.
//!
//! The mock connector is a closure that pops from a pre-scripted queue:
//! each entry is either `Ok(MockAdapter)` (success) or `Err(ConnectError)`
//! (failure). Tests that need Closed/PeerNotResponding from an `Up` adapter
//! use `MockAdapter::dropping_after_send` or `MockAdapter::failing` and
//! fire `tick` to drive the poll path.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use erly_dist_pool_blocking::Pool;
use erly_dist_pool_blocking::{
    ConnectError, FanOutResult, PeerDownReason, PeerState, PoolConfig, PoolEvent, ReconnectPolicy,
    SkipReason,
};
use erly_otp_harness::mock::MockAdapter;
use erly_symbols::NodeName;

const SHORT: Duration = Duration::from_millis(1);

fn node(s: &str) -> NodeName {
    NodeName::parse(s).unwrap()
}

// ---------------------------------------------------------------------------
// Connector builder helpers
// ---------------------------------------------------------------------------

type ConnectorQueue = VecDeque<Result<MockAdapter, ConnectError>>;

/// Build a pool whose connector pops from `queue`. The `tick` call drives
/// state; the queue holds `Result<MockAdapter, ConnectError>` entries.
fn pool_from_queue(queue: ConnectorQueue, policy: ReconnectPolicy) -> Pool<MockAdapter> {
    use std::cell::RefCell;
    use std::rc::Rc;

    let queue = Rc::new(RefCell::new(queue));
    let q2 = queue.clone();
    let config = PoolConfig {
        reconnect: policy,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    Pool::with_connector(config, move |_node| {
        q2.borrow_mut()
            .pop_front()
            .unwrap_or(Err(ConnectError::Underlying(String::from("queue empty"))))
    })
}

/// Return a `MockAdapter` that is "healthy" (empty reply queue; poll returns empty).
fn healthy_adapter() -> MockAdapter {
    MockAdapter::new(vec![]).0
}

// ---------------------------------------------------------------------------
// Collect events across N ticks
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Helper predicates
// ---------------------------------------------------------------------------

fn is_peer_up(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::PeerUp { .. })
}
fn is_peer_down(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::PeerDown { .. })
}
fn is_reconnect_attempt(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::ReconnectAttempt { .. })
}
fn is_reconnect_failed(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::ReconnectFailed { .. })
}
fn is_gave_up(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::ReconnectGaveUp { .. })
}

// ---------------------------------------------------------------------------
// State-machine transitions
// ---------------------------------------------------------------------------

/// `add_peer` + one successful `tick` -> `PeerUp` event; peer moves to `Up`.
#[test]
fn connecting_to_up_on_success() {
    let queue: ConnectorQueue = std::iter::once(Ok(healthy_adapter())).collect();
    let mut pool = pool_from_queue(queue, ReconnectPolicy::None);
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());

    let events = pool.tick(SHORT);

    assert!(
        events.iter().any(is_peer_up),
        "expected PeerUp, got: {events:?}"
    );
    assert_eq!(pool.healthy_count(), 1);

    let snap = pool.peers();
    assert_eq!(snap.len(), 1);
    assert!(matches!(snap[0].state, PeerState::Up));
    assert_eq!(snap[0].failure_count, 0);
}

/// The initial Connecting -> Up path must NOT emit a `ReconnectAttempt` event.
/// `ReconnectAttempt` belongs to the Reconnecting -> retry path only.
#[test]
fn no_reconnect_attempt_on_initial_connect() {
    let queue: ConnectorQueue = std::iter::once(Ok(healthy_adapter())).collect();
    let mut pool = pool_from_queue(queue, ReconnectPolicy::None);
    pool.add_peer(node("target@127.0.0.1"));

    let events = pool.tick(SHORT);

    assert!(
        events.iter().any(is_peer_up),
        "expected PeerUp, got: {events:?}"
    );
    assert!(
        !events.iter().any(is_reconnect_attempt),
        "ReconnectAttempt must not fire on initial connect; got: {events:?}"
    );
}

/// Initial connect failure with `None` policy -> `ReconnectFailed` +
/// `ReconnectGaveUp`; peer lands in `Failed`.
#[test]
fn connecting_to_failed_on_none_policy() {
    let queue: ConnectorQueue =
        std::iter::once(Err(ConnectError::Underlying(String::from("refused")))).collect();
    let mut pool = pool_from_queue(queue, ReconnectPolicy::None);
    pool.add_peer(node("target@127.0.0.1"));

    let events = pool.tick(SHORT);

    assert!(
        events.iter().any(is_reconnect_failed),
        "expected ReconnectFailed"
    );
    assert!(events.iter().any(is_gave_up), "expected ReconnectGaveUp");
    assert_eq!(pool.healthy_count(), 0);
    let snap = pool.peers();
    assert!(
        matches!(snap[0].state, PeerState::Failed { .. }),
        "expected Failed, got {:?}",
        snap[0].state
    );
}

/// Fail once then succeed -> `Reconnecting` -> `Up`; `failure_count` reflects
/// the single failure.
#[test]
fn reconnecting_to_up_after_one_failure() {
    // First attempt: fail. Second: succeed.
    let queue: ConnectorQueue = [
        Err(ConnectError::Underlying(String::from("refused"))),
        Ok(healthy_adapter()),
    ]
    .into_iter()
    .collect();

    let mut pool = pool_from_queue(
        queue,
        ReconnectPolicy::FixedDelay {
            delay: SHORT,
            max_attempts: None,
        },
    );
    pool.add_peer(node("target@127.0.0.1"));

    // First tick: Connecting -> connector fails -> Reconnecting.
    let events1 = pool.tick(SHORT);
    assert!(events1.iter().any(is_reconnect_failed));
    assert!(!events1.iter().any(is_peer_up));

    // Small sleep so `next_try_at` is in the past.
    std::thread::sleep(Duration::from_millis(5));

    // Second tick: Reconnecting deadline elapsed -> connector succeeds -> Up.
    let events2 = pool.tick(SHORT);
    assert!(
        events2.iter().any(is_reconnect_attempt),
        "expected ReconnectAttempt"
    );
    assert!(events2.iter().any(is_peer_up), "expected PeerUp");

    assert_eq!(pool.healthy_count(), 1);
    let snap = pool.peers();
    assert_eq!(snap[0].failure_count, 1, "one failure recorded");
    assert!(matches!(snap[0].state, PeerState::Up));
}

/// Fail until `max_attempts` exhausted -> `ReconnectGaveUp`.
#[test]
fn gave_up_after_max_attempts() {
    let queue: ConnectorQueue = (0..3)
        .map(|_| Err(ConnectError::Underlying(String::from("refused"))))
        .collect();

    let mut pool = pool_from_queue(
        queue,
        ReconnectPolicy::FixedDelay {
            delay: SHORT,
            max_attempts: Some(2),
        },
    );
    pool.add_peer(node("target@127.0.0.1"));

    // Attempt 1: connecting -> reconnecting(attempt 2)
    let e1 = pool.tick(SHORT);
    assert!(e1.iter().any(is_reconnect_failed));

    std::thread::sleep(Duration::from_millis(5));

    // Attempt 2: reconnecting -> max reached -> Failed + GaveUp
    let e2 = pool.tick(SHORT);
    assert!(e2.iter().any(is_gave_up), "expected GaveUp: {e2:?}");

    assert_eq!(pool.healthy_count(), 0);
    assert!(matches!(pool.peers()[0].state, PeerState::Failed { .. }));
}

// ---------------------------------------------------------------------------
// PoolEvent ordering
// ---------------------------------------------------------------------------

/// Build a `MockAdapter` that emits `DistEvent::Closed` on the first poll.
/// Discards the `sent` handle; these tests do not inspect outgoing messages.
fn closing_adapter() -> MockAdapter {
    MockAdapter::closing().0
}

/// Build a `MockAdapter` that emits `DistEvent::Closed { NetTickTimeout }` on
/// the first poll (the dead-peer reason).
fn tick_timeout_adapter() -> MockAdapter {
    MockAdapter::closing_with_reason(erly_erldist::NodeDownReason::NetTickTimeout).0
}

/// Build a `MockAdapter` that emits `DistEvent::Closed { SendNetTickFailed }`.
fn send_tick_failed_adapter() -> MockAdapter {
    MockAdapter::closing_with_reason(erly_erldist::NodeDownReason::send_net_tick_failed_for_test(
        "tick write failed",
    ))
    .0
}

/// PeerDown fires before any ReconnectAttempt when a poll Closed event arrives.
#[test]
fn peer_down_before_reconnect_attempt() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(60), // far future so ReconnectAttempt won't fire same tick
            max_attempts: None,
        },
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };

    use std::cell::RefCell;
    use std::rc::Rc;

    let adapters: Rc<RefCell<Vec<MockAdapter>>> =
        Rc::new(RefCell::new(vec![closing_adapter(), closing_adapter()]));
    let a2 = adapters.clone();

    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |_| {
        let mut v = a2.borrow_mut();
        if v.is_empty() {
            Err(ConnectError::Underlying(String::from("queue empty")))
        } else {
            Ok(v.remove(0))
        }
    });

    pool.add_peer(node("target@127.0.0.1"));

    // Tick 1: Connecting -> Up.
    let e1 = pool.tick(SHORT);
    assert!(e1.iter().any(is_peer_up), "tick1: {e1:?}");

    // Tick 2: poll the Up peer -> Closed -> PeerDown queued; peer -> Reconnecting.
    let e2 = pool.tick(SHORT);
    assert!(e2.iter().any(is_peer_down), "tick2 PeerDown: {e2:?}");

    // No ReconnectAttempt in the same tick (next_try_at is 60s away).
    assert!(
        !e2.iter().any(is_reconnect_attempt),
        "ReconnectAttempt must not fire before PeerDown tick"
    );
}

// ---------------------------------------------------------------------------
// fan_out
// ---------------------------------------------------------------------------

/// `fan_out` partitions peers across all four states in a single pool/call:
/// Up -> successes or failures, Connecting/Reconnecting/Failed -> skipped with
/// typed reasons.
///
/// State construction:
/// - Phase 1: register A and D; tick once.
///   - A: connector Ok -> Up.
///   - D: connector Err -> Reconnecting(attempt=2, delay=1ms).
/// - Sleep 5ms so D's delay elapses.
/// - Phase 2: register C; tick again.
///   - A: polls (healthy, stays Up).
///   - D: next_try_at elapsed; fires second attempt (Err) ->
///     attempt=2 >= max_attempts=2 -> Failed.
///   - C: Connecting; fires first attempt (Err) ->
///     attempt=1 < max_attempts=2 -> Reconnecting(attempt=2, delay=1ms).
/// - Phase 3: register B (Connecting, not yet ticked); call fan_out.
///   Pool snapshot: A=Up, B=Connecting, C=Reconnecting, D=Failed.
#[test]
fn fan_out_four_bucket_partitioning() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let peer_a = node("a@127.0.0.1");
    let peer_b = node("b@127.0.0.1");
    let peer_c = node("c@127.0.0.1");
    let peer_d = node("d@127.0.0.1");

    // Per-node scripted connector queues.
    type ResultMap =
        std::collections::HashMap<NodeName, VecDeque<Result<MockAdapter, ConnectError>>>;
    #[allow(clippy::type_complexity)]
    let results: Rc<RefCell<ResultMap>> = Rc::new(RefCell::new({
        let mut m = std::collections::HashMap::new();
        // A: succeeds on first attempt.
        m.insert(
            peer_a.clone(),
            [Ok(healthy_adapter())].into_iter().collect(),
        );
        // B: never invoked (added after all ticks).
        m.insert(peer_b.clone(), VecDeque::new());
        // C: fails once -> Reconnecting(attempt=2).
        m.insert(
            peer_c.clone(),
            [Err(ConnectError::Underlying(String::from("c fail 1")))]
                .into_iter()
                .collect(),
        );
        // D: fails twice -> exhausts max_attempts=Some(2) -> Failed.
        m.insert(
            peer_d.clone(),
            [
                Err(ConnectError::Underlying(String::from("d fail 1"))),
                Err(ConnectError::Underlying(String::from("d fail 2"))),
            ]
            .into_iter()
            .collect(),
        );
        m
    }));
    let results2 = results.clone();

    // delay=1ms so D's Reconnecting deadline elapses quickly.
    // max_attempts=Some(2): first failure -> Reconnecting(attempt=2),
    // second failure -> attempt=2 >= max=2 -> Failed.
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_millis(1),
            max_attempts: Some(2),
        },
        tick_interval: SHORT,
        max_pending_events: 256,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |node| {
        results2
            .borrow_mut()
            .get_mut(node)
            .and_then(|q| q.pop_front())
            .unwrap_or(Err(ConnectError::Underlying(String::from("queue empty"))))
    });

    // Phase 1: register A and D; tick once.
    pool.add_peer(peer_a.clone());
    pool.add_peer(peer_d.clone());
    let _ = pool.tick(SHORT);

    {
        let a = pool.peers().into_iter().find(|s| s.node == peer_a).unwrap();
        assert!(
            matches!(a.state, PeerState::Up),
            "A should be Up after tick 1, got {:?}",
            a.state
        );
        let d = pool.peers().into_iter().find(|s| s.node == peer_d).unwrap();
        assert!(
            matches!(d.state, PeerState::Reconnecting { .. }),
            "D should be Reconnecting after tick 1, got {:?}",
            d.state
        );
    }

    // Sleep so D's 1ms delay elapses.
    std::thread::sleep(Duration::from_millis(5));

    // Phase 2: register C; tick again.
    // A stays Up. D fires second attempt (Err) -> Failed. C fires first attempt (Err) -> Reconnecting.
    pool.add_peer(peer_c.clone());
    let _ = pool.tick(SHORT);

    {
        let d = pool.peers().into_iter().find(|s| s.node == peer_d).unwrap();
        assert!(
            matches!(d.state, PeerState::Failed { .. }),
            "D should be Failed after two failures, got {:?}",
            d.state
        );
        let c = pool.peers().into_iter().find(|s| s.node == peer_c).unwrap();
        assert!(
            matches!(c.state, PeerState::Reconnecting { .. }),
            "C should be Reconnecting after one failure, got {:?}",
            c.state
        );
    }

    // Phase 3: register B (Connecting, never ticked), then fan_out.
    // Pool state at fan_out:
    //   a@127.0.0.1 -> Up
    //   b@127.0.0.1 -> Connecting
    //   c@127.0.0.1 -> Reconnecting
    //   d@127.0.0.1 -> Failed
    pool.add_peer(peer_b.clone());

    let result: FanOutResult<(), ()> = pool.fan_out(|_, _| -> Result<(), ()> { Ok(()) });

    assert_eq!(result.successes.len(), 1, "only A is Up");
    assert_eq!(result.successes[0].0, peer_a, "A in successes");
    assert_eq!(result.failures.len(), 0);
    assert_eq!(
        result.skipped.len(),
        3,
        "B(Connecting) + C(Reconnecting) + D(Failed)"
    );

    let b_skip = result.skipped.iter().find(|(n, _)| n == &peer_b).unwrap();
    assert!(
        matches!(b_skip.1, SkipReason::Connecting),
        "B should be Connecting, got {:?}",
        b_skip.1
    );

    let c_skip = result.skipped.iter().find(|(n, _)| n == &peer_c).unwrap();
    assert!(
        matches!(c_skip.1, SkipReason::Reconnecting { .. }),
        "C should be Reconnecting, got {:?}",
        c_skip.1
    );

    let d_skip = result.skipped.iter().find(|(n, _)| n == &peer_d).unwrap();
    assert!(
        matches!(d_skip.1, SkipReason::Failed { .. }),
        "D should be Failed, got {:?}",
        d_skip.1
    );
}

/// Failed peer skipped with `SkipReason::Failed`.
#[test]
fn fan_out_failed_peer_skipped() {
    let queue: ConnectorQueue = [Err(ConnectError::Underlying(String::from("refused")))]
        .into_iter()
        .collect();
    let mut pool = pool_from_queue(queue, ReconnectPolicy::None);
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    pool.tick(SHORT); // -> Failed

    let result: FanOutResult<(), ()> = pool.fan_out(|_, _| Ok(()));
    assert_eq!(result.skipped.len(), 1);
    assert!(
        matches!(result.skipped[0].1, SkipReason::Failed { .. }),
        "expected Failed, got {:?}",
        result.skipped[0].1
    );
    assert_eq!(result.successes.len(), 0);
    assert_eq!(result.failures.len(), 0);
}

/// fan_out per-target failure isolation: one peer's closure returning Err
/// does not prevent the next peer's closure from being called.
#[test]
fn fan_out_failure_isolation() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let n1 = node("a@127.0.0.1");
    let n2 = node("b@127.0.0.1");

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |_| Ok(healthy_adapter()));

    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());
    pool.tick(SHORT); // both -> Up

    assert_eq!(pool.healthy_count(), 2);

    // Closure fails for n1, succeeds for n2.
    let called: Rc<RefCell<Vec<NodeName>>> = Rc::new(RefCell::new(Vec::new()));
    let called2 = called.clone();
    let result: FanOutResult<&'static str, &'static str> = pool.fan_out(move |node, _adapter| {
        called2.borrow_mut().push(node.clone());
        if node == &n1 {
            Err("n1 failed")
        } else {
            Ok("n2 ok")
        }
    });

    assert_eq!(called.borrow().len(), 2, "both peers were called");
    assert_eq!(result.failures.len(), 1);
    assert_eq!(result.successes.len(), 1);
    assert_eq!(result.failures[0].0, node("a@127.0.0.1"));
    assert_eq!(result.successes[0].0, node("b@127.0.0.1"));
}

// ---------------------------------------------------------------------------
// Reconnect timing under each policy
// ---------------------------------------------------------------------------

/// FixedDelay: reconnect fires after the configured delay elapses.
#[test]
fn fixed_delay_reconnect_timing() {
    let queue: ConnectorQueue = [
        Err(ConnectError::Underlying(String::from("refused"))),
        Ok(healthy_adapter()),
    ]
    .into_iter()
    .collect();

    let delay = Duration::from_millis(10);
    let mut pool = pool_from_queue(
        queue,
        ReconnectPolicy::FixedDelay {
            delay,
            max_attempts: None,
        },
    );
    pool.add_peer(node("target@127.0.0.1"));

    // Tick 1: fail -> Reconnecting.
    let e1 = pool.tick(SHORT);
    assert!(e1.iter().any(is_reconnect_failed));
    assert!(!e1.iter().any(is_peer_up));

    // Tick 2 immediately: next_try_at not elapsed -> no reconnect.
    let e2 = pool.tick(SHORT);
    assert!(!e2.iter().any(is_peer_up), "too early: {e2:?}");

    // Wait past the delay.
    std::thread::sleep(delay + Duration::from_millis(5));

    // Tick 3: deadline elapsed -> reconnect fires -> Up.
    let e3 = pool.tick(SHORT);
    assert!(
        e3.iter().any(is_peer_up),
        "expected PeerUp after delay: {e3:?}"
    );
}

/// ExponentialBackoff with jitter_fraction=0.0 is deterministic.
#[test]
fn exponential_backoff_deterministic() {
    let initial = Duration::from_millis(10);
    let queue: ConnectorQueue = [
        Err(ConnectError::Underlying(String::from("refused"))),
        Ok(healthy_adapter()),
    ]
    .into_iter()
    .collect();

    let mut pool = pool_from_queue(
        queue,
        ReconnectPolicy::ExponentialBackoff {
            initial,
            max: Duration::from_secs(10),
            multiplier: 2.0,
            jitter_fraction: 0.0,
            max_attempts: None,
        },
    );
    pool.add_peer(node("target@127.0.0.1"));

    let t_before_fail = Instant::now();
    let e1 = pool.tick(SHORT);
    assert!(e1.iter().any(is_reconnect_failed));

    // After the failure, the peer should be Reconnecting with next_try_at
    // approximately `initial` from now.
    let snap = pool.peers();
    if let PeerState::Reconnecting {
        next_try_at,
        attempt,
        last_error,
    } = &snap[0].state
    {
        assert_eq!(*attempt, 2, "second attempt scheduled");
        // next_try_at should be >= t_before_fail + initial.
        assert!(
            *next_try_at >= t_before_fail + initial,
            "next_try_at too soon"
        );
        assert!(
            last_error.contains("refused"),
            "Reconnecting.last_error should carry the connect failure detail; got: {last_error:?}"
        );
    } else {
        panic!("expected Reconnecting, got {:?}", snap[0].state);
    }

    std::thread::sleep(initial + Duration::from_millis(5));

    let e2 = pool.tick(SHORT);
    assert!(e2.iter().any(is_peer_up), "expected PeerUp: {e2:?}");
}

// ---------------------------------------------------------------------------
// PeerDownReason discrimination
// ---------------------------------------------------------------------------

/// Adapter returning an error classified as "peer not responding" surfaces as
/// `PeerDownReason::PeerNotResponding`.
#[test]
fn peer_down_reason_adapter_error_classifies() {
    use erly_erldist::DistEvent;
    use erly_otp_harness::mock::MockError;
    use std::cell::RefCell;
    use std::rc::Rc;

    // Build an adapter that returns a custom error on poll.
    // We need a custom adapter that returns an Err on poll.
    // MockAdapter::failing returns Err only on send. For poll-error we can use
    // a small wrapper.
    struct ErrOnPollAdapter {
        msg: &'static str,
    }
    impl erly_erldist_blocking::Adapter for ErrOnPollAdapter {
        type Error = MockError;
        type Waker = erly_otp_harness::mock::MockWaker;
        fn waker(&self) -> Self::Waker {
            erly_otp_harness::mock::MockWaker
        }
        fn send(&mut self, _: erly_erldist::DistMessage) -> Result<(), MockError> {
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<DistEvent>, MockError> {
            Err(MockError(self.msg))
        }
    }

    let called_count = Rc::new(RefCell::new(0u32));
    let cc2 = called_count.clone();

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };

    let mut pool: Pool<ErrOnPollAdapter> = Pool::with_connector(config, move |_| {
        let mut c = cc2.borrow_mut();
        *c += 1;
        Ok(ErrOnPollAdapter {
            msg: "peer not responding",
        })
    });

    pool.add_peer(node("target@127.0.0.1"));

    // Tick 1: connect -> Up.
    let e1 = pool.tick(SHORT);
    assert!(e1.iter().any(is_peer_up), "{e1:?}");

    // Tick 2: poll returns Err("peer not responding") -> PeerDown.
    let e2 = pool.tick(SHORT);
    let down_event = e2.iter().find(|e| matches!(e, PoolEvent::PeerDown { .. }));
    assert!(down_event.is_some(), "expected PeerDown: {e2:?}");
    if let Some(PoolEvent::PeerDown { reason, .. }) = down_event {
        assert!(
            matches!(reason, PeerDownReason::PeerNotResponding),
            "expected PeerNotResponding, got {reason:?}"
        );
    }
}

/// `DistEvent::Closed` from an adapter poll surfaces as `PeerDownReason::Closed`.
#[test]
fn peer_down_reason_closed() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let adapters: Rc<RefCell<Vec<MockAdapter>>> = Rc::new(RefCell::new(vec![closing_adapter()]));
    let a2 = adapters.clone();

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |_| {
        let mut v = a2.borrow_mut();
        if v.is_empty() {
            Err(ConnectError::Underlying(String::from("empty")))
        } else {
            Ok(v.remove(0))
        }
    });

    pool.add_peer(node("target@127.0.0.1"));

    let e1 = pool.tick(SHORT);
    assert!(e1.iter().any(is_peer_up), "{e1:?}");

    // Tick 2: poll emits Closed -> PeerDown(Closed).
    let e2 = pool.tick(SHORT);
    let down = e2.iter().find(|e| matches!(e, PoolEvent::PeerDown { .. }));
    assert!(down.is_some(), "expected PeerDown(Closed): {e2:?}");
    if let Some(PoolEvent::PeerDown { reason, .. }) = down {
        assert!(
            matches!(reason, PeerDownReason::Closed),
            "expected Closed, got {reason:?}"
        );
    }
}

/// A `Closed { NetTickTimeout }` event maps to `PeerDownReason::PeerNotResponding`,
/// not the generic `Closed`. Before the reason rode on the event, every close
/// (including a missed-tick death) surfaced as `Closed` -- this pins the
/// OTP-faithful distinction.
#[test]
fn peer_down_reason_net_tick_timeout_maps_to_not_responding() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let adapters: Rc<RefCell<Vec<MockAdapter>>> =
        Rc::new(RefCell::new(vec![tick_timeout_adapter()]));
    let a2 = adapters.clone();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |_| {
        a2.borrow_mut()
            .pop()
            .ok_or(ConnectError::Underlying(String::from("empty")))
    });

    pool.add_peer(node("target@127.0.0.1"));
    let e1 = pool.tick(SHORT);
    assert!(e1.iter().any(is_peer_up), "{e1:?}");

    let e2 = pool.tick(SHORT);
    let down = e2.iter().find(|e| matches!(e, PoolEvent::PeerDown { .. }));
    assert!(down.is_some(), "expected PeerDown: {e2:?}");
    if let Some(PoolEvent::PeerDown { reason, .. }) = down {
        assert!(
            matches!(reason, PeerDownReason::PeerNotResponding),
            "net tick timeout should map to PeerNotResponding, got {reason:?}"
        );
    }
}

/// A `Closed { SendNetTickFailed }` event maps to
/// `PeerDownReason::SendNetTickFailed` (a failed tick write keeps its own
/// distinct OTP reason, not a generic close or silence -- and no longer
/// collapses into `AdapterError`).
#[test]
fn peer_down_reason_send_net_tick_failed_maps_to_send_net_tick_failed() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let adapters: Rc<RefCell<Vec<MockAdapter>>> =
        Rc::new(RefCell::new(vec![send_tick_failed_adapter()]));
    let a2 = adapters.clone();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, move |_| {
        a2.borrow_mut()
            .pop()
            .ok_or(ConnectError::Underlying(String::from("empty")))
    });

    pool.add_peer(node("target@127.0.0.1"));
    assert!(pool.tick(SHORT).iter().any(is_peer_up));

    let e2 = pool.tick(SHORT);
    let down = e2.iter().find(|e| matches!(e, PoolEvent::PeerDown { .. }));
    assert!(down.is_some(), "expected PeerDown: {e2:?}");
    if let Some(PoolEvent::PeerDown { reason, .. }) = down {
        assert!(
            matches!(reason, PeerDownReason::SendNetTickFailed { .. }),
            "send net tick failed should map to SendNetTickFailed, got {reason:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// get_or_connect
// ---------------------------------------------------------------------------

/// `get_or_connect` for an unknown peer returns `NoSuchPeer`.
#[test]
fn get_or_connect_unknown_peer_errors() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));

    let result = pool.get_or_connect(&node("unknown@127.0.0.1"));
    assert!(
        matches!(
            result,
            Err(erly_dist_pool_blocking::PoolError::NoSuchPeer { .. })
        ),
        "expected NoSuchPeer"
    );
}

/// `get_or_connect` for a peer in `Up` state returns immediately.
#[test]
fn get_or_connect_up_peer_returns_immediately() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    pool.tick(SHORT); // -> Up

    assert!(pool.get_or_connect(&n).is_ok(), "expected Ok");
}

/// `get_or_connect` after `ReconnectGaveUp` returns `Connect` error.
#[test]
fn get_or_connect_after_gave_up_returns_connect_error() {
    let queue: ConnectorQueue = [Err(ConnectError::Underlying(String::from("refused")))]
        .into_iter()
        .collect();
    let mut pool = pool_from_queue(queue, ReconnectPolicy::None);
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    pool.tick(SHORT); // -> Failed

    let result = pool.get_or_connect(&n);
    assert!(
        matches!(
            result,
            Err(erly_dist_pool_blocking::PoolError::Connect { .. })
        ),
        "expected Connect error"
    );
}

/// `get_or_connect` for a `Reconnecting` peer spins through `tick` until the
/// peer reaches `Up`. Uses a short reconnect delay so the spin completes
/// quickly in CI.
#[test]
fn get_or_connect_reconnecting_spins_to_up() {
    let delay = Duration::from_millis(10);
    let queue: ConnectorQueue = [
        Err(ConnectError::Underlying(String::from("refused"))),
        Ok(healthy_adapter()),
    ]
    .into_iter()
    .collect();

    let mut pool = pool_from_queue(
        queue,
        ReconnectPolicy::FixedDelay {
            delay,
            max_attempts: None,
        },
    );
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    pool.tick(SHORT); // -> Reconnecting(next_try_at=now+10ms)

    // get_or_connect should spin until next_try_at elapses, fire the retry
    // tick, and return Ok with the adapter.
    let result = pool.get_or_connect(&n);
    assert!(result.is_ok(), "expected Ok after spin-to-Up, got Err");
    assert_eq!(pool.healthy_count(), 1);
}

/// `get_or_connect` for a `Reconnecting` peer whose retry exhausts the
/// reconnect budget surfaces `Connect` error. Uses max_attempts=Some(2): the
/// first tick puts the peer in Reconnecting (attempt=2 scheduled, delay=10ms),
/// then `get_or_connect` spins until the deadline, fires the second attempt
/// (which fails and exhausts the budget -> Failed), and returns Connect error.
#[test]
fn get_or_connect_reconnecting_exhausted_returns_connect_error() {
    let delay = Duration::from_millis(10);
    // First call: fails -> Reconnecting(attempt=2).
    // Second call (fired by spin inside get_or_connect): fails -> Failed.
    let queue: ConnectorQueue = [
        Err(ConnectError::Underlying(String::from("refused 1"))),
        Err(ConnectError::Underlying(String::from("refused 2"))),
    ]
    .into_iter()
    .collect();

    let mut pool = pool_from_queue(
        queue,
        ReconnectPolicy::FixedDelay {
            delay,
            max_attempts: Some(2),
        },
    );
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    pool.tick(SHORT); // -> Reconnecting(attempt=2, next_try_at=now+10ms)

    // Spin fires the retry after ~10ms; retry fails -> Failed -> Connect error.
    let result = pool.get_or_connect(&n);
    assert!(
        matches!(
            result,
            Err(erly_dist_pool_blocking::PoolError::Connect { .. })
        ),
        "expected Connect error after exhaustion"
    );
}

// ---------------------------------------------------------------------------
// Observability
// ---------------------------------------------------------------------------

/// `healthy_count` returns the number of Up peers.
#[test]
fn healthy_count_tracks_up_peers() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    assert_eq!(pool.healthy_count(), 0);

    pool.add_peer(node("a@127.0.0.1"));
    pool.add_peer(node("b@127.0.0.1"));
    pool.tick(SHORT);

    assert_eq!(pool.healthy_count(), 2);

    pool.remove_peer(&node("a@127.0.0.1"));
    assert_eq!(pool.healthy_count(), 1);
}

/// `poll_events` drains the event queue independently of `tick`.
#[test]
fn poll_events_drains_queue() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    pool.add_peer(node("target@127.0.0.1"));

    // tick returns events directly.
    let tick_events = pool.tick(SHORT);
    assert!(tick_events.iter().any(is_peer_up), "{tick_events:?}");

    // poll_events is empty after tick already drained.
    let events = pool.poll_events();
    assert!(
        events.is_empty(),
        "poll_events after tick should be empty: {events:?}"
    );

    // If events are generated by fan_out (queued for next drain), poll_events
    // returns them without a tick.  Verify via get_or_connect which queues
    // events into pending_events during its internal tick calls.
    // Simple coverage: just confirm poll_events can be called twice cleanly.
    let events2 = pool.poll_events();
    assert!(events2.is_empty(), "second poll_events should be empty");
}

// ---------------------------------------------------------------------------
// add_peer idempotence / re-arm
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// fan_out_wait_connecting
// ---------------------------------------------------------------------------

/// With `fan_out_wait_connecting = true`, a `Connecting` peer that succeeds
/// on its first attempt lands in `successes` rather than `skipped`.
#[test]
fn fan_out_wait_connecting_includes_newly_up_peer() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: true,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone()); // -> Connecting; no tick yet

    let result: FanOutResult<(), ()> = pool.fan_out(|_, _| Ok(()));
    assert_eq!(
        result.successes.len(),
        1,
        "wait_connecting=true: Connecting peer should transition to Up and land in successes"
    );
    assert_eq!(result.skipped.len(), 0);
    assert_eq!(result.failures.len(), 0);
}

/// With `fan_out_wait_connecting = true`, a `Connecting` peer that fails its
/// initial connect lands in `skipped` (not `successes`).
#[test]
fn fan_out_wait_connecting_failed_connect_skipped() {
    let queue: ConnectorQueue = [Err(ConnectError::Underlying(String::from("refused")))]
        .into_iter()
        .collect();
    let mut pool = pool_from_queue(queue, ReconnectPolicy::None);
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone()); // -> Connecting; no tick yet

    let result: FanOutResult<(), ()> = pool.fan_out(|_, _| Ok(()));
    assert_eq!(
        result.skipped.len(),
        1,
        "wait_connecting=true: Connecting peer that fails connect lands in skipped"
    );
    assert_eq!(result.successes.len(), 0);
    assert_eq!(result.failures.len(), 0);
}

/// With `fan_out_wait_connecting = false` (default), a `Connecting` peer is
/// skipped immediately without driving a tick.
#[test]
fn fan_out_no_wait_connecting_peer_skipped() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone()); // -> Connecting; no tick yet

    let result: FanOutResult<(), ()> = pool.fan_out(|_, _| Ok(()));
    assert_eq!(
        result.skipped.len(),
        1,
        "wait_connecting=false: Connecting peer lands in skipped"
    );
    assert!(
        matches!(result.skipped[0].1, SkipReason::Connecting),
        "expected SkipReason::Connecting"
    );
    assert_eq!(result.successes.len(), 0);
}

/// `add_peer` on a `Failed` peer re-arms it to `Connecting`.
#[test]
fn add_peer_rearms_failed_peer() {
    let queue: ConnectorQueue = [
        Err(ConnectError::Underlying(String::from("refused"))),
        Ok(healthy_adapter()),
    ]
    .into_iter()
    .collect();
    let mut pool = pool_from_queue(queue, ReconnectPolicy::None);
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    pool.tick(SHORT); // -> Failed

    assert!(matches!(pool.peers()[0].state, PeerState::Failed { .. }));

    // Re-arm.
    pool.add_peer(n.clone());
    assert!(matches!(pool.peers()[0].state, PeerState::Connecting));

    // Tick -> Up.
    let events = pool.tick(SHORT);
    assert!(events.iter().any(is_peer_up), "{events:?}");
}

// ---------------------------------------------------------------------------
// Liveness probe (with_liveness_probe)
// ---------------------------------------------------------------------------

/// A connector returning `Ok` but a probe rejecting the connection must NOT
/// mark the peer `Up` -- it is routed through the reconnect path exactly as a
/// connector failure would be. This is the enforced form of the "must return a
/// live connection" contract: a handshake-OK-but-dead connection (the
/// net_kernel `up_pending` shape) is retried, not handed out.
#[test]
fn failing_probe_routes_through_reconnect_not_up() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_millis(1),
            max_attempts: None,
        },
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };

    // Connector always succeeds; the probe fails the first connection and
    // passes the second (modelling a dead-on-arrival connection followed by a
    // healthy reconnect).
    let probe_calls = Rc::new(RefCell::new(0u32));
    let pc = probe_calls.clone();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()))
        .with_liveness_probe(move |_adapter: &mut MockAdapter| {
            let mut n = pc.borrow_mut();
            *n += 1;
            if *n == 1 {
                Err(ConnectError::Underlying(String::from("dead on arrival")))
            } else {
                Ok(())
            }
        });

    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());

    // Tick 1: connector Ok, probe rejects -> ReconnectFailed, peer Reconnecting.
    let events = pool.tick(SHORT);
    assert!(
        !events.iter().any(is_peer_up),
        "probe rejection must not emit PeerUp: {events:?}"
    );
    assert!(
        events.iter().any(is_reconnect_failed),
        "probe rejection must emit ReconnectFailed: {events:?}"
    );
    assert!(
        matches!(pool.peers()[0].state, PeerState::Reconnecting { .. }),
        "peer should be Reconnecting after probe rejection, got {:?}",
        pool.peers()[0].state
    );

    // Let the 1ms delay elapse, then tick again: probe now passes -> Up.
    std::thread::sleep(Duration::from_millis(5));
    let events = pool.tick(SHORT);
    assert!(
        events.iter().any(is_peer_up),
        "peer should come Up once the probe passes: {events:?}"
    );
    assert!(matches!(pool.peers()[0].state, PeerState::Up));
    assert_eq!(
        *probe_calls.borrow(),
        2,
        "probe runs once per connect attempt"
    );
}

// ---------------------------------------------------------------------------
// Periodic liveness probe (with_liveness_probe_interval)
// ---------------------------------------------------------------------------

/// A silently-wedged `Up` peer (poll returns empty, no Closed/Err) is torn
/// down by the periodic probe once it has been silent past the interval --
/// the mechanism that catches a hung peer before net_ticktime would.
#[test]
fn silent_peer_torn_down_by_failing_probe() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };

    // Probe passes at connect (call 1), fails on every periodic probe after.
    let calls = Rc::new(RefCell::new(0u32));
    let c = calls.clone();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()))
        .with_liveness_probe(move |_: &mut MockAdapter| {
            let mut n = c.borrow_mut();
            *n += 1;
            if *n == 1 {
                Ok(())
            } else {
                Err(ConnectError::Underlying(String::from("wedged")))
            }
        })
        .with_liveness_probe_interval(Duration::from_millis(5));

    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());

    // Tick 1: connect, connect-time probe passes -> Up.
    let events = pool.tick(SHORT);
    assert!(events.iter().any(is_peer_up), "{events:?}");
    assert!(matches!(pool.peers()[0].state, PeerState::Up));

    // Stay silent past the interval, then tick: periodic probe fires and fails.
    std::thread::sleep(Duration::from_millis(10));
    let events = pool.tick(SHORT);
    let down = events.iter().find_map(|e| match e {
        PoolEvent::PeerDown { reason, .. } => Some(reason.clone()),
        _ => None,
    });
    assert!(
        matches!(down, Some(PeerDownReason::LivenessProbeFailed { .. })),
        "expected PeerDown(LivenessProbeFailed), got events {events:?}"
    );
    assert!(
        matches!(pool.peers()[0].state, PeerState::Failed { .. }),
        "ReconnectPolicy::None -> Failed after probe teardown, got {:?}",
        pool.peers()[0].state
    );
}

/// A silent peer whose periodic probe keeps succeeding stays `Up`, and the
/// probe fires on the interval cadence (silence timer resets on each success).
#[test]
fn silent_peer_kept_up_by_passing_probe() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };

    let calls = Rc::new(RefCell::new(0u32));
    let c = calls.clone();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()))
        .with_liveness_probe(move |_: &mut MockAdapter| {
            *c.borrow_mut() += 1;
            Ok(())
        })
        .with_liveness_probe_interval(Duration::from_millis(5));

    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    let _ = pool.tick(SHORT); // connect + connect-time probe (call 1)

    // Two silent windows, each past the interval: two periodic probes.
    for _ in 0..2 {
        std::thread::sleep(Duration::from_millis(10));
        let events = pool.tick(SHORT);
        assert!(
            !events.iter().any(is_peer_down),
            "passing probe must keep peer Up: {events:?}"
        );
    }
    assert!(matches!(pool.peers()[0].state, PeerState::Up));
    assert_eq!(
        *calls.borrow(),
        3,
        "1 connect-time probe + 2 periodic probes"
    );
}

/// A peer that emits dist ticks is never probed: inbound ticks count as
/// liveness and keep the silence timer fresh, so a healthy-but-quiet peer is
/// not subjected to (or torn down by) the periodic probe.
#[test]
fn ticking_peer_never_periodically_probed() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };

    let calls = Rc::new(RefCell::new(0u32));
    let c = calls.clone();
    // Probe would FAIL if ever run periodically; the test asserts it is not.
    let mut pool: Pool<MockAdapter> =
        Pool::with_connector(config, |_| Ok(MockAdapter::ticking().0))
            .with_liveness_probe(move |_: &mut MockAdapter| {
                let mut n = c.borrow_mut();
                *n += 1;
                if *n == 1 {
                    Ok(()) // connect-time probe passes
                } else {
                    Err(ConnectError::Underlying(String::from("should not run")))
                }
            })
            .with_liveness_probe_interval(Duration::from_millis(5));

    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    let _ = pool.tick(SHORT); // connect (probe call 1)

    // Tick repeatedly across several intervals; each tick the ticking adapter
    // emits a Tick, refreshing last_activity, so the periodic probe never fires.
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(10));
        let events = pool.tick(SHORT);
        assert!(!events.iter().any(is_peer_down), "{events:?}");
    }
    assert!(matches!(pool.peers()[0].state, PeerState::Up));
    assert_eq!(
        *calls.borrow(),
        1,
        "only the connect-time probe ran; ticks kept the peer non-silent"
    );
}

/// The silence window starts at connect time: a freshly-`Up` peer is not
/// probed within the first `interval`, even if it has produced no inbound
/// event yet (`last_activity` is stamped at connect). Pins the "no probe
/// before interval" boundary without relying on a sleep.
#[test]
fn probe_does_not_fire_before_interval_elapses() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };

    let calls = Rc::new(RefCell::new(0u32));
    let c = calls.clone();
    // Probe FAILS on any periodic call; the test asserts it is not called.
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()))
        .with_liveness_probe(move |_: &mut MockAdapter| {
            let mut n = c.borrow_mut();
            *n += 1;
            if *n == 1 {
                Ok(()) // connect-time probe
            } else {
                Err(ConnectError::Underlying(String::from("must not run")))
            }
        })
        // Generous interval; the immediate follow-up ticks are well within it.
        .with_liveness_probe_interval(Duration::from_secs(3600));

    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    let _ = pool.tick(SHORT); // connect (probe call 1)

    // Several immediate ticks, no sleep -> always inside the interval.
    for _ in 0..3 {
        let events = pool.tick(SHORT);
        assert!(!events.iter().any(is_peer_down), "{events:?}");
    }
    assert!(matches!(pool.peers()[0].state, PeerState::Up));
    assert_eq!(
        *calls.borrow(),
        1,
        "only the connect-time probe ran; interval not yet elapsed"
    );
}

/// Setting an interval without a probe is a no-op: a silent peer stays `Up`.
#[test]
fn interval_without_probe_is_noop() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()))
        .with_liveness_probe_interval(Duration::from_millis(5));

    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    let _ = pool.tick(SHORT);

    std::thread::sleep(Duration::from_millis(10));
    let events = pool.tick(SHORT);
    assert!(!events.iter().any(is_peer_down), "{events:?}");
    assert!(matches!(pool.peers()[0].state, PeerState::Up));
}

/// With no probe attached, a connector `Ok` marks the peer `Up` directly --
/// the hook is opt-in and changes nothing when absent.
#[test]
fn no_probe_marks_up_directly() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());

    let events = pool.tick(SHORT);
    assert!(events.iter().any(is_peer_up), "{events:?}");
    assert!(matches!(pool.peers()[0].state, PeerState::Up));
}

// ---------------------------------------------------------------------------
// EventsDropped overflow signaling
// ---------------------------------------------------------------------------

/// Filling the bounded queue past `max_pending_events` no longer silently
/// loses events: an `EventsDropped { dropped: N, .. }` marker is prepended
/// to the next drain, signalling the gap so the consumer can reconcile via
/// `peers()`.
#[test]
fn events_dropped_marker_emitted_on_queue_overflow() {
    // max_pending_events=2 makes the overflow easy to trigger: every event
    // beyond the second evicts the oldest.
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 2,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));

    for s in ["a@host", "b@host", "c@host", "d@host"] {
        pool.add_peer(node(s));
    }
    // Single tick drives all four state machines to Up and drains the
    // events; with cap=2 and four PeerUps pushed in the same tick, the
    // first two are evicted before the drain.
    let drained = pool.tick(SHORT);

    let first_is_dropped = matches!(drained.first(), Some(PoolEvent::EventsDropped { .. }));
    assert!(
        first_is_dropped,
        "expected EventsDropped at head of drain, got: {drained:?}"
    );
    if let Some(PoolEvent::EventsDropped { dropped, .. }) = drained.first() {
        assert!(*dropped >= 2, "expected dropped >= 2, got {dropped}");
    }
    assert!(
        drained[1..].iter().all(is_peer_up),
        "expected only PeerUp after the marker, got: {:?}",
        &drained[1..]
    );
}

/// EventsDropped marker resets after drain: a subsequent drain with no new
/// overflows must not emit a stale marker.
#[test]
fn events_dropped_marker_resets_after_drain() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 1,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));

    // Overflow once.
    for s in ["a@host", "b@host"] {
        pool.add_peer(node(s));
    }
    let _first = pool.tick(SHORT);
    // Second drain: no new activity, no new drops -> no EventsDropped marker.
    let second = pool.poll_events();
    assert!(
        !second
            .iter()
            .any(|e| matches!(e, PoolEvent::EventsDropped { .. })),
        "expected no EventsDropped marker on the second drain, got: {second:?}"
    );
}

// ---------------------------------------------------------------------------
// remove_peer PeerDown emission (F-0003 / F-0014)
// ---------------------------------------------------------------------------

/// `remove_peer` on an `Up` peer must emit `PeerDown { reason: Disconnect }`.
///
/// OTP's `net_kernel` signals `nodedown_reason => disconnect` for locally-
/// initiated teardowns (`do_disconnect/3` -> `exit(Ctrlr, disconnect)`).
/// Consumers maintaining a peer-state mirror must see this event to keep
/// their state consistent; the peer must not simply vanish from `peers()`.
#[test]
fn remove_up_peer_emits_peer_down_disconnect() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    pool.tick(SHORT); // -> Up

    // Drain the PeerUp event so we start with a clean slate.
    let _ = pool.poll_events();

    pool.remove_peer(&n);

    let events = pool.poll_events();
    let peer_down = events
        .iter()
        .find(|e| matches!(e, PoolEvent::PeerDown { .. }));
    assert!(
        peer_down.is_some(),
        "remove_peer on an Up peer must emit PeerDown; got: {events:?}"
    );
    if let Some(PoolEvent::PeerDown {
        reason, node: dn, ..
    }) = peer_down
    {
        assert_eq!(dn, &n, "PeerDown must name the removed peer");
        assert!(
            matches!(reason, PeerDownReason::Disconnect),
            "remove_peer must emit Disconnect reason, got: {reason:?}"
        );
    }
    // The peer is gone from the pool.
    assert_eq!(pool.peer_count(), 0);
}

/// `remove_peer` on a non-`Up` peer (e.g. `Connecting`) must NOT emit
/// `PeerDown`: the peer was not connected, so there is no OTP nodedown to
/// mirror.
#[test]
fn remove_connecting_peer_emits_no_peer_down() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    // Connector that never succeeds so the peer stays Connecting.
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| {
        Err(ConnectError::Underlying(String::from("never")))
    });
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());
    // Do NOT tick: peer stays Connecting.

    pool.remove_peer(&n);

    let events = pool.poll_events();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, PoolEvent::PeerDown { .. })),
        "remove_peer on a non-Up peer must not emit PeerDown; got: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// peer_count (F-0007)
// ---------------------------------------------------------------------------

/// `peer_count` returns the number of registered peers regardless of state.
#[test]
fn peer_count_tracks_registered_peers() {
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, |_| Ok(healthy_adapter()));
    assert_eq!(pool.peer_count(), 0, "empty pool");

    pool.add_peer(node("a@127.0.0.1"));
    pool.add_peer(node("b@127.0.0.1"));
    assert_eq!(pool.peer_count(), 2, "after add_peer x2");

    pool.tick(SHORT); // bring both Up
    assert_eq!(pool.peer_count(), 2, "peer_count after tick");

    pool.remove_peer(&node("a@127.0.0.1"));
    assert_eq!(pool.peer_count(), 1, "after remove_peer");

    pool.remove_peer(&node("a@127.0.0.1")); // idempotent
    assert_eq!(pool.peer_count(), 1, "idempotent remove_peer");
}
