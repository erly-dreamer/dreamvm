# rizer-dist-pool

Status: ready (v0.1)
Release: v0.1
Layer: 6 (same-layer DAG with `rizer-cluster` per ADR 0009;
depends on `rizer-symbols`, `rizer-erldist`,
`rizer-erldist-blocking`)
Peer-OTP: inherits from `rizer-erldist-blocking`

## What this crate is

A connection pool for `rizer-erldist-blocking::DistConnection`
(and the future TLS sibling) keyed by `NodeName`. Owns the per-
peer connection lifecycle, the reconnect policy, lifecycle
event emission, and a fan-out primitive that runs a per-node
operation across every currently-healthy peer with per-target
failure isolation.

This is the building block any long-running Rust process needs
once it participates as a cluster peer against more than one
BEAM node. The shape applies whether the process is an
explorer-style debugging tool, a deployment controller, an
observability daemon polling a fleet, a Rust-side
distributed-cache participant, or a Rust-side OTP-application
equivalent: each maintains N connections, has to react to
peers dropping out, has to retry on a sensible cadence, and
typically wants to broadcast a query across the survivors.
None of that lives in the single-connection adapter (by
design -- "Reconnection / retry policy" is permanently out of
scope there) and none of it lives in `rizer-cluster` (whose
job is the typed RPC verbs over a single `Adapter`). This
crate is the missing connective tissue, with reconnect
semantics shaped by what production libcluster-style services
need rather than what a one-shot tool would accept.

Shape: blocking and tick-driven. The pool spawns no threads;
the consumer drives state via `tick(timeout)` from whichever
thread they prefer, the same shape `DistConnection::poll` uses
one layer down. Lifecycle changes surface as `PoolEvent`
values pulled out of the same `tick` call, so the consumer can
weave pool events into a single event loop alongside other
sources (anchor cleanup, health monitors, application timers).
Generic over `rizer_erldist::Adapter` so the same pool wraps
the plaintext adapter today and the TLS adapter the moment its
sibling crate lands.

## Scope

A `Pool<A>` value generic over the sans-io `Adapter` trait, a
`PoolConfig` for reconnect + tick + event-buffer parameters, a
`PoolEvent` stream describing lifecycle transitions, a
fan-out primitive that runs a closure against every healthy
peer with per-target failure isolation, an optional
consumer-supplied liveness probe (verified at connect time, and
optionally on a periodic cadence for silent peers, since the
sans-io `Adapter` cannot health-check generically), and a small
set of typed errors.

### Public surface

```text
pub struct Pool<A: rizer_erldist::Adapter> { /* opaque */ }

pub struct PoolConfig {
    pub reconnect: ReconnectPolicy,
    pub tick_interval: Duration,
    pub max_pending_events: usize,
    pub fan_out_wait_connecting: bool,  // default: false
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
        jitter_fraction: f32,           // 0.0..=1.0, see below
        max_attempts: Option<u32>,      // None = forever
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

// ReconnectGaveUp.attempts counts every connection attempt made
// for this peer's current life-of-pool registration: the initial
// connect (whether it succeeded and later dropped, or failed
// immediately) plus every reconnect attempt. A peer registered
// under ReconnectPolicy::None that reaches Up and then drops
// emits ReconnectGaveUp { attempts: 1, .. } -- the successful
// initial connect counts.

// PeerUp fires on every successful Up transition: the initial
// connect after `add_peer`, and every subsequent reconnect after
// a PeerDown -> Reconnecting -> Up sequence. There is no
// `PeerReconnected` variant at v0.1; consumers that need to
// distinguish "first connect" from "reconnect" correlate by
// tracking `PeerSnapshot::failure_count` (zero on the cold-start
// PeerUp, non-zero on every reconnect PeerUp) or by maintaining
// their own per-peer "have we seen this peer before" set. See
// Open question 10 for the trigger to add the discrimination as
// a first-class variant.

pub enum PeerDownReason {
    PeerNotResponding,         // tick deadline exceeded
    Closed,                    // peer closed cleanly
    LivenessProbeFailed(String), // periodic liveness probe failed on a silent peer
    AdapterError(String),      // any other adapter-side error
}

impl<A: rizer_erldist::Adapter> Pool<A> {
    pub fn with_connector<F>(config: PoolConfig, connector: F) -> Self
    where F: FnMut(&NodeName) -> Result<A, ConnectError> + 'static;

    // Builder: attach a liveness probe run on every freshly-connected
    // adapter before the peer is declared `Up`. On `Err` the pool routes
    // the peer through its ReconnectPolicy (as a connect failure) instead
    // of handing out a dead connection. The consumer supplies the probe
    // over the concrete `A` (the sans-io Adapter trait cannot health-check
    // generically); a typical probe is a one-shot DistConnection::health_check.
    pub fn with_liveness_probe<P>(self, probe: P) -> Self
    where P: FnMut(&mut A) -> Result<(), ConnectError> + 'static;

    // Builder: enable PERIODIC probing of established `Up` peers, reusing
    // the probe above. When an Up peer produces no inbound event (not even
    // a dist tick) for >= interval, the pool runs the probe; failure tears
    // the peer down (PeerDownReason::LivenessProbeFailed) and reconnects.
    // Off by default; no-op without a probe. Detects a silently-wedged peer
    // before net_ticktime (~60s) without lowering net_ticktime (the wrong
    // lever -- it is dual-purpose idle-tolerance and dead-detection).
    pub fn with_liveness_probe_interval(self, interval: Duration) -> Self;

    pub fn get(&mut self, node: &NodeName) -> Option<&mut A>;
    pub fn get_or_connect(&mut self, node: &NodeName) -> Result<&mut A, PoolError>;

    pub fn add_peer(&mut self, node: NodeName);
    pub fn remove_peer(&mut self, node: &NodeName);

    pub fn tick(&mut self, timeout: Duration) -> Vec<PoolEvent>;

    pub fn fan_out<F, R, E>(&mut self, op: F) -> FanOutResult<R, E>
    where F: FnMut(&NodeName, &mut A) -> Result<R, E>;

    pub fn peers(&self) -> Vec<PeerSnapshot>;
    pub fn healthy_count(&self) -> usize;
    pub fn poll_events(&mut self) -> Vec<PoolEvent>;
}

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

pub struct PeerSnapshot {
    pub node: NodeName,
    pub state: PeerState,
    pub connected_at: Option<Instant>,
    pub failure_count: u32,
}

pub enum PeerState {
    Connecting,
    Up,
    Reconnecting { attempt: u32, next_try_at: Instant },
    Failed { since: Instant, last_error: String },
}

pub enum PoolError {
    NoSuchPeer { node: NodeName },
    Connect { source: ConnectError },
    Timeout,
}

pub enum ConnectError {
    Underlying(String),
}
```

### Reconnect math

`ExponentialBackoff` computes the delay before attempt `n`
(zero-indexed, so the first reconnect uses `n = 0`) as:

```text
base_delay = min(initial * multiplier.powi(n), max)
jitter     = jitter_fraction * base_delay * (rand::<f32>() * 2.0 - 1.0)
delay      = max(Duration::ZERO, base_delay + jitter)
```

`jitter_fraction = 0.0` is deterministic backoff;
`jitter_fraction = 1.0` is uniform-random jitter in
`[0, 2 * base_delay]`. The `max` cap applies to the unjittered
`base_delay`, not the post-jitter result, so the actual delay
can briefly exceed `max` when jitter is high. This matches the
"jitter as smoothing, cap as policy" intent: the cap is what
the operator promised the backoff would not exceed in the
no-jitter case.

`FixedDelay` adds no jitter. Consumers wanting jittered fixed
delays use `ExponentialBackoff { multiplier: 1.0, ... }`.

`max_attempts: None` retries forever. There is no
"sensible default" here -- a long-running service typically
wants forever (the cluster will eventually come back); a
one-shot tool typically wants a small bound (fail fast and
report). Consumers pick deliberately.

### Jitter randomness source

The `jitter_fraction` field on `ReconnectPolicy::ExponentialBackoff`
requires a randomness source for the jitter computation. The pool's
default is `rand::thread_rng()` (thread-local OS-seeded RNG).

For deterministic testing, `PoolConfig::jitter_rng` accepts a custom
`Box<dyn rand::RngCore + Send>`. Test fixtures can pass a
`rand::rngs::StdRng::seed_from_u64(test_seed)` for reproducible
reconnect timing.

```text
pub struct PoolConfig {
    // ... existing fields ...
    pub jitter_rng: Option<Box<dyn rand::RngCore + Send>>,  // None = thread_rng
}
```

The default of `None` is correct for production (each Pool gets
fresh entropy); tests opting in get reproducibility.

### Connector closure (not a trait)

`Pool::with_connector` takes a boxed `FnMut(&NodeName) ->
Result<A, ConnectError>`. Each `Adapter` implementation has a
different config story -- the plaintext adapter wants a cookie,
`ConnectOptions`, a `HandshakeIdentity`; a future TLS adapter
adds certificate roots, SNI, and mTLS knobs; an async adapter
adds a runtime handle. Threading every adapter's config into
`PoolConfig` would either leak adapter-specific knobs into the
pool's surface or force a lowest-common-denominator config that
no adapter is happy with. A closure captures whatever the
consumer needs and presents a uniform "given a `NodeName`,
return an adapter" surface to the pool.

The trade-off: the closure's return type wraps the adapter's
own connect error as a `String` inside `ConnectError::
Underlying`. Pool-level diagnostics carry the stringified
detail; consumers that need the typed error keep their own
copy in the closure's environment. See Open question 4 for the
trigger to revisit.

### `get` / `get_or_connect`

`get(&NodeName)` returns the live adapter only if the peer is
currently `Up`. Other states (`Connecting`, `Reconnecting`,
`Failed`) return `None`; the consumer chooses whether to wait,
skip, or retry.

`get_or_connect(&NodeName)` is the blocking variant: the peer
must already be registered via `add_peer`; calling
`get_or_connect` for an unknown peer returns
`Err(PoolError::NoSuchPeer)`. For a registered peer that is
`Up`, the adapter is returned immediately. For a `Connecting`
or `Reconnecting` peer, the method drives `tick` internally
until the peer reaches `Up`, the configured reconnect attempts
are exhausted, or the internal deadline elapses. The internal
deadline for a `Reconnecting` peer is `next_try_at +
tick_interval`, giving the scheduled retry one full slice to
fire. A peer in `Connecting` state fires one tick that invokes
the connector directly; if it succeeds the adapter is returned
immediately. For an event-loop-shaped consumer (a cluster
controller, an observability daemon, an explorer), `get` plus
`add_peer` plus `tick` is the natural pattern; `get_or_connect`
is for imperative call sites and one-shot tools.

### `add_peer` / `remove_peer`

`add_peer(NodeName)` registers a peer the pool should manage;
the actual connect attempt fires on the next `tick`. Idempotent.
`remove_peer(&NodeName)` shuts the connection down (if any) and
forgets the peer; no further reconnects are attempted. Both
operations emit `PoolEvent`s on the next `tick` so the
consumer's event loop observes the transition.

### PoolEvent emission timing

All `PoolEvent`s are queued internally and drained by `tick`
(or `poll_events`); no event is emitted synchronously inside
`add_peer`, `remove_peer`, `get`, `get_or_connect`, or
`fan_out`. The contract is "events follow state transitions
on the next drain," which keeps the API uniform regardless of
whether the consumer drives via `tick`'s return value or via
`poll_events`. Concretely:

- `get_or_connect` succeeds by transitioning the peer to
  `Up` and returning the adapter; the `PeerUp` event is
  queued for the next drain rather than returned alongside.
- `fan_out` collects per-peer outcomes into `FanOutResult`
  synchronously; the `PeerDown` events for peers that
  errored mid-call are queued for the next drain.
- `add_peer` queues nothing immediately; the first
  `Connecting -> Up` transition during a later `tick`
  produces the `PeerUp` event.

### `tick`

The drive loop. In one call, `tick(timeout)`:

1. For each peer in `Connecting` state with an elapsed deadline,
   invokes the connector. On success transitions to `Up` and
   queues a `PeerUp` event; on failure transitions to
   `Reconnecting` (per the `ReconnectPolicy`) or `Failed` and
   queues `ReconnectFailed` / `ReconnectGaveUp` accordingly.
2. For each peer in `Reconnecting` state whose `next_try_at`
   has elapsed, queues a `ReconnectAttempt` event and invokes
   the connector.
3. For each peer in `Up` state, drives the underlying adapter's
   `poll` for a slice of the remaining timeout, draining its
   `DistEvent`s into the pool's lifecycle bookkeeping. An
   adapter returning `Err` transitions the peer to `Failed`
   and queues a `PeerDown` event with the typed reason.
4. Returns the drained `PoolEvent`s.

`tick_interval` is the maximum slice the pool gives any single
adapter's `poll` call within one `tick` call. Setting it short
keeps the per-peer fairness tight; setting it long reduces
syscall overhead. The default targets cluster-scale usage
(~10 peers, ~100 ms intervals).

The pool does not spawn threads internally. Consumers wanting
concurrent ticking across peers wrap with their own threading
shim; the typical case (one event loop, dozens of peers) is
served by the sequential shape.

### `fan_out`

Runs `op(node, adapter)` against every peer currently in `Up`
state, collecting per-peer outcomes into `FanOutResult`. Per-
target failure isolation is the load-bearing property: a
misbehaving peer (slow, disconnected mid-call, returning an
adapter error) must not block calls to other peers. The v0.1
implementation iterates peers sequentially -- one call at a
time, in `NodeName` order. A peer that returns `Err` is
recorded in `failures`; the loop continues to the next peer.

A peer whose adapter errors during the fan-out call transitions
to `Failed` and emits a `PeerDown` event (drained on the next
`tick`). This means a fan-out call across a partly-broken
cluster both surfaces the per-peer failures *and* drives the
pool's lifecycle bookkeeping forward.

#### `fan_out` per-peer-state semantics

`fan_out` takes a start-of-call snapshot of each known peer's
`PeerState` and dispatches per-state. The three result buckets
in `FanOutResult` partition the peer set: `successes` and
`failures` carry peers whose closure was invoked; `skipped`
carries peers whose closure was not invoked, with a typed
reason. Consumers reading the result get a deliberate signal:
"you asked for these peers but we did not attempt them --
re-arm or wait for reconnect."

- **`PeerState::Up`.** The peer is currently connected. `fan_out`
  invokes the closure with the live `&mut A` adapter.
  `Ok(R)` lands in `successes`; `Err(E)` lands in `failures`.
- **`PeerState::Connecting`.** The peer's initial connection is
  in progress (handshake not complete). By default `fan_out`
  does not block waiting for the connection to finish; the peer
  lands in `skipped` with `SkipReason::Connecting`. When
  `PoolConfig::fan_out_wait_connecting` is `true`, `fan_out`
  blocks (up to the per-call adapter timeout) waiting for
  `Connecting` peers to reach `Up`, then invokes the closure on
  whichever made it; peers that did not still land in `skipped`.
- **`PeerState::Reconnecting { attempt, next_try_at }`.** The
  peer disconnected and a retry is scheduled. `fan_out` does
  not block waiting for the reconnect to fire; the peer lands
  in `skipped` with `SkipReason::Reconnecting { attempt,
  next_try_at }`. Rationale: a reconnecting peer is observably
  down. The fan-out result reflects what is accessible right
  now, not what might be accessible after `next_try_at`.
- **`PeerState::Failed { since, last_error }`.** The peer has
  exhausted reconnect attempts (or `ReconnectPolicy::None` was
  set and the connection dropped). The peer lands in `skipped`
  with `SkipReason::Failed { since }`. `fan_out` does not
  auto-re-arm `Failed` peers; the consumer re-arms via
  `Pool::add_peer(node)` (re-trigger the connect attempt) or
  drops the peer via `Pool::remove_peer(node)`.

#### During-`fan_out` state changes

The snapshot is taken at the start of the call. Concurrent
`tick` from another thread is not possible (`Pool: !Sync`), but
a peer's underlying connection can still drop mid-iteration.
The rule:

- If the peer was `Up` at start-of-call, the closure is invoked.
- If the closure returns `Err(E)` because the adapter detected a
  closed connection mid-call, the entry lands in `failures` per
  the standard path. The pool's next `tick` will observe the
  disconnect and transition the peer to `Reconnecting` (or
  `Failed`, per policy).
- If the closure succeeds but the adapter has queued a
  `DistEvent::Closed` afterward, the next `fan_out` will see the
  peer as `Up`, `Reconnecting`, or `Failed` depending on tick
  timing. `fan_out` does not re-interrogate state mid-iteration;
  the lifecycle catches up on the next `tick`.

**Timeout shape.** The `op` closure receives a `&mut A` and is
responsible for whatever timeout it imposes on the underlying
adapter call; `fan_out` itself does not cap per-peer wall time
beyond what the adapter's own timeout knobs enforce. The total
wall time of a sequential fan-out is therefore the sum of
per-peer call times, not a shared budget. Worst case: every
peer's call takes the full per-call timeout, and the survey
takes `N * per_call_timeout` to complete. Consumers wanting a
total-survey cap impose one externally (their own surrounding
`Instant::now()` check, or a coarse wrapping thread shut down
by another timer). A future `fan_out_with_deadline` that caps
the survey wallclock and reports remaining-peers-as-failures is
named in Open questions; not earned at v0.1 (every consumer
that wants this can build it in five lines today).

Sequential execution at v0.1 is a correctness-first choice;
parallel fan-out is benchmark-earned future work (see Out of
scope / Deferred and Open question 1).

### `peers` / `healthy_count` / `poll_events`

Observability surface. `peers()` returns a snapshot of every
known peer's state for dashboards and diagnostics.
`healthy_count()` is the quick "are we alive enough to make
progress" probe. `poll_events()` is the alternative to taking
events out of `tick`'s return value for consumers that want to
drain events from a different code path.

### Composing with rizer-anchor

The canonical service-grade pattern: the pool surfaces lifecycle
events, the consumer composes anchor management on top. The pool
itself knows nothing about anchors (see *Out of scope / Out of
domain*); the seam is `PoolEvent` plus the consumer's per-peer
anchor handle bookkeeping.

When a peer drops, the previous connection's anchor process
detects `{nodedown, _}` on the peer side and fires its registered
cleanup actions per `rizer-anchor`'s contract. The next
reconnection gives the consumer a fresh dist channel with clean
peer-side state -- no anchors carry over. A consumer that wants
anchor coverage across reconnects re-installs on every `PeerUp`
event (which fires on initial connect *and* on reconnect; see the
`PoolEvent` note above). The recipe lives in
`docs/crates/rizer-anchor.md` under *Recipe: re-installing
anchors on reconnect*.

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up.

- **Peer discovery.** Knowing which `NodeName`s to add to the
  pool is `rizer-cluster-strategy`'s job (a focused crate
  with clear shape; ships when its scope doc lands). The pool
  trusts the consumer to call `add_peer` with the right set.
- **Anchor management.** The consumer owns whatever anchors
  (process registration, monitor refs, trace ports) it
  installed on a peer. The pool surfaces `PeerUp` and
  `PeerDown` events; the consumer is responsible for
  re-installing anchors on reconnect. The pool does not know
  what an anchor is; it emits the lifecycle event and lets
  the consumer react. See *Composing with rizer-anchor*
  above for the canonical recipe and
  `docs/crates/rizer-anchor.md` for the anchor contract
  itself.
- **Async runtimes.** `tokio`, `async-std`, `mio` are banned
  in this layer the same way they are banned in the underlying
  adapter. A future `rizer-dist-pool-tokio` (or an async-aware
  fork sharing the codec / types) is a sibling crate; this one
  stays blocking and generic-over-`Adapter`.
- **Salsa.** The pool is not a query system; it is a
  connection container. A `rizer-dist-pool-salsa` adapter
  crate would be a focused crate if one is ever earned, but
  the lifecycle-event shape does not obviously want
  incrementalisation.
- **Logging.** The pool emits typed `PoolEvent`s; the consumer
  decides whether to log them, count them, or surface them in
  a UI.
- **Load balancing for a single operation.** "Pick one healthy
  peer to run this query against" is a different abstraction
  from "run this query against every healthy peer." A
  consumer that wants random / round-robin / sticky selection
  builds it on top of `peers` + `get`; baking a policy in
  here would force every consumer into the same choice.
- **Cluster-membership coordination.** Quorum reads, leader
  election, gossip protocols, partition handling. Those are
  `rizer-cluster-fanout` or a higher-layer cluster-control
  crate; the pool is the connection substrate they would
  build atop.
- **DoS hardening.** Inherits the protocol crates' trust model
  (authenticated peers). The pool itself trusts the connector
  closure and the consumer's `add_peer` calls.

### Deferred (with engineering reason)

- **Parallel fan-out execution.** Tool-builder test: a tool
  fanning a query across hundreds of peers would expect the
  per-peer calls to overlap rather than serialise. Engineering
  reason: parallel execution requires either thread-per-call
  (with the lifecycle complexity of cancellation, joining,
  and panic isolation across N threads per call) or a
  multiplexing event-loop reshape of the pool (which would
  rewrite the tick model the rest of the surface is built
  around). Neither is the right v0.1 work without a workload
  showing it pays. Deferred-with-trigger per ADR 0015: lands
  when a benchmark demonstrates fan-out latency dominates a
  measurable workload. The sequential shape is correct;
  parallelism is an optimisation that earns its complexity.
- **Total-survey deadline on `fan_out`.** A
  `fan_out_with_deadline(deadline: Instant, op)` variant
  would cap the wallclock budget of an entire fan-out call,
  recording peers that did not complete in time as failures.
  Engineering reason: with sequential execution at v0.1 the
  cap is trivially achievable in consumer code (check
  `Instant::now() < deadline` inside `op`), and the
  parallel-fan-out reshape will likely change the right
  shape for the deadline knob (per-peer vs shared budget
  vs both). Pinning the API before the parallel work would
  lock us into the wrong shape. Trigger: the parallel
  fan-out work lands and a deadline knob earns its own
  design pass.

## Definition of done for v0.1

- The full public surface implemented per the scope above. No
  `unsafe`, no `panic!` on user input, no `unwrap` outside
  tests.
- `ReconnectPolicy` honoured end-to-end: `FixedDelay` fires
  reconnects at the configured cadence; `ExponentialBackoff`
  scales delays with jitter and respects `max_attempts`;
  `None` transitions straight to `Failed` on first error and
  emits `ReconnectGaveUp` immediately.
- `PoolEvent` emission ordered consistently with the state
  transitions (`PeerUp` after a successful `Up` transition;
  `PeerDown` before any subsequent `ReconnectAttempt`).
- `PeerDownReason` is derived from the `DistEvent::Closed`
  event's `NodeDownReason` (ADR 0026): `NetTickTimeout` ->
  `PeerNotResponding`, `ConnectionClosed` -> `Closed`,
  `SendNetTickFailed` -> `AdapterError`. A missed-tick death
  therefore reports `PeerNotResponding`, not the generic
  `Closed` it reported before the reason rode on the event.
- `fan_out` per-target failure isolation: a failing peer
  records in `failures` and does not interrupt subsequent
  peers; an erroring peer transitions to `Failed` and emits
  `PeerDown` on the next `tick`.
- `fan_out` per-peer-state semantics: with one `Up` peer, one
  `Connecting` peer, one `Reconnecting` peer, and one `Failed`
  peer in the pool, a single `fan_out` call places only the
  `Up` peer's outcome in `successes` (or `failures`) and the
  other three in `skipped` with the matching `SkipReason`
  variant.
- `fan_out` mid-call transition: a peer that is `Up` at
  start-of-call but whose adapter errors during the closure
  lands in `failures`, and the pool transitions the peer to
  `Reconnecting` / `Failed` per policy on the next `tick`.
- Layer 6 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `rizer-symbols`, `rizer-erldist`,
  `rizer-erldist-blocking`). All five gates green:
  `cargo build --workspace`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo fmt --check --all`, `cargo xtask check-layers`.
- Real-OTP integration test at
  `crates/rizer-dist-pool/tests/realotp.rs`: `#[ignore]`-gated;
  spins up two OTP nodes via `OtpFixture`, builds a pool
  connected to both, brings one node down, asserts
  `PeerDown` plus `ReconnectAttempt` events, brings it back,
  asserts `PeerUp`, runs a fan-out and verifies the down peer
  is skipped while the up peer succeeds.
- Mock-connector unit tests exercising state-machine
  transitions, reconnect timing, `PoolEvent` emission order,
  and fan-out failure isolation without real I/O.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inherited per-tier:

- The pool trusts the **connector closure** to produce a valid
  `A: Adapter` for a given `NodeName`. The closure embodies
  whatever auth the underlying adapter expects (cookies, TLS
  certs); the pool does not see those credentials.
- The pool trusts the **underlying adapter's** per-peer trust
  model -- for `rizer-erldist-blocking` that is cookie auth.
  An authenticated peer's protocol claims (identity, framing)
  flow through unchanged.
- The pool trusts the **consumer's `add_peer` calls** to name
  peers the consumer wants the pool to manage. The pool does
  not authenticate the `NodeName` itself; that responsibility
  is upstream.

Same-access caveat applies: a consumer attacking themselves
(passing a malicious closure, registering hostile peers) is
out of scope.

## Test strategy

- **Unit tests against an in-process mock connector.** A
  `tests/mock_connector.rs` helper supplies scripted
  `MockAdapter`s (via `rizer_otp_harness::mock::MockAdapter`)
  to the pool: one script per scenario. Coverage:
  - State-machine transitions: `Connecting -> Up`,
    `Up -> Reconnecting -> Up`, `Connecting -> Reconnecting
    -> Failed -> ReconnectGaveUp`.
  - Reconnect timing under each `ReconnectPolicy` variant
    (using a short tick interval and short delays so tests
    run sub-second).
  - `PoolEvent` emission order across each transition.
  - `fan_out` failure isolation: a `MockAdapter` configured
    to return `Err` on `send` records in `failures` while
    other peers' calls succeed.
  - `PeerDownReason` discrimination:
    `MockAdapter::dropping_after_send` produces
    `PeerNotResponding` vs `Closed` vs `AdapterError`
    depending on the underlying error variant.
  - `get_or_connect` blocking behaviour: returns once the
    peer transitions to `Up`, returns `Err(PoolError::
    Connect)` after `ReconnectGaveUp`, returns
    `Err(PoolError::Timeout)` if the internal deadline
    elapses.
- **Real-OTP integration test (ADR 0016 adapter posture).**
  `tests/realotp.rs` -- `#[ignore]` by default. Starts two
  real `erl` nodes via the shared `OtpFixture`, builds a
  pool with the plaintext connector, exercises:
  - `tick` brings both peers to `Up`; `PeerUp` events fire.
  - Killing one peer surfaces `PeerDown` with
    `PeerNotResponding` (after `net_ticktime`); subsequent
    `ReconnectAttempt` events fire on the configured cadence.
  - `fan_out` issues a small RPC against both peers when
    healthy; against one peer when the other is down. The
    down peer's failure does not interrupt the up peer's
    call.
  - Bringing the killed peer back triggers `PeerUp`.
  The test owns the daemon and node lifecycles via RAII
  guards mirroring `rizer-erldist-blocking::tests::realotp`.
- **No oracle file.** Per ADR 0016, adapter crates do not
  commit oracle TOMLs; the integration test is the live
  differential. The wire-format truth lives in
  `rizer-erldist`.
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Land
  when a fan-out workload surfaces parallelism as a
  measurable need; the same benchmark unblocks the
  parallel-fan-out deferred entry.

## Performance budget

"Don't be embarrassing." Per-call overhead is dominated by the
underlying adapter round trip plus the pool's bookkeeping
(state map lookup, event queue push); the pool's own work is
microseconds per call. The sequential-fan-out trade-off is
explicit: fan-out latency is the *sum* of per-peer round trips
plus the pool's per-peer overhead. For an N-peer cluster with
M-millisecond round trips, a fan-out call takes ~N*M
milliseconds. Consumers with workloads where that latency
matters block on the deferred parallel-fan-out work.

Benchmarks deferred-with-trigger per ADR 0015 (see Test
strategy). The pool is not in any hot loop today; the
explorer-style cluster tools that drive it issue tens to
hundreds of pool operations per session, not thousands per
second.

## Runtime stance

Blocking, sans-runtime, generic over `Adapter`. No async, no
`tokio` / `async-std` / `mio`. No salsa. No logging. The pool
itself spawns no threads; the consumer drives via `tick`.

`Pool<A>: Send` if `A: Send` (the typical case --
`DistConnection` is `Send`). `Pool<A>: !Sync`: concurrent
`get` and `tick` from two threads would race on the internal
state map, and the per-peer write coalescing inside each
adapter's `send` is not Sync either. Consumers wanting
concurrent access wrap with their own `Mutex<Pool<A>>` or
build a thread-per-pool shim.

The boxed connector closure is `FnMut + 'static`; the `'static`
bound lets the pool hold the closure across its own lifetime
and across thread moves (when `A: Send`).

## Open questions

These are deferred design decisions, each with a concrete
trigger for revisiting.

1. **Parallel fan-out.** Deferred. Trigger: a benchmark shows
   fan-out latency dominates a measurable workload. The
   reshape touches `tick`'s scheduling model; not free.
2. **Per-peer cookies / options inside the pool.** Today the
   connector closure owns the entire per-peer config. If
   multiple cookies / handshake identities / TLS configs
   need to cross a single pool, a richer API (a
   `PoolConnector` trait carrying a per-peer config method)
   would help. Trigger: a consumer surfaces the use case.
3. **Connection-level health probes beyond tick keepalive.**
   *Resolved.* `with_liveness_probe` runs a consumer-supplied
   probe (e.g. `DistConnection::health_check`) on every freshly-
   connected adapter before the peer is declared `Up` (closes the
   connect-time dead-on-arrival / `up_pending` hole), and
   `with_liveness_probe_interval` reuses that probe to *periodically*
   check an established `Up` peer that has gone silent, catching a
   wedged peer before net_ticktime would and without lowering
   net_ticktime. A probe failure surfaces as
   `PeerDownReason::LivenessProbeFailed`. See Open Q8 (same hole,
   application level) for what remains.
4. **Closure connector vs typed `PoolConnector` trait.** The
   closure shape is the right v0.1 choice (one adapter to
   wire; closure captures the config). When the second
   adapter (TLS, async, whatever lands first) materialises,
   the right refactor is likely a typed trait with an
   associated config type. Trigger: the second adapter
   crate lands and a real consumer pools both.
5. **Bounded vs unbounded `pending_events`.** `PoolConfig::
   max_pending_events` is a hard cap; events past the cap
   are dropped (oldest-first) and a
   `PoolEvent::EventsDropped { dropped: N }` marker is
   prepended to the next drain so the consumer learns about
   the gap and can reconcile via `peers()`. A consumer that
   wants guaranteed delivery wraps the pool with their own
   forwarding loop. Trigger: a consumer surfaces a need for
   ordered, lossless event delivery (most likely candidate
   is a remote audit-log target).
6. **Connector retry semantics.** A connector closure that
   takes seconds to return blocks the `tick` slice it runs
   in. Today the consumer chooses a fast-failing connector
   (with internal timeouts). Trigger: a consumer surfaces a
   connector whose own latency profile is awkward.
7. **Per-peer reconnect policy.** `PoolConfig::reconnect`
   is one policy for the whole pool. A long-running service
   talking to a heterogeneous cluster may want
   "critical-peer = retry forever, scratch-peer = give up
   after 3" semantics, and this is one of the more salient
   gaps once production services are the audience -- a
   tier-1 peer and an optional sidecar peer rarely warrant
   the same backoff. The natural shape is an
   `add_peer_with_policy(NodeName, ReconnectPolicy)` builder
   plus a per-peer override that falls back to the pool
   default. Not earned at v0.1; the global-policy shape
   covers the common case. Trigger: a consumer surfaces
   the heterogeneous-criticality pattern.
8. **Application-level health probes.** *Largely resolved by
   the consumer-supplied probe.* The adapter's tick keepalive
   proves only the dist channel is alive, not that a peer's
   `gen_server` is responsive. `with_liveness_probe_interval`
   runs the consumer's own probe closure on a silent peer, and
   that closure can check whatever the consumer wants -- a bare
   `erlang:node()`, or a deeper application-level RPC against a
   specific registered process. The pool does not prescribe the
   probe's depth. What is NOT yet offered: probing a peer that
   is *not* silent (the probe only fires after `interval` of no
   inbound events, on the assumption a ticking peer is healthy
   enough). A consumer needing unconditional periodic
   application health checks regardless of tick traffic would
   drive that from their own loop via `fan_out`. Trigger: a
   consumer surfaces the always-probe-regardless pattern.
9. **Bounded peer count with eviction policy.** A service-
   discovery scenario where the candidate set is unbounded
   wants the pool to hold "at most N healthy peers"
   with LRU / least-failures / consumer-tagged eviction.
   Today the consumer manages this externally
   (`peers()` snapshot + `remove_peer` calls). Trigger: a
   consumer surfaces the unbounded-candidates pattern;
   most service-mesh deployments are well-served by the
   external-eviction shape and do not need this.
10. **`PeerUp` event after reconnect, distinct from
    cold-start `PeerUp`.** A consumer that distinguishes
    "first successful connect" from "successful reconnect"
    (e.g. to re-install anchors only on the second case)
    could use a `PeerReconnected` variant. Today both fire
    `PeerUp` and the consumer correlates by tracking
    `failure_count` across drains. Trigger: a consumer
    surfaces the discrimination as load-bearing.
11. **Pool-level topology consensus.** The pool already
    drains lifecycle events from every peer's underlying
    adapter, so it has the raw data to compute "which peers
    agree on the cluster membership" without an extra round
    trip. Today that synthesis lives in
    `rizer-cluster-fanout::partition_view` (which makes
    explicit RPC calls per peer); a pool-side projection
    would be cheaper but couples the pool to a
    cluster-semantics opinion. Trigger: a consumer surfaces
    a workload where the explicit partition-view RPC is the
    bottleneck.
12. **Concurrent `fan_out` modifications.** `fan_out` uses a
    start-of-call peer-state snapshot. If a peer transitions
    during iteration (the underlying adapter detects a close
    mid-call), the closure either succeeds against the
    now-stale adapter or returns an `Err` that lands in
    `failures`; either way the pool's next `tick` reconciles
    state. A future shape that re-interrogates state per peer
    just before invoking the closure would tighten the
    snapshot window but adds bookkeeping no consumer has
    surfaced as load-bearing. Deferred to consumer-earned
    shape.

## Notes on design choices

Six load-bearing decisions, surfaced because the alternatives
are tempting:

- **Auto-reconnect, not OTP `net_kernel` semantics.** OTP's
  `net_kernel` does *not* auto-reconnect dist connections: once
  a peer is gone it is gone, and the surviving node expects the
  peer (or an operator) to re-establish the link. That is the
  right posture for a BEAM node, where every node is itself a
  full participant capable of initiating a connect, and where
  `global` / `pg` already own the membership state machine. It
  is the *wrong* posture for a long-running Rust-side service
  that needs to stay paired with a known fleet across transient
  network blips and rolling restarts. The auto-reconnect plus
  `ReconnectPolicy` shape here is the libcluster-style
  production primitive (its `Strategy` modules wrap
  reconnection-on-disappearance around `net_kernel` for exactly
  this reason); we surface it as a first-class option rather
  than forcing every consumer to rebuild it. This is a tooling-
  side improvement on raw OTP semantics for production use, not
  a divergence from OTP that ignores the BEAM contract -- the
  underlying `DistConnection` honours the same handshake,
  ticktime, and disconnect protocol; only the *policy of what
  to do once disconnected* differs.
- **Closure-based connector, not a typed `PoolConnector`
  trait.** The closure captures whatever per-adapter config
  the consumer needs without forcing every adapter's config
  knobs into `PoolConfig`. The cost is the stringified error
  in `ConnectError::Underlying`; the benefit is generality
  across adapter shapes that don't yet exist (TLS, async).
  Open question 4 names the refactor trigger.
- **Tick-driven, no internal threads.** Matches the underlying
  blocking adapter; the consumer owns the threading model.
  A thread-per-peer shape inside the pool would force a
  threading choice on every consumer plus shutdown / panic-
  handling complexity that does not earn its keep at this
  layer. Consumers that want a thread wrap the `tick` loop
  themselves in five lines.
- **Sequential fan-out at v0.1.** Correctness first. Per-
  target failure isolation is the load-bearing property; that
  is achieved in the sequential shape without the cancellation-
  and-panic-isolation complexity that parallel execution
  brings. Parallel fan-out is benchmark-earned future work,
  not a v0.1 cut.
- **`PoolEvent` over callbacks.** Events compose with other
  event sources (anchor cleanup, health monitors, application
  timers) into a single consumer event loop. Callbacks would
  invert control and tie the pool to the consumer's threading
  model; the event shape stays neutral.
- **`fan_out` is a point-in-time survey, not a guaranteed-
  delivery operation.** It uses a start-of-call peer-state
  snapshot. Non-`Up` peers land in `skipped` with a typed
  reason rather than blocking the call or being silently
  omitted. Mid-call transitions surface as `failures` (from
  the closure's adapter errors); the pool's next `tick`
  reconciles state. The alternative -- blocking until every
  registered peer is reachable, or papering over non-`Up`
  peers as `failures` -- would conflate "the peer is not
  available right now" with "the peer rejected the call,"
  and the operator-facing distinction is load-bearing for
  partial-cluster diagnostics. The `fan_out_wait_connecting`
  knob is the one concession: a consumer that has just called
  `add_peer` and wants the first `fan_out` to wait for the
  initial handshake opts in explicitly.

## Notes on shape

The pool's design borrows from the OTP `net_kernel` /
`dist_util` pattern of "one process per connection, owning
the lifecycle, emitting messages on transitions" without
adopting the BEAM-process / message-passing mechanism itself.
The `tick`-plus-events shape is the sans-process equivalent:
the pool is the lifecycle-owning value, and `PoolEvent`s are
the messages it would emit if it were a process. Consumers
that want gen_server-shaped wrapping over a pool build a
small process around it; the toolbox primitive stays neutral.

The `(NodeName, Adapter)` map is the canonical cluster-pool
shape across the BEAM ecosystem; this crate is rizer's
expression of it for any long-running Rust-side service or
tool that participates as a BEAM cluster peer -- explorers,
deployment systems, observability daemons, distributed-cache
participants, and Rust-side OTP-application equivalents all
reach for the same primitive.
