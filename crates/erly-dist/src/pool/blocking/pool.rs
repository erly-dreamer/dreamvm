//! Core pool implementation: thread-per-peer.
//!
//! One worker thread per peer. Each worker blocks in `adapter.poll(WORKER_POLL_TIMEOUT)`
//! and wakes on I/O or an explicit `waker.wake()` call via the coordinator.
//! Commands flow via a per-peer crossbeam_channel cmd channel; lifecycle events
//! flow back via a shared unbounded event channel.
//!
//! The worker -> coordinator ingress channel is deliberately unbounded: a
//! retrying worker publishes attempt, failure, and snapshot records
//! independently of any coordinator call, and a blocking publish would stall
//! the worker. The bound the caller configured
//! (`PoolConfig::max_pending_events`) applies at publication into the
//! logical [`PoolEvent`] queue that `poll_events` drains -- so a caller that
//! never drains keeps the ingress alive but caps only what it observes.
//! Draining regularly is what keeps the ingress itself short-lived.
//!
//! ## Waker bootstrap
//!
//! The adapter (and its waker) are created inside the worker thread. The
//! coordinator needs the waker to send wake signals. A shared latest-value
//! slot bridges that ownership boundary: every successful connect replaces
//! the slot before `PeerUp` is emitted, including reconnects. Until the first
//! waker is installed, `cmd_tx.send(cmd)` alone suffices: the worker drains
//! commands after every `poll()` return, so a command is picked up at the next
//! poll timeout (at most `WORKER_POLL_TIMEOUT`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::rpc::{LocalCaller, Rpc};
use crate::{Adapter, AdapterWaker, DFlag, DistEvent, NodeDownReason};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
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

/// A command from the coordinator to a peer's worker thread.
enum PeerCmd<A: Adapter> {
    /// Run the boxed closure on the peer's adapter and Rpc.
    WithAdapter(ClosureBox<A>),
    /// Tear down: worker exits its loop.
    Shutdown,
}

// ---------------------------------------------------------------------------
// Events worker -> coordinator
// ---------------------------------------------------------------------------

/// An event emitted by a worker thread to the coordinator.
///
/// Every variant carries the `generation` of the `PeerHandle` the worker
/// belongs to. The coordinator drops events whose generation no longer
/// matches the handle registered under the node, so a detached old worker
/// (stuck connector past its join deadline, or a panic replacement racing a
/// `remove_peer`) can neither update a replacement's snapshot nor retire it.
enum WorkerEvent {
    PeerUp {
        generation: u64,
        node: NodeName,
        at: Instant,
    },
    PeerDown {
        generation: u64,
        node: NodeName,
        reason: PeerDownReason,
        at: Instant,
    },
    ReconnectAttempt {
        generation: u64,
        node: NodeName,
        attempt: u32,
        at: Instant,
    },
    ReconnectFailed {
        generation: u64,
        node: NodeName,
        attempt: u32,
        error: ConnectError,
        at: Instant,
    },
    ReconnectGaveUp {
        generation: u64,
        node: NodeName,
        attempts: u32,
        at: Instant,
    },
    /// Worker thread caught a panic via `catch_unwind`. The payload
    /// is the stringified panic message. The coordinator routes this
    /// through the reconnect policy like a normal peer failure.
    Panicked {
        generation: u64,
        node: NodeName,
        payload: String,
        at: Instant,
    },
    SnapshotUpdate {
        generation: u64,
        node: NodeName,
        snapshot: PeerSnapshot,
    },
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
    /// no-op (commands are still picked up at the worker's next poll return
    /// or reconnect wait, at most `WORKER_POLL_TIMEOUT` later).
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
    reconnect: ReconnectPolicy,
    snapshot: PeerSnapshot,
    /// Identifies the worker this handle was spawned for. Worker events carry
    /// the same value; the coordinator drops events from any other
    /// generation, so a detached old worker cannot mutate this entry.
    generation: u64,
}

impl<A: Adapter + Send + 'static> PeerHandle<A> {
    fn wake(&self) {
        // Before the first connection installs a waker, the worker will drain
        // the command on the next poll return (at most WORKER_POLL_TIMEOUT).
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
    /// Replacement after the previous worker panicked: carry the failure
    /// history and take the reconnect policy's delay before the first
    /// attempt, exactly like a policy-driven retry. The payload rides along
    /// so the worker's snapshots keep the typed panic reason.
    RetryAfterPanic { failure_count: u64, payload: String },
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
    event_tx: &Sender<WorkerEvent>,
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
    if is_reconnect {
        let _ = event_tx.send(WorkerEvent::ReconnectAttempt {
            generation,
            node: node.clone(),
            attempt,
            at: Instant::now(),
        });
    }

    let result = connector(node);
    match result {
        Ok(mut adapter) => {
            // Verify liveness before declaring Up.
            let probe_err = liveness_probe.and_then(|p| p(&mut adapter).err());
            if let Some(e) = probe_err {
                let now = Instant::now();
                *failure_count = failure_count.saturating_add(1);
                let _ = event_tx.send(WorkerEvent::ReconnectFailed {
                    generation,
                    node: node.clone(),
                    attempt,
                    error: e.clone(),
                    at: now,
                });
                let new_state = make_reconnect_state(config, attempt, PeerFailure::Connect(e), now);
                emit_state_transition(
                    event_tx,
                    node,
                    generation,
                    &new_state,
                    *failure_count,
                    now,
                    attempt,
                );
                return new_state;
            }

            // Publish the current connection's waker. Reconnection replaces
            // the prior handle before PeerUp is emitted, so coordinator wake
            // calls always target the live adapter generation.
            waker.replace(adapter.waker());

            let now = Instant::now();
            let _ = event_tx.send(WorkerEvent::PeerUp {
                generation,
                node: node.clone(),
                at: now,
            });
            let connected_at = now;
            emit_snapshot(
                event_tx,
                node,
                generation,
                &WorkerState::Up { connected_at },
                *failure_count,
                Some(connected_at),
            );

            // Enter the poll/dispatch loop.
            let spawn_negotiated = adapter.negotiated_flags().contains(DFlag::Spawn);
            let mut rpc = Rpc::new(local_caller.clone(), spawn_negotiated);
            poll_loop(
                node,
                &mut adapter,
                &mut rpc,
                cmd_rx,
                event_tx,
                config,
                generation,
                failure_count,
            )
        }
        Err(e) => {
            let now = Instant::now();
            *failure_count = failure_count.saturating_add(1);
            let _ = event_tx.send(WorkerEvent::ReconnectFailed {
                generation,
                node: node.clone(),
                attempt,
                error: e.clone(),
                at: now,
            });
            let new_state = make_reconnect_state(config, attempt, PeerFailure::Connect(e), now);
            emit_state_transition(
                event_tx,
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
fn emit_state_transition(
    event_tx: &Sender<WorkerEvent>,
    node: &NodeName,
    generation: u64,
    state: &WorkerState,
    failure_count: u64,
    at: Instant,
    attempts: u32,
) {
    emit_snapshot(event_tx, node, generation, state, failure_count, None);
    if matches!(state, WorkerState::Failed { .. }) {
        let _ = event_tx.send(WorkerEvent::ReconnectGaveUp {
            generation,
            node: node.clone(),
            attempts,
            at,
        });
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
    event_tx: &Sender<WorkerEvent>,
    config: &PoolConfig,
    generation: u64,
    failure_count: &mut u64,
) -> WorkerState
where
    A: Adapter + Send + 'static,
{
    loop {
        // Block until I/O, wakeup-pipe signal, or timeout.
        let events = match adapter.poll(WORKER_POLL_TIMEOUT) {
            Ok(evs) => evs,
            Err(e) => {
                let reason = map_adapter_error(e);
                let now = Instant::now();
                *failure_count = failure_count.saturating_add(1);
                let _ = event_tx.send(WorkerEvent::PeerDown {
                    generation,
                    node: node.clone(),
                    reason: reason.clone(),
                    at: now,
                });
                let ns = make_reconnect_state(config, 1, PeerFailure::Down(reason), now);
                emit_state_transition(event_tx, node, generation, &ns, *failure_count, now, 1);
                return ns;
            }
        };

        // Process adapter events via the Rpc state machine. `on_event` takes
        // the event by value so a reply term moves into the pending entry
        // instead of being copied out of a borrow, which means the close
        // reason -- wanted below, after the outbound drain -- has to be read
        // off the borrow here. `NodeDownReason` carries at most an `Arc`, so
        // keeping it costs a refcount bump; keep the first one, matching the
        // scan this replaces.
        let mut closed: Option<PeerDownReason> = None;
        for ev in events {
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
            event_tx,
            config,
            generation,
            failure_count,
        ) {
            return ns;
        }

        // Check for Closed event.
        if let Some(peer_reason) = closed {
            let now = Instant::now();
            *failure_count = failure_count.saturating_add(1);
            let _ = event_tx.send(WorkerEvent::PeerDown {
                generation,
                node: node.clone(),
                reason: peer_reason.clone(),
                at: now,
            });
            let ns = make_reconnect_state(config, 1, PeerFailure::Down(peer_reason), now);
            emit_state_transition(event_tx, node, generation, &ns, *failure_count, now, 1);
            return ns;
        }

        // Drain pending commands non-blocking.
        loop {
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
            event_tx,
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
fn flush_rpc_outbound<A>(
    node: &NodeName,
    adapter: &mut A,
    rpc: &mut Rpc,
    event_tx: &Sender<WorkerEvent>,
    config: &PoolConfig,
    generation: u64,
    failure_count: &mut u64,
) -> Option<WorkerState>
where
    A: Adapter + Send + 'static,
{
    while let Some(out) = rpc.take_outbound() {
        if let Err(e) = adapter.send(out) {
            let reason = map_adapter_error(e);
            let now = Instant::now();
            *failure_count = failure_count.saturating_add(1);
            let _ = event_tx.send(WorkerEvent::PeerDown {
                generation,
                node: node.clone(),
                reason: reason.clone(),
                at: now,
            });
            let ns = make_reconnect_state(config, 1, PeerFailure::Down(reason), now);
            emit_state_transition(event_tx, node, generation, &ns, *failure_count, now, 1);
            return Some(ns);
        }
    }
    None
}

/// Drain commands until Shutdown or channel disconnect.
fn drain_until_shutdown<A: Adapter>(cmd_rx: &Receiver<PeerCmd<A>>) {
    loop {
        match cmd_rx.recv() {
            Ok(PeerCmd::Shutdown) | Err(_) => return,
            Ok(PeerCmd::WithAdapter(f)) => drop(f),
        }
    }
}

fn emit_snapshot(
    event_tx: &Sender<WorkerEvent>,
    node: &NodeName,
    generation: u64,
    state: &WorkerState,
    failure_count: u64,
    connected_at: Option<Instant>,
) {
    let (peer_state, conn_at) = match state {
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
    let snapshot = PeerSnapshot {
        node: node.clone(),
        state: peer_state,
        connected_at: connected_at.or(conn_at),
        failure_count,
    };
    let _ = event_tx.send(WorkerEvent::SnapshotUpdate {
        generation,
        node: node.clone(),
        snapshot,
    });
}

fn make_reconnect_state(
    config: &PoolConfig,
    attempt: u32,
    error: PeerFailure,
    now: Instant,
) -> WorkerState {
    let jitter = sample_jitter_rand(config.jitter_seed);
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
    event_rx: Receiver<WorkerEvent>,
    event_tx: Sender<WorkerEvent>,
    pending_events: VecDeque<PoolEvent>,
    events_dropped_since_drain: usize,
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
        let (event_tx, event_rx) = unbounded();
        Self {
            config,
            connector: Arc::new(connector),
            liveness_probe: None,
            local_caller,
            peer_order: Vec::new(),
            peers: HashMap::new(),
            event_rx,
            event_tx,
            pending_events: VecDeque::new(),
            events_dropped_since_drain: 0,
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
    /// (or replacing) the probe affects only workers spawned afterwards --
    /// peers registered earlier keep the probe they were spawned with until
    /// they are re-armed via `add_peer`. Attach the probe before adding
    /// peers to have it apply to every connection a peer makes.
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
        if let Some(handle) = self.peers.get(&node) {
            match handle.snapshot.state {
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
        self.drain_worker_events(Duration::ZERO);
        let was_up = self
            .peers
            .get(node)
            .map(|h| matches!(h.snapshot.state, PeerState::Up))
            .unwrap_or(false);
        if was_up {
            self.push_event(PoolEvent::PeerDown {
                node: node.clone(),
                reason: PeerDownReason::Disconnect,
                at: Instant::now(),
            });
        }
        self.stop_peer_worker(node);
        self.peer_order.retain(|n| n != node);
    }

    fn spawn_peer_worker(
        &mut self,
        node: NodeName,
        reconnect: ReconnectPolicy,
        start: WorkerStart,
    ) {
        let (cmd_tx, cmd_rx) = bounded::<PeerCmd<A>>(64);
        let waker = WakerSlot::new();
        let worker_waker = waker.clone();

        let connector = Arc::clone(&self.connector);
        let liveness_probe = self.liveness_probe.clone();
        let local_caller = self.local_caller.clone();
        let event_tx = self.event_tx.clone();
        let mut config = self.config.clone();
        config.reconnect = reconnect.clone();
        let node_for_thread = node.clone();
        self.next_generation += 1;
        let generation = self.next_generation;
        let initial_failure_count = match start {
            WorkerStart::Connect => 0,
            WorkerStart::RetryAfterPanic { failure_count, .. } => failure_count,
        };
        let start_for_thread = start;

        let worker =
            thread::Builder::new()
                .name(format!("pool-{}", node))
                .spawn(move || {
                    // `AssertUnwindSafe` is justified here: the captured state
                    // (Arc'd connector/probe, LocalCaller, crossbeam Sender/Receiver,
                    // PoolConfig) is logically safe to use after a panic in another
                    // part of the closure -- each capture is either a reference-
                    // counted handle or a plain-data config. A panic inside the
                    // worker loop does not leave any of these in a partially-mutated
                    // state that would be unsound to observe. The mutable state
                    // (`failure_count`, `state`) is local to the closure and is
                    // discarded when the closure exits.
                    let start = start_for_thread;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        // A panic replacement enters through its reconnect
                        // policy's delay with the previous worker's failure
                        // history, exactly like a policy-driven retry; a
                        // fresh registration connects immediately.
                        let (mut state, mut failure_count) = match start {
                            WorkerStart::Connect => (WorkerState::Connecting, 0),
                            WorkerStart::RetryAfterPanic {
                                failure_count,
                                payload,
                            } => {
                                let state = make_reconnect_state(
                                    &config,
                                    1,
                                    PeerFailure::Down(PeerDownReason::Panicked(payload)),
                                    Instant::now(),
                                );
                                emit_snapshot(
                                    &event_tx,
                                    &node_for_thread,
                                    generation,
                                    &state,
                                    failure_count,
                                    None,
                                );
                                (state, failure_count)
                            }
                        };

                        loop {
                            match state {
                                WorkerState::Connecting => {
                                    state = do_connect(
                                        &node_for_thread,
                                        &connector,
                                        liveness_probe.as_deref(),
                                        &local_caller,
                                        &cmd_rx,
                                        &event_tx,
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
                                        match cmd_rx.recv_timeout(sleep_dur) {
                                            Ok(PeerCmd::Shutdown)
                                            | Err(
                                                crossbeam_channel::RecvTimeoutError::Disconnected,
                                            ) => {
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
                                        sleep_dur =
                                            next_try_at.saturating_duration_since(Instant::now());
                                    }
                                    state = do_connect(
                                        &node_for_thread,
                                        &connector,
                                        liveness_probe.as_deref(),
                                        &local_caller,
                                        &cmd_rx,
                                        &event_tx,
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
                                    drain_until_shutdown(&cmd_rx);
                                    return;
                                }
                                WorkerState::Shutdown => return,
                            }
                        }
                    }));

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

                        let _ = event_tx.send(WorkerEvent::Panicked {
                            generation,
                            node: node_for_thread,
                            payload,
                            at: Instant::now(),
                        });
                    }
                });
        let Ok(worker) = worker else {
            // The OS refused to start the worker thread (thread or fd
            // exhaustion). Register the peer as `Failed` with the typed
            // source instead of panicking the coordinator mid-registration;
            // `add_peer` can re-arm it once resources allow.
            let error = ConnectError::new(worker.unwrap_err());
            let snapshot = PeerSnapshot {
                node: node.clone(),
                state: PeerState::Failed {
                    since: Instant::now(),
                    last_error: PeerFailure::Connect(error.clone()),
                },
                connected_at: None,
                failure_count: initial_failure_count,
            };
            if !self.peer_order.contains(&node) {
                self.peer_order.push(node.clone());
            }
            self.peers.insert(
                node.clone(),
                PeerHandle {
                    cmd_tx,
                    worker: None,
                    waker,
                    reconnect,
                    snapshot,
                    generation,
                },
            );
            self.push_event(PoolEvent::ReconnectFailed {
                node: node.clone(),
                attempt: 1,
                error,
                at: Instant::now(),
            });
            return;
        };

        let snapshot = PeerSnapshot {
            node: node.clone(),
            state: PeerState::Connecting,
            connected_at: None,
            failure_count: initial_failure_count,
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
                reconnect,
                snapshot,
                generation,
            },
        );
    }

    fn stop_peer_worker(&mut self, node: &NodeName) {
        if let Some(mut handle) = self.peers.remove(node) {
            // `try_send`, never a blocking send: a worker stuck in a callback
            // or connector cannot drain its channel, and dropping this handle
            // at the end of the call disconnects the channel regardless, so
            // the worker still exits at its next channel access.
            let _ = handle.cmd_tx.try_send(PeerCmd::Shutdown);
            handle.wake();
            if let Some(worker) = handle.worker.take() {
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
        // Drain events first so our snapshot is fresh.
        self.drain_worker_events(Duration::ZERO);

        let handle = self
            .peers
            .get_mut(node)
            .ok_or_else(|| PoolError::NoSuchPeer { node: node.clone() })?;

        if !matches!(handle.snapshot.state, PeerState::Up) {
            return Err(PoolError::PeerUnavailable {
                node: node.clone(),
                state: handle.snapshot.state.clone(),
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

        // Wait for the reply, draining worker events between waits. A worker
        // that dies without dequeuing the command keeps the queued closure --
        // and with it this reply's sender -- alive in the channel buffer for
        // as long as the coordinator side holds `cmd_tx`. Only the Panicked
        // teardown (which retires the handle) releases it, so a plain
        // blocking `recv` here would wait forever; the drain performs that
        // teardown while we wait.
        loop {
            match reply_rx.recv_timeout(WORKER_POLL_TIMEOUT) {
                Ok(r) => return Ok(r),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(PoolError::PeerExited { node: node.clone() });
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.drain_worker_events(Duration::ZERO);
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
        self.drain_worker_events(Duration::ZERO);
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
            if matches!(handle.snapshot.state, PeerState::Up) {
                up_peers.push(node);
            } else if wait_connecting && matches!(handle.snapshot.state, PeerState::Connecting) {
                connecting_peers.push(node);
            } else {
                let reason = skip_reason(&handle.snapshot);
                skipped.push((node, reason));
            }
        }

        // Dispatch to each Up peer's worker.
        let mut reply_rxs: Vec<(NodeName, Receiver<(Instant, R)>)> =
            Vec::with_capacity(up_peers.len());
        let mut failures: Vec<(NodeName, FanOutError)> = Vec::new();

        for node in up_peers {
            self.dispatch_fan_out_peer(node, &op, &mut reply_rxs, &mut failures);
        }

        // A worker publishes every connection-state transition through
        // `event_rx`. Wait on that channel rather than polling: each event
        // refreshes snapshots, after which newly-Up peers can be dispatched
        // without waiting for unrelated connecting siblings.
        while !connecting_peers.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            self.drain_worker_events(remaining);

            let mut still_connecting = Vec::new();
            for node in connecting_peers {
                let state = self
                    .peers
                    .get(&node)
                    .map(|handle| handle.snapshot.state.clone());
                match state {
                    Some(PeerState::Up) => {
                        self.dispatch_fan_out_peer(node, &op, &mut reply_rxs, &mut failures);
                    }
                    Some(PeerState::Connecting) => still_connecting.push(node),
                    Some(_) => {
                        let reason = self
                            .peers
                            .get(&node)
                            .map(|handle| skip_reason(&handle.snapshot))
                            .unwrap_or(SkipReason::Removed);
                        skipped.push((node, reason));
                    }
                    None => skipped.push((node, SkipReason::Removed)),
                }
            }
            connecting_peers = still_connecting;
        }

        // Anything still connecting when the deadline expires never received
        // `op`. Re-read its current snapshot so a transition racing the final
        // timeout is reported with the most accurate available reason.
        for node in connecting_peers {
            let reason = self
                .peers
                .get(&node)
                .map(|handle| skip_reason(&handle.snapshot))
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
                Ok((completed_at, r)) if completed_at <= deadline => {
                    successes.push((node, r));
                }
                Ok((_, _)) => {
                    failures.push((node, FanOutError::Timeout));
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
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
        reply_rxs: &mut Vec<(NodeName, Receiver<(Instant, R)>)>,
        failures: &mut Vec<(NodeName, FanOutError)>,
    ) where
        F: Fn(&NodeName, &mut A, &mut Rpc) -> R + Send + Sync + Clone + 'static,
        R: Send + 'static,
    {
        let Some(handle) = self.peers.get_mut(&node) else {
            failures.push((node, FanOutError::PeerGone));
            return;
        };

        let (reply_tx, reply_rx) = bounded::<(Instant, R)>(1);
        let op = op.clone();
        let closure_node = node.clone();
        let cmd = PeerCmd::WithAdapter(Box::new(move |adapter: &mut A, rpc: &mut Rpc| {
            let result = op(&closure_node, adapter, rpc);
            // Stamp the completion time so the collector can hold results to
            // the call's budget even when the reply lands already queued.
            let _ = reply_tx.send((Instant::now(), result));
        }));

        // A worker stuck in a callback or connector cannot drain its command
        // channel; a blocking send here would park the coordinator past the
        // call's budget. Refuse immediately and report the peer as timed out.
        if handle.cmd_tx.try_send(cmd).is_err() {
            failures.push((node, FanOutError::Timeout));
            return;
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
        self.drain_worker_events(timeout);
        self.drain_events()
    }

    // -----------------------------------------------------------------------
    // shutdown
    // -----------------------------------------------------------------------

    /// Explicit teardown. Signals all worker threads and joins them.
    ///
    /// Also runs in `Drop`.
    pub fn shutdown(mut self) -> ShutdownResult {
        self.do_shutdown()
    }

    fn do_shutdown(&mut self) -> ShutdownResult {
        // Drain events first so remove_peer can emit PeerDown accurately.
        self.drain_worker_events(Duration::ZERO);

        let nodes: Vec<NodeName> = std::mem::take(&mut self.peer_order);
        let mut workers = Vec::new();

        for node in &nodes {
            if let Some(mut handle) = self.peers.remove(node) {
                // Emit PeerDown for Up peers.
                if matches!(handle.snapshot.state, PeerState::Up) {
                    self.push_event(PoolEvent::PeerDown {
                        node: node.clone(),
                        reason: PeerDownReason::Disconnect,
                        at: Instant::now(),
                    });
                }
                // `try_send`, never a blocking send: the handle is dropped at
                // the end of this iteration, disconnecting the channel, so a
                // worker with a full command channel still exits at its next
                // channel access instead of wedging shutdown on a parked
                // coordinator.
                let _ = handle.cmd_tx.try_send(PeerCmd::Shutdown);
                handle.wake();
                if let Some(worker) = handle.worker.take() {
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
        let mut abandoned = Vec::new();
        for (node, worker) in workers {
            if join_worker_until(worker, deadline) {
                joined.push(node);
            } else {
                abandoned.push(node);
            }
        }

        ShutdownResult { joined, abandoned }
    }

    // -----------------------------------------------------------------------
    // Observability
    // -----------------------------------------------------------------------

    /// Snapshot of every known peer's current state.
    pub fn peers(&mut self) -> Vec<PeerSnapshot> {
        self.drain_worker_events(Duration::ZERO);
        self.peer_order
            .iter()
            .filter_map(|n| self.peers.get(n).map(|h| h.snapshot.clone()))
            .collect()
    }

    /// Count of peers currently in the `Up` state.
    pub fn healthy_count(&mut self) -> usize {
        self.drain_worker_events(Duration::ZERO);
        self.peers
            .values()
            .filter(|h| matches!(h.snapshot.state, PeerState::Up))
            .count()
    }

    /// Total number of peers registered.
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn drain_worker_events(&mut self, timeout: Duration) {
        let first = if !timeout.is_zero() {
            self.event_rx.recv_timeout(timeout).ok()
        } else {
            self.event_rx.try_recv().ok()
        };

        let events: Vec<WorkerEvent> = first
            .into_iter()
            .chain(std::iter::from_fn(|| self.event_rx.try_recv().ok()))
            .collect();

        for event in events {
            self.process_worker_event(event);
        }
    }

    fn process_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::PeerUp {
                generation,
                node,
                at,
            } => {
                if self.event_generation_is_current(&node, generation) {
                    if let Some(handle) = self.peers.get_mut(&node) {
                        handle.snapshot.connected_at = Some(at);
                        handle.snapshot.state = PeerState::Up;
                    }
                    self.push_event(PoolEvent::PeerUp { node, at });
                }
            }
            WorkerEvent::PeerDown {
                generation,
                node,
                reason,
                at,
            } => {
                if self.event_generation_is_current(&node, generation) {
                    self.push_event(PoolEvent::PeerDown { node, reason, at });
                }
            }
            WorkerEvent::ReconnectAttempt {
                generation,
                node,
                attempt,
                at,
            } => {
                if self.event_generation_is_current(&node, generation) {
                    self.push_event(PoolEvent::ReconnectAttempt { node, attempt, at });
                }
            }
            WorkerEvent::ReconnectFailed {
                generation,
                node,
                attempt,
                error,
                at,
            } => {
                if self.event_generation_is_current(&node, generation) {
                    self.push_event(PoolEvent::ReconnectFailed {
                        node,
                        attempt,
                        error,
                        at,
                    });
                }
            }
            WorkerEvent::ReconnectGaveUp {
                generation,
                node,
                attempts,
                at,
            } => {
                if self.event_generation_is_current(&node, generation) {
                    self.push_event(PoolEvent::ReconnectGaveUp { node, attempts, at });
                }
            }
            WorkerEvent::Panicked {
                generation,
                node,
                payload,
                at,
            } => {
                if !self.event_generation_is_current(&node, generation) {
                    return;
                }
                // Emit PeerDown with the typed Panicked reason.
                self.push_event(PoolEvent::PeerDown {
                    node: node.clone(),
                    reason: PeerDownReason::Panicked(payload.clone()),
                    at,
                });
                // The worker thread has exited; remove its dead handle and
                // spawn a fresh worker that carries the failure history and
                // takes the reconnect policy's delay before its first
                // attempt (same shape as a policy-driven retry). The old
                // channel is already disconnected; join is a no-op.
                let replacement = if let Some(mut handle) = self.peers.remove(&node) {
                    // The panic is one connection teardown: advance the
                    // documented per-peer failure generation instead of
                    // restarting the replacement's count at zero.
                    let failure_count = handle.snapshot.failure_count.saturating_add(1);
                    if let Some(worker) = handle.worker.take() {
                        // The thread panicked, so join() returns Err -- discard.
                        let _ = worker.join();
                    }
                    Some((handle.reconnect, failure_count))
                } else {
                    None
                };
                if self.peer_order.contains(&node)
                    && let Some((reconnect, failure_count)) = replacement
                {
                    self.spawn_peer_worker(
                        node,
                        reconnect,
                        WorkerStart::RetryAfterPanic {
                            failure_count,
                            payload,
                        },
                    );
                }
            }
            WorkerEvent::SnapshotUpdate {
                generation,
                node,
                snapshot,
            } => {
                if self.event_generation_is_current(&node, generation)
                    && let Some(handle) = self.peers.get_mut(&node)
                {
                    handle.snapshot = snapshot;
                }
            }
        }
    }

    /// Whether `generation` still identifies the handle registered under
    /// `node`.
    ///
    /// A detached old worker (stuck connector past its join deadline) or a
    /// panic replacement racing a `remove_peer` can still emit events after a
    /// replacement worker was spawned. Those events must neither update the
    /// replacement's snapshot nor retire it, and their lifecycle events are
    /// not published.
    fn event_generation_is_current(&self, node: &NodeName, generation: u64) -> bool {
        self.peers.get(node).map(|h| h.generation) == Some(generation)
    }

    fn push_event(&mut self, event: PoolEvent) {
        if self.config.max_pending_events == 0 {
            // Zero capacity: the queue never holds an event. Count the real
            // discard instead of popping an empty queue and reporting a
            // phantom drop.
            self.events_dropped_since_drain += 1;
            return;
        }
        if self.pending_events.len() >= self.config.max_pending_events {
            // Drop the oldest event (O(1) with VecDeque).
            self.pending_events.pop_front();
            self.events_dropped_since_drain += 1;
        }
        self.pending_events.push_back(event);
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
            let n = current_attempt.saturating_sub(1) as i32;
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

fn sample_jitter_rand(seed: Option<u64>) -> f32 {
    match seed {
        Some(s) => {
            let mut rng = rand::rngs::SmallRng::seed_from_u64(s);
            rng.random()
        }
        None => rand::rng().random(),
    }
}

fn join_worker_until(worker: JoinHandle<()>, deadline: Instant) -> bool {
    while !worker.is_finished() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        thread::sleep(remaining.min(Duration::from_millis(1)));
    }
    worker.join().is_ok()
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
    fn pool_with_manual_peer(policy: ReconnectPolicy) -> (Pool<UnitTestAdapter>, NodeName) {
        let node = NodeName::parse("gen@127.0.0.1").expect("valid node name");
        let local = LocalCaller::try_from_raw(node.clone(), 1).expect("valid local caller");
        let mut pool: Pool<UnitTestAdapter> =
            Pool::with_connector(PoolConfig::default(), local, |_| {
                Err(ConnectError::message("unused connector"))
            });
        let (cmd_tx, _cmd_rx) = bounded::<PeerCmd<UnitTestAdapter>>(1);
        pool.peers.insert(
            node.clone(),
            PeerHandle {
                cmd_tx,
                worker: None,
                waker: WakerSlot::new(),
                reconnect: policy,
                snapshot: PeerSnapshot {
                    node: node.clone(),
                    state: PeerState::Connecting,
                    connected_at: None,
                    failure_count: 0,
                },
                generation: 7,
            },
        );
        pool.peer_order.push(node.clone());
        (pool, node)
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
        let (mut pool, node) = pool_with_manual_peer(ReconnectPolicy::None);

        pool.process_worker_event(WorkerEvent::SnapshotUpdate {
            generation: 7,
            node: node.clone(),
            snapshot: PeerSnapshot {
                node: node.clone(),
                state: PeerState::Up,
                connected_at: Some(Instant::now()),
                failure_count: 0,
            },
        });
        assert!(
            matches!(pool.peers[&node].snapshot.state, PeerState::Up),
            "a current-generation snapshot must be applied"
        );

        pool.process_worker_event(WorkerEvent::SnapshotUpdate {
            generation: 8,
            node: node.clone(),
            snapshot: PeerSnapshot {
                node: node.clone(),
                state: PeerState::Failed {
                    since: Instant::now(),
                    last_error: PeerFailure::Connect(ConnectError::message("stale")),
                },
                connected_at: None,
                failure_count: 9,
            },
        });
        assert!(
            matches!(pool.peers[&node].snapshot.state, PeerState::Up),
            "a snapshot from a superseded worker generation must not update the replacement handle"
        );
    }

    #[test]
    fn stale_generation_events_are_not_published() {
        let (mut pool, node) = pool_with_manual_peer(ReconnectPolicy::None);

        pool.process_worker_event(WorkerEvent::PeerUp {
            generation: 8,
            node: node.clone(),
            at: Instant::now(),
        });
        assert!(
            pool.pending_events.is_empty(),
            "stale-generation lifecycle events must not reach the caller"
        );

        pool.process_worker_event(WorkerEvent::PeerUp {
            generation: 7,
            node: node.clone(),
            at: Instant::now(),
        });
        assert_eq!(pool.pending_events.len(), 1);
    }

    #[test]
    fn stale_generation_panic_does_not_retire_the_current_worker() {
        let (mut pool, node) = pool_with_manual_peer(ReconnectPolicy::None);

        pool.process_worker_event(WorkerEvent::Panicked {
            generation: 8,
            node: node.clone(),
            payload: "stale worker".to_owned(),
            at: Instant::now(),
        });
        assert!(
            pool.peers.contains_key(&node),
            "a panic notice from a superseded generation must not remove the current handle"
        );
        assert!(
            !pool
                .pending_events
                .iter()
                .any(|event| matches!(event, PoolEvent::PeerDown { .. })),
            "stale panic must not be published as a peer down"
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
            Instant::now(),
            0.0,
        );

        match state {
            NextReconnect::Reconnecting { attempt, .. } => assert_eq!(attempt, u32::MAX),
            NextReconnect::Failed => panic!("unlimited retries should keep reconnecting"),
        }
    }

    #[test]
    fn join_worker_until_does_not_block_past_deadline() {
        let worker = thread::spawn(|| thread::sleep(Duration::from_millis(500)));
        let started = Instant::now();

        assert!(!join_worker_until(
            worker,
            Instant::now() + Duration::from_millis(20)
        ));
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "timed join must detach a stuck worker promptly"
        );
    }

    #[test]
    fn join_worker_until_joins_completed_worker() {
        let worker = thread::spawn(|| {});
        assert!(join_worker_until(
            worker,
            Instant::now() + Duration::from_secs(1)
        ));
    }
}
