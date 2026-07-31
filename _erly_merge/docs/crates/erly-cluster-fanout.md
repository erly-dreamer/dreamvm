# erly-cluster-fanout

Status: ready
Release: v0.1
Layer: 7 (depends on `erly-cluster` and `erly-dist-pool-blocking`,
both at layer 6)
Dependencies: `erly-symbols`, `erly-etf`, `erly-erldist`,
`erly-cluster`, `erly-dist-pool-blocking`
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
want the same shape: one logical operation, every `PeerState::Up`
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
parallel execution via the ADR 0030 thread-per-peer pool.
Each `FleetSession` borrows a mutable reference to an
`erly_dist_pool_blocking::Pool` and fans out closures to each
peer's dedicated worker thread. Per-peer `Rpc` state is owned
by the worker thread; the session holds no per-peer cache.

## Scope

A `FleetSession<'a, A>` value borrowing a mutable `Pool<A>`, a
single fan-out primitive that runs a per-node closure with
per-target failure isolation, a typed set of fleet-wide
introspection verbs built on top of the primitive, a small
cluster-shape diagnostic suite (partition detection, health
fingerprints), and three result / error types.

### Public surface

Everything the surface below spells is nameable from this crate's root:

```rust
pub use erly_dist_pool_blocking::{Pool, SkipReason};
pub use erly_erldist::{Adapter, NodeDownReason};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};
pub use erly_cluster::{ClusterError, ReplyParseError};
// plus the typed reply shapes from erly_cluster::{app, ets, process, system}
```

`Pool` and `Adapter` are the load-bearing pair: `FleetSession<'a, A>`
borrows a `Pool<A>` and bounds `A: Adapter`, so nobody can write the
session type down, store it in a struct, or wrap it in a helper without
spelling both.

```text
pub struct FleetSession<'a, A: erly_erldist::Adapter + Send + 'static> {
    pool: &'a mut erly_dist_pool_blocking::Pool<A>,
}

impl<'a, A: erly_erldist::Adapter + Send + 'static> FleetSession<'a, A> {
    pub fn new(pool: &'a mut erly_dist_pool_blocking::Pool<A>) -> Self;

    // -- Per-node fan-out primitive --

    pub fn fan_out<F, R>(&mut self, op: F) -> FleetResult<R>
    where
        F: Fn(&mut erly_cluster::Session<'_, A>)
            -> Result<R, erly_cluster::SessionError<A::Error>>
            + Send + Sync + Clone + 'static,
        R: Send + 'static;

    // -- Typed cluster-wide queries built on fan_out --

    pub fn process_count(&mut self, timeout: Duration) -> FleetResult<u64>;
    pub fn nodes_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>>;
    pub fn nodes_connected_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>>;
    pub fn registered_locally(&mut self, timeout: Duration)
        -> FleetResult<Vec<erly_cluster::process::RegisteredEntry>>;
    pub fn whereis_locally(&mut self, name: Atom, timeout: Duration)
        -> FleetResult<Option<erly_cluster::process::WhereisTarget>>;
    pub fn applications(&mut self, timeout: Duration)
        -> FleetResult<Vec<erly_cluster::app::ApplicationEntry>>;
    pub fn system_info(
        &mut self,
        key: erly_cluster::system::SystemInfoKey,
        timeout: Duration,
    ) -> FleetResult<erly_cluster::system::SystemInfoValue>;
    pub fn memory(&mut self, timeout: Duration)
        -> FleetResult<erly_cluster::system::MemorySnapshot>;
    pub fn ets_tables(&mut self, timeout: Duration)
        -> FleetResult<Vec<erly_cluster::ets::EtsTableId>>;

    // -- Aggregation helpers built on fan_out --

    pub fn whereis_anywhere(&mut self, name: Atom, timeout: Duration)
        -> Result<Option<(NodeName, erly_cluster::process::WhereisTarget)>, FleetError>;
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
    // Each skipped peer carries the SkipReason the pool reported
    // (Connecting / Reconnecting / Failed / Removed), re-exported
    // from erly-dist-pool-blocking.
    pub skipped: Vec<(NodeName, SkipReason)>,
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
    NodeDown { reason: Option<erly_erldist::NodeDownReason> },
    // Pool-level churn: the peer left the pool before dispatch.
    // Distinct from NodeDown (a dist-layer mid-call disconnect).
    PeerGone { node: NodeName },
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
    // Peers that were Up but failed to answer the nodes(connected)
    // query; surfaced separately so a caller can tell "did not
    // answer" from "answered with a divergent view". Empty when the
    // view is built via PartitionView::compute from constructed input.
    pub unreachable: Vec<(NodeName, FleetError)>,
    // Peers not in Up state at survey start (never dispatched to),
    // each with its SkipReason. Empty for the compute() path.
    pub skipped: Vec<(NodeName, SkipReason)>,
}

impl PartitionView {
    /// Compute a `PartitionView` from a raw `views_by_node` map.
    /// Typically the map is gathered by `FleetSession::partition_view`,
    /// but any source of per-observer membership views is valid
    /// (cached telemetry, constructed-input diagnostics, a tool
    /// composing the consensus computation without a live cluster).
    /// Leaves `unreachable` / `skipped` empty.
    pub fn compute(views_by_node: HashMap<NodeName, Vec<NodeName>>) -> Self;

    /// Compute a `PartitionView` from the answering peers' views plus
    /// the peers that failed to answer (`unreachable`) and were not
    /// dispatched to (`skipped`). Used by `FleetSession::partition_view`
    /// so non-answering peers are surfaced, not folded into consensus.
    pub fn compute_with_outcomes(
        views_by_node: HashMap<NodeName, Vec<NodeName>>,
        unreachable: Vec<(NodeName, FleetError)>,
        skipped: Vec<(NodeName, SkipReason)>,
    ) -> Self;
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
2. **Parallel execution.** `fan_out` dispatches each peer's
   closure to its dedicated worker thread; results are collected
   as they complete. Total wall time is bounded by the slowest
   peer's closure plus a small dispatch overhead, not by the sum
   of per-peer times. Per-peer failure isolation: a slow or
   failing peer does not block others.
3. **Skipped vs failed.** Peers not in `PeerState::Up` at the
   moment fan-out starts are reported as `skipped`, each paired
   with the `SkipReason` the pool reported (`Connecting` /
   `Reconnecting` / `Failed` / `Removed`) so a caller can tell
   a peer still dialing in from one that has given up. Peers
   that fail mid-call (timeout, adapter error, decode failure,
   `SessionError::NodeDown` mid-survey) are reported as
   `failures`. A peer that left the pool between the start-of-
   call snapshot and dispatch surfaces as `FleetError::PeerGone`
   -- pool-level churn, distinct from a dist-layer `NodeDown`.
   Distinct outcomes for distinct causes.

   **Topology-change-mid-survey posture.** `fan_out` snapshots
   the pool's `PeerState::Up` set once at the start of the
   survey; peers that leave `Up` after the snapshot but before
   their turn lands in `failures` (the per-peer call will fail
   with an adapter error or `NodeDown`). Peers that join `Up`
   after the snapshot are *not* included in the survey -- they
   land in neither `skipped` nor `failures`, which is the
   correct outcome for "the snapshot is the survey unit." A
   caller that wants to capture late-joiners runs a second
   `fan_out` once the first completes; the snapshot semantics
   keep each survey a clean unit of work.
4. **Per-peer Rpc state owned by the worker thread.** Per-peer
   `Rpc` state is owned by the pool's per-peer worker thread
   (ADR 0030 thread-per-peer model). A peer that reconnects after
   a Down event gets a fresh `Rpc` on its worker; stale state
   from the dead connection is dropped automatically. The fleet
   session holds no per-peer cache.

### `fan_out`

The primitive every other verb uses. Dispatches the closure to
every currently-`Up` peer's worker thread. Each worker thread
builds a transient `erly_cluster::Session` around its owned
`Rpc` and adapter, then invokes the closure with that session.
Per-peer RPC deadlines are enforced inside the closure via the
`erly_cluster::Session` verbs (e.g.
`Session::system_info_one(key, timeout)`). The pool-level
safety ceiling is internal (`POOL_FAN_OUT_CEILING`, 600s) and
does not need to be threaded through the fleet-session API. The
closure gets the full `erly-cluster` typed-verb surface; the
crate adds the multi-peer dispatch and per-target outcome
buckets.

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
callers can distinguish retryable failures (`Timeout`,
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
`StatisticsKey`, `StatisticsValue`, `RegisteredEntry`, or
`EtsTableId`.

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
  a locally-registered name, returns the first match in the
  pool's lexicographic `NodeName` dispatch order.
  A positive reply wins even if another dispatched peer failed:
  one confirmed location is enough to answer the lookup. If no
  peer reports the name, `Ok(None)` means every dispatched peer
  answered `undefined`; any failure instead returns the
  `FleetError` from the lexicographically first failed peer.
  `NoPeers` remains reserved for the case where no peer was
  dispatched, including an all-skipped pool.
  Equivalent to "where is `my_named_process` actually living"
  across a cluster where the name is locally registered (the
  `global` module's territory is a different crate).
- **`cluster_topology`** -- snapshots every node's
  `nodes(connected)` view. Useful as a building block for
  partition diagnostics; callers usually go straight to
  `partition_view` instead.
- **`health_fingerprints`** -- gathers `process_count + memory.total
  + run_queue` from every node in one pass. A building block
  for general cluster-health awareness: small enough to log
  per-tick during an event-loop driver, big enough to spot a
  sick peer at a glance. The default four axes (the three
  counters plus the captured-at timestamp) give every caller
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
  per-peer closure that calls the cluster verbs the caller
  wants; the named verb is for the curated common case.
  A malformed counter retains its decoded ETF shape in
  `FleetError::BadReply`; an otherwise valid memory snapshot that
  omits `total` reports `ReplyParseError::MissingField`.
- **`partition_view`** -- compares every node's
  `nodes(connected)` view to detect splits. Returns a
  `PartitionView` describing the consensus set (intersection of
  all views) and the disagreement pairs `(node, observer)` where
  `observer` does not see `node`. The consensus is computed over the peers that
  *answered*; peers that were `Up` but failed to answer the
  `nodes(connected)` query are surfaced in
  `PartitionView::unreachable`, and peers not in `Up` state are
  surfaced in `PartitionView::skipped`. Neither is folded into
  the consensus -- a caller can tell "node did not answer"
  from "node sees a different cluster" instead of reading a
  falsely-confident consensus over a partial subset.
  `FleetError::NoPeers` is returned only when no peer was in
  `Up` state at survey start (nothing was dispatched); nodes
  that are named in the pool but not connected do not
  participate in the consensus (see Open question 4). The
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
  snapshot-based instead, polling every peer's `nodes(connected)` on
  demand. Services or tools that want event-driven detection
  subscribe to `erly-dist-pool-blocking`'s `PoolEvent` stream and
  synthesise membership transitions from the
  `PeerUp` / `PeerDown` flow; `partition_view` is the
  point-in-time consensus computation layered on top.

  **Hidden-node inclusion.** `partition_view` delegates to
  `nodes_connected_view`, which calls `erlang:nodes(connected)`
  on each peer. This includes hidden nodes (observer instances,
  deployment tools, and other out-of-band callers) in the
  per-peer membership view. This is the correct posture for
  partition diagnostics: a split that isolates a hidden
  monitoring node is a real split worth surfacing. Callers
  who need the strictly-visible view can call
  `nodes_view` and compute `PartitionView::compute` directly.

  **Comparison to libcluster / Nervous.** Cluster-membership
  systems tend to use one of three approaches: ETS-table-
  backed gossip (libcluster's strategy modules), consensus-
  set computation against `nodes(connected)` (Nervous, observer's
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

- **Cluster-wide mutation.** This crate composes pool dispatch
  with `erly-cluster`'s read-side verbs. Fleet-wide mutation
  (`application:stop/1`, `code:purge/1`, `erlang:exit/2`) would
  compose the same pool dispatch with `erly-cluster-mutate`'s
  verbs, but the `fan_out` primitive hands the closure an
  `erly_cluster::Session` (read-side), not the raw
  `(adapter, rpc)` needed to build a `MutateSession`. A mutation
  fan-out needs its own primitive design; that belongs in a
  focused follow-on, not bolted onto the read-side surface.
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
- **Logging.** Outcomes are typed values; the caller decides
  whether to log them, count them, or surface them in a UI.

### Deferred (with engineering reason)

- **Streaming results.** Tool-builder test: a long-running
  dashboard might want to act on partial results (render the
  first 5 nodes' answers while the 6th is still in flight)
  rather than wait for `FleetResult` to collect all outcomes.
  Engineering reason: streaming requires an iterator or
  `Stream`-shaped abstraction that does not fit the
  collect-all `FleetResult` shape; designing the
  yield-on-completion shape without entangling the caller's
  threading or runtime is non-trivial.
- **Per-query peer filter (`fan_out_to`).** Tool-builder test:
  a targeted debugging session wants to run a query against
  three specific nodes, not the whole fleet. The `fan_out`
  closure returns `Result<R, SessionError>`; there is no
  skip path from inside the closure, so per-query filtering is
  genuinely not available today (a closure that returns `Err`
  for excluded peers lands them in `failures`, not `skipped`).
  In-domain with no engineering blocker: the pool already knows
  which peers are `Up`, and a `fan_out_to(peers, op, timeout)`
  variant filters the snapshot before dispatch. Known gap to
  close; the cluster verbs would grow `_to` variants
  symmetrically once the primitive lands.
- **Aggregation helpers (`FleetResult::sum`, `max`,
  `aggregate_with`).** Speculative ergonomics, not a domain
  gap: a dashboard computing "total process count across the
  fleet" or "max memory of any node" iterates
  `FleetResult::successes` manually today (one line for each
  common pattern). Encoding the helper set requires picking
  which combinators land first (sum, max, min, fold, average?)
  and which numeric type they return; the `FleetResult` value
  already exposes `successes: Vec<(NodeName, T)>` so caller
  code is not blocked.
- **TTL-cache on `FleetSession`.** Speculative ergonomics: a
  refresh-driven UI at 1Hz might pull health fingerprints from
  a 10-second-stale background sweep rather than re-survey on
  every refresh. Engineering reason: the cache-invalidation
  story across reconnects, partition events, and per-peer
  state changes is non-trivial; getting it wrong means stale
  data outliving its peer. v0.1 leaves caching to the caller
  (a 10-line wrapper that holds the last `FleetResult` plus an
  `Instant` is straightforward to build externally).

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
  typed so callers can pattern-match retryable vs fatal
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
    `partition_view_detects_isolated_peers` starts isolated OTP
    peers and verifies the resulting empty consensus plus
    disagreement shape. The low-level split-brain disagreement
    scenarios are also exercised by
    `tests/unit.rs::partition_view_split_brain` and
    `partition_view_asymmetric_split`, which construct
    `views_by_node` directly. A mid-test traffic block is out of
    v0.1 scope (engineering reason: simulating OTP-side traffic
    filtering requires either iptables or a custom `net_kernel`
    shim and is not load-bearing for the public surface).
  - `health_fingerprints` returns a shape per node with all
    three fields populated.
- Mock-pool unit tests at
  `crates/erly-cluster-fanout/tests/unit.rs` exercise
  `fan_out` outcome routing against scripted `MockAdapter`s
  without real I/O.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-etf`, `erly-erldist`,
  `erly-cluster`, `erly-dist-pool-blocking`). All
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

Same-access caveat applies: a caller attacking themselves
(passing a hostile closure to the pool, registering hostile
peers) is out of scope.

## Test strategy

- **Unit tests** (`tests/unit.rs`): `FleetResult` bookkeeping
  invariants; `FleetError` variant construction;
  `HealthFingerprint` shape; `PartitionView` consensus-set and
  disagreement computation against constructed `views_by_node`
  maps. Property tests cover the bucket-completeness invariant
  and self-normalised `PartitionView` membership invariants.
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
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Trigger:
  a benchmark shows fan-out latency dominates a measurable
  workload.

## Performance budget

"Don't be embarrassing." Total wall time for an N-peer fan-out
is bounded by the slowest peer's round trip (parallel dispatch
via ADR 0030 thread-per-peer pool). Per-peer overhead is
dominated by the cluster verb's own work plus the underlying
adapter round trip; the fan-out layer's own work (per-peer
outcome bookkeeping, worker-thread dispatch) is microseconds
per call.

## Runtime stance

Blocking, sans-runtime, generic over `Adapter`. No async, no
`tokio` / `async-std` / `mio`. No salsa. No logging.
`FleetSession: !Sync` because it borrows the pool mutably;
concurrent access from two threads would race. A caller that
wants concurrent surveys wraps the pool itself with
`Mutex<Pool<A>>` and rebuilds a `FleetSession` per access; the
typical case (one tool, one event loop) needs neither.

## Open questions

1. **Streaming results vs collected.** Trigger: a caller
   surfaces a need to act on partial results before the
   survey completes (most likely candidate is an
   observability dashboard rendering incrementally).
2. **Aggregation DSL** (sum across nodes, max, percentile).
   Callers iterate `FleetResult::successes` themselves at
   v0.1. Trigger: a recurring aggregation pattern shows up
   across multiple caller tools.
3. **`partition_view` peer scope.** v0.1 considers only the
   peers currently in `PeerState::Up`; nodes that are
   registered in the pool but not connected do not
   participate in the consensus-set or disagreement
   computation. A caller wanting a "missing nodes" axis
   (registered-but-unreachable as a third partition shape)
   surfaces the trigger to revisit.
4. **Per-node caching with TTL.** Every call currently hits
   every peer. A cache-with-TTL helper on `FleetSession`
   would let a dashboard at 1Hz reuse results from a slower
   underlying sweep at 10Hz. Trigger: a caller surfaces
   the access pattern (most likely candidate is a
   refresh-driven UI). See the matching Deferred entry above
   for engineering reasoning.
5. **Configurable `HealthFingerprint` axes.** v0.1 ships the
   fixed three-field shape (`process_count`, `memory_total`,
   `run_queue`). Production tools sometimes want `port_count`,
   `atom_count`, `binary_memory`, `gc_count`, or per-
   scheduler `scheduler_wall_time` in the same one-pass
   sweep. A `HealthFingerprintConfig` selecting from a typed
   axis enum would address this without growing the default
   surface. Trigger: a caller asks for an axis the fixed
   shape lacks. Until then the caller reaches for
   `FleetSession::fan_out` with a custom closure -- the
   richer axes are not blocked, just not memoised as a named
   verb.
6. **Per-query peer-set filter (`fan_out_to`).** Useful for
   targeted debugging ("run this only on these three nodes").
   Not expressible today: the `fan_out` closure has no skip
   path (it returns `Result<R, SessionError>`, both arms land
   in result buckets). See the matching Deferred entry above.
7. **Realotp coverage of an actually-healthy multi-peer
   cluster.** The current `partition_view_detects_isolated_peers`
   realotp test exercises three isolated OTP peers behind one
   client: each peer's `erlang:nodes(connected)` lists only the client,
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

Three load-bearing decisions, surfaced because the alternatives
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
  two-bucket success-or-error shape would force callers to
  infer the difference from error variants; three buckets
  surfaces it as data.
- **Per-peer Rpc owned by the pool's worker thread.**
  The ADR 0030 thread-per-peer model means each peer's `Rpc`
  lives on its dedicated worker thread, not in
  `FleetSession`. A reconnect resets the Rpc automatically
  without any session-level bookkeeping; `FleetSession` no
  longer carries any per-peer state.

## Notes on shape

The crate is the erly expression of the OTP
`rpc:multicall/4` / `gen_server:abcast/3` shape, generalised
to "run any per-node typed verb across every peer with
isolation." `multicall` itself bakes in the MFA-call shape
and returns `{ResL, BadNodes}`; `FleetSession::fan_out`
generalises to any closure over `erly_cluster::Session` and
returns the richer three-bucket `FleetResult`. The named
verbs on `FleetSession` are the common cases that earn a
dedicated method; callers building their own multi-node
queries reach for `fan_out` directly.

Reference: `lib/kernel/src/rpc.erl::multicall/4`,
`lib/stdlib/src/gen_server.erl::abcast/3`,
`lib/kernel/src/erlang.erl::nodes/0`. The
`partition_view` consensus shape borrows from the
`global_group` and `net_kernel` posture without adopting
either's membership semantics; this crate does not manage
cluster membership and treats the pool's currently-`Up` set
as the ground truth.
