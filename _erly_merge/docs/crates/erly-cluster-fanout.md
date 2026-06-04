# erly-cluster-fanout

Status: ready
Release: v0.1
Layer: 7 (depends on `erly-cluster` and `erly-dist-pool-blocking`,
both at layer 6)
Dependencies: `erly-symbols`, `erly-etf`, `erly-rpc`,
`erly-erldist`, `erly-cluster`, `erly-dist-pool-blocking`
Peer-OTP: inherits from `erly-cluster` /
`erly-erldist-blocking`

## What this crate is

The cluster-wide query layer. Composes `erly-dist-pool-blocking` (multi-
connection management) with `erly-cluster` (per-node typed
introspection verbs) to produce fleet-level queries: "give me a
snapshot of every process across all 12 nodes," "where is this
globally-registered name living right now," "do all my nodes
agree on cluster membership." Per-target failure isolation is
the load-bearing property: a misbehaving peer does not poison
the survey, it lands in `FleetResult::failures` while the rest
of the peers continue.

Fan-out across a known peer set is a primitive any cluster-
wide Rust service needs, not specifically an observability
concern. A Rust-side distributed cache invalidating keys on
every peer, an orchestration controller broadcasting a config
change, a deployment tool gathering per-node version
fingerprints, a health-aggregation daemon, an explorer
debugging a misbehaving cluster, or a Rust-side
OTP-application equivalent fanning a query across siblings all
want the same shape: one logical operation, every healthy
peer, per-target failure isolation, structured outcomes. This
is the crate that fills the multi-node gap `erly-cluster`'s
scope doc explicitly defers. The `erly-cluster.md` *Out of
domain* section names "Distributed-Erlang-cluster operations"
and routes them to sibling crates with their own scope. The
multicall / sbcast / abcast shape -- one query, every peer,
collect outcomes -- belongs above `erly-cluster`, not inside
it; cluster stays sans-io and single-adapter, and this crate
is the multi-adapter composition that runs cluster's verbs
against every peer the pool currently knows.

Shape: blocking, generic over `erly_erldist::Adapter`,
sequential at v0.1. Each `FleetSession` borrows a mutable
reference to a `erly_dist_pool::Pool` and maintains one
`erly_rpc::Rpc` per peer it has talked to (the per-peer RPC
state caches the pending-id machinery across calls). Parallel
execution lands when benchmarks warrant; the v0.1 sequential
shape is correctness-first and matches the
`erly-dist-pool-blocking::fan_out` precedent.

## Scope

A `FleetSession<'a, A>` value borrowing a mutable `Pool<A>`, a
single fan-out primitive that runs a per-node closure with
per-target failure isolation, a typed set of fleet-wide
introspection verbs built on top of the primitive, a small
cluster-shape diagnostic suite (partition detection, health
fingerprints), and three result / error types.

### Public surface

```text
pub struct FleetSession<'a, A: erly_erldist::Adapter> {
    pool: &'a mut erly_dist_pool::Pool<A>,
    // Each cached Rpc is tagged with the peer's connection
    // generation (pool failure_count) so a same-window reconnect
    // resets stale state before reuse -- see behavioral guarantees.
    rpcs: HashMap<NodeName, erly_rpc::Rpc /* + generation */>,
}

impl<'a, A: erly_erldist::Adapter> FleetSession<'a, A> {
    pub fn new(pool: &'a mut erly_dist_pool::Pool<A>, local_caller: erly_rpc::LocalCaller) -> Self;

    // -- Per-node fan-out primitive --

    pub fn fan_out<F, R>(&mut self, op: F, timeout: Duration) -> FleetResult<R>
    where
        F: Fn(&mut erly_cluster::Session<'_, A>)
            -> Result<R, erly_cluster::SessionError<A::Error>>
            + Send + Sync + Clone + 'static;

    // -- Typed cluster-wide queries built on fan_out --

    pub fn process_count(&mut self, timeout: Duration) -> FleetResult<u64>;
    pub fn nodes_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>>;
    pub fn nodes_connected_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>>;
    pub fn registered_locally(&mut self, timeout: Duration)
        -> FleetResult<Vec<erly_cluster::RegisteredEntry>>;
    pub fn whereis_locally(&mut self, name: Atom, timeout: Duration)
        -> FleetResult<Option<erly_cluster::WhereisTarget>>;
    pub fn applications(&mut self, timeout: Duration)
        -> FleetResult<Vec<erly_cluster::ApplicationEntry>>;
    pub fn system_info(&mut self, key: erly_cluster::SystemInfoKey, timeout: Duration)
        -> FleetResult<erly_cluster::SystemInfoValue>;
    pub fn memory(&mut self, timeout: Duration)
        -> FleetResult<erly_cluster::MemorySnapshot>;
    pub fn ets_tables(&mut self, timeout: Duration)
        -> FleetResult<Vec<erly_cluster::EtsTableId>>;

    // -- Aggregation helpers built on fan_out --

    pub fn whereis_anywhere(&mut self, name: Atom, timeout: Duration)
        -> Result<Option<(NodeName, erly_cluster::WhereisTarget)>, FleetError>;
    pub fn cluster_topology(&mut self, timeout: Duration)
        -> FleetResult<Vec<NodeName>>;
    pub fn health_fingerprints(&mut self, timeout: Duration)
        -> FleetResult<HealthFingerprint>;
    pub fn partition_view(&mut self, timeout: Duration)
        -> Result<PartitionView, FleetError>;
}

pub struct FleetResult<T> {
    pub successes: Vec<(NodeName, T)>,
    pub failures: Vec<(NodeName, FleetError)>,
    pub skipped: Vec<NodeName>,
}

impl<T> FleetResult<T> {
    pub fn is_complete(&self) -> bool;
    pub fn success_count(&self) -> usize;
    pub fn failure_count(&self) -> usize;
}

pub enum FleetError {
    Cluster(erly_cluster::ClusterError),
    BadReply { reason: erly_cluster::ReplyParseError },
    BadRpc(erly_etf::Term),
    Adapter(Box<dyn std::error::Error + Send + Sync + 'static>),
    Timeout,
    NodeDown,
    NoPeers,
}

pub struct HealthFingerprint {
    pub process_count: u64,
    pub memory_total: u64,
    pub run_queue: u32,
    pub at: Instant,
}

pub struct PartitionView {
    pub views_by_node: HashMap<NodeName, Vec<NodeName>>,
    pub consensus_set: BTreeSet<NodeName>,
    pub disagreement: Vec<(NodeName, NodeName)>,
}

impl PartitionView {
    /// Compute a `PartitionView` from a raw `views_by_node` map.
    /// Typically the map is gathered by `FleetSession::partition_view`,
    /// but any source of per-observer membership views is valid
    /// (cached telemetry, constructed-input diagnostics, a tool
    /// composing the consensus computation without a live cluster).
    pub fn compute(views_by_node: HashMap<NodeName, Vec<NodeName>>) -> Self;
}
```

### Behavioral guarantees

1. **Per-target failure isolation.** A failure on peer X
   (timeout, decode error, `NodeDown`) does *not* prevent the
   survey from completing on peer Y. Results land in
   `FleetResult::successes`, `failures`, or `skipped` according
   to the distinct cause. This is the load-bearing property of
   the crate; every verb is built on `fan_out` so the same
   guarantee holds across the public surface.
2. **Sequential execution at v0.1.** `fan_out` iterates peers
   in `NodeName` order, one call at a time. The `timeout`
   argument is passed as the per-peer deadline; `fan_out`
   enforces it around each closure call. Total wall time is at
   most `timeout * healthy_peer_count`. Parallel execution is
   benchmark-earned future work (see Open question 1).
3. **Skipped vs failed.** Peers not in `PeerState::Up` at the
   moment fan-out starts are reported as `skipped`. Peers
   that fail mid-call (timeout, adapter error, decode failure,
   `SessionError::NodeDown` mid-survey) are reported as
   `failures`. Distinct outcomes for distinct causes.

   **Topology-change-mid-survey posture.** `fan_out` snapshots
   the pool's `PeerState::Up` set once at the start of the
   survey; peers that leave `Up` after the snapshot but before
   their turn lands in `failures` (the per-peer call will fail
   with an adapter error or `NodeDown`). Peers that join `Up`
   after the snapshot are *not* included in the survey -- they
   land in neither `skipped` nor `failures`, which is the
   correct outcome for "the snapshot is the survey unit." A
   consumer that wants to capture late-joiners runs a second
   `fan_out` once the first completes; the snapshot semantics
   keep each survey a clean unit of work.
4. **Per-peer RPC state caching.** Each `FleetSession`
   maintains one `erly_rpc::Rpc` per peer it has talked to,
   cached in the `rpcs` field. Subsequent calls to the same
   peer reuse the same pending-state machinery. The
   `FleetSession` cleans up per-peer state via
   `Rpc::on_disconnect` when a peer transitions to a non-`Up`
   state observed during fan-out.

   The cached `Rpc` is tagged with the peer's connection
   generation -- the pool's `PeerSnapshot::failure_count`, which
   increments on every disconnect. A peer that cycles
   Up->Down->Up entirely between two `fan_out` calls is `Up`
   again at the post-fan-out cleanup, so the "no longer Up"
   sweep cannot see the drop; its `failure_count` advanced,
   though. Before reusing a cached `Rpc`, `fan_out` compares the
   recorded generation against the current snapshot and, on a
   mismatch, resets the state machine via `Rpc::on_disconnect`
   so stale `alias_index` / `spawn_index` / `outbound` / pending
   entries from the dead connection do not leak into the fresh
   one. This mirrors OTP's per-connection session reset, where a
   new distribution connection establishes an independent
   session.

### `fan_out`

The primitive every other verb uses. Walks the pool's
currently-`Up` peers in order; for each one, constructs (or
reuses) the per-peer `Rpc`, builds a transient
`erly_cluster::Session` around the pool's adapter for that
peer, and invokes the closure with that session. The explicit
`timeout: Duration` argument is the per-peer deadline enforced
around each closure call. The closure gets the full
`erly-cluster` typed-verb surface; the crate adds the
multi-peer dispatch, the per-target outcome bucket, and the
timeout enforcement around each call.

The closure bound (`Fn + Send + Sync + Clone + 'static`) allows
`fan_out` to clone the closure for each peer's call without
requiring `FnMut` semantics. Closures that capture shared
read-only state (`Arc`-wrapped configs, name atoms, etc.) satisfy
this bound naturally.

A peer that returns `Err(SessionError::Adapter(_))` records in
`failures` with `FleetError::Adapter` (boxed, source chain
preserved); `SessionError::Cluster` records as
`FleetError::Cluster`; `SessionError::BadReply` records as
`FleetError::BadReply`; `SessionError::BadRpc` records as
`FleetError::BadRpc` (carrying the `Reason` term verbatim);
`Timeout` records as `FleetError::Timeout`; `NodeDown` records
as `FleetError::NodeDown`. Every typed source is preserved so
consumers can distinguish retryable failures (`Timeout`,
`NodeDown`) from fatal ones (`BadRpc`, `BadReply`, `Cluster`)
without string-matching.

`FleetError::NoPeers` is reserved for the pool having zero
peers in `Up` state at the start of the survey, distinguishing
"the survey ran and everything failed" from "no survey was
possible." Verbs that return `FleetResult<T>` directly fold
`NoPeers` into an empty result (every bucket empty);
single-answer verbs (`whereis_anywhere`, `partition_view`)
return `Err(FleetError::NoPeers)`.

### Typed cluster-wide queries

The verbs in the second block above mirror `erly-cluster`'s
single-node surface one-for-one against every peer. Each is a
thin wrapper around `fan_out` plus the corresponding
`erly_cluster::Session::<verb>` call. Reply types come from
`erly_cluster` directly -- this crate does not redefine
`ApplicationEntry`, `SystemInfoValue`, `MemorySnapshot`,
`RegisteredEntry`, or `EtsTableId`.

`nodes_connected_view` calls `erlang:nodes(connected)` on each
peer via `erly_cluster::Session::nodes_connected`. Unlike
`nodes_view` (which calls `erlang:nodes()` / visible-only),
`nodes_connected_view` includes hidden nodes. It is the
underlying verb for `cluster_topology` and `partition_view`,
which need to see all connected peers including hidden-node
participants like observer instances and deployment tools.

### Aggregation helpers

Three patterns that recur across cluster tools and earn
named entries on the public surface:

- **`whereis_anywhere`** -- searches every connected peer for
  a locally-registered name, returns the first match.
  Equivalent to "where is `my_named_process` actually living"
  across a cluster where the name is locally registered (the
  `global` module's territory is a different crate).
- **`cluster_topology`** -- snapshots every node's `nodes()`
  view. Useful as a building block for partition diagnostics;
  consumers usually go straight to `partition_view` instead.
- **`health_fingerprints`** -- gathers `process_count + memory.total
  + run_queue` from every node in one pass. A building block
  for general cluster-health awareness: small enough to log
  per-tick during an event-loop driver, big enough to spot a
  sick peer at a glance. The default four axes (the three
  counters plus the captured-at timestamp) give every consumer
  a baseline "is the fleet OK" signal; production services
  compose this with their own health metrics, SLO budgets, or
  alerting thresholds rather than relying on the fingerprint
  as the only health signal. v0.1 shape is a fixed three-field
  struct (plus the timestamp); a richer configurable variant
  (`HealthFingerprintConfig` selecting from `port_count`,
  `atom_count`, `binary_memory`, `gc_count`,
  `last_gc_at`-equivalent, `scheduler_wall_time`) is a focused
  future addition (see Open question 6). The fixed v0.1 shape
  prioritises "spot a sick peer at a glance" -- a saturated
  process table, runaway memory, or a wedged scheduler each
  show up in one of the three numbers. Richer axes are
  available *today* via `FleetSession::fan_out` plus a custom
  per-peer closure that calls the cluster verbs the consumer
  wants; the named verb is for the curated common case.
- **`partition_view`** -- compares every node's `nodes()`
  view to detect splits. Returns a `PartitionView` describing
  the consensus set (intersection of all views) and the
  disagreement pairs `(node, observer)` where `observer` does
  not see `node`. v0.1 considers only peers currently in
  `PeerState::Up`; nodes that are named in the pool but not
  connected do not participate (see Open question 4). The
  audience is any service that needs to detect split-brain
  scenarios -- a controller that should refuse to commit
  during a partition, a cache that wants to drop stale
  shards, a deployment tool that should not roll out into a
  half-isolated fleet, or a debugging session inspecting
  cluster health.

  **Snapshot vs subscription, and why.** OTP exposes
  membership changes through `net_kernel:monitor_nodes/1`, a
  synchronous subscription that delivers `nodeup` /
  `nodedown` messages into a subscriber process running
  *inside* the BEAM. We run outside the BEAM, so we cannot
  hold that subscription synchronously; the v0.1 surface is
  snapshot-based instead, polling every peer's `nodes()` on
  demand. Services or tools that want event-driven detection
  subscribe to `erly-dist-pool-blocking`'s `PoolEvent` stream and
  synthesise membership transitions from the
  `PeerUp` / `PeerDown` flow; `partition_view` is the
  point-in-time consensus computation layered on top.

  **Hidden-node inclusion.** `partition_view` delegates to
  `nodes_connected_view`, which calls `erlang:nodes(connected)`
  on each peer. This includes hidden nodes (observer instances,
  deployment tools, and other out-of-band consumers) in the
  per-peer membership view. This is the correct posture for
  partition diagnostics: a split that isolates a hidden
  monitoring node is a real split worth surfacing. Callers
  who need the strictly-visible view can call
  `nodes_view` and compute `PartitionView::compute` directly.

  **Comparison to libcluster / Nervous.** Cluster-membership
  systems tend to use one of three approaches: ETS-table-
  backed gossip (libcluster's strategy modules), consensus-
  set computation against `nodes()` (Nervous, observer's
  "Nodes" tab), or external coordination (etcd / Consul). The
  fan-out crate sits in the second bucket and matches the
  observer-tab posture: trust the fleet's own view, surface
  disagreements as data, do not pretend to be a membership
  authority. The pool's `PeerState::Up` set is the ground
  truth for what counts as "participating"; the rest is
  diagnostics. Services that *do* need an authoritative
  membership decision compose this signal with their own
  quorum / fencing logic on top.

## Out of scope

### Out of domain

Permanent scope cuts. A future release of this crate does not
pick these up; either a different focused crate does, or no
crate does.

- **Cluster-wide mutation.** v0.1 is read-only by design,
  mirroring `erly-cluster`. Fleet-wide `application:stop/1`,
  `code:purge/1`, `erlang:exit/2` belong to a sibling
  `erly-cluster-fanout-mutate` if it earns its place; that
  crate's scope doc lands when a tool builder reaches for it.
- **Peer discovery.** Knowing which `NodeName`s to add to the
  pool is `erly-cluster-strategy`'s job. `FleetSession`
  consumes whatever peers the pool currently has registered.
- **Pool management.** Connection lifecycle, reconnect
  policy, lifecycle events: all `erly-dist-pool-blocking`. The fan-out
  layer reads `PeerState::Up` from the pool and otherwise does
  not participate in the lifecycle.
- **Single-adapter session work.** Per-node typed verbs are
  `erly-cluster`. This crate is the multi-adapter wrapper
  *around* `erly-cluster`, not an extension *of* it.
- **Cross-cluster federation.** "Fan a query across two
  separate clusters and merge the result" is a different
  abstraction; `FleetSession` borrows one pool, and a federated
  query borrows N pools with merge semantics that are not
  obvious. Lives in a different crate if it ever lands.
- **Async runtimes.** `tokio`, `async-std`, `mio` are banned
  here the same way they are in `erly-cluster` and
  `erly-dist-pool-blocking`. A `erly-cluster-fanout-tokio` (or
  async-aware sibling sharing the types) is a focused crate
  the day its underlying pool / cluster siblings land.
- **Salsa.** The fan-out shape is "ask every peer, fold the
  outcomes"; incrementalisation would not obviously help and
  the cache-invalidation story across reconnects is not
  worked out. A `erly-cluster-fanout-salsa` adapter crate is
  a focused crate if one is ever earned.
- **Logging.** Outcomes are typed values; the consumer decides
  whether to log them, count them, or surface them in a UI.

### Deferred (with engineering reason)

- **Parallel fan-out execution.** Tool-builder test: a tool
  surveying hundreds of peers would expect per-peer calls to
  overlap rather than serialise. Engineering reason: the same
  as `erly-dist-pool-blocking::fan_out` -- parallel execution requires
  either thread-per-call (with cancellation, joining, and
  panic-isolation complexity per call) or a multiplexing
  event-loop reshape of the pool's `tick` model. Neither is
  the right v0.1 work without a workload showing it pays.
  Deferred-with-trigger per ADR 0015: lands when a benchmark
  demonstrates fan-out latency dominates a measurable
  workload. The same benchmark that earns parallel fan-out at
  the pool layer earns it here.
- **Streaming results.** Tool-builder test: a long-running
  dashboard might want to act on partial results (render the
  first 5 nodes' answers while the 6th is still in flight)
  rather than wait for `FleetResult` to collect all outcomes.
  Engineering reason: streaming requires an iterator or
  `Stream`-shaped abstraction that does not fit the
  collect-all `FleetResult` shape; designing the
  yield-on-completion shape without entangling the consumer's
  threading or runtime is non-trivial. Lands when a consumer
  surfaces a need to act on partial results.
- **Per-query peer filter (`fan_out_to`).** Tool-builder test:
  a targeted debugging session wants to run a query against
  three specific nodes, not the whole fleet. Engineering
  reason for deferral: trivially expressible today via a
  closure that returns `Ok(skip)` for peers outside the set,
  with the surface "looks like a regular fan-out but skipped
  most peers." A first-class `fan_out_to(peers: &[NodeName],
  op, timeout)` helper that drops the closure boilerplate is
  a thin convenience method earning its place when a consumer
  surfaces the pattern. The cluster verbs built on `fan_out`
  would all grow `_to` variants symmetrically; deferring the
  full set until one is asked for keeps the v0.1 surface
  small.
- **Aggregation helpers (`FleetResult::sum`, `max`,
  `aggregate_with`).** Tool-builder test: a dashboard
  computing "total process count across the fleet" or "max
  memory of any node" iterates `FleetResult::successes`
  manually today. Engineering reason for deferral: the iter
  is one line for each common pattern; encoding the helper
  set requires picking which combinators land first (sum,
  max, min, fold, average?) and which numeric type they
  return. Lands when a recurring aggregation pattern surfaces
  across two or more consumer tools (the "3rd use earns
  consideration" bar). The `FleetResult` value already
  exposes `successes: Vec<(NodeName, T)>` so consumer code is
  not blocked.
- **TTL-cache on `FleetSession`.** Tool-builder test: a
  refresh-driven UI at 1Hz pulls health fingerprints from a
  10-second-stale background sweep rather than re-survey on
  every refresh. Engineering reason for deferral: the
  cache-invalidation story across reconnects, partition
  events, and per-peer state changes is non-trivial; getting
  it wrong means stale data outliving its peer. v0.1 leaves
  caching to the consumer (a 10-line wrapper that holds the
  last `FleetResult` plus an `Instant` is straightforward to
  build externally). Lands when a consumer surfaces a clear
  staleness contract.

## Definition of done for v0.1

- Every method on `FleetSession` implemented per the surface
  above. No `unsafe`, no `panic!` on user input, no `unwrap`
  outside tests.
- Per-target failure isolation tested: a `MockAdapter`
  configured to fail on one peer records in `failures` while
  other peers' calls land in `successes`; the survey
  completes.
- `FleetError` variants discriminate correctly: `Timeout`
  fires when a per-peer call exceeds the budget; `NodeDown`
  fires when the RPC state machine detects a disconnect mid-
  call; `Adapter` wraps the transport error (boxed, source
  chain intact); `Cluster` wraps encode-side errors;
  `BadReply` wraps reply-parse failures; `BadRpc` carries the
  OTP `{badrpc, Reason}` term verbatim; `NoPeers` fires when
  the pool has zero `Up` peers at survey start. Each source is
  typed so consumers can pattern-match retryable vs fatal
  without string-matching.
- `FleetResult::is_complete`, `success_count`, `failure_count`
  agree on bookkeeping (`successes.len() + failures.len() +
  skipped.len()` equals the pool's known-peer count).
- Real-OTP integration test at
  `crates/erly-cluster-fanout/tests/realotp.rs`:
  self-skipping via `epmd_available()` / `erl_available()`
  guards, mirroring `erly-dist-pool-blocking/tests/realotp.rs`. Spins
  up `epmd` + a three-node `OtpFixture` cluster, builds a
  pool connected to all three, exercises:
  - `process_count` returns a `FleetResult` with three
    successes; the integer values are within an order of
    magnitude of each other (sanity check).
  - Killing one node mid-survey lands one entry in `failures`
    while the other two land in `successes`.
  - Registering a name on node 2; `whereis_anywhere` returns
    `Some((node2, pid))`.
  - `partition_view` against the live three-node fleet returns
    a well-formed `PartitionView` (happy-path structural check).
    The split-brain disagreement scenario is exercised by
    `tests/unit.rs::partition_view_split_brain` and
    `partition_view_asymmetric_split`, which construct
    `views_by_node` directly -- a real network partition
    mid-test is out of v0.1 scope (engineering reason:
    simulating an OTP-side traffic block requires either
    iptables or a custom `net_kernel` shim and is not
    load-bearing for the public surface).
  - `health_fingerprints` returns a shape per node with all
    three fields populated.
- Mock-pool unit tests at
  `crates/erly-cluster-fanout/tests/unit.rs` exercise
  `fan_out` outcome routing against scripted `MockAdapter`s
  without real I/O.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-etf`, `erly-rpc`,
  `erly-erldist`, `erly-cluster`, `erly-dist-pool-blocking`). All
  five gates green: `cargo fmt --check --all`, `cargo build
  --workspace`, `cargo clippy --workspace --all-targets --
  -D warnings`, `cargo test --workspace`, `cargo xtask
  check-layers`.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inherited from the layers below:

- Per-peer auth is `erly-dist-pool-blocking`'s connector closure
  (cookie auth via `erly-erldist-blocking`'s
  `HandshakeIdentity`, or whatever a future adapter
  provides). Fan-out does not see credentials.
- Protocol claims (peer identity, framing) inherit from
  `erly-erldist` / `erly-cluster`'s trust assumptions.
- Fan-out itself adds *no* trust assumptions. A misbehaving
  peer is handled at the resilience layer (bucketed as a
  failure, not propagated as a panic).

Same-access caveat applies: a consumer attacking themselves
(passing a hostile closure to the pool, registering hostile
peers) is out of scope.

## Test strategy

- **Unit tests** (`tests/unit.rs`): `FleetResult` bookkeeping
  invariants; `FleetError` variant construction;
  `HealthFingerprint` shape; `PartitionView` consensus-set and
  disagreement computation against constructed
  `views_by_node` maps.
- **Mock-pool tests** (`tests/mock_pool.rs`): build a pool
  with scripted `erly_otp_harness::mock::MockAdapter`s; drive
  `fan_out` and verify per-target outcome routing across
  every `FleetError` variant. Verify that a peer transitioning
  to `Failed` mid-survey lands in `failures` (not `skipped`)
  while peers that were never `Up` land in `skipped`.
- **Real-OTP integration tests** (`tests/realotp.rs`,
  self-skipping via `epmd_available()` / `erl_available()`
  guards): per the Definition-of-done list above. Owns daemon
  and node lifecycles via RAII guards mirroring
  `erly-erldist-blocking::tests::realotp` and
  `erly-dist-pool-blocking::tests::realotp`.
- **No oracle file.** This crate adds no wire-format
  interpretation; fleet operation is a composition of
  `erly-cluster` session verbs over pool-managed connections.
  Oracle coverage lives in `erly-erldist` (oracle-backed) and
  `erly-cluster` (inline-parsing oracle gap documented in the
  batch-4 audit); the per-verb reply shapes are exercised by
  `erly-cluster`'s tests. The integration test is the live
  differential.
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Same
  trigger as the parallel-fan-out deferred entry above.

## Performance budget

"Don't be embarrassing." Total wall time for an N-peer fan-out
is at most `timeout * healthy_peer_count` at v0.1 (sequential).
Per-peer overhead is dominated by the cluster verb's own work
plus the underlying adapter round trip; the fan-out layer's
own work (per-peer outcome bookkeeping, RPC-state cache
lookups) is microseconds per call.

The sequential shape's trade-off is explicit: for an N-peer
cluster with M-millisecond per-peer round trips, a fan-out call
takes ~N*M milliseconds. Parallel execution would reduce this
to ~max-of-per-peer at the cost of cancellation and
panic-isolation complexity; benchmark-earned per the deferred
entry above.

## Runtime stance

Blocking, sans-runtime, generic over `Adapter`. No async, no
`tokio` / `async-std` / `mio`. No salsa. No logging.
`FleetSession: !Sync` because it borrows the pool mutably and
mutates its per-peer `rpcs` map across calls; concurrent
access from two threads would race the same way concurrent
`Pool::tick` does. A consumer that wants concurrent surveys
wraps the pool itself with `Mutex<Pool<A>>` and rebuilds a
`FleetSession` per access; the typical case (one tool, one
event loop) needs neither.

## Open questions

1. **Parallel fan-out.** Same trigger as `erly-dist-pool-blocking`'s
   identical open question: a benchmark shows fan-out latency
   dominates a measurable workload. The reshape touches every
   verb on the public surface; not free.
2. **Streaming results vs collected.** Trigger: a consumer
   surfaces a need to act on partial results before the
   survey completes (most likely candidate is an
   observability dashboard rendering incrementally).
3. **Aggregation DSL** (sum across nodes, max, percentile).
   Consumers iterate `FleetResult::successes` themselves at
   v0.1. Trigger: a recurring aggregation pattern shows up
   across multiple consumer tools.
4. **`partition_view` peer scope.** v0.1 considers only the
   peers currently in `PeerState::Up`; nodes that are
   registered in the pool but not connected do not
   participate in the consensus-set or disagreement
   computation. A consumer wanting a "missing nodes" axis
   (registered-but-unreachable as a third partition shape)
   surfaces the trigger to revisit.
5. **Per-node caching with TTL.** Every call currently hits
   every peer. A cache-with-TTL helper on `FleetSession`
   would let a dashboard at 1Hz reuse results from a slower
   underlying sweep at 10Hz. Trigger: a consumer surfaces
   the access pattern (most likely candidate is a
   refresh-driven UI). See the matching Deferred entry above
   for engineering reasoning.
6. **Configurable `HealthFingerprint` axes.** v0.1 ships the
   fixed three-field shape (`process_count`, `memory_total`,
   `run_queue`). Production tools sometimes want `port_count`,
   `atom_count`, `binary_memory`, `gc_count`, or per-
   scheduler `scheduler_wall_time` in the same one-pass
   sweep. A `HealthFingerprintConfig` selecting from a typed
   axis enum would address this without growing the default
   surface. Trigger: a consumer asks for an axis the fixed
   shape lacks. Until then the consumer reaches for
   `FleetSession::fan_out` with a custom closure -- the
   richer axes are not blocked, just not memoised as a named
   verb.
7. **Per-query peer-set filter (`fan_out_to`).** Useful for
   targeted debugging ("run this only on these three nodes").
   Expressible today via a closure that skips peers outside
   the set; the helper surface is a convenience method.
   Trigger: a consumer asks for it. See the matching
   Deferred entry above.
8. **Realotp coverage of an actually-healthy multi-peer
   cluster.** The current `partition_view_detects_isolated_peers`
   realotp test exercises three isolated OTP peers behind one
   client: each peer's `erlang:nodes()` lists only the client,
   so consensus collapses to `{client}` and disagreement
   documents the isolated shape symmetrically. Exercising the
   actually-healthy path (peers seeing each other,
   `consensus_set` equal to the full peer set, empty
   disagreement) requires the fixtures to form a mesh -- most
   directly via boot `-eval net_kernel:connect_node/1` to wire
   the peers together at startup. Trigger: same as items above
   on this axis, plus the engineering work to introduce the
   bootstrap-eval helper in `erly-otp-harness`.

## Notes on design choices

**`LocalCaller` in `new`.** The scope doc originally omitted
`LocalCaller` from the `new` signature; it is required because
`FleetSession` constructs per-peer `Rpc` state machines on demand
(caching them in `rpcs`), and `Rpc::new` requires a `LocalCaller`
carrying the local node name and creation. Consumers supply the
same `LocalCaller` they negotiated during handshake, mirroring the
pattern `erly-cluster`'s realotp tests use directly.

Four load-bearing decisions, surfaced because the alternatives
are tempting:

- **Composition crate, not an extension of `erly-cluster`.**
  Keeping cluster sans-io and single-adapter is load-bearing
  for the layer cuts below; the multi-adapter wrapping lives
  here so cluster does not grow a pool dep, and pool does not
  grow a cluster dep. Two layer-6 crates with one layer-7
  joiner is the shape that lets both stay focused.
- **`FleetResult` with three outcome buckets, not two.**
  Distinguishing `successes` / `failures` / `skipped` is
  explicit about distinct causes -- "the peer was not in `Up`
  state at survey start" is a different fact about the
  cluster than "the call ran and failed." A
  two-bucket success-or-error shape would force consumers to
  infer the difference from error variants; three buckets
  surfaces it as data.
- **Per-peer `Rpc` cached in `FleetSession`.** Reusing the
  pending-state machinery across calls to the same peer is
  cheaper than rebuilding an `Rpc` per call (the
  pending-id allocator, the request-tracking map). The
  `FleetSession` is a transient borrow over the pool, so the
  cache is bounded by the session's lifetime; long-lived
  consumers either keep the session around or accept rebuilds
  per query batch.
- **Sequential at v0.1, parallelism earned.** Correctness
  first. Per-target failure isolation is the load-bearing
  property; that is achieved in the sequential shape without
  the cancellation-and-panic-isolation complexity that
  parallel execution brings. Parallel fan-out is benchmark-
  earned future work, not a v0.1 cut. The same posture lives
  one layer down in `erly-dist-pool-blocking::fan_out`.

## Notes on shape

The crate is the erly expression of the OTP
`rpc:multicall/4` / `gen_server:abcast/3` shape, generalised
to "run any per-node typed verb across every peer with
isolation." `multicall` itself bakes in the MFA-call shape
and returns `{ResL, BadNodes}`; `FleetSession::fan_out`
generalises to any closure over `erly_cluster::Session` and
returns the richer three-bucket `FleetResult`. The named
verbs on `FleetSession` are the common cases that earn a
dedicated method; consumers building their own multi-node
queries reach for `fan_out` directly.

Reference: `lib/kernel/src/rpc.erl::multicall/4`,
`lib/stdlib/src/gen_server.erl::abcast/3`,
`lib/kernel/src/erlang.erl::nodes/0`. The
`partition_view` consensus shape borrows from the
`global_group` and `net_kernel` posture without adopting
either's membership semantics; this crate is read-only and
treats the pool's currently-`Up` set as the ground truth.
