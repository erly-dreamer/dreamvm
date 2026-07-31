# erly-dist-pool-tokio

Status: ready
Release: v0.1
Layer: 6
Peer-OTP: not directly applicable (pool tier does not call
OTP modules)

## What this crate is

`erly-dist-pool-tokio` is the tokio-runtime multi-peer
connection pool. It owns N peer connections (one async TCP
socket per peer via the configured `AsyncAdapter`), hosts each
peer's actor on the tokio runtime, and exposes an async
`with_peer(node, |adapter, rpc| Box::pin(async move { ... })).await`
API for per-peer operations plus `fan_out(op, timeout)` for
parallel operations across every healthy peer.

Two actor hosting strategies ship under one public API,
selected via `PoolLayout`:

- **`TaskPerPeer` (default).** One `tokio::spawn`'d task per
  peer. Cleanest panic isolation; per-peer memory ~2-10KB
  (task header + state); scales to ~100K peers/process before
  task-header overhead dominates.
- **`Multiplexed { peers_per_task }`.** One coordinator task
  drives a group of peer actors via `FuturesUnordered`,
  amortising the task-header overhead across the group.
  Fill-up placement: coordinators fill to capacity before a
  new one is created; they stay alive until pool shutdown.
  Per-peer panics are still caught (each peer body is wrapped
  in `AssertUnwindSafe(...).catch_unwind()`) and surface as
  `PeerDownReason::Panicked` events, so a panic in one peer
  does not affect siblings sharing the coordinator. The same
  wrapper runs under `TaskPerPeer` for symmetric semantics --
  one shape, two hosts.

Caller profile: high-throughput async workloads and long-
running services -- native Rust services connecting to BEAM
clusters (Redis-like, queueing, analytics), observability
agents, cluster-member controllers, anything where idle CPU
draw matters or peer counts exceed what a thread-per-peer
blocking pool can sustain.

Initiator-only: manages outbound connections. Inbound
connections (visible-real-node topology) are owned by
`erly-node-tokio`. Sibling of `erly-dist-pool-blocking`;
the two share `PoolConfig`, `PoolEvent`, `PoolError`, and the
shared shapes that live in `erly-dist-pool-types`. They
differ in their I/O driver and async vs sync surface.

## Scope

### Public surface

```rust
pub use erly_erldist::AsyncAdapter;
pub use erly_rpc::LocalCaller;
pub use erly_symbols::NodeName;      // peers are addressed by NodeName

pub use erly_dist_pool_types::{
    ConnectError, FanOutError, FanOutResult, PeerDownReason, PeerFailure,
    PeerSnapshot, PeerState, PoolConfig, PoolError, PoolEvent,
    ReconnectPolicy, ShutdownResult, SkipReason,
};

pub use layout::PoolLayout;          // TaskPerPeer | Multiplexed { peers_per_task }
pub use pool::{EventStream, Pool};

pub enum PoolLayout {
    TaskPerPeer,
    Multiplexed { peers_per_task: NonZeroUsize },
}

impl<A: AsyncAdapter + Send + 'static> Pool<A>
where A::Error: Send + Sync + 'static
{
    /// Build an async pool. `local_caller` is the identity
    /// used to construct per-peer `Rpc` state machines (must
    /// match the identity the connector uses for handshakes).
    /// `layout` selects `TaskPerPeer` (default) or `Multiplexed`.
    pub fn with_connector<F, Fut>(
        config: PoolConfig,
        local_caller: LocalCaller,
        layout: PoolLayout,
        connector: F,
    ) -> Self
    where F: Fn(&NodeName) -> Fut + Send + Sync + 'static,
          Fut: Future<Output = Result<A, ConnectError>> + Send + 'static;

    /// Run an async health check on every fresh adapter before
    /// publishing PeerUp. Probe failures follow the typed
    /// connect-failure and reconnect path.
    pub fn with_liveness_probe<P>(self, probe: P) -> Self
    where P: for<'a> Fn(
              &'a mut A,
          ) -> Pin<Box<
              dyn Future<Output = Result<(), ConnectError>> + Send + 'a
          >>
          + Send + Sync + 'static;

    /// Register a peer; the connect attempt fires in a
    /// background task. Idempotent: re-arms `Failed` /
    /// `Reconnecting` entries; no-op on `Up` / `Connecting`.
    pub async fn add_peer(&self, node: NodeName);

    /// Register a peer with a per-peer reconnect-policy override.
    pub async fn add_peer_with_policy(
        &self,
        node: NodeName,
        reconnect: ReconnectPolicy,
    );

    /// Remove a peer. Signals the actor to shut down gracefully
    /// and awaits its completion (symmetric across layouts).
    pub async fn remove_peer(&self, node: &NodeName);

    pub fn peer_count(&self) -> usize;
    pub fn peers(&self) -> Vec<PeerSnapshot>;
    pub fn healthy_count(&self) -> usize;

    /// Run a closure on the named peer's actor.
    ///
    /// The closure must return `Pin<Box<dyn Future<Output = R>
    /// + Send + '_>>` so the future's lifetime can be tied to
    /// the `&mut A` and `&mut Rpc` borrows via HRTB. Use
    /// `Box::pin(async move { ... })` at the call site.
    pub async fn with_peer<F, R>(
        &self,
        node: &NodeName,
        f: F,
    ) -> Result<R, PoolError>
    where F: for<'a> FnOnce(&'a mut A, &'a mut Rpc)
                -> Pin<Box<dyn Future<Output = R> + Send + 'a>>
              + Send + 'static,
          R: Send + 'static;

    /// Fan-out across every `Up` peer in parallel; snapshot
    /// taken at call time in lexicographic order. Each peer
    /// receives an independent clone of `op`; `per_peer_timeout`
    /// is applied per peer. Honours
    /// `PoolConfig::fan_out_wait_connecting` (see below).
    pub async fn fan_out<F, R>(
        &self,
        op: F,
        per_peer_timeout: Duration,
    ) -> FanOutResult<R, FanOutError>
    where F: for<'a> Fn(&'a mut A, &'a mut Rpc)
                -> Pin<Box<dyn Future<Output = R> + Send + 'a>>
              + Send + Sync + Clone + 'static,
          R: Send + 'static;

    /// Drain lifecycle events, waiting up to `timeout` for the
    /// first event if none are immediately available. Prepends
    /// an `EventsDropped` marker if the bounded queue overflowed
    /// since the last drain.
    pub async fn poll_events(&self, timeout: Duration) -> Vec<PoolEvent>;

    /// Subscribe to lifecycle events as a broadcast `Stream`
    /// (backed by `tokio::sync::broadcast`). Lagged receivers
    /// observe an `EventsDropped` marker on overflow.
    pub fn subscribe_events(&self) -> EventStream;

    /// Gracefully shut down: signal every `Up` peer, await all
    /// actor completions concurrently within one 10-second
    /// deadline, then stop coordinator and supervisor tasks.
    /// Overdue tasks are aborted and their peers are reported
    /// in `ShutdownResult::abandoned`. Consumes `self`.
    pub async fn shutdown(self) -> ShutdownResult;
}

/// Cheaply cloneable via internal `Arc`; clones share the same
/// peer set and event channel.
impl<A: AsyncAdapter + Send + 'static> Clone for Pool<A>
where A::Error: Send + Sync + 'static { /* ... */ }

/// Stream over the broadcast subscription. Lags surface as
/// `PoolEvent::EventsDropped` items.
pub struct EventStream { /* opaque */ }
impl futures_util::Stream for EventStream { /* Item = PoolEvent */ }
```

### Errors

`PoolError` and `ConnectError` are re-exported from
`erly-dist-pool-types`; callers depend on this crate only.
An optional `with_liveness_probe` callback runs after each
connector success and before actor creation or `PeerUp`.
Failures are emitted as typed `ReconnectFailed` errors and
follow the configured reconnect policy; they do not emit
`PeerDown` because the adapter never reached `Up`.
Peer-actor panics surface as `PoolEvent::PeerDown { reason:
PeerDownReason::Panicked(_) }` and trigger the same supervisor-
driven state transition + reconnect path as adapter close --
no tokio-pool-specific error type is needed.

### Cargo features

```toml
[features]
default = []
console = ["dep:console-subscriber"]  # tokio-console wiring
```

The `console` feature opts into `console-subscriber` for
tokio-console debugging. No runtime cost when off.

### Reconnect, lifecycle events, `EventsDropped` recovery

Identical semantics to the blocking sibling -- the math and
event ordering live in `erly-dist-pool-types` and are shared.
See `docs/crates/erly-dist-pool-blocking.md`'s "Reconnect
math", "`PeerDownReason` to ADR 0026 mapping", "`PoolEvent`
emission timing", and "`EventsDropped` recovery" sections for
the contract.

The one tokio-specific addition is `subscribe_events()`: a
`Stream` alongside `poll_events()`. Stream-shape suits reactive
callers (a tokio task watching for `PeerDown` to trigger
recovery). Backed by `tokio::sync::broadcast`; lag surfaces as
`EventsDropped` markers, matching `poll_events`'s bounded-queue
behaviour.

### `fan_out_wait_connecting`

Same contract as the blocking sibling, and both pools read the
shared `PoolConfig` field. Default `false`: peers in `Connecting`
state at snapshot time are skipped up front. With `true`,
already-`Up` peers are dispatched immediately while `fan_out`
waits on peer lifecycle transitions for the connecting ones. Each
peer shares the call's `per_peer_timeout` between reaching `Up`
and running the operation. A peer that does not reach `Up` before
the deadline -- it stays connecting, settles into `Reconnecting` /
`Failed`, or is removed -- is reported in `skipped` with its
then-current `SkipReason`.

The waiting mechanism differs with the runtime and is not part of
the contract: the blocking pool parks on its worker event
channel, this pool re-reads peer state on a short sleep cadence
inside the per-peer timeout. Both layouts (`TaskPerPeer` and
`Multiplexed`) honour the flag.

### Cancellation propagation

Every async public API is cancellation-state-safe: dropping the
returned future leaves pool / RPC / adapter state consistent.

For `with_peer`, dropping the caller's future closes the reply
oneshot. The actor still runs the closure to completion
(preserving adapter state); the result is discarded. The
operation is **state-safe** but not **promptly cancellable**:
the closure runs to completion on the worker; the caller's
drop is observed at the next inter-operation checkpoint. This
is the project-wide async-cancellation discipline; see
`docs/design/06-concurrency-direction.md`.

For `fan_out`, dropping the result is equivalent to dropping
each per-peer `with_peer` future independently.

For `poll_events`, an overflow marker is consumed only after
the poller owns the shared work-queue receiver. Cancelling a
poller while it waits for that receiver leaves the marker for
the next poll.

`Pool::shutdown().await` signals every `Up` peer's actor, then
awaits peer completions concurrently within one 10-second
deadline (via `JoinHandle` under `TaskPerPeer`, via a
`oneshot::Receiver<()>` driven by a Drop guard inside the body
wrapper under `Multiplexed`). At the deadline, unfinished
peer tasks and coordinators are aborted and their peers are
reported in `ShutdownResult::abandoned`. The supervisor uses
the same deadline, so total shutdown time does not scale with
peer count. Whole-pool shutdown owns the drained peers'
lifecycle transition and publishes exactly one `PeerDown`
disconnect for each; clean actor-exit notices are suppressed
after shutdown begins.

### What's in v0.1

- `TaskPerPeer` layout (default).
- `Multiplexed { peers_per_task }` layout with fill-up
  placement and per-peer `catch_unwind` panic isolation.
- Per-peer reconnect-policy override (`add_peer_with_policy`).
- `Pool::shutdown().await` bounded graceful drain (peers,
  coordinators, then supervisor) with one shared deadline.
- `poll_events` (drain with timeout) and `subscribe_events`
  (broadcast stream). An idle `poll_events` parks on the async
  receiver; it does not spin-yield while waiting.
- Cancellation-state-safety on every async public API.
- Cheaply-cloneable `Pool` via internal `Arc`.
- `tokio-console` integration behind the `console` feature.

### What's out of scope

#### Out-of-domain (permanent)
- **Blocking I/O.** Use `erly-dist-pool-blocking`.
- **Inbound listening / visible-real-node topology.** Owned by
  `erly-node-tokio`.
- **TLS configuration / cookie management.** Connector
  closure's responsibility.
- **Multi-cluster identity.** One pool per cluster.
- **Single-threaded async / `LocalSet` callers.** Defaults
  require `Send` actor futures. A `LocalSet` / thread-per-core
  sibling is anticipated but not in v0.1 (see Deferred below).

#### Deferred (with engineering reason)
- **Single-threaded async pool variant
   (`erly-dist-pool-tokio-local`).** Pattern G callers
   (per-core `LocalSet` / glommio shapes) want a
   non-`Send`-bounded variant. The actor abstraction is the
   same; the host (`LocalSet::spawn_local` vs `tokio::spawn`)
   differs. Carried as a Wave 3 follow-up; the shape is
   clear (same actor, different host) but the runtime
   constraints differ enough to warrant a separate crate.
- **Bounded peer count + admission control.** Same as the
   blocking sibling: today the pool grows freely (bounded only
   by per-task overhead and runtime capacity). A bounded
   variant with `add_peer -> PoolError::AtCapacity` plus
   caller-supplied eviction is real policy-design work; the
   cost is honest (admission-control semantics, eviction
   triggers, back-pressure surface).
- **First-class multi-cluster operator API.** Today, multiple
   `Pool` instances. A `MultiClusterPool` / `ClusterFleet`
   managing instances + cross-cluster fan-out is real design
   work spanning pool / node / client tiers.
- **Direct `AbortHandle` exposure on per-peer tasks**
   (speculative ergonomics). Today `remove_peer` is the only
   termination path. Direct `AbortHandle` exposure is sugar
   on the existing termination API; waits for a caller whose
   use case is not covered by `remove_peer`.

#### Deferred test coverage

- **Exact sibling event-sequence comparison** vs
  `erly-dist-pool-blocking`. Both pools run live `OtpFixture`
  scenarios for connection, fan-out, peer loss, and reconnect.
  Comparing complete event sequences remains project-internal
  quality work; shared types in `erly-dist-pool-types` enforce
  structural parity by construction.
- **Idle-CPU benchmark** (parked-task draw on Pi-class hardware
  with 100 peers, target: indistinguishable from baseline process
  overhead). Per ADR 0015; benchmarks verify the declared budget
  targets. The targets are conservative and named (see
  Performance budget).
- **10K-`with_peer` stress test** (10K concurrent calls across 100
  peers complete without deadlock or resource leak). Bounded-
  workload test that requires substantial fixture setup; deferred
  until a deployment exercises a high-fan-in shape or admission-
  control work lands.
- **`tokio-console` smoke test** under the `console` feature.
  The `console` feature is a passthrough today; a contract-pin
  test waits for tokio-console adoption as a real caller use
  case.

### Lifecycle supervisor

A single `run_supervisor` task drains an unbounded mpsc of
`ExitNotice { node, reason }` records sent by every peer's
actor wrapper on exit. For `reason = Some(_)` (adapter close,
adapter error, caught panic) the supervisor calls
`on_peer_exit_inner`, which mirrors `on_connect_failure_inner`:
transition the entry to `Reconnecting` or `Failed` per the
peer's `ReconnectPolicy`, emit `PoolEvent::PeerDown` and the
follow-on `ReconnectAttempt` / `ReconnectGaveUp`, and schedule
a reconnect timer if applicable. For `reason = None` (explicit
`ActorRequest::Shutdown`) the supervisor takes no action --
`remove_peer` / `shutdown` have already removed the entry. The
supervisor holds a `Weak<Mutex<Inner<A>>>` so a dropped pool
tears it down cleanly; `Pool::shutdown` drains its exit_tx and
awaits the supervisor's join handle.

## Definition of done for v0.1

- [x] `cargo build --workspace` clean.
- [x] `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- [x] `cargo test --workspace` passes (covering both layouts
  for the shared scenarios).
- [x] `cargo xtask check-layers` passes; layer 6.
- [x] `just preflight` passes.
- [x] Every public-API item declared in this scope doc exists
  in the implementation.
- [x] Cancellation-safety test on `with_peer`: drop the future
  mid-flight; pool stays functional; subsequent calls succeed.
- [x] Per-peer panic-isolation test runs under both layouts:
  panicking closure surfaces as `PeerDown { reason:
  Panicked(msg) }` and siblings remain reachable.
- [x] Graceful-shutdown test: `Pool::shutdown().await`
  completes within a bounded timeout with all peers up.
- [x] A non-terminating peer cannot hold shutdown open past
  the shared deadline under either layout; healthy siblings
  still report as joined.
- [x] `Multiplexed` fill-up test: 5 peers, `peers_per_task =
  2`; every peer is independently reachable.
- [x] Reconnect lifecycle test: connector failure surfaces
  `ReconnectFailed` and `ReconnectGaveUp` after exhausting
  `max_attempts`.
- [x] `subscribe_events()` stream test: stream receives
  `PeerUp` for a fresh peer.
- [x] `poll_events()` test: `PeerUp` is observable on
  connect under both layouts.
- [x] Auto-generated RPC replies drain in fair 64-message batches
  without stranding a remainder until unrelated I/O arrives.
- [x] Sibling parity (shared types): `PoolConfig`,
  `PoolEvent`, `PeerDownReason`, `PoolError`, `ReconnectPolicy`
  all come from `erly-dist-pool-types`; no fork.
- [x] Post-`Up` state-leak fix landed (see Lifecycle
  supervisor): panic / adapter-close transitions entry out
  of `Up` and fires reconnect under the configured policy.
- [x] Scope doc walked end-to-end against ADR 0005's
  release-readiness checklist (2026-06).

Test/benchmark items deferred from v0.1 with engineering reasons --
see *Out of scope -> Deferred test coverage* below.

## Performance budget

| Workload | Target |
|---|---|
| Idle pool, 100 peers (Pi-class) | ~0 CPU (parked tasks) |
| Idle pool, 10K peers (server-class) | <5% of one core |
| `with_peer` latency (server-class) | <30us `.await` -> closure |
| `with_peer` latency (Pi-class) | <100us |
| `fan_out`, 1K peers, `TaskPerPeer` | max(per-peer latency) |
| `fan_out`, 10K peers, `Multiplexed` | comparable to `TaskPerPeer` at lower memory |
| Memory per peer (`TaskPerPeer`) | ~2-10KB (task header + state) |
| Memory per peer (`Multiplexed`) | <1KB (shared task) |
| Max peer count (`TaskPerPeer`) | ~100K per process |
| Max peer count (`Multiplexed`) | bounded by per-step CPU only |

Hardware context: server-class = modern x86_64 multi-core;
Pi-class = Raspberry Pi 4 / 5 ARM. For >100K peers consider
`Multiplexed` or per-core sharding.

Per ADR 0015, benchmarks are deferred at v0.1; the targets
above are conservative, declared, and named.

## Test strategy

- **Unit tests** per public method.
- **MockAsyncAdapter integration tests** (`erly-otp-harness`
  with `mock-tokio` feature). Core shared-behaviour tests and
  coordinator-sensitive regressions run over both `TaskPerPeer`
  and `Multiplexed { peers_per_task = 4 }`; single-layout tests
  cover behavior whose implementation path is layout-neutral or
  whose setup is specific to one layout.
- **Cancellation-state-safety tests** at every `.await` point
  on public APIs.
- **Per-peer panic-isolation tests** under both layouts (the
  layered `AssertUnwindSafe` wrapping is the load-bearing
  invariant for `Multiplexed`).
- **Multiplexed fill-up placement** test with `peers_per_task
  = 2` and 5 peers to exercise multi-coordinator placement.
- **Reconnect lifecycle test** for the connect-time failure
  path (`ReconnectFailed` / `ReconnectGaveUp` event sequence).
- **OtpFixture integration tests** (via `erly-erldist-tokio`)
  run the `TaskPerPeer` and `Multiplexed` layouts against two
  pinned C BEAM nodes. Each layout verifies connection events,
  fan-out over live distribution sockets, peer-loss detection,
  reconnect scheduling, and continued service from the
  surviving peer.
- **Sibling-equivalence tests** vs `erly-dist-pool-blocking`
  for shared semantics -- deferred; both pools now share the
  same lifecycle model (ADR 0030 landed). Shared types in
  `erly-dist-pool-types` enforce structural parity; behavioural
  parity testing is verification, not a gap in the public
  surface.

The pool inherits the codec's ADR 0008 oracle via the
underlying `AsyncAdapter`; no pool-specific oracle.

## Runtime stance

Tokio multi-thread by default. `AsyncAdapter`-bounded (`Send`
futures, hosted via `tokio::spawn` over the work-stealing
pool, or under a coordinator task driving a `FuturesUnordered`
under `Multiplexed`). Single-threaded callers (`LocalSet`,
glommio) are the anticipated `erly-dist-pool-tokio-local`
sibling's domain.

POSIX + Windows (tokio's Windows support is intact).

MSRV per workspace pin (`mise.toml`); ADR 0028 floors the
async tier at 1.75.

Per ADR 0028 (and ADR 0030 for the blocking sibling), this
crate sits at the runtime-bound pool tier; sans-io discipline
applies upstream (codec, protocol) and runtime choice lives
here, not below.

## Dependencies

- `erly-erldist` (`AsyncAdapter` trait)
- `erly-rpc` (`Rpc` state machine, `LocalCaller`)
- `erly-symbols` (`NodeName`)
- `erly-dist-pool-types` (shared `PoolConfig`, `PoolEvent`,
  `PeerDownReason`, `PoolError`, `ReconnectPolicy`, ...)
- `tokio` (`sync`, `time`, `rt`, `macros`)
- `futures-util` (`FuturesUnordered`, stream adapters,
  `BoxFuture`, `FutureExt::catch_unwind`)
- `rand` (jitter)
- `thiserror`
- `console-subscriber` (optional, behind `console` feature)

Dev:
- `erly-otp-harness` with `mock-tokio` feature
- `tokio` with `rt-multi-thread` for tests

## Open questions

These remain deferred-with-engineering-reason:

1. **`erly-dist-pool-tokio-local` (Pattern G).** Per-core /
   `LocalSet` callers need a non-`Send` sibling. Same actor
   abstraction; different host. Carried as a Wave 3 follow-up;
   runtime constraints differ enough to warrant a separate crate.
2. **Bounded peer count + eviction.** Mirrors the blocking
   sibling. Admission-control semantics, eviction triggers,
   and back-pressure surface are real policy-design work.
3. **First-class multi-cluster operator API.** Mirrors the
   blocking sibling. Cross-cluster fan-out spans pool / node /
   client tiers.
4. **Direct `AbortHandle` exposure** (speculative ergonomics).
   Sugar on the existing `remove_peer` termination API.

## Notes on design choices

### Why this pool auto-reconnects when OTP's `net_kernel` does not

OTP's `net_kernel` is passive on connection drops: the peer that
wants the link back must re-establish it (only application code
calling `connect_node` re-connects; there is no reconnect
timer). This pool instead reconnects automatically under a
configurable `ReconnectPolicy`. A BEAM-familiar caller should
not be surprised by that divergence -- it is deliberate.

The rationale is identical to the blocking sibling's and lives
in `docs/by-design.md` ("Why does `erly-dist-pool-blocking`
auto-reconnect when OTP's `net_kernel` does not?"): a Rust-side
pool has no BEAM supervision tree to drive reconnection from the
application layer, so the reconnect loop lives in the pool
itself; configurable policy (backoff, max attempts, give-up)
keeps the shape composable without hardcoding one retry shape.
On the tokio pool the loop runs on a per-peer reconnect-timer
task rather than a coordinator tick. Callers wanting OTP's
passive posture set `ReconnectPolicy::None` (a dropped peer goes
straight to `Failed` and stays there until re-armed via
`add_peer`).

### Why `TaskPerPeer` default + `Multiplexed` config knob

`TaskPerPeer` is the clearest answer for medium-N callers:
panic isolation is per-task, per-peer reasoning is local, the
runtime's work-stealing scheduler handles balance. `Multiplexed`
serves the very-high-N case where per-task overhead dominates
-- the per-task header amortises across a group. Same actor
abstraction (the `PeerActor::run` body); the difference is the
host (`tokio::spawn` vs a coordinator's `FuturesUnordered`).
Both hosts wrap the body in `AssertUnwindSafe(...).catch_unwind()`
inside `build_peer_body`, so per-peer panic isolation is
identical regardless of layout -- one shape, two hosts.

### Why fill-up placement (Multiplexed)

Coordinators fill to capacity (`live_count < peers_per_task`)
before a new coordinator is spawned, then stay alive until
pool shutdown. Simpler than load-balancing across coordinators
and matches the typical "warm up to capacity" usage pattern.
A future bin-packing / load-aware placer is a reversible
follow-on if a workload calls for it; fill-up is the obvious
starting shape.

### Why the body-wrapper completion oneshot under Multiplexed

Under `TaskPerPeer`, `JoinHandle::await` is the completion
signal. Under `Multiplexed`, peers don't own a `JoinHandle`
(they're items inside someone else's `FuturesUnordered`). The
`CompletionGuard(Drop)` inside `build_peer_body` fires the
oneshot when the body future is dropped (i.e., after the
coordinator removes it from `FuturesUnordered`), giving
`PeerHost::await_completion` symmetric semantics across both
hosts. The pool's `remove_peer` and `shutdown` paths work
identically.

### Why oneshot reply channels for `with_peer`

`tokio::sync::oneshot` is part of tokio (no extra dep),
designed for one-shot async communication, and idiomatic in
the tokio ecosystem. The actor side discards `Err(_)` on send
(the caller dropped the future before reply); the operation
ran to completion either way -- cancel-safety preserved.

### Why HRTB on the closure return type

`for<'a> FnOnce(&'a mut A, &'a mut Rpc) -> Pin<Box<dyn Future
<Output = R> + Send + 'a>>` lets the closure's returned future
borrow the adapter and Rpc for the duration of the call
without requiring `'static` bounds. Callers write
`Box::pin(async move { /* use adapter, rpc */ })` at the call
site -- the only ergonomic cost of the safety. Without HRTB
the future would have to be `'static`, defeating the whole
point of handing out `&mut A` and `&mut Rpc`.

### Why `Clone` on `Pool`

A `Pool` is cheaply cloneable via internal `Arc`. Multiple
service handles can share one peer set without per-handle
synchronisation, matching the multi-service pool-sharing
pattern in `docs/design/07-concurrency-patterns.md`.

### Why `subscribe_events` alongside `poll_events`

Stream-shape suits reactive callers (a tokio task watching
for `PeerDown` to trigger recovery). Backed by
`tokio::sync::broadcast`; lag surfaces as `EventsDropped`
markers (matching the bounded-queue behaviour of
`poll_events`). `poll_events` stays for callers preferring
the explicit drain shape.

### Why `Multiplexed` ships in v0.1 (not deferred)

The `PeerActor::run` abstraction works the same for both
layouts. Multiplexed adds ~200 lines (the coordinator + body
wrapper + fill-up placement) and unlocks the very-high-N
regime. The trade-off (no panic isolation between coordinators)
is dissolved by the `catch_unwind` wrapping; callers picking
Multiplexed get the same per-peer isolation guarantees as
TaskPerPeer. Not a "no caller yet" deferral candidate per
stewardship.

## Notes on shape

Direct tokio sibling of `erly-dist-pool-blocking`. Same
logical surface (peer registration, `with_peer`, `fan_out`,
event streams, reconnect, shutdown); differs in async vs sync
and the tokio-specific layout knob plus `subscribe_events`
stream.

Pre-1.0, both crates iterate freely; sibling-equivalence
discipline (per ADR 0030 and Wave 3 follow-ups) keeps them in
lockstep on shared semantics once both pools share the same
post-`Up` lifecycle model.
