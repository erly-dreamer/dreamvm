# rizer-dist-pool-blocking

Status: anticipated (replaces `rizer-dist-pool` after ADR 0028
+ ADR 0030 + ADR 0032 land)
Release: v0.1
Layer: 6
Peer-OTP: not directly applicable (pool tier does not call
OTP modules)

## What this crate is

`rizer-dist-pool-blocking` is the blocking-runtime multi-peer
connection pool. It owns N peer connections (one TCP socket
per peer via the configured `Adapter` impl), runs one worker
thread per peer, and exposes a `with_peer(node, |adapter, rpc|
...)` API for consumer operations on a specific peer plus
`fan_out(op, timeout)` for parallel operations across every
healthy peer.

The renamed crate (formerly `rizer-dist-pool`) takes a major
internal redesign per ADR 0030: the single-threaded tick loop
is replaced by thread-per-peer with `Adapter::waker()` for
cross-thread interruption. The pool-level audit findings about
connector blocking the tick, serial per-peer polling, and
synchronous probes blocking the tick are all resolved by the
new topology.

Consumer profile: medium-N blocking workloads -- analyser
CLIs, fleet-survey tools, observer agents that do not want to
bring tokio in. High-N async workloads use the sibling
`rizer-dist-pool-tokio`. Both pools share `PoolConfig`,
`PoolEvent`, `PoolError`, and codec; they differ in their I/O
driver.

Initiator-only: manages outbound connections. Inbound
connections (visible-real-node topology) are owned by
`rizer-node-blocking`.

## Scope

### Public surface

```rust
pub use rizer_erldist::{Adapter, AdapterWaker};
// Shared types come from rizer-dist-pool-types (sans-io); both
// runtime pool crates depend on it as siblings.
pub use rizer_dist_pool_types::{
    PoolConfig, ReconnectPolicy, PoolEvent, PeerDownReason,
    PeerSnapshot, PeerState, FanOutResult, FanOutError,
    SkipReason, PoolError, ConnectError, ShutdownResult,
};

pub struct Pool<A: Adapter + Send + 'static> { /* opaque */ }

pub struct PoolConfig {
    pub reconnect: ReconnectPolicy,
    pub tick_interval: Duration,  // internal poll-slice budget
    pub max_pending_events: usize,
    pub connect_timeout: Option<Duration>,
    pub fan_out_wait_connecting: bool,  // default: false
    /// Seed for deterministic jitter (tests). None uses
    /// rand::thread_rng() for each backoff calculation. Using
    /// a u64 seed instead of a boxed RngCore preserves
    /// Clone/Debug on PoolConfig.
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
        multiplier: f32,                // typically 2.0
        jitter_fraction: f32,           // 0.0..=1.0
        max_attempts: Option<u32>,      // None = forever
    },
}

#[non_exhaustive]
pub enum PoolEvent {
    PeerUp { node: NodeName, peer_info: PeerInfo, at: Instant },
    PeerDown { node: NodeName, reason: PeerDownReason, at: Instant },
    ReconnectAttempt { node: NodeName, attempt: u32, at: Instant },
    ReconnectFailed { node: NodeName, attempt: u32, error: String, at: Instant },
    ReconnectGaveUp { node: NodeName, attempts: u32, at: Instant },
    EventsDropped { dropped: usize, at: Instant },
}

#[non_exhaustive]
pub enum PeerDownReason {
    /// Tick deadline exceeded (peer not responding).
    /// Maps to ADR 0026 NodeDownReason::NetTickTimeout.
    PeerNotResponding,
    /// Peer closed cleanly.
    /// Maps to ADR 0026 NodeDownReason::ConnectionClosed.
    Closed,
    /// Liveness probe failed on a silent peer. Source carries
    /// the typed probe error.
    LivenessProbeFailed {
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// Outbound send failed (e.g., net-tick send error).
    /// Maps to ADR 0026 NodeDownReason::SendNetTickFailed.
    /// Source carries the typed adapter error.
    SendFailed {
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// Worker thread panicked.
    WorkerPanicked,
    /// Any other adapter-side error. Source preserves the
    /// typed adapter error per the source-chain discipline
    /// (do not stringify; downstream consumers may want to
    /// downcast).
    AdapterError {
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
}

pub struct PeerSnapshot {
    pub node: NodeName,
    pub state: PeerState,
    pub connected_at: Option<Instant>,
    pub failure_count: u32,
}

#[non_exhaustive]
pub enum PeerState {
    Connecting,
    Up,
    Reconnecting { attempt: u32, next_try_at: Instant },
    Failed { since: Instant, last_error: String },
}

pub struct FanOutResult<R> {
    pub successes: Vec<(NodeName, R)>,
    pub failures: Vec<(NodeName, FanOutError)>,
    pub skipped: Vec<(NodeName, SkipReason)>,
}

#[non_exhaustive]
pub enum FanOutError {
    Timeout,
    AdapterError(String),
    ClosureError(Box<dyn std::error::Error + Send + Sync>),
}

#[non_exhaustive]
pub enum SkipReason {
    Connecting,
    Reconnecting { attempt: u32, next_try_at: Instant },
    Failed { since: Instant },
}

#[non_exhaustive]
pub enum PoolError {
    NoSuchPeer { node: NodeName },
    Connect { source: ConnectError },
    WorkerGone,
    PoolShutdown,
}

#[derive(Debug, thiserror::Error)]
#[error("connect failed: {0}")]
pub struct ConnectError(pub String);

impl<A: Adapter + Send + 'static> Pool<A> {
    /// Construct a pool. `connector` is `Fn` (not `FnMut`) so
    /// per-peer workers can call it; consumers needing
    /// mutable state in the connector wrap with Mutex.
    pub fn with_connector<F>(config: PoolConfig, connector: F) -> Self
    where F: Fn(&NodeName) -> Result<A, ConnectError>
              + Send + Sync + 'static;

    /// Attach a connect-time liveness probe.
    pub fn with_liveness_probe<P>(self, probe: P) -> Self
    where P: Fn(&mut A) -> Result<(), ConnectError>
              + Send + Sync + 'static;

    /// Enable periodic probing of silent Up peers.
    pub fn with_liveness_probe_interval(self, interval: Duration) -> Self;

    /// Peer lifecycle.
    pub fn add_peer(&mut self, node: NodeName);

    /// Per-peer reconnect policy override (per the
    /// aggressive-deferral-closure direction; closes the
    /// "per-peer reconnect" open question from the prior doc).
    pub fn add_peer_with_policy(
        &mut self,
        node: NodeName,
        reconnect: ReconnectPolicy,
    );

    pub fn remove_peer(&mut self, node: &NodeName);
    pub fn peer_count(&self) -> usize;
    pub fn peers(&self) -> Vec<PeerSnapshot>;
    pub fn healthy_count(&self) -> usize;

    /// Run a closure on the named peer's worker thread.
    /// Blocks the caller until the worker completes f.
    /// The closure receives the peer's adapter and Rpc.
    pub fn with_peer<F, R>(&self, node: &NodeName, f: F)
        -> Result<R, PoolError>
    where F: FnOnce(&mut A, &mut Rpc) -> R + Send + 'static,
          R: Send + 'static;

    /// Fan-out across every healthy peer in parallel.
    pub fn fan_out<F, R>(&self, op: F, per_peer_timeout: Duration)
        -> FanOutResult<R>
    where F: Fn(&mut A, &mut Rpc) -> R
              + Send + Sync + 'static,
          R: Send + 'static;

    /// Drain the lifecycle event queue.
    pub fn poll_events(&mut self, timeout: Duration) -> Vec<PoolEvent>;

    /// Graceful shutdown with bounded wait. Returns which
    /// peers' workers joined cleanly vs were abandoned past
    /// the timeout. Consumers running on resource-constrained
    /// hardware care about which workers were abandoned.
    pub fn shutdown(self, timeout: Duration) -> ShutdownResult;
}

pub struct ShutdownResult {
    pub joined: Vec<NodeName>,
    pub abandoned: Vec<NodeName>,
}

// Drop on Pool best-effort shuts down all workers; for
// guaranteed-completion shutdown call `shutdown(timeout)`.
```

### Reconnect math (carried forward from prior scope doc)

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
deterministic testing (`StdRng::seed_from_u64(...)`); default
`None` uses `rand::thread_rng()`.

### `PeerDownReason` to ADR 0026 mapping

`PeerDownReason` derives from the `DistEvent::Closed`'s
`NodeDownReason` payload (ADR 0026):

- `NetTickTimeout`     -> `PeerDownReason::PeerNotResponding`
- `ConnectionClosed`   -> `PeerDownReason::Closed`
- `SendNetTickFailed`  -> `PeerDownReason::SendFailed(_)`

Plus pool-specific variants:
- `LivenessProbeFailed(reason)` from the periodic probe path.
- `WorkerPanicked` from a worker-thread panic.
- `AdapterError(reason)` from any other adapter-side error.

### `PoolEvent` emission timing

Events emit on state transitions:
- `PeerUp`: fires on every successful transition to `Up`
  state (initial connect after `add_peer`, and every
  reconnect). Consumers distinguishing first-connect vs
  reconnect correlate via `PeerSnapshot::failure_count`
  (zero on cold-start, non-zero on every reconnect).
- `PeerDown`: fires when an `Up` peer transitions out (to
  `Reconnecting` or `Failed`).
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
fan_out waits for each `Connecting` peer to reach `Up` (or
timeout) before invoking `op`. Trade-off: completeness vs
latency.

### Composing with `rizer-anchor`

Anchors are per-peer ETS keys the consumer registers via
`rizer-anchor::cleanup_now`-style protocols. The canonical
recipe for re-installing anchors after a `PeerUp` event:

```rust
loop {
    for event in pool.poll_events(Duration::from_millis(100)) {
        match event {
            PoolEvent::PeerUp { node, .. } => {
                pool.with_peer(&node, |a, rpc| {
                    anchor.install_on(a, rpc)
                })?;
            }
            PoolEvent::PeerDown { node, .. } => {
                anchor.note_disconnect(&node);
            }
            _ => {}
        }
    }
}
```

This is application code; the pool exposes the events and
the `with_peer` seam.

### Cancellation propagation

For `with_peer`, the caller's drop closes the per-call reply
channel. The worker thread can detect this between
operations via `reply_tx.is_closed()` and short-circuit the
closure if the reply is no longer wanted. Inside a single
closure operation the closure runs to completion; no mid-
closure cancellation.

For `fan_out`, dropping the result is equivalent to dropping
each per-peer reply channel.

For `Pool::shutdown(timeout)`: blocks for up to `timeout`
waiting for all workers to drain their current commands and
exit cleanly. After the timeout, any remaining workers are
abandoned (their threads detach).

### What's in v0.1

(Closing previously-deferred items per the aggressive-
deferral direction:)

- Pool::shutdown(timeout) -- shipped.
- Tracing instrumentation -- shipped per ADR 0028.
- Per-peer reconnect policy override -- shipped.
- Composing with rizer-anchor -- documented recipe (above).
- PeerReconnected discrimination via failure_count -- documented.
- fan_out_wait_connecting knob -- shipped.

### What's out of scope

#### Out-of-domain (permanent)
- **Async runtime support.** Handled by sibling
  `rizer-dist-pool-tokio` per ADR 0028.
- **Inbound connections / listener semantics.** Owned by
  `rizer-node-blocking`.
- **TLS configuration / cookie management.** Connector
  closure's responsibility.
- **Multi-cluster identity.** One pool per cluster.
- **Windows / IOCP support.** Blocking adapter is POSIX-only
  per ADR 0030.
- **Per-peer cookies / per-peer TLS configs.** The connector
  closure can look up per-peer cookies/configs based on the
  `&NodeName` argument; no API change needed. Documented as
  a recipe.

#### Deferred (with engineering reason, per stewardship)
- **Bounded peer count + eviction policy**: today the pool
  grows up to OS thread limit (~1-2K). A bounded variant
  with `add_peer -> PoolError::AtCapacity` plus consumer-
  supplied eviction is real policy-design work. Trigger: a
  10K+ peer deployment that needs admission control. (For
  10K+ peers, the tokio sibling is the better answer.)
- **First-class multi-cluster operator API**: today,
  multiple pool instances. A `MultiClusterPool` /
  `ClusterFleet` type managing instances + cross-cluster
  fan-out is real design work spanning pool/node/client
  tiers. Trigger: consumer surfaces concrete shapes.
- **Topology consensus**: peers disagreeing about cluster
  membership is currently surfaced to the consumer via
  per-peer state. First-class consensus reconciliation is
  consumer-policy. Trigger: a consumer requires it.

## Definition of done for v0.1

- [ ] `cargo build --workspace` clean.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- [ ] `cargo test --workspace` passes.
- [ ] `cargo xtask check-layers` passes; this crate at layer 6.
- [ ] `just preflight` passes.
- [ ] Every public-API item declared in this scope doc exists
  in the implementation (functions named, variants
  reachable). Verify via `grep -F 'pub fn'` against the
  crate's source.
- [ ] Integration tests for the three pool-level audit
  findings being closed: connector-blocks-tick (slow
  connector should not stall the pool), serial-per-peer-poll
  (per-peer polls should run concurrently), synchronous-
  probe-blocks-tick (probe should not stall other peers).
- [ ] Worker-panic-isolation test: panic one peer's worker;
  pool emits `PeerDown { reason: WorkerPanicked }` and the
  rest of the pool stays healthy.
- [ ] Shutdown-ordering test: `Pool::shutdown(timeout)` joins
  all worker threads cleanly within the timeout.
- [ ] Closure-in-flight-at-Drop test: drop a `Pool` while a
  worker is mid-closure; verify the worker completes or
  short-circuits cleanly without panicking.
- [ ] Adapter-waker contract tests: idempotent wake,
  level-triggered re-arm, wake-after-drop is a no-op.
- [ ] `PoolEvent::EventsDropped` test: overflow the bounded
  queue; verify the marker fires and `peers()` recovers
  state.
- [ ] `with_peer` latency benchmark: target <50us on Linux
  server-class hardware, <100us on Raspberry-Pi-class
  hardware (measured, not asserted).
- [ ] Idle-CPU benchmark: 100 peers with no traffic; total
  CPU draw <5% of one core on Pi-class hardware.
- [ ] OtpFixture integration tests: bring up two BEAM nodes;
  test connect, send, recv, disconnect, reconnect; verify
  `PeerUp` / `PeerDown` / `ReconnectAttempt` event sequences.
- [ ] Per-peer reconnect policy override test: register two
  peers with different policies; one fails-fast, one retries-
  forever; verify behaviour.
- [ ] Tracing test: verify lifecycle events emit spans /
  events at the expected `tracing` levels.
- [ ] Sibling-equivalence test (subset): one OtpFixture
  scenario runs against both blocking and tokio pools;
  resulting envelope wire traces are byte-identical.
- [ ] Scope doc walked end-to-end against ADR 0005's release-
  readiness checklist.

## Trust model

Per `docs/stewardship/trust-model.md`. Each peer is one the
consumer chose to connect to (via the connector closure);
authentication is at the dist layer. Pool forwards what the
adapter provides.

Worker threads do not panic on protocol-level malformed
input (that's the adapter / codec). They can panic on
framework-level invariant violations; the coordinator
detects via closed cmd channel and emits
`PeerDown { reason: WorkerPanicked }`.

## Test strategy

- Unit tests per public method.
- Integration tests against `MockAdapter` for lifecycle
  scenarios.
- OtpFixture tests for real-BEAM behaviour, including the
  audit-finding-regression tests.
- Adapter-waker contract tests (POSIX-specific).
- Performance tests: idle CPU, with_peer latency, fan_out
  throughput.
- The pool inherits the codec's ADR 0008 oracle via the
  underlying adapter; no pool-specific oracle.

## Performance budget

| Workload | Target |
|---|---|
| Idle pool, 100 peers (server-class) | <2% of one core CPU |
| Idle pool, 100 peers (Pi-class) | <5% of one core CPU |
| Idle pool, 1K peers (server-class) | <10% of one core CPU |
| with_peer latency (server-class) | <50us per call |
| with_peer latency (Pi-class) | <100us per call |
| fan_out, 100 peers, no contention | max(per-peer latency for slowest) |
| Memory per peer | ~8KB worker stack + small state |
| Max peer count | ~1-2K (OS thread limit) |

Hardware context: server-class = modern x86_64 (4+ cores,
multi-GHz); Pi-class = Raspberry Pi 4 / 5 (ARM, ~1.5GHz). For
>1-2K peers, use the tokio sibling.

## Runtime stance

Blocking only. `std::thread::spawn` workers. Per-peer wakeup
via POSIX self-pipe (`nix`).

POSIX-only (Linux, macOS, FreeBSD, illumos). Windows is
out-of-domain.

## Dependencies

- `rizer-erldist` (Adapter trait + Waker associated type)
- `rizer-erldist-blocking` (typical adapter impl; not a hard
  dep -- the pool is generic over `A: Adapter`)
- `rizer-rpc` (Rpc state machine, held per peer)
- `rizer-rpc-blocking` (driver used inside `with_peer`
  closures by capability clients; not a direct dep)
- `rizer-symbols` (NodeName)
- `crossbeam-channel` (cmd channels, reply channels)
- `rand` (for jitter math)
- `tracing` (lifecycle events; per ADR 0028)
- `thiserror`

## Open questions

These remain deferred-with-engineering-reason:

1. **Bounded peer count + eviction**: not in v0.1. Trigger:
   a 10K+ peer deployment. (For high-N use tokio.)
2. **First-class multi-cluster API**: not in v0.1. Trigger:
   consumer surfaces concrete cross-cluster semantics.
3. **Topology consensus**: not in v0.1. Consumer policy.
4. **PeerReconnected variant**: not in v0.1; consumers
   correlate via `failure_count` per the documentation
   above. Trigger: pattern recurs enough that adding the
   discrimination is cheaper than the recurring correlation.

## Notes on design choices

### Why thread-per-peer instead of scoped-tick

Scoped-tick spawn-and-join-per-tick is simpler but doesn't
solve the connector-blocks-tick finding: the connector still
runs on the tick thread. Thread-per-peer puts the connector
on the worker, isolating slow connects to one peer.

### Why adapter waker instead of `mio` / `polling`

`mio` / `polling` are async-runtime adjacent and would muddle
the blocking-tier sans-io discipline (ADR 0002). The adapter
waker uses `select(2)` directly via `nix` (~50 lines in the
blocking adapter). The blocking adapter stays purely
blocking; readiness multiplexing is tokio's job.

### Why `with_peer` closure instead of `get_or_connect`

The prior pool's `get_or_connect(node) -> Result<&mut A, _>`
returned an adapter reference. Thread-per-peer means the
adapter lives on the worker thread, not the coordinator. The
closure shape ships the work to the adapter rather than the
adapter to the work. Equivalent expressiveness; inverts
ownership flow.

### Why no `tick()` method

Worker threads self-drive their adapter polls; no consumer-
visible heartbeat. `poll_events(timeout)` exists for
lifecycle events when the consumer wants them.

### Why `Fn` (not `FnMut`) for the connector closure

Per-peer workers call the connector concurrently. `Fn`
allows multiple worker threads to invoke it; `FnMut` would
require coordination. Consumers needing mutable state in the
connector wrap with `Mutex` inside the closure (round-robin
cookie pools, sequence-numbered handshakes, etc.).

### Why per-peer reconnect policy override

Closes the prior doc's open question 7 (per-peer reconnect)
without committing to a typed-trait connector API. The
override is one extra method (`add_peer_with_policy`) and
adds maybe 30 lines internally. The user direction is to
close deferrals when feasible.

## Notes on shape

`rizer-dist-pool-blocking` is the blocking sibling of
`rizer-dist-pool-tokio`. Both expose the same logical
operations; the blocking variant blocks the caller's thread,
the tokio variant returns futures.

A consumer can mix: blocking pool for one purpose, tokio
pool for another, in the same binary. The two pools do not
share peer connections (each owns its own).
