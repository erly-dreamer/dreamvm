//! Core pool implementation: thread-per-peer.
//!
//! One worker thread per peer. Each worker blocks in `adapter.poll(WORKER_POLL_TIMEOUT)`
//! and wakes on I/O or an explicit `waker.wake()` call via the coordinator.
//! Commands flow via a per-peer bounded `crossbeam_channel` command channel;
//! worker-to-coordinator state stays bounded without blocking workers:
//!
//! - Each peer handle shares a latest-value `Arc<Mutex<PeerSnapshot>>` that
//!   the worker overwrites in place on state transitions.
//! - Public [`PoolEvent`]s are pushed directly into a mutex-guarded ring
//!   capped at [`PoolConfig::max_pending_events`] (dropping oldest-first and
//!   counting discards for [`PoolEvent::EventsDropped`]).
//! - Panic notices are stored at most once per live peer generation.
//! - Workers notify the coordinator via a `bounded::<()>(1)` wakeup channel
//!   (`try_send(())`), so workers never block and memory stays bounded even
//!   when the caller stops draining.
//!
//! ## Waker bootstrap
//!
//! The adapter (and its waker) are created inside the worker thread. The
//! coordinator needs the waker to send wake signals. A shared latest-value
//! slot bridges that ownership boundary: every successful connect replaces
//! the slot before `PeerUp` is emitted, including reconnects. Until the first
//! waker is installed, `cmd_tx.send(cmd)` alone suffices: once the worker is
//! idling in `adapter.poll` (or its reconnect wait), commands are drained at
//! the next poll return, at most `WORKER_POLL_TIMEOUT` later. A command that
//! arrives while the worker is still inside the caller's connector or
//! liveness probe waits for that callback to return -- those callbacks own
//! their duration and no pool timeout applies to them.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::rpc::{LocalCaller, Rpc};
use crate::{Adapter, AdapterWaker, DFlag, DistEvent, NodeDownReason};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use erly_symbols::NodeName;
use rand::{Rng as _, SeedableRng as _};

use crate::pool::blocking::error::{ConnectError, PoolError};
use crate::pool::blocking::types::{
    FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState, PoolConfig,
    PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};

// ---------------------------------------------------------------------------
// Long poll timeout inside worker.
// ---------------------------------------------------------------------------

/// How long the worker blocks in `adapter.poll` before returning to drain
/// commands.
///
/// `DistConnection::poll` (and its TLS sibling) watch the wakeup fd alongside
/// socket and the wakeup pipe. A `waker.wake()` call writes to the pipe,
/// causing the readiness wait to return immediately. For those adapters this constant
/// is a safety-net ceiling, not a latency bound: the worker returns promptly
/// on `wake()` under any normal load.
///
/// Kept at 100 ms because:
/// - The pool's mock-adapter tests use `MockWaker`, a no-op, so the worker
///   actually sleeps for the full timeout on each idle poll cycle. Bumping
///   this above ~100 ms would proportionally slow those tests.
/// - For production `DistConnection` adapters the value is immaterial:
///   `wake()` interrupts the wait immediately regardless.
/// - A 100 ms ceiling bounds worst-case latency for any hypothetical future
///   adapter that does not honour the waker.
const WORKER_POLL_TIMEOUT: Duration = Duration::from_millis(100);

/// Total grace period for peer workers to exit after a shutdown signal.
///
/// Rust threads cannot be forcefully cancelled. After this deadline the pool
/// drops the join handle (detaching the stuck worker) and reports the peer as
/// abandoned from [`Pool::shutdown`].
const WORKER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Commands coordinator -> worker
// ---------------------------------------------------------------------------

type ClosureBox<A> = Box<dyn FnOnce(&mut A, &mut Rpc) + Send + 'static>;
type FanOutReplyRx<R> = Receiver<Option<(Instant, R)>>;

/// A command from the coordinator to a peer's worker thread.
enum PeerCmd<A: Adapter> {
    /// Run the boxed closure on the peer's adapter and Rpc.
    WithAdapter(ClosureBox<A>),
    /// Tear down: worker exits its loop.
    Shutdown,
}

// ---------------------------------------------------------------------------
// Bounded worker -> coordinator publication
// ---------------------------------------------------------------------------

/// Panic notice emitted by a worker after `catch_unwind`.
///
/// Keyed by `NodeName` and gated on `active_generations` inside
/// [`SharedEvents`], so at most one notice per live peer generation is ever
/// retained.
struct PanicNotice {
    generation: u64,
    node: NodeName,
    payload: String,
    at: Instant,
}

/// Shared bounded event ring, active-generation gate, and panic notices.
///
/// Never nested with any other mutex (`SnapshotSlot` or `WakerSlot`) and never
/// held across user callbacks or blocking channel operations, so lock depth is
/// strictly one and coordinator/worker deadlocks are ruled out by construction.
struct SharedEvents {
    max_pending_events: usize,
    pending_events: VecDeque<PoolEvent>,
    events_dropped_since_drain: usize,
    /// Currently registered worker generation per peer. Events and panic
    /// notices from any other generation are discarded on arrival so a
    /// detached old worker can neither publish events nor retire a
    /// replacement handle.
    active_generations: HashMap<NodeName, u64>,
    /// Pending panic notices, at most one per live peer generation.
    panics: HashMap<NodeName, PanicNotice>,
}

impl SharedEvents {
    fn new(max_pending_events: usize) -> Self {
        Self {
            max_pending_events,
            pending_events: VecDeque::new(),
            events_dropped_since_drain: 0,
            active_generations: HashMap::new(),
            panics: HashMap::new(),
        }
    }

    fn register_generation(&mut self, node: NodeName, generation: u64) {
        self.active_generations.insert(node, generation);
    }

    fn retire_generation(&mut self, node: &NodeName) {
        self.active_generations.remove(node);
        self.panics.remove(node);
    }

    fn push_event(&mut self, event: PoolEvent) {
        if self.max_pending_events == 0 {
            // Zero capacity: the queue never holds an event. Count the real
            // discard instead of popping an empty queue and reporting a
            // phantom drop.
            self.events_dropped_since_drain += 1;
            return;
        }
        if self.pending_events.len() >= self.max_pending_events {
            // Drop the oldest event (O(1) with VecDeque).
            self.pending_events.pop_front();
            self.events_dropped_since_drain += 1;
        }
        self.pending_events.push_back(event);
    }

    fn push_worker_event(&mut self, node: &NodeName, generation: u64, event: PoolEvent) -> bool {
        if self.active_generations.get(node).copied() == Some(generation) {
            self.push_event(event);
            true
        } else {
            false
        }
    }

    fn push_panic(&mut self, notice: PanicNotice) -> bool {
        if self.active_generations.get(&notice.node).copied() == Some(notice.generation) {
            self.panics.insert(notice.node.clone(), notice);
            true
        } else {
            false
        }
    }

    fn take_panics(&mut self) -> Vec<PanicNotice> {
        self.panics.drain().map(|(_, notice)| notice).collect()
    }

    fn drain_events(&mut self) -> Vec<PoolEvent> {
        let mut out = std::mem::take(&mut self.pending_events);
        if self.events_dropped_since_drain > 0 {
            let dropped = std::mem::take(&mut self.events_dropped_since_drain);
            // Prepend the EventsDropped marker as the first event so callers
            // see the gap before any subsequent events. O(1) with VecDeque.
            out.push_front(PoolEvent::EventsDropped {
                dropped,
                at: Instant::now(),
            });
        }
        out.into()
    }
}

/// Worker-side publisher handle into [`SharedEvents`] plus a `bounded(1)`
/// coordinator wakeup token.
#[derive(Clone)]
struct EventSink {
    shared: Arc<Mutex<SharedEvents>>,
    wake_tx: Sender<()>,
}

impl EventSink {
    fn notify(&self) {
        let _ = self.wake_tx.try_send(());
    }

    fn emit(&self, node: &NodeName, generation: u64, event: PoolEvent) {
        let published = self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_worker_event(node, generation, event);
        if published {
            self.notify();
        }
    }

    fn emit_panic(&self, notice: PanicNotice) {
        let published = self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_panic(notice);
        if published {
            self.notify();
        }
    }
}

/// Latest-value per-handle snapshot shared between one worker generation and
/// its owning `PeerHandle`.
///
/// Replacing a handle allocates a fresh `SnapshotSlot`, so a detached old
/// worker overwriting its own slot can never mutate a replacement handle's
/// snapshot.
#[derive(Clone)]
struct SnapshotSlot {
    current: Arc<Mutex<PeerSnapshot>>,
}

impl SnapshotSlot {
    fn new(initial: PeerSnapshot) -> Self {
        Self {
            current: Arc::new(Mutex::new(initial)),
        }
    }

    fn get(&self) -> PeerSnapshot {
        self.current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set(&self, snapshot: PeerSnapshot) {
        *self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
    }
}

// ---------------------------------------------------------------------------
// Per-peer handle held by the coordinator
// ---------------------------------------------------------------------------

struct WakerSlot<W> {
    current: Arc<Mutex<Option<W>>>,
}

impl<W> Clone for WakerSlot<W> {
    fn clone(&self) -> Self {
        Self {
            current: Arc::clone(&self.current),
        }
    }
}

impl<W> WakerSlot<W> {
    fn new() -> Self {
        Self {
            current: Arc::new(Mutex::new(None)),
        }
    }

    fn replace(&self, waker: W) {
        *self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(waker);
    }

    /// Retire the published waker.
    ///
    /// The worker calls this when its adapter is dropped, so the slot never
    /// keeps a wakeup owner whose connection is gone: between a disconnect
    /// and the next successful connect the slot is empty and `wake` is a
    /// no-op (once the worker is idling again, commands are picked up at its
    /// next poll return or reconnect wait, at most `WORKER_POLL_TIMEOUT`
    /// later; time spent inside a connector or probe callback is the
    /// caller's).
    fn clear(&self) {
        *self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

impl<W: AdapterWaker + Clone> WakerSlot<W> {
    fn wake(&self) {
        let waker = self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

struct PeerHandle<A: Adapter + Send + 'static> {
    cmd_tx: Sender<PeerCmd<A>>,
    worker: Option<JoinHandle<()>>,
    /// Latest adapter waker, replaced atomically after every successful
    /// connection so reconnection never leaves the coordinator with a stale
    /// socket's wake handle.
    waker: WakerSlot<A::Waker>,
    /// Shared stop flag set before dropping `cmd_tx` and waking the worker so
    /// a worker with a full command channel still exits promptly without
    /// draining queued callbacks.
    shutdown: Arc<AtomicBool>,
    reconnect: ReconnectPolicy,
    /// Latest-value snapshot owned by this worker generation.
    snapshot: SnapshotSlot,
    /// Identifies the worker this handle was spawned for. Events and panic
    /// notices carry the same value; `SharedEvents` drops any from another
    /// generation so a detached old worker cannot mutate or retire this entry.
    generation: u64,
}

impl<A: Adapter + Send + 'static> PeerHandle<A> {
    fn wake(&self) {
        // Before the first connection installs a waker, an idle worker drains
        // the command on its next poll return (at most WORKER_POLL_TIMEOUT);
        // a worker still inside its connector or probe picks it up when that
        // callback returns.
        self.waker.wake();
    }
}

// ---------------------------------------------------------------------------
// Worker state machine
// ---------------------------------------------------------------------------

/// Initial state for a freshly spawned worker.
enum WorkerStart {
    /// Fresh registration: attempt the first connection immediately.
    Connect,
    /// Replacement after the previous worker panicked: start in the
    /// coordinator-computed reconnect state, carrying the failure history and
    /// active backoff attempt.
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        last_error: PeerFailure,
        failure_count: u64,
    },
}

enum WorkerState {
    Connecting,
    Up {
        connected_at: Instant,
    },
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        last_error: PeerFailure,
    },
    Failed {
        since: Instant,
        last_error: PeerFailure,
    },
    Shutdown,
}

/// Attempt one connection. Returns the next state for the worker loop.
/// If the connection succeeds, enters the poll loop and returns its
/// resulting state.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn do_connect<A>(
    node: &NodeName,
    connector: &ConnectorFn<A>,
    liveness_probe: Option<&(dyn Fn(&mut A) -> Result<(), ConnectError> + Send + Sync)>,
    local_caller: &LocalCaller,
    cmd_rx: &Receiver<PeerCmd<A>>,
    shutdown: &AtomicBool,
    events: &EventSink,
    snapshot_slot: &SnapshotSlot,
    waker: &WakerSlot<A::Waker>,
    config: &PoolConfig,
    generation: u64,
    attempt: u32,
    is_reconnect: bool,
    failure_count: &mut u64,
) -> WorkerState
where
    A: Adapter + Send + 'static,
{
    if shutdown.load(Ordering::Acquire) {
        return WorkerState::Shutdown;
    }

    if is_reconnect {
        events.emit(
            node,
            generation,
            PoolEvent::ReconnectAttempt {
                node: node.clone(),
                attempt,
                at: Instant::now(),
            },
        );
    }

    let result = connector(node);
    if shutdown.load(Ordering::Acquire) {
        return WorkerState::Shutdown;
    }

    match result {
        Ok(mut adapter) => {
            // Verify liveness before declaring Up.
            let probe_err = liveness_probe.and_then(|p| p(&mut adapter).err());
            if shutdown.load(Ordering::Acquire) {
                return WorkerState::Shutdown;
            }
            if let Some(e) = probe_err {
                let now = Instant::now();
                *failure_count = failure_count.saturating_add(1);
                events.emit(
                    node,
                    generation,
                    PoolEvent::ReconnectFailed {
                        node: node.clone(),
                        attempt,
                        error: e.clone(),
                        at: now,
                    },
                );
                let new_state = make_reconnect_state(config, attempt, PeerFailure::Connect(e), now);
                emit_state_transition(
                    events,
                    snapshot_slot,
                    node,
                    generation,
                    &new_state,
                    *failure_count,
                    now,
                    attempt,
                );
                return new_state;
            }

            // Publish the current connection's waker and Up snapshot before
            // PeerUp is emitted, so coordinator calls waking on PeerUp target
            // the live adapter generation and observe PeerState::Up.
            waker.replace(adapter.waker());

            let now = Instant::now();
            let connected_at = now;
            update_snapshot(
                snapshot_slot,
                events,
                node,
                &WorkerState::Up { connected_at },
                *failure_count,
            );
            events.emit(
                node,
                generation,
                PoolEvent::PeerUp {
                    node: node.clone(),
                    at: now,
                },
            );

            // Enter the poll/dispatch loop.
            let spawn_negotiated = adapter.negotiated_flags().contains(DFlag::Spawn);
            let mut rpc = Rpc::new(local_caller.clone(), spawn_negotiated);
            poll_loop(
                node,
                &mut adapter,
                &mut rpc,
                cmd_rx,
                shutdown,
                events,
                snapshot_slot,
                waker,
                config,
                generation,
                failure_count,
            )
        }
        Err(e) => {
            let now = Instant::now();
            *failure_count = failure_count.saturating_add(1);
            events.emit(
                node,
                generation,
                PoolEvent::ReconnectFailed {
                    node: node.clone(),
                    attempt,
                    error: e.clone(),
                    at: now,
                },
            );
            let new_state = make_reconnect_state(config, attempt, PeerFailure::Connect(e), now);
            emit_state_transition(
                events,
                snapshot_slot,
                node,
                generation,
                &new_state,
                *failure_count,
                now,
                attempt,
            );
            new_state
        }
    }
}

/// Publish the post-attempt snapshot, plus `ReconnectGaveUp` when the policy
/// has exhausted its attempts.
#[allow(clippy::too_many_arguments)]
fn emit_state_transition(
    events: &EventSink,
    snapshot_slot: &SnapshotSlot,
    node: &NodeName,
    generation: u64,
    state: &WorkerState,
    failure_count: u64,
    at: Instant,
    attempts: u32,
) {
    update_snapshot(snapshot_slot, events, node, state, failure_count);
    if matches!(state, WorkerState::Failed { .. }) {
        events.emit(
            node,
            generation,
            PoolEvent::ReconnectGaveUp {
                node: node.clone(),
                attempts,
                at,
            },
        );
    }
}

/// Main poll loop. Returns the next `WorkerState` after the connection drops
/// or a shutdown command arrives. [`WorkerState::Shutdown`] tells the outer
/// loop to exit.
#[allow(clippy::too_many_arguments)] // The worker context is explicit at this boundary, as in `do_connect`.
fn poll_loop<A>(
    node: &NodeName,
    adapter: &mut A,
    rpc: &mut Rpc,
    cmd_rx: &Receiver<PeerCmd<A>>,
    shutdown: &AtomicBool,
    events: &EventSink,
    snapshot_slot: &SnapshotSlot,
    waker: &WakerSlot<A::Waker>,
    config: &PoolConfig,
    generation: u64,
    failure_count: &mut u64,
) -> WorkerState
where
    A: Adapter + Send + 'static,
{
    loop {
        if shutdown.load(Ordering::Acquire) {
            return WorkerState::Shutdown;
        }

        // Block until I/O, wakeup-pipe signal, or timeout.
        let poll_events = match adapter.poll(WORKER_POLL_TIMEOUT) {
            Ok(evs) => evs,
            Err(e) => {
                if shutdown.load(Ordering::Acquire) {
                    return WorkerState::Shutdown;
                }
                // Retire the published waker BEFORE emitting `PeerDown` so any
                // coordinator call waking on the teardown observes an already-
                // cleared slot.
                waker.clear();
                let reason = map_adapter_error(e);
                let now = Instant::now();
                *failure_count = failure_count.saturating_add(1);
                events.emit(
                    node,
                    generation,
                    PoolEvent::PeerDown {
                        node: node.clone(),
                        reason: reason.clone(),
                        at: now,
                    },
                );
                let ns = make_reconnect_state(config, 1, PeerFailure::Down(reason), now);
                emit_state_transition(
                    events,
                    snapshot_slot,
                    node,
                    generation,
                    &ns,
                    *failure_count,
                    now,
                    1,
                );
                return ns;
            }
        };

        if shutdown.load(Ordering::Acquire) {
            return WorkerState::Shutdown;
        }

        // Process adapter events via the Rpc state machine. `on_event` takes
        // the event by value so a reply term moves into the pending entry
        // instead of being copied out of a borrow, which means the close
        // reason -- wanted below, after the outbound drain -- has to be read
        // off the borrow here. `NodeDownReason` carries at most an `Arc`, so
        // keeping it costs a refcount bump; keep the first one, matching the
        // scan this replaces.
        let mut closed: Option<PeerDownReason> = None;
        for ev in poll_events {
            if closed.is_none()
                && let DistEvent::Closed { reason } = &ev
            {
                closed = Some(map_nodedown_reason(reason.clone()));
            }
            rpc.on_event(ev);
        }

        // Flush outbound messages the Rpc produced.
        if let Some(ns) = flush_rpc_outbound(
            node,
            adapter,
            rpc,
            events,
            snapshot_slot,
            waker,
            config,
            generation,
            failure_count,
        ) {
            return ns;
        }

        // Check for Closed event.
        if let Some(peer_reason) = closed {
            waker.clear();
            let now = Instant::now();
            *failure_count = failure_count.saturating_add(1);
            events.emit(
                node,
                generation,
                PoolEvent::PeerDown {
                    node: node.clone(),
                    reason: peer_reason.clone(),
                    at: now,
                },
            );
            let ns = make_reconnect_state(config, 1, PeerFailure::Down(peer_reason), now);
            emit_state_transition(
                events,
                snapshot_slot,
                node,
                generation,
                &ns,
                *failure_count,
                now,
                1,
            );
            return ns;
        }

        // Drain pending commands non-blocking. Check the shutdown flag on
        // every iteration so a stop signal exits immediately even when the
        // command channel is full of queued closures.
        loop {
            if shutdown.load(Ordering::Acquire) {
                return WorkerState::Shutdown;
            }
            match cmd_rx.try_recv() {
                Ok(PeerCmd::WithAdapter(f)) => {
                    f(adapter, rpc);
                }
                Ok(PeerCmd::Shutdown) | Err(TryRecvError::Disconnected) => {
                    return WorkerState::Shutdown;
                }
                Err(TryRecvError::Empty) => break,
            }
        }

        // A command callback can leave automatically queued responses in
        // `Rpc` (for example the `noproc` monitor auto-reply). Flush them
        // before the next idle poll: the poll that just returned may have
        // consumed the command wakeup, so without this drain the queued
        // output waits a full `WORKER_POLL_TIMEOUT` for the next poll
        // return.
        if let Some(ns) = flush_rpc_outbound(
            node,
            adapter,
            rpc,
            events,
            snapshot_slot,
            waker,
            config,
            generation,
            failure_count,
        ) {
            return ns;
        }
    }
}

/// Flush `Rpc`-queued output through the adapter.
///
/// Returns the reconnect state to propagate when the adapter rejected a
/// message, `None` when the queue drained cleanly.
#[allow(clippy::too_many_arguments)]
fn flush_rpc_outbound<A>(
    node: &NodeName,
    adapter: &mut A,
    rpc: &mut Rpc,
    events: &EventSink,
    snapshot_slot: &SnapshotSlot,
    waker: &WakerSlot<A::Waker>,
    config: &PoolConfig,
    generation: u64,
    failure_count: &mut u64,
) -> Option<WorkerState>
where
    A: Adapter + Send + 'static,
{
    while let Some(out) = rpc.take_outbound() {
        if let Err(e) = adapter.send(out) {
            waker.clear();
            let reason = map_adapter_error(e);
            let now = Instant::now();
            *failure_count = failure_count.saturating_add(1);
            events.emit(
                node,
                generation,
                PoolEvent::PeerDown {
                    node: node.clone(),
                    reason: reason.clone(),
                    at: now,
                },
            );
            let ns = make_reconnect_state(config, 1, PeerFailure::Down(reason), now);
            emit_state_transition(
                events,
                snapshot_slot,
                node,
                generation,
                &ns,
                *failure_count,
                now,
                1,
            );
            return Some(ns);
        }
    }
    None
}

/// Drain commands until Shutdown, stop flag, or channel disconnect.
fn drain_until_shutdown<A: Adapter>(cmd_rx: &Receiver<PeerCmd<A>>, shutdown: &AtomicBool) {
    loop {
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        match cmd_rx.recv() {
            Ok(PeerCmd::Shutdown) | Err(_) => return,
            Ok(PeerCmd::WithAdapter(f)) => drop(f),
        }
    }
}

fn update_snapshot(
    snapshot_slot: &SnapshotSlot,
    events: &EventSink,
    node: &NodeName,
    state: &WorkerState,
    failure_count: u64,
) {
    let (peer_state, connected_at) = match state {
        WorkerState::Connecting => (PeerState::Connecting, None),
        WorkerState::Up { connected_at } => (PeerState::Up, Some(*connected_at)),
        WorkerState::Reconnecting {
            attempt,
            next_try_at,
            last_error,
        } => (
            PeerState::Reconnecting {
                attempt: *attempt,
                next_try_at: *next_try_at,
                last_error: last_error.clone(),
            },
            None,
        ),
        WorkerState::Failed { since, last_error } => (
            PeerState::Failed {
                since: *since,
                last_error: last_error.clone(),
            },
            None,
        ),
        WorkerState::Shutdown => return,
    };
    snapshot_slot.set(PeerSnapshot {
        node: node.clone(),
        state: peer_state,
        connected_at,
        failure_count,
    });
    events.notify();
}

fn make_reconnect_state(
    config: &PoolConfig,
    attempt: u32,
    error: PeerFailure,
    now: Instant,
) -> WorkerState {
    let jitter = sample_jitter_rand(config.jitter_seed, attempt);
    match compute_next_state(&config.reconnect, attempt, error.clone(), now, jitter) {
        NextReconnect::Reconnecting {
            attempt: a,
            next_try_at,
            last_error,
        } => WorkerState::Reconnecting {
            attempt: a,
            next_try_at,
            last_error,
        },
        NextReconnect::Failed => WorkerState::Failed {
            since: now,
            last_error: error,
        },
    }
}

// ---------------------------------------------------------------------------
// Type aliases for the Arc-erased connector and probe types
// ---------------------------------------------------------------------------

type ConnectorFn<A> = Arc<dyn Fn(&NodeName) -> Result<A, ConnectError> + Send + Sync + 'static>;
type ProbeFn<A> = Arc<dyn Fn(&mut A) -> Result<(), ConnectError> + Send + Sync + 'static>;

// ---------------------------------------------------------------------------
// The Pool coordinator
// ---------------------------------------------------------------------------

/// A connection pool for [`Adapter`]s, keyed by `NodeName`.
///
/// Each peer runs on its own OS thread that blocks in `adapter.poll` and
/// wakes on I/O or an explicit `waker.wake()`. Use [`Pool::with_peer`] for
/// per-peer operations and [`Pool::fan_out`] for parallel fleet-wide
/// operations.
///
/// `Pool<A>: Send` when `A: Adapter + Send + 'static`.
pub struct Pool<A: Adapter + Send + 'static> {
    config: PoolConfig,
    connector: ConnectorFn<A>,
    liveness_probe: Option<ProbeFn<A>>,
    local_caller: LocalCaller,
    peer_order: Vec<NodeName>,
    peers: HashMap<NodeName, PeerHandle<A>>,
    shared_events: Arc<Mutex<SharedEvents>>,
    wake_tx: Sender<()>,
    wake_rx: Receiver<()>,
    /// Monotonic per-worker generation, stamped on each `PeerHandle` and on
    /// every event its worker emits.
    next_generation: u64,
}

impl<A: Adapter + Send + 'static> Pool<A> {
    /// Create a pool with the given config and connector closure.
    ///
    /// `local_caller` is the local identity used to construct per-peer
    /// [`crate::rpc::Rpc`] state machines on worker threads. Construct it via
    /// [`crate::rpc::LocalCaller::try_from_raw`].
    ///
    /// The connector is called on every (re)connect attempt for every peer.
    /// The pool treats any `Ok(adapter)` as immediately usable: if a freshly
    /// opened connection may not yet be serviced (handshake complete but the
    /// peer not yet answering), attach a check via
    /// [`Pool::with_liveness_probe`] and the pool will run it before
    /// declaring the peer `Up`.
    pub fn with_connector<F>(config: PoolConfig, local_caller: LocalCaller, connector: F) -> Self
    where
        F: Fn(&NodeName) -> Result<A, ConnectError> + Send + Sync + 'static,
    {
        let shared_events = Arc::new(Mutex::new(SharedEvents::new(config.max_pending_events)));
        let (wake_tx, wake_rx) = bounded::<()>(1);
        Self {
            config,
            connector: Arc::new(connector),
            liveness_probe: None,
            local_caller,
            peer_order: Vec::new(),
            peers: HashMap::new(),
            shared_events,
            wake_tx,
            wake_rx,
            next_generation: 0,
        }
    }

    /// Attach a liveness probe run on every freshly-connected adapter before
    /// the pool declares the peer `Up`.
    ///
    /// The probe answers "is this connection actually being serviced?" after
    /// the connector has established it. A probe that returns `Err` is treated
    /// as a connection failure and routed through the configured
    /// [`ReconnectPolicy`].
    ///
    /// # Scope
    ///
    /// A worker captures the probe that is set when the worker spawns, and
    /// reuses it for its initial connection and every reconnect. Attaching
    /// (or replacing) the probe affects only workers spawned afterwards: peers
    /// registered earlier keep the probe they were spawned with unless they are
    /// removed and re-added, or reach `Failed` and are re-armed via
    /// `add_peer` (which is a no-op for active peers). Attach the probe before
    /// adding peers to have it apply to every connection a peer makes.
    pub fn with_liveness_probe<P>(mut self, probe: P) -> Self
    where
        P: Fn(&mut A) -> Result<(), ConnectError> + Send + Sync + 'static,
    {
        self.liveness_probe = Some(Arc::new(probe));
        self
    }

    // -----------------------------------------------------------------------
    // Peer management
    // -----------------------------------------------------------------------

    /// Register a peer and spawn its worker thread.
    ///
    /// Idempotent for peers already in `Connecting`, `Up`, or `Reconnecting`
    /// state. Re-arms a peer that is in `Failed` state by stopping the old
    /// worker and spawning a new one.
    pub fn add_peer(&mut self, node: NodeName) {
        let reconnect = self.config.reconnect.clone();
        self.add_peer_with_policy(node, reconnect);
    }

    /// Register a peer with a per-peer reconnect policy override.
    ///
    /// Like [`Pool::add_peer`], this is idempotent for active peers and
    /// re-arms a peer in `Failed` state. The override applies to the new
    /// worker's initial connection and all subsequent reconnects, including
    /// replacement after a worker panic.
    pub fn add_peer_with_policy(&mut self, node: NodeName, reconnect: ReconnectPolicy) {
        self.process_pending_panics();
        if let Some(handle) = self.peers.get(&node) {
            match handle.snapshot.get().state {
                PeerState::Failed { .. } => {
                    // Re-arm: shut down old worker, spawn fresh.
                    self.stop_peer_worker(&node);
                }
                _ => {
                    // Already active; nothing to do.
                    return;
                }
            }
        }
        self.spawn_peer_worker(node, reconnect, WorkerStart::Connect);
    }

    /// Remove a peer from the pool.
    ///
    /// Signals the worker to stop and waits up to the worker shutdown grace
    /// period for it to join. Emits
    /// `PoolEvent::PeerDown { reason: Disconnect }` when the peer was `Up` at
    /// removal time. Idempotent.
    pub fn remove_peer(&mut self, node: &NodeName) {
        self.process_pending_panics();
        let was_up = self
            .peers
            .get(node)
            .map(|h| matches!(h.snapshot.get().state, PeerState::Up))
            .unwrap_or(false);
        self.stop_peer_worker(node);
        if was_up {
            self.push_event(PoolEvent::PeerDown {
                node: node.clone(),
                reason: PeerDownReason::Disconnect,
                at: Instant::now(),
            });
        }
        self.peer_order.retain(|n| n != node);
    }

    fn spawn_peer_worker(
        &mut self,
        node: NodeName,
        reconnect: ReconnectPolicy,
        start: WorkerStart,
    ) {
        self.spawn_peer_worker_with(node, reconnect, start, |name, f| {
            thread::Builder::new().name(name).spawn(f)
        });
    }

    fn spawn_peer_worker_with<S>(
        &mut self,
        node: NodeName,
        reconnect: ReconnectPolicy,
        start: WorkerStart,
        spawner: S,
    ) where
        S: FnOnce(String, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<JoinHandle<()>>,
    {
        let (cmd_tx, cmd_rx) = bounded::<PeerCmd<A>>(64);
        let waker = WakerSlot::new();
        let worker_waker = waker.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);

        let connector = Arc::clone(&self.connector);
        let liveness_probe = self.liveness_probe.clone();
        let local_caller = self.local_caller.clone();
        let events = EventSink {
            shared: Arc::clone(&self.shared_events),
            wake_tx: self.wake_tx.clone(),
        };
        let mut config = self.config.clone();
        config.reconnect = reconnect.clone();
        let node_for_thread = node.clone();
        self.next_generation += 1;
        let generation = self.next_generation;
        let (initial_state, initial_failure_count, initial_attempt) = match &start {
            WorkerStart::Connect => (PeerState::Connecting, 0, 1),
            WorkerStart::Reconnecting {
                attempt,
                next_try_at,
                last_error,
                failure_count,
            } => (
                PeerState::Reconnecting {
                    attempt: *attempt,
                    next_try_at: *next_try_at,
                    last_error: last_error.clone(),
                },
                *failure_count,
                *attempt,
            ),
        };
        let snapshot = SnapshotSlot::new(PeerSnapshot {
            node: node.clone(),
            state: initial_state,
            connected_at: None,
            failure_count: initial_failure_count,
        });
        let worker_snapshot = snapshot.clone();
        let start_for_thread = start;

        // Register the new generation before spawning so early events from the
        // worker are never dropped as stale.
        self.shared_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .register_generation(node.clone(), generation);

        let worker_body: Box<dyn FnOnce() + Send + 'static> = Box::new(move || {
            // `AssertUnwindSafe` is justified here: the captured state
            // (Arc'd connector/probe, LocalCaller, crossbeam Sender/Receiver,
            // PoolConfig, SnapshotSlot, EventSink) is logically safe to use
            // after a panic in another part of the closure -- each capture is
            // either a reference-counted handle or a plain-data config. A panic
            // inside the worker loop does not leave any of these in a
            // partially-mutated state that would be unsound to observe. The
            // mutable state (`failure_count`, `state`) is local to the closure
            // and is discarded when the closure exits.
            let start = start_for_thread;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (mut state, mut failure_count) = match start {
                    WorkerStart::Connect => (WorkerState::Connecting, 0),
                    WorkerStart::Reconnecting {
                        attempt,
                        next_try_at,
                        last_error,
                        failure_count,
                    } => (
                        WorkerState::Reconnecting {
                            attempt,
                            next_try_at,
                            last_error,
                        },
                        failure_count,
                    ),
                };

                loop {
                    if worker_shutdown.load(Ordering::Acquire) {
                        return;
                    }
                    match state {
                        WorkerState::Connecting => {
                            state = do_connect(
                                &node_for_thread,
                                &connector,
                                liveness_probe.as_deref(),
                                &local_caller,
                                &cmd_rx,
                                &worker_shutdown,
                                &events,
                                &worker_snapshot,
                                &worker_waker,
                                &config,
                                generation,
                                1,
                                false,
                                &mut failure_count,
                            );
                            // `do_connect` returned, so this generation's
                            // adapter is dropped: retire the published waker
                            // with it.
                            worker_waker.clear();
                        }

                        WorkerState::Up { .. } => {
                            // Should not be reached; poll_loop is entered from do_connect.
                            // If somehow reached, treat as terminal.
                            return;
                        }

                        WorkerState::Reconnecting {
                            attempt,
                            next_try_at,
                            ..
                        } => {
                            let mut sleep_dur =
                                next_try_at.saturating_duration_since(Instant::now());
                            while !sleep_dur.is_zero() {
                                if worker_shutdown.load(Ordering::Acquire) {
                                    return;
                                }
                                match cmd_rx.recv_timeout(sleep_dur) {
                                    Ok(PeerCmd::Shutdown)
                                    | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                                        return;
                                    }
                                    // A callback arriving during the wait must
                                    // not pull the retry ahead of its recorded
                                    // deadline; discard it and keep waiting.
                                    // Shutdown and channel disconnection stay
                                    // interruptible.
                                    Ok(PeerCmd::WithAdapter(f)) => drop(f),
                                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                                }
                                sleep_dur = next_try_at.saturating_duration_since(Instant::now());
                            }
                            if worker_shutdown.load(Ordering::Acquire) {
                                return;
                            }
                            state = do_connect(
                                &node_for_thread,
                                &connector,
                                liveness_probe.as_deref(),
                                &local_caller,
                                &cmd_rx,
                                &worker_shutdown,
                                &events,
                                &worker_snapshot,
                                &worker_waker,
                                &config,
                                generation,
                                attempt,
                                true,
                                &mut failure_count,
                            );
                            // `do_connect` returned, so this generation's
                            // adapter is dropped: retire the published waker
                            // with it.
                            worker_waker.clear();
                        }

                        WorkerState::Failed { .. } => {
                            drain_until_shutdown(&cmd_rx, &worker_shutdown);
                            return;
                        }
                        WorkerState::Shutdown => return,
                    }
                }
            }));

            // Always retire the published waker when the worker exits,
            // including when an unwind skipped the normal post-`do_connect`
            // clear.
            worker_waker.clear();

            if let Err(panic_payload) = result {
                // Extract a human-readable string from the panic payload.
                // Standard panic!("msg") gives &str or String; everything
                // else is represented as a fixed placeholder.
                let payload = panic_payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| {
                        panic_payload
                            .downcast_ref::<&str>()
                            .map(|s| (*s).to_owned())
                    })
                    .unwrap_or_else(|| "<non-string panic payload>".to_owned());

                events.emit_panic(PanicNotice {
                    generation,
                    node: node_for_thread,
                    payload,
                    at: Instant::now(),
                });
            }
        });

        let worker = spawner(format!("pool-{node}"), worker_body);
        let Ok(worker) = worker else {
            // The OS refused to start the worker thread (thread or fd
            // exhaustion). Record the peer as `Failed` with the typed source,
            // advance its failure count, and emit both `ReconnectFailed` and
            // `ReconnectGaveUp`; `add_peer` can re-arm it once resources allow.
            let now = Instant::now();
            let error = ConnectError::new(worker.unwrap_err());
            let failure_count = initial_failure_count.saturating_add(1);
            snapshot.set(PeerSnapshot {
                node: node.clone(),
                state: PeerState::Failed {
                    since: now,
                    last_error: PeerFailure::Connect(error.clone()),
                },
                connected_at: None,
                failure_count,
            });
            if !self.peer_order.contains(&node) {
                self.peer_order.push(node.clone());
            }
            self.peers.insert(
                node.clone(),
                PeerHandle {
                    cmd_tx,
                    worker: None,
                    waker,
                    shutdown,
                    reconnect,
                    snapshot,
                    generation,
                },
            );
            self.push_event(PoolEvent::ReconnectFailed {
                node: node.clone(),
                attempt: initial_attempt,
                error,
                at: now,
            });
            self.push_event(PoolEvent::ReconnectGaveUp {
                node,
                attempts: initial_attempt,
                at: now,
            });
            return;
        };

        if !self.peer_order.contains(&node) {
            self.peer_order.push(node.clone());
        }

        self.peers.insert(
            node,
            PeerHandle {
                cmd_tx,
                worker: Some(worker),
                waker,
                shutdown,
                reconnect,
                snapshot,
                generation,
            },
        );
    }

    fn stop_peer_worker(&mut self, node: &NodeName) {
        self.shared_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retire_generation(node);
        if let Some(handle) = self.peers.remove(node) {
            let PeerHandle {
                cmd_tx,
                worker,
                waker,
                shutdown,
                ..
            } = handle;
            // Signal the shared stop flag and disconnect `cmd_tx` BEFORE
            // waking and joining: even if `cmd_tx` is full (so `try_send`
            // drops `Shutdown`), the worker observes `shutdown` and channel
            // disconnect immediately on wake instead of waiting out
            // `WORKER_SHUTDOWN_TIMEOUT`.
            shutdown.store(true, Ordering::Release);
            let _ = cmd_tx.try_send(PeerCmd::Shutdown);
            drop(cmd_tx);
            waker.wake();
            if let Some(worker) = worker {
                let deadline = Instant::now() + WORKER_SHUTDOWN_TIMEOUT;
                let _ = join_worker_until(worker, deadline);
            }
        }
    }

    // -----------------------------------------------------------------------
    // with_peer
    // -----------------------------------------------------------------------

    /// Run `f` on the named peer's adapter and `Rpc` on the worker thread.
    ///
    /// Blocks the caller until the worker executes `f` and returns the result.
    ///
    /// Returns `Err(PoolError::NoSuchPeer)` if the peer is not registered,
    /// `Err(PoolError::PeerUnavailable)` if it is registered but not
    /// currently `Up`, and `Err(PoolError::PeerExited)` if the worker exited
    /// between the snapshot and dispatch.
    pub fn with_peer<F, R>(&mut self, node: &NodeName, f: F) -> Result<R, PoolError>
    where
        F: FnOnce(&mut A, &mut Rpc) -> R + Send + 'static,
        R: Send + 'static,
    {
        // Process any pending worker panics so our peer table is fresh.
        self.process_pending_panics();

        let handle = self
            .peers
            .get_mut(node)
            .ok_or_else(|| PoolError::NoSuchPeer { node: node.clone() })?;

        let state = handle.snapshot.get().state;
        if !matches!(state, PeerState::Up) {
            return Err(PoolError::PeerUnavailable {
                node: node.clone(),
                state,
            });
        }

        let (reply_tx, reply_rx) = bounded::<R>(1);
        let cmd = PeerCmd::WithAdapter(Box::new(move |a, rpc| {
            let r = f(a, rpc);
            let _ = reply_tx.send(r);
        }));
        handle
            .cmd_tx
            .send(cmd)
            .map_err(|_| PoolError::PeerExited { node: node.clone() })?;
        handle.wake();

        // Wait for the reply, processing pending panics between bounded waits.
        // A worker that dies without dequeuing the command keeps the queued
        // closure -- and with it this reply's sender -- alive in the channel
        // buffer for as long as the coordinator side holds `cmd_tx`. Only the
        // Panicked teardown (which retires the handle) releases it, so a plain
        // blocking `recv` here would wait forever; `process_pending_panics`
        // performs that teardown while we wait.
        loop {
            match reply_rx.recv_timeout(WORKER_POLL_TIMEOUT) {
                Ok(r) => return Ok(r),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(PoolError::PeerExited { node: node.clone() });
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.process_pending_panics();
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // fan_out
    // -----------------------------------------------------------------------

    /// Run `op` against every peer currently in `Up` state.
    ///
    /// Takes a snapshot of `Up` peers at call time (lexicographic order).
    /// Dispatches the closure to each peer's worker thread in parallel.
    /// Collects results with `per_peer_timeout` as the per-peer budget: an
    /// operation counts as completed only if its closure returned before the
    /// deadline, and a result that lands later is reported as
    /// [`FanOutError::Timeout`]. A worker that cannot accept the dispatched
    /// operation within the call's budget is reported the same way.
    ///
    /// The closure receives `(&NodeName, &mut A, &mut Rpc)`. The node name is
    /// included so callers can look up per-peer state inside the closure
    /// without a separate capture map.
    ///
    /// Pool-level errors (timeout, peer gone mid-dispatch) land in
    /// `failures` as [`FanOutError`] values. Closure results land in
    /// `successes`. Non-Up peers land in `skipped`.
    ///
    /// When [`PoolConfig::fan_out_wait_connecting`] is `true`, a peer that is
    /// `Connecting` at snapshot time shares the call's `per_peer_timeout`
    /// budget between reaching `Up` and running `op`. Peers that remain
    /// unavailable at the deadline are reported in `skipped`.
    pub fn fan_out<F, R>(
        &mut self,
        op: F,
        per_peer_timeout: Duration,
    ) -> FanOutResult<R, FanOutError>
    where
        F: Fn(&NodeName, &mut A, &mut Rpc) -> R + Send + Sync + Clone + 'static,
        R: Send + 'static,
    {
        self.process_pending_panics();
        let deadline = deadline_after(per_peer_timeout);
        let wait_connecting = self.config.fan_out_wait_connecting;

        let mut sorted: Vec<NodeName> = self.peer_order.clone();
        sorted.sort();

        let mut up_peers: Vec<NodeName> = Vec::new();
        let mut connecting_peers: Vec<NodeName> = Vec::new();
        let mut skipped: Vec<(NodeName, SkipReason)> = Vec::new();

        for node in sorted {
            let Some(handle) = self.peers.get(&node) else {
                continue;
            };
            let snapshot = handle.snapshot.get();
            if matches!(snapshot.state, PeerState::Up) {
                up_peers.push(node);
            } else if wait_connecting && matches!(snapshot.state, PeerState::Connecting) {
                connecting_peers.push(node);
            } else {
                skipped.push((node, skip_reason(&snapshot)));
            }
        }

        // Dispatch to each Up peer's worker.
        let mut reply_rxs: Vec<(NodeName, FanOutReplyRx<R>)> = Vec::with_capacity(up_peers.len());
        let mut failures: Vec<(NodeName, FanOutError)> = Vec::new();

        for node in up_peers {
            self.dispatch_fan_out_peer(node, &op, deadline, &mut reply_rxs, &mut failures);
        }

        // Wait on `wake_rx` for any `Connecting` peers until their shared
        // snapshot transitions or the call's deadline expires.
        while !connecting_peers.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = self.wake_rx.recv_timeout(remaining);
            self.process_pending_panics();

            let mut still_connecting = Vec::new();
            for node in connecting_peers {
                let snapshot = self.peers.get(&node).map(|handle| handle.snapshot.get());
                match snapshot {
                    Some(ref snap) if matches!(snap.state, PeerState::Up) => {
                        if Instant::now() <= deadline {
                            self.dispatch_fan_out_peer(
                                node,
                                &op,
                                deadline,
                                &mut reply_rxs,
                                &mut failures,
                            );
                        } else {
                            failures.push((node, FanOutError::Timeout));
                        }
                    }
                    Some(ref snap) if matches!(snap.state, PeerState::Connecting) => {
                        still_connecting.push(node);
                    }
                    Some(ref snap) => {
                        skipped.push((node, skip_reason(snap)));
                    }
                    None => skipped.push((node, SkipReason::Removed)),
                }
            }
            connecting_peers = still_connecting;
        }

        // Anything still connecting when the deadline expires never received
        // `op`. Re-read its current snapshot so a transition racing the final
        // timeout is reported with the most accurate available reason (if a
        // worker flipped to `Up` after the deadline, report `Connecting`
        // because it was not `Up` in time for dispatch).
        for node in connecting_peers {
            let reason = self
                .peers
                .get(&node)
                .map(|handle| {
                    let snap = handle.snapshot.get();
                    if matches!(snap.state, PeerState::Up) {
                        SkipReason::Connecting
                    } else {
                        skip_reason(&snap)
                    }
                })
                .unwrap_or(SkipReason::Removed);
            skipped.push((node, reason));
        }

        // Collect results respecting per_peer_timeout. A queued reply whose
        // closure completed after the deadline is a timeout: the timestamp
        // travels with the result because the receive order cannot tell a
        // late completion from an on-time one once the deadline has passed.
        let mut successes: Vec<(NodeName, R)> = Vec::with_capacity(reply_rxs.len());

        for (node, rx) in reply_rxs {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining) {
                Ok(Some((completed_at, r))) if completed_at <= deadline => {
                    successes.push((node, r));
                }
                Ok(Some(_)) | Ok(None) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    failures.push((node, FanOutError::Timeout));
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    failures.push((node, FanOutError::PeerGone));
                }
            }
        }

        successes.sort_by(|(left, _), (right, _)| left.cmp(right));
        failures.sort_by(|(left, _), (right, _)| left.cmp(right));
        skipped.sort_by(|(left, _), (right, _)| left.cmp(right));

        FanOutResult {
            successes,
            failures,
            skipped,
        }
    }

    fn dispatch_fan_out_peer<F, R>(
        &mut self,
        node: NodeName,
        op: &F,
        deadline: Instant,
        reply_rxs: &mut Vec<(NodeName, FanOutReplyRx<R>)>,
        failures: &mut Vec<(NodeName, FanOutError)>,
    ) where
        F: Fn(&NodeName, &mut A, &mut Rpc) -> R + Send + Sync + Clone + 'static,
        R: Send + 'static,
    {
        if Instant::now() > deadline {
            failures.push((node, FanOutError::Timeout));
            return;
        }
        let Some(handle) = self.peers.get_mut(&node) else {
            failures.push((node, FanOutError::PeerGone));
            return;
        };

        let (reply_tx, reply_rx) = bounded::<Option<(Instant, R)>>(1);
        let op = op.clone();
        let closure_node = node.clone();
        let cmd = PeerCmd::WithAdapter(Box::new(move |adapter: &mut A, rpc: &mut Rpc| {
            if Instant::now() > deadline {
                // The call's deadline elapsed while queued in the worker's
                // channel; skip running `op` and report timeout rather than
                // dropping `reply_tx` (which would look like `PeerGone`).
                let _ = reply_tx.send(None);
                return;
            }
            let result = op(&closure_node, adapter, rpc);
            // Stamp the completion time so the collector can hold results to
            // the call's budget even when the reply lands already queued.
            let _ = reply_tx.send(Some((Instant::now(), result)));
        }));

        // A worker stuck in a callback or connector cannot drain its command
        // channel; a blocking send here would park the coordinator past the
        // call's budget. Map `Full` to `Timeout` and `Disconnected` to
        // `PeerGone`.
        match handle.cmd_tx.try_send(cmd) {
            Ok(()) => {}
            Err(crossbeam_channel::TrySendError::Full(_)) => {
                failures.push((node, FanOutError::Timeout));
                return;
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                failures.push((node, FanOutError::PeerGone));
                return;
            }
        }
        handle.wake();
        reply_rxs.push((node, reply_rx));
    }

    // -----------------------------------------------------------------------
    // poll_events
    // -----------------------------------------------------------------------

    /// Drain lifecycle events from all worker threads.
    ///
    /// Blocks up to `timeout` for the first event if none is queued, then
    /// drains the rest non-blocking. Returns the buffered [`PoolEvent`]s.
    /// Pass `Duration::ZERO` for a pure non-blocking drain.
    pub fn poll_events(&mut self, timeout: Duration) -> Vec<PoolEvent> {
        self.process_pending_panics();
        let events = self.drain_events();
        if !events.is_empty() || timeout.is_zero() {
            return events;
        }
        let deadline = deadline_after(timeout);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.process_pending_panics();
                return self.drain_events();
            }
            match self.wake_rx.recv_timeout(remaining) {
                Ok(()) => {
                    self.process_pending_panics();
                    let events = self.drain_events();
                    if !events.is_empty() {
                        return events;
                    }
                }
                Err(_) => {
                    self.process_pending_panics();
                    return self.drain_events();
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // shutdown
    // -----------------------------------------------------------------------

    /// Explicit teardown. Signals all worker threads and joins them.
    ///
    /// Each worker is joined only up to the 10-second grace deadline
    /// (`WORKER_SHUTDOWN_TIMEOUT`): a worker still running past it -- wedged
    /// in a callback, or a panicked worker still finishing its notice --
    /// is detached and reported in [`ShutdownResult::abandoned`] instead of
    /// joined. A caught worker-loop panic publishes a `PeerDown { Panicked }`
    /// notice and the thread then exits normally, so it joins whenever it
    /// exits inside the deadline. A thread that finishes by unwinding (a
    /// panic that escaped the catch) is listed in [`ShutdownResult::panicked`].
    ///
    /// Also runs in `Drop`.
    pub fn shutdown(mut self) -> ShutdownResult {
        self.do_shutdown()
    }

    fn do_shutdown(&mut self) -> ShutdownResult {
        // Process pending panics first so PeerDown reflects live state.
        self.process_pending_panics();

        let nodes: Vec<NodeName> = std::mem::take(&mut self.peer_order);
        let mut workers = Vec::new();

        for node in &nodes {
            self.shared_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retire_generation(node);
            if let Some(handle) = self.peers.remove(node) {
                let PeerHandle {
                    cmd_tx,
                    worker,
                    waker,
                    shutdown,
                    snapshot,
                    ..
                } = handle;
                // Emit PeerDown for Up peers.
                if matches!(snapshot.get().state, PeerState::Up) {
                    self.push_event(PoolEvent::PeerDown {
                        node: node.clone(),
                        reason: PeerDownReason::Disconnect,
                        at: Instant::now(),
                    });
                }
                // Signal the shared stop flag and disconnect `cmd_tx` before
                // waking so a worker with a full command channel still exits
                // promptly without wedging shutdown.
                shutdown.store(true, Ordering::Release);
                let _ = cmd_tx.try_send(PeerCmd::Shutdown);
                drop(cmd_tx);
                waker.wake();
                if let Some(worker) = worker {
                    workers.push((node.clone(), worker));
                }
            }
        }

        // Signal every worker before waiting for any one of them. A single
        // stuck worker therefore cannot delay delivery of the shutdown signal
        // to its siblings. `join_worker_until` only calls the unbounded
        // `JoinHandle::join` after `is_finished()` reports completion.
        let deadline = Instant::now() + WORKER_SHUTDOWN_TIMEOUT;
        let mut joined = Vec::new();
        let mut panicked = Vec::new();
        let mut abandoned = Vec::new();
        for (node, worker) in workers {
            match join_worker_until(worker, deadline) {
                WorkerJoin::Joined => joined.push(node),
                WorkerJoin::Panicked => panicked.push(node),
                WorkerJoin::TimedOut => abandoned.push(node),
            }
        }

        ShutdownResult {
            joined,
            panicked,
            abandoned,
        }
    }

    // -----------------------------------------------------------------------
    // Observability
    // -----------------------------------------------------------------------

    /// Snapshot of every known peer's current state.
    pub fn peers(&mut self) -> Vec<PeerSnapshot> {
        self.process_pending_panics();
        self.peer_order
            .iter()
            .filter_map(|n| self.peers.get(n).map(|h| h.snapshot.get()))
            .collect()
    }

    /// Count of peers currently in the `Up` state.
    pub fn healthy_count(&mut self) -> usize {
        self.process_pending_panics();
        self.peers
            .values()
            .filter(|h| matches!(h.snapshot.get().state, PeerState::Up))
            .count()
    }

    /// Total number of peers registered.
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn process_pending_panics(&mut self) {
        let panics = self
            .shared_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take_panics();
        for notice in panics {
            self.handle_worker_panic(notice);
        }
    }

    fn handle_worker_panic(&mut self, notice: PanicNotice) {
        let PanicNotice {
            generation,
            node,
            payload,
            at,
        } = notice;
        if !self.event_generation_is_current(&node, generation) {
            return;
        }
        // Emit PeerDown with the typed Panicked reason.
        self.push_event(PoolEvent::PeerDown {
            node: node.clone(),
            reason: PeerDownReason::Panicked(payload.clone()),
            at,
        });
        // The worker body caught the panic and published this notice before
        // returning, so the thread may still be finishing while the notice
        // is processed here. Remove the dead generation's handle and compute
        // the policy transition on the coordinator, carrying both the failure
        // count and the active reconnect attempt.
        let Some(handle) = self.peers.remove(&node) else {
            return;
        };
        let prev_snapshot = handle.snapshot.get();
        let failure_count = prev_snapshot.failure_count.saturating_add(1);
        let active_attempt = match prev_snapshot.state {
            PeerState::Reconnecting { attempt, .. } => attempt,
            _ => 1,
        };
        let reconnect = handle.reconnect;
        drop(handle.cmd_tx);
        if let Some(worker) = handle.worker {
            // The panic was caught inside the worker body, so the thread
            // exits normally and `join` returns `Ok`; wait only to retire it.
            let _ = worker.join();
        }
        if !self.peer_order.contains(&node) {
            self.shared_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retire_generation(&node);
            return;
        }

        let mut peer_config = self.config.clone();
        peer_config.reconnect = reconnect.clone();
        let next_state = make_reconnect_state(
            &peer_config,
            active_attempt,
            PeerFailure::Down(PeerDownReason::Panicked(payload)),
            at,
        );

        match next_state {
            WorkerState::Reconnecting {
                attempt,
                next_try_at,
                last_error,
            } => {
                self.spawn_peer_worker(
                    node,
                    reconnect,
                    WorkerStart::Reconnecting {
                        attempt,
                        next_try_at,
                        last_error,
                        failure_count,
                    },
                );
            }
            WorkerState::Failed { since, last_error } => {
                // Policy exhausted (or `ReconnectPolicy::None`): record
                // `Failed` directly without spawning a thread, and emit
                // `ReconnectGaveUp`.
                let (cmd_tx, _cmd_rx) = bounded::<PeerCmd<A>>(1);
                self.next_generation += 1;
                let generation = self.next_generation;
                self.shared_events
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .register_generation(node.clone(), generation);
                let snapshot = SnapshotSlot::new(PeerSnapshot {
                    node: node.clone(),
                    state: PeerState::Failed { since, last_error },
                    connected_at: None,
                    failure_count,
                });
                self.peers.insert(
                    node.clone(),
                    PeerHandle {
                        cmd_tx,
                        worker: None,
                        waker: WakerSlot::new(),
                        shutdown: Arc::new(AtomicBool::new(false)),
                        reconnect,
                        snapshot,
                        generation,
                    },
                );
                self.push_event(PoolEvent::ReconnectGaveUp {
                    node,
                    attempts: active_attempt,
                    at: since,
                });
            }
            WorkerState::Connecting | WorkerState::Up { .. } | WorkerState::Shutdown => {
                unreachable!("make_reconnect_state returns only Reconnecting or Failed")
            }
        }
    }

    /// Whether `generation` still identifies the handle registered under
    /// `node`.
    fn event_generation_is_current(&self, node: &NodeName, generation: u64) -> bool {
        self.peers.get(node).map(|h| h.generation) == Some(generation)
    }

    fn push_event(&mut self, event: PoolEvent) {
        self.shared_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_event(event);
    }

    fn drain_events(&mut self) -> Vec<PoolEvent> {
        self.shared_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain_events()
    }
}

impl<A: Adapter + Send + 'static> Drop for Pool<A> {
    fn drop(&mut self) {
        if !self.peers.is_empty() {
            self.do_shutdown();
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn skip_reason(snapshot: &PeerSnapshot) -> SkipReason {
    match &snapshot.state {
        PeerState::Connecting => SkipReason::Connecting,
        PeerState::Reconnecting {
            attempt,
            next_try_at,
            ..
        } => SkipReason::Reconnecting {
            attempt: *attempt,
            next_try_at: *next_try_at,
        },
        PeerState::Failed { since, .. } => SkipReason::Failed { since: *since },
        PeerState::Up => unreachable!("Up peers are not skipped"),
    }
}

/// `Instant::now() + timeout`, saturating at a far horizon instead of
/// panicking when a caller-supplied budget overflows `Instant`.
///
/// A caller passing an effectively-unbounded `Duration` wants "no deadline",
/// not a coordinator panic; cap at the same ~10-year horizon the blocking
/// adapter's `deadline_after` uses.
fn deadline_after(timeout: Duration) -> Instant {
    const FAR_HORIZON: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 10);
    Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + FAR_HORIZON)
}

enum NextReconnect {
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        last_error: PeerFailure,
    },
    Failed,
}

fn compute_next_state(
    policy: &ReconnectPolicy,
    current_attempt: u32,
    last_error: PeerFailure,
    now: Instant,
    jitter_sample: f32,
) -> NextReconnect {
    match policy {
        ReconnectPolicy::None => NextReconnect::Failed,

        ReconnectPolicy::FixedDelay {
            delay,
            max_attempts,
        } => {
            if let Some(max) = max_attempts
                && current_attempt >= *max
            {
                return NextReconnect::Failed;
            }
            NextReconnect::Reconnecting {
                attempt: current_attempt.saturating_add(1),
                next_try_at: now + *delay,
                last_error,
            }
        }

        ReconnectPolicy::ExponentialBackoff {
            initial,
            max,
            multiplier,
            jitter_fraction,
            max_attempts,
        } => {
            if let Some(m) = max_attempts
                && current_attempt >= *m
            {
                return NextReconnect::Failed;
            }
            // Saturate rather than wrap: an exponent past `i32::MAX` must keep
            // growing (then hit `max`), not flip sign and shrink the delay.
            let n = i32::try_from(current_attempt.saturating_sub(1)).unwrap_or(i32::MAX);
            let base_nanos = initial.as_nanos() as f64 * (*multiplier as f64).powi(n);
            let max_nanos = max.as_nanos() as f64;
            let capped = base_nanos.min(max_nanos);
            let jitter = if *jitter_fraction == 0.0 {
                0.0
            } else {
                *jitter_fraction as f64 * capped * (jitter_sample as f64 * 2.0 - 1.0)
            };
            let final_nanos = (capped + jitter).max(0.0) as u64;
            NextReconnect::Reconnecting {
                attempt: current_attempt.saturating_add(1),
                next_try_at: now + Duration::from_nanos(final_nanos),
                last_error,
            }
        }
    }
}

/// Uniform sample in `[0, 1)` for the reconnect delay.
///
/// Without a seed each call draws from the OS-seeded thread RNG. With a seed
/// the sample is a pure function of `(seed, attempt)`: a reproducible
/// sequence over a peer's attempts that does not depend on how worker
/// threads interleave. (A single shared generator would reorder under
/// thread scheduling and defeat the seed's purpose.)
fn sample_jitter_rand(seed: Option<u64>, attempt: u32) -> f32 {
    match seed {
        Some(s) => {
            let mut rng = rand::rngs::SmallRng::seed_from_u64(s.wrapping_add(u64::from(attempt)));
            rng.random()
        }
        None => rand::rng().random(),
    }
}

/// How a bounded worker join ended.
#[derive(Debug, PartialEq, Eq)]
enum WorkerJoin {
    /// The worker finished and joined without panicking.
    Joined,
    /// The worker finished but its thread had panicked.
    Panicked,
    /// The deadline passed first; the worker is detached.
    TimedOut,
}

fn join_worker_until(worker: JoinHandle<()>, deadline: Instant) -> WorkerJoin {
    while !worker.is_finished() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return WorkerJoin::TimedOut;
        }
        thread::sleep(remaining.min(Duration::from_millis(1)));
    }
    match worker.join() {
        Ok(()) => WorkerJoin::Joined,
        Err(_) => WorkerJoin::Panicked,
    }
}

fn map_nodedown_reason(reason: NodeDownReason) -> PeerDownReason {
    match reason {
        NodeDownReason::NetTickTimeout => PeerDownReason::PeerNotResponding,
        NodeDownReason::ConnectionClosed => PeerDownReason::Closed,
        NodeDownReason::SendNetTickFailed { source } => {
            PeerDownReason::SendNetTickFailed { source }
        }
    }
}

fn map_adapter_error<E: std::error::Error + Send + Sync + 'static>(error: E) -> PeerDownReason {
    PeerDownReason::AdapterError {
        source: Arc::new(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct RecordingWaker {
        generation: u8,
        wakes: Arc<Mutex<Vec<u8>>>,
    }

    impl AdapterWaker for RecordingWaker {
        fn wake(&self) {
            self.wakes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(self.generation);
        }
    }

    #[derive(Debug)]
    struct TestError(&'static str);

    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for TestError {}

    /// Every `NodeDownReason` maps to its own distinct `PeerDownReason`; the
    /// mapping is 1:1 so the OTP `nodedown_reason` identity survives the pool
    /// boundary.
    #[test]
    fn nodedown_reason_maps_one_to_one() {
        assert!(matches!(
            map_nodedown_reason(NodeDownReason::NetTickTimeout),
            PeerDownReason::PeerNotResponding
        ));
        assert!(matches!(
            map_nodedown_reason(NodeDownReason::ConnectionClosed),
            PeerDownReason::Closed
        ));
        assert!(matches!(
            map_nodedown_reason(NodeDownReason::send_net_tick_failed_for_test("test")),
            PeerDownReason::SendNetTickFailed { .. }
        ));
    }

    #[test]
    fn adapter_error_messages_do_not_override_typed_classification() {
        for message in [
            "peer not responding",
            "PeerNotResponding",
            "peer closed",
            "connection is already closed",
            "failed to close temp file",
        ] {
            let reason = map_adapter_error(TestError(message));
            let PeerDownReason::AdapterError { source } = reason else {
                panic!("generic adapter error was classified from its message: {message}");
            };
            assert_eq!(source.to_string(), message);
            assert!(source.downcast_ref::<TestError>().is_some());
        }
    }

    #[test]
    fn waker_slot_replaces_stale_connection_generation() {
        let wakes = Arc::new(Mutex::new(Vec::new()));
        let slot = WakerSlot::new();
        slot.replace(RecordingWaker {
            generation: 1,
            wakes: Arc::clone(&wakes),
        });
        slot.wake();
        slot.replace(RecordingWaker {
            generation: 2,
            wakes: Arc::clone(&wakes),
        });
        slot.wake();

        assert_eq!(
            *wakes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![1, 2],
            "a reconnect must replace the old adapter generation's waker"
        );
    }

    #[test]
    fn waker_slot_clear_retires_the_published_waker() {
        let wakes = Arc::new(Mutex::new(Vec::new()));
        let slot = WakerSlot::new();
        slot.replace(RecordingWaker {
            generation: 1,
            wakes: Arc::clone(&wakes),
        });
        slot.clear();
        slot.wake();

        assert!(
            wakes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty(),
            "a cleared slot must not keep waking the retired adapter's waker"
        );
    }

    #[test]
    fn deadline_after_saturates_instead_of_panicking() {
        let now = Instant::now();
        let far = deadline_after(Duration::MAX);
        assert!(
            far > now + Duration::from_secs(3600),
            "an unrepresentable budget must saturate at a far horizon, not panic"
        );
    }

    #[test]
    fn zero_capacity_event_queue_holds_nothing_and_counts_real_discards() {
        let node = NodeName::parse("zero@127.0.0.1").expect("valid node name");
        let local = LocalCaller::try_from_raw(node.clone(), 1).expect("valid local caller");
        let config = PoolConfig {
            max_pending_events: 0,
            ..PoolConfig::default()
        };
        let mut pool: Pool<UnitTestAdapter> = Pool::with_connector(config, local, |_| {
            Err(ConnectError::message("unused connector"))
        });

        pool.push_event(PoolEvent::PeerUp {
            node: node.clone(),
            at: Instant::now(),
        });
        pool.push_event(PoolEvent::PeerDown {
            node: node.clone(),
            reason: PeerDownReason::Closed,
            at: Instant::now(),
        });

        // Zero capacity retains nothing: both publications are real discards
        // and no phantom event surfaces.
        let events = pool.drain_events();
        assert_eq!(events.len(), 1, "zero capacity must retain no events");
        assert!(
            matches!(&events[0], PoolEvent::EventsDropped { dropped: 2, .. }),
            "the drop marker must count exactly the discards; got {:?}",
            events[0]
        );
    }

    /// A `Pool` with one manually inserted handle at a known generation, so
    /// stale-event handling can be driven without spawning real workers.
    ///
    /// A local adapter type is required because a lib unit test cannot
    /// round-trip its own crate through the `dreamvm-test-support` mock.
    /// The connector always fails and no poll loop runs, so no instance is
    /// ever constructed.
    fn pool_with_manual_peer(
        policy: ReconnectPolicy,
    ) -> (
        Pool<UnitTestAdapter>,
        NodeName,
        Receiver<PeerCmd<UnitTestAdapter>>,
    ) {
        let node = NodeName::parse("gen@127.0.0.1").expect("valid node name");
        let local = LocalCaller::try_from_raw(node.clone(), 1).expect("valid local caller");
        let mut pool: Pool<UnitTestAdapter> =
            Pool::with_connector(PoolConfig::default(), local, |_| {
                Err(ConnectError::message("unused connector"))
            });
        let (cmd_tx, cmd_rx) = bounded::<PeerCmd<UnitTestAdapter>>(1);
        pool.shared_events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .register_generation(node.clone(), 7);
        pool.peers.insert(
            node.clone(),
            PeerHandle {
                cmd_tx,
                worker: None,
                waker: WakerSlot::new(),
                shutdown: Arc::new(AtomicBool::new(false)),
                reconnect: policy,
                snapshot: SnapshotSlot::new(PeerSnapshot {
                    node: node.clone(),
                    state: PeerState::Connecting,
                    connected_at: None,
                    failure_count: 0,
                }),
                generation: 7,
            },
        );
        pool.peer_order.push(node.clone());
        (pool, node, cmd_rx)
    }

    /// Minimal [`Adapter`] for the manual-handle tests; never constructed.
    enum UnitTestAdapter {}

    #[derive(Debug)]
    struct UnitTestError;

    impl std::fmt::Display for UnitTestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unit test adapter error")
        }
    }

    impl std::error::Error for UnitTestError {}

    impl Adapter for UnitTestAdapter {
        type Error = UnitTestError;
        type Waker = RecordingWaker;

        fn send(&mut self, _msg: crate::DistMessage) -> Result<(), Self::Error> {
            Err(UnitTestError)
        }

        fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
            Err(UnitTestError)
        }

        fn waker(&self) -> Self::Waker {
            unreachable!("UnitTestAdapter is never constructed")
        }

        fn negotiated_flags(&self) -> crate::DFlags {
            crate::DFlags::default()
        }
    }

    #[test]
    fn stale_generation_snapshot_does_not_update_the_current_handle() {
        let (pool, node, _cmd_rx) = pool_with_manual_peer(ReconnectPolicy::None);
        let current_slot = pool.peers[&node].snapshot.clone();
        let stale_slot = SnapshotSlot::new(PeerSnapshot {
            node: node.clone(),
            state: PeerState::Connecting,
            connected_at: None,
            failure_count: 0,
        });

        current_slot.set(PeerSnapshot {
            node: node.clone(),
            state: PeerState::Up,
            connected_at: Some(Instant::now()),
            failure_count: 0,
        });
        assert!(
            matches!(pool.peers[&node].snapshot.get().state, PeerState::Up),
            "a current-generation snapshot must be applied"
        );

        stale_slot.set(PeerSnapshot {
            node: node.clone(),
            state: PeerState::Failed {
                since: Instant::now(),
                last_error: PeerFailure::Connect(ConnectError::message("stale")),
            },
            connected_at: None,
            failure_count: 9,
        });
        assert!(
            matches!(pool.peers[&node].snapshot.get().state, PeerState::Up),
            "a snapshot written to a detached old worker's slot must not update the current handle"
        );
    }

    #[test]
    fn stale_generation_events_are_not_published() {
        let (mut pool, node, _cmd_rx) = pool_with_manual_peer(ReconnectPolicy::None);
        let sink = EventSink {
            shared: Arc::clone(&pool.shared_events),
            wake_tx: pool.wake_tx.clone(),
        };

        sink.emit(
            &node,
            8,
            PoolEvent::PeerUp {
                node: node.clone(),
                at: Instant::now(),
            },
        );
        assert!(
            pool.drain_events().is_empty(),
            "stale-generation lifecycle events must not reach the caller"
        );

        sink.emit(
            &node,
            7,
            PoolEvent::PeerUp {
                node: node.clone(),
                at: Instant::now(),
            },
        );
        assert_eq!(pool.drain_events().len(), 1);
    }

    #[test]
    fn stale_generation_panic_does_not_retire_the_current_worker() {
        let (mut pool, node, _cmd_rx) = pool_with_manual_peer(ReconnectPolicy::None);
        let sink = EventSink {
            shared: Arc::clone(&pool.shared_events),
            wake_tx: pool.wake_tx.clone(),
        };

        sink.emit_panic(PanicNotice {
            generation: 8,
            node: node.clone(),
            payload: "stale worker".to_owned(),
            at: Instant::now(),
        });
        pool.process_pending_panics();
        assert!(
            pool.peers.contains_key(&node),
            "a panic notice from a superseded generation must not remove the current handle"
        );
        assert!(
            !pool
                .drain_events()
                .iter()
                .any(|event| matches!(event, PoolEvent::PeerDown { .. })),
            "stale panic must not be published as a peer down"
        );
    }

    #[test]
    fn worker_event_ring_caps_memory_without_draining() {
        let node = NodeName::parse("ring@127.0.0.1").expect("valid node name");
        let local = LocalCaller::try_from_raw(node.clone(), 1).expect("valid local caller");
        let config = PoolConfig {
            max_pending_events: 4,
            ..PoolConfig::default()
        };
        let mut pool: Pool<UnitTestAdapter> = Pool::with_connector(config, local, |_| {
            Err(ConnectError::message("unused connector"))
        });
        pool.shared_events
            .lock()
            .unwrap()
            .register_generation(node.clone(), 1);
        let sink = EventSink {
            shared: Arc::clone(&pool.shared_events),
            wake_tx: pool.wake_tx.clone(),
        };

        for attempt in 1..=100u32 {
            sink.emit(
                &node,
                1,
                PoolEvent::ReconnectAttempt {
                    node: node.clone(),
                    attempt,
                    at: Instant::now(),
                },
            );
        }

        {
            let guard = pool.shared_events.lock().unwrap();
            assert_eq!(guard.pending_events.len(), 4);
            assert_eq!(guard.events_dropped_since_drain, 96);
        }

        let events = pool.poll_events(Duration::ZERO);
        assert_eq!(events.len(), 5);
        assert!(matches!(
            events[0],
            PoolEvent::EventsDropped { dropped: 96, .. }
        ));
        let attempts: Vec<u32> = events[1..]
            .iter()
            .map(|e| match e {
                PoolEvent::ReconnectAttempt { attempt, .. } => *attempt,
                other => panic!("unexpected event: {other:?}"),
            })
            .collect();
        assert_eq!(attempts, vec![97, 98, 99, 100]);
    }

    #[test]
    fn spawn_failure_marks_peer_failed_increments_failure_count_and_emits_gave_up() {
        let node = NodeName::parse("spawn-fail@127.0.0.1").expect("valid node name");
        let local = LocalCaller::try_from_raw(node.clone(), 1).expect("valid local caller");
        let mut pool: Pool<UnitTestAdapter> =
            Pool::with_connector(PoolConfig::default(), local, |_| {
                Err(ConnectError::message("unused connector"))
            });

        pool.spawn_peer_worker_with(
            node.clone(),
            ReconnectPolicy::FixedDelay {
                delay: Duration::from_secs(1),
                max_attempts: Some(3),
            },
            WorkerStart::Connect,
            |_name, _body| Err(std::io::Error::other("simulated EAGAIN")),
        );

        let peers = pool.peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].node, node);
        assert_eq!(peers[0].failure_count, 1);
        assert!(matches!(
            peers[0].state,
            PeerState::Failed {
                last_error: PeerFailure::Connect(_),
                ..
            }
        ));
        assert!(pool.peers[&node].worker.is_none());

        let events = pool.poll_events(Duration::ZERO);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PoolEvent::ReconnectFailed { attempt: 1, .. })),
            "expected ReconnectFailed; got {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PoolEvent::ReconnectGaveUp { attempts: 1, .. })),
            "expected ReconnectGaveUp; got {events:?}"
        );
    }

    #[test]
    fn panic_transition_to_failed_emits_gave_up_without_spawning_worker() {
        let (mut pool, node, _cmd_rx) = pool_with_manual_peer(ReconnectPolicy::None);
        pool.peers[&node].snapshot.set(PeerSnapshot {
            node: node.clone(),
            state: PeerState::Up,
            connected_at: Some(Instant::now()),
            failure_count: 2,
        });

        let sink = EventSink {
            shared: Arc::clone(&pool.shared_events),
            wake_tx: pool.wake_tx.clone(),
        };
        sink.emit_panic(PanicNotice {
            generation: 7,
            node: node.clone(),
            payload: "boom".to_owned(),
            at: Instant::now(),
        });
        pool.process_pending_panics();

        let handle = &pool.peers[&node];
        assert!(
            handle.worker.is_none(),
            "transitioning to Failed on panic must not spawn a replacement worker thread"
        );
        let snap = handle.snapshot.get();
        assert_eq!(snap.failure_count, 3);
        assert!(matches!(
            snap.state,
            PeerState::Failed {
                last_error: PeerFailure::Down(PeerDownReason::Panicked(_)),
                ..
            }
        ));

        let events = pool.poll_events(Duration::ZERO);
        assert!(events.iter().any(|e| matches!(
            e,
            PoolEvent::PeerDown {
                reason: PeerDownReason::Panicked(msg),
                ..
            } if msg == "boom"
        )));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PoolEvent::ReconnectGaveUp { attempts: 1, .. }))
        );
    }

    #[test]
    fn panic_replacement_carries_active_attempt_and_sets_reconnecting_initial_snapshot() {
        let policy = ReconnectPolicy::ExponentialBackoff {
            initial: Duration::from_secs(10),
            max: Duration::from_secs(60),
            multiplier: 2.0,
            jitter_fraction: 0.0,
            max_attempts: Some(3),
        };
        let (mut pool, node, _cmd_rx) = pool_with_manual_peer(policy);
        // Simulate a peer already on reconnect attempt 2 when its worker panics.
        let now = Instant::now();
        pool.peers[&node].snapshot.set(PeerSnapshot {
            node: node.clone(),
            state: PeerState::Reconnecting {
                attempt: 2,
                next_try_at: now,
                last_error: PeerFailure::Connect(ConnectError::message("prior failure")),
            },
            connected_at: None,
            failure_count: 1,
        });

        let sink = EventSink {
            shared: Arc::clone(&pool.shared_events),
            wake_tx: pool.wake_tx.clone(),
        };
        sink.emit_panic(PanicNotice {
            generation: 7,
            node: node.clone(),
            payload: "panic on attempt 2".to_owned(),
            at: now,
        });
        pool.process_pending_panics();

        // Initial snapshot of the replacement handle must immediately be
        // `Reconnecting` at attempt 3 with the exponential delay (~20s, not
        // 10s for attempt 1), never `Connecting`.
        let snap = pool.peers[&node].snapshot.get();
        assert_eq!(snap.failure_count, 2);
        match snap.state {
            PeerState::Reconnecting {
                attempt,
                next_try_at,
                last_error: PeerFailure::Down(PeerDownReason::Panicked(ref msg)),
            } => {
                assert_eq!(attempt, 3);
                assert_eq!(msg, "panic on attempt 2");
                let delay = next_try_at.saturating_duration_since(now);
                assert!(
                    delay >= Duration::from_secs(19),
                    "attempt 2 exponential backoff should be ~20s, got {delay:?}"
                );
            }
            other => panic!("expected Reconnecting snapshot on replacement; got {other:?}"),
        }

        // A third panic on attempt 3 exhausts `max_attempts: Some(3)` and moves
        // to `Failed` without spawning another worker.
        let gen3 = pool.peers[&node].generation;
        sink.emit_panic(PanicNotice {
            generation: gen3,
            node: node.clone(),
            payload: "panic on attempt 3".to_owned(),
            at: Instant::now(),
        });
        pool.process_pending_panics();

        assert!(pool.peers[&node].worker.is_none());
        assert!(matches!(
            pool.peers[&node].snapshot.get().state,
            PeerState::Failed { .. }
        ));
        let events = pool.poll_events(Duration::ZERO);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, PoolEvent::ReconnectGaveUp { attempts: 3, .. })),
            "expected ReconnectGaveUp with attempts=3; got {events:?}"
        );
    }

    #[test]
    fn fan_out_maps_full_cmd_channel_to_timeout_and_disconnected_to_peer_gone() {
        let (mut pool, node, cmd_rx) = pool_with_manual_peer(ReconnectPolicy::None);
        pool.peers[&node].snapshot.set(PeerSnapshot {
            node: node.clone(),
            state: PeerState::Up,
            connected_at: Some(Instant::now()),
            failure_count: 0,
        });
        // Fill the 1-slot channel so `try_send` returns `Full`.
        pool.peers[&node]
            .cmd_tx
            .try_send(PeerCmd::WithAdapter(Box::new(|_, _| {})))
            .expect("fill 1-slot cmd channel");

        let full_res = pool.fan_out(|_, _, _| 1u32, Duration::from_secs(1));
        assert!(full_res.successes.is_empty());
        assert_eq!(full_res.failures.len(), 1);
        assert_eq!(full_res.failures[0].0, node);
        assert!(
            matches!(full_res.failures[0].1, FanOutError::Timeout),
            "full cmd_tx must map to FanOutError::Timeout; got {:?}",
            full_res.failures[0].1
        );

        // Drop the receiver so `try_send` returns `Disconnected`.
        drop(cmd_rx);
        let gone_res = pool.fan_out(|_, _, _| 1u32, Duration::from_secs(1));
        assert!(gone_res.successes.is_empty());
        assert_eq!(gone_res.failures.len(), 1);
        assert_eq!(gone_res.failures[0].0, node);
        assert!(
            matches!(gone_res.failures[0].1, FanOutError::PeerGone),
            "disconnected cmd_tx must map to FanOutError::PeerGone; got {:?}",
            gone_res.failures[0].1
        );
    }

    #[test]
    fn stop_peer_worker_exits_promptly_when_cmd_channel_is_full() {
        let (mut pool, node, cmd_rx) = pool_with_manual_peer(ReconnectPolicy::None);
        let shutdown_flag = Arc::clone(&pool.peers[&node].shutdown);
        // Fill the 1-slot command channel so `try_send(Shutdown)` returns `Full`.
        pool.peers[&node]
            .cmd_tx
            .try_send(PeerCmd::WithAdapter(Box::new(|_, _| {})))
            .expect("fill cmd_tx");

        let worker = thread::spawn(move || {
            // Simulate a worker that blocks until shutdown or channel disconnect.
            while !shutdown_flag.load(Ordering::Acquire) {
                match cmd_rx.try_recv() {
                    Ok(PeerCmd::Shutdown) | Err(TryRecvError::Disconnected) => return,
                    _ => thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        pool.peers.get_mut(&node).unwrap().worker = Some(worker);

        let started = Instant::now();
        pool.stop_peer_worker(&node);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "stop_peer_worker must drop cmd_tx and signal shutdown before joining \
             even when cmd_tx is full; elapsed {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn fixed_delay_reconnect_attempt_saturates_at_u32_max() {
        let state = compute_next_state(
            &ReconnectPolicy::FixedDelay {
                delay: Duration::from_millis(1),
                max_attempts: None,
            },
            u32::MAX,
            PeerFailure::Connect(ConnectError::message("still down")),
            Instant::now(),
            0.0,
        );

        match state {
            NextReconnect::Reconnecting { attempt, .. } => assert_eq!(attempt, u32::MAX),
            NextReconnect::Failed => panic!("unlimited retries should keep reconnecting"),
        }
    }

    #[test]
    fn exponential_reconnect_attempt_saturates_at_u32_max() {
        let now = Instant::now();
        let state = compute_next_state(
            &ReconnectPolicy::ExponentialBackoff {
                initial: Duration::from_millis(1),
                max: Duration::from_secs(1),
                multiplier: 2.0,
                jitter_fraction: 0.0,
                max_attempts: None,
            },
            u32::MAX,
            PeerFailure::Connect(ConnectError::message("still down")),
            now,
            0.0,
        );

        match state {
            NextReconnect::Reconnecting {
                attempt,
                next_try_at,
                ..
            } => {
                assert_eq!(attempt, u32::MAX);
                // An exponent past `i32::MAX` must stay at the cap, not wrap
                // negative and collapse the delay to the initial value.
                assert_eq!(next_try_at - now, Duration::from_secs(1));
            }
            NextReconnect::Failed => panic!("unlimited retries should keep reconnecting"),
        }
    }

    #[test]
    fn seeded_jitter_is_reproducible_and_varies_by_attempt() {
        assert_eq!(
            sample_jitter_rand(Some(7), 3),
            sample_jitter_rand(Some(7), 3)
        );
        let samples: Vec<f32> = (1..=8).map(|a| sample_jitter_rand(Some(7), a)).collect();
        assert!(
            samples.windows(2).any(|w| w[0] != w[1]),
            "a seeded sequence must advance across attempts: {samples:?}"
        );
        assert!(samples.iter().all(|s| (0.0..1.0).contains(s)));
    }

    #[test]
    fn join_worker_until_times_out_on_held_worker() {
        let (release_tx, release_rx) = crossbeam_channel::bounded::<()>(0);
        let worker = thread::spawn(move || {
            let _ = release_rx.recv();
        });

        // The worker blocks on the channel until released, so the deadline
        // is the only thing that can end the join.
        assert_eq!(
            join_worker_until(worker, Instant::now() + Duration::from_millis(20)),
            WorkerJoin::TimedOut
        );
        drop(release_tx);
    }

    #[test]
    fn join_worker_until_joins_completed_worker() {
        let worker = thread::spawn(|| {});
        assert_eq!(
            join_worker_until(worker, Instant::now() + Duration::from_secs(10)),
            WorkerJoin::Joined
        );
    }

    #[test]
    fn join_worker_until_reports_panicked_worker() {
        let worker = thread::spawn(|| std::panic::resume_unwind(Box::new("worker panic")));
        assert_eq!(
            join_worker_until(worker, Instant::now() + Duration::from_secs(10)),
            WorkerJoin::Panicked
        );
    }
}
