//! Mock-connector lifecycle tests for the blocking pool.
//!
//! Covers state-machine transitions, reconnect policy, `PoolEvent` emission,
//! `fan_out` failure isolation, `with_peer`, and `poll_events` -- all driven
//! by an in-process mock connector without real I/O (ADR 0030 thread-per-peer).
//!
//! Tests use `poll_events(budget)` to wait for worker-thread state transitions
//! rather than `tick` (which no longer exists). The workers self-drive;
//! the consumer observes them via `poll_events`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_local_caller};
use erly_dist::pool::blocking::Pool;
use erly_dist::pool::blocking::{
    ConnectError, FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerState, PoolConfig,
    PoolError, PoolEvent, ReconnectPolicy, SkipReason,
};
use erly_dist::{Adapter, AdapterWaker, DFlags, DistEvent, DistMessage};
use erly_symbols::NodeName;

/// How long to wait for a worker to deliver an event.
/// 30s to absorb OS scheduler delays under workspace-parallel test load:
/// each pool test spawns worker threads; with 15 tests running in parallel
/// the process may have 30+ threads competing for CPU time.
const BUDGET: Duration = Duration::from_secs(30);
/// Short budget for tests that expect rapid transitions.
const SHORT: Duration = Duration::from_millis(1);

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

fn node(s: &str) -> NodeName {
    NodeName::parse(s).unwrap()
}

fn healthy_adapter() -> MockAdapter {
    MockAdapter::new(vec![]).0
}

/// Build a pool whose connector pops from `adapters`.
fn pool_from_list(
    adapters: Vec<Result<MockAdapter, ConnectError>>,
    policy: ReconnectPolicy,
) -> Pool<MockAdapter> {
    let q: Arc<Mutex<std::collections::VecDeque<Result<MockAdapter, ConnectError>>>> =
        Arc::new(Mutex::new(adapters.into_iter().collect()));
    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: policy,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    Pool::with_connector(config, local, move |_node| {
        q.lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(ConnectError::message("queue empty".to_owned())))
    })
}

/// Wait until we see at least one matching event, or deadline expires.
fn wait_for_event<P, A: Adapter + Send + 'static>(
    pool: &mut Pool<A>,
    pred: P,
    budget: Duration,
) -> Vec<PoolEvent>
where
    P: Fn(&PoolEvent) -> bool,
{
    let deadline = Instant::now() + budget;
    let mut all: Vec<PoolEvent> = Vec::new();
    while Instant::now() < deadline {
        let slice = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(10));
        let events = pool.poll_events(slice);
        let found = events.iter().any(&pred);
        all.extend(events);
        if found {
            return all;
        }
    }
    all
}

fn is_peer_up(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::PeerUp { .. })
}
fn is_peer_down(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::PeerDown { .. })
}
fn is_reconnect_failed(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::ReconnectFailed { .. })
}
fn is_gave_up(e: &PoolEvent) -> bool {
    matches!(e, PoolEvent::ReconnectGaveUp { .. })
}

// ---------------------------------------------------------------------------
// Connection lifecycle
// ---------------------------------------------------------------------------

/// `add_peer` + worker connects -> `PeerUp` event; peer moves to `Up`.
#[test]
fn connecting_to_up_on_success() {
    let mut pool = pool_from_list(vec![Ok(healthy_adapter())], ReconnectPolicy::None);
    let n = node("target@127.0.0.1");
    pool.add_peer(n.clone());

    let events = wait_for_event(&mut pool, is_peer_up, BUDGET);
    assert!(
        events.iter().any(is_peer_up),
        "expected PeerUp; got {events:?}"
    );
    let peers = pool.peers();
    let snap = peers.iter().find(|p| p.node == n).unwrap();
    assert!(
        matches!(snap.state, PeerState::Up),
        "expected Up; got {:?}",
        snap.state
    );
}

/// Initial connect failure with `ReconnectPolicy::None` -> `Failed` state,
/// `ReconnectFailed` + `ReconnectGaveUp` events.
#[test]
fn connecting_to_failed_on_none_policy() {
    let mut pool = pool_from_list(
        vec![Err(ConnectError::new(MarkerConnectError { code: 61 }))],
        ReconnectPolicy::None,
    );
    let n = node("fail_none@127.0.0.1");
    pool.add_peer(n.clone());

    let events = wait_for_event(&mut pool, is_gave_up, BUDGET);
    assert!(
        events.iter().any(is_reconnect_failed),
        "expected ReconnectFailed"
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
        61
    );
    assert!(events.iter().any(is_gave_up), "expected ReconnectGaveUp");

    let peers = pool.peers();
    let snap = peers.iter().find(|p| p.node == n).unwrap();
    let PeerState::Failed {
        last_error: PeerFailure::Connect(error),
        ..
    } = &snap.state
    else {
        panic!("expected typed connector failure; got {:?}", snap.state);
    };
    assert_eq!(
        error
            .source_ref()
            .downcast_ref::<MarkerConnectError>()
            .expect("snapshot preserves connector error")
            .code,
        61
    );
}

/// Connector fails once, then succeeds on the next reconnect attempt.
#[test]
fn reconnecting_to_up_after_one_failure() {
    let mut pool = pool_from_list(
        vec![
            Err(ConnectError::message("blip".to_owned())),
            Ok(healthy_adapter()),
        ],
        ReconnectPolicy::FixedDelay {
            delay: Duration::ZERO,
            max_attempts: None,
        },
    );
    let n = node("retry@127.0.0.1");
    pool.add_peer(n.clone());

    let events = wait_for_event(&mut pool, is_peer_up, BUDGET);
    assert!(
        events.iter().any(is_peer_up),
        "expected PeerUp after retry; got {events:?}"
    );

    let peers = pool.peers();
    let snap = peers.iter().find(|p| p.node == n).unwrap();
    assert!(
        matches!(snap.state, PeerState::Up),
        "expected Up after retry; got {:?}",
        snap.state
    );
    assert_eq!(
        snap.failure_count, 1,
        "exactly the one scripted connect failure must precede Up"
    );
}

/// A peer-specific retry policy overrides a pool default of no retries.
#[test]
fn add_peer_with_policy_enables_retry_for_one_peer() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_connector = Arc::clone(&attempts);
    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool = Pool::with_connector(config, local, move |_node| {
        if attempts_for_connector.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(ConnectError::message("first failure"))
        } else {
            Ok(healthy_adapter())
        }
    });
    let n = node("policy_retry@127.0.0.1");

    pool.add_peer_with_policy(
        n.clone(),
        ReconnectPolicy::FixedDelay {
            delay: Duration::ZERO,
            max_attempts: Some(2),
        },
    );

    let events = wait_for_event(&mut pool, is_peer_up, BUDGET);
    assert!(
        events.iter().any(is_reconnect_failed),
        "expected the initial failure; got {events:?}"
    );
    assert!(
        events.iter().any(is_peer_up),
        "expected the override to reconnect; got {events:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

/// A peer-specific no-retry policy suppresses the pool's retry default.
#[test]
fn add_peer_with_policy_disables_retry_for_one_peer() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_connector = Arc::clone(&attempts);
    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::ZERO,
            max_attempts: None,
        },
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool = Pool::with_connector(config, local, move |_node| {
        attempts_for_connector.fetch_add(1, Ordering::SeqCst);
        Err::<MockAdapter, _>(ConnectError::message("permanent failure"))
    });
    let n = node("policy_none@127.0.0.1");

    pool.add_peer_with_policy(n, ReconnectPolicy::None);

    let events = wait_for_event(&mut pool, is_gave_up, BUDGET);
    assert!(
        events.iter().any(is_gave_up),
        "expected the override to stop retries; got {events:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

/// `ReconnectPolicy::FixedDelay { max_attempts: Some(2) }` gives up after 2 failures.
#[test]
fn gave_up_after_max_attempts() {
    let mut pool = pool_from_list(
        vec![
            Err(ConnectError::message("fail1".to_owned())),
            Err(ConnectError::message("fail2".to_owned())),
        ],
        ReconnectPolicy::FixedDelay {
            delay: Duration::ZERO,
            max_attempts: Some(2),
        },
    );
    let n = node("maxfail@127.0.0.1");
    pool.add_peer(n.clone());

    let events = wait_for_event(&mut pool, is_gave_up, BUDGET);
    let attempts = events
        .iter()
        .find_map(|e| match e {
            PoolEvent::ReconnectGaveUp { attempts, .. } => Some(*attempts),
            _ => None,
        })
        .expect("expected ReconnectGaveUp; got {events:?}");
    assert_eq!(
        attempts, 2,
        "the give-up must report the configured attempt count; got {events:?}"
    );

    let peers = pool.peers();
    let snap = peers.iter().find(|p| p.node == n).unwrap();
    assert!(
        matches!(snap.state, PeerState::Failed { .. }),
        "expected Failed; got {:?}",
        snap.state
    );
}

// ---------------------------------------------------------------------------
// PeerDown on adapter events
// ---------------------------------------------------------------------------

/// A `closing()` adapter emits `DistEvent::Closed` -> `PeerDown` event.
#[test]
fn peer_down_on_closed_adapter() {
    let closing = MockAdapter::closing().0;
    let mut pool = pool_from_list(vec![Ok(closing)], ReconnectPolicy::None);
    let n = node("closing@127.0.0.1");
    pool.add_peer(n.clone());

    let events = wait_for_event(&mut pool, is_peer_down, BUDGET);
    // The named contract is the PeerDown event itself, carrying the
    // transport-teardown reason (`Closed`): the adapter's `closing()` closes
    // the connection, which is not a tick timeout and not an adapter error.
    let down = events
        .iter()
        .find_map(|e| match e {
            PoolEvent::PeerDown { reason, .. } => Some(reason),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected PeerDown after adapter close; got {events:?}"));
    assert!(
        matches!(down, PeerDownReason::Closed),
        "a closing adapter must report the transport-teardown reason; got {down:?}"
    );
}

// ---------------------------------------------------------------------------
// fan_out
// ---------------------------------------------------------------------------

/// `fan_out` over two Up peers: both closures run, results in successes.
#[test]
fn fan_out_two_up_peers() {
    let mut pool = pool_from_list(
        vec![Ok(healthy_adapter()), Ok(healthy_adapter())],
        ReconnectPolicy::None,
    );
    let n1 = node("fo_a@127.0.0.1");
    let n2 = node("fo_b@127.0.0.1");
    pool.add_peer(n1.clone());
    pool.add_peer(n2.clone());

    // Wait for both Up.
    let deadline = Instant::now() + BUDGET;
    while Instant::now() < deadline && pool.healthy_count() < 2 {
        let _ = pool.poll_events(Duration::from_millis(10));
    }
    assert!(pool.healthy_count() >= 2, "expected 2 healthy peers");

    let result: FanOutResult<u32, FanOutError> =
        pool.fan_out(|_node, _adapter, _rpc| 42u32, BUDGET);

    assert_eq!(result.successes.len(), 2);
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());
    assert!(result.successes.iter().all(|(_, v)| *v == 42));
    assert!(
        result.successes.iter().any(|(n, _)| *n == n1)
            && result.successes.iter().any(|(n, _)| *n == n2),
        "both registered peers must appear in successes; got {:?}",
        result.successes
    );
}

/// `fan_out` waits for a Connecting peer when
/// `fan_out_wait_connecting` is set.
///
/// The Connecting peer's connector parks on a release channel. The release
/// is sent from an already-Up peer's fan-out callback, and `fan_out`
/// dispatches callbacks only after it has snapshotted peer states, so the
/// snapshot is guaranteed to have observed Connecting. Removing the wait
/// branch would therefore skip the peer at snapshot time and the fixture
/// would fail on the missing success.
#[test]
fn fan_out_waits_for_connecting_peer_when_configured() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        fan_out_wait_connecting: true,
        ..PoolConfig::default()
    };
    let n_up = node("wait-up@127.0.0.1");
    let n_wait = node("wait-connect@127.0.0.1");
    let n_wait_for_connector = n_wait.clone();
    let mut pool = Pool::with_connector(config, mock_local_caller(), move |node| {
        if *node == n_wait_for_connector {
            started_tx.send(()).expect("signal connector start");
            // Channel closure means the fixture ended without the explicit
            // release (e.g. an assertion failed): treat it as cancellation
            // so teardown never waits on a permanently parked connector.
            let _ = release_rx.lock().unwrap().recv();
        }
        Ok(healthy_adapter())
    });
    // Re-bound after `pool` so that on an assertion failure the sender drops
    // before the pool: closing the channel releases the parked connector,
    // and teardown cannot wait out its shutdown deadline against it.
    let release_tx = release_tx;
    pool.add_peer(n_up.clone());
    pool.add_peer(n_wait.clone());

    // The Connecting peer's connector must be parked, and the Up peer must
    // be Up, before fan_out snapshots the states.
    started_rx
        .recv_timeout(BUDGET)
        .expect("connector should start");
    let deadline = Instant::now() + BUDGET;
    let mut saw_up = false;
    while Instant::now() < deadline && !saw_up {
        let events = pool.poll_events(Duration::from_millis(10));
        saw_up = events
            .iter()
            .any(|e| matches!(e, PoolEvent::PeerUp { node, .. } if *node == n_up));
    }
    assert!(saw_up, "the up peer never became Up within {BUDGET:?}");

    // The callback releases the parked connector; the wait branch must
    // still fold the peer in.
    let n_up_for_callback = n_up.clone();
    let result = pool.fan_out(
        move |node, _adapter, _rpc| {
            if *node == n_up_for_callback {
                release_tx.send(()).expect("release connector");
            }
            42u32
        },
        Duration::from_secs(1),
    );

    assert!(result.failures.is_empty(), "got {:?}", result.failures);
    assert!(result.skipped.is_empty(), "got {:?}", result.skipped);
    assert_eq!(result.successes.len(), 2, "got {:?}", result.successes);
    for n in [&n_up, &n_wait] {
        assert!(
            result
                .successes
                .iter()
                .any(|(node, v)| node == n && *v == 42),
            "expected ({n:?}, 42) in successes; got {:?}",
            result.successes
        );
    }
}

#[test]
fn fan_out_skips_connecting_peer_when_wait_is_disabled() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        fan_out_wait_connecting: false,
        ..PoolConfig::default()
    };
    let mut pool = Pool::with_connector(config, mock_local_caller(), move |_node| {
        started_tx.send(()).expect("signal connector start");
        // Channel closure means the fixture ended without an explicit
        // release (e.g. an assertion failed): treat it as cancellation.
        let _ = release_rx.lock().unwrap().recv();
        Ok(healthy_adapter())
    });
    // Re-bound after `pool` so that on an assertion failure the sender drops
    // before the pool: closing the channel releases the parked connector,
    // and teardown cannot wait out its shutdown deadline against it.
    let release_tx = release_tx;
    let peer = node("skip-connect@127.0.0.1");
    pool.add_peer(peer.clone());
    started_rx
        .recv_timeout(BUDGET)
        .expect("connector should start");

    let result = pool.fan_out(|_node, _adapter, _rpc| 42u32, Duration::from_secs(1));
    assert!(result.successes.is_empty());
    assert!(result.failures.is_empty());
    assert_eq!(result.skipped, vec![(peer, SkipReason::Connecting)]);

    release_tx.send(()).expect("release connector");
    let events = wait_for_event(&mut pool, is_peer_up, BUDGET);
    assert!(
        events.iter().any(is_peer_up),
        "released peer should finish connecting"
    );
}

/// `fan_out` skips peers in `Failed` state.
///
/// Uses a node-keyed connector so each peer always receives its own
/// adapter regardless of which worker thread calls the connector first.
/// A shared queue (`pool_from_list`) is non-deterministic across peers
/// when workers race on connect under parallel test load.
#[test]
fn fan_out_failed_peer_is_skipped() {
    let n_up = node("fanout_up@127.0.0.1");
    let n_fail = node("fanout_fail@127.0.0.1");

    // Node-keyed adapters: n_up gets a healthy adapter on every call;
    // n_fail always gets a connect error. No ordering dependency.
    let n_up_c = n_up.clone();
    let n_fail_c = n_fail.clone();
    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool = Pool::with_connector(config, local, move |node| {
        if *node == n_up_c {
            Ok(healthy_adapter())
        } else if *node == n_fail_c {
            Err(ConnectError::message("refused".to_owned()))
        } else {
            Err(ConnectError::message("unknown peer".to_owned()))
        }
    });
    pool.add_peer(n_up.clone());
    pool.add_peer(n_fail.clone());

    // Wait until we have seen both: PeerUp for n_up AND ReconnectGaveUp for
    // n_fail. Accumulate all events in a single loop so we cannot miss an
    // event that arrived before we started waiting for it.
    let deadline = Instant::now() + BUDGET;
    let mut saw_up = false;
    let mut saw_gave_up = false;
    while Instant::now() < deadline && (!saw_up || !saw_gave_up) {
        let events = pool.poll_events(Duration::from_millis(10));
        for e in &events {
            if matches!(e, PoolEvent::PeerUp { node, .. } if *node == n_up) {
                saw_up = true;
            }
            if is_gave_up(e) {
                saw_gave_up = true;
            }
        }
    }
    assert!(saw_up, "n_up never became Up within {BUDGET:?}");
    assert!(saw_gave_up, "n_fail never gave up within {BUDGET:?}");

    let result: FanOutResult<u32, FanOutError> = pool.fan_out(|_node, _adapter, _rpc| 1u32, BUDGET);

    assert_eq!(result.successes, vec![(n_up, 1)]);
    assert!(
        result.failures.is_empty(),
        "a skipped peer is not a failure; got {:?}",
        result.failures
    );
    assert_eq!(result.skipped.len(), 1);
    assert_eq!(result.skipped[0].0, n_fail);
    assert!(matches!(result.skipped[0].1, SkipReason::Failed { .. }));
}

/// `fan_out` on an empty pool returns empty result.
#[test]
fn fan_out_empty_pool() {
    let local = mock_local_caller();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(PoolConfig::default(), local, |_| {
        Err(ConnectError::message("empty".to_owned()))
    });

    let result: FanOutResult<u32, FanOutError> = pool.fan_out(|_node, _adapter, _rpc| 0u32, BUDGET);

    assert!(result.successes.is_empty());
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());
}

/// A budget too large for the platform's `Instant` representation must
/// behave as "effectively unbounded", not panic the coordinator.
#[test]
fn fan_out_tolerates_an_unrepresentable_deadline() {
    let mut pool = pool_from_list(vec![Ok(healthy_adapter())], ReconnectPolicy::None);
    let n = node("huge-budget@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    let result: FanOutResult<u32, FanOutError> =
        pool.fan_out(|_node, _adapter, _rpc| 42u32, Duration::MAX);

    assert_eq!(result.successes, vec![(n, 42)]);
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());
}

// ---------------------------------------------------------------------------
// with_peer
// ---------------------------------------------------------------------------

/// `with_peer` on an Up peer returns the closure result.
#[test]
fn with_peer_up_peer_returns_result() {
    let mut pool = pool_from_list(vec![Ok(healthy_adapter())], ReconnectPolicy::None);
    let n = node("wp_up@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    let result = pool.with_peer(&n, |_adapter, _rpc| 99u32);
    assert!(result.is_ok(), "expected Ok from with_peer; got {result:?}");
    assert_eq!(result.unwrap(), 99u32);
}

/// Output a callback leaves queued in `Rpc` (the `noproc` monitor
/// auto-reply here) must be flushed before the worker's next idle poll,
/// not a full poll timeout later.
#[test]
fn callback_output_is_flushed_before_the_next_idle_poll() {
    use erly_symbols::{Atom, Pid, Ref};

    let (adapter, sent) = MockAdapter::new(vec![]);
    let mut pool = pool_from_list(vec![Ok(adapter)], ReconnectPolicy::None);
    let n = node("flush@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    pool.with_peer(&n, |_adapter, rpc| {
        let monitorer = Pid::new(Atom::known("peer@host"), 1, 0, 1);
        let mref =
            Ref::new(Atom::known("peer@host"), 1, &[42, 0, 1]).expect("ids slice has length 3");
        rpc.on_event(DistEvent::Message(Box::new(DistMessage::MonitorP {
            from: monitorer,
            to: erly_dist::MonitorTarget::Pid(rpc.self_pid().clone()),
            ref_: mref,
        })));
        // Deliberately leave the auto-reply queued in `rpc`.
    })
    .expect("callback delivered");

    // The worker idles in `poll(WORKER_POLL_TIMEOUT)` (100 ms). The queued
    // reply must go out before that wait, not after it.
    let flush_deadline = Instant::now() + Duration::from_millis(50);
    let flushed = loop {
        if !sent.lock().unwrap().is_empty() {
            break true;
        }
        if Instant::now() >= flush_deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(
        flushed,
        "output queued by a completed callback must be flushed before the \
         next idle poll wait"
    );
}

#[test]
fn erpc_enabled_when_spawn_negotiated() {
    use erly_symbols::Atom;

    let mut pool = pool_from_list(vec![Ok(healthy_adapter())], ReconnectPolicy::None);
    let n = node("spawn-ok@127.0.0.1");
    pool.add_peer(n.clone());
    let events = wait_for_event(&mut pool, is_peer_up, BUDGET);
    assert!(events.iter().any(is_peer_up), "expected PeerUp");

    let enabled = pool
        .with_peer(&n, |_adapter, rpc| {
            rpc.erpc_cast(Atom::known("erlang"), Atom::known("now"), Vec::new())
                .is_ok()
        })
        .expect("with_peer delivered");

    assert!(
        enabled,
        "erpc_cast must succeed when DFLAG_SPAWN was negotiated"
    );
}

#[test]
fn erpc_disabled_when_spawn_not_negotiated() {
    use erly_dist::{DFlag, DFlags};
    use erly_symbols::Atom;

    let adapter = healthy_adapter().with_negotiated_flags(DFlags::default().clear(DFlag::Spawn));
    let mut pool = pool_from_list(vec![Ok(adapter)], ReconnectPolicy::None);
    let n = node("spawn-no@127.0.0.1");
    pool.add_peer(n.clone());
    let events = wait_for_event(&mut pool, is_peer_up, BUDGET);
    assert!(events.iter().any(is_peer_up), "expected PeerUp");

    let disabled = pool
        .with_peer(&n, |_adapter, rpc| {
            rpc.erpc_cast(Atom::known("erlang"), Atom::known("now"), Vec::new())
                .is_err()
        })
        .expect("with_peer delivered");

    assert!(
        disabled,
        "erpc_cast must return SpawnNotNegotiated when DFLAG_SPAWN was absent"
    );
}

/// `with_peer` on an unregistered peer returns `NoSuchPeer`.
#[test]
fn with_peer_unknown_returns_no_such_peer() {
    let local = mock_local_caller();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(PoolConfig::default(), local, |_| {
        Err(ConnectError::message("no".to_owned()))
    });
    let n = node("ghost@127.0.0.1");

    let result = pool.with_peer(&n, |_adapter, _rpc| 0u32);
    assert!(
        matches!(
            result,
            Err(erly_dist::pool::blocking::PoolError::NoSuchPeer { .. })
        ),
        "expected NoSuchPeer; got {result:?}"
    );
}

/// `with_peer` on a registered peer that is not Up returns `PeerUnavailable`.
#[test]
fn with_peer_registered_non_up_returns_peer_unavailable() {
    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> = Pool::with_connector(config, local, |_| {
        Err(ConnectError::message("refused".to_owned()))
    });
    let n = node("unavailable@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_gave_up, BUDGET);

    let result = pool.with_peer(&n, |_adapter, _rpc| 0u32);
    match result {
        Err(PoolError::PeerUnavailable { node, state }) => {
            assert_eq!(node, n);
            assert!(matches!(state, PeerState::Failed { .. }));
        }
        other => panic!("expected PeerUnavailable; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// poll_events
// ---------------------------------------------------------------------------

/// `poll_events(ZERO)` returns immediately without blocking.
#[test]
fn poll_events_zero_returns_immediately() {
    let local = mock_local_caller();
    let mut pool: Pool<MockAdapter> = Pool::with_connector(PoolConfig::default(), local, |_| {
        Err(ConnectError::message("no".to_owned()))
    });
    let start = Instant::now();
    let events = pool.poll_events(Duration::ZERO);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(100),
        "poll_events(ZERO) blocked: {elapsed:?}"
    );
    // No peers were ever registered, so a non-blocking sweep must find
    // nothing queued.
    assert!(
        events.is_empty(),
        "a pool with no peers must yield no events; got {events:?}"
    );
}

// ---------------------------------------------------------------------------
// remove_peer
// ---------------------------------------------------------------------------

/// `remove_peer` on an Up peer emits `PeerDown { Disconnect }`.
#[test]
fn remove_peer_up_emits_disconnect() {
    let mut pool = pool_from_list(vec![Ok(healthy_adapter())], ReconnectPolicy::None);
    let n = node("rm_up@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    pool.remove_peer(&n);

    // Drain any remaining events.
    let events = pool.poll_events(Duration::from_millis(50));
    // pool.remove_peer pushes PeerDown synchronously before removing the worker.
    let all_events = events;
    assert!(
        all_events.iter().any(|e| matches!(
            e,
            PoolEvent::PeerDown {
                reason: PeerDownReason::Disconnect,
                ..
            }
        )),
        "expected PeerDown(Disconnect) after remove_peer; got {all_events:?}"
    );
}

/// `remove_peer` on a non-Up peer does not emit `PeerDown`.
#[test]
fn remove_peer_non_up_no_event() {
    let mut pool = pool_from_list(
        vec![Err(ConnectError::message("refused".to_owned()))],
        ReconnectPolicy::None,
    );
    let n = node("rm_fail@127.0.0.1");
    pool.add_peer(n.clone());
    // Wait for the Failed state (no Up reached): the give-up event is the
    // evidence the peer is terminal before the removal, so the negative
    // assertion below cannot pass vacuously on a peer that never connected.
    let events = wait_for_event(&mut pool, is_gave_up, BUDGET);
    assert!(
        events.iter().any(is_gave_up),
        "the peer must fail before the removal; got {events:?}"
    );

    let pre_events = pool.poll_events(Duration::ZERO);
    pool.remove_peer(&n);
    let post_events = pool.poll_events(Duration::from_millis(10));

    let all_events: Vec<_> = pre_events.into_iter().chain(post_events).collect();
    assert!(
        !all_events.iter().any(|e| matches!(
            e,
            PoolEvent::PeerDown {
                reason: PeerDownReason::Disconnect,
                ..
            }
        )),
        "expected NO PeerDown(Disconnect) when removing non-Up peer; got {all_events:?}"
    );
}

// ---------------------------------------------------------------------------
// Peer count
// ---------------------------------------------------------------------------

/// `peer_count` reflects registered peers.
#[test]
fn peer_count_tracks_adds_and_removes() {
    let mut pool = pool_from_list(
        vec![Ok(healthy_adapter()), Ok(healthy_adapter())],
        ReconnectPolicy::None,
    );
    assert_eq!(pool.peer_count(), 0);

    let n1 = node("cnt_a@127.0.0.1");
    let n2 = node("cnt_b@127.0.0.1");
    pool.add_peer(n1.clone());
    assert_eq!(pool.peer_count(), 1);
    pool.add_peer(n2.clone());
    assert_eq!(pool.peer_count(), 2);

    pool.remove_peer(&n1);
    assert_eq!(pool.peer_count(), 1);
}

// ---------------------------------------------------------------------------
// Liveness probe failure
// ---------------------------------------------------------------------------

/// A liveness probe runs before `PeerUp`, so its failure is a failed
/// connection attempt rather than a down transition.
#[test]
fn liveness_probe_failure_does_not_emit_peer_down() {
    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let pool = Pool::with_connector(config, local, |_| Ok(healthy_adapter()));
    // Attach a probe that always fails with a typed ConnectError.
    let mut pool =
        pool.with_liveness_probe(|_adapter| Err(ConnectError::message("probe refused".to_owned())));

    let n = node("probe_fail@127.0.0.1");
    pool.add_peer(n.clone());

    let events = wait_for_event(&mut pool, is_gave_up, BUDGET);
    assert!(events.iter().any(is_reconnect_failed), "got {events:?}");
    assert!(events.iter().any(is_gave_up), "got {events:?}");
    assert!(!events.iter().any(is_peer_up), "got {events:?}");
    assert!(!events.iter().any(is_peer_down), "got {events:?}");
}

// ---------------------------------------------------------------------------
// Panicked worker
// ---------------------------------------------------------------------------

/// A worker closure that panics causes
/// `PeerDown { Panicked(payload) }` with the panic message string.
#[test]
fn worker_panic_emits_peer_down_panicked() {
    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    let mut pool: Pool<MockAdapter> =
        Pool::with_connector(config, local, |_| Ok(healthy_adapter()));

    let n = node("panicky@127.0.0.1");
    pool.add_peer(n.clone());

    // Wait for the peer to come Up, then trigger a panic via with_peer.
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    // Send a closure that panics. The pool's catch_unwind catches it, emits
    // WorkerEvent::Panicked, which becomes PeerDown { Panicked }.
    // The with_peer call returns PeerExited because the reply channel drops
    // when the panic unwinds before the reply is sent.
    let reply = pool.with_peer(&n, |_adapter, _rpc| {
        panic!("test panic payload");
    });
    assert!(
        matches!(reply, Err(PoolError::PeerExited { .. })),
        "a panicking callback must be reported as PeerExited to its caller; \
         got {reply:?}"
    );

    // Wait for PeerDown { Panicked }.
    let events = wait_for_event(&mut pool, is_peer_down, BUDGET);
    let down = events
        .iter()
        .find(|e| matches!(e, PoolEvent::PeerDown { .. }))
        .expect("expected PeerDown after worker panic");

    if let PoolEvent::PeerDown { reason, .. } = down {
        assert!(
            matches!(reason, PeerDownReason::Panicked(_)),
            "expected Panicked; got {reason:?}"
        );
        if let PeerDownReason::Panicked(payload) = reason {
            assert!(
                payload.contains("test panic payload"),
                "expected payload to contain 'test panic payload'; got {payload:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Panic replacement: reconnect deadline and failure history
// ---------------------------------------------------------------------------

/// One scripted `poll` step for [`ScriptedAdapter`].
enum ScriptedPoll {
    /// Sleep, then panic. A panic unwinding out of `poll` is caught by the
    /// worker's `catch_unwind`, so this is a deterministic connection
    /// teardown with a `Panicked` reason.
    ParkThenPanic(Duration),
}

/// An adapter whose `poll` timeline is scripted per connection generation.
///
/// Like [`MockAdapter`], this is an in-process pool-test fixture: it never
/// touches a socket, and `send` only records.
struct ScriptedAdapter {
    script: Arc<Mutex<VecDeque<ScriptedPoll>>>,
    /// What an exhausted script does: a short idle, so a recovered worker
    /// idles instead of spinning.
    default_idle: Duration,
}

impl ScriptedAdapter {
    fn new(script: Vec<ScriptedPoll>) -> Self {
        Self {
            script: Arc::new(Mutex::new(script.into_iter().collect())),
            default_idle: Duration::from_millis(10),
        }
    }

    /// A recovered-generation adapter: idle forever at test scale.
    fn recovered() -> Self {
        Self::new(Vec::new())
    }
}

#[derive(Clone)]
struct ScriptedWaker;

impl AdapterWaker for ScriptedWaker {
    fn wake(&self) {}
}

#[derive(Debug)]
struct ScriptedError;

impl std::fmt::Display for ScriptedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("scripted adapter error")
    }
}

impl std::error::Error for ScriptedError {}

impl Adapter for ScriptedAdapter {
    type Error = ScriptedError;
    type Waker = ScriptedWaker;

    fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
        match self.script.lock().unwrap().pop_front() {
            Some(ScriptedPoll::ParkThenPanic(d)) => {
                std::thread::sleep(d);
                panic!("scripted poll panic");
            }
            None => {
                std::thread::sleep(self.default_idle);
                Ok(vec![])
            }
        }
    }

    fn waker(&self) -> Self::Waker {
        ScriptedWaker
    }

    fn negotiated_flags(&self) -> DFlags {
        DFlags::default()
    }
}

/// A panic replacement honors the reconnect policy's delay and carries the
/// previous worker's failure history.
///
/// The first worker's `poll` parks long enough for a second callback to be
/// queued behind it, then panics: the queued callback is exactly the input
/// that used to pull the retry ahead of its deadline. The replacement must
/// start from the panic teardown's failure count, wait the full recorded
/// delay despite the pending callback, and recover through one failed
/// attempt.
#[test]
fn panic_replacement_waits_for_reconnect_deadline_and_keeps_history() {
    use std::collections::VecDeque;

    let connect_times = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let times_for_connector = Arc::clone(&connect_times);

    let local = mock_local_caller();
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_millis(400),
            max_attempts: None,
        },
        tick_interval: SHORT,
        max_pending_events: 128,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    // Connect queue: the panicking generation, one failing replacement
    // attempt, then a recovered idle generation.
    let adapters: Arc<Mutex<VecDeque<Result<ScriptedAdapter, ConnectError>>>> =
        Arc::new(Mutex::new(
            [
                Ok(ScriptedAdapter::new(vec![ScriptedPoll::ParkThenPanic(
                    Duration::from_millis(250),
                )])),
                Err(ConnectError::message("replacement attempt failed")),
                Ok(ScriptedAdapter::recovered()),
            ]
            .into_iter()
            .collect(),
        ));
    let mut pool: Pool<ScriptedAdapter> = Pool::with_connector(config, local, move |_node| {
        times_for_connector.lock().unwrap().push(Instant::now());
        adapters
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(ScriptedAdapter::recovered()))
    });

    let n = node("panic-delay@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    // The worker is parked inside its scripted poll. Give a second callback
    // a wide dispatch window before the scripted panic fires.
    std::thread::sleep(Duration::from_millis(50));
    let reply = pool.with_peer(&n, |_adapter, _rpc| 42u32);
    assert!(
        matches!(reply, Err(PoolError::PeerExited { .. })),
        "a callback queued across the panic must be reported as exited; got {reply:?}"
    );

    // Recovery: the replacement waits the policy delay past the panic, its
    // first attempt fails, its second succeeds.
    let events = wait_for_event(&mut pool, is_peer_up, BUDGET);
    assert!(
        events.iter().any(|e| matches!(
            e,
            PoolEvent::PeerDown {
                reason: PeerDownReason::Panicked(_),
                ..
            }
        )),
        "expected the scripted panic as PeerDown(Panicked); got {events:?}"
    );
    assert!(
        events.iter().any(is_peer_up),
        "expected recovery; got {events:?}"
    );

    let times = connect_times.lock().unwrap().clone();
    assert!(
        times.len() >= 3,
        "expected initial connect, failed and successful replacement attempts; got {times:?}"
    );
    let from_initial_to_first_replacement = times[1].saturating_duration_since(times[0]);
    assert!(
        from_initial_to_first_replacement
            >= Duration::from_millis(400) + Duration::from_millis(150),
        "the replacement's first attempt must wait the recorded delay after the \
         panic teardown (scripted panic at +250ms, delay 400ms); got \
         {from_initial_to_first_replacement:?}"
    );

    let peers = pool.peers();
    let snap = peers.iter().find(|p| p.node == n).unwrap();
    assert!(
        matches!(snap.state, PeerState::Up),
        "expected recovery to Up; got {:?}",
        snap.state
    );
    assert_eq!(
        snap.failure_count, 2,
        "the panic teardown plus the failed replacement attempt must both count \
         toward the per-peer failure generation"
    );

    pool.shutdown();
}

// ---------------------------------------------------------------------------
// NodeDownReason mapping (unit: no thread needed)
// ---------------------------------------------------------------------------

/// The direct `NodeDownReason` -> `PeerDownReason` mapping is unit-covered by
/// the inline `nodedown_reason_maps_one_to_one` test in `pool.rs`. This
/// fixture exercises the threaded path instead: the mapped reason must
/// survive publication through the worker's event queue.
#[test]
fn nodedown_reason_event_emission() {
    let closing = MockAdapter::closing_with_reason(erly_dist::NodeDownReason::ConnectionClosed).0;
    let mut pool = pool_from_list(vec![Ok(closing)], ReconnectPolicy::None);
    let n = node("nd_cc@127.0.0.1");
    pool.add_peer(n.clone());

    // Wait until we see PeerDown or ReconnectGaveUp (covers the case where
    // PeerUp and PeerDown arrive in the same poll batch and the first
    // wait_for_event drains both).
    let events = wait_for_event(&mut pool, |e| is_peer_down(e) || is_gave_up(e), BUDGET);
    let down = events
        .iter()
        .find(|e| matches!(e, PoolEvent::PeerDown { .. }))
        .expect("expected PeerDown");
    if let PoolEvent::PeerDown { reason, .. } = down {
        assert!(
            matches!(reason, PeerDownReason::Closed),
            "expected Closed; got {:?}",
            reason
        );
    }
}

// ---------------------------------------------------------------------------
// Post-deadline fan_out replies and worker disconnect/panic waker retirement
// ---------------------------------------------------------------------------

#[test]
fn fan_out_post_deadline_reply_is_reported_as_timeout() {
    let mut pool = pool_from_list(vec![Ok(healthy_adapter())], ReconnectPolicy::None);
    let n = node("late-reply@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    let result = pool.fan_out(
        |_node, _adapter, _rpc| {
            std::thread::sleep(Duration::from_millis(80));
            7u32
        },
        Duration::from_millis(20),
    );
    assert!(
        result.successes.is_empty(),
        "a closure completing past the deadline must not land in successes; got {:?}",
        result.successes
    );
    assert_eq!(result.failures.len(), 1);
    assert_eq!(result.failures[0].0, n);
    assert!(
        matches!(result.failures[0].1, FanOutError::Timeout),
        "expected FanOutError::Timeout; got {:?}",
        result.failures[0].1
    );
    pool.shutdown();
}

#[test]
fn fan_out_does_not_run_closure_after_deadline_elapses_while_queued() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ran = Arc::new(AtomicUsize::new(0));
    let ran_for_op = Arc::clone(&ran);
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));

    struct GatedAdapter {
        gate_rx: Arc<Mutex<mpsc::Receiver<()>>>,
        gated: bool,
    }
    impl Adapter for GatedAdapter {
        type Error = ScriptedError;
        type Waker = ScriptedWaker;
        fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
            if self.gated {
                self.gated = false;
                let _ = self.gate_rx.lock().unwrap().recv_timeout(BUDGET);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(vec![])
        }
        fn waker(&self) -> Self::Waker {
            ScriptedWaker
        }
        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    let config = PoolConfig {
        reconnect: ReconnectPolicy::None,
        tick_interval: SHORT,
        ..PoolConfig::default()
    };
    let mut pool = Pool::with_connector(config, mock_local_caller(), move |_| {
        Ok(GatedAdapter {
            gate_rx: Arc::clone(&gate_rx),
            gated: true,
        })
    });
    let n = node("queued-expired@127.0.0.1");
    pool.add_peer(n.clone());
    wait_for_event(&mut pool, is_peer_up, BUDGET);

    // Worker is parked in its gated poll, so the fan_out closure sits queued
    // until after the 30 ms deadline expires.
    let result = pool.fan_out(
        move |_node, _adapter, _rpc| {
            ran_for_op.fetch_add(1, Ordering::SeqCst);
            99u32
        },
        Duration::from_millis(30),
    );
    assert!(result.successes.is_empty());
    assert!(matches!(
        result.failures.as_slice(),
        [(peer, FanOutError::Timeout)] if *peer == n
    ));

    // Release the worker to drain its command channel and confirm the expired
    // closure was skipped instead of running post-deadline.
    let _ = gate_tx.send(());
    let marker = pool
        .with_peer(&n, |_adapter, _rpc| 123u32)
        .expect("subsequent with_peer should run after drain");
    assert_eq!(marker, 123);
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "expired fan_out closure must be skipped when dequeued past deadline"
    );
    pool.shutdown();
}

#[test]
fn worker_disconnect_and_panic_retire_published_waker() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Clone)]
    struct CountingWaker {
        wakes: Arc<AtomicUsize>,
    }
    impl AdapterWaker for CountingWaker {
        fn wake(&self) {
            self.wakes.fetch_add(1, Ordering::SeqCst);
        }
    }

    enum ExitMode {
        Close,
        Panic,
    }

    struct RetiringAdapter {
        waker: CountingWaker,
        exit_mode: ExitMode,
        triggered: Arc<AtomicBool>,
    }
    impl Adapter for RetiringAdapter {
        type Error = ScriptedError;
        type Waker = CountingWaker;
        fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
            if self.triggered.load(Ordering::Acquire) {
                match self.exit_mode {
                    ExitMode::Close => {
                        return Ok(vec![DistEvent::Closed {
                            reason: erly_dist::NodeDownReason::ConnectionClosed,
                        }]);
                    }
                    ExitMode::Panic => panic!("retire waker on panic"),
                }
            }
            std::thread::sleep(Duration::from_millis(5));
            Ok(vec![])
        }
        fn waker(&self) -> Self::Waker {
            self.waker.clone()
        }
        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    for (name, is_panic) in [
        ("waker-close@127.0.0.1", false),
        ("waker-panic@127.0.0.1", true),
    ] {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_for_connector = Arc::clone(&wakes);
        let triggered = Arc::new(AtomicBool::new(false));
        let triggered_for_connector = Arc::clone(&triggered);
        let config = PoolConfig {
            reconnect: ReconnectPolicy::None,
            tick_interval: SHORT,
            ..PoolConfig::default()
        };
        let mut pool = Pool::with_connector(config, mock_local_caller(), move |_| {
            Ok(RetiringAdapter {
                waker: CountingWaker {
                    wakes: Arc::clone(&wakes_for_connector),
                },
                exit_mode: if is_panic {
                    ExitMode::Panic
                } else {
                    ExitMode::Close
                },
                triggered: Arc::clone(&triggered_for_connector),
            })
        });
        let n = node(name);
        pool.add_peer(n.clone());
        wait_for_event(&mut pool, is_peer_up, BUDGET);

        // Sanity: while Up, with_peer wakes the published waker.
        pool.with_peer(&n, |_, _| ()).expect("peer is up");
        assert!(
            wakes.load(Ordering::SeqCst) >= 1,
            "live peer should have woken its waker"
        );

        // Trigger disconnect or panic and wait for ReconnectGaveUp.
        triggered.store(true, Ordering::Release);
        let events = wait_for_event(&mut pool, is_gave_up, BUDGET);
        assert!(
            events.iter().any(is_gave_up),
            "expected ReconnectGaveUp for {name}; got {events:?}"
        );

        // Removing the peer calls `waker.wake()` on the retired handle; the
        // cleared slot must not invoke the previous adapter's waker again.
        let wakes_after_down = wakes.load(Ordering::SeqCst);
        pool.remove_peer(&n);
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            wakes_after_down,
            "retired waker for {name} must not be woken after disconnect/panic"
        );
    }
}
