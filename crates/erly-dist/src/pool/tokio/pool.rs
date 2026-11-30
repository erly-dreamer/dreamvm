//! Core async connection pool.
//!
//! `Pool<A>` is cheaply cloneable (internal `Arc`); all clones share the
//! same peer set. Peer actors run as tokio tasks (`TaskPerPeer` layout, the
//! default) or in groups under a coordinator task (`Multiplexed` layout).

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::pool::{
    ConnectError, FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState,
    PoolConfig, PoolError, PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};
use crate::rpc::{LocalCaller, Rpc};
use crate::{AsyncAdapter, DFlag};
use ::tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, oneshot};
use erly_symbols::NodeName;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};

use crate::pool::tokio::actor::{ActorRequest, PeerActor, make_with_peer_request};
use crate::pool::tokio::coordinator::{CoordinatorId, run_coordinator};
use crate::pool::tokio::layout::PoolLayout;
use crate::pool::types::sample_jitter;

type Connector<A> = dyn Fn(&NodeName) -> Pin<Box<dyn Future<Output = Result<A, ConnectError>> + Send>>
    + Send
    + Sync;
type LivenessProbeFuture<'a> = Pin<Box<dyn Future<Output = Result<(), ConnectError>> + Send + 'a>>;
type LivenessProbe<A> =
    dyn for<'a> Fn(&'a mut A) -> LivenessProbeFuture<'a> + Send + Sync + 'static;

/// Whole-pool grace period shared by peer, coordinator, and supervisor tasks.
///
/// A single absolute deadline bounds total teardown independently of peer
/// count. Tokio tasks still running at the deadline are aborted.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Internal peer state
// ---------------------------------------------------------------------------

enum PeerInternalState<A: AsyncAdapter> {
    Connecting,
    Up {
        cmd_tx: mpsc::Sender<ActorRequest<A>>,
        /// Teardown signal for this peer's actor. `remove_peer` / `shutdown`
        /// call `notify_one()` here to ask the actor to exit cleanly. The
        /// notify is independent of the bounded command channel, so a full
        /// channel (many queued `with_peer` requests) cannot delay or drop
        /// the signal. See [`crate::pool::tokio::actor::PeerActor::run`].
        shutdown: Arc<::tokio::sync::Notify>,
        host: PeerHost,
        connected_at: Instant,
        /// Generation of the connect attempt that produced this actor,
        /// carried through to the matching [`ExitNotice`]. The supervisor
        /// only acts on a notice whose `epoch` matches the current `Up`
        /// generation -- a stale notice from a prior `Up` (e.g. after a
        /// remove + add cycle for the same `NodeName`) is ignored. See
        /// [`Inner::next_epoch`] for allocation.
        epoch: u64,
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
}

/// How a peer's actor future is hosted on the tokio runtime.
///
/// `TaskPerPeer` layout produces `OwnTask`; `Multiplexed` layout produces
/// `Coordinator`. The shape lets `remove_peer` and `shutdown` await the
/// actor's exit symmetrically across layouts.
enum PeerHost {
    /// `tokio::spawn`'d dedicated task (one per peer).
    OwnTask(::tokio::task::JoinHandle<()>),
    /// Future hosted inside a multiplexed coordinator. `completion_rx`
    /// resolves `Ok` when the wrapped actor future runs to its end (normal
    /// exit, adapter close, or caught panic) and `Err` when the future is
    /// dropped before finishing (its coordinator was aborted).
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
    failure_count: u64,
    reconnect: ReconnectPolicy,
    /// Generation of the connect attempt currently allowed to settle this
    /// entry, or `None` when no attempt is in flight. Only the attempt whose
    /// generation matches may publish `Up` or record a failure, so a stale
    /// attempt (its entry removed and re-added, or a duplicate started while
    /// one was running) cannot settle an entry it does not own.
    attempt: Option<u64>,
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
                last_error,
            } => (
                PeerState::Reconnecting {
                    attempt: *attempt,
                    next_try_at: *next_try_at,
                    last_error: last_error.clone(),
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
    /// Called outside the pool lock, so a connector may use the pool.
    connector: Arc<Connector<A>>,
    /// Optional async health check run before a fresh adapter becomes `Up`.
    liveness_probe: Option<Arc<LivenessProbe<A>>>,
    peer_order: Vec<NodeName>,
    peers: HashMap<NodeName, PeerEntry<A>>,
    events_tx: mpsc::Sender<PoolEvent>,
    broadcast_tx: broadcast::Sender<PoolEvent>,
    events_dropped: usize,
    /// Multiplexed-only: live coordinator tasks. Empty under `TaskPerPeer`.
    coordinators: HashMap<CoordinatorId, CoordinatorHandle>,
    /// Multiplexed-only: monotonically increasing coordinator id source.
    next_coordinator_id: u64,
    /// Monotonically-increasing source of connect-attempt generations. An
    /// attempt's generation guards its publication ([`PeerEntry::attempt`])
    /// and becomes the `Up` epoch the supervisor uses to discard stale
    /// [`ExitNotice`]s. Global within one pool so different `PeerEntry`s
    /// never share a value.
    next_epoch: u64,
    /// Channel each peer-actor wrapper uses to notify the supervisor of its
    /// exit. Cloned into every wrapper at spawn time. `None` after
    /// `shutdown()` has cleared it so the supervisor's `recv()` returns
    /// `None` and the task exits.
    exit_tx: Option<mpsc::UnboundedSender<ExitNotice>>,
    /// `JoinHandle` for the supervisor task spawned at `with_connector`.
    /// Taken (and awaited) by the last step of `shutdown()`; until then a
    /// cancelled shutdown still leaves it to [`Inner`]'s `Drop`.
    supervisor_join: Option<::tokio::task::JoinHandle<()>>,
    /// Whole-pool shutdown owns lifecycle publication after draining peers.
    ///
    /// The supervisor checks this under the same mutex before publishing a
    /// clean actor exit, preventing duplicate disconnect events when actor
    /// completion races the shutdown deadline.
    shutting_down: bool,
    /// Live `JoinHandle`s for connect tasks: the initial attempt spawned by
    /// `add_peer` and each reconnect timer (`sleep(delay)` then
    /// `connect_peer_inner`). Each holds an `Arc<Mutex<Inner<A>>>` clone,
    /// so dropping the last `Pool` handle aborts them (see [`PoolHandle`])
    /// rather than letting a pending sleep or a stalled connector keep
    /// `Inner` alive. `Pool::shutdown` also drains and aborts these: once
    /// peers are drained, the tasks have nothing useful to do.
    ///
    /// Finished entries are pruned before each push, so the vec stays
    /// bounded by the number of peers with an attempt pending.
    connect_tasks: Vec<::tokio::task::JoinHandle<()>>,
}

/// Message sent from a peer-actor wrapper to the pool's supervisor on exit.
///
/// Every actor is launched in the same lock scope that publishes it as `Up`,
/// so the supervisor never sees a notice for an unpublished actor.
///
/// `reason: None` means the actor exited cleanly because it observed the
/// `shutdown` notify armed by `remove_peer` / `shutdown` (or, secondarily,
/// because its command channel was dropped). The supervisor emits
/// `PeerDown { Disconnect }` for it unless whole-pool shutdown already did.
///
/// `reason: Some(_)` means the actor exited because of adapter close,
/// adapter error, or a caught panic. The supervisor transitions the entry
/// (`Up` -> `Reconnecting` / `Failed`), emits `PoolEvent::PeerDown` and the
/// follow-on `ReconnectAttempt` / `ReconnectGaveUp`, and schedules a
/// reconnect timer if the policy permits.
pub(crate) struct ExitNotice {
    pub(crate) node: NodeName,
    /// Per-`Up` generation epoch stamped at wrapper-spawn time. The
    /// supervisor compares against the entry's current `Up.epoch` and
    /// discards the notice if they differ (stale: the original `Up` was
    /// removed and a fresh one took its place before this notice landed).
    pub(crate) epoch: u64,
    pub(crate) reason: Option<PeerDownReason>,
}

/// Pool-side handle to a live multiplexed coordinator task.
///
/// The pool submits new peer futures on `new_peer_tx`, reads `live_count`
/// during placement to decide whether this coordinator still has capacity,
/// and awaits `join` during `shutdown` after dropping the sender.
struct CoordinatorHandle {
    join: ::tokio::task::JoinHandle<()>,
    new_peer_tx: mpsc::UnboundedSender<BoxFuture<'static, ()>>,
    live_count: Arc<AtomicUsize>,
}

impl<A: AsyncAdapter + Send + 'static> Inner<A> {
    /// Publish `event` to both the mpsc and broadcast channels.
    ///
    /// **mpsc channel** (`poll_events`): bounded by `max_pending_events`; an
    /// event that finds the channel full (or a zero cap) is discarded and
    /// counted in `events_dropped`, so the queue keeps the oldest events.
    /// The next `poll_events` call prepends an `EventsDropped` marker so
    /// callers know they missed events.
    ///
    /// **broadcast channel** (`subscribe_events`): lagged subscribers observe
    /// `RecvError::Lagged(n)` on their next `recv` call, which `EventStream`
    /// converts to a `PoolEvent::EventsDropped` marker. A `SendError` here
    /// means there are no active subscribers at this instant, which is fine --
    /// the event is not lost from the mpsc path, and a future subscriber
    /// simply won't see historical events (broadcast channels are not
    /// persistent). We intentionally do not increment `events_dropped` for the
    /// broadcast no-receivers case: the mpsc path is the authoritative
    /// delivery channel; the broadcast is a supplementary "live" channel.
    fn push_event(&mut self, event: PoolEvent) {
        let _ = self.broadcast_tx.send(event.clone());
        if self.config.max_pending_events == 0 || self.events_tx.try_send(event).is_err() {
            self.events_dropped += 1;
        }
    }

    fn snapshot_all(&self) -> Vec<PeerSnapshot> {
        self.peer_order
            .iter()
            .filter_map(|n| self.peers.get(n).map(|e| e.snapshot(n.clone())))
            .collect()
    }

    /// Track a freshly-spawned connect task. Prunes any
    /// already-finished entries before pushing so the vec does not grow
    /// unbounded for long-running pools that churn reconnects.
    ///
    /// Once the pool is shutting down (shutdown started, or the last handle
    /// dropped) the task is aborted instead: a connect task or supervisor
    /// pass that was already running when the abort sweep happened cannot
    /// leave an ownerless retry behind.
    fn track_connect_task(&mut self, handle: ::tokio::task::JoinHandle<()>) {
        if self.shutting_down {
            handle.abort();
            return;
        }
        self.connect_tasks.retain(|h| !h.is_finished());
        self.connect_tasks.push(handle);
    }
}

impl<A: AsyncAdapter + Send + 'static> Drop for Inner<A> {
    /// Abort the supervisor task if it is still alive when `Inner` drops.
    ///
    /// A completed `Pool::shutdown().await` has already taken and joined
    /// `supervisor_join`, so this `Option` is `None` on that path. When the
    /// pool is dropped without shutdown (or a shutdown is cancelled),
    /// [`PoolHandle`]'s `Drop` marks the pool shutting down and aborts the
    /// connect tasks first; once they release their `Arc<Mutex<Inner<A>>>`
    /// clones the strong refcount drops to zero and this `Drop` runs,
    /// aborting the otherwise-orphaned supervisor without waiting for its
    /// `recv` to close. `connect_tasks` is empty here: nothing can be
    /// tracked once shutdown is marked, and a still-tracked task would keep
    /// `Inner` alive. The drain only keeps the invariant local.
    fn drop(&mut self) {
        for h in self.connect_tasks.drain(..) {
            h.abort();
        }
        if let Some(join) = self.supervisor_join.take() {
            join.abort();
        }
    }
}

// ---------------------------------------------------------------------------
// Pool
// ---------------------------------------------------------------------------

/// Async tokio connection pool over [`AsyncAdapter`] implementations.
///
/// Cheaply cloneable via internal `Arc`; clones share the same peer set and
/// event channel.
pub struct Pool<A: AsyncAdapter + Send + 'static> {
    inner: Arc<Mutex<Inner<A>>>,
    events_rx: Arc<AsyncMutex<mpsc::Receiver<PoolEvent>>>,
    /// Shared only by `Pool` clones; pool tasks hold `inner` instead. The
    /// last clone's drop releases it, which runs [`PoolHandle`]'s cleanup
    /// exactly once.
    handle: Arc<PoolHandle<A>>,
}

impl<A: AsyncAdapter + Send + 'static> Clone for Pool<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            events_rx: Arc::clone(&self.events_rx),
            handle: Arc::clone(&self.handle),
        }
    }
}

/// Caller-handle owner shared by every `Pool` clone.
///
/// Dropping the last `Pool` clone drops this, which marks the pool shutting
/// down and aborts the in-flight connect tasks so they release the
/// `Arc<Mutex<Inner<A>>>` clones they hold. Without this, a pending
/// reconnect sleep or a stalled connector would keep `Inner` alive (and
/// `Inner::drop` unreachable). Marking shutdown first makes any task that
/// was past its last await abort its own follow-up retry rather than track
/// it. After a completed `Pool::shutdown` the task list is already empty.
struct PoolHandle<A: AsyncAdapter + Send + 'static>(Arc<Mutex<Inner<A>>>);

impl<A: AsyncAdapter + Send + 'static> Drop for PoolHandle<A> {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.0.lock() {
            inner.shutting_down = true;
            for h in inner.connect_tasks.drain(..) {
                h.abort();
            }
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
    /// It must return an already-live `AsyncAdapter` with the handshake
    /// complete; the pool begins driving it immediately and never performs the
    /// handshake itself. The pool calls it without holding its internal
    /// lock, so the connector may call back into the pool.
    ///
    /// # Panics
    ///
    /// Panics when called outside a Tokio runtime context: the constructor
    /// spawns the pool's supervisor task before returning.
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
        // Tokio channels need a positive capacity. A zero cap keeps nothing
        // in the `poll_events` queue (`push_event` counts every event as
        // dropped); the broadcast buffer still holds one event.
        let capacity = config.max_pending_events.max(1);
        let (events_tx, events_rx) = mpsc::channel(capacity);
        let (broadcast_tx, _) = broadcast::channel(capacity);
        let (exit_tx, exit_rx) = mpsc::unbounded_channel::<ExitNotice>();

        let inner = Inner {
            config,
            layout,
            local_caller,
            connector: Arc::new(move |node| Box::pin(connector(node))),
            liveness_probe: None,
            peer_order: Vec::new(),
            peers: HashMap::new(),
            events_tx,
            broadcast_tx,
            events_dropped: 0,
            coordinators: HashMap::new(),
            next_coordinator_id: 0,
            next_epoch: 0,
            exit_tx: Some(exit_tx),
            supervisor_join: None,
            shutting_down: false,
            connect_tasks: Vec::new(),
        };

        let inner_arc = Arc::new(Mutex::new(inner));

        // Spawn the supervisor task before returning. It holds a `Weak` so
        // the pool can be dropped without keeping it alive; the supervisor
        // exits when its `exit_rx` is closed (every wrapper's clone and the
        // `Inner::exit_tx` slot all dropped) or when its `Weak` upgrade
        // fails (every pool clone dropped).
        let supervisor_weak = Arc::downgrade(&inner_arc);
        let supervisor_join = ::tokio::spawn(run_supervisor::<A>(supervisor_weak, exit_rx));
        inner_arc.lock().unwrap().supervisor_join = Some(supervisor_join);

        Self {
            handle: Arc::new(PoolHandle(Arc::clone(&inner_arc))),
            inner: inner_arc,
            events_rx: Arc::new(AsyncMutex::new(events_rx)),
        }
    }

    /// Attach an async health check for freshly connected adapters.
    ///
    /// The probe runs after every successful connector future, including
    /// reconnects, and before the peer actor is created or
    /// [`PoolEvent::PeerUp`] is emitted. A probe failure drops that adapter
    /// and follows the normal typed connect-failure path (`ReconnectFailed`,
    /// then retry or give up).
    ///
    /// The boxed future may borrow the adapter for its full duration:
    ///
    /// ```
    /// # use erly_dist::pool::tokio::{AsyncAdapter, Pool};
    /// # fn configure<A>(pool: Pool<A>) -> Pool<A>
    /// # where
    /// #     A: AsyncAdapter + Send + 'static,
    /// #     A::Error: Send + Sync + 'static,
    /// # {
    /// pool.with_liveness_probe(|_adapter| Box::pin(async { Ok(()) }))
    /// # }
    /// ```
    pub fn with_liveness_probe<P>(self, probe: P) -> Self
    where
        P: for<'a> Fn(
                &'a mut A,
            )
                -> Pin<Box<dyn Future<Output = Result<(), ConnectError>> + Send + 'a>>
            + Send
            + Sync
            + 'static,
    {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.liveness_probe = Some(Arc::new(probe));
        }
        self
    }

    // -----------------------------------------------------------------------
    // Peer management
    // -----------------------------------------------------------------------

    /// Register a peer. The connection attempt fires asynchronously in a
    /// background task.
    ///
    /// Idempotent: re-arms `Failed` or `Reconnecting` peers; leaves `Up` and
    /// `Connecting` peers alone. A re-armed peer whose previous attempt is
    /// still in flight keeps that attempt rather than starting a second
    /// one. Once [`Pool::shutdown`] has started, this does nothing.
    pub async fn add_peer(&self, node: NodeName) {
        let reconnect = self.inner.lock().unwrap().config.reconnect.clone();
        self.add_peer_with_policy(node, reconnect).await;
    }

    /// Register a peer with a per-peer reconnect policy override.
    pub async fn add_peer_with_policy(&self, node: NodeName, reconnect: ReconnectPolicy) {
        let mut inner = self.inner.lock().unwrap();
        if inner.shutting_down {
            return;
        }
        let should_connect = {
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
                        attempt: None,
                    },
                );
                true
            }
        };

        if should_connect {
            // The task holds `Inner`, not a `Pool` clone, so it never keeps
            // the caller-handle owner alive; tracking it lets the last
            // handle drop (or shutdown) abort a stalled connector.
            let inner_arc = Arc::clone(&self.inner);
            let join = ::tokio::spawn(async move {
                connect_peer_inner(&inner_arc, node, None).await;
            });
            inner.track_connect_task(join);
        }
    }

    /// Remove a peer. Any running actor is signalled to shut down gracefully
    /// and awaited (semantics are identical across both layouts).
    ///
    /// The actor observes the signal between commands, so this waits for a
    /// `with_peer` closure that is already running to finish. The pool puts
    /// no deadline on that wait; wrap the call in a timeout if a closure can
    /// stall. Cancelling the returned future is safe: the peer is already
    /// unregistered and its actor still exits on its own.
    ///
    /// Emits a [`PoolEvent::PeerDown`] with
    /// [`PeerDownReason::Disconnect`](crate::pool::PeerDownReason::Disconnect)
    /// if the peer was `Up` at removal time. Mirrors OTP `net_kernel`'s
    /// `nodedown_reason => disconnect` behaviour: `monitor_nodes/2`
    /// delivers a `nodedown` even when the local node initiates the
    /// teardown. Eventually-consistent: the event is pushed by the
    /// supervisor task after `remove_peer` returns, so a `poll_events`
    /// call immediately after may need a short wait to observe it (as
    /// with every other lifecycle event).
    pub async fn remove_peer(&self, node: &NodeName) {
        let host = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(entry) = inner.peers.remove(node) {
                inner.peer_order.retain(|n| n != node);
                match entry.state {
                    PeerInternalState::Up { shutdown, host, .. } => {
                        // The notify is independent of the command channel's
                        // capacity, so a backlog of queued `with_peer`
                        // requests cannot delay or drop the signal.
                        shutdown.notify_one();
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
    /// Dropping the returned future while it is still waiting for room in the
    /// peer's command queue cancels the call: the closure never runs. Once
    /// the request is queued, dropping the future only closes the reply
    /// channel; the actor still runs the closure to completion (preserving
    /// adapter state consistency) and discards the result.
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
                Some(entry) => {
                    return Err(PoolError::PeerUnavailable {
                        node: node.clone(),
                        state: entry.snapshot(node.clone()).state,
                    });
                }
                None => {
                    return Err(PoolError::NoSuchPeer { node: node.clone() });
                }
            }
        };

        let (reply_tx, reply_rx) = oneshot::channel::<R>();
        let request = make_with_peer_request(f, reply_tx);

        // The peer was registered and `Up` at lookup. A failed send or a
        // dropped reply channel from here means the actor exited between the
        // lookup and now (the peer left mid-call), not that the name was
        // never known -- surface `PeerExited` so the caller can distinguish
        // churn from a stale node name.
        cmd_tx
            .send(request)
            .await
            .map_err(|_| PoolError::PeerExited { node: node.clone() })?;

        reply_rx
            .await
            .map_err(|_| PoolError::PeerExited { node: node.clone() })
    }

    // -----------------------------------------------------------------------
    // fan_out
    // -----------------------------------------------------------------------

    /// Run `op` across every `Up` peer in parallel.
    ///
    /// Snapshot is taken at call time in `NodeName` lexicographic order.
    /// Each `Up` peer receives an independent clone of `op` and runs
    /// concurrently. `per_peer_timeout` is applied per peer.
    ///
    /// When [`PoolConfig::fan_out_wait_connecting`] is `true`, peers that are
    /// `Connecting` at snapshot time are not skipped immediately: each is
    /// given up to `per_peer_timeout` to reach `Up`, after which `op` runs on
    /// it. A connecting peer that does not reach `Up` within the deadline (it
    /// stays connecting, fails to `Reconnecting` / `Failed`, or is removed) is
    /// reported in `skipped` with its then-current [`SkipReason`]. One that
    /// does come up runs `op` within the rest of the same deadline and, if
    /// that runs out, is reported as a [`FanOutError::Timeout`] failure. This
    /// mirrors the blocking pool's `fan_out_wait_connecting` knob. With the
    /// flag `false` (the default), `Connecting` peers are skipped up front.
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
        let (up_peers, connecting_peers, skipped_peers) = {
            let inner = self.inner.lock().unwrap();
            let wait_connecting = inner.config.fan_out_wait_connecting;
            let mut sorted: Vec<NodeName> = inner.peer_order.clone();
            sorted.sort();
            let mut up = Vec::new();
            let mut connecting = Vec::new();
            let mut skipped = Vec::new();
            for node in sorted {
                if let Some(entry) = inner.peers.get(&node) {
                    if entry.is_up() {
                        up.push(node);
                    } else if wait_connecting
                        && matches!(entry.state, PeerInternalState::Connecting)
                    {
                        // Defer the skip decision: this peer gets a chance to
                        // reach `Up` within `per_peer_timeout` below.
                        connecting.push(node);
                    } else {
                        skipped.push((node.clone(), skip_reason(entry)));
                    }
                }
            }
            (up, connecting, skipped)
        };

        // Outcome of one per-peer future. `Skipped` only arises on the
        // wait-connecting path (a deferred peer that never reached `Up`).
        enum Outcome<R> {
            Success(R),
            Failure(FanOutError),
            Skipped(SkipReason),
        }

        let pool = self.clone();
        let dispatch = move |node: NodeName, op: F, wait_for_up: bool| {
            let pool = pool.clone();
            async move {
                // One deadline covers both phases. Running out while waiting
                // for a deferred peer to come up is a skip ("never got to
                // run"); running out inside `op` is a timeout failure ("ran
                // and timed out").
                let deadline = ::tokio::time::Instant::now() + per_peer_timeout;
                if wait_for_up {
                    // Poll for the deferred peer to reach `Up`. A terminal
                    // transition (Reconnecting / Failed / removed) ends the
                    // wait early with a skip.
                    let wait = async {
                        loop {
                            match pool.peer_fanout_state(&node) {
                                PeerFanoutState::Up => return None,
                                PeerFanoutState::Connecting => {
                                    // Light poll cadence: a connect may take
                                    // a while, so sleep briefly rather than
                                    // hot-spinning on yield_now.
                                    ::tokio::time::sleep(Duration::from_millis(2)).await;
                                }
                                PeerFanoutState::Settled(reason) => return Some(reason),
                            }
                        }
                    };
                    match ::tokio::time::timeout_at(deadline, wait).await {
                        Ok(None) => {}
                        Ok(Some(reason)) => return (node, Outcome::Skipped(reason)),
                        Err(_elapsed) => {
                            let reason = match pool.peer_fanout_state(&node) {
                                PeerFanoutState::Settled(reason) => reason,
                                _ => SkipReason::Connecting,
                            };
                            return (node, Outcome::Skipped(reason));
                        }
                    }
                }
                let call = pool.with_peer(&node, move |adapter, rpc| op(adapter, rpc));
                let outcome = match ::tokio::time::timeout_at(deadline, call).await {
                    Ok(Ok(r)) => Outcome::Success(r),
                    // `with_peer` failed to deliver: the peer was either
                    // gone, no longer `Up`, or its actor exited mid-call.
                    // All mean the peer left the usable set between the
                    // snapshot and dispatch -- report as churn, not a
                    // timeout.
                    Ok(Err(
                        PoolError::NoSuchPeer { .. }
                        | PoolError::PeerUnavailable { .. }
                        | PoolError::PeerExited { .. },
                    )) => Outcome::Failure(FanOutError::PeerGone),
                    Err(_elapsed) => Outcome::Failure(FanOutError::Timeout),
                };
                (node, outcome)
            }
        };

        let mut futs: FuturesUnordered<_> = up_peers
            .into_iter()
            .map(|node| dispatch(node, op.clone(), false))
            .chain(
                connecting_peers
                    .into_iter()
                    .map(|node| dispatch(node, op.clone(), true)),
            )
            .collect();

        let mut successes = Vec::new();
        let mut failures = Vec::new();
        let mut skipped = skipped_peers;
        while let Some((node, outcome)) = futs.next().await {
            match outcome {
                Outcome::Success(r) => successes.push((node, r)),
                Outcome::Failure(e) => failures.push((node, e)),
                Outcome::Skipped(reason) => skipped.push((node, reason)),
            }
        }

        FanOutResult {
            successes,
            failures,
            skipped,
        }
    }

    /// Classify a peer for the `fan_out_wait_connecting` poll loop: still
    /// `Connecting` (keep waiting), now `Up` (dispatch), or `Settled` into a
    /// terminal non-`Up` state (skip with the reason).
    fn peer_fanout_state(&self, node: &NodeName) -> PeerFanoutState {
        let inner = self.inner.lock().unwrap();
        match inner.peers.get(node) {
            Some(entry) if entry.is_up() => PeerFanoutState::Up,
            Some(PeerEntry {
                state: PeerInternalState::Connecting,
                ..
            }) => PeerFanoutState::Connecting,
            Some(entry) => PeerFanoutState::Settled(skip_reason(entry)),
            // Removed mid-wait: the peer is no longer a pool member.
            // `SkipReason::Removed` is the accurate signal; `Connecting` was
            // wrong here (the entry is absent, not still connecting).
            None => PeerFanoutState::Settled(SkipReason::Removed),
        }
    }

    // -----------------------------------------------------------------------
    // Events
    // -----------------------------------------------------------------------

    /// Drain lifecycle events, waiting up to `timeout` for the first event if
    /// none are immediately available.
    ///
    /// One call returns at most [`PoolConfig::max_pending_events`] queued
    /// events (at least one), preceded by an [`PoolEvent::EventsDropped`]
    /// marker when events were discarded since the previous drain. Events
    /// published while a call drains are left for the next call.
    pub async fn poll_events(&self, timeout: Duration) -> Vec<PoolEvent> {
        let started = Instant::now();

        // The async receiver mutex lets an empty drain park on `recv`
        // without holding a blocking mutex or repeatedly rescheduling the
        // task. Concurrent pollers intentionally serialize: this is one
        // work-queue receiver, while broadcast subscribers use
        // `subscribe_events`.
        let mut rx = match self.events_rx.try_lock() {
            Ok(rx) => rx,
            Err(_) => match ::tokio::time::timeout(timeout, self.events_rx.lock()).await {
                Ok(rx) => rx,
                Err(_) => return Vec::new(),
            },
        };

        // Do not destructively consume the overflow marker until this poller
        // owns the receiver. A future cancelled while waiting for `events_rx`
        // must leave the marker for the next poller.
        let mut events = Vec::new();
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
        // Bound one batch to the queue's capacity so producers publishing
        // during the drain cannot extend it.
        let limit = rx.max_capacity();
        let mut received = 0;
        while received < limit
            && let Ok(ev) = rx.try_recv()
        {
            events.push(ev);
            received += 1;
        }

        if !events.is_empty() {
            return events;
        }

        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return events;
        }

        // Waits for the first event, then takes whatever else is already
        // queued, up to the same bound.
        let _ = ::tokio::time::timeout(remaining, rx.recv_many(&mut events, limit)).await;
        events
    }

    /// Subscribe to lifecycle events as a broadcast stream.
    ///
    /// Lagged receivers observe a [`PoolEvent::EventsDropped`] marker when
    /// the broadcast channel's buffer overflows.
    pub fn subscribe_events(&self) -> EventStream {
        let rx = self.inner.lock().unwrap().broadcast_tx.subscribe();
        EventStream {
            recv_fut: make_recv_fut(rx),
        }
    }

    // -----------------------------------------------------------------------
    // Shutdown
    // -----------------------------------------------------------------------

    /// Gracefully shut down the pool, awaiting peer actors, coordinator tasks
    /// (under `Multiplexed`), and the supervisor task.
    ///
    /// Shutdown first unregisters every peer, signals each `Up` actor to
    /// exit, and aborts pending connect attempts; from then on
    /// [`Pool::add_peer`] does nothing. The awaits that follow share one
    /// 10-second deadline that starts once those signals are sent. Tokio
    /// tasks still running at the deadline are aborted.
    ///
    /// Returns a [`ShutdownResult`] that partitions the peers that were `Up`
    /// at shutdown time into two buckets: `joined` (the actor finished within
    /// the deadline, whether by observing the signal, on adapter close, or
    /// on a caught panic) and `abandoned` (the actor did not finish before
    /// the deadline, or its host task ended without finishing it).
    ///
    /// Cancelling the returned future part-way leaves the signalled actors
    /// to finish on their own; they are not aborted. Dropping the last pool
    /// handle still aborts the supervisor and connect tasks.
    ///
    /// Emits a [`PoolEvent::PeerDown`] with
    /// [`PeerDownReason::Disconnect`](crate::pool::PeerDownReason::Disconnect)
    /// for every peer that was `Up` at shutdown time. Whole-pool shutdown is
    /// structurally a *series* of per-peer disconnects, so the per-peer
    /// reason is OTP `net_kernel`'s `nodedown_reason => disconnect`
    /// (`monitor_nodes/2` delivers a `nodedown` even when the local node
    /// initiated the teardown; the reason field distinguishes cause). OTP's
    /// whole-node `net_kernel_terminated` reason (the local `net_kernel`
    /// process itself going down) has no direct erly pool analog and is not
    /// emitted here. Callers maintaining a mirror of peer state see the
    /// same lifecycle shape for every peer departure regardless of who
    /// initiated it.
    pub async fn shutdown(self) -> ShutdownResult {
        self.shutdown_with_timeout(SHUTDOWN_TIMEOUT).await
    }

    async fn shutdown_with_timeout(self, shutdown_timeout: Duration) -> ShutdownResult {
        // Step 1: close admission, drain peer entries, signal every Up actor
        // to exit, and collect their host handles (paired with node names
        // for the result) + the coordinator handles. Abort in-flight connect
        // tasks (they have nothing useful to do once peers are gone, and the
        // abort releases the `Arc<Mutex<Inner<A>>>` clones they hold). Done
        // under the lock. The supervisor join stays in `Inner` until step 5
        // so a cancelled shutdown still leaves it to `Inner`'s `Drop`.
        let (up_hosts, coordinators) = {
            let mut inner = self.inner.lock().unwrap();
            inner.shutting_down = true;
            inner.peer_order.clear();
            let up_hosts: Vec<(NodeName, PeerHost)> = inner
                .peers
                .drain()
                .filter_map(|(node, entry)| match entry.state {
                    PeerInternalState::Up { shutdown, host, .. } => {
                        // See `remove_peer`: the notify is independent of the
                        // bounded command-channel capacity.
                        shutdown.notify_one();
                        Some((node, host))
                    }
                    _ => None,
                })
                .collect();
            for (node, _) in &up_hosts {
                inner.push_event(PoolEvent::PeerDown {
                    node: node.clone(),
                    reason: PeerDownReason::Disconnect,
                    at: Instant::now(),
                });
            }
            // Drain coordinator handles. Dropping each `new_peer_tx` (held
            // inside `CoordinatorHandle`) signals the coordinator to exit
            // its loop after its `FuturesUnordered` drains.
            let coordinators: Vec<CoordinatorHandle> =
                inner.coordinators.drain().map(|(_, h)| h).collect();
            for h in inner.connect_tasks.drain(..) {
                h.abort();
            }
            (up_hosts, coordinators)
        };

        let deadline = ::tokio::time::Instant::now() + shutdown_timeout;

        // Step 2: await every peer's actor completion concurrently. The actor
        // exits once it observes the shutdown notify; the wrapper sends its
        // `ExitNotice { reason: None }` to the supervisor before completion
        // fires.
        //
        // Track which actors finished vs whose host ended without finishing
        // them. Under `TaskPerPeer` the `JoinHandle` tells us directly. Under
        // `Multiplexed` the body sends on its completion oneshot as its last
        // step (the actor is wrapped in `catch_unwind`, so a caught panic
        // still finishes the body and surfaces as `PeerDownReason::Panicked`);
        // a closed channel means the body was dropped unfinished.
        let mut completions: FuturesUnordered<BoxFuture<'static, (NodeName, bool)>> =
            FuturesUnordered::new();
        let mut pending_nodes = HashSet::new();
        let mut own_task_aborts = Vec::new();
        for (node, host) in up_hosts {
            pending_nodes.insert(node.clone());
            let completion = match host {
                PeerHost::OwnTask(join) => {
                    own_task_aborts.push((node.clone(), join.abort_handle()));
                    async move { (node, join.await.is_ok()) }.boxed()
                }
                PeerHost::Coordinator { completion_rx, .. } => {
                    async move { (node, completion_rx.await.is_ok()) }.boxed()
                }
            };
            completions.push(completion);
        }

        let mut joined = Vec::new();
        let mut abandoned = Vec::new();
        while !completions.is_empty() {
            let next = ::tokio::time::timeout_at(deadline, completions.next()).await;
            let Ok(Some((node, clean))) = next else {
                break;
            };
            pending_nodes.remove(&node);
            if clean {
                joined.push(node);
            } else {
                abandoned.push(node);
            }
        }
        for (node, abort) in own_task_aborts {
            if pending_nodes.contains(&node) {
                abort.abort();
            }
        }
        abandoned.extend(pending_nodes);
        drop(completions);

        // Step 3: await coordinator joins concurrently within the same
        // deadline. Dropping each sender closes its intake channel. If an
        // abandoned peer still occupies the coordinator, aborting at the
        // deadline releases that peer future and its adapter.
        let mut coordinator_joins: FuturesUnordered<BoxFuture<'static, ()>> =
            FuturesUnordered::new();
        let mut coordinator_aborts = Vec::new();
        for handle in coordinators {
            drop(handle.new_peer_tx);
            drop(handle.live_count);
            coordinator_aborts.push(handle.join.abort_handle());
            coordinator_joins.push(
                async move {
                    let _ = handle.join.await;
                }
                .boxed(),
            );
        }
        while !coordinator_joins.is_empty() {
            match ::tokio::time::timeout_at(deadline, coordinator_joins.next()).await {
                Ok(Some(())) => {}
                Ok(None) => break,
                Err(_) => {
                    for abort in &coordinator_aborts {
                        abort.abort();
                    }
                    break;
                }
            }
        }
        drop(coordinator_joins);

        // Step 4: drop the supervisor's sender held inside `Inner` and take
        // its join handle. Completed wrappers and aborted coordinators
        // release their clones; if an aborting task has not released its
        // clone yet, step 5 still applies the shared deadline to the
        // supervisor.
        let supervisor_join = {
            let mut inner = self.inner.lock().unwrap();
            inner.exit_tx = None;
            inner.supervisor_join.take()
        };

        // Step 5: await the supervisor within the same deadline.
        if let Some(mut join) = supervisor_join
            && ::tokio::time::timeout_at(deadline, &mut join)
                .await
                .is_err()
        {
            join.abort();
            let _ = join.await;
        }

        joined.sort();
        abandoned.sort();
        ShutdownResult {
            joined,
            panicked: Vec::new(),
            abandoned,
        }
    }
}

// ---------------------------------------------------------------------------
// Connection management (free fns, operate on &Arc<Mutex<Inner<A>>>)
// ---------------------------------------------------------------------------
//
// These operate on `Arc<Mutex<Inner<A>>>` rather than a `Pool` so connect
// tasks and the supervisor (which holds only a `Weak`) never keep the
// caller-handle owner alive.

/// Run one connect attempt for `node` and settle its entry.
///
/// `scheduled` is `None` for an initial or re-armed connect, which claims a
/// `Connecting` entry, and the retry time a reconnect timer was scheduled
/// for, which claims only the `Reconnecting` state that scheduled it. A
/// timer left over from a removed entry or from before a re-arm therefore
/// cannot drive the current entry.
///
/// Claims the entry's attempt slot under a fresh generation; returns at once
/// when the entry is gone, in another state, or owned by an attempt in
/// flight. The connector is called after the lock is released and the lock
/// is never held across `.await`. A panic in the connector or liveness
/// probe is caught and settled as a connect failure, so the claim is always
/// released. Only the claiming attempt may publish `Up`
/// ([`spawn_peer_task_inner`]) or record a failure
/// ([`on_connect_failure_inner`]).
async fn connect_peer_inner<A>(
    inner: &Arc<Mutex<Inner<A>>>,
    node: NodeName,
    scheduled: Option<Instant>,
) where
    A: AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
{
    let (connector, liveness_probe, attempt, generation) = {
        let mut inner_g = inner.lock().unwrap();
        let generation = inner_g.next_epoch;
        let Some(entry) = inner_g.peers.get_mut(&node) else {
            return;
        };
        if entry.attempt.is_some() {
            return;
        }
        let attempt = match (scheduled, &entry.state) {
            (None, PeerInternalState::Connecting) => 1,
            (
                Some(scheduled),
                PeerInternalState::Reconnecting {
                    attempt,
                    next_try_at,
                    ..
                },
            ) if *next_try_at == scheduled => *attempt,
            _ => return,
        };
        entry.attempt = Some(generation);
        inner_g.next_epoch += 1;
        (
            Arc::clone(&inner_g.connector),
            inner_g.liveness_probe.clone(),
            attempt,
            generation,
        )
    };

    // Every caller hook (connector factory and future, liveness probe,
    // `negotiated_flags`) runs here, unlocked and under `catch_unwind`.
    let connected = AssertUnwindSafe(async {
        let mut adapter = connector(&node).await?;
        if let Some(probe) = liveness_probe {
            probe(&mut adapter).await?;
        }
        let spawn_negotiated = adapter.negotiated_flags().contains(DFlag::Spawn);
        Ok((adapter, spawn_negotiated))
    })
    .catch_unwind()
    .await
    .unwrap_or_else(|payload| {
        Err(ConnectError::message(format!(
            "connector panicked: {}",
            panic_message(&*payload)
        )))
    });
    let result = connected.and_then(|(adapter, spawn_negotiated)| {
        spawn_peer_task_inner(inner, &node, generation, adapter, spawn_negotiated)
    });
    if let Err(error) = result {
        on_connect_failure_inner(inner, &node, generation, error, attempt);
    }
}

/// Launch the actor for a connected `adapter` and publish the peer as `Up`.
///
/// Launch and publication happen in one lock scope, and only when attempt
/// `generation` still owns the entry; otherwise the adapter is dropped
/// unused. Because the supervisor takes the same lock to process an exit
/// notice, an actor that exits immediately is still seen as the published
/// `Up` generation. Returns `Err` only when the actor could not be hosted,
/// which the caller records as a connect failure.
fn spawn_peer_task_inner<A>(
    inner: &Arc<Mutex<Inner<A>>>,
    node: &NodeName,
    generation: u64,
    adapter: A,
    spawn_negotiated: bool,
) -> Result<(), ConnectError>
where
    A: AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
{
    let mut inner_g = inner.lock().unwrap();
    let owns_entry = !inner_g.shutting_down
        && inner_g
            .peers
            .get(node)
            .is_some_and(|entry| entry.attempt == Some(generation));
    // `exit_tx` is cleared only by shutdown, which has already drained the
    // entries. The adapter drops after the guard (parameters drop after
    // locals), closing the fresh connection outside the lock.
    let (true, Some(exit_tx)) = (owns_entry, inner_g.exit_tx.clone()) else {
        return Ok(());
    };

    // `spawn_negotiated` threads the handshake's negotiated `DFLAG_SPAWN`
    // capability into the state machine so erpc (`spawn_request`) entry
    // points are enabled when -- and only when -- the connection negotiated
    // it. `DFLAG_SPAWN` is mandatory for erpc since OTP 23 (`dist_util.erl`).
    let rpc = Rpc::new(inner_g.local_caller.clone(), spawn_negotiated);
    let actor = PeerActor::new(adapter, rpc);
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let shutdown = Arc::new(::tokio::sync::Notify::new());

    // Both layouts use the same wrapper so panic-to-event and completion
    // semantics are identical regardless of host. `generation` is stamped
    // into the eventual `ExitNotice` so the supervisor can tell a stale
    // notice (from a prior `Up` that has since been removed and re-added)
    // from a current one.
    let (body, completion_rx) = build_peer_body(
        node.clone(),
        generation,
        actor,
        cmd_rx,
        Arc::clone(&shutdown),
        exit_tx,
    );

    let host = match inner_g.layout.clone() {
        PoolLayout::TaskPerPeer => {
            // `JoinHandle` serves as the completion signal for this layout.
            drop(completion_rx);
            PeerHost::OwnTask(::tokio::spawn(body))
        }
        PoolLayout::Multiplexed { peers_per_task } => {
            let coord_id = match place_into_coordinator_inner(&mut inner_g, body, peers_per_task) {
                Ok(coord_id) => coord_id,
                Err(body) => {
                    // Drop the unpolled body (and the caller's adapter in
                    // it) outside the lock.
                    drop(inner_g);
                    drop(body);
                    return Err(ConnectError::message("multiplexed coordinator task exited"));
                }
            };
            PeerHost::Coordinator {
                coord_id,
                completion_rx,
            }
        }
    };

    let now = Instant::now();
    let entry = inner_g.peers.get_mut(node).expect("attempt owner checked");
    entry.attempt = None;
    entry.state = PeerInternalState::Up {
        cmd_tx,
        shutdown,
        host,
        connected_at: now,
        epoch: generation,
    };
    inner_g.push_event(PoolEvent::PeerUp {
        node: node.clone(),
        at: now,
    });
    Ok(())
}

/// Place a per-peer body future into a multiplexed coordinator.
///
/// Fill-up placement: scans existing coordinators for the first one with
/// `live_count < peers_per_task` and reuses it; otherwise spawns a new
/// coordinator. Coordinators stay alive until pool shutdown. Runs under the
/// pool lock: the intake channel is unbounded (admissions are already
/// bounded by `live_count`), so the hand-off never waits.
///
/// Returns the body unpolled when the chosen coordinator's task has exited
/// (only possible while the runtime itself shuts down); that coordinator's
/// handle is removed.
fn place_into_coordinator_inner<A>(
    inner_g: &mut Inner<A>,
    body: BoxFuture<'static, ()>,
    peers_per_task: NonZeroUsize,
) -> Result<CoordinatorId, BoxFuture<'static, ()>>
where
    A: AsyncAdapter + Send + 'static,
{
    let max = peers_per_task.get();
    let chosen = inner_g
        .coordinators
        .iter()
        .find(|(_, h)| h.live_count.load(Ordering::Relaxed) < max)
        .map(|(id, _)| *id);

    let id = match chosen {
        Some(id) => id,
        None => {
            let id = CoordinatorId(inner_g.next_coordinator_id);
            inner_g.next_coordinator_id += 1;
            let live_count = Arc::new(AtomicUsize::new(0));
            // Unbounded, yet never holds more than `peers_per_task` bodies:
            // each send follows a `live_count` reservation below that cap.
            let (new_peer_tx, new_peer_rx) = mpsc::unbounded_channel::<BoxFuture<'static, ()>>();
            let join = ::tokio::spawn(run_coordinator(new_peer_rx, live_count.clone()));
            inner_g.coordinators.insert(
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

    let handle = inner_g
        .coordinators
        .get(&id)
        .expect("just inserted or found");
    handle.live_count.fetch_add(1, Ordering::Relaxed);
    if let Err(mpsc::error::SendError(body)) = handle.new_peer_tx.send(body) {
        inner_g.coordinators.remove(&id);
        return Err(body);
    }
    Ok(id)
}

/// Handle a connect failure: update state, emit events, schedule retry.
///
/// Acts only while attempt `generation` still owns the entry: a stale
/// attempt (its entry removed and re-added) leaves the current entry alone.
/// The retry follows the entry's current reconnect policy.
///
/// This is a regular (non-async) fn: all state mutations happen under the
/// `Mutex` without crossing `.await`, and retries are launched via
/// `tokio::spawn`.
fn on_connect_failure_inner<A>(
    inner: &Arc<Mutex<Inner<A>>>,
    node: &NodeName,
    generation: u64,
    error: ConnectError,
    attempt: u32,
) where
    A: AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
{
    let now = Instant::now();
    let failure = PeerFailure::Connect(error.clone());

    let mut inner_g = inner.lock().unwrap();
    let jitter_rand = sample_jitter(inner_g.config.jitter_seed, node, attempt);
    let Some(entry) = inner_g.peers.get_mut(node) else {
        return;
    };
    if entry.attempt != Some(generation) {
        return;
    }
    entry.attempt = None;
    entry.failure_count = entry.failure_count.saturating_add(1);
    let next_state =
        compute_next_state(&entry.reconnect, attempt, failure.clone(), now, jitter_rand);

    let failed_event = PoolEvent::ReconnectFailed {
        node: node.clone(),
        attempt,
        error,
        at: now,
    };

    let (retry_after, extra_event) = match next_state {
        NextState::Reconnecting {
            attempt: next_attempt,
            next_try_at,
            last_error,
        } => {
            entry.state = PeerInternalState::Reconnecting {
                attempt: next_attempt,
                next_try_at,
                last_error,
            };
            let event = PoolEvent::ReconnectAttempt {
                node: node.clone(),
                attempt: next_attempt,
                at: now,
            };
            (
                Some((
                    next_try_at.saturating_duration_since(Instant::now()),
                    next_try_at,
                )),
                event,
            )
        }
        NextState::Failed => {
            entry.state = PeerInternalState::Failed {
                since: now,
                last_error: failure,
            };
            let event = PoolEvent::ReconnectGaveUp {
                node: node.clone(),
                attempts: attempt,
                at: now,
            };
            (None, event)
        }
    };

    inner_g.push_event(failed_event);
    inner_g.push_event(extra_event);

    if let Some((delay, scheduled)) = retry_after {
        let inner_clone = Arc::clone(inner);
        let node = node.clone();
        let join = ::tokio::spawn(async move {
            ::tokio::time::sleep(delay).await;
            connect_peer_inner(&inner_clone, node, Some(scheduled)).await;
        });
        // Register while the transition guard is still held. `spawn` only
        // schedules the timer; it does not synchronously poll it.
        inner_g.track_connect_task(join);
    }
}

/// Handle an after-`Up` peer exit (adapter close, error, or caught panic).
///
/// Mirrors [`on_connect_failure_inner`]'s shape (state transition, event
/// emission, reconnect scheduling) but starts from a peer that was `Up`
/// rather than `Connecting` / `Reconnecting`. Called by the supervisor task
/// for every [`ExitNotice`] whose `reason` is `Some(_)`.
///
/// The attempt counter resets to `1` for the first reconnect after a `Up`
/// loss (matching the connect-failure-after-handshake behaviour: each
/// fresh disconnect starts its own backoff sequence). `entry.failure_count`
/// is incremented for observability.
fn on_peer_exit_inner<A>(
    inner: &Arc<Mutex<Inner<A>>>,
    node: NodeName,
    notice_epoch: u64,
    reason: PeerDownReason,
) where
    A: AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
{
    let now = Instant::now();
    let failure = PeerFailure::Down(reason.clone());

    let mut inner_g = inner.lock().unwrap();
    let jitter_rand = sample_jitter(inner_g.config.jitter_seed, &node, 1);
    let Some(entry) = inner_g.peers.get_mut(&node) else {
        return;
    };
    // Only transition if the entry is still `Up` AND the notice's epoch
    // matches the current generation. If the entry was removed and
    // re-added (or transitioned by a sibling supervisor pass), the
    // notice is stale and must be ignored -- otherwise we would tear
    // down a freshly-healthy peer with a spurious `PeerDown`.
    match &entry.state {
        PeerInternalState::Up { epoch, .. } if *epoch == notice_epoch => {}
        _ => return,
    }

    let reconnect = entry.reconnect.clone();
    entry.failure_count = entry.failure_count.saturating_add(1);
    let next_state = compute_next_state(&reconnect, 1, failure.clone(), now, jitter_rand);

    let (new_state, retry_after, follow_event) = match &next_state {
        NextState::Reconnecting {
            attempt,
            next_try_at,
            last_error,
        } => {
            let delay = next_try_at.saturating_duration_since(Instant::now());
            (
                PeerInternalState::Reconnecting {
                    attempt: *attempt,
                    next_try_at: *next_try_at,
                    last_error: last_error.clone(),
                },
                Some((delay, *next_try_at)),
                PoolEvent::ReconnectAttempt {
                    node: node.clone(),
                    attempt: *attempt,
                    at: now,
                },
            )
        }
        NextState::Failed => (
            PeerInternalState::Failed {
                since: now,
                last_error: failure,
            },
            None,
            PoolEvent::ReconnectGaveUp {
                node: node.clone(),
                attempts: 1,
                at: now,
            },
        ),
    };
    entry.state = new_state;

    // Push events after the entry mutation completes.
    inner_g.push_event(PoolEvent::PeerDown {
        node: node.clone(),
        reason,
        at: now,
    });
    inner_g.push_event(follow_event);

    if let Some((delay, scheduled)) = retry_after {
        let inner_clone = Arc::clone(inner);
        let join = ::tokio::spawn(async move {
            ::tokio::time::sleep(delay).await;
            connect_peer_inner(&inner_clone, node, Some(scheduled)).await;
        });
        // Register while the transition guard is still held. `spawn` only
        // schedules the timer; it does not synchronously poll it.
        inner_g.track_connect_task(join);
    }
}

/// Supervisor task: drains exit notices from peer-actor wrappers and
/// dispatches them to [`on_peer_exit_inner`] (for exits with a reason).
///
/// Holds a `Weak` so a dropped pool tears it down cleanly even if some
/// reconnect-timer task keeps the `Inner` strong refcount alive briefly.
async fn run_supervisor<A>(
    inner_weak: Weak<Mutex<Inner<A>>>,
    mut exit_rx: mpsc::UnboundedReceiver<ExitNotice>,
) where
    A: AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
{
    while let Some(ExitNotice {
        node,
        epoch,
        reason,
    }) = exit_rx.recv().await
    {
        let Some(inner_arc) = inner_weak.upgrade() else {
            // Pool dropped; no state left to mutate. Exit.
            return;
        };
        let Some(reason) = reason else {
            // Clean shutdown (peer observed the `shutdown` notify armed by
            // `remove_peer` / `shutdown`, or its command channel closed). The
            // `remove_peer` / pool-shutdown path has already removed the
            // entry, so no state transition is needed -- but we still emit
            // a `PoolEvent::PeerDown { reason: Disconnect }` so callers
            // mirroring peer state see the same lifecycle shape for every
            // peer departure regardless of who initiated it. Matches OTP
            // `net_kernel:monitor_nodes`, which delivers `nodedown` with
            // reason `disconnect` when the local node calls
            // `net_kernel:disconnect/1`.
            //
            // Epoch guard (same discipline as `on_peer_exit_inner`): a
            // `remove_peer(node)` immediately followed by `add_peer(node)`
            // can re-insert a fresh entry that has already reached `Up`
            // (under a new epoch) before this stale clean-shutdown notice is
            // processed. Emitting `Disconnect` then would be a spurious
            // `PeerDown` for that freshly-healthy peer -- a caller
            // mirroring state would mark a live peer as down.
            //
            // Suppress notices whose slot is already held by a different
            // `Up` generation. A generation with no current entry, or with a
            // fresh re-add still connecting, still describes a real
            // departure (every actor was published as `Up` at launch).
            let now = Instant::now();
            let mut inner = inner_arc.lock().unwrap();
            if inner.shutting_down {
                continue;
            }
            let current_up_epoch = match inner.peers.get(&node) {
                Some(PeerEntry {
                    state: PeerInternalState::Up { epoch: e, .. },
                    ..
                }) => Some(*e),
                _ => None,
            };
            if emit_clean_disconnect(current_up_epoch, epoch) {
                inner.push_event(PoolEvent::PeerDown {
                    node,
                    reason: PeerDownReason::Disconnect,
                    at: now,
                });
            }
            continue;
        };
        on_peer_exit_inner(&inner_arc, node, epoch, reason);
    }
}

// ---------------------------------------------------------------------------
// EventStream: Stream<Item = PoolEvent> backed by broadcast::Receiver
// ---------------------------------------------------------------------------

/// Output type of the `recv` future stored in [`EventStream`]: the receive
/// result plus the receiver, threaded back out so the caller can re-arm
/// without keeping a `&mut` reference alive across the `.await`.
type RecvFutOutput = (
    Result<PoolEvent, ::tokio::sync::broadcast::error::RecvError>,
    broadcast::Receiver<PoolEvent>,
);

/// Boxed recv future. Ownership of the `Receiver` lives inside the future
/// and is returned via [`RecvFutOutput`] on completion.
type RecvFut = std::pin::Pin<Box<dyn std::future::Future<Output = RecvFutOutput> + Send>>;

/// Lifecycle event stream returned by [`Pool::subscribe_events`].
///
/// Backed by `tokio::sync::broadcast`. Lags surface as
/// [`PoolEvent::EventsDropped`] markers.
pub struct EventStream {
    /// In-flight async `recv` future. The `Receiver` is threaded through
    /// the future as `(result, rx)` so ownership can be recovered after each
    /// poll without borrowing from `self` across an await point.
    ///
    /// The pattern mirrors `tokio_stream::wrappers::BroadcastStream`: build
    /// `Box::pin(async move { let r = rx.recv().await; (r, rx) })`, poll it
    /// to completion to get the result and the receiver back, then build a
    /// fresh future for the next item. This avoids the busy-spin that results
    /// from registering `cx.waker().wake_by_ref()` and returning
    /// `Poll::Pending` every time the channel is momentarily empty -- the
    /// waker registered inside `recv().await` fires only when a new item or
    /// a close arrives.
    recv_fut: RecvFut,
}

/// Build an owned async future that drives one `recv` call on `rx` and
/// returns both the result and the receiver so `EventStream` can recover
/// ownership after polling.
fn make_recv_fut(mut rx: broadcast::Receiver<PoolEvent>) -> RecvFut {
    Box::pin(async move {
        let result = rx.recv().await;
        (result, rx)
    })
}

impl futures_util::Stream for EventStream {
    type Item = PoolEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use ::tokio::sync::broadcast::error::RecvError;
        use std::task::Poll;

        match self.recv_fut.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready((result, rx)) => {
                // Immediately arm the next future so `EventStream` is ready
                // to receive the following item without an extra `poll_next`
                // call to re-arm.
                self.recv_fut = make_recv_fut(rx);
                match result {
                    Ok(event) => Poll::Ready(Some(event)),
                    Err(RecvError::Lagged(n)) => Poll::Ready(Some(PoolEvent::EventsDropped {
                        dropped: n as usize,
                        at: Instant::now(),
                    })),
                    Err(RecvError::Closed) => Poll::Ready(None),
                }
            }
        }
    }
}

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

/// Decide whether a clean-shutdown [`ExitNotice`] (`reason: None`) should
/// still emit a `PoolEvent::PeerDown { reason: Disconnect }`.
///
/// `current_up_epoch` is `Some(epoch)` when an entry for the node currently
/// exists *and* is `Up` (carrying that generation's epoch); `None` when the
/// node has no entry or its entry is not yet `Up` (e.g. a re-add still
/// `Connecting`). `notice_epoch` is the epoch the clean-shutdown notice
/// belongs to.
///
/// The notice is suppressed when a *different* `Up` generation already holds
/// the slot: that is the `remove_peer` + `add_peer` race where a `PeerDown`
/// would mark the fresh connection down. See the call site in
/// [`run_supervisor`] for the full rationale.
fn emit_clean_disconnect(current_up_epoch: Option<u64>, notice_epoch: u64) -> bool {
    !matches!(current_up_epoch, Some(e) if e != notice_epoch)
}

/// Classification of a peer during the `fan_out_wait_connecting` poll loop.
enum PeerFanoutState {
    /// The peer reached `Up`; dispatch the closure.
    Up,
    /// Still connecting; keep waiting (bounded by the per-peer timeout).
    Connecting,
    /// Transitioned to a terminal non-`Up` state (or was removed); skip it
    /// with this reason.
    Settled(SkipReason),
}

enum NextState {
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
                return NextState::Failed;
            }

            let n = i32::try_from(current_attempt.saturating_sub(1)).unwrap_or(i32::MAX);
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
                attempt: current_attempt.saturating_add(1),
                next_try_at: now + delay,
                last_error,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Peer body wrapper
// ---------------------------------------------------------------------------

/// Build the per-peer body future and its completion signal.
///
/// The wrapper:
/// 1. Runs `actor.run(cmd_rx, shutdown)` inside
///    `AssertUnwindSafe(...).catch_unwind()`. Both layouts use this so a peer
///    panic surfaces as a typed [`PeerDownReason::Panicked`] event and never
///    propagates further. Under `Multiplexed`, this is what preserves
///    per-peer isolation despite the shared coordinator task.
/// 2. After the actor returns (normal exit, adapter close, or caught panic)
///    and its adapter has dropped, sends the [`ExitNotice`] and then `()` on
///    the completion channel. The `oneshot::Receiver<()>` is held by
///    `PeerHost::Coordinator` so `remove_peer` and `shutdown` can await the
///    actor's exit symmetrically across layouts; a body dropped before it
///    finishes closes the channel instead. (For `TaskPerPeer`, the pool
///    discards the receiver and awaits the `JoinHandle`.)
fn build_peer_body<A>(
    node: NodeName,
    epoch: u64,
    actor: PeerActor<A>,
    cmd_rx: mpsc::Receiver<ActorRequest<A>>,
    shutdown: Arc<::tokio::sync::Notify>,
    exit_tx: mpsc::UnboundedSender<ExitNotice>,
) -> (BoxFuture<'static, ()>, oneshot::Receiver<()>)
where
    A: AsyncAdapter + Send + 'static,
    A::Error: Send + Sync + 'static,
{
    let (completion_tx, completion_rx) = oneshot::channel();
    let body: BoxFuture<'static, ()> = Box::pin(async move {
        let result = AssertUnwindSafe(actor.run(cmd_rx, shutdown))
            .catch_unwind()
            .await;
        let reason: Option<PeerDownReason> = match result {
            // Actor returned normally with its exit reason (`None` when it
            // observed the shutdown notify or its command channel closed).
            Ok(maybe) => maybe,
            // Caught panic. Synthesise a `Panicked` reason from the payload.
            Err(payload) => Some(PeerDownReason::Panicked(panic_message(&*payload))),
        };
        // `let _ = ...` because the supervisor task may already be gone
        // (pool shutting down).
        let _ = exit_tx.send(ExitNotice {
            node,
            epoch,
            reason,
        });
        // Under `TaskPerPeer` nobody listens; the `JoinHandle` reports it.
        let _ = completion_tx.send(());
    });
    (body, completion_rx)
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

#[cfg(test)]
mod tests {
    use super::{NextState, Pool, PoolLayout, compute_next_state, emit_clean_disconnect};
    use crate::pool::{
        ConnectError, PeerDownReason, PeerFailure, PoolConfig, PoolEvent, ReconnectPolicy,
    };
    use crate::rpc::LocalCaller;
    use crate::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError};
    use erly_symbols::NodeName;
    use futures_util::StreamExt as _;
    use std::future::Future as _;
    use std::num::NonZeroUsize;
    use std::task::{Context, Poll, Waker};
    use std::time::{Duration, Instant};

    #[derive(Debug)]
    struct DummyError;
    impl std::fmt::Display for DummyError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("dummy")
        }
    }
    impl std::error::Error for DummyError {}

    struct IdleAdapter;
    impl AsyncAdapter for IdleAdapter {
        type Error = DummyError;
        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }
        fn enqueue(&mut self, _msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            Ok(())
        }
        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }
        fn pending_write_bytes(&self) -> usize {
            0
        }
        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            std::future::pending().await
        }
        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    fn test_local_caller() -> LocalCaller {
        LocalCaller::try_from_raw(NodeName::parse("erly@127.0.0.1").unwrap(), 1).unwrap()
    }

    #[::tokio::test]
    async fn cancelled_poll_waiting_for_receiver_preserves_dropped_marker() {
        let pool = Pool::with_connector(
            PoolConfig::default(),
            test_local_caller(),
            PoolLayout::TaskPerPeer,
            |_node| futures_util::future::ready(Ok::<IdleAdapter, ConnectError>(IdleAdapter)),
        );

        let held_rx = pool.events_rx.lock().await;
        pool.inner.lock().unwrap().events_dropped = 3;

        let mut contender = Box::pin(pool.poll_events(Duration::from_secs(1)));
        let mut context = Context::from_waker(Waker::noop());
        assert!(
            matches!(contender.as_mut().poll(&mut context), Poll::Pending),
            "contending poll must wait for the receiver mutex"
        );
        drop(contender);

        assert_eq!(
            pool.inner.lock().unwrap().events_dropped,
            3,
            "cancelling before receiver ownership must preserve the marker"
        );
        drop(held_rx);

        let events = pool.poll_events(Duration::ZERO).await;
        assert!(
            matches!(
                events.as_slice(),
                [PoolEvent::EventsDropped { dropped: 3, .. }]
            ),
            "the next poll must observe the preserved marker, got {events:?}"
        );

        let _ = pool.shutdown().await;
    }

    async fn assert_shutdown_bounds_non_terminating_peer(layout: PoolLayout) {
        let pool = Pool::with_connector(
            PoolConfig {
                reconnect: ReconnectPolicy::None,
                ..PoolConfig::default()
            },
            test_local_caller(),
            layout,
            |_node| futures_util::future::ready(Ok::<IdleAdapter, ConnectError>(IdleAdapter)),
        );
        let stuck = NodeName::parse("stuck-shutdown@localhost").unwrap();
        let healthy = NodeName::parse("healthy-shutdown@localhost").unwrap();
        let mut events = pool.subscribe_events();
        pool.add_peer(stuck.clone()).await;
        pool.add_peer(healthy.clone()).await;
        ::tokio::time::timeout(Duration::from_secs(1), async {
            while pool.healthy_count() != 2 {
                ::tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both test peers should connect");

        let (started_tx, started_rx) = ::tokio::sync::oneshot::channel();
        let pool_for_call = pool.clone();
        let stuck_for_call = stuck.clone();
        let call = ::tokio::spawn(async move {
            pool_for_call
                .with_peer(&stuck_for_call, move |_adapter, _rpc| {
                    Box::pin(async move {
                        let _ = started_tx.send(());
                        std::future::pending::<()>().await;
                    })
                })
                .await
        });
        started_rx
            .await
            .expect("stuck with_peer operation should start");

        let result = pool.shutdown_with_timeout(Duration::from_millis(250)).await;

        assert_eq!(result.joined, vec![healthy.clone()]);
        assert_eq!(result.abandoned, vec![stuck.clone()]);

        let mut disconnects = Vec::new();
        while disconnects.len() < 2 {
            let event = ::tokio::time::timeout(Duration::from_millis(50), events.next())
                .await
                .expect("shutdown events should already be queued")
                .expect("event stream should contain shutdown transitions");
            if let PoolEvent::PeerDown {
                node,
                reason: PeerDownReason::Disconnect,
                ..
            } = event
            {
                disconnects.push(node);
            }
        }
        disconnects.sort();
        assert_eq!(disconnects, vec![healthy.clone(), stuck.clone()]);
        assert!(
            ::tokio::time::timeout(Duration::from_millis(50), async {
                loop {
                    if matches!(
                        events.next().await,
                        Some(PoolEvent::PeerDown {
                            reason: PeerDownReason::Disconnect,
                            ..
                        })
                    ) {
                        return;
                    }
                }
            })
            .await
            .is_err(),
            "whole-pool shutdown must publish one disconnect per drained peer"
        );

        assert!(
            ::tokio::time::timeout(Duration::from_millis(100), call)
                .await
                .expect("aborted peer call should resolve")
                .expect("peer caller task should not panic")
                .is_err(),
            "aborted peer call should report that its actor exited"
        );
    }

    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_bounds_non_terminating_peer_task_per_peer() {
        assert_shutdown_bounds_non_terminating_peer(PoolLayout::TaskPerPeer).await;
    }

    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_bounds_non_terminating_peer_multiplexed() {
        assert_shutdown_bounds_non_terminating_peer(PoolLayout::Multiplexed {
            peers_per_task: NonZeroUsize::new(4).unwrap(),
        })
        .await;
    }

    /// The normal clean-removal case: no entry holds the slot when the
    /// notice is processed, so the departure is emitted.
    #[test]
    fn clean_disconnect_emits_when_no_current_up_entry() {
        assert!(emit_clean_disconnect(None, 7));
    }

    /// The `remove_peer` + `add_peer` race where the fresh connection has
    /// already reached `Up` under a new epoch: the stale notice must be
    /// suppressed so the live peer is not marked down.
    #[test]
    fn clean_disconnect_suppressed_when_fresh_up_generation_present() {
        assert!(!emit_clean_disconnect(Some(8), 7));
    }

    /// Defensive: a same-generation `Up` entry still emits (the notice
    /// describes that exact generation's clean shutdown).
    #[test]
    fn clean_disconnect_emits_when_same_generation_still_up() {
        assert!(emit_clean_disconnect(Some(7), 7));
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
            NextState::Reconnecting { attempt, .. } => assert_eq!(attempt, u32::MAX),
            NextState::Failed => panic!("unlimited retries should keep reconnecting"),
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
            NextState::Reconnecting {
                attempt,
                next_try_at,
                ..
            } => {
                assert_eq!(attempt, u32::MAX);
                // An exponent past `i32::MAX` must stay at the cap, not wrap
                // negative and collapse the delay.
                assert_eq!(next_try_at - now, Duration::from_secs(1));
            }
            NextState::Failed => panic!("unlimited retries should keep reconnecting"),
        }
    }
}
