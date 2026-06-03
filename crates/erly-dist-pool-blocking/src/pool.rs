//! Core pool implementation.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_erldist::{Adapter, DistEvent, NodeDownReason};
use erly_symbols::NodeName;
use rand::{Rng as _, SeedableRng as _};

use crate::error::{ConnectError, PoolError};
use crate::types::{
    FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig, PoolEvent, ReconnectPolicy,
    SkipReason,
};

// ---------------------------------------------------------------------------
// Internal per-peer state
// ---------------------------------------------------------------------------

enum InternalState<A> {
    /// Peer registered; initial connection attempt pending.
    Connecting,
    /// Connected and healthy; holds the live adapter.
    ///
    /// `last_activity` is the most recent time an inbound event (tick, message,
    /// or a successful liveness probe) was observed from this peer; the
    /// periodic liveness probe uses it to decide when the peer has gone silent.
    Up {
        adapter: A,
        connected_at: Instant,
        last_activity: Instant,
    },
    /// Disconnected; will retry at `next_try_at`.
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        last_error: String,
    },
    /// Terminal: no further reconnects.
    Failed { since: Instant, last_error: String },
}

struct PeerEntry<A> {
    state: InternalState<A>,
    failure_count: u32,
}

impl<A> PeerEntry<A> {
    fn new_connecting() -> Self {
        Self {
            state: InternalState::Connecting,
            failure_count: 0,
        }
    }

    fn snapshot(&self, node: NodeName) -> PeerSnapshot {
        let (state, connected_at) = match &self.state {
            InternalState::Connecting => (PeerState::Connecting, None),
            InternalState::Up { connected_at, .. } => (PeerState::Up, Some(*connected_at)),
            InternalState::Reconnecting {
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
            InternalState::Failed { since, last_error } => (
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
// Pool
// ---------------------------------------------------------------------------

/// A connection pool for `erly-erldist` adapters, keyed by [`NodeName`].
///
/// Generic over any [`Adapter`] implementation. The pool owns per-peer
/// connection lifecycle, reconnect policy, lifecycle event emission, and a
/// fan-out primitive. It is blocking and tick-driven: the consumer calls
/// [`Pool::tick`] from their event loop to drive state transitions and
/// collect [`PoolEvent`]s.
///
/// `Pool<A>: Send` when `A: Send`. `Pool<A>: !Sync` -- concurrent `get` and
/// `tick` would race on the internal state map.
///
/// See `docs/crates/erly-dist-pool-blocking.md` for scope, design rationale, and
/// composability notes with `erly-anchor`.
pub struct Pool<A: Adapter> {
    config: PoolConfig,
    #[allow(clippy::type_complexity)]
    connector: Box<dyn FnMut(&NodeName) -> Result<A, ConnectError>>,
    /// Optional liveness probe run on a freshly-connected adapter before it is
    /// declared `Up`. `None` disables verification. See
    /// [`Pool::with_liveness_probe`].
    #[allow(clippy::type_complexity)]
    liveness_probe: Option<Box<dyn FnMut(&mut A) -> Result<(), ConnectError>>>,
    /// When set, the pool runs [`liveness_probe`](Self::liveness_probe) on an
    /// `Up` peer that has produced no inbound traffic for at least this long,
    /// catching a silently-wedged peer before `net_ticktime` would. No effect
    /// without a probe. See [`Pool::with_liveness_probe_interval`].
    liveness_probe_interval: Option<Duration>,
    /// Stable insertion-order list of node names.
    peer_order: Vec<NodeName>,
    peers: HashMap<NodeName, PeerEntry<A>>,
    pending_events: Vec<PoolEvent>,
    /// Count of events dropped since the last drain because the queue
    /// was at `max_pending_events`. Surfaced as a
    /// `PoolEvent::EventsDropped` marker at the head of the next drain
    /// rather than silently lost.
    events_dropped_since_drain: usize,
}

impl<A: Adapter> Pool<A> {
    /// Create a pool with the given config and connector closure.
    ///
    /// The connector is called each time the pool needs to establish or
    /// re-establish a connection to a peer. It captures whatever per-adapter
    /// configuration the consumer needs (cookie, handshake identity, options).
    ///
    /// # The connector must return a *live* connection
    ///
    /// The pool treats any `Ok(adapter)` the connector returns as immediately
    /// usable and marks the peer `Up`. A dist handshake completing does **not**
    /// guarantee the connection will stay up: the peer's `net_kernel` can close
    /// a freshly-handshaked connection during its early-life setup, and a
    /// reconnect under a node name the peer still has connected lands in
    /// `net_kernel`'s `up_pending` state -- handshaked, but never serviced or
    /// ticked until the peer's own `net_ticktime` (~60s) evicts the stale
    /// entry. If the connector returns such a connection, the pool hands it to
    /// a consumer whose first RPC then blocks the full `net_ticktime`.
    ///
    /// Therefore a connection should be **verified live before being declared
    /// `Up`**. The recommended way is
    /// [`with_liveness_probe`](Self::with_liveness_probe): the pool runs the
    /// probe on every freshly-connected adapter and retries (per its
    /// `ReconnectPolicy`) on failure, so the contract is enforced uniformly
    /// rather than left to each connector. A typical probe is a one-shot
    /// `DistConnection::health_check` (a real `erlang:node/0` RPC) with a short
    /// timeout: an already-closed connection fails it in microseconds and an
    /// `up_pending` one fails at the probe timeout. This mirrors the
    /// single-peer sentinel discipline in
    /// `erly_otp_harness::OtpFixture::connect_live_with_retry`. A connector
    /// may instead verify inline before returning `Ok`; the probe hook is the
    /// foolproof default. See `crates/erly-cover-blocking/tests/cluster_realotp.rs`
    /// for the pattern.
    pub fn with_connector<F>(config: PoolConfig, connector: F) -> Self
    where
        F: FnMut(&NodeName) -> Result<A, ConnectError> + 'static,
    {
        Self {
            config,
            connector: Box::new(connector),
            liveness_probe: None,
            liveness_probe_interval: None,
            peer_order: Vec::new(),
            peers: HashMap::new(),
            pending_events: Vec::new(),
            events_dropped_since_drain: 0,
        }
    }

    /// Attach a liveness probe the pool runs on every freshly-connected
    /// adapter before declaring the peer `Up`.
    ///
    /// This is the enforced, foolproof form of the
    /// [`with_connector`](Self::with_connector) "must return a live
    /// connection" contract. The connector establishes the connection; the
    /// probe answers "is it actually being serviced?" -- a question the pool
    /// cannot ask generically, because the sans-io [`Adapter`] trait exposes
    /// only `send` / `poll`, not a health check. The consumer supplies the
    /// probe knowing the concrete `A` (e.g. a blocking
    /// `erly_erldist_blocking::DistConnection`, whose `health_check` issues a
    /// real `erlang:node/0` RPC):
    ///
    /// ```ignore
    /// let pool = Pool::with_connector(config, connector)
    ///     .with_liveness_probe(|conn| {
    ///         conn.health_check(Duration::from_secs(2))
    ///             .map(|_| ())
    ///             .map_err(|e| ConnectError::Underlying(format!("health_check: {e}")))
    ///     });
    /// ```
    ///
    /// If the probe returns `Err`, the pool treats the connection as a failed
    /// connect: it emits [`PoolEvent::ReconnectFailed`] and routes the peer
    /// through its [`ReconnectPolicy`](crate::ReconnectPolicy) exactly as if
    /// the connector itself had failed -- so a dead-on-arrival connection
    /// (already-closed, or `net_kernel` `up_pending` limbo) is retried fresh
    /// instead of handed to a consumer whose first RPC then blocks the peer's
    /// full `net_ticktime`.
    pub fn with_liveness_probe<P>(mut self, probe: P) -> Self
    where
        P: FnMut(&mut A) -> Result<(), ConnectError> + 'static,
    {
        self.liveness_probe = Some(Box::new(probe));
        self
    }

    /// Enable *periodic* liveness probing of established `Up` peers, reusing
    /// the probe set by [`with_liveness_probe`](Self::with_liveness_probe).
    ///
    /// The dist channel only reveals a dead peer two ways on its own: a clean
    /// close (FIN, surfaced promptly as [`DistEvent::Closed`]) or `net_ticktime`
    /// expiry (~60s) when no FIN arrives. A peer that wedges with the socket
    /// still open -- no data, no FIN -- is therefore invisible for up to
    /// `net_ticktime`. Lowering `net_ticktime` is the wrong lever (it is
    /// dual-purpose idle-tolerance *and* dead-detection; shortening it makes
    /// the pool intolerant of legitimately-idle peers). An active probe is the
    /// right one: when an `Up` peer has produced no inbound event (not even a
    /// dist tick, which a healthy peer emits every `net_ticktime/4`) for at
    /// least `interval`, the pool runs the liveness probe; a failure tears the
    /// peer down (and reconnects per the [`ReconnectPolicy`](crate::ReconnectPolicy)),
    /// a success resets the silence timer.
    ///
    /// Choose `interval` comfortably above realistic peer pauses (GC, a busy
    /// scheduler): a probe failure means teardown, so an interval shorter than
    /// a peer's worst-case quiet period risks evicting a healthy-but-busy peer.
    /// A value at or above `net_ticktime` is pointless (the dist layer already
    /// detects death by then); the useful range is "well below `net_ticktime`,
    /// well above peer jitter" -- single-digit to low-tens of seconds.
    ///
    /// Off by default, and a no-op unless a probe is also set. The probe blocks
    /// the `tick` it runs in for up to the probe's own timeout, but only for a
    /// peer that has actually gone silent.
    pub fn with_liveness_probe_interval(mut self, interval: Duration) -> Self {
        self.liveness_probe_interval = Some(interval);
        self
    }

    // -----------------------------------------------------------------------
    // Peer management
    // -----------------------------------------------------------------------

    /// Register a peer for the pool to manage.
    ///
    /// The actual connection attempt fires on the next [`tick`](Self::tick).
    /// Idempotent: calling `add_peer` for an already-managed node re-arms it
    /// (transitions it back to `Connecting` if it was `Failed`).
    pub fn add_peer(&mut self, node: NodeName) {
        if let Some(entry) = self.peers.get_mut(&node) {
            // Re-arm failed or reconnecting peers; leave Up peers alone.
            match &entry.state {
                InternalState::Failed { .. } | InternalState::Reconnecting { .. } => {
                    entry.state = InternalState::Connecting;
                }
                _ => {}
            }
        } else {
            self.peer_order.push(node.clone());
            self.peers.insert(node, PeerEntry::new_connecting());
        }
    }

    /// Remove a peer from the pool.
    ///
    /// The connection (if any) is dropped immediately. No further reconnects
    /// are attempted for this peer. Emits a `PoolEvent::PeerDown { reason:
    /// Disconnect }` event when the peer was in the `Up` state at removal
    /// time, mirroring OTP's `nodedown_reason => disconnect` for
    /// locally-initiated teardowns (`net_kernel.erl` `do_disconnect/3`).
    /// Idempotent: a second call for a name that is not registered is a no-op.
    pub fn remove_peer(&mut self, node: &NodeName) {
        if let Some(entry) = self.peers.remove(node) {
            self.peer_order.retain(|n| n != node);
            if matches!(entry.state, InternalState::Up { .. }) {
                self.push_event(PoolEvent::PeerDown {
                    node: node.clone(),
                    reason: PeerDownReason::Disconnect,
                    at: Instant::now(),
                });
            }
        }
    }

    /// Total number of peers registered with the pool (all states).
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    // -----------------------------------------------------------------------
    // Access
    // -----------------------------------------------------------------------

    /// Return a mutable reference to the live adapter for `node` if it is
    /// currently in the `Up` state; otherwise return `None`.
    pub fn get(&mut self, node: &NodeName) -> Option<&mut A> {
        match self.peers.get_mut(node) {
            Some(PeerEntry {
                state: InternalState::Up { adapter, .. },
                ..
            }) => Some(adapter),
            _ => None,
        }
    }

    /// Return a mutable reference to the live adapter for `node`, driving
    /// `tick` internally until the peer reaches `Up`, the reconnect policy
    /// gives up, or the peer is not registered.
    ///
    /// For a `Reconnecting` peer this method spins -- sleeping
    /// `config.tick_interval` between ticks -- until the peer transitions to
    /// `Up` or `Failed`, or until the internal deadline elapses. The deadline
    /// is set to `next_try_at + tick_interval` at the time `get_or_connect` is
    /// called: enough wall-clock time for the scheduled reconnect attempt to
    /// fire. If the deadline elapses without a transition,
    /// `Err(PoolError::Timeout)` is returned and the caller may retry later.
    ///
    /// Returns `Err(PoolError::NoSuchPeer)` when the peer is not registered.
    /// Returns `Err(PoolError::Connect)` when the reconnect policy gives up.
    /// Returns `Err(PoolError::Timeout)` when the spin deadline elapses.
    pub fn get_or_connect(&mut self, node: &NodeName) -> Result<&mut A, PoolError> {
        if !self.peers.contains_key(node) {
            return Err(PoolError::NoSuchPeer { node: node.clone() });
        }

        // For a Reconnecting peer, compute a wall-clock deadline: wait up to
        // next_try_at + one tick_interval so the scheduled attempt can fire.
        let reconnect_deadline: Option<Instant> = match &self.peers[node].state {
            InternalState::Reconnecting { next_try_at, .. } => {
                Some(*next_try_at + self.config.tick_interval)
            }
            _ => None,
        };

        // Drive ticks until Up or terminal.
        loop {
            match self.peer_state_class(node) {
                StateClass::Up => break,
                StateClass::Failed => {
                    let msg = match &self.peers[node].state {
                        InternalState::Failed { last_error, .. } => last_error.clone(),
                        _ => unreachable!(),
                    };
                    return Err(PoolError::Connect {
                        source: ConnectError::Underlying(msg),
                    });
                }
                StateClass::Reconnecting => {
                    // Check deadline before sleeping; if it has already passed
                    // with no transition, surface Timeout.
                    if reconnect_deadline.is_some_and(|d| Instant::now() >= d) {
                        return Err(PoolError::Timeout);
                    }
                    // Sleep one tick_interval slice so next_try_at can elapse,
                    // then fire a tick to attempt the reconnect.
                    std::thread::sleep(self.config.tick_interval);
                    let events = self.tick_once();
                    self.pending_events.extend(events);
                    // Re-check deadline after the tick.
                    if reconnect_deadline.is_some_and(|d| Instant::now() >= d) {
                        // One tick fired; if still Reconnecting, give up.
                        if matches!(self.peer_state_class(node), StateClass::Reconnecting) {
                            return Err(PoolError::Timeout);
                        }
                    }
                }
                StateClass::Connecting => {
                    // Fire one tick to attempt the connection.
                    let events = self.tick_once();
                    self.pending_events.extend(events);
                }
            }
        }

        match self.peers.get_mut(node) {
            Some(PeerEntry {
                state: InternalState::Up { adapter, .. },
                ..
            }) => Ok(adapter),
            _ => unreachable!("loop ensures Up before breaking"),
        }
    }

    // -----------------------------------------------------------------------
    // tick
    // -----------------------------------------------------------------------

    /// Drive the pool's state machine for one cycle.
    ///
    /// In one call:
    ///
    /// 1. Peers in `Connecting` state have their connector invoked.
    /// 2. Peers in `Reconnecting` state whose `next_try_at` has elapsed have
    ///    their connector invoked and a `ReconnectAttempt` event queued.
    /// 3. Peers in `Up` state have their adapter polled for `tick_interval`.
    ///
    /// Returns all queued `PoolEvent`s accumulated since the last drain,
    /// including those produced by this tick.
    ///
    /// The `timeout` parameter is accepted for API consistency with the
    /// underlying adapter's `poll`; the pool uses `config.tick_interval` as
    /// the per-adapter slice.
    pub fn tick(&mut self, _timeout: Duration) -> Vec<PoolEvent> {
        self.tick_once()
    }

    fn tick_once(&mut self) -> Vec<PoolEvent> {
        let now = Instant::now();
        // Snapshot the node order so we can iterate without holding `self.peers`.
        let nodes: Vec<NodeName> = self.peer_order.clone();

        for node in nodes {
            self.tick_peer(&node, now);
        }

        self.drain_events()
    }

    fn tick_peer(&mut self, node: &NodeName, now: Instant) {
        let Some(entry) = self.peers.get(node) else {
            return;
        };

        match &entry.state {
            InternalState::Connecting => {
                self.attempt_connect(node, 1, false, now);
            }
            InternalState::Reconnecting {
                attempt,
                next_try_at,
                ..
            } if *next_try_at <= now => {
                let attempt = *attempt;
                self.attempt_connect(node, attempt, true, now);
            }
            InternalState::Reconnecting { .. } => {
                // next_try_at is in the future; nothing to do this tick.
            }
            InternalState::Up { .. } => {
                self.poll_up_peer(node);
            }
            InternalState::Failed { .. } => {
                // Terminal; nothing to do.
            }
        }
    }

    fn attempt_connect(&mut self, node: &NodeName, attempt: u32, is_reconnect: bool, now: Instant) {
        // ReconnectAttempt is emitted only for the Reconnecting -> retry path
        // (step 2 in tick_peer). The initial Connecting -> connector call (step 1)
        // is the first attempt, not a re-attempt; no event is emitted for it.
        if is_reconnect {
            self.push_event(PoolEvent::ReconnectAttempt {
                node: node.clone(),
                attempt,
                at: now,
            });
        }

        let result = (self.connector)(node);

        match result {
            Ok(mut adapter) => {
                // Verify liveness before declaring the peer Up. A completed
                // dist handshake does not guarantee the connection will be
                // serviced (net_kernel up_pending limbo); the probe catches a
                // dead-on-arrival connection so the pool retries fresh instead
                // of handing it out. The probe borrow is released before any
                // further `self` access by taking the error out of it.
                let probe_err = match self.liveness_probe.as_mut() {
                    Some(probe) => probe(&mut adapter).err(),
                    None => None,
                };
                if let Some(e) = probe_err {
                    let error_str = e.to_string();
                    self.push_event(PoolEvent::ReconnectFailed {
                        node: node.clone(),
                        attempt,
                        error: error_str.clone(),
                        at: now,
                    });
                    self.on_connect_failure(node, attempt, error_str, now);
                    return;
                }

                let entry = self.peers.get_mut(node).unwrap();
                entry.state = InternalState::Up {
                    adapter,
                    connected_at: now,
                    last_activity: now,
                };
                self.push_event(PoolEvent::PeerUp {
                    node: node.clone(),
                    at: now,
                });
            }
            Err(e) => {
                let error_str = e.to_string();
                self.push_event(PoolEvent::ReconnectFailed {
                    node: node.clone(),
                    attempt,
                    error: error_str.clone(),
                    at: now,
                });
                self.on_connect_failure(node, attempt, error_str, now);
            }
        }
    }

    fn on_connect_failure(
        &mut self,
        node: &NodeName,
        attempt: u32,
        error_str: String,
        now: Instant,
    ) {
        self.peers.get_mut(node).unwrap().failure_count += 1;

        let jitter_rand = sample_jitter_rand(self.config.jitter_seed);
        let next_state = compute_next_state_after_failure(
            &self.config.reconnect,
            attempt,
            error_str.clone(),
            now,
            jitter_rand,
        );

        let gave_up = matches!(next_state, NextState::Failed);
        let entry = self.peers.get_mut(node).unwrap();
        match next_state {
            NextState::Reconnecting {
                attempt: next_attempt,
                next_try_at,
                last_error,
            } => {
                entry.state = InternalState::Reconnecting {
                    attempt: next_attempt,
                    next_try_at,
                    last_error,
                };
            }
            NextState::Failed => {
                entry.state = InternalState::Failed {
                    since: now,
                    last_error: error_str,
                };
            }
        }

        if gave_up {
            self.push_event(PoolEvent::ReconnectGaveUp {
                node: node.clone(),
                attempts: attempt,
                at: now,
            });
        }
    }

    /// Poll an `Up` peer's adapter, record inbound activity, and run the
    /// periodic liveness probe if the peer has gone silent.
    ///
    /// Reads the clock itself (rather than taking the tick's `now`) because
    /// the adapter `poll` can block for up to `tick_interval`: stamping
    /// `last_activity` and down-transitions with a pre-poll timestamp would
    /// skew a many-peer pool's silence timer backwards by up to
    /// `peers * tick_interval`.
    fn poll_up_peer(&mut self, node: &NodeName) {
        let tick_interval = self.config.tick_interval;
        let entry = self.peers.get_mut(node).unwrap();
        let adapter = match &mut entry.state {
            InternalState::Up { adapter, .. } => adapter,
            _ => return,
        };

        let poll_result = adapter.poll(tick_interval);
        let now = Instant::now();
        match poll_result {
            Ok(events) => {
                // Any inbound event -- including a dist tick -- proves the peer
                // is alive; record it so the periodic liveness probe knows the
                // peer is not silent.
                let had_activity = !events.is_empty();
                for event in events {
                    if let DistEvent::Closed { reason } = event {
                        // Map OTP's nodedown reason onto the pool's
                        // PeerDownReason 1:1 so the OTP reason identity
                        // survives the pool boundary (see
                        // `map_nodedown_reason`). The detail string is a
                        // separate human-readable diagnostic.
                        let detail = String::from(nodedown_detail(&reason));
                        let peer_reason = map_nodedown_reason(reason);
                        self.transition_peer_down(node, peer_reason, now, detail);
                        return;
                    }
                    // Tick, Message: the pool does not act on
                    // message-level events; consumers drive message processing
                    // themselves via their own adapter reference. A fatal
                    // `BadFrame` is not expected here -- the blocking adapter
                    // surfaces it as `Closed`/`Err` rather than in an `Ok`
                    // batch -- so it never spuriously counts as `had_activity`.
                }
                if had_activity
                    && let Some(PeerEntry {
                        state: InternalState::Up { last_activity, .. },
                        ..
                    }) = self.peers.get_mut(node)
                {
                    *last_activity = now;
                }
            }
            Err(e) => {
                let msg = e.to_string();
                let reason = classify_adapter_error(e);
                self.transition_peer_down(node, reason, now, msg);
                return;
            }
        }

        // After servicing inbound data, probe a peer that has gone silent.
        self.maybe_probe_silent_peer(node, now);
    }

    /// Run the liveness probe on an `Up` peer that has produced no inbound
    /// event for at least `liveness_probe_interval`. A probe failure tears the
    /// peer down (reconnect per policy); a success refreshes the silence timer.
    /// No-op unless both an interval and a probe are configured.
    fn maybe_probe_silent_peer(&mut self, node: &NodeName, now: Instant) {
        let Some(interval) = self.liveness_probe_interval else {
            return;
        };
        if self.liveness_probe.is_none() {
            return;
        }

        // Borrow the probe and the peers map disjointly (distinct fields), run
        // the probe iff the peer is Up and silent past the interval, and take
        // the owned result out before touching `self` again.
        let probe_result: Option<Result<(), ConnectError>> = {
            let probe = self.liveness_probe.as_mut().unwrap();
            match self.peers.get_mut(node) {
                Some(PeerEntry {
                    state:
                        InternalState::Up {
                            adapter,
                            last_activity,
                            ..
                        },
                    ..
                }) if now.saturating_duration_since(*last_activity) >= interval => {
                    Some(probe(adapter))
                }
                _ => None,
            }
        };

        match probe_result {
            Some(Ok(())) => {
                if let Some(PeerEntry {
                    state: InternalState::Up { last_activity, .. },
                    ..
                }) = self.peers.get_mut(node)
                {
                    *last_activity = now;
                }
            }
            Some(Err(e)) => {
                let detail = e.to_string();
                self.transition_peer_down(
                    node,
                    PeerDownReason::LivenessProbeFailed {
                        source: Arc::new(e),
                    },
                    now,
                    detail,
                );
            }
            None => {}
        }
    }

    fn transition_peer_down(
        &mut self,
        node: &NodeName,
        reason: PeerDownReason,
        now: Instant,
        error_str: String,
    ) {
        self.peers.get_mut(node).unwrap().failure_count += 1;

        self.push_event(PoolEvent::PeerDown {
            node: node.clone(),
            reason,
            at: now,
        });

        // First reconnect attempt uses attempt number 1.
        let jitter_rand = sample_jitter_rand(self.config.jitter_seed);
        let next_state = compute_next_state_after_failure(
            &self.config.reconnect,
            1,
            error_str.clone(),
            now,
            jitter_rand,
        );

        let gave_up = matches!(next_state, NextState::Failed);
        let entry = self.peers.get_mut(node).unwrap();
        match next_state {
            NextState::Reconnecting {
                attempt,
                next_try_at,
                last_error,
            } => {
                entry.state = InternalState::Reconnecting {
                    attempt,
                    next_try_at,
                    last_error,
                };
            }
            NextState::Failed => {
                entry.state = InternalState::Failed {
                    since: now,
                    last_error: error_str,
                };
            }
        }

        if gave_up {
            // The initial successful connect that reached Up counts as attempt 1;
            // no reconnect attempts were made before giving up (policy is None).
            self.push_event(PoolEvent::ReconnectGaveUp {
                node: node.clone(),
                attempts: 1,
                at: now,
            });
        }
    }

    // -----------------------------------------------------------------------
    // fan_out
    // -----------------------------------------------------------------------

    /// Run `op` against every peer currently in `Up` state.
    ///
    /// Takes a start-of-call snapshot of peer states and iterates in
    /// [`NodeName`] lexicographic order. This gives deterministic ordering for
    /// diagnostics and logs regardless of registration order. `Up` peers have
    /// the closure invoked; others land in `skipped` with a typed reason.
    /// Per-target failure isolation: a closure returning `Err` records in
    /// `failures` without interrupting subsequent peers.
    ///
    /// A peer that was `Up` at snapshot time but whose adapter errors during
    /// the closure lands in `failures`. The pool's next `tick` observes any
    /// resulting disconnect and drives the lifecycle state machine.
    pub fn fan_out<F, R, E>(&mut self, mut op: F) -> FanOutResult<R, E>
    where
        F: FnMut(&NodeName, &mut A) -> Result<R, E>,
    {
        // Build a NodeName-sorted view of registered peers. We sort once per
        // fan_out call; per-mutation sorting would push cost to the wrong path.
        let mut sorted_order: Vec<NodeName> = self.peer_order.clone();
        sorted_order.sort();

        // Snapshot: is each peer Up at start-of-call?
        let snapshot: Vec<(NodeName, bool)> = sorted_order
            .iter()
            .map(|n| {
                let is_up = self
                    .peers
                    .get(n)
                    .map(|e| matches!(e.state, InternalState::Up { .. }))
                    .unwrap_or(false);
                (n.clone(), is_up)
            })
            .collect();

        let mut successes = Vec::new();
        let mut failures = Vec::new();
        let mut skipped = Vec::new();

        let wait_connecting = self.config.fan_out_wait_connecting;

        for (node, is_up) in snapshot {
            if !is_up {
                // When fan_out_wait_connecting is true, drive one tick to
                // resolve any Connecting peer before deciding to skip it.
                let is_connecting = matches!(
                    self.peers.get(&node).map(|e| &e.state),
                    Some(InternalState::Connecting)
                );
                if wait_connecting && is_connecting {
                    let now = std::time::Instant::now();
                    self.attempt_connect(&node, 1, false, now);
                    // If the connect succeeded the peer is now Up; fall through
                    // to the closure invocation below. Otherwise skip as usual.
                    if !matches!(
                        self.peers.get(&node).map(|e| &e.state),
                        Some(InternalState::Up { .. })
                    ) {
                        let reason = match self.peers.get(&node).map(|e| &e.state) {
                            Some(InternalState::Reconnecting {
                                attempt,
                                next_try_at,
                                ..
                            }) => SkipReason::Reconnecting {
                                attempt: *attempt,
                                next_try_at: *next_try_at,
                            },
                            Some(InternalState::Failed { since, .. }) => {
                                SkipReason::Failed { since: *since }
                            }
                            _ => SkipReason::Connecting,
                        };
                        skipped.push((node, reason));
                        continue;
                    }
                } else {
                    let reason = match self.peers.get(&node).map(|e| &e.state) {
                        Some(InternalState::Connecting) | None => SkipReason::Connecting,
                        Some(InternalState::Reconnecting {
                            attempt,
                            next_try_at,
                            ..
                        }) => SkipReason::Reconnecting {
                            attempt: *attempt,
                            next_try_at: *next_try_at,
                        },
                        Some(InternalState::Failed { since, .. }) => {
                            SkipReason::Failed { since: *since }
                        }
                        Some(InternalState::Up { .. }) => {
                            // Snapshot said not Up; state cannot have changed
                            // between snapshot and here (single-threaded, !Sync).
                            unreachable!("snapshot said not Up")
                        }
                    };
                    skipped.push((node, reason));
                    continue;
                }
            }

            let entry = self.peers.get_mut(&node).unwrap();
            let adapter = match &mut entry.state {
                InternalState::Up { adapter, .. } => adapter,
                _ => {
                    // Cannot happen: snapshot said Up and we have exclusive access.
                    skipped.push((node, SkipReason::Connecting));
                    continue;
                }
            };

            match op(&node, adapter) {
                Ok(r) => successes.push((node, r)),
                Err(e) => failures.push((node, e)),
            }
        }

        FanOutResult {
            successes,
            failures,
            skipped,
        }
    }

    // -----------------------------------------------------------------------
    // Observability
    // -----------------------------------------------------------------------

    /// Snapshot of every known peer's current state.
    pub fn peers(&self) -> Vec<PeerSnapshot> {
        self.peer_order
            .iter()
            .filter_map(|n| self.peers.get(n).map(|e| e.snapshot(n.clone())))
            .collect()
    }

    /// Count of peers currently in the `Up` state.
    pub fn healthy_count(&self) -> usize {
        self.peers
            .values()
            .filter(|e| matches!(e.state, InternalState::Up { .. }))
            .count()
    }

    /// Drain and return all pending `PoolEvent`s without driving a tick.
    pub fn poll_events(&mut self) -> Vec<PoolEvent> {
        self.drain_events()
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn push_event(&mut self, event: PoolEvent) {
        if self.pending_events.len() >= self.config.max_pending_events {
            // Oldest-first eviction. The dropped event is counted so the
            // consumer learns about the gap via an `EventsDropped` marker
            // prepended to the next drain rather than silently losing
            // lifecycle events (PeerDown is the load-bearing case).
            self.pending_events.remove(0);
            self.events_dropped_since_drain += 1;
        }
        self.pending_events.push(event);
    }

    fn drain_events(&mut self) -> Vec<PoolEvent> {
        let mut out = std::mem::take(&mut self.pending_events);
        if self.events_dropped_since_drain > 0 {
            let dropped = std::mem::take(&mut self.events_dropped_since_drain);
            out.insert(
                0,
                PoolEvent::EventsDropped {
                    dropped,
                    at: Instant::now(),
                },
            );
        }
        out
    }

    fn peer_state_class(&self, node: &NodeName) -> StateClass {
        match self.peers.get(node).map(|e| &e.state) {
            Some(InternalState::Up { .. }) => StateClass::Up,
            Some(InternalState::Connecting) => StateClass::Connecting,
            Some(InternalState::Reconnecting { .. }) => StateClass::Reconnecting,
            Some(InternalState::Failed { .. }) => StateClass::Failed,
            None => StateClass::Failed,
        }
    }
}

// ---------------------------------------------------------------------------
// State classification helper
// ---------------------------------------------------------------------------

enum StateClass {
    Up,
    Connecting,
    Reconnecting,
    Failed,
}

// ---------------------------------------------------------------------------
// Reconnect state helpers
// ---------------------------------------------------------------------------

enum NextState {
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        last_error: String,
    },
    Failed,
}

/// Sample a random f32 in [0.0, 1.0) for jitter backoff.
///
/// When a `jitter_seed` is configured, builds a `SmallRng` from the seed
/// (deterministic, useful in tests) and samples from it. The seed is used
/// statelessly per call -- each call with the same seed produces the same
/// sample, which is fine for test reproducibility. Without a seed, falls
/// back to the thread-local OS-seeded RNG.
fn sample_jitter_rand(seed: Option<u64>) -> f32 {
    match seed {
        Some(s) => {
            let mut rng = rand::rngs::SmallRng::seed_from_u64(s);
            rng.random()
        }
        None => rand::rng().random(),
    }
}

fn compute_next_state_after_failure(
    policy: &ReconnectPolicy,
    current_attempt: u32,
    last_error: String,
    now: Instant,
    // Pre-sampled jitter value in [0.0, 1.0). Only consumed by
    // ExponentialBackoff with jitter_fraction > 0.0.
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

            // n is zero-indexed: the first reconnect uses n=0.
            let n = current_attempt.saturating_sub(1) as i32;
            let base_nanos = initial.as_nanos() as f64 * (*multiplier as f64).powi(n);
            let max_nanos = max.as_nanos() as f64;
            let capped_nanos = base_nanos.min(max_nanos);

            let jitter_nanos = if *jitter_fraction == 0.0 {
                0.0
            } else {
                // jitter_sample is in [0.0, 1.0); map to symmetric [-1.0, 1.0).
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

/// Map a sans-io [`NodeDownReason`] onto the pool's [`PeerDownReason`] 1:1.
///
/// Each OTP `nodedown_reason` the dist layer can report keeps its own
/// distinct `PeerDownReason` rather than collapsing into a generic bucket,
/// so a consumer mirroring peer state recovers the OTP reason identity.
fn map_nodedown_reason(reason: NodeDownReason) -> PeerDownReason {
    match reason {
        NodeDownReason::NetTickTimeout => PeerDownReason::PeerNotResponding,
        NodeDownReason::ConnectionClosed => PeerDownReason::Closed,
        NodeDownReason::SendNetTickFailed { source } => {
            PeerDownReason::SendNetTickFailed { source }
        }
    }
}

/// Human-readable diagnostic for a [`NodeDownReason`], passed alongside the
/// mapped [`PeerDownReason`] as the peer-down detail string.
fn nodedown_detail(reason: &NodeDownReason) -> &'static str {
    match reason {
        NodeDownReason::NetTickTimeout => "net tick timeout",
        NodeDownReason::ConnectionClosed => "connection closed",
        NodeDownReason::SendNetTickFailed { .. } => "send net tick failed",
    }
}

/// Map an adapter error to a [`PeerDownReason`].
///
/// The adapter error's `Display` output is inspected for the canonical
/// "peer not responding" and "closed" markers that `erly-erldist-blocking`
/// emits. This is intentionally string-based: the pool is generic over `A`
/// and does not reach into the adapter's type hierarchy.
///
/// The error is boxed and `Arc`-wrapped for the `AdapterError` variant so
/// the typed source survives the pool boundary (consumers can downcast).
fn classify_adapter_error<E: std::error::Error + Send + Sync + 'static>(e: E) -> PeerDownReason {
    let msg = e.to_string().to_lowercase();
    if msg.contains("peer not responding") || msg.contains("peernotresponding") {
        PeerDownReason::PeerNotResponding
    } else if msg.contains("peer closed")
        || msg.contains("connection is already closed")
        || msg.contains("closed")
    {
        PeerDownReason::Closed
    } else {
        PeerDownReason::AdapterError {
            source: Arc::new(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `NodeDownReason` maps to its own distinct `PeerDownReason`; the
    /// mapping is 1:1 so the OTP `nodedown_reason` identity survives the pool
    /// boundary rather than collapsing into a generic bucket. Mirrors the
    /// tokio sibling's `nodedown_reason_maps_one_to_one`.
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
}
