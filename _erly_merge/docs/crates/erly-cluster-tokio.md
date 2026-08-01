# `erly-cluster-tokio`

Status: ready
Release: v0.1
Layer: 7 (depends on `erly-cluster`, `erly-erldist-tokio`,
`erly-erldist`, `erly-rpc`, `erly-etf`, `erly-symbols`,
`erly-net-kernel`, `erly-global`, plus the codec siblings
already depended on by `erly-cluster`)
Peer-OTP: inherits from `erly-cluster`

Async tokio client for BEAM-cluster introspection. The async counterpart of
`erly-cluster-blocking`. Drives the same `erly-cluster` codec
(process, app, code, ets, system, net_kernel, global) over an `AsyncAdapter`.

## What this crate is

The tokio client half of the ADR-0029 capability triplet for the
BEAM-cluster introspection toolkit. Pairs with `erly-cluster` (the sans-io
aggregator at layer 6) and mirrors `erly-cluster-blocking`.

Unlike most `-tokio` crates, `ClusterTokioClient` does NOT wrap
`erly-rpc-tokio::AsyncClient`. The cluster codec returns
`(PendingId, DistMessage, ReplyParser<T>)` triples; `AsyncClient` expects
`RpcEnvelope`. Rolling a dedicated async drive loop (with the adapter + Rpc
behind a `tokio::sync::Mutex`) preserves the cluster codec's per-verb reply
parsers and mirrors the identical rationale in `erly-cluster-blocking`.

## Scope

### Public surface

```text
/// Default per-call timeout: 5s (matches the blocking sibling).
pub const DEFAULT_TIMEOUT: Duration;

pub struct ClusterTokioClient<A: AsyncAdapter + Send + 'static
                               = erly_erldist_tokio::DistConnection>
{
    /* private: Mutex<Inner<A>>, peer_info, timeout_ns */
}

impl ClusterTokioClient<erly_erldist_tokio::DistConnection> {
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, ClusterTokioClientError>;

    /// Flush write buffer + TCP half-close before drop.
    pub async fn close_graceful(self);
}

impl<A: AsyncAdapter + Send + 'static> ClusterTokioClient<A>
where A::Error: std::error::Error + Send + Sync + 'static
{
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;
    pub fn peer(&self) -> &PeerInfo;

    /// Drain outbound queue and drop the adapter.
    pub async fn close(self);

    /// Override the default per-call timeout. Initial default: 5s.
    pub fn set_timeout(&mut self, timeout: Duration);

    /// Zero-side-effect liveness probe (`erlang:node/0`).
    pub async fn probe(&self) -> Result<Atom, ClusterTokioClientError>;

    // process verbs
    pub async fn process_list(&self)
        -> Result<Vec<Pid>, ClusterTokioClientError>;
    pub async fn process_info(&self, pid: Pid, keys: ProcessInfoKeys)
        -> Result<Option<ProcessInfo>, ClusterTokioClientError>;
    pub async fn registered(&self)
        -> Result<Vec<RegisteredEntry>, ClusterTokioClientError>;
    pub async fn whereis(&self, name: Atom)
        -> Result<Option<WhereisTarget>, ClusterTokioClientError>;
    pub async fn is_alive(&self, pid: Pid)
        -> Result<bool, ClusterTokioClientError>;

    // app verbs
    pub async fn which_applications(&self)
        -> Result<Vec<ApplicationEntry>, ClusterTokioClientError>;
    pub async fn loaded_applications(&self)
        -> Result<Vec<ApplicationEntry>, ClusterTokioClientError>;
    pub async fn supervision_tree(&self, root: SupervisorRef)
        -> Result<SupervisionTree, ClusterTokioClientError>;
    pub async fn application_master(&self, app_name: Atom)
        -> Result<Option<Pid>, ClusterTokioClientError>;
    pub async fn application_master_child(&self, master: Pid)
        -> Result<Option<Pid>, ClusterTokioClientError>;
    pub async fn count_children(&self, root: SupervisorRef)
        -> Result<ChildCounts, ClusterTokioClientError>;

    // code verbs
    pub async fn code_all_loaded(&self)
        -> Result<Vec<ModuleEntry>, ClusterTokioClientError>;
    pub async fn code_module_status_all(&self)
        -> Result<Vec<(Atom, ModuleStatus)>, ClusterTokioClientError>;
    pub async fn code_which(&self, module: Atom)
        -> Result<Option<ModuleSource>, ClusterTokioClientError>;

    // ets verbs
    pub async fn ets_all(&self)
        -> Result<Vec<EtsTableId>, ClusterTokioClientError>;
    pub async fn ets_info(&self, table: EtsTableId, keys: EtsInfoKeys)
        -> Result<Option<EtsInfo>, ClusterTokioClientError>;
    pub async fn ets_fixed(&self, table: EtsTableId)
        -> Result<Option<bool>, ClusterTokioClientError>;
    pub async fn ets_fixation(&self, table: EtsTableId)
        -> Result<Option<EtsFixation>, ClusterTokioClientError>;
    pub async fn ets_first_keys(&self, table: EtsTableId, max: usize)
        -> Result<Vec<Term>, ClusterTokioClientError>;  // erly_etf::Term keys

    // system verbs
    pub async fn system_info_one(&self, key: SystemInfoKey)
        -> Result<SystemInfoValue, ClusterTokioClientError>;
    pub async fn memory(&self)
        -> Result<MemorySnapshot, ClusterTokioClientError>;
    pub async fn statistics(&self, key: StatisticsKey)
        -> Result<StatisticsValue, ClusterTokioClientError>;
    pub async fn schedulers_online(&self)
        -> Result<u32, ClusterTokioClientError>;
    pub async fn nodes(&self)
        -> Result<Vec<NodeName>, ClusterTokioClientError>;  // erly_symbols::NodeName
    pub async fn nodes_filtered(&self, filter: NodeFilter)
        -> Result<Vec<NodeName>, ClusterTokioClientError>;  // erly_symbols::NodeName
    pub async fn nodes_connected(&self)
        -> Result<Vec<NodeName>, ClusterTokioClientError>;  // erly_symbols::NodeName
    pub async fn system_flag(&self, flag: SystemFlag)
        -> Result<SystemFlagPrevious, ClusterTokioClientError>;

    // net_kernel delegates
    pub async fn net_kernel_state(&self)
        -> Result<DistState, ClusterTokioClientError>;
    pub async fn peer_node_name(&self)
        -> Result<NodenameOutcome, ClusterTokioClientError>;  // erly_net_kernel::NodenameOutcome
    pub async fn net_ticktime(&self)
        -> Result<NetTicktime, ClusterTokioClientError>;

    // global delegates
    pub async fn globally_registered_names(&self)
        -> Result<Vec<Term>, ClusterTokioClientError>;
    pub async fn whereis_globally(&self, name: Term)
        -> Result<Option<Pid>, ClusterTokioClientError>;
}
```

Infrastructure methods: `connect`, `with_adapter`, `peer`, `close`,
`close_graceful`, `set_timeout`, `probe` (7). Verb methods: 32, spanning
process (5) / app (6) / code (3) / ets (5) / system (8) / net_kernel (3) /
global (2) domains.

The crate re-exports the canonical identity type `erly_symbols::NodeName`
under the unqualified name `NodeName` (returned by `nodes` /
`nodes_filtered`). The OTP sentinel enum `erly_net_kernel::NodenameOutcome`
(`Named(Atom) | Ignored`, returned by `peer_node_name`) is re-exported
under its own name -- distinct from `NodeName`, so there is no collision.
`Term` is re-exported from `erly-etf` so callers of
`globally_registered_names` and `whereis_globally` need no direct dep on
`erly-etf`.

### Error type

```text
pub enum ClusterTokioClientError {
    Connect(DistTokioError),
    Cluster {
        call: &'static str,
        source: SessionError<DistTokioError>,
    },
    Adapter {
        call: &'static str,
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: Option<NodeDownReason> },
    ZeroCreation(erly_rpc::ZeroCreation),
}

/// Public mapping helper (used by integration tests to verify the mapping
/// invariants directly).
pub fn map_session_error<E>(err: SessionError<E>, call: &'static str)
    -> ClusterTokioClientError
where E: std::error::Error + Send + Sync + 'static;
```

`SessionError::Timeout` -> `RpcTimeout { call }`;
`SessionError::NodeDown` -> `NodeDown { call, reason }`;
`SessionError::Adapter(e)` -> `Adapter { call, source: Box::new(e) }`
(type-erased so the generic `ClusterTokioClient<A>` works with
non-`DistTokioError` adapters while retaining the originating verb);
`Cluster / BadReply / BadRpc` ->
`Cluster { call, source: SessionError::... }`.
`NodeDown.reason` carries the OTP-`nodedown_reason`-faithful coarse cause
from `DistEvent::Closed` per ADR 0026, or `None` if no `Closed` was observed
in the same poll batch.
`ZeroCreation` fires in `connect` before any network attempt.

### Re-exports

All typed reply shapes from `erly-cluster`, `erly-net-kernel`, and
`erly-erldist` are re-exported so callers need a single dep:

- `erly_cluster::process::{BinaryRef, DictionaryEntry, GarbageCollection,
  Item as ProcessInfoItem, LastCalls, LinkTarget, MaxHeapSize,
  MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo,
  ProcessInfoKeys, ProcessPriority, ProcessStatus, RegisteredEntry,
  StackFrame, StackFrameArity, Suspending, WhereisTarget}`
- `erly_cluster::app::{ApplicationEntry, ChildCounts, ChildKind, ChildModules,
  ChildSpec, ChildState, SupervisionTree, SupervisorRef}`
- `erly_cluster::code::{ModuleEntry, ModuleSource, ModuleStatus}`
- `erly_cluster::ets::{EtsFixation, EtsInfo, EtsInfoKey, EtsInfoKeys,
  EtsProtection, EtsTableId, EtsType, EtsWriteConcurrency}`
- `erly_cluster::system::{BuildKind, EmuFlavor, MemorySnapshot, NodeFilter,
  NodeInfo, NodeTypeInfo, SchedulerWallTime, StatisticsKey, StatisticsValue,
  SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoKey, SystemInfoValue,
  TimeOffset, TimeWarpMode}`
- `erly_cluster::{ClusterError, ReplyParseError, SessionError, TermDescription}`
- `erly_etf::Term` (returned by `globally_registered_names` /
  `whereis_globally`)
- `erly_symbols::{Atom, NodeName, Pid}` (canonical identities: `NodeName`
  from `nodes` / `nodes_filtered`, `Atom` from `probe` and taken by
  `whereis` / `application_*`, `Pid` from `process_list` and taken by
  `process_info` / `is_alive`)
- `erly_net_kernel::{DistState, NameDomain, NameType, NetTicktime,
  NodenameOutcome, StartedKind}`
- `erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole,
  NodeDownReason, PeerInfo}`
- `erly_erldist_tokio::{ConnectOptions, DistConnection, DistTokioError}`
  (`DistConnection` is the default adapter of `ClusterTokioClient<A>`)
- `erly_rpc::{Rpc, ZeroCreation}` (taken by `with_adapter`; returned by
  `connect` on a `creation == 0` identity)

## Out of scope

### Out of domain

- **Mutation operations.** Inherited from `erly-cluster`. The sans-io
  mutation surface lives in the ready sibling `erly-cluster-mutate`;
  the tokio client for mutation follows that codec when the tokio
  capability sweep reaches it. `system_flag` stays in scope here
  (delegates to the `erly-system-info` codec sibling).
- **Multi-node fan-out.** `erly-cluster-fanout` handles N-peer composition.
  `ClusterTokioClient` is single-peer.
- **Trace streaming.** `erly-trace-tokio` owns trace event subscription.
- **Salsa / incremental layers.** Out of domain; adapter crates per ADR 0003.
- **`Node::start_cluster_tokio` constructor.** Per ADR 0025, the
  Node-bound entry point lives on `erly-node-tokio`, not on
  `ClusterTokioClient`. The Node owns the adapter and process
  registry; the constructor borrows a real local pid from the Node
  and wires the client to the Node-owned adapter. The Node method is
  shipped; its placement remains a permanent ownership cut.

### Deferred (with engineering reason)

- **`system_info` (multi-key bulk form).** <!-- allowed-no-caller -->
  Deferred -- composable over `system_info_one`; the bulk form is
  speculative ergonomics on an already-complete single-key surface.
- **Per-call timeout overrides.** Speculative ergonomics: v0.1 carries
  a client-wide default plus `set_timeout`, so a caller can already
  vary the budget per call. Per-call overrides on each method are
  mechanical but double the method count; a caller pattern justifying
  the surface earns it.
- **Differential oracle.** Not applicable per ADR 0016 (adapter-crate
  carve-out); the wire-format oracle lives in `erly-cluster`, `erly-etf`,
  and the codec siblings it aggregates. `ClusterTokioClient` exercises the
  same codec paths as `erly-cluster-blocking`; the blocking sibling's
  real-OTP integration tests are the cross-codec defense.

### Known gaps (in-domain, no engineering blocker)

None. The tokio surface is at parity with the blocking sibling's verb
set. `code_which`, `ets_first_keys`, and `nodes_connected` -- the three
verbs the blocking client shipped ahead of the tokio client -- are now
present:

- **`code_which`** drives the `erly-code` `code:which/1` codec through
  the existing `drive_inner` loop, identical in shape to
  `code_all_loaded`, returning `Option<ModuleSource>`.
- **`ets_first_keys`** runs a `code:which(erly_companion)` presence probe
  (reusing the `code::which` codec: a `None`/`non_existing` reply maps to
  `ClusterError::CompanionRequired`) then the companion call, sharing one
  `Instant` deadline across both round trips so the caller's timeout
  bounds the whole operation -- matching the blocking sibling's
  `Session::ets_first_keys` and OTP's `rpc:block_call/4`.
- **`nodes_connected`** drives the `erlang:nodes(connected)` codec
  (`system::nodes_connected`), returning every connected peer (visible +
  hidden), equivalent to `nodes_filtered(NodeFilter::Connected)`.

## Definition of done for v0.1

- `ClusterTokioClient::connect`, `with_adapter`, `peer`, `close`,
  `close_graceful`, `probe`, `set_timeout` implemented per the Public surface
  above.
- 32 verb methods across process (5) / app (6) / code (3) / ets (5) /
  system (8) / net_kernel (3) / global (2) domains. Each drives via
  `drive_inner` (cluster codec triple API) or `drive_codec` (codec-delegated
  `RpcEnvelope` API for net_kernel and global delegates). `ets_first_keys`
  chains two `drive_inner` round trips (companion probe + companion call)
  under one lock acquisition, sharing a single deadline.
- `ClusterTokioClientError` with the mapping described above; `map_session_error`
  public for integration-test coverage. `Send + Sync + 'static` verified via
  compile-time assert.
- All typed reply shapes re-exported at the crate level (callers need only
  one dep). Includes `WhereisTarget` (required by `whereis`) and
  `erly_net_kernel::NodenameOutcome` (required by `peer_node_name`) and
  `erly_symbols::NodeName` (required by `nodes`, `nodes_filtered`).
- Async drive loop: `Mutex<Inner<A>>` holds adapter + rpc; deadline arithmetic
  via `tokio::time::timeout` + `Instant`; `is_badrpc` check before parser;
  `take_outbound` drain after every `on_event` batch; `observe_close_reason`
  captured before `on_event` to thread into `NodeDown.reason`; later calls on
  the closed `Rpc` preserve that stored reason in both drive paths.
- `close()` drains `take_outbound` before dropping the adapter.
  `close_graceful()` additionally flushes the TCP write buffer via
  `DistConnection::close`.
- Cancellation-state-safe: dropping a drive future cancels its allocated
  `Rpc` entry before releasing the mutex. A late reply is therefore ignored
  as belonging to a request the caller no longer observes.
- No `unsafe`, no `panic!` on user input, no `unwrap` outside tests.
- Mock-adapter unit tests (`tests/lifecycle.rs`) covering:
  lifecycle invariants (`peer`, `close`, `set_timeout`);
  round-trip probe and process_list;
  outbound auto-reply drain (MONITOR_P_EXIT);
  error paths (Adapter, NodeDown, NodeDown-with-reason);
  `map_session_error` mapping invariants (Timeout, NodeDown, Cluster,
  BadRpc);
  `close()` outbound drain;
  drive-loop deadline for both `drive_inner` and `drive_codec` paths;
  cancellation safety for both `drive_inner` and `drive_codec`;
  all five `drive_codec` methods (net_kernel_state, net_ticktime,
  peer_node_name, globally_registered_names, whereis_globally) --
  happy-path + bad-reply error path;
  blocking-parity verbs (`code_which` non_existing/preloaded,
  `nodes_connected` round trip, `ets_first_keys` companion-present
  happy path + companion-absent `CompanionRequired`).
- No real-OTP integration test at v0.1 for the tokio path. The blocking
  sibling's real-OTP integration suite exercises the same codec paths; no
  async-specific OTP scenario has emerged that the mock suite cannot cover.
  Deferred until a caller surfaces the need.
- No oracle file per ADR 0016 (adapter-crate carve-out; wire-format oracle
  lives in `erly-cluster`, `erly-etf`, and the codec siblings).
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`.
- Scope-doc Status `ready (v0.1)` and `02-roadmap.md` row updated.

## Performance budget

Per-call overhead dominated by the RPC round trip. The wrapper's own work --
acquiring the `Mutex`, delegating to the codec triple API, sending the message,
polling until reply, applying the parser, mapping errors -- is microseconds.
Cold path; no benchmark earned at v0.1.

Benchmark trigger: concrete evidence that the async drive loop overhead
(mutex contention, tokio task scheduling, waker allocation) exceeds 1% of
total call latency on a localhost peer.

## Test strategy

- **Mock-async-adapter tests** (`tests/lifecycle.rs`): lifecycle
  invariants, round-trip calls, outbound-drain verification, all error paths,
  all five `drive_codec` methods, deadline and cancellation paths for both
  drive loops, and the blocking-parity verbs (`code_which`, `ets_first_keys`,
  `nodes_connected`).
  Uses `erly_otp_harness::mock_async::MockAsyncAdapter`.
- **No oracle file.** Per ADR 0016 (adapter-crate carve-out); inherits
  oracle from `erly-cluster` and `erly-etf`.
- **No real-OTP integration test at v0.1.** The blocking sibling's integration
  suite covers the codec paths. Deferred until a tokio-specific OTP scenario
  surfaces.

## Runtime stance

Async (tokio). `Send + 'static` bounds on the adapter generic are required by
`Mutex<Inner<A>>`. No salsa. No blocking I/O per ADR 0002's restriction at
the foundation tier; this crate is the async-client tier and uses tokio
throughout. Layer 7 per the xtask layer map; same-layer edge to
`erly-cluster-blocking` per ADR 0009.

## Design notes

`ClusterTokioClient` holds `adapter` and `rpc` directly (behind
`tokio::sync::Mutex`) and drives each round trip with its own async loop.
This mirrors `erly-cluster-blocking` and `erly-cover-blocking`, which hold
state directly for analogous reasons. The codec API returns
`(PendingId, DistMessage, ReplyParser<T>)` triples, not `RpcEnvelope`s, so
the `AsyncClient` slot in `erly-rpc-tokio` does not fit cleanly.

Methods take `&self` -- the mutex makes concurrent calls sound (though in
practice the BEAM RPC model is request-reply and calls are sequential).

## Open questions

1. **Should `process_info` surface "process exited" as a distinct error
   variant?** `Session::process_info` returns `Option<ProcessInfo>` today.
   Revisit if a caller pattern benefits from the distinct error.

2. **Should `supervision_tree` walk recursively in `ClusterTokioClient`?**
   `Session::supervision_tree` walks one level. The recursive walk
   lives in `Session` per the cluster scope doc's Open Question 3.
   Lands here once it lands there.

3. ~~**`nodes_connected` vs `nodes_filtered(NodeFilter::Connected)`.**~~
   *Resolved: `nodes_connected` is `nodes_filtered(Connected)` by
   construction in the `erly-system-info` codec. The tokio client now
   ships the thin wrapper; no differential test is needed since both
   spellings drive the same codec.*

## Cross-references

- ADR 0009 -- same-layer DAG rule.
- ADR 0016 -- adapter-crate oracle carve-out.
- ADR 0017 -- sans-io / -live split pattern.
- ADR 0022 -- identity sources (standalone vs Node-bound constructors).
- ADR 0026 -- `NodeDownReason` payload on `NodeDown`.
- ADR 0028 -- tokio adoption strategy.
- ADR 0029 -- capability triplet naming convention.
- `docs/crates/erly-cluster.md` -- the sans-io aggregator this crate wraps.
- `docs/crates/erly-cluster-blocking.md` -- the blocking sibling (canonical shape).
- `docs/crates/erly-cluster-fanout.md` -- multi-peer composition.
- `docs/stewardship/capability-family-shape.md` -- cross-crate shape conventions.
- `docs/stewardship/test-discipline.md` -- test discipline.
