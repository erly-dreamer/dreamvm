//! Core async connection pool.
//!
//! `Pool<A>` is cheaply cloneable (internal `Arc`); all clones share the
//! same peer set. Peer actors run as tokio tasks (`TaskPerPeer` layout, the
//! default) or in groups under a coordinator task (`Multiplexed` layout).

use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use rand::Rng as _;
use rizer_dist_pool_types::{
    ConnectError, FanOutError, FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig,
    PoolError, PoolEvent, ReconnectPolicy, SkipReason,
};
use rizer_erldist::AsyncAdapter;
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::NodeName;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::actor::{ActorRequest, PeerActor, make_with_peer_request};
use crate::coordinator::{CoordinatorId, run_coordinator};
use crate::layout::PoolLayout;

// ---------------------------------------------------------------------------
// Internal peer state
// ---------------------------------------------------------------------------

enum PeerInternalState<A: AsyncAdapter> {
    Connecting,
    Up {
        cmd_tx: mpsc::Sender<ActorRequest<A>>,
        host: PeerHost,
        connected_at: Instant,
    },
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        #[allow(dead_code)]
        last_error: String,
    },
    Failed {
        since: Instant,
        last_error: String,
    },
}

/// How a peer's actor future is hosted on the tokio runtime.
///
/// `TaskPerPeer` layout produces `OwnTask`; `Multiplexed` layout produces
/// `Coordinator`. The shape lets `remove_peer` and `shutdown` await the
/// actor's exit symmetrically across layouts.
enum PeerHost {
    /// `tokio::spawn`'d dedicated task (one per peer).
    OwnTask(tokio::task::JoinHandle<()>),
    /// Future hosted inside a multiplexed coordinator. `completion_rx`
    /// resolves when the wrapped actor future returns (normal exit, adapter
    /// close, or caught panic).
    Coordinator {
        #[allow(dead_code)]
        coord_id: CoordinatorId,
        completion_rx: oneshot::Receiver<()>,
    },
}

impl PeerHost {
    /// Wait until the peer's actor future has returned.
    async fn await_completion(self) {
        match self {
            Self::OwnTask(join) => {
                let _ = join.await;
            }
            Self::Coordinator { completion_rx, .. } => {
                let _ = completion_rx.await;
            }
        }
    }
}

struct PeerEntry<A: AsyncAdapter> {
    state: PeerInternalState<A>,
    failure_count: u32,
    reconnect: ReconnectPolicy,
}

impl<A: AsyncAdapter> PeerEntry<A> {
    fn is_up(&self) -> bool {
        matches!(self.state, PeerInternalState::Up { .. })
    }

    fn snapshot(&self, node: NodeName) -> PeerSnapshot {
        let (state, connected_at) = match &self.state {
            PeerInternalState::Connecting => (PeerState::Connecting, None),
            PeerInternalState::Up { connected_at, .. } => (PeerState::Up, Some(*connected_at)),
            PeerInternalState::Reconnecting {
                attempt,
                next_try_at,
                ..
            } => (
                PeerState::Reconnecting {
                    attempt: *attempt,
                    next_try_at: *next_try_at,
                },
                None,
            ),
            PeerInternalState::Failed { since, last_error } => (
                PeerState::Failed {
                    since: *since,
                    last_error: last_error.clone(),
                },
                None,
            ),
        };
        PeerSnapshot {
            node,
            state,
            connected_at,
            failure_count: self.failure_count,
        }
    }
}

// ---------------------------------------------------------------------------
// Shared mutable state (behind Arc<Mutex<_>>)
// ---------------------------------------------------------------------------

struct Inner<A: AsyncAdapter + Send + 'static> {
    config: PoolConfig,
    /// Selects per-peer task hosting (`TaskPerPeer`) or coordinator-shared
    /// hosting (`Multiplexed`). Read at `spawn_peer_task` dispatch time.
    layout: PoolLayout,
    local_caller: LocalCaller,
    #[allow(clippy::type_complexity)]
    connector: Box<
        dyn Fn(&NodeName) -> std::pin::Pin<Box<dyn Future<Output = Result<A, ConnectError>> + Send>>
            + Send
            + Sync,
    >,
    peer_order: Vec<NodeName>,
    peers: HashMap<NodeName, PeerEntry<A>>,
    events_tx: mpsc::Sender<PoolEvent>,
    broadcast_tx: broadcast::Sender<PoolEvent>,
    events_dropped: usize,
    /// Multiplexed-only: live coordinator tasks. Empty under `TaskPerPeer`.
    coordinators: HashMap<CoordinatorId, CoordinatorHandle>,
    /// Multiplexed-only: monotonically increasing coordinator id source.
    next_coordinator_id: u64,
}

/// Pool-side handle to a live multiplexed coordinator task.
///
/// The pool clones `new_peer_tx` to submit new peer futures, reads
/// `live_count` during placement to decide whether this coordinator still
/// has capacity, and awaits `join` during `shutdown` after dropping all
/// senders.
struct CoordinatorHandle {
    join: tokio::task::JoinHandle<()>,
    new_peer_tx: mpsc::Sender<BoxFuture<'static, ()>>,
    live_count: Arc<AtomicUsize>,
}

impl<A: AsyncAdapter + Send + 'static> Inner<A> {
    fn push_event(&mut self, event: PoolEvent) {
        let _ = self.broadcast_tx.send(event.clone());
        if self.events_tx.try_send(event).is_err() {
            self.events_dropped += 1;
        }
    }

    fn snapshot_all(&self) -> Vec<PeerSnapshot> {
        self.peer_order
            .iter()
            .filter_map(|n| self.peers.get(n).map(|e| e.snapshot(n.clone())))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Pool
// ---------------------------------------------------------------------------

/// Async tokio connection pool over [`AsyncAdapter`] implementations.
///
/// Cheaply cloneable via internal `Arc`; clones share the same peer set and
/// event channel.
///
/// See `docs/crates/rizer-dist-pool-tokio.md` for scope, layouts, and
/// performance budget.
pub struct Pool<A: AsyncAdapter + Send + 'static> {
    inner: Arc<Mutex<Inner<A>>>,
    events_rx: Arc<Mutex<mpsc::Receiver<PoolEvent>>>,
}

impl<A: AsyncAdapter + Send + 'static> Clone for Pool<A>
where
    A::Error: Send + Sync + 'static,
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            events_rx: Arc::clone(&self.events_rx),
        }
    }
}

impl<A: AsyncAdapter + Send + 'static> Pool<A>
where
    A::Error: Send + Sync + 'static,
{
    // -----------------------------------------------------------------------
    // Construction
    // -----------------------------------------------------------------------

    /// Build an async pool.
    ///
    /// `local_caller` is the identity used to construct per-peer [`Rpc`] state
    /// machines. It should match the identity the connector uses when
    /// performing the dist handshake.
    ///
    /// `layout` selects the actor hosting strategy (`TaskPerPeer` or
    /// `Multiplexed`). Use [`PoolLayout::default()`] for `TaskPerPeer`.
    ///
    /// The `connector` is called each time a peer needs to be (re)connected.
    /// It must return an already-live `AsyncAdapter` (handshake complete). See
    /// `docs/crates/rizer-dist-pool-tokio.md` for the "must return a live
    /// connection" contract and liveness-probe guidance.
    pub fn with_connector<F, Fut>(
        config: PoolConfig,
        local_caller: LocalCaller,
        layout: PoolLayout,
        connector: F,
    ) -> Self
    where
        F: Fn(&NodeName) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<A, ConnectError>> + Send + 'static,
    {
        let (events_tx, events_rx) = mpsc::channel(config.max_pending_events);
        let (broadcast_tx, _) = broadcast::channel(config.max_pending_events);

        let inner = Inner {
            config,
            layout,
            local_caller,
            connector: Box::new(move |node| Box::pin(connector(node))),
            peer_order: Vec::new(),
            peers: HashMap::new(),
            events_tx,
            broadcast_tx,
            events_dropped: 0,
            coordinators: HashMap::new(),
            next_coordinator_id: 0,
        };

        Self {
            inner: Arc::new(Mutex::new(inner)),
            events_rx: Arc::new(Mutex::new(events_rx)),
        }
    }

    // -----------------------------------------------------------------------
    // Peer management
    // -----------------------------------------------------------------------

    /// Register a peer. The connection attempt fires asynchronously in a
    /// background task.
    ///
    /// Idempotent: re-arms `Failed` or `Reconnecting` peers; leaves `Up` and
    /// `Connecting` peers alone.
    pub async fn add_peer(&self, node: NodeName) {
        let reconnect = self.inner.lock().unwrap().config.reconnect.clone();
        self.add_peer_with_policy(node, reconnect).await;
    }

    /// Register a peer with a per-peer reconnect policy override.
    pub async fn add_peer_with_policy(&self, node: NodeName, reconnect: ReconnectPolicy) {
        let should_connect = {
            let mut inner = self.inner.lock().unwrap();

            if let Some(entry) = inner.peers.get_mut(&node) {
                match &entry.state {
                    PeerInternalState::Failed { .. } | PeerInternalState::Reconnecting { .. } => {
                        entry.state = PeerInternalState::Connecting;
                        entry.reconnect = reconnect;
                        true
                    }
                    PeerInternalState::Connecting | PeerInternalState::Up { .. } => false,
                }
            } else {
                inner.peer_order.push(node.clone());
                inner.peers.insert(
                    node.clone(),
                    PeerEntry {
                        state: PeerInternalState::Connecting,
                        failure_count: 0,
                        reconnect,
                    },
                );
                true
            }
        };

        if should_connect {
            let pool = self.clone();
            tokio::spawn(async move {
                pool.connect_peer(node).await;
            });
        }
    }

    /// Remove a peer. Any running actor is signalled to shut down gracefully
    /// and awaited (semantics are identical across both layouts).
    pub async fn remove_peer(&self, node: &NodeName) {
        let host = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(entry) = inner.peers.remove(node) {
                inner.peer_order.retain(|n| n != node);
                match entry.state {
                    PeerInternalState::Up { cmd_tx, host, .. } => {
                        let _ = cmd_tx.try_send(ActorRequest::Shutdown);
                        Some(host)
                    }
                    _ => None,
                }
            } else {
                None
            }
        };
        if let Some(h) = host {
            h.await_completion().await;
        }
    }

    /// Number of registered peers (any state).
    pub fn peer_count(&self) -> usize {
        self.inner.lock().unwrap().peers.len()
    }

    /// Snapshot of all registered peers.
    pub fn peers(&self) -> Vec<PeerSnapshot> {
        self.inner.lock().unwrap().snapshot_all()
    }

    /// Count of currently-`Up` peers.
    pub fn healthy_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap()
            .peers
            .values()
            .filter(|e| e.is_up())
            .count()
    }

    // -----------------------------------------------------------------------
    // with_peer
    // -----------------------------------------------------------------------

    /// Run a closure on the named peer's adapter and [`Rpc`] state machine.
    ///
    /// The closure runs inside the peer's actor task. Returns an error if the
    /// peer is not registered or is not currently `Up`.
    ///
    /// The closure must return a `Pin<Box<dyn Future<Output = R> + Send + '_>>`
    /// so the returned future's lifetime can be tied to the `&mut A` and
    /// `&mut Rpc` borrows via HRTB. Use `Box::pin(async move { ... })` at the
    /// call site. Example:
    ///
    /// ```ignore
    /// pool.with_peer(&node, |adapter, rpc| {
    ///     Box::pin(async move { /* use adapter, rpc */ })
    /// }).await?;
    /// ```
    ///
    /// ## Cancellation safety
    ///
    /// Dropping the returned future before it resolves closes the reply
    /// oneshot. The actor still runs the closure to completion (preserving
    /// adapter state consistency); the result is discarded.
    pub async fn with_peer<F, R>(&self, node: &NodeName, f: F) -> Result<R, PoolError>
    where
        F: for<'a> FnOnce(
                &'a mut A,
                &'a mut Rpc,
            ) -> std::pin::Pin<Box<dyn Future<Output = R> + Send + 'a>>
            + Send
            + 'static,
        R: Send + 'static,
    {
        let cmd_tx = {
            let inner = self.inner.lock().unwrap();
            match inner.peers.get(node) {
                Some(PeerEntry {
                    state: PeerInternalState::Up { cmd_tx, .. },
                    ..
                }) => cmd_tx.clone(),
                _ => {
                    return Err(PoolError::NoSuchPeer { node: node.clone() });
                }
            }
        };

        let (reply_tx, reply_rx) = oneshot::channel::<R>();
        let request = make_with_peer_request(f, reply_tx);

        cmd_tx
            .send(request)
            .await
            .map_err(|_| PoolError::NoSuchPeer { node: node.clone() })?;

        reply_rx
            .await
            .map_err(|_| PoolError::NoSuchPeer { node: node.clone() })
    }

    // -----------------------------------------------------------------------
    // fan_out
    // -----------------------------------------------------------------------

    /// Run `op` across every `Up` peer in parallel.
    ///
    /// Snapshot is taken at call time in `NodeName` lexicographic order.
    /// Each `Up` peer receives an independent clone of `op` and runs
    /// concurrently. `per_peer_timeout` is applied per peer.
    pub async fn fan_out<F, R>(
        &self,
        op: F,
        per_peer_timeout: Duration,
    ) -> FanOutResult<R, FanOutError>
    where
        F: for<'a> Fn(
                &'a mut A,
                &'a mut Rpc,
            ) -> std::pin::Pin<Box<dyn Future<Output = R> + Send + 'a>>
            + Send
            + Sync
            + Clone
            + 'static,
        R: Send + 'static,
    {
        let (up_peers, skipped_peers) = {
            let inner = self.inner.lock().unwrap();
            let mut sorted: Vec<NodeName> = inner.peer_order.clone();
            sorted.sort();
            let mut up = Vec::new();
            let mut skipped = Vec::new();
            for node in sorted {
                if let Some(entry) = inner.peers.get(&node) {
                    if entry.is_up() {
                        up.push(node);
                    } else {
                        skipped.push((node.clone(), skip_reason(entry)));
                    }
                }
            }
            (up, skipped)
        };

        let pool = self.clone();
        let mut futs: FuturesUnordered<_> = up_peers
            .iter()
            .map(|node| {
                let node = node.clone();
                let pool = pool.clone();
                let op = op.clone();
                async move {
                    let result = tokio::time::timeout(per_peer_timeout, async {
                        pool.with_peer(&node, move |adapter, rpc| op(adapter, rpc))
                            .await
                    })
                    .await;
                    match result {
                        Ok(Ok(r)) => (node, Ok(r)),
                        Ok(Err(_)) | Err(_) => (node, Err(FanOutError::Timeout)),
                    }
                }
            })
            .collect();

        let mut successes = Vec::new();
        let mut failures = Vec::new();
        while let Some((node, result)) = futs.next().await {
            match result {
                Ok(r) => successes.push((node, r)),
                Err(e) => failures.push((node, e)),
            }
        }

        FanOutResult {
            successes,
            failures,
            skipped: skipped_peers,
        }
    }

    // -----------------------------------------------------------------------
    // Events
    // -----------------------------------------------------------------------

    /// Drain lifecycle events, waiting up to `timeout` for the first event if
    /// none are immediately available.
    pub async fn poll_events(&self, timeout: Duration) -> Vec<PoolEvent> {
        let mut events = Vec::new();

        // Prepend EventsDropped marker if any were lost.
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.events_dropped > 0 {
                let dropped = std::mem::take(&mut inner.events_dropped);
                events.push(PoolEvent::EventsDropped {
                    dropped,
                    at: Instant::now(),
                });
            }
        }

        // Non-blocking drain.
        {
            let mut rx = self.events_rx.lock().unwrap();
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }

        if !events.is_empty() {
            return events;
        }

        // Wait for first event.
        //
        // Poll with periodic yields. Each iteration: lock, try_recv, drop lock,
        // yield. The lock is always released before .await so clippy's
        // await-holding-lock lint is not triggered.
        let maybe_ev = {
            let events_rx = Arc::clone(&self.events_rx);
            tokio::time::timeout(timeout, async move {
                loop {
                    // Try once with the lock held (no .await here).
                    let maybe = {
                        let mut rx = events_rx.lock().unwrap();
                        rx.try_recv().ok()
                    }; // MutexGuard dropped here, before any .await.
                    if let Some(ev) = maybe {
                        return ev;
                    }
                    // Yield to allow the pool's background tasks to enqueue.
                    tokio::task::yield_now().await;
                }
            })
            .await
        };

        if let Ok(ev) = maybe_ev {
            events.push(ev);
            // Drain any additional events that arrived while we were waiting.
            let mut rx = self.events_rx.lock().unwrap();
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }

        events
    }

    /// Subscribe to lifecycle events as a broadcast stream.
    ///
    /// Lagged receivers observe a [`PoolEvent::EventsDropped`] marker when
    /// the broadcast channel's buffer overflows.
    pub fn subscribe_events(&self) -> EventStream {
        let rx = self.inner.lock().unwrap().broadcast_tx.subscribe();
        EventStream { rx }
    }

    // -----------------------------------------------------------------------
    // Shutdown
    // -----------------------------------------------------------------------

    /// Gracefully shut down the pool, awaiting all peer actors and (in
    /// `Multiplexed` layout) all coordinator tasks.
    pub async fn shutdown(self) {
        // Step 1: drain peer entries, signal Shutdown to every Up peer, and
        // collect their host handles to await. Done under the lock.
        let (hosts, coordinators) = {
            let mut inner = self.inner.lock().unwrap();
            let hosts: Vec<PeerHost> = inner
                .peers
                .drain()
                .filter_map(|(_, entry)| match entry.state {
                    PeerInternalState::Up { cmd_tx, host, .. } => {
                        let _ = cmd_tx.try_send(ActorRequest::Shutdown);
                        Some(host)
                    }
                    _ => None,
                })
                .collect();
            // Drain coordinator handles. Dropping each `new_peer_tx` (held
            // inside `CoordinatorHandle`) signals the coordinator to exit
            // its loop after its `FuturesUnordered` drains.
            let coordinators: Vec<CoordinatorHandle> =
                inner.coordinators.drain().map(|(_, h)| h).collect();
            (hosts, coordinators)
        };

        // Step 2: await each peer's actor completion (the actor exits after
        // processing the Shutdown request; for `Multiplexed`, this also
        // means the peer's slot in its coordinator has been released).
        for h in hosts {
            h.await_completion().await;
        }

        // Step 3: await every coordinator's join. By this point every
        // peer-future has completed, so the coordinator's `FuturesUnordered`
        // is empty; the only thing left is for `new_peer_rx.recv()` to
        // observe the dropped sender and return `None`.
        for handle in coordinators {
            // Dropping `new_peer_tx` here closes the channel; the coordinator
            // sees `recv() = None` and returns. Step 1 drained peer command
            // senders, not these.
            drop(handle.new_peer_tx);
            drop(handle.live_count);
            let _ = handle.join.await;
        }
    }

    // -----------------------------------------------------------------------
    // Internal: connection management
    // -----------------------------------------------------------------------

    /// Attempt to connect `node` and spawn its actor task.
    ///
    /// Never holds the inner lock across `.await`. On failure, schedules a
    /// reconnect task after the appropriate delay.
    async fn connect_peer(&self, node: NodeName) {
        // Snapshot what we need without holding the lock.
        let (connector_fut, reconnect_policy) = {
            let inner = self.inner.lock().unwrap();
            let entry = match inner.peers.get(&node) {
                Some(e) => e,
                None => return,
            };
            match &entry.state {
                PeerInternalState::Connecting | PeerInternalState::Reconnecting { .. } => {}
                _ => return,
            }
            let fut = (inner.connector)(&node);
            let policy = entry.reconnect.clone();
            (fut, policy)
        };

        match connector_fut.await {
            Ok(adapter) => {
                self.spawn_peer_task(node, adapter, reconnect_policy).await;
            }
            Err(e) => {
                self.on_connect_failure(&node, e, 1, &reconnect_policy);
            }
        }
    }

    /// Spawn a peer actor (or place it into a multiplexed coordinator),
    /// transition the peer to `Up`, and emit `PeerUp`.
    async fn spawn_peer_task(&self, node: NodeName, adapter: A, _reconnect: ReconnectPolicy) {
        let (cmd_tx, cmd_rx) = mpsc::channel(64);

        let (events_tx, local_caller, layout) = {
            let inner = self.inner.lock().unwrap();
            (
                inner.events_tx.clone(),
                inner.local_caller.clone(),
                inner.layout.clone(),
            )
        };

        // Build a fresh Rpc for this peer connection.
        let rpc = Rpc::new(local_caller, false);
        let actor = PeerActor::new(node.clone(), adapter, rpc, events_tx.clone());

        // Build the per-peer body future once. Both layouts use the same
        // wrapper so panic-to-event and completion-signal semantics are
        // identical regardless of host.
        let (body, completion_rx) = build_peer_body(node.clone(), actor, cmd_rx, events_tx);

        let host = match layout {
            PoolLayout::TaskPerPeer => {
                let join = tokio::spawn(body);
                // Discard the completion oneshot: JoinHandle serves the same
                // role for the TaskPerPeer layout.
                drop(completion_rx);
                PeerHost::OwnTask(join)
            }
            PoolLayout::Multiplexed { peers_per_task } => {
                let coord_id = self.place_into_coordinator(body, peers_per_task).await;
                PeerHost::Coordinator {
                    coord_id,
                    completion_rx,
                }
            }
        };

        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        if let Some(entry) = inner.peers.get_mut(&node) {
            entry.state = PeerInternalState::Up {
                cmd_tx,
                host,
                connected_at: now,
            };
            inner.push_event(PoolEvent::PeerUp {
                node: node.clone(),
                at: now,
            });
        }
        // If the peer was removed while we were connecting, the actor exits
        // when cmd_rx is dropped (its send-side went out of scope above).
        // The host (task or coordinator slot) cleans itself up.
    }

    /// Place a per-peer body future into a multiplexed coordinator.
    ///
    /// Fill-up placement: scans existing coordinators for the first one with
    /// `live_count < peers_per_task` and reuses it; otherwise spawns a new
    /// coordinator. Coordinators stay alive until pool shutdown.
    async fn place_into_coordinator(
        &self,
        body: BoxFuture<'static, ()>,
        peers_per_task: NonZeroUsize,
    ) -> CoordinatorId {
        let max = peers_per_task.get();

        // Step 1: under the inner lock, pick (or create) a coordinator,
        // bump its live_count, and clone its sender. The lock is released
        // before any `.await` (channel sends below).
        let (coord_id, sender) = {
            let mut inner = self.inner.lock().unwrap();

            let chosen = inner
                .coordinators
                .iter()
                .find(|(_, h)| h.live_count.load(Ordering::Relaxed) < max)
                .map(|(id, _)| *id);

            let id = match chosen {
                Some(id) => id,
                None => {
                    let id = CoordinatorId(inner.next_coordinator_id);
                    inner.next_coordinator_id += 1;
                    let live_count = Arc::new(AtomicUsize::new(0));
                    let (new_peer_tx, new_peer_rx) = mpsc::channel::<BoxFuture<'static, ()>>(16);
                    let join = tokio::spawn(run_coordinator(new_peer_rx, live_count.clone()));
                    inner.coordinators.insert(
                        id,
                        CoordinatorHandle {
                            join,
                            new_peer_tx,
                            live_count,
                        },
                    );
                    id
                }
            };

            let handle = inner.coordinators.get(&id).expect("just inserted or found");
            handle.live_count.fetch_add(1, Ordering::Relaxed);
            (id, handle.new_peer_tx.clone())
        };

        // Step 2: send the body to the coordinator. Bounded channel; await
        // is fine. If send fails (would mean the coordinator task exited
        // unexpectedly, which it shouldn't while we hold a handle), undo
        // the load increment so the per-coordinator counter stays accurate.
        if sender.send(body).await.is_err() {
            let inner = self.inner.lock().unwrap();
            if let Some(handle) = inner.coordinators.get(&coord_id) {
                handle.live_count.fetch_sub(1, Ordering::Relaxed);
            }
        }
        coord_id
    }

    /// Handle a connect failure: update state, emit events, schedule retry.
    ///
    /// This is a regular (non-async) fn: all state mutations happen under the
    /// Mutex without crossing `.await`, and retries are launched via
    /// `tokio::spawn`. This keeps the function out of any async state machine
    /// and avoids Send-propagation issues.
    fn on_connect_failure(
        &self,
        node: &NodeName,
        error: ConnectError,
        attempt: u32,
        reconnect: &ReconnectPolicy,
    ) {
        let now = Instant::now();
        let error_str = error.to_string();

        let jitter_rand = {
            let mut inner = self.inner.lock().unwrap();
            sample_jitter_rand(&mut inner.config.jitter_rng)
        };

        let next_state =
            compute_next_state(reconnect, attempt, error_str.clone(), now, jitter_rand);

        let retry_after = {
            let mut inner = self.inner.lock().unwrap();
            if inner.peers.contains_key(node) {
                // Collect events to push before any peer.get_mut borrow.
                let failed_event = PoolEvent::ReconnectFailed {
                    node: node.clone(),
                    attempt,
                    error: error_str.clone(),
                    at: now,
                };

                let (delay_opt, extra_event) = match &next_state {
                    NextState::Reconnecting {
                        attempt: next_attempt,
                        next_try_at,
                        last_error,
                    } => {
                        let delay = next_try_at.saturating_duration_since(Instant::now());
                        let event = PoolEvent::ReconnectAttempt {
                            node: node.clone(),
                            attempt: *next_attempt,
                            at: now,
                        };
                        (
                            Some((delay, *next_attempt, *next_try_at, last_error.clone())),
                            Some(event),
                        )
                    }
                    NextState::Failed => {
                        let event = PoolEvent::ReconnectGaveUp {
                            node: node.clone(),
                            attempts: attempt,
                            at: now,
                        };
                        (None, Some(event))
                    }
                };

                // Now mutate the entry (releases the contains_key borrow).
                let entry = inner.peers.get_mut(node).unwrap();
                entry.failure_count += 1;
                match &next_state {
                    NextState::Reconnecting {
                        attempt: next_attempt,
                        next_try_at,
                        last_error,
                    } => {
                        entry.state = PeerInternalState::Reconnecting {
                            attempt: *next_attempt,
                            next_try_at: *next_try_at,
                            last_error: last_error.clone(),
                        };
                    }
                    NextState::Failed => {
                        entry.state = PeerInternalState::Failed {
                            since: now,
                            last_error: error_str.clone(),
                        };
                    }
                }

                // Push events after the entry borrow is done.
                inner.push_event(failed_event);
                if let Some(ev) = extra_event {
                    inner.push_event(ev);
                }

                delay_opt.map(|(delay, ..)| delay)
            } else {
                None
            }
        };

        if let Some(delay) = retry_after {
            let pool = self.clone();
            let node = node.clone();
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                pool.connect_peer(node).await;
            });
        }
    }
}

// ---------------------------------------------------------------------------
// EventStream: Stream<Item = PoolEvent> backed by broadcast::Receiver
// ---------------------------------------------------------------------------

/// Lifecycle event stream returned by [`Pool::subscribe_events`].
///
/// Backed by `tokio::sync::broadcast`. Lags surface as
/// [`PoolEvent::EventsDropped`] markers.
pub struct EventStream {
    rx: broadcast::Receiver<PoolEvent>,
}

impl futures_util::Stream for EventStream {
    type Item = PoolEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;
        use tokio::sync::broadcast::error::TryRecvError;

        match self.rx.try_recv() {
            Ok(event) => Poll::Ready(Some(event)),
            Err(TryRecvError::Lagged(n)) => Poll::Ready(Some(PoolEvent::EventsDropped {
                dropped: n as usize,
                at: Instant::now(),
            })),
            Err(TryRecvError::Empty) => {
                // Register waker via a yield trick. Tokio broadcast does not
                // expose a poll_recv; we wake immediately and the caller will
                // call us again shortly. For a production-grade stream we'd
                // use a pinned recv future.
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Err(TryRecvError::Closed) => Poll::Ready(None),
        }
    }
}

impl Unpin for EventStream {}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn skip_reason<A: AsyncAdapter>(entry: &PeerEntry<A>) -> SkipReason {
    match &entry.state {
        PeerInternalState::Connecting => SkipReason::Connecting,
        PeerInternalState::Reconnecting {
            attempt,
            next_try_at,
            ..
        } => SkipReason::Reconnecting {
            attempt: *attempt,
            next_try_at: *next_try_at,
        },
        PeerInternalState::Failed { since, .. } => SkipReason::Failed { since: *since },
        PeerInternalState::Up { .. } => unreachable!("skip_reason called on Up peer"),
    }
}

enum NextState {
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        last_error: String,
    },
    Failed,
}

fn compute_next_state(
    policy: &ReconnectPolicy,
    current_attempt: u32,
    last_error: String,
    now: Instant,
    jitter_sample: f32,
) -> NextState {
    match policy {
        ReconnectPolicy::None => NextState::Failed,

        ReconnectPolicy::FixedDelay {
            delay,
            max_attempts,
        } => {
            if let Some(max) = max_attempts
                && current_attempt >= *max
            {
                return NextState::Failed;
            }
            NextState::Reconnecting {
                attempt: current_attempt + 1,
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
                return NextState::Failed;
            }

            let n = current_attempt.saturating_sub(1) as i32;
            let base_nanos = initial.as_nanos() as f64 * (*multiplier as f64).powi(n);
            let max_nanos = max.as_nanos() as f64;
            let capped_nanos = base_nanos.min(max_nanos);

            let jitter_nanos = if *jitter_fraction == 0.0 {
                0.0
            } else {
                *jitter_fraction as f64 * capped_nanos * (jitter_sample as f64 * 2.0 - 1.0)
            };

            let final_nanos = (capped_nanos + jitter_nanos).max(0.0) as u64;
            let delay = Duration::from_nanos(final_nanos);

            NextState::Reconnecting {
                attempt: current_attempt + 1,
                next_try_at: now + delay,
                last_error,
            }
        }
    }
}

fn sample_jitter_rand(rng: &mut Option<Box<dyn rand::RngCore + Send>>) -> f32 {
    match rng {
        Some(r) => rand::Rng::random::<f32>(r.as_mut()),
        None => rand::rng().random(),
    }
}

// ---------------------------------------------------------------------------
// Peer body wrapper
// ---------------------------------------------------------------------------

/// Build the per-peer body future and its completion signal.
///
/// The wrapper:
/// 1. Runs `actor.run(cmd_rx)` inside `AssertUnwindSafe(...).catch_unwind()`.
///    Both layouts use this so a peer panic surfaces as a typed
///    [`PeerDownReason::Panicked`] event and never propagates further.
///    Under `Multiplexed`, this is what preserves per-peer isolation despite
///    the shared coordinator task.
/// 2. After the actor returns (normal exit, adapter close, or caught panic),
///    sends `()` on `completion_tx`. The `oneshot::Receiver<()>` is held by
///    `PeerHost::Coordinator` so `remove_peer` and `shutdown` can await the
///    actor's exit symmetrically across layouts. (For `TaskPerPeer`, the
///    pool discards the receiver and awaits the `JoinHandle` instead.)
fn build_peer_body<A>(
    node: NodeName,
    actor: PeerActor<A>,
    cmd_rx: mpsc::Receiver<ActorRequest<A>>,
    events_tx: mpsc::Sender<PoolEvent>,
) -> (BoxFuture<'static, ()>, oneshot::Receiver<()>)
where
    A: AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
{
    let (completion_tx, completion_rx) = oneshot::channel();
    let body: BoxFuture<'static, ()> = Box::pin(async move {
        // Signal completion via the guard's Drop. This fires when the
        // *future* is dropped (i.e. after `FuturesUnordered` removes it
        // under Multiplexed, or after `tokio::spawn` releases the task
        // under TaskPerPeer) -- strictly after the body's code returns.
        // Keeps `PeerHost::await_completion` semantics symmetric across
        // layouts: when `completion_rx` resolves, the actor's future is
        // truly gone, not just returning.
        let _completion = CompletionGuard(Some(completion_tx));

        let result = AssertUnwindSafe(actor.run(cmd_rx)).catch_unwind().await;
        if let Err(payload) = result {
            let msg = panic_message(&*payload);
            let _ = events_tx.try_send(PoolEvent::PeerDown {
                node,
                reason: PeerDownReason::Panicked(msg),
                at: Instant::now(),
            });
        }
    });
    (body, completion_rx)
}

/// Drop guard that fires the completion oneshot when the per-peer body
/// future is dropped. See [`build_peer_body`].
struct CompletionGuard(Option<oneshot::Sender<()>>);

impl Drop for CompletionGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// Extract a printable message from a panic payload.
///
/// Handles the two common payload types (`&'static str` and `String`); other
/// payload types fall back to a placeholder string. Matches the behaviour
/// most users see in default panic hooks.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}
