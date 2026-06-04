# OtpFixture::start_cluster(n) design

Status: design (implemented; see `erly-otp-harness`). This doc
records the design rationale and open questions at time of
implementation.

## Why

Three consumer crates that are either ready or in active buildout --
`erly-cluster-fanout`, `erly-dist-pool-blocking`, and
`erly-node-blocking` -- each have realotp tests that require a
pre-wired multi-node cluster to be meaningful. The `erly-cluster-fanout`
scope doc explicitly calls out a three-node cluster test; the dist-pool
and node-blocking scope docs reference multi-peer scenarios that are
presently either blocked or exercised only by mock. Without a
multi-node fixture, those tests reduce to single-peer shadows of the
real behaviour they are meant to cover.

The existing deferral in the harness scope doc cites "multi-node
coordination wants a pre-link RPC step the current single-node shape
cannot express; lands when `erly-net-kernel` ships." That reason does
not hold. The pre-link connect step is a single `net_kernel:connect_node/1`
RPC call, and the harness already drives arbitrary RPC calls today (the
`wait_for_applications` and `wait_for_registered_name` helpers both open
dist connections and issue RPCs). More importantly, `connect_node/1` is
explicitly classified as *out of domain* for `erly-net-kernel` (it is a
mutating lifecycle verb, not a read-only query); `erly-net-kernel`
shipping will never unblock this. The harness can drive the connect step
directly via `erly-rpc-blocking`, using the same pattern it already uses
for application readiness checks.

The deferral should be removed. The engineering reason was wrong about
which crate owns the capability; the capability is expressible today.

## Public API

Recommended shape: `OtpClusterSpec` builder with `OtpFixture::start_cluster`.

```rust
// Construct a spec for a uniform N-node cluster (all same cookie,
// short names cluster_N1..cluster_NN, default eval).
let spec = OtpClusterSpec::new(3);

// Or per-node control when tests need distinct eval expressions:
let spec = OtpClusterSpec::from_specs(vec![
    OtpNodeSpec::new("coord").eval("register(coord, self()), timer:sleep(infinity)."),
    OtpNodeSpec::new("worker_a"),
    OtpNodeSpec::new("worker_b"),
]);

// Start: returns None if the toolchain is unavailable or any node fails.
let cluster = match OtpFixture::start_cluster(&spec) {
    Some(c) => c,
    None => return, // skip test
};
// cluster.nodes() is &[OtpFixture]; cluster.nodes()[0] is the connect driver.
let opts = cluster.nodes()[0].connect_options();
```

`OtpClusterSpec::new(n)` is the convenience path; it fills in names
`cluster_N1`, `cluster_N2`, ... and uses `DEFAULT_COOKIE` for all.
`OtpClusterSpec::from_specs` is the per-node path for tests that need
varying evals or distinct cookies (unusual for intra-cluster tests, but
the API should not prevent it). The `cookie` field across all specs MUST
match when `from_specs` is used; `start_cluster` validates this and
returns `None` (or panics in matrix mode) on mismatch.

The return type is `Option<OtpClusterFixture>` rather than
`Option<Vec<OtpFixture>>`. A wrapper type is necessary to carry the
shared `EpmdGuard` (see EPMD topology below) and enforce the drop order
contract. The wrapper exposes `nodes(&self) -> &[OtpFixture]` so call
sites are no more verbose than indexing a `Vec`.

The `OtpClusterFixture::nodes()` slice is ordered: index 0 is the
"connect driver" node (the one that calls `net_kernel:connect_node/1`
on the rest), indices 1..N-1 are the joiners. This ordering is an
implementation detail; callers should treat the slice as unordered for
test logic, but documentation should name the convention so future
readers of the connect driver do not wonder why it is special.

Rationale for `OtpClusterSpec` over bare `start_cluster(n: usize)`:
a plain integer gives no place to attach cluster-wide settings such as
`net_ticktime`, shared cookie override, or OTP version. The builder
matches the existing `OtpNodeSpec` pattern so the API is consistent.
`start_cluster_with_specs` was considered but is less ergonomic than the
builder path -- it moves the construction site away from the spec type.

## EPMD topology

All N nodes share ONE epmd instance.

OTP nodes in a cluster discover each other by name, not by EPMD port;
each node dials the registered dist port via whatever EPMD answers on the
configured port. If each node has its own EPMD, `net_kernel:connect_node/1`
on node A would contact A's EPMD, which has no knowledge of nodes B or C
registered with their separate EPMDs. The connection would fail.

The shared EPMD's lifetime belongs to `OtpClusterFixture`. The fixture
holds one `EpmdGuard` alongside the `Vec<OtpFixture>`. The individual
`OtpFixture`s within the cluster do NOT each own an `EpmdGuard`; they
store only their `OtpNodeGuard` (the `erl` child), the shared epmd port,
their own node name and cookie, and their `peer_node_name`.

This requires a small API change to how `OtpFixture` is constructed
inside `start_cluster`: the `OtpFixture` struct currently owns its
`_epmd: EpmdGuard`. For the cluster path, the epmd guard is owned by
`OtpClusterFixture`, not by the individual fixtures. Two implementation
options:

1. Add a private `OtpFixture::start_without_epmd(spec, epmd_port)` that
   accepts an already-running epmd port, skips the `EpmdGuard::start`
   step, and omits the `_epmd` field. The `_epmd` field becomes
   `Option<EpmdGuard>` (`None` in the cluster path).
2. Wrap `EpmdGuard` in `Arc`, shared between `OtpClusterFixture` and
   each `OtpFixture`.

Option 1 is preferable: `Option<EpmdGuard>` within `OtpFixture` is a
minor shape change, and the cluster case is the only caller of
`start_without_epmd`. Option 2 introduces shared ownership complexity
(`Arc`) on a value whose lifetime is already managed by the cluster
wrapper; the complexity is not earned. Field order in `OtpFixture`
remains load-bearing (node guard first, then epmd option) so that when
`OtpClusterFixture` drops its fixtures they are dropped before the
`EpmdGuard`.

Drop order in `OtpClusterFixture`: nodes first (all `OtpFixture`
items dropped left-to-right), shared EPMD last. Field declaration order
enforces this: `nodes: Vec<OtpFixture>` declared before `_epmd: EpmdGuard`.

## Boot sequence

1. Allocate the shared EPMD port via `free_port()`, holding
   `FIXTURE_START_LOCK` for the duration of all port allocations and
   process spawns (same serialisation the single-node path uses).
2. Spawn one `EpmdGuard` on the shared port. If the spawn fails, return
   `None` immediately.
3. For each spec, allocate a `dist_port` via `free_port()` and spawn an
   `erl` child with `ERL_EPMD_PORT` set to the shared EPMD port. All
   nodes point at the same EPMD. Spawn all N in sequence (still holding
   the lock) to keep port allocation atomic relative to other concurrent
   fixture starts. If any spawn fails, kill all already-started nodes
   and the shared EPMD, then return `None`.
4. Release `FIXTURE_START_LOCK`.
5. Poll the shared EPMD for each node's short name using
   `poll_epmd_for_node(shared_epmd_port, short_name, timeout)`. Wait for
   ALL N nodes to register before proceeding. If any node times out,
   tear down the entire cluster.
6. Wait for `kernel` + `stdlib` to be running on each node via
   `wait_for_applications`, using the per-spec `readiness_timeout`.
   Run these N polls sequentially or concurrently (sequentially is
   simpler; concurrency earns its place only if boot parallelism is
   measured to matter -- start sequential). If any node fails the
   readiness wait, tear down the entire cluster.
7. Drive `net_kernel:connect_node(Node)` from node[0] to each of
   nodes[1..N-1] in sequence. Do this via `erly-rpc-blocking`:
   open a dist connection to node[0] and issue one RPC per peer,
   verifying the boolean return. On any `false` or error, tear down.
8. After step 7, verify the mesh on node[0] by calling
   `erlang:nodes()` and confirming that nodes[1..N-1] all appear.
   OTP auto-gossip propagates node[0]'s connections to the rest of
   the mesh; for N <= 5 (the typical test size) the gossip completes
   within one net tick interval, but the harness should NOT rely on
   timing. Instead, poll `erlang:nodes()` on node[0] with a short
   deadline (the per-spec `readiness_timeout`) until all expected
   peers appear.
9. Assemble and return `OtpClusterFixture` with the shared EPMD guard
   and the N `OtpFixture` nodes.

Note on step 7 -- the initiator pattern: OTP's `net_kernel:connect_node/1`
initiates a TCP connection from node A to node B via the dist handshake.
Once A and B are connected, OTP's distribution layer causes B to be
visible in A's `erlang:nodes()` and vice versa. When A connects to C as
well, A knows B and C; B and C each know A. B and C do not automatically
know each other through A -- OTP does NOT maintain a full mesh by gossip
alone unless `global` is running or the `dist_auto_connect` kernel param
triggers on-demand. For a fully-connected mesh, node[0] must call
`connect_node` for EACH of nodes[1..N-1], not just the first.

If a fully-connected mesh (every node knows every other node) is required
by the test, there are two options:

- Option A (recommended for v1): Have node[0] connect to all others.
  Then loop: for each pair (i, j) where i != 0 and j != 0 and i != j,
  issue `net_kernel:connect_node(NodeJ)` FROM node[i]. This is O(N^2)
  RPCs but N is small in test contexts.
- Option B: Start all nodes with `-eval` that calls `connect_node` on
  the others. Race-prone: nodes must be up before the eval fires, which
  requires a barrier.

For v1, ship Option A with N=2 and N=3 as the validated shapes. The
readiness guarantee (see below) specifies full-mesh for node[0]; whether
the rest of the mesh is fully-connected depends on whether Option A's
second loop is implemented or deferred. See the Phasing section.

## Readiness contract

When `OtpFixture::start_cluster(&spec)` returns `Some(cluster)`:

- All N nodes are booted and registered with the shared EPMD.
- `kernel` and `stdlib` are in the `application_controller` running set
  on every node.
- Node[0] has an active dist connection to each of nodes[1..N-1];
  `erlang:nodes()` on node[0] returns all N-1 peer names.
- For v1 with the full-mesh loop (Option A second pass): every node has
  an active dist connection to every other node. `erlang:nodes()` on any
  node returns the other N-1 names.
- All nodes are visible (published) peers -- `erlang:nodes()` (not
  `erlang:nodes(connected)`) returns them all. See Hidden vs visible.
- The shared EPMD and all N `erl` processes are alive and will be killed
  on `OtpClusterFixture::drop`.

## Failure modes

If any node fails to start (EPMD registration timeout, application
readiness timeout, `erl` spawn error), the harness tears down the entire
cluster: kills all already-started nodes and the shared EPMD. Returns
`None`. In matrix mode (any `otp_version` is set on any spec), panics
instead.

Partial clusters are not returned. A partially-connected mesh is not
useful for the test cases that motivated this feature; returning a
partial cluster would silently produce incorrect assertions (e.g.,
`erlang:nodes()` returning fewer peers than expected).

Drop guard composition: `OtpClusterFixture` owns the full cluster
lifetime. Individual `OtpFixture` nodes are NOT returned as independent
values -- the caller gets `&OtpFixture` references into the cluster via
`cluster.nodes()`. If any node is needed outside the cluster's lifetime,
the caller should extract the data they need (node name, connect options)
before the cluster drops. This is intentionally restrictive: it prevents
a test from holding a node alive past the cluster teardown, which would
leave epmd orphaned.

## Hidden vs visible

Nodes started with `erl -name` are published/visible by default. This is
confirmed in `net_kernel.erl`'s `init/1` handler: the `Hidden` flag is
`false` for `-name` nodes, so `publish_type` is set to `normal`
(`net_kernel.erl` lines 1017-1020). A normal-type node has `DFLAG_PUBLISHED`
set in its dist flags (via `dist_util.erl`'s `publish_flag/3`); as a
result, all cluster nodes appear in `erlang:nodes()` (not only in
`erlang:nodes(connected)`).

This is separate from the harness's own identity when the Rust side
connects to a node. `OtpFixture::local_identity` builds a
`HandshakeIdentity` with `DFlags::default()`, which does NOT set
`DFlag::Published`. The Rust-side connector is therefore a hidden node
from OTP's perspective -- it does not appear in `erlang:nodes()` on the
peer and is not part of the intra-cluster visible mesh. This is correct
and by design (see the `dflags-default-not-published` memory entry and
`docs/by-design.md`). When calling `partition_view` or any verb that
calls `erlang:nodes/0` on a cluster node, the Rust connector will NOT
appear in the result, which is exactly what test assertions should expect.

## Phasing

The scope-and-completeness discipline asks: what is the minimal shape
that is complete and fit for production use within the declared domain?
For a multi-node test harness, the domain is "boot N BEAM nodes that can
talk to each other, so that consumer tests can exercise real distributed
Erlang behaviour."

**v1 scope (ship this):**
- `OtpClusterSpec::new(n)` with `n` in 2..=5 (validated range; panic
  on n < 2 or n > 5; the upper bound prevents accidental resource
  exhaustion in tests, not a fundamental limit).
- `OtpClusterSpec::from_specs(vec)` for per-node control.
- Shared single-EPMD topology.
- Boot sequence steps 1-9 above, with node[0] connecting to all peers
  (Option A first pass: node[0] -> nodes[1..N-1]).
- Readiness: every node knows node[0]; node[0] knows all others. This
  is a "hub-and-spoke" topology from EPMD's perspective.
- For a fully-connected mesh (every pair connected), add Option A's
  second pass (per-pair connect_node from non-zero nodes). This is a
  small additional loop and should land in v1 since the consumer tests
  (`erly-cluster-fanout`'s three-node test, `partition_view` assertions)
  require that `erlang:nodes()` on ANY node returns the other N-1 names,
  not just node[0]'s view. Deferring the full-mesh pass would make the
  readiness contract weaker than what the first named consumer needs.

**Follow-on enhancements (honest deferrals once v1 ships):**
- `n > 5` -- engineering reason: untested resource behaviour under
  parallel CI load; upper bound lifts when we have a data point.
- Heterogeneous OTP versions per node -- engineering reason: requires
  per-node version resolution and has no current consumer.
- `OtpClusterSpec::with_net_ticktime(secs)` cluster-wide override --
  currently per-spec is the path; a cluster-wide convenience is sugar.

The v1 shape passes the tool-builder test: a tool builder writing a
cluster introspection test that needs three BEAM nodes pre-connected
would expect the harness to provide exactly this. The existing deferral
claimed a dependency on `erly-net-kernel`; that dependency does not
exist. There is no remaining engineering blocker for v1.

## Open questions

1. **Full-mesh second pass in v1?** The analysis above argues for
   including it. The counter-argument is that node[0]'s view alone is
   sufficient for the `erly-cluster-fanout` pool tests (the pool
   connects independently to each peer; it doesn't rely on the BEAM-side
   mesh for its own routing). If the pool test is the only v1 consumer,
   hub-and-spoke may be enough. PM to confirm whether `partition_view`
   tests require the full-mesh second pass or can set up the expected
   topology differently.

2. **`OtpFixture` internal changes.** Making `_epmd` an `Option<EpmdGuard>`
   changes the struct layout. The single-node path still sets it to
   `Some`. This is a clean change but should be done in the same commit
   as the cluster implementation, not in a preparatory commit, to keep
   the API surface always-consistent.

3. **RPC identity for the connect-driver calls.** The harness must pick
   a short name for the Rust-side connector used in steps 7-8. A fixed
   name like `harness_cluster_ctrl` is fine (same pattern as
   `harness_appwait` and `harness_regwait`). Confirm no short-name
   collision risk with user-supplied `OtpNodeSpec` names.

4. **Timeout budget for the connect loop.** Steps 7-8 each run N-1
   connect calls. The per-spec `readiness_timeout` (default 5s) is the
   budget for each step. Is 5s per connect sufficient under CI load?
   The `wait_for_applications` pattern (50ms poll cadence, reconnect on
   connection error) should be sufficient. Flag for CI observation.

## Consumer-test prototypes

- `erly-cluster-fanout`: `fleet_process_count_three_node_cluster` -- spin
  up a three-node `OtpClusterFixture`, build a `DistPool` connected to
  all three, assert `fan_out(process_count)` returns a `FleetResult` with
  exactly three successes whose values are all positive integers.

- `erly-dist-pool-blocking`: `pool_reconnects_after_one_peer_restart` --
  start a two-node cluster, open a pool over both peers, kill the second
  `OtpFixture` node manually, verify the pool surfaces the peer as `Down`
  and re-connects once a replacement peer registers on the shared EPMD.

- `erly-node-blocking`: `node_receives_message_from_cluster_peer` -- start
  a two-node cluster, open a `Node` connected to node[0], have node[1]
  send a message to the `Node`'s registered pid via `rpc:cast`, assert
  the message arrives in the `Node`'s mailbox.

## Implementation sketch

```rust
/// Cluster-wide boot specification.
pub struct OtpClusterSpec {
    /// Per-node specs. All must share the same cookie.
    specs: Vec<OtpNodeSpec>,
}

impl OtpClusterSpec {
    /// Uniform N-node cluster: names cluster_N1..cluster_NN,
    /// DEFAULT_COOKIE, DEFAULT_EVAL, DEFAULT_READINESS_TIMEOUT.
    pub fn new(n: usize) -> Self { ... }

    /// Per-node control. All specs must share the same cookie;
    /// start_cluster returns None (or panics in matrix mode) on mismatch.
    pub fn from_specs(specs: Vec<OtpNodeSpec>) -> Self { ... }

    /// Cluster-wide readiness timeout override (applies to all nodes).
    pub fn readiness_timeout(mut self, d: Duration) -> Self { ... }

    /// Cluster-wide net_ticktime override (applies to all nodes).
    pub fn net_ticktime(mut self, secs: u32) -> Self { ... }
}

/// A fully-booted cluster. Drop kills all nodes then the shared EPMD.
pub struct OtpClusterFixture {
    nodes: Vec<OtpFixture>,  // dropped first (field order is load-bearing)
    _epmd: EpmdGuard,        // dropped last
}

impl OtpClusterFixture {
    /// Ordered slice of the booted nodes. Index 0 was the connect driver.
    pub fn nodes(&self) -> &[OtpFixture] { &self.nodes }
}

impl OtpFixture {
    /// Boot an N-node cluster on a shared EPMD, pre-connect via
    /// net_kernel:connect_node/1, and verify the full mesh.
    pub fn start_cluster(spec: &OtpClusterSpec) -> Option<OtpClusterFixture> {
        // 1. validate spec (n in 2..=5, cookie uniformity)
        // 2. allocate shared epmd_port + N dist_ports under FIXTURE_START_LOCK
        // 3. spawn EpmdGuard on shared port
        // 4. spawn N erl children (each with ERL_EPMD_PORT=shared); collect
        //    into Vec<OtpFixture> via start_without_epmd(spec, epmd_port)
        // 5. poll_epmd_for_node for each node name
        // 6. wait_for_applications("kernel", "stdlib") for each node
        // 7. connect_all_via_rpc(&nodes, cookie, timeout)
        // 8. verify_mesh_on_all_nodes(&nodes, cookie, timeout)
        // 9. return Some(OtpClusterFixture { nodes, _epmd })
    }
}

// Internal helper: drives net_kernel:connect_node/1 from nodes[0]
// to each of nodes[1..] then cross-connects non-zero pairs for full mesh.
fn connect_all_via_rpc(
    nodes: &[OtpFixture],
    cookie: &str,
    timeout: Duration,
) -> bool { ... }

// Internal helper: polls erlang:nodes() on each node until all peers
// appear, or the deadline elapses.
fn verify_mesh_on_all_nodes(
    nodes: &[OtpFixture],
    cookie: &str,
    timeout: Duration,
) -> bool { ... }
```

The `OtpFixture::_epmd` field changes from `EpmdGuard` to
`Option<EpmdGuard>`. The single-node `start` path sets it to `Some`;
the cluster path's per-node construction sets it to `None`. The cluster-
level `OtpClusterFixture` holds the one real `EpmdGuard`.
