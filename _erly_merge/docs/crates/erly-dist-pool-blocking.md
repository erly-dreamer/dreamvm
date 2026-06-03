# erly-dist-pool-blocking

Status: anticipated (ADR 0030 re-architecture pending)
Release: v0.1
Layer: 6
Peer-OTP: not directly applicable (pool tier does not call
OTP modules)

## What this crate is

`erly-dist-pool-blocking` is the blocking-runtime multi-peer
connection pool. It owns N peer connections (one TCP socket
per peer via the configured `Adapter` impl) and exposes
`get_or_connect`, `fan_out`, and `poll_events` to drive
connection lifecycle and fan-out operations.

**Architecture shipped today (tick-loop):** A single-threaded
tick-driven model. The consumer calls `Pool::tick` from their
event loop to advance connection state for all peers in one
pass. `Pool<A>` is `!Send` and `!Sync`. All public methods
take `&mut self`.

**ADR 0030 target (thread-per-peer, deferred):** Replaces the
tick loop with one worker thread per peer and `Adapter::waker()`
for cross-thread interruption. Exposes `with_peer(node, |a, rpc|
...)` for consumer operations on a specific peer and
`fan_out(op, timeout)` for parallel operations across every
healthy peer. `Pool<A>: Send` after this redesign. The API
surface in the "Deferred" section below tracks what moves in.

Consumer profile: medium-N blocking workloads -- analyser
CLIs, fleet-survey tools, observer agents that do not want to
bring tokio in. High-N async workloads use the sibling
`erly-dist-pool-tokio`. Both pools share `PoolConfig`,
`PoolEvent`, `PoolError`, and codec; they differ in their I/O
driver.

Initiator-only: manages outbound connections. Inbound
connections (visible-real-node topology) are owned by
`erly-node-blocking`.

## Scope

### Public surface (shipped today)

```rust
pub use erly_erldist::Adapter;
// Shared types come from erly-dist-pool-types (sans-io); both
// runtime pool crates depend on it as siblings.
pub use erly_dist_pool_types::{
    PoolConfig, ReconnectPolicy, PoolEvent, PeerDownReason,
    PeerSnapshot, PeerState, FanOutResult, FanOutError,
    SkipReason, PoolError, ConnectError, ShutdownResult,
};

/// Configuration for the pool.
pub struct PoolConfig {
    pub reconnect: ReconnectPolicy,
    /// Maximum time given to any single adapter poll within one
    /// tick invocation.
    pub tick_interval: Duration,
    pub max_pending_events: usize,
    /// When true, fan_out waits for Connecting peers to reach Up.
    pub fan_out_wait_connecting: bool,
    /// Seed for deterministic jitter in ExponentialBackoff tests.
    /// None uses rand::rng() (thread-local OS-seeded RNG). Using
    /// a u64 seed preserves Clone/Debug on PoolConfig.
    pub jitter_seed: Option<u64>,
}

pub enum ReconnectPolicy {
    None,
    FixedDelay {
        delay: Duration,
        max_attempts: Option<u32>,
    },
    ExponentialBackoff {
        initial: Duration,
        max: Duration,
        multiplier: f32,
        jitter_fraction: f32,
        max_attempts: Option<u32>,
    },
}

pub enum PoolEvent {
    PeerUp { node: NodeName, at: Instant },
    PeerDown { node: NodeName, reason: PeerDownReason, at: Instant },
    ReconnectAttempt { node: NodeName, attempt: u32, at: Instant },
    ReconnectFailed { node: NodeName, attempt: u32, error: String, at: Instant },
    ReconnectGaveUp { node: NodeName, attempts: u32, at: Instant },
    EventsDropped { dropped: usize, at: Instant },
}

pub enum PeerDownReason {
    /// Tick deadline exceeded (peer not responding).
    /// Maps to NodeDownReason::NetTickTimeout.
    PeerNotResponding,
    /// Peer closed cleanly.
    /// Maps to NodeDownReason::ConnectionClosed.
    Closed,
    /// Liveness probe failed on a silent peer.
    /// Source carries the typed probe error; consumers can
    /// downcast rather than string-matching.
    LivenessProbeFailed {
        source: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// Sending a keepalive tick failed (transport write error).
    /// Maps to NodeDownReason::SendNetTickFailed.
    SendNetTickFailed,
    /// Worker thread panicked (Panicked variant in types crate).
    Panicked(String),
    /// Any other adapter-side error.
    /// Source carries the typed adapter error; consumers can
    /// downcast rather than string-matching.
    AdapterError {
        source: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// Local pool initiated the teardown (via remove_peer).
    /// Emitted only when the peer was Up at removal time.
    /// Maps to OTP nodedown_reason => disconnect.
    Disconnect,
}

pub struct PeerSnapshot {
    pub node: NodeName,
    pub state: PeerState,
    pub connected_at: Option<Instant>,
    pub failure_count: u32,
}

pub enum PeerState {
    Connecting,
    Up,
    Reconnecting { attempt: u32, next_try_at: Instant, last_error: String },
    Failed { since: Instant, last_error: String },
}

// FanOutResult uses a generic error type E (from the closure).
// FanOutError is the pool-side error for futures-pool fan-out
// (deferred; see below).
pub struct FanOutResult<R, E> {
    pub successes: Vec<(NodeName, R)>,
    pub failures: Vec<(NodeName, E)>,
    pub skipped: Vec<(NodeName, SkipReason)>,
}

pub enum SkipReason {
    Connecting,
    Reconnecting { attempt: u32, next_try_at: Instant },
    Failed { since: Instant },
}

pub enum PoolError {
    NoSuchPeer { node: NodeName },
    Connect { source: ConnectError },
    Timeout,
}

pub struct ConnectError(pub String);

impl<A: Adapter> Pool<A> {
    pub fn with_connector<F>(config: PoolConfig, connector: F) -> Self
    where F: FnMut(&NodeName) -> Result<A, ConnectError> + 'static;

    pub fn with_liveness_probe<P>(self, probe: P) -> Self
    where P: FnMut(&mut A) -> Result<(), ConnectError> + 'static;

    pub fn with_liveness_probe_interval(self, interval: Duration) -> Self;

    // Peer lifecycle.
    pub fn add_peer(&mut self, node: NodeName);
    /// Remove a peer. Emits PeerDown { Disconnect } when the peer
    /// was Up at removal time, mirroring OTP's nodedown_reason =>
    /// disconnect from net_kernel's do_disconnect/3.
    pub fn remove_peer(&mut self, node: &NodeName);

    // Observability.
    pub fn peer_count(&self) -> usize;
    pub fn peers(&self) -> Vec<PeerSnapshot>;
    pub fn healthy_count(&self) -> usize;

    // Access.
    pub fn get(&mut self, node: &NodeName) -> Option<&mut A>;
    pub fn get_or_connect(&mut self, node: &NodeName)
        -> Result<&mut A, PoolError>;

    // Fan-out. Closure receives (&NodeName, &mut A); returns
    // Ok(R) or Err(E). Up peers invoke; others land in skipped.
    pub fn fan_out<F, R, E>(&mut self, op: F) -> FanOutResult<R, E>
    where F: FnMut(&NodeName, &mut A) -> Result<R, E>;

    // Tick / event drain.
    pub fn tick(&mut self, timeout: Duration) -> Vec<PoolEvent>;
    pub fn poll_events(&mut self) -> Vec<PoolEvent>;
}
```

### Reconnect math

`ExponentialBackoff` computes the delay before attempt `n`
(zero-indexed) as:

```
base_delay = min(initial * multiplier.powi(n), max)
jitter     = jitter_fraction * base_delay * (rng.gen::<f32>() * 2.0 - 1.0)
delay      = max(Duration::ZERO, base_delay + jitter)
```

`jitter_fraction = 0.0` is deterministic backoff;
`jitter_fraction = 1.0` is uniform-random jitter in
`[0, 2 * base_delay]`. The `max` cap applies to the
unjittered `base_delay`, not the post-jitter result.

`FixedDelay` adds no jitter. `max_attempts: None` retries
forever.

`PoolConfig::jitter_seed: Option<u64>` accepts a seed for
deterministic testing; the pool builds a `SmallRng` from the
seed internally. Default `None` uses `rand::rng()`.

### `PeerDownReason` to NodeDownReason mapping

`PeerDownReason` derives from `DistEvent::Closed`'s
`NodeDownReason` payload (ADR 0026):

- `NetTickTimeout`     -> `PeerDownReason::PeerNotResponding`
- `ConnectionClosed`   -> `PeerDownReason::Closed`
- `SendNetTickFailed`  -> `PeerDownReason::SendNetTickFailed`

Plus pool-specific variants:
- `LivenessProbeFailed { source }` from the periodic probe path.
- `AdapterError { source }` from any other adapter-side error.
- `Disconnect` from `remove_peer` on an Up peer.
- `Panicked(payload)` from a caught panic (tokio pool; deferred
  in blocking pool since there are no worker threads).

### `PoolEvent` emission timing

Events emit on state transitions:
- `PeerUp`: fires on every successful transition to `Up` state
  (initial connect after `add_peer`, and every reconnect).
  Consumers distinguishing first-connect vs reconnect correlate
  via `PeerSnapshot::failure_count` (zero on cold-start,
  non-zero on every reconnect).
- `PeerDown`: fires when an `Up` peer transitions out (to
  `Reconnecting` or `Failed`) OR when `remove_peer` is called
  on an `Up` peer (with `reason: Disconnect`). No `PeerDown`
  is emitted when `remove_peer` is called on a non-`Up` peer.
- `ReconnectAttempt` / `ReconnectFailed` / `ReconnectGaveUp`:
  fire on the corresponding reconnect-state-machine events.
- `EventsDropped`: fires when the bounded
  `max_pending_events` queue overflows.

### `EventsDropped` recovery

When the consumer's `poll_events` cadence falls behind, the
queue drops oldest events to make room. The next call to
`poll_events` returns an `EventsDropped { dropped: N }`
marker as the first event in the drain. Consumers seeing
this re-query `peers()` to recover the current state.

### `fan_out_wait_connecting`

Default `false`: peers in `Connecting` state are skipped
(`SkipReason::Connecting` in the result). With `true`:
`fan_out` attempts to tick the peer to `Up` before invoking
`op`. Trade-off: completeness vs latency.

### Composing with `erly-anchor`

Anchors are per-peer ETS keys the consumer registers via
`erly-anchor::cleanup_now`-style protocols. The canonical
recipe for re-installing anchors after a `PeerUp` event:

```rust
loop {
    for event in pool.tick(Duration::from_millis(100)) {
        match event {
            PoolEvent::PeerUp { node, .. } => {
                anchor.install_on(pool.get(&node).unwrap())
            }
            PoolEvent::PeerDown { node, .. } => {
                anchor.note_disconnect(&node);
            }
            _ => {}
        }
    }
}
```

### What's out of scope

#### Deferred -- ADR 0030 (thread-per-peer redesign)

The following items require the thread-per-peer architecture
(ADR 0030) and are deferred until that re-architecture lands:

- `Pool::with_peer(node, |adapter| ...)` -- closure dispatched
  to a per-peer worker thread. Core interaction pattern in the
  ADR 0030 design; tick-loop provides `get`/`get_or_connect`
  instead.
- `Pool::shutdown(timeout) -> ShutdownResult` -- graceful
  per-worker teardown with a deadline. Tick-loop `Pool` is
  dropped; there are no worker threads to join.
- `fan_out(op, per_peer_timeout)` -- per-peer deadlines
  require per-peer workers. Shipped `fan_out` has no timeout.
- `poll_events(timeout: Duration)` -- blocking wait on a
  POSIX self-pipe. Tick-loop `poll_events` is non-blocking
  (drain only).
- `PoolConfig::connect_timeout` -- pool-level connect deadline
  enforced across all connectors. Tick-loop delegates entirely
  to the connector closure.
- `PeerUp { peer_info: PeerInfo, .. }` -- negotiated flags and
  creation number in the `PeerUp` event. Currently `PeerUp`
  carries `{ node, at }` only; `PeerInfo` is available to the
  connector but not surfaced at the pool boundary.
- `FanOutError` as the per-peer error type in `FanOutResult`
  (in place of the user-closure's `E`). The `FanOutError` enum
  is defined in `erly-dist-pool-types` for the thread-per-peer
  fan-out shape (where the pool itself can time out or lose a
  peer mid-dispatch); the tick-loop `fan_out` uses the
  closure's own `E`.
- `Adapter::waker()` / POSIX self-pipe for cross-thread
  interruption. ADR 0028 / ADR 0030.
- Per-peer worker panic recovery (`PeerDown { Panicked }` from
  `catch_unwind`). Tick-loop has no worker threads to panic.
- Tracing instrumentation (`tracing` spans for lifecycle
  events). ADR 0028; deferred until thread-per-peer.

#### Deferred -- other engineering reasons

- **Bounded peer count + eviction policy**: today the pool
  holds up to memory limit. A bounded variant with `add_peer
  -> PoolError::AtCapacity` plus consumer-supplied eviction is
  real policy-design work. Trigger: a 10K+ peer deployment.
  (For 10K+ peers, the tokio sibling is the better answer.)
- **First-class multi-cluster operator API**: today, multiple
  pool instances. A `MultiClusterPool` / `ClusterFleet` type
  managing instances + cross-cluster fan-out is real design
  work spanning pool/node/client tiers. Trigger: consumer
  surfaces concrete shapes.
- **Topology consensus**: surfaced to the consumer via
  per-peer state. First-class consensus reconciliation is
  consumer-policy. Trigger: a consumer requires it.
- **`SendNetTickFailed` typed transport error**: Delivered.
  `NodeDownReason::SendNetTickFailed` now carries
  `source: Arc<dyn Error + Send + Sync + 'static>` at
  event-emission time, matching OTP's
  `{send_net_tick_failed, Error}` 2-tuple. `PeerDownReason::
  SendNetTickFailed` mirrors the same shape and threads the
  source through the pool boundary. `Copy` was dropped from
  `NodeDownReason` (one variant carries `Arc`); `Clone` and
  variant-level `PartialEq`/`Eq`/`Hash` are implemented.

#### Out-of-domain (permanent)

- **Async runtime support.** Handled by sibling
  `erly-dist-pool-tokio` per ADR 0028.
- **Inbound connections / listener semantics.** Owned by
  `erly-node-blocking`.
- **TLS configuration / cookie management.** Connector
  closure's responsibility.
- **Multi-cluster identity.** One pool per cluster.
- **Windows / IOCP support.** Blocking adapter is POSIX-only
  per ADR 0030.
- **Per-peer cookies / per-peer TLS configs.** The connector
  closure can look up per-peer configs based on `&NodeName`;
  no API change needed. Documented as a recipe.

## Definition of done for v0.1

(Applies when the ADR 0030 re-architecture lands.)

- [ ] `cargo build --workspace` clean.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- [ ] `cargo test --workspace` passes.
- [ ] `cargo xtask check-layers` passes; this crate at layer 6.
- [ ] `just preflight` passes.
- [ ] Every public-API item declared in this scope doc exists
  in the implementation.
- [ ] Integration tests for the three pool-level audit
  findings being closed by ADR 0030: connector-blocks-tick
  (slow connector should not stall the pool), serial-per-peer-
  poll (per-peer polls should run concurrently), synchronous-
  probe-blocks-tick (probe should not stall other peers).
- [ ] Worker-panic-isolation test: panic one peer's worker;
  pool emits `PeerDown { Panicked }` and the rest stays healthy.
- [ ] Shutdown-ordering test: `Pool::shutdown(timeout)` joins
  all worker threads cleanly within the timeout.
- [ ] Adapter-waker contract tests: idempotent wake,
  level-triggered re-arm, wake-after-drop is a no-op.
- [ ] `PoolEvent::EventsDropped` test: overflow the bounded
  queue; verify the marker fires and `peers()` recovers state.
- [ ] `with_peer` latency benchmark: target <50us on Linux
  server-class hardware.
- [ ] Idle-CPU benchmark: 100 peers with no traffic; total
  CPU draw <5% of one core on Pi-class hardware.
- [ ] OtpFixture integration tests: connect, send, recv,
  disconnect, reconnect; verify `PeerUp` / `PeerDown` /
  `ReconnectAttempt` event sequences.
- [ ] Sibling-equivalence test (subset): one OtpFixture
  scenario runs against both blocking and tokio pools.
- [ ] Scope doc walked end-to-end against ADR 0005's release-
  readiness checklist.

## Trust model

Per `docs/stewardship/trust-model.md`. Each peer is one the
consumer chose to connect to (via the connector closure);
authentication is at the dist layer. Pool forwards what the
adapter provides.

## Test strategy

- Unit tests per public method.
- Integration tests against `MockAdapter` for lifecycle
  scenarios.
- OtpFixture tests for real-BEAM behaviour.
- Performance tests: idle CPU, `with_peer` latency (ADR 0030),
  `fan_out` throughput.
- The pool inherits the codec's ADR 0008 oracle via the
  underlying adapter; no pool-specific oracle.

## Performance budget

| Workload | Target |
|---|---|
| Idle pool, 100 peers (server-class) | <2% of one core CPU |
| Idle pool, 100 peers (Pi-class) | <5% of one core CPU |
| Idle pool, 1K peers (server-class) | <10% of one core CPU |
| with_peer latency (server-class, ADR 0030) | <50us per call |
| with_peer latency (Pi-class, ADR 0030) | <100us per call |
| fan_out, 100 peers, no contention | max(per-peer latency) |
| Memory per peer | ~8KB worker stack (ADR 0030) + small state |
| Max peer count | ~1-2K (OS thread limit, ADR 0030) |

Hardware context: server-class = modern x86_64 (4+ cores,
multi-GHz); Pi-class = Raspberry Pi 4/5 (ARM, ~1.5GHz). For
>1-2K peers, use the tokio sibling.

## Runtime stance

Blocking only. Tick-loop today; `std::thread::spawn` workers
per ADR 0030. POSIX-only (Linux, macOS, FreeBSD, illumos).
Windows is out-of-domain.

## Dependencies

- `erly-erldist` (Adapter trait)
- `erly-dist-pool-types` (shared types)
- `erly-symbols` (NodeName)
- `rand` (jitter math)

## Notes on design choices

### Why tick-loop rather than thread-per-peer today

The tick-loop shape was the prior design. ADR 0030 documents
why thread-per-peer is the right long-term architecture (fixes
connector-blocks-tick, serial-per-peer-poll,
synchronous-probe-blocks-tick). The tick-loop is kept as a
stepping stone: it is functional for its niche (medium-N,
single-threaded event loop consumers) while the thread-per-peer
redesign stabilises.

### Why `fan_out` takes `&mut self` (not `&self`)

Thread-per-peer `fan_out` uses `&self` (workers hold the
adapters; dispatch is via channels). Tick-loop `fan_out` needs
`&mut self` because it calls the connector and advances peer
state during the call. This difference is per-architecture and
resolves with ADR 0030.

### Why `jitter_seed: Option<u64>` instead of `Box<dyn RngCore>`

A boxed `RngCore` breaks `Clone` and `Debug` on `PoolConfig`.
A `u64` seed preserves both while supporting deterministic
testing. The pool rebuilds a `SmallRng` from the seed on each
backoff calculation; the seed is stateless per call, which is
the right behaviour for reproducible tests.

### Why `remove_peer` emits `PeerDown { Disconnect }` only for Up peers

OTP's `net_kernel` signals `nodedown_reason => disconnect`
only when the existing connection was in `up` state
(`do_disconnect/3` at `net_kernel.erl:2125`). A peer in
`Connecting` or `Reconnecting` state has no live OTP
connection to report down; emitting `PeerDown` for those
states would be a false lifecycle event. `Failed` peers
are already terminal. Only `Up` peers have a live connection
that is being torn down.

### Open questions (with engineering reason)

1. **Bounded peer count + eviction**: not in v0.1. Trigger:
   a 10K+ peer deployment.
2. **First-class multi-cluster API**: not in v0.1. Trigger:
   consumer surfaces concrete cross-cluster semantics.
3. **Topology consensus**: not in v0.1. Consumer policy.
4. **PeerReconnected variant**: not in v0.1; consumers
   correlate via `failure_count`.
5. **`fan_out` parallel benchmark workload.** ADR 0030 names a
   thread-per-peer `fan_out` whose wall-clock improvement over
   the tick-loop is workload-dependent. The benchmark that lands
   alongside the ADR 0030 rebuild needs a workload representative
   of consumer pain (e.g. `erly-cluster-fanout`'s
   `rpc:call(Mod, Fun, Args)` against N peers under variable
   per-peer latency). Trigger: pick the workload during the ADR
   0030 rebuild; current candidates are `cluster_state_snapshot`
   (read-heavy, low compute) and a synthetic `sleep(1ms..50ms)`
   per peer (latency-distribution stress).
