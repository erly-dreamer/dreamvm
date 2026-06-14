//! Shared types for the dist-pool tier: events, config, snapshots, and fan-out results.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// ReconnectPolicy
// ---------------------------------------------------------------------------

/// Reconnect behaviour after a peer drops.
///
/// `None` means no reconnect: on the first error the peer transitions to
/// `Failed` and stays there until the consumer re-arms it via
/// `Pool::add_peer`.
///
/// `FixedDelay` fires reconnects at a fixed cadence without jitter.
/// Consumers wanting jittered fixed delays use `ExponentialBackoff {
/// multiplier: 1.0, ... }`.
///
/// `ExponentialBackoff` scales the delay exponentially up to `max`,
/// optionally with symmetric jitter. See the scope doc for the exact
/// formula.
#[derive(Debug, Clone)]
pub enum ReconnectPolicy {
    /// No reconnect attempts. On drop the peer transitions immediately to
    /// `Failed`.
    None,

    /// Reconnect after a fixed delay, with an optional attempt cap.
    FixedDelay {
        /// How long to wait before each attempt.
        delay: Duration,
        /// Maximum number of attempts. `None` means retry forever.
        max_attempts: Option<u32>,
    },

    /// Exponential backoff with optional jitter and an attempt cap.
    ExponentialBackoff {
        /// Delay before the first attempt (`n = 0`).
        initial: Duration,
        /// Cap applied to the unjittered base delay.
        max: Duration,
        /// Scale factor per attempt. Typically `2.0`.
        multiplier: f32,
        /// Symmetric jitter fraction in `[0.0, 1.0]`. `0.0` is deterministic.
        jitter_fraction: f32,
        /// Maximum number of attempts. `None` means retry forever.
        max_attempts: Option<u32>,
    },
}

// ---------------------------------------------------------------------------
// PoolConfig
// ---------------------------------------------------------------------------

/// Configuration for a pool.
///
/// Passed to the pool constructor. See `PoolConfig::default` for
/// production-ready defaults.
pub struct PoolConfig {
    /// Reconnect behaviour when a peer drops.
    pub reconnect: ReconnectPolicy,

    /// Upper bound a tick-based pump would give to any single adapter's
    /// `poll` call within one tick. Typical cluster-scale value: 100 ms.
    ///
    /// Not read by either shipped pool. `erly-dist-pool-blocking` drives
    /// one OS thread per peer (ADR 0030), so there is no tick to bound;
    /// `erly-dist-pool-tokio` drives each peer in its own task. The field
    /// is retained in `PoolConfig` for API compatibility and parity across
    /// the sibling pools.
    pub tick_interval: Duration,

    /// Maximum number of events buffered in the pool's internal queue.
    ///
    /// Events past this cap are dropped oldest-first. Consumers wanting
    /// lossless delivery drain frequently via `poll_events` / `EventStream`
    /// (tokio) or `tick` (blocking).
    pub max_pending_events: usize,

    /// When `true`, `fan_out` waits (up to the per-call adapter timeout)
    /// for `Connecting` peers to reach `Up` before invoking the closure on
    /// them. Default: `false`.
    ///
    /// Honoured only by `erly-dist-pool-tokio`'s `fan_out`. The blocking
    /// pool's thread-per-peer `fan_out` does not read this field and never
    /// waits on `Connecting` peers; the field is retained in `PoolConfig`
    /// for API compatibility and parity across the sibling pools.
    pub fan_out_wait_connecting: bool,

    /// Seed for deterministic jitter in `ExponentialBackoff` tests.
    ///
    /// `None` uses the thread-local OS-seeded RNG. Supply a `Some(seed)`
    /// in tests for reproducible reconnect timing. Using a `u64` seed
    /// preserves `Clone` and `Debug` on `PoolConfig`; the pool builds a
    /// `rand::rngs::SmallRng` from the seed internally on each backoff
    /// calculation.
    pub jitter_seed: Option<u64>,
}

impl std::fmt::Debug for PoolConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolConfig")
            .field("reconnect", &self.reconnect)
            .field("tick_interval", &self.tick_interval)
            .field("max_pending_events", &self.max_pending_events)
            .field("fan_out_wait_connecting", &self.fan_out_wait_connecting)
            .field("jitter_seed", &self.jitter_seed)
            .finish()
    }
}

impl Clone for PoolConfig {
    fn clone(&self) -> Self {
        Self {
            reconnect: self.reconnect.clone(),
            tick_interval: self.tick_interval,
            max_pending_events: self.max_pending_events,
            fan_out_wait_connecting: self.fan_out_wait_connecting,
            jitter_seed: self.jitter_seed,
        }
    }
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::from_secs(5),
                max_attempts: None,
            },
            tick_interval: Duration::from_millis(100),
            max_pending_events: 1024,
            fan_out_wait_connecting: false,
            jitter_seed: None,
        }
    }
}

// ---------------------------------------------------------------------------
// PoolEvent
// ---------------------------------------------------------------------------

/// A lifecycle event emitted by the pool.
///
/// All events are queued internally and drained by `poll_events` /
/// `EventStream` (tokio) or `tick` (blocking). No event is emitted
/// synchronously inside `add_peer`, `remove_peer`, `get`, or `fan_out`.
#[derive(Debug, Clone)]
pub enum PoolEvent {
    /// A peer transitioned to the `Up` state.
    ///
    /// Fires on initial connect after `add_peer` and on every successful
    /// reconnect. Consumers distinguishing "first connect" from "reconnect"
    /// correlate by tracking [`PeerSnapshot::failure_count`] (zero on cold
    /// start, non-zero thereafter); per its contract, the count advances on
    /// each teardown / failed (re)connect and so identifies which connection
    /// generation this `PeerUp` belongs to.
    PeerUp {
        /// The peer that came up.
        node: NodeName,
        /// When the transition occurred.
        at: Instant,
    },

    /// A peer transitioned out of the `Up` state due to a connection loss.
    PeerDown {
        /// The peer that went down.
        node: NodeName,
        /// The reason for the disconnect.
        reason: PeerDownReason,
        /// When the transition occurred.
        at: Instant,
    },

    /// A reconnect attempt is about to fire for a peer.
    ReconnectAttempt {
        /// The peer being reconnected.
        node: NodeName,
        /// One-indexed attempt number.
        attempt: u32,
        /// When the attempt fired.
        at: Instant,
    },

    /// A reconnect attempt failed.
    ReconnectFailed {
        /// The peer whose reconnect attempt failed.
        node: NodeName,
        /// One-indexed attempt number.
        attempt: u32,
        /// Stringified error from the connector.
        error: String,
        /// When the failure was observed.
        at: Instant,
    },

    /// The pool has exhausted reconnect attempts for a peer.
    ReconnectGaveUp {
        /// The peer that will not be retried.
        node: NodeName,
        /// Total attempts made.
        attempts: u32,
        /// When the pool gave up.
        at: Instant,
    },

    /// One or more events were dropped from the pool's bounded queue
    /// because the consumer fell behind `PoolConfig::max_pending_events`.
    ///
    /// Emitted at the head of the next event drain so the consumer
    /// learns about the gap before processing any subsequent events.
    /// The `dropped` count aggregates everything lost since the last
    /// `EventsDropped` marker; a consumer maintaining a local mirror
    /// of peer state should reconcile via `Pool::peers` on receipt
    /// (since lifecycle events -- `PeerUp`, `PeerDown` -- may be
    /// among the lost ones).
    EventsDropped {
        /// Number of events lost since the last `EventsDropped` marker.
        dropped: usize,
        /// When the drain that observed the gap was performed.
        at: Instant,
    },
}

// ---------------------------------------------------------------------------
// PeerDownReason
// ---------------------------------------------------------------------------

/// Reason for a [`PoolEvent::PeerDown`] event.
#[derive(Debug, Clone)]
pub enum PeerDownReason {
    /// No inbound data within `net_ticktime`; peer is likely dead.
    PeerNotResponding,
    /// A transport-level teardown of an established link: the peer sent EOF,
    /// the transport failed (reset / broken pipe), or a post-handshake frame
    /// failed to decode and the socket had to be torn down.
    ///
    /// This deliberately folds all of those causes into one reason, matching
    /// how OTP maps a normal connection close (`am_normal`) onto
    /// `nodedown_reason => connection_closed` (see
    /// `erts/emulator/beam/dist.c`). erly does not separately produce OTP's
    /// `shutdown` reason ("unspecified connection shutdown"), so there is no
    /// `connection_closed`-vs-`shutdown` split to make at the erly layer; a
    /// single `Closed` reason is the faithful mapping.
    Closed,
    /// A periodic liveness probe failed on a peer that had gone silent.
    ///
    /// This is an erly-level reason, not an OTP `nodedown_reason` mapping:
    /// the liveness probe is the pool's own consumer-supplied health check,
    /// layered *above* the distribution protocol. OTP has no `nodedown_reason`
    /// counterpart -- a missed `net_ticktime` surfaces as
    /// `PeerNotResponding`, whereas this reason is raised by an explicit
    /// probe the pool ran against a peer that had gone quiet.
    ///
    /// `source` carries the typed probe error so consumers can downcast to
    /// the concrete error type rather than parsing a string. The source
    /// chain is preserved per the resilience discipline. `Arc` permits
    /// `Clone` on the outer event type.
    LivenessProbeFailed {
        /// The typed error returned by the probe closure.
        source: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// An adapter-level error broke the connection.
    ///
    /// `source` carries the typed adapter error so consumers can downcast
    /// to the concrete error type. The source chain is preserved per the
    /// resilience discipline. `Arc` permits `Clone` on the outer event type.
    AdapterError {
        /// The typed error from the adapter.
        source: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// Sending a keepalive tick to the peer failed (the transport write
    /// errored). The peer did not close (that is `Closed`) and was not
    /// silent past `net_ticktime` (that is `PeerNotResponding`); the local
    /// write itself failed.
    ///
    /// Matches OTP `net_kernel`'s `nodedown_reason => {send_net_tick_failed,
    /// Error}` (a 2-tuple in OTP; see `kernel/src/dist_util.erl`). The
    /// typed transport error rides on `source` at event-emission time,
    /// mirroring the OTP wire shape. `Arc` permits `Clone` on the outer
    /// event type.
    SendNetTickFailed {
        /// The typed transport error that prevented the tick from being sent.
        source: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// The peer's actor panicked. Carries the panic payload as a string
    /// (`&'static str` and `String` payloads are extracted; other payload
    /// types render as `<non-string panic payload>`). The pool catches the
    /// panic (via `catch_unwind`) and emits this event; other peers in the
    /// same coordinator (under `Multiplexed`) are unaffected. The pool's
    /// supervisor transitions the entry through `compute_next_state` per
    /// the configured `ReconnectPolicy`, mirroring the connect-failure path.
    Panicked(String),
    /// The local pool initiated the teardown for this peer (via
    /// `Pool::remove_peer` or `Pool::shutdown`). The connection was not
    /// lost on its own; the consumer asked for it to go away.
    ///
    /// Matches OTP `net_kernel`'s `nodedown_reason => disconnect`, which is
    /// surfaced via `monitor_nodes/2` when the local node initiated the
    /// disconnect (see `kernel/src/net_kernel.erl` `do_disconnect/3`:
    /// `exit(Ctrlr, disconnect)`, and the `nodedown_reasons` documentation
    /// block). Consumers maintaining a mirror of peer state see the same
    /// lifecycle shape for every peer departure (crash, transport failure,
    /// or local removal) and distinguish causes via this `reason` rather
    /// than by tracking which API call caused the change.
    ///
    /// Named `Disconnect`, not `Shutdown`: OTP carries a *separate*
    /// `nodedown_reason => shutdown` ("unspecified connection shutdown"), so
    /// the name `Shutdown` would collide with a distinct OTP reason. erly
    /// does not produce that `shutdown` reason; this variant is precisely the
    /// local-initiated `disconnect`.
    ///
    /// Whole-pool shutdown (`Pool::shutdown`) is structurally a *series* of
    /// per-peer disconnects, so `Disconnect` is the right per-peer reason
    /// there too. OTP's whole-node `net_kernel_terminated` reason (the local
    /// `net_kernel` process itself going down) has no direct erly pool
    /// analog and is not modeled as a separate variant.
    ///
    /// No reconnect is scheduled when the reason is `Disconnect`; the entry
    /// was removed by the originator before the event was emitted.
    Disconnect,
}

impl fmt::Display for PeerDownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PeerNotResponding => write!(f, "peer not responding (net_ticktime exceeded)"),
            Self::Closed => write!(f, "peer closed the connection"),
            Self::LivenessProbeFailed { source } => write!(f, "liveness probe failed: {source}"),
            Self::AdapterError { source } => write!(f, "adapter error: {source}"),
            Self::SendNetTickFailed { source } => {
                write!(f, "failed to send keepalive tick to peer: {source}")
            }
            Self::Panicked(payload) => write!(f, "actor panicked: {payload}"),
            Self::Disconnect => write!(f, "local pool initiated disconnect"),
        }
    }
}

// ---------------------------------------------------------------------------
// PeerState / PeerSnapshot
// ---------------------------------------------------------------------------

/// Current lifecycle state of a peer managed by the pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerState {
    /// Initial connection is in progress (handshake not yet complete).
    Connecting,
    /// The peer is connected and healthy.
    Up,
    /// The peer disconnected and a reconnect is scheduled.
    Reconnecting {
        /// One-indexed attempt number that will fire next.
        attempt: u32,
        /// When the next reconnect will be attempted.
        next_try_at: Instant,
        /// Stringified error from the most recent failed attempt (the cause
        /// of the current `Reconnecting` state). Parity with
        /// [`PeerState::Failed::last_error`]: a consumer can observe why a
        /// peer is mid-backoff, not only why it gave up.
        last_error: String,
    },
    /// The peer has failed and will not be retried (either
    /// `ReconnectPolicy::None`, or `max_attempts` exhausted).
    Failed {
        /// When the peer entered the `Failed` state.
        since: Instant,
        /// Stringified last error.
        last_error: String,
    },
}

/// Snapshot of a single peer's state for observability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerSnapshot {
    /// The peer's node name.
    pub node: NodeName,
    /// Current lifecycle state.
    pub state: PeerState,
    /// When the peer last reached `Up` state, if ever.
    pub connected_at: Option<Instant>,
    /// Per-peer connection generation: the number of teardowns plus failed
    /// (re)connect attempts observed since `add_peer`.
    ///
    /// # Contract
    ///
    /// This counter increments exactly once per connection teardown
    /// (an established `Up` connection lost) or per failed connect /
    /// reconnect attempt, and **never while a live connection remains `Up`**.
    /// It is therefore a sanctioned per-connection generation signal:
    /// consumers MAY treat any change in `failure_count` between two
    /// observations of the same peer as proof that the established
    /// connection was replaced -- even if both observations see the peer
    /// `Up`, because a full `Up -> Down -> Up` cycle in the gap bumps the
    /// count without leaving a `Down` snapshot to witness.
    ///
    /// `erly-cluster-fanout` relies on this contract: it tags each cached
    /// per-peer `Rpc` with the `failure_count` seen when the `Rpc` was last
    /// used and resets the `Rpc`'s per-connection state (`Rpc::on_disconnect`)
    /// when the count advances, discarding state bound to the dead
    /// connection. A future change that bumped `failure_count` while a peer
    /// stayed `Up` would silently break that consumer (spuriously dropping
    /// live in-flight calls); do not do it.
    pub failure_count: u64,
}

// ---------------------------------------------------------------------------
// FanOutResult / FanOutError / SkipReason
// ---------------------------------------------------------------------------

/// Outcome of a `Pool::fan_out` call.
///
/// The peer set is partitioned into three disjoint buckets:
///
/// - `successes`: peers whose closure returned `Ok(R)`.
/// - `failures`: peers whose closure returned `Err(E)`.
/// - `skipped`: peers not in `Up` state at start-of-call; closure not invoked.
#[derive(Debug, PartialEq, Eq)]
pub struct FanOutResult<R, E> {
    /// Peers for which the closure returned `Ok(R)`.
    pub successes: Vec<(NodeName, R)>,
    /// Peers for which the closure returned `Err(E)`.
    pub failures: Vec<(NodeName, E)>,
    /// Peers not in `Up` state; closure was not invoked.
    pub skipped: Vec<(NodeName, SkipReason)>,
}

/// Error emitted per peer in `FanOutResult::failures` when the pool itself
/// (not the user closure) cannot deliver the operation to the peer.
#[derive(Debug)]
pub enum FanOutError {
    /// The per-peer deadline elapsed before the operation completed.
    Timeout,
    /// The peer left the pool between the start-of-call `Up` snapshot and
    /// dispatch (it was removed, or its actor exited mid-call). This is
    /// peer churn, not a timeout: a cluster losing and regaining peers
    /// produces `PeerGone`, and a consumer tuning `per_peer_timeout` to
    /// chase these is chasing the wrong signal.
    PeerGone,
}

impl std::fmt::Display for FanOutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FanOutError::Timeout => write!(f, "fan-out timed out"),
            FanOutError::PeerGone => write!(f, "peer left the pool before dispatch"),
        }
    }
}

impl std::error::Error for FanOutError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        None
    }
}

/// Reason a peer was skipped during `Pool::fan_out`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// Initial connection is in progress.
    Connecting,
    /// Peer is reconnecting; the next attempt is scheduled.
    Reconnecting {
        /// Attempt number that will fire next.
        attempt: u32,
        /// When the reconnect will fire.
        next_try_at: Instant,
    },
    /// Peer has exhausted reconnect attempts (or policy is `None`).
    Failed {
        /// When the peer entered `Failed` state.
        since: Instant,
    },
    /// The peer was removed from the pool between the start-of-call snapshot
    /// and dispatch (or mid-wait on the `fan_out_wait_connecting` path).
    /// Distinct from [`SkipReason::Connecting`]: the peer is no longer a
    /// member of the pool, not merely still connecting.
    Removed,
}

// ---------------------------------------------------------------------------
// ShutdownResult
// ---------------------------------------------------------------------------

/// Result of a graceful pool shutdown.
///
/// Reports which per-peer workers completed cleanly and which did not.
///
/// For `erly-dist-pool-blocking`: `joined` holds peers whose threads
/// joined before the 10-second deadline; `abandoned` holds peers whose
/// threads did not join in time. Consumers on resource-constrained
/// hardware care about the abandoned set.
///
/// For `erly-dist-pool-tokio`: every peer's actor task is awaited to
/// completion (no timeout). `joined` holds peers that completed without
/// a task panic; `abandoned` holds peers whose tokio task panicked
/// (i.e. `JoinHandle::await` returned a `JoinError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownResult {
    /// Peers whose workers completed cleanly.
    pub joined: Vec<NodeName>,
    /// Peers whose workers did not complete cleanly (timeout elapsed for
    /// blocking; task panic for tokio).
    pub abandoned: Vec<NodeName>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str) -> NodeName {
        NodeName::parse(name).expect("valid node name")
    }

    #[test]
    fn fan_out_result_supports_structural_equality() {
        let n = node("a@localhost");
        let left = FanOutResult {
            successes: vec![(n.clone(), 1u32)],
            failures: vec![(n.clone(), "failed")],
            skipped: vec![(n.clone(), SkipReason::Connecting)],
        };
        let right = FanOutResult {
            successes: vec![(n.clone(), 1u32)],
            failures: vec![(n.clone(), "failed")],
            skipped: vec![(n, SkipReason::Connecting)],
        };

        assert_eq!(left, right);
    }

    #[test]
    fn shutdown_result_supports_clone_and_structural_equality() {
        let result = ShutdownResult {
            joined: vec![node("joined@localhost")],
            abandoned: vec![node("abandoned@localhost")],
        };

        assert_eq!(result.clone(), result);
    }
}
