# erly-dist-pool-blocking

Status: ready
Release: v0.1
Layer: 6
Peer-OTP: not directly applicable (pool tier does not call
OTP modules)

## What this crate is

`erly-dist-pool-blocking` is the blocking multi-peer connection pool
per ADR 0030. It owns N peer connections (one TCP socket per peer via
the configured `Adapter` impl) and exposes `with_peer`, `fan_out`, and
`poll_events` to drive connection lifecycle and fan-out operations.

**Architecture (thread-per-peer, ADR 0030):** One worker thread per
peer. Each worker blocks in `adapter.poll(LONG_TIMEOUT)` and wakes on
I/O or an explicit `waker.wake()` call from the coordinator (via the
`Adapter::Waker` associated type). Workers self-drive: no caller-
driven `tick` call. Callers use `with_peer` for per-peer operations
and `fan_out` for parallel fleet-wide operations. `Pool<A>: Send` when
`A: Adapter + Send + 'static`.

Caller profile: medium-N blocking workloads -- analyser CLIs,
fleet-survey tools, observer agents that do not want to bring tokio in.
High-N async workloads use the sibling `erly-dist-pool-tokio`. Both
pools share `PoolConfig`, `PoolEvent`, `PoolError`, and codec; they
differ in their I/O driver.

Initiator-only: manages outbound connections. Inbound connections
(visible-real-node topology) are owned by `erly-node-blocking`.

## Scope

### Public surface

```rust
pub use erly_erldist::Adapter;
pub use erly_rpc::LocalCaller;
pub use erly_symbols::NodeName;      // peers are addressed by NodeName
// Shared types from erly-dist-pool-types (sans-io).
pub use erly_dist_pool_types::{
    PoolConfig, ReconnectPolicy, PoolEvent, PeerDownReason,
    PeerFailure, PeerSnapshot, PeerState, FanOutResult, FanOutError,
    SkipReason, PoolError, ConnectError, ShutdownResult,
};

pub struct PoolConfig {
    pub reconnect: ReconnectPolicy,
    /// Maximum time given to any single adapter poll within one
    /// tick invocation. Retained for API compat; not used by
    /// the thread-per-peer model internally.
    pub tick_interval: Duration,
    pub max_pending_events: usize,
    /// Wait for Connecting peers within the fan-out deadline.
    pub fan_out_wait_connecting: bool,
    /// Seed for deterministic jitter in ExponentialBackoff tests.
    pub jitter_seed: Option<u64>,
}

pub enum ReconnectPolicy {
    None,
    FixedDelay { delay: Duration, max_attempts: Option<u32> },
    ExponentialBackoff {
        initial: Duration, max: Duration,
        multiplier: f32, jitter_fraction: f32,
        max_attempts: Option<u32>,
    },
}

pub enum PoolEvent {
    PeerUp { node: NodeName, at: Instant },
    PeerDown { node: NodeName, reason: PeerDownReason, at: Instant },
    ReconnectAttempt { node: NodeName, attempt: u32, at: Instant },
    ReconnectFailed {
        node: NodeName, attempt: u32, error: ConnectError, at: Instant
    },
    ReconnectGaveUp { node: NodeName, attempts: u32, at: Instant },
    EventsDropped { dropped: usize, at: Instant },
}

pub enum PeerDownReason {
    PeerNotResponding,
    Closed,
    AdapterError {
        source: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    SendNetTickFailed {
        source: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    Panicked(String),
    Disconnect,
}

pub struct PeerSnapshot {
    pub node: NodeName,
    pub state: PeerState,
    pub connected_at: Option<Instant>,
    pub failure_count: u64,
}

pub enum PeerState {
    Connecting,
    Up,
    Reconnecting {
        attempt: u32,
        next_try_at: Instant,
        last_error: PeerFailure,
    },
    Failed { since: Instant, last_error: PeerFailure },
}

pub struct FanOutResult<R, E> {
    pub successes: Vec<(NodeName, R)>,
    pub failures: Vec<(NodeName, E)>,
    pub skipped: Vec<(NodeName, SkipReason)>,
}

pub enum FanOutError {
    Timeout,
    PeerGone,
}

pub enum PoolError {
    NoSuchPeer { node: NodeName },
    PeerUnavailable { node: NodeName, state: PeerState },
    PeerExited { node: NodeName },
}

pub struct ConnectError { /* typed source behind Arc */ }

pub enum PeerFailure {
    Connect(ConnectError),
    Down(PeerDownReason),
}

pub struct ShutdownResult {
    pub joined: Vec<NodeName>,
    pub abandoned: Vec<NodeName>,
}

impl<A: Adapter + Send + 'static> Pool<A> {
    /// Create a pool. `local_caller` is the local-side identity used
    /// to construct per-peer `Rpc` state machines on worker threads.
    pub fn with_connector<F>(
        config: PoolConfig,
        local_caller: LocalCaller,
        connector: F,
    ) -> Self
    where F: Fn(&NodeName) -> Result<A, ConnectError> + Send + Sync + 'static;

    /// Attach a liveness probe run on every freshly-connected adapter
    /// before the pool declares the peer `Up`.
    pub fn with_liveness_probe<P>(mut self, probe: P) -> Self
    where P: Fn(&mut A) -> Result<(), ConnectError> + Send + Sync + 'static;

    // Peer lifecycle.
    pub fn add_peer(&mut self, node: NodeName);
    pub fn add_peer_with_policy(
        &mut self,
        node: NodeName,
        reconnect: ReconnectPolicy,
    );
    pub fn remove_peer(&mut self, node: &NodeName);

    // Observability. Note: `peers()` and `healthy_count()` take
    // `&mut self` to drain worker events before snapshotting.
    pub fn peer_count(&self) -> usize;
    pub fn peers(&mut self) -> Vec<PeerSnapshot>;
    pub fn healthy_count(&mut self) -> usize;

    /// Run `f` on the named peer's adapter and Rpc on the worker
    /// thread. Blocks until the worker completes `f`.
    pub fn with_peer<F, R>(&mut self, node: &NodeName, f: F)
        -> Result<R, PoolError>
    where F: FnOnce(&mut A, &mut Rpc) -> R + Send + 'static,
          R: Send + 'static;

    /// Run `op` against every peer currently in `Up` state in
    /// parallel. Each worker runs `op` on its adapter; results are
    /// collected with `per_peer_timeout` as the per-peer budget.
    ///
    /// The closure receives `(&NodeName, &mut A, &mut Rpc)`. The node
    /// name is included so callers can look up per-peer state inside
    /// the closure without a separate capture map (blocking-pool
    /// extension over the tokio sibling's signature).
    pub fn fan_out<F, R>(
        &mut self,
        op: F,
        per_peer_timeout: Duration,
    ) -> FanOutResult<R, FanOutError>
    where F: Fn(&NodeName, &mut A, &mut Rpc) -> R
              + Send + Sync + Clone + 'static,
          R: Send + 'static;

    /// Drain lifecycle events. Blocks up to `timeout` for the first
    /// event; subsequent events are drained non-blocking.
    /// Pass `Duration::ZERO` for a pure non-blocking drain.
    pub fn poll_events(&mut self, timeout: Duration) -> Vec<PoolEvent>;

    /// Explicit teardown; also runs in Drop. Signals every worker before
    /// waiting, then gives the whole worker set a 10-second grace period.
    /// Stuck workers are detached and reported in `ShutdownResult::abandoned`.
    pub fn shutdown(self) -> ShutdownResult;
}
```

The liveness probe runs before the pool publishes `PeerUp`. A probe failure
therefore follows the failed-connection path (`ReconnectFailed`, then retry or
`ReconnectGaveUp`); it does not emit `PeerDown` for a peer that was never up.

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
deterministic testing; the pool builds a `SmallRng` from the seed
internally. Default `None` uses `rand::rng()`.

### `PeerDownReason` to NodeDownReason mapping

`PeerDownReason` derives from `DistEvent::Closed`'s
`NodeDownReason` payload (ADR 0026):

- `NetTickTimeout`     -> `PeerDownReason::PeerNotResponding`
- `ConnectionClosed`   -> `PeerDownReason::Closed`
- `SendNetTickFailed`  -> `PeerDownReason::SendNetTickFailed`

Only this typed `NodeDownReason` controls those classifications.
Generic adapter poll or send errors surface as
`PeerDownReason::AdapterError` with their typed source preserved;
neither pool infers a reason from the error's display text.

Plus pool-specific variants:
- `AdapterError { source }` from any other adapter-side error.
- `Disconnect` from `remove_peer` on an Up peer.
- `Panicked(payload)` from a caught worker panic (worker thread
  exits; pool emits `PeerDown { reason: Panicked }` and routes
  through the reconnect policy).

### Waker bootstrap

The adapter (and its waker) are created inside the worker thread. A
shared latest-value slot is passed at spawn; the worker replaces it
after every successful connection, before emitting `PeerUp`. This
includes reconnects, so `with_peer` and `fan_out` never keep waking a
socket generation that has already been discarded. Until the first
waker is installed, commands sent via `cmd_tx` are still processed on
the next `poll()` return (at most `WORKER_POLL_TIMEOUT = 100ms`).

The 100 ms value is a deliberate choice: mock-adapter tests use a
no-op `MockWaker`, so the worker actually sleeps the full timeout on
each idle poll cycle; bumping it higher would proportionally slow those
tests. For production `DistConnection` adapters the value is
immaterial -- `wake()` interrupts `select(2)` immediately. The 100 ms
ceiling also bounds worst-case command latency for any future adapter
that does not honour the waker. (See the `WORKER_POLL_TIMEOUT` comment
in `pool.rs` for the full rationale.)

### `with_peer` latency model

1. Coordinator sends cmd via `cmd_tx.send(cmd)`.
2. Coordinator calls `peer_handle.waker.wake()` to interrupt the
   in-flight `poll`.
3. `poll` returns promptly; worker drains cmd and runs the closure.
4. Closure sends result via `reply_tx`; coordinator blocks on
   `reply_rx.recv()`.

Latency: one channel send + one pipe write + kernel scheduler wakeup.
Single-digit microseconds typical on a server-class host.

### `fan_out` parallelism

Dispatches to all Up peers simultaneously: each peer gets a command
in `cmd_tx` and a `waker.wake()`. Then collects from per-peer reply
channels with `per_peer_timeout` as a shared deadline. Overall wall
time is `max(per-peer latency for the slowest peer)`; earlier peers'
results arrive sooner.

Pool-level errors (timeout, peer gone mid-dispatch) land in the
`failures` bucket as `FanOutError` values. Closure results land in
`successes`. Non-Up peers land in `skipped`.

### `PoolEvent` emission timing

Events emit on state transitions:
- `PeerUp`: fires on every successful transition to `Up` state.
- `PeerDown`: fires when an `Up` peer transitions out (to
  `Reconnecting` or `Failed`) OR when `remove_peer` is called on
  an `Up` peer (with `reason: Disconnect`).
- `ReconnectAttempt` / `ReconnectFailed` / `ReconnectGaveUp`:
  fire on the corresponding reconnect-state-machine events.
- `EventsDropped`: fires when the bounded `max_pending_events`
  queue overflows.

Events are emitted on worker threads via an unbounded channel and
buffered in the pool's coordinator. `poll_events` drains the channel
and returns the buffered events.

### `EventsDropped` recovery

When the caller's `poll_events` cadence falls behind, the queue
drops oldest events to make room. The next `poll_events` returns an
`EventsDropped { dropped: N }` marker as the first event. Callers
seeing this re-query `peers()` to recover the current state.

### `fan_out_wait_connecting`

Default `false`: peers in `Connecting` state are skipped. With `true`,
already-`Up` peers are dispatched immediately while `fan_out` waits on
worker lifecycle events for connecting peers. Each peer shares the
call's `per_peer_timeout` between reaching `Up` and running the
operation. A peer that does not reach `Up` before the deadline is
reported in `skipped` with its latest state.

### What's out of scope

#### Deferred -- engineering reason

- `Pool::with_liveness_probe_interval(interval)` (speculative
  ergonomics) -- periodic probe on silently-wedged peers.
  The existing `with_liveness_probe` runs on connect; the
  interval variant is an enhancement whose API shape (deadline
  vs interval, probe-in-poll vs separate thread) has no
  caller to anchor it. The worker-thread model can absorb
  this inside the poll loop once the shape is picked.
- `PoolConfig::connect_timeout` -- pool-level connector
  deadline. Connectors receive `&NodeName` and can enforce
  their own timeout inline today (the connector closure owns
  the connect call). A pool-level timeout would duplicate
  that; deferred until a caller wants it measured at the pool
  boundary rather than inside the connector.
- `PeerUp { peer_info: PeerInfo, .. }` (speculative ergonomics)
  -- negotiated flags in the event. `PeerInfo` is available
  to the connector; surfacing it at the pool boundary is a
  minor API addition that waits for a caller that needs the
  flags at the event layer rather than inside the connector.
#### Out-of-domain (permanent)

- **Async runtime support.** Handled by `erly-dist-pool-tokio`.
- **Inbound connections / listener semantics.** Owned by
  `erly-node-blocking`.
- **TLS configuration / cookie management.** Connector's responsibility.
- **Multi-cluster identity.** One pool per cluster.
- **Windows / IOCP support.** Blocking adapter is POSIX-only (ADR 0030).
- **Per-peer cookies / per-peer TLS configs.** The connector closure
  can look up per-peer configs based on `&NodeName`; no API change needed.
- **Bounded peer count + eviction policy.** The thread-per-peer
  model caps practical peer counts around 1-2K (OS thread limit,
  ADR 0030). Deployments beyond that use the tokio sibling; an
  eviction policy is a higher-level concern.
- **First-class multi-cluster operator API.** One pool per cluster
  is the design; cross-cluster semantics belong to a higher-level
  orchestration layer, not the per-cluster pool.
- **Topology consensus.** Caller policy.

## Definition of done for v0.1

All items verified:

- [x] `cargo build --workspace` clean.
- [x] `cargo clippy --workspace --all-targets -- -D warnings` clean.
- [x] `cargo test --workspace` passes (mock tests + OtpFixture real-OTP
  tests where `epmd`/`erl` are available; the realotp suite self-skips
  gracefully when OTP is absent).
- [x] `cargo xtask check-layers` passes; this crate at layer 6.
- [x] `just preflight` passes.
- [x] Every public-API item declared in this scope doc exists in the
  implementation: `with_connector`, `with_liveness_probe`, `add_peer`,
  `add_peer_with_policy`, `remove_peer`, `with_peer`, `fan_out`,
  `poll_events`, `shutdown`, `peers`, `healthy_count`, `peer_count`.
- [x] Pool-level audit findings closed: connector-blocks-tick
  (connector runs on the worker thread), serial-per-peer-poll
  (per-peer polls run in parallel on per-peer threads),
  synchronous-probe-blocks-tick (probe runs on the worker thread
  between polls, local to that peer).
- [x] Lifecycle tests: connecting-to-Up, connect-failure, reconnect
  after failure, max-attempts, peer-down on adapter close, fan_out
  on Up/Failed/empty pools, `with_peer` on Up/unknown peer,
  `poll_events(ZERO)` is non-blocking, `remove_peer` Disconnect
  event, peer_count tracking, nodedown-reason mapping.
- [x] `fan_out_wait_connecting` dispatches peers that reach `Up`
  within the operation deadline and skips them immediately when
  disabled.
- [x] Each peer `Rpc` receives the adapter's handshake-negotiated
  `DFLAG_SPAWN` capability, and reconnect replaces the prior
  connection's waker.

Benchmarks and the ADR 0030 "idle-CPU" and "with_peer latency" targets
are tracked as deferred; see `docs/stewardship/performance-bar.md`.
The budget targets in the table below are conservative and declared;
benchmark verification waits for a realistic caller workload.

## Trust model

Per `docs/stewardship/trust-model.md`. Each peer is one the caller
chose to connect to (via the connector closure); authentication is at
the dist layer. Pool forwards what the adapter provides.

## Test strategy

- Unit tests per public method.
- Integration tests against `MockAdapter` for lifecycle scenarios.
- OtpFixture tests for real-BEAM behaviour.
- The pool inherits the codec's ADR 0008 oracle via the underlying
  adapter; no pool-specific oracle.

## Performance budget

| Workload | Target |
|---|---|
| Idle pool, 100 peers (server-class) | <2% of one core CPU |
| Idle pool, 100 peers (Pi-class) | <5% of one core CPU |
| Idle pool, 1K peers (server-class) | <10% of one core CPU |
| with_peer latency (server-class) | <50us per call |
| with_peer latency (Pi-class) | <100us per call |
| fan_out, 100 peers, no contention | max(per-peer latency) |
| Memory per peer | ~8KB worker stack + small state |
| Max peer count | ~1-2K (OS thread limit, ADR 0030) |

Benchmarks deferred; the targets above are conservative and declared.
Benchmark verification waits for a realistic caller workload.

## Runtime stance

Blocking only. POSIX-only (Linux, macOS, FreeBSD, illumos). Windows
is out-of-domain (use the tokio sibling for Windows deployments).

## Dependencies

- `erly-erldist` (Adapter trait + AdapterWaker)
- `erly-rpc` (Rpc state machine for worker threads)
- `erly-dist-pool-types` (shared types)
- `erly-symbols` (NodeName)
- `crossbeam-channel` (cmd/event/reply channels)
- `rand` (jitter math)

## Notes on design choices

### Why `fan_out` closure gets `&NodeName`

The tokio pool's `fan_out` closure is `Fn(&mut A, &mut Rpc) -> Future`.
The blocking pool adds `&NodeName` as the first argument because
blocking callers commonly need the node name inside the closure to
look up per-peer state (e.g. `erly-cluster-fanout` looks up per-peer
Rpc state, `erly-cover-blocking` looks up per-peer cover config). In
the tokio model this lookup is done in the actor; in the blocking model
it is done in the closure. The extra argument is a deliberate
ergonomic difference, documented in the scope doc rather than silently
diverging from the tokio sibling.

### Why `connector` is `Fn` (not `FnMut`)

The connector is `Arc<dyn Fn + Send + Sync>` so it can be shared
across worker threads (each reconnect calls the connector from its
worker thread). `FnMut` would require a `Mutex<Box<dyn FnMut>>` per
connector call (defeating the thread-per-peer point) or restrict
reconnects to the coordinator thread (the old tick-loop approach).
Connectors that need mutable state capture an `Arc<Mutex<...>>` in
their closure.

### Why `peers()` and `healthy_count()` take `&mut self`

Both methods drain the worker event channel before snapshotting. If
they took `&self`, callers would get stale snapshots that missed
events emitted since the last `poll_events` call. The `&mut self`
signature makes the drain visible to the caller.

### Why `jitter_seed: Option<u64>` instead of `Box<dyn RngCore>`

A boxed `RngCore` breaks `Clone` and `Debug` on `PoolConfig`.
A `u64` seed preserves both while supporting deterministic testing.
The pool rebuilds a `SmallRng` from the seed on each backoff
calculation; the seed is stateless per call, which is the right
behaviour for reproducible tests.

### Why `remove_peer` emits `PeerDown { Disconnect }` only for Up peers

OTP's `net_kernel` signals `nodedown_reason => disconnect` only when
the existing connection was in `up` state. A peer in `Connecting` or
`Reconnecting` state has no live OTP connection to report down.
Only `Up` peers have a live connection being torn down.

### Open questions (with engineering reason)

1. **Bounded peer count + eviction**: not in v0.1. The thread-per-
   peer model caps practical peer counts around 1-2K; for >1-2K
   peers, use the tokio sibling. An eviction policy is a higher-
   level concern.
2. **First-class multi-cluster API**: not in v0.1. One pool per
   cluster is the design; cross-cluster semantics belong to a
   higher-level orchestration layer.
3. **`fan_out` parallel benchmark workload**: deferred. Benchmark
   verification waits for a realistic caller workload.
