//! Shared types for the dist-pool tier: events, config, snapshots, and fan-out results.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_symbols::NodeName;
use rand::{Rng as _, SeedableRng as _};

use crate::pool::error::ConnectError;

// ---------------------------------------------------------------------------
// ReconnectPolicy
// ---------------------------------------------------------------------------

/// Reconnect behaviour after a peer drops.
///
/// `None` means no reconnect: on the first error the peer transitions to
/// `Failed` and stays there until the caller re-arms it via
/// `Pool::add_peer` or `Pool::add_peer_with_policy`.
///
/// `FixedDelay` fires reconnects at a fixed cadence without jitter.
/// Callers wanting jittered fixed delays use `ExponentialBackoff {
/// multiplier: 1.0, ... }`.
///
/// `ExponentialBackoff` scales the delay up to `max`, optionally with
/// symmetric jitter. For attempt `n` (1-indexed) the base delay is
/// `initial * multiplier^(n-1)`, capped at `max`. With
/// `jitter_fraction > 0`, a uniform sample in `[0, 1)` is mapped to
/// the range `[-jitter_fraction * capped, +jitter_fraction * capped]`
/// and added to the base, then clamped to a non-negative delay.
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
        /// Base delay applied at the first reconnect attempt.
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
/// Passed to the pool constructor. See `PoolConfig::default` for the
/// defaults.
pub struct PoolConfig {
    /// Reconnect behaviour when a peer drops.
    pub reconnect: ReconnectPolicy,

    /// Upper bound a tick-based pump would give to any single adapter's
    /// `poll` call within one tick. Typical cluster-scale value: 100 ms.
    ///
    /// Not read by either shipped pool: the blocking pool drives one OS
    /// thread per peer (no tick to bound), and the tokio pool drives
    /// each peer in its own task. The field is retained for parity
    /// across the sibling pools.
    pub tick_interval: Duration,

    /// Maximum number of events buffered in the pool's internal queue.
    ///
    /// Both the blocking and tokio pools enforce this cap directly at
    /// publication so worker-to-coordinator event memory stays bounded even
    /// when the caller stops draining. Past the cap the blocking pool drops
    /// its oldest queued event and the tokio pool's `poll_events` queue
    /// discards the new one; either way the next
    /// [`PoolEvent::EventsDropped`] marker counts the loss. Zero keeps no
    /// events queued at all.
    pub max_pending_events: usize,

    /// When `true`, `fan_out` waits (up to the per-call adapter timeout)
    /// for `Connecting` peers to reach `Up` before invoking the closure on
    /// them. Default: `false`.
    ///
    /// Both runtime-specific pools share the per-peer deadline between
    /// waiting for the connection and running the fan-out operation.
    pub fan_out_wait_connecting: bool,

    /// Seed for deterministic jitter in `ExponentialBackoff` tests.
    ///
    /// `None` uses the thread-local OS-seeded RNG. Supply `Some(seed)`
    /// in tests for reproducible reconnect timing. Stored as `u64` so
    /// `PoolConfig` keeps `Clone` and `Debug`.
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
    /// reconnect. Callers distinguishing "first connect" from "reconnect"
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
        /// Typed error from the connector or liveness probe.
        error: ConnectError,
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
    /// because the caller fell behind `PoolConfig::max_pending_events`.
    ///
    /// Emitted at the head of the next event drain so the caller
    /// learns about the gap before processing any subsequent events.
    /// The `dropped` count aggregates everything lost since the last
    /// `EventsDropped` marker; a caller maintaining a local mirror
    /// of peer state should reconcile via `Pool::peers` on receipt,
    /// since lifecycle events (`PeerUp`, `PeerDown`) may be among the
    /// lost ones.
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
    /// single `Closed` reason covers it.
    Closed,
    /// An adapter-level error broke the connection.
    ///
    /// `source` carries the typed adapter error so callers can downcast
    /// to the concrete error type. The source chain is preserved through
    /// the `Arc<dyn Error>`. `Arc` permits `Clone` on the outer event
    /// type.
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
    /// panic and emits this event; other peers in the same pool are
    /// unaffected. The peer then follows the configured `ReconnectPolicy`,
    /// the same path as a connect failure.
    Panicked(String),
    /// The local pool initiated the teardown for this peer (via
    /// `Pool::remove_peer` or `Pool::shutdown`). The connection was not
    /// lost on its own; the caller asked for it to go away.
    ///
    /// Matches OTP `net_kernel`'s `nodedown_reason => disconnect`, which is
    /// surfaced via `monitor_nodes/2` when the local node initiated the
    /// disconnect (see `kernel/src/net_kernel.erl` `do_disconnect/3`:
    /// `exit(Ctrlr, disconnect)`, and the `nodedown_reasons` documentation
    /// block). Callers maintaining a mirror of peer state see the same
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
            Self::AdapterError { source } => write!(f, "adapter error: {source}"),
            Self::SendNetTickFailed { source } => {
                write!(f, "failed to send keepalive tick to peer: {source}")
            }
            Self::Panicked(payload) => write!(f, "actor panicked: {payload}"),
            Self::Disconnect => write!(f, "local pool initiated disconnect"),
        }
    }
}

impl std::error::Error for PeerDownReason {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::AdapterError { source } | Self::SendNetTickFailed { source } => {
                Some(source.as_ref())
            }
            Self::PeerNotResponding | Self::Closed | Self::Panicked(_) | Self::Disconnect => None,
        }
    }
}

/// Most recent failure that moved a peer out of the `Up` state.
///
/// Connector and liveness-probe failures retain their typed
/// [`ConnectError`] source. Failures after a connection reached `Up` retain
/// the typed [`PeerDownReason`] emitted with the corresponding
/// [`PoolEvent::PeerDown`].
#[derive(Debug, Clone)]
pub enum PeerFailure {
    /// A connector or liveness probe failed before the peer reached `Up`.
    Connect(ConnectError),
    /// An established connection went down.
    Down(PeerDownReason),
}

impl fmt::Display for PeerFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(error) => error.fmt(f),
            Self::Down(reason) => reason.fmt(f),
        }
    }
}

impl std::error::Error for PeerFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connect(error) => Some(error),
            Self::Down(reason) => Some(reason),
        }
    }
}

// ---------------------------------------------------------------------------
// PeerState / PeerSnapshot
// ---------------------------------------------------------------------------

/// Current lifecycle state of a peer managed by the pool.
#[derive(Debug, Clone)]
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
        /// Typed failure that caused the current reconnect backoff.
        last_error: PeerFailure,
    },
    /// The peer has failed and will not be retried (either
    /// `ReconnectPolicy::None`, or `max_attempts` exhausted).
    Failed {
        /// When the peer entered the `Failed` state.
        since: Instant,
        /// Typed failure that exhausted reconnect attempts.
        last_error: PeerFailure,
    },
}

/// Snapshot of a single peer's state for observability.
#[derive(Debug, Clone)]
pub struct PeerSnapshot {
    /// The peer's node name.
    pub node: NodeName,
    /// Current lifecycle state.
    pub state: PeerState,
    /// When the peer's current connection reached `Up` state.
    ///
    /// `Some` only while the snapshot reports [`PeerState::Up`]; the
    /// connecting, reconnecting, and failed states carry no stored
    /// connection timestamp, so this is not a last-ever `Up` time.
    pub connected_at: Option<Instant>,
    /// Per-peer connection generation: the number of teardowns plus failed
    /// (re)connect attempts observed since `add_peer`.
    ///
    /// # Contract
    ///
    /// This counter increments exactly once per connection teardown
    /// (an established `Up` connection lost) or per failed connect /
    /// reconnect attempt, and never while a live connection remains
    /// `Up`. It is therefore a per-connection generation signal: a
    /// caller may treat any change in `failure_count` between two
    /// observations of the same peer as proof that the established
    /// connection was replaced, even if both observations see the peer
    /// `Up`. A full `Up -> Down -> Up` cycle in the gap bumps the count
    /// without leaving a `Down` snapshot to witness.
    ///
    /// Callers that cache per-connection state on a peer (for example
    /// an RPC handle bound to a specific socket) use this counter to
    /// detect that the underlying connection has been replaced and the
    /// cached state must be discarded.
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
    /// produces `PeerGone`, and a caller tuning `per_peer_timeout` to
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

/// Uniform sample in `[0, 1)` for one reconnect delay.
///
/// Without a seed each call draws from the OS-seeded thread RNG. With a seed
/// the sample is a pure function of `(seed, peer, attempt)`: reproducible for
/// a fixed seed, different across a peer's attempts and across peers, and
/// independent of how worker threads or tasks interleave.
pub(crate) fn sample_jitter(seed: Option<u64>, node: &NodeName, attempt: u32) -> f32 {
    match seed {
        Some(seed) => {
            // FNV-1a over the peer name keeps the mix stable across Rust
            // releases (unlike `DefaultHasher`).
            let mut mixed = seed ^ 0xcbf2_9ce4_8422_2325;
            for byte in node.as_str().bytes() {
                mixed = (mixed ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            let mixed = mixed.wrapping_add(u64::from(attempt).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            rand::rngs::SmallRng::seed_from_u64(mixed).random()
        }
        None => rand::rng().random(),
    }
}

// ---------------------------------------------------------------------------
// ShutdownResult
// ---------------------------------------------------------------------------

/// Result of a graceful pool shutdown.
///
/// Reports which per-peer workers completed cleanly and which did not.
///
/// For the blocking pool: `joined` holds peers whose threads
/// joined before the 10-second deadline; `panicked` holds peers whose
/// threads finished by panicking; `abandoned` holds peers whose
/// threads did not finish in time. Callers on resource-constrained
/// hardware care about the abandoned set.
///
/// For the tokio pool: all peer actors share one 10-second
/// shutdown deadline. `joined` holds peers that completed cleanly;
/// `abandoned` holds peers whose host completion failed or whose actor
/// did not complete before the deadline. Overdue tokio tasks are aborted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownResult {
    /// Peers whose workers completed cleanly.
    pub joined: Vec<NodeName>,
    /// Peers whose worker thread finished but had panicked (blocking pool
    /// only; the tokio pool reports such peers in `abandoned`).
    pub panicked: Vec<NodeName>,
    /// Peers whose workers did not complete cleanly before the deadline.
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
            panicked: vec![node("panicked@localhost")],
            abandoned: vec![node("abandoned@localhost")],
        };

        assert_eq!(result.clone(), result);
    }

    #[test]
    fn seeded_jitter_is_reproducible_and_varies_by_attempt_and_peer() {
        let a = node("a@localhost");
        let b = node("b@localhost");
        assert_eq!(
            sample_jitter(Some(7), &a, 3),
            sample_jitter(Some(7), &a, 3),
            "a fixed (seed, peer, attempt) reproduces its sample"
        );
        let by_attempt: Vec<f32> = (1..=8).map(|n| sample_jitter(Some(7), &a, n)).collect();
        assert!(
            by_attempt.windows(2).all(|w| w[0] != w[1]),
            "consecutive attempts draw different samples: {by_attempt:?}"
        );
        let by_peer = [sample_jitter(Some(7), &a, 1), sample_jitter(Some(7), &b, 1)];
        assert_ne!(by_peer[0], by_peer[1], "peers at one attempt must differ");
        assert_ne!(
            sample_jitter(Some(7), &a, 1),
            sample_jitter(Some(8), &a, 1),
            "the seed matters"
        );
        assert!(by_attempt.iter().all(|s| (0.0..1.0).contains(s)));
    }
}
